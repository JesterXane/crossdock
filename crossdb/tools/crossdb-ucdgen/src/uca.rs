//! The collation tables (UTS 10, the Unicode Collation Algorithm, and UTS 35 Part 5, LDML Collation), with every
//! weight already in the bytes of the `uca-sortkey/1` format (wiki CrossDB-Sort-Key-Format).
//!
//! - The root mappings come from the pinned DUCET (`allkeys.txt`). CLDR's root (`allkeys_CLDR.txt`) has the same
//!   mappings and weights; it differs only in which primaries are variable, and in trailing completely ignorable
//!   collation elements, which add nothing. The generator checks this, so the two roots share one table.
//! - Each shipped CLDR tailoring is compiled here, at build time: its rules (UTS 35 Part 5, "Orderings") are applied
//!   to the root, and the build fails if a gap for tailored weights is too small or a rule uses a feature the
//!   format does not support.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::Path;

use crate::cldr::{CLDR_VERSION, shipped};
use crate::emit::{hex, read};
use crate::norm::{self, Mapping};
use crate::rules::{self, Item, Position, Strength};
use crate::ucd;

/// A collation element of a root table, as the file gives it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct RawCe {
    p: u16,
    s: u16,
    t: u16,
    variable: bool,
}

type RawTable = BTreeMap<Vec<u32>, Vec<RawCe>>;

/// `@implicitweights` lines: `(first, last, base)`.
type ImplicitLines = Vec<(u32, u32, u16)>;

/// Parses an `allkeys` file: the mappings and the `@implicitweights` lines `(first, last, base)`.
fn parse_allkeys(text: &str, name: &str) -> Result<(RawTable, ImplicitLines), String> {
    let mut map = BTreeMap::new();
    let mut implicit = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let body = line.split('#').next().unwrap_or("").trim();
        if body.is_empty() || body.starts_with("@version") {
            continue;
        }
        let at = |m: &str| format!("{name} line {}: {m}", n + 1);
        if let Some(rest) = body.strip_prefix("@implicitweights") {
            let (range, base) = rest.split_once(';').ok_or_else(|| at("no ';'"))?;
            let (lo, hi) = ucd::code_range(range.trim()).map_err(|e| at(&e))?;
            let base = u16::from_str_radix(base.trim(), 16).map_err(|e| at(&e.to_string()))?;
            implicit.push((lo, hi, base));
            continue;
        }
        if body.starts_with('@') {
            return Err(at("unknown @ line"));
        }
        let (cps, ces) = body.split_once(';').ok_or_else(|| at("no ';'"))?;
        let key = cps
            .split_whitespace()
            .map(ucd::code_point)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| at(&e))?;
        let mut list = Vec::new();
        for part in ces.split(']') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let inner = part
                .strip_prefix('[')
                .ok_or_else(|| at("bad collation element"))?;
            let variable = match inner.as_bytes().first() {
                Some(b'*') => true,
                Some(b'.') => false,
                _ => return Err(at("bad collation element")),
            };
            let w: Vec<u16> = inner[1..]
                .split('.')
                .map(|h| u16::from_str_radix(h, 16))
                .collect::<Result<_, _>>()
                .map_err(|e| at(&e.to_string()))?;
            if w.len() != 3 {
                return Err(at("a collation element needs three weights"));
            }
            list.push(RawCe {
                p: w[0],
                s: w[1],
                t: w[2],
                variable,
            });
        }
        if map.insert(key, list).is_some() {
            return Err(at("duplicate mapping"));
        }
    }
    Ok((map, implicit))
}

fn is_implicit_lead(p: u16) -> bool {
    (0xFB00..=0xFBFF).contains(&p)
}

/// Drops completely ignorable elements, which add no weight at any level (UTS 10, section 3.4).
fn significant(ces: &[RawCe]) -> Vec<(u16, u16, u16)> {
    ces.iter()
        .filter(|c| c.p != 0 || c.s != 0 || c.t != 0)
        .map(|c| (c.p, c.s, c.t))
        .collect()
}

/// Left-aligns up to 4 bytes in a `u32`, so that comparing two values compares their bytes.
fn left(bytes: &[u8]) -> u32 {
    let mut v = 0u32;
    for (i, &b) in bytes.iter().enumerate() {
        v |= (b as u32) << (24 - 8 * i);
    }
    v
}

/// The `uca-sortkey/1` primary of an implicit pair `[.AAAA...][.BBBB...]` (wiki, "Implicit weights").
pub fn implicit_primary(aaaa: u16, bbbb: u16) -> Result<u32, String> {
    let x = (bbbb & 0x7FFF) as u32;
    let b1 = (2 + x / 254) as u8;
    let b2 = (2 + x % 254) as u8;
    let a = aaaa as u32;
    Ok(match a {
        0xFB00..=0xFB3F => left(&[0xE4, (2 + a - 0xFB00) as u8, b1, b2]),
        0xFB40 => left(&[0xE5, b1, b2]),
        0xFB41 => left(&[0xE6, b1, b2]),
        0xFB42..=0xFBBF => left(&[0xE7, (2 + a - 0xFB42) as u8, b1, b2]),
        0xFBC0..=0xFBFF => left(&[0xE8, (2 + a - 0xFBC0) as u8, b1, b2]),
        _ => return Err(format!("{aaaa:04X} is not an implicit weight lead")),
    })
}

/// Slot `s` of the L2 and L3 layout: `[86 + s / 127, 02 + 2 × (s mod 127)]`. Slot 0 is the common weight.
fn slot_bytes(s: u32) -> u32 {
    left(&[(0x86 + s / 127) as u8, (2 + 2 * (s % 127)) as u8])
}

/// The L2/L3 encoding of the common weight: the bytes of slot 0, which are never written.
const COMMON: u32 = 0x8602_0000;

/// UTS 35 Part 5, "Case Parameters", "Untailored Characters": UPPER if the tertiary weight is one of these.
fn is_upper_tertiary(t: u16) -> bool {
    matches!(t, 0x08..=0x0C | 0x0E | 0x11 | 0x12 | 0x1D)
}

/// Case values stored in the low bits of a tertiary weight.
const LOWER: u8 = 0;
const MIXED: u8 = 1;
const UPPER: u8 = 2;

/// An encoded collation element: primary, secondary and tertiary in `uca-sortkey/1` bytes, and the case value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Ce {
    p: u32,
    s: u32,
    t: u32,
    case: u8,
}

/// The root weight encoding.
struct Encoding {
    primary: HashMap<u16, u32>,
    secondary: HashMap<u16, u32>,
    tertiary: HashMap<u16, u32>,
    /// Every encoded root primary that has a gap, ascending.
    gapped: Vec<u32>,
}

fn encoding(table: &RawTable) -> Result<Encoding, String> {
    let mut prims = BTreeSet::new();
    let mut secs = BTreeSet::new();
    let mut ters = BTreeSet::new();
    for ces in table.values() {
        let mut i = 0;
        while i < ces.len() {
            let c = ces[i];
            if c.s != 0 {
                secs.insert(c.s);
            }
            if c.t != 0 {
                ters.insert(c.t);
            }
            if is_implicit_lead(c.p) {
                i += 2;
                continue;
            }
            if c.p != 0 {
                prims.insert(c.p);
            }
            i += 1;
        }
    }
    let mut primary = HashMap::new();
    let mut gapped = Vec::new();
    let mut n = 0u32;
    for &p in &prims {
        let enc = match p {
            0x0200 => left(&[0x02]),
            0xFFFD => left(&[0xFE]),
            0xFFFF => left(&[0xFF]),
            0xFC00..=0xFFFF => return Err(format!("unexpected trailing primary {p:04X}")),
            _ => {
                let lead = 3 + n / 127;
                if lead > 0xE3 {
                    return Err("too many root primaries for lead bytes 03..E3".into());
                }
                let e = left(&[lead as u8, (2 + 2 * (n % 127)) as u8]);
                gapped.push(e);
                n += 1;
                e
            }
        };
        primary.insert(p, enc);
    }
    let level = |set: &BTreeSet<u16>, common: u16| -> Result<HashMap<u16, u32>, String> {
        let mut m = HashMap::new();
        let mut slot = 0u32;
        for &w in set {
            if w < common {
                return Err(format!(
                    "a root weight {w:04X} is below the common weight {common:04X}"
                ));
            }
            if w == common {
                m.insert(w, COMMON);
            } else {
                slot += 1;
                m.insert(w, slot_bytes(slot));
            }
        }
        if !m.contains_key(&common) {
            return Err(format!("the common weight {common:04X} is not used"));
        }
        Ok(m)
    };
    let secondary = level(&secs, 0x20)?;
    let tertiary = level(&ters, 0x02)?;
    Ok(Encoding {
        primary,
        secondary,
        tertiary,
        gapped,
    })
}

impl Encoding {
    fn encode(&self, raw: &[RawCe]) -> Result<Vec<Ce>, String> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < raw.len() {
            let c = raw[i];
            if c.p == 0 && c.s == 0 && c.t == 0 {
                i += 1;
                continue;
            }
            let p = if is_implicit_lead(c.p) {
                let next = raw
                    .get(i + 1)
                    .ok_or("an implicit lead without its second element")?;
                if next.p & 0x8000 == 0 || next.s != 0 || next.t != 0 {
                    return Err(format!("{:04X} is not an implicit second element", next.p));
                }
                i += 1;
                implicit_primary(c.p, next.p)?
            } else if c.p == 0 {
                0
            } else {
                self.primary[&c.p]
            };
            let s = if c.s == 0 { 0 } else { self.secondary[&c.s] };
            let t = if c.t == 0 { 0 } else { self.tertiary[&c.t] };
            let case = if is_upper_tertiary(c.t) { UPPER } else { LOWER };
            out.push(Ce { p, s, t, case });
            i += 1;
        }
        Ok(out)
    }
}

/// The largest variable primary of a table, encoded, after checking that every variable primary is below every
/// other non-zero primary (UTS 10, WF4 and section 4).
fn last_variable(table: &RawTable, enc: &Encoding) -> Result<u32, String> {
    let mut max_var = 0u32;
    let mut min_other = u32::MAX;
    for ces in table.values() {
        let mut i = 0;
        while i < ces.len() {
            let c = ces[i];
            i += if is_implicit_lead(c.p) { 2 } else { 1 };
            // U+FFFE, U+FFFD and U+FFFF have the fixed, non-variable primaries 0200, FFFD and FFFF (UTS 10, section
            // 10.1.5), outside the order this checks.
            if c.p == 0 || is_implicit_lead(c.p) || matches!(c.p, 0x0200 | 0xFFFD | 0xFFFF) {
                continue;
            }
            let e = enc.primary[&c.p];
            if c.variable {
                max_var = max_var.max(e);
            } else {
                min_other = min_other.min(e);
            }
        }
    }
    if max_var >= min_other {
        return Err("variable primaries are not the first range of the primary order".into());
    }
    if max_var >> 24 >= 0xC0 {
        return Err(
            "a variable primary has a lead byte of C0 or more, which L4 needs for its runs".into(),
        );
    }
    Ok(max_var)
}

// ---------------------------------------------------------------------------------------------------------------
// Tailoring

/// A weight while a tailoring is being built: a root weight, or a tailored one placed in a gap.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum W {
    Root(u32),
    Node(usize),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct TCe {
    p: W,
    s: W,
    t: W,
    case: u8,
}

impl From<Ce> for TCe {
    fn from(c: Ce) -> TCe {
        TCe {
            p: W::Root(c.p),
            s: W::Root(c.s),
            t: W::Root(c.t),
            case: c.case,
        }
    }
}

/// The canonical decomposition, as NFD (UAX 15): full decomposition, then canonical ordering.
struct Nfd {
    map: BTreeMap<u32, Mapping>,
    ccc: HashMap<u32, u8>,
}

impl Nfd {
    fn apply(&self, s: &str) -> Vec<u32> {
        let mut out = Vec::new();
        for c in s.chars() {
            norm::full(&self.map, c as u32, false, &mut out);
        }
        let ccc = |c: u32| self.ccc.get(&c).copied().unwrap_or(0);
        // Stable sort of each run of non-starters (the Canonical Ordering Algorithm).
        let mut i = 0;
        while i < out.len() {
            if ccc(out[i]) == 0 {
                i += 1;
                continue;
            }
            let start = i;
            while i < out.len() && ccc(out[i]) != 0 {
                i += 1;
            }
            out[start..i].sort_by_key(|&c| ccc(c));
        }
        out
    }
}

struct Builder<'a> {
    root: &'a BTreeMap<Vec<u32>, Vec<Ce>>,
    root_max: usize,
    enc: &'a Encoding,
    nfd: &'a Nfd,
    /// The root primary whose gap is reserved for numeric ordering.
    numeric_anchor: u32,
    /// The tailored mappings, by NFD string.
    tailored: BTreeMap<Vec<u32>, Vec<TCe>>,
    /// For each node: its level (1, 2 or 3) and the root weight whose gap holds it.
    nodes: Vec<(u8, u32)>,
    gaps: HashMap<(u8, u32), Vec<usize>>,
}

impl Builder<'_> {
    /// The collation elements of a string in the current state: longest match, tailored first.
    fn lookup(&self, cps: &[u32]) -> Result<Vec<TCe>, String> {
        let max = self
            .root_max
            .max(self.tailored.keys().map(Vec::len).max().unwrap_or(0));
        let mut out = Vec::new();
        let mut i = 0;
        'outer: while i < cps.len() {
            for len in (1..=max.min(cps.len() - i)).rev() {
                let key = &cps[i..i + len];
                if let Some(t) = self.tailored.get(key) {
                    out.extend_from_slice(t);
                    i += len;
                    continue 'outer;
                }
                if let Some(r) = self.root.get(key) {
                    out.extend(r.iter().map(|&c| TCe::from(c)));
                    i += len;
                    continue 'outer;
                }
            }
            return Err(format!("U+{:04X} has no root mapping", cps[i]));
        }
        Ok(out)
    }

    fn root_lookup(&self, cps: &[u32]) -> Result<Vec<Ce>, String> {
        let mut out = Vec::new();
        let mut i = 0;
        'outer: while i < cps.len() {
            for len in (1..=self.root_max.min(cps.len() - i)).rev() {
                if let Some(r) = self.root.get(&cps[i..i + len]) {
                    out.extend_from_slice(r);
                    i += len;
                    continue 'outer;
                }
            }
            return Err(format!("U+{:04X} has no root mapping", cps[i]));
        }
        Ok(out)
    }

    fn check_anchor(&self, level: u8, root: u32) -> Result<(), String> {
        let ok = match level {
            1 => {
                root & 0xFFFF == 0
                    && (0x03..=0xE3).contains(&(root >> 24))
                    && root != self.numeric_anchor
            }
            _ => root & 0xFFFF == 0 && root >> 24 >= 0x86,
        };
        if ok {
            Ok(())
        } else {
            Err(format!(
                "no gap for a tailored level-{level} weight next to {root:08X}"
            ))
        }
    }

    fn new_node(&mut self, level: u8, anchor: u32, list_at: usize) -> usize {
        let id = self.nodes.len();
        self.nodes.push((level, anchor));
        self.gaps
            .entry((level, anchor))
            .or_default()
            .insert(list_at, id);
        id
    }

    /// A new weight at `level`, immediately after `w`.
    fn after(&mut self, level: u8, w: W) -> Result<W, String> {
        let (anchor, at) = match w {
            W::Root(r) => {
                self.check_anchor(level, r)?;
                (r, 0)
            }
            W::Node(id) => {
                let anchor = self.nodes[id].1;
                let list = &self.gaps[&(level, anchor)];
                (
                    anchor,
                    list.iter().position(|&n| n == id).expect("listed") + 1,
                )
            }
        };
        Ok(W::Node(self.new_node(level, anchor, at)))
    }

    /// A new primary weight immediately before `w`.
    fn before_primary(&mut self, w: W) -> Result<W, String> {
        let (anchor, at) = match w {
            W::Root(r) => {
                let i = self.enc.gapped.binary_search(&r).map_err(|_| {
                    format!("[before 1] on a primary {r:08X} with no gap before it")
                })?;
                if i == 0 {
                    return Err("[before 1] on the first root primary".into());
                }
                let anchor = self.enc.gapped[i - 1];
                self.check_anchor(1, anchor)?;
                (anchor, self.gaps.get(&(1, anchor)).map_or(0, Vec::len))
            }
            W::Node(id) => {
                let anchor = self.nodes[id].1;
                let list = &self.gaps[&(1, anchor)];
                (anchor, list.iter().position(|&n| n == id).expect("listed"))
            }
        };
        Ok(W::Node(self.new_node(1, anchor, at)))
    }

    /// UTS 35 Part 5, "Case Parameters", "Tailored Strings".
    fn case_bits(&self, string: &[u32], ces: &mut [TCe]) -> Result<(), String> {
        let root = self.root_lookup(string)?;
        let root_cases: Vec<u8> = root.iter().filter(|c| c.p != 0).map(|c| c.case).collect();
        let n = root_cases.len();
        let primaries: Vec<usize> = (0..ces.len()).filter(|&i| ces[i].p != W::Root(0)).collect();
        let m = primaries.len();
        for (j, &i) in primaries.iter().enumerate() {
            ces[i].case = if n <= m {
                if j < n { root_cases[j] } else { LOWER }
            } else if j + 1 < m {
                root_cases[j]
            } else {
                let rest = &root_cases[j..];
                if rest.iter().all(|&c| c == LOWER) {
                    LOWER
                } else if rest.iter().all(|&c| c == UPPER) {
                    UPPER
                } else {
                    MIXED
                }
            };
        }
        for c in ces.iter_mut().filter(|c| c.p == W::Root(0)) {
            c.case = if c.s != W::Root(0) {
                LOWER
            } else if c.t != W::Root(0) {
                UPPER
            } else {
                LOWER
            };
        }
        Ok(())
    }

    fn apply(&mut self, items: &[Item]) -> Result<(), String> {
        let mut current: Option<Vec<TCe>> = None;
        let mut before: Option<Strength> = None;
        for item in items {
            match item {
                Item::Setting(_) => {}
                Item::Reset {
                    before: b,
                    position,
                } => {
                    let text = match position {
                        Position::Text(t) => t,
                        Position::Logical(l) => {
                            return Err(format!(
                                "a reset to a logical position ({l:?}) is not supported"
                            ));
                        }
                    };
                    if matches!(b, Some(Strength::Secondary | Strength::Tertiary)) {
                        return Err("[before 2] and [before 3] are not supported".into());
                    }
                    current = Some(self.lookup(&self.nfd.apply(text))?);
                    before = *b;
                }
                Item::Relation {
                    strength,
                    prefix,
                    string,
                    extension,
                } => {
                    if !prefix.is_empty() {
                        return Err("context prefixes (`|`) are not supported".into());
                    }
                    let base = current.clone().ok_or("a relation before any reset")?;
                    let last = *base
                        .last()
                        .ok_or("a reset to a string with no collation elements")?;
                    let zero = W::Root(0);
                    let new_last = match strength {
                        Strength::Identical => last,
                        Strength::Primary => {
                            if last.p == zero {
                                return Err(
                                    "a primary relation to a primary-ignorable reset".into()
                                );
                            }
                            let p = if before == Some(Strength::Primary) {
                                self.before_primary(last.p)?
                            } else {
                                self.after(1, last.p)?
                            };
                            TCe {
                                p,
                                s: W::Root(COMMON),
                                t: W::Root(COMMON),
                                case: LOWER,
                            }
                        }
                        Strength::Secondary => {
                            if last.s == zero {
                                return Err(
                                    "a secondary relation to a secondary-ignorable reset".into()
                                );
                            }
                            TCe {
                                s: self.after(2, last.s)?,
                                t: W::Root(COMMON),
                                ..last
                            }
                        }
                        Strength::Tertiary => {
                            if last.t == zero {
                                return Err(
                                    "a tertiary relation to a tertiary-ignorable reset".into()
                                );
                            }
                            TCe {
                                t: self.after(3, last.t)?,
                                ..last
                            }
                        }
                        Strength::Quaternary => {
                            return Err("quaternary relations are not supported".into());
                        }
                    };
                    if before.is_some() && *strength != Strength::Primary {
                        return Err("[before 1] must be followed by a primary relation".into());
                    }
                    before = None;
                    let mut ces = base[..base.len() - 1].to_vec();
                    ces.push(new_last);
                    if !extension.is_empty() {
                        ces.extend(self.lookup(&self.nfd.apply(extension))?);
                    }
                    let key = self.nfd.apply(string);
                    self.case_bits(&key, &mut ces)?;
                    self.tailored.insert(key, ces.clone());
                    current = Some(ces);
                }
                other => return Err(format!("{other:?} is not supported")),
            }
        }
        Ok(())
    }

    /// Resolves every node to its bytes: `[lead, odd, k]`, k = 02, 03, ... in gap order.
    fn resolve(&self) -> Result<Vec<u32>, String> {
        let mut out = vec![0u32; self.nodes.len()];
        for ((level, anchor), list) in &self.gaps {
            if list.len() > 254 {
                return Err(format!(
                    "the level-{level} gap after {anchor:08X} needs {} weights; it holds 254",
                    list.len()
                ));
            }
            for (i, &id) in list.iter().enumerate() {
                out[id] = anchor + 0x0001_0000 + (((2 + i) as u32) << 8);
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Emission

fn ce_row(out: &mut String, c: &Ce) {
    let _ = writeln!(
        out,
        "    ({:#010X}, {:#010X}, {:#010X}),",
        c.p,
        c.s,
        c.t | c.case as u32
    );
}

fn seq(key: &[u32]) -> String {
    let inner: Vec<String> = key.iter().map(|&c| hex(c)).collect();
    format!("&[{}]", inner.join(", "))
}

/// Writes a mapping table: a CE pool and `(key, start << 5 | len)` entries.
fn mapping_tables(
    out: &mut String,
    prefix: &str,
    map: &BTreeMap<Vec<u32>, Vec<Ce>>,
) -> Result<(), String> {
    let mut pool: Vec<Ce> = Vec::new();
    let mut single = Vec::new();
    let mut multi = Vec::new();
    for (key, ces) in map {
        if ces.len() >= 32 {
            return Err("a mapping with 32 or more collation elements".into());
        }
        let v = ((pool.len() as u32) << 5) | ces.len() as u32;
        pool.extend_from_slice(ces);
        if key.len() == 1 {
            single.push((key[0], v));
        } else {
            multi.push((key, v));
        }
    }
    let _ = writeln!(
        out,
        "/// The collation elements: `(primary, secondary, tertiary | case)`."
    );
    let _ = writeln!(out, "pub static {prefix}_CES: &[(u32, u32, u32)] = &[");
    for c in &pool {
        ce_row(out, c);
    }
    out.push_str("];\n\n");
    let _ = writeln!(
        out,
        "/// Single code point mappings: `(code point, start << 5 | count)` into `{prefix}_CES`."
    );
    let _ = writeln!(out, "pub static {prefix}_SINGLE: &[(u32, u32)] = &[");
    for (cp, v) in single {
        let _ = writeln!(out, "    ({}, {v:#X}),", hex(cp));
    }
    out.push_str("];\n\n");
    let _ = writeln!(
        out,
        "/// Contractions, sorted by code points: `(code points, start << 5 | count)` into `{prefix}_CES`."
    );
    let _ = writeln!(
        out,
        "pub static {prefix}_CONTRACTIONS: &[(&[u32], u32)] = &["
    );
    for (key, v) in multi {
        let _ = writeln!(out, "    ({}, {v:#X}),", seq(key));
    }
    out.push_str("];\n\n");
    Ok(())
}

pub fn uca_file(data: &Path, ucd_dir: &Path, header: &str) -> Result<String, String> {
    let uca_dir = data
        .join("unicode")
        .join(crate::emit::UNICODE_VERSION)
        .join("uca");
    let cldr_dir = data
        .join("cldr")
        .join(CLDR_VERSION)
        .join("common")
        .join("uca");
    let (ducet, implicit) = parse_allkeys(&read(&uca_dir, "allkeys.txt")?, "allkeys.txt")?;
    let (cldr, _) = parse_allkeys(&read(&cldr_dir, "allkeys_CLDR.txt")?, "allkeys_CLDR.txt")?;
    if ducet.len() != cldr.len()
        || ducet
            .iter()
            .zip(&cldr)
            .any(|((ka, a), (kb, b))| ka != kb || significant(a) != significant(b))
    {
        return Err(
            "allkeys.txt and allkeys_CLDR.txt differ in more than their variable marks".into(),
        );
    }
    let enc = encoding(&ducet)?;
    let mut root = BTreeMap::new();
    for (k, v) in &ducet {
        root.insert(k.clone(), enc.encode(v)?);
    }
    let ducet_last = last_variable(&ducet, &enc)?;
    let cldr_last = last_variable(&cldr, &enc)?;

    // Numeric ordering uses the gap just before digit zero's primary (wiki, "Numeric ordering").
    let zero = root[&vec![0x30]][0].p;
    let zi = enc
        .gapped
        .binary_search(&zero)
        .map_err(|_| "digit zero has no 2-byte primary")?;
    let numeric_anchor = enc.gapped[zi.checked_sub(1).ok_or("digit zero is the first primary")?];

    let rows = ucd::unicode_data(&read(ucd_dir, "UnicodeData.txt")?)?;
    let nfd = Nfd {
        map: norm::mappings(&rows)?,
        ccc: rows
            .iter()
            .filter(|r| r.ccc != 0)
            .flat_map(|r| (r.first..=r.last).map(move |c| (c, r.ccc)))
            .collect(),
    };
    let root_max = root.keys().map(Vec::len).max().unwrap_or(1);

    let mut out = format!(
        "{header}\n//! Collation tables (UTS 10 and UTS 35 Part 5) from the pinned DUCET, CLDR {CLDR_VERSION} root and \
         CLDR {CLDR_VERSION}\n//! tailorings. Every weight is already in `uca-sortkey/1` bytes (wiki \
         CrossDB-Sort-Key-Format), left-aligned in a `u32`:\n//! comparing two values compares their bytes. The low \
         byte of a tertiary weight holds the case value: 0 lower or\n//! uncased, 1 mixed, 2 upper (UTS 35 Part 5, \
         \"Case Parameters\").\n\n"
    );
    let _ = writeln!(
        out,
        "/// The largest variable primary of DUCET (`und-u-co-ducet`)."
    );
    let _ = writeln!(
        out,
        "pub const DUCET_LAST_VARIABLE: u32 = {ducet_last:#010X};"
    );
    let _ = writeln!(
        out,
        "/// The largest variable primary of the CLDR root (`und` and the tailorings)."
    );
    let _ = writeln!(
        out,
        "pub const CLDR_LAST_VARIABLE: u32 = {cldr_last:#010X};"
    );
    let _ = writeln!(
        out,
        "/// The first two bytes of every numeric-ordering primary: the gap before digit zero."
    );
    let _ = writeln!(
        out,
        "pub const NUMERIC_GAP: u32 = {:#010X};",
        numeric_anchor + 0x0001_0000
    );
    let _ = writeln!(
        out,
        "/// The common secondary and tertiary weight (slot 0), never written."
    );
    let _ = writeln!(out, "pub const COMMON: u32 = {COMMON:#010X};\n");

    mapping_tables(&mut out, "ROOT", &root)?;

    // Implicit weights (UTS 10, section 10.1.3).
    let mut offsets: BTreeMap<u16, u32> = BTreeMap::new();
    for &(lo, _, base) in &implicit {
        let e = offsets.entry(base).or_insert(lo);
        *e = (*e).min(lo);
    }
    let mut siniform: Vec<(u32, u32, u16, u32)> = implicit
        .iter()
        .map(|&(lo, hi, b)| (lo, hi, b, offsets[&b]))
        .collect();
    siniform.sort_unstable();
    out.push_str("/// Implicit weights of the siniform scripts, from DUCET's `@implicitweights` lines: `(first, last, AAAA, offset)`;\n/// BBBB = (cp − offset) | 8000.\npub static SINIFORM: &[(u32, u32, u32, u32)] = &[\n");
    for (lo, hi, b, off) in siniform {
        let _ = writeln!(
            out,
            "    ({}, {}, {:#06X}, {}),",
            hex(lo),
            hex(hi),
            b,
            hex(off)
        );
    }
    out.push_str("];\n\n");
    let ideo =
        ucd::property_file(&read(ucd_dir, "PropList.txt")?, Some("Unified_Ideograph"))?.merged();
    // UTS 10, Table 16: core Han is Unified_Ideograph in the CJK Unified Ideographs (4E00..9FFF) or CJK
    // Compatibility Ideographs (F900..FAFF) blocks.
    let core = |c: u32| (0x4E00..=0x9FFF).contains(&c) || (0xF900..=0xFAFF).contains(&c);
    let mut core_ranges = Vec::new();
    let mut other_ranges = Vec::new();
    for &(lo, hi, _) in &ideo {
        if core(lo) != core(hi) {
            return Err(format!(
                "Unified_Ideograph range {lo:04X}..{hi:04X} crosses a core Han block edge"
            ));
        }
        if core(lo) {
            core_ranges.push((lo, hi))
        } else {
            other_ranges.push((lo, hi))
        }
    }
    for (name, list) in [("CORE_HAN", core_ranges), ("OTHER_HAN", other_ranges)] {
        let _ = writeln!(
            out,
            "/// Unified_Ideograph ranges with AAAA base {} (UTS 10, Table 16).",
            if name == "CORE_HAN" { "FB40" } else { "FB80" }
        );
        let _ = writeln!(out, "pub static {name}: &[(u32, u32)] = &[");
        for (lo, hi) in list {
            let _ = writeln!(out, "    ({}, {}),", hex(lo), hex(hi));
        }
        out.push_str("];\n\n");
    }

    // Decimal digits (General_Category Nd), for numeric ordering.
    out.push_str("/// Decimal digits (General_Category Nd): `(code point, value)`.\npub static DECIMAL: &[(u32, u8)] = &[\n");
    for r in &rows {
        if r.general_category == "Nd" {
            let v = r
                .decimal
                .ok_or_else(|| format!("{:04X} is Nd with no decimal value", r.first))?;
            if r.first != r.last {
                return Err("an Nd range".into());
            }
            let _ = writeln!(out, "    ({}, {v}),", hex(r.first));
        }
    }
    out.push_str("];\n\n");

    // Wide and narrow characters, for SQL Server names without _WS.
    out.push_str("/// Characters whose Decomposition_Type is Wide or Narrow, and their one-character decomposition.\npub static WIDTH: &[(u32, u32)] = &[\n");
    for r in &rows {
        let d = &r.decomposition;
        if let Some(rest) = d
            .strip_prefix("<wide>")
            .or_else(|| d.strip_prefix("<narrow>"))
        {
            let to: Vec<u32> = rest
                .split_whitespace()
                .map(ucd::code_point)
                .collect::<Result<_, _>>()?;
            if to.len() != 1 || r.first != r.last {
                return Err(format!(
                    "{:04X}: a width decomposition of more than one character",
                    r.first
                ));
            }
            let _ = writeln!(out, "    ({}, {}),", hex(r.first), hex(to[0]));
        }
    }
    out.push_str("];\n\n");

    // Kana fold (UTS 10, Table 17): hiragana rows onto katakana rows.
    out.push_str("/// Tertiary weights folded for SQL Server names without _KS: hiragana rows onto katakana rows (UTS 10, Table 17).\npub static KANA_FOLD: &[(u32, u32)] = &[\n");
    for (from, to) in [(0x0Du16, 0x0Fu16), (0x0E, 0x11)] {
        let _ = writeln!(
            out,
            "    ({:#010X}, {:#010X}),",
            enc.tertiary[&from], enc.tertiary[&to]
        );
    }
    out.push_str("];\n\n");

    // Tailorings.
    let mut list = Vec::new();
    for sh in shipped(data)? {
        if sh.unsupported.is_some() {
            continue;
        }
        let items =
            rules::parse(&sh.rules).map_err(|e| format!("{} {}: {e:?}", sh.locale, sh.ty))?;
        let mut b = Builder {
            root: &root,
            root_max,
            enc: &enc,
            nfd: &nfd,
            numeric_anchor,
            tailored: BTreeMap::new(),
            nodes: Vec::new(),
            gaps: HashMap::new(),
        };
        b.apply(&items)
            .map_err(|e| format!("CLDR {CLDR_VERSION} {} {}: {e}", sh.locale, sh.ty))?;
        let weights = b.resolve()?;
        let w = |x: W| match x {
            W::Root(r) => r,
            W::Node(id) => weights[id],
        };
        let mut map = BTreeMap::new();
        for (k, ces) in &b.tailored {
            map.insert(
                k.clone(),
                ces.iter()
                    .map(|c| Ce {
                        p: w(c.p),
                        s: w(c.s),
                        t: w(c.t),
                        case: c.case,
                    })
                    .collect::<Vec<_>>(),
            );
        }
        for c in map.values().flatten() {
            if c.t != 0 && c.t >> 24 != 0x86 {
                return Err(format!(
                    "{} {}: a tertiary weight outside lead byte 86",
                    sh.locale, sh.ty
                ));
            }
        }
        let prefix = format!("T_{}_{}", sh.locale.to_uppercase(), sh.ty.to_uppercase());
        mapping_tables(&mut out, &prefix, &map)?;
        list.push((sh.locale, sh.ty, prefix));
    }
    out.push_str(
        "/// One compiled tailoring: the CLDR locale and type, and its mappings, which take precedence over the root's.\n\
         #[derive(Debug)]\npub struct TailoringTable {\n    pub locale: &'static str,\n    pub kind: &'static str,\n    \
         pub ces: &'static [(u32, u32, u32)],\n    pub single: &'static [(u32, u32)],\n    \
         pub contractions: &'static [(&'static [u32], u32)],\n}\n\n\
         /// The compiled tailorings, sorted by locale then type.\npub static TAILORING_TABLES: &[TailoringTable] = &[\n",
    );
    for (locale, ty, p) in list {
        let _ = writeln!(
            out,
            "    TailoringTable {{ locale: \"{locale}\", kind: \"{ty}\", ces: {p}_CES, single: {p}_SINGLE, contractions: {p}_CONTRACTIONS }},"
        );
    }
    out.push_str("];\n");
    Ok(out)
}
