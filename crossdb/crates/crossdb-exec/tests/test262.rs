//! test262's RegExp tests against the ECMA-262 regular expression engine (DB 18, JAM-745, decisions 215 and 221).
//!
//! The pinned tests are `crossdb/data/test262/e4a5a93/test/built-ins/RegExp` (test262 commit e4a5a93). test262 is
//! JavaScript, and CrossDB has no JavaScript engine, so this runner reads the three kinds of test whose meaning it
//! can take from the text alone:
//!
//! - **Parse-negative tests** (`negative: phase: parse, type: SyntaxError`) whose regular expression literal has the
//!   `u` flag (and not `v`): the engine must refuse the pattern. The flags `i`, `m` and `s` become a modifier group
//!   around the pattern; `g`, `y` and `d` don't change the syntax.
//! - **Property escape tests** (`property-escapes/generated/*.js`): `testPropertyEscapes(/^\p{…}+$/u, set, …)`
//!   checks that the pattern matches the string of every code point in the set. Both `\p` and `\P` tests are run,
//!   so the property's set is checked exactly. test262's sets are for Unicode 17.0.0 and CrossDB ships 18.0.0;
//!   a code point may differ only if the property's value for it changed between the two versions, which this
//!   runner works out from the pinned 17.0.0 and 18.0.0 files (decision 221).
//! - **Single assertions**: `assert(/…/u.test("…"))`, `assert(!/…/u.test("…"))`,
//!   `assert.sameValue(/…/u.test("…"), true|false)` and `assert.sameValue(/…/u.exec("…"), null)`, one per line.
//!
//! Strings with lone surrogates can't be Rust strings; such cases are skipped and counted.

#![forbid(unsafe_code)]

mod pinned;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use crossdb_exec::regex::ecma::EcmaRegex;

fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data")
}

fn regexp_dir() -> PathBuf {
    data().join("test262/e4a5a93/test/built-ins/RegExp")
}

fn js_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            js_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "js") {
            out.push(p);
        }
    }
}

/// The YAML front matter between `/*---` and `---*/`, and the code after it.
fn split(text: &str) -> (&str, &str) {
    let start = text.find("/*---").expect("front matter");
    let end = text.find("---*/").expect("front matter end");
    (&text[start..end], &text[end + 5..])
}

/// A regular expression literal starting at `s[0] == '/'`: its body, its flags and the bytes it took.
fn literal(s: &str) -> Option<(String, String, usize)> {
    let b: Vec<char> = s.chars().collect();
    if b.first() != Some(&'/') {
        return None;
    }
    let mut i = 1;
    let mut class = false;
    let mut body = String::new();
    loop {
        let c = *b.get(i)?;
        match c {
            '\\' => {
                body.push(c);
                body.push(*b.get(i + 1)?);
                i += 2;
                continue;
            }
            '[' => class = true,
            ']' => class = false,
            '/' if !class => break,
            '\n' => return None,
            _ => {}
        }
        body.push(c);
        i += 1;
    }
    i += 1;
    let mut flags = String::new();
    while let Some(&c) = b.get(i) {
        if c.is_ascii_alphabetic() {
            flags.push(c);
            i += 1;
        } else {
            break;
        }
    }
    let bytes = b[..i].iter().map(|c| c.len_utf8()).sum();
    Some((body, flags, bytes))
}

/// The engine's pattern for a literal with these flags, or `None` when the runner doesn't run that mode.
fn with_flags(body: &str, flags: &str) -> Option<String> {
    if !flags.contains('u') || flags.contains('v') {
        return None;
    }
    let mods: String = flags
        .chars()
        .filter(|c| matches!(c, 'i' | 'm' | 's'))
        .collect();
    Some(if mods.is_empty() {
        body.to_string()
    } else {
        format!("(?{mods}:{body})")
    })
}

#[test]
fn pinned_files_match_their_sums() {
    assert_eq!(pinned::check_sums(&data().join("test262/e4a5a93")), 1884);
}

#[test]
fn parse_negative_tests_are_refused() {
    let mut files = Vec::new();
    js_files(&regexp_dir(), &mut files);
    let (mut ran, mut skipped) = (0, 0);
    let mut wrong = Vec::new();
    for f in &files {
        let text = fs::read_to_string(f).unwrap();
        let (front, code) = split(&text);
        if !(front.contains("phase: parse") && front.contains("type: SyntaxError")) {
            continue;
        }
        let Some((body, flags, _)) = code
            .lines()
            .map(str::trim_start)
            .find(|l| l.starts_with('/') && !l.starts_with("//"))
            .and_then(literal)
        else {
            skipped += 1;
            continue;
        };
        let Some(pattern) = with_flags(&body, &flags) else {
            skipped += 1;
            continue;
        };
        ran += 1;
        if let Ok(re) = EcmaRegex::new(&pattern) {
            wrong.push(format!(
                "{}: /{body}/{flags} was accepted ({re:?})",
                f.display()
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} accepted:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    // The pinned commit has 192 parse-negative files; most use the `u` flag.
    assert!(ran >= 140, "ran {ran}, skipped {skipped}");
    eprintln!("parse-negative: {ran} refused as expected, {skipped} skipped (not u mode)");
}

/// A JavaScript string literal at `s[0]` (`'` or `"`): its UTF-16 code units, and the bytes it took.
fn js_string(s: &str) -> Option<(Vec<u16>, usize)> {
    let mut it = s.char_indices().peekable();
    let (_, quote) = it.next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let mut out = Vec::new();
    let hex = |it: &mut std::iter::Peekable<std::str::CharIndices<'_>>, n: usize| -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = v * 16 + it.next()?.1.to_digit(16)?;
        }
        Some(v)
    };
    loop {
        let (i, c) = it.next()?;
        if c == quote {
            return Some((out, i + 1));
        }
        if c != '\\' {
            let mut buf = [0u16; 2];
            out.extend_from_slice(c.encode_utf16(&mut buf));
            continue;
        }
        let (_, e) = it.next()?;
        let cp = match e {
            'n' => 0x0A,
            'r' => 0x0D,
            't' => 0x09,
            'b' => 0x08,
            'f' => 0x0C,
            'v' => 0x0B,
            '0' if !it.peek().is_some_and(|(_, d)| d.is_ascii_digit()) => 0,
            'x' => hex(&mut it, 2)?,
            'u' => {
                if it.peek().map(|p| p.1) == Some('{') {
                    it.next();
                    let mut v = 0u32;
                    loop {
                        let (_, d) = it.next()?;
                        if d == '}' {
                            break;
                        }
                        v = v * 16 + d.to_digit(16)?;
                    }
                    v
                } else {
                    hex(&mut it, 4)?
                }
            }
            c if c.is_ascii_digit() => return None,
            c => c as u32,
        };
        if cp > 0xFFFF {
            let c = char::from_u32(cp)?;
            let mut buf = [0u16; 2];
            out.extend_from_slice(c.encode_utf16(&mut buf));
        } else {
            out.push(cp as u16);
        }
    }
}

/// One assertion line: the pattern, the subject and whether it must match.
fn assertion(line: &str) -> Option<(String, String, Vec<u16>, bool)> {
    let line = line.trim();
    let (rest, expect_prefix) = if let Some(r) = line.strip_prefix("assert(!") {
        (r, Some(false))
    } else if let Some(r) = line.strip_prefix("assert(") {
        (r, Some(true))
    } else {
        (line.strip_prefix("assert.sameValue(")?, None)
    };
    let (body, flags, n) = literal(rest)?;
    let rest = &rest[n..];
    let (rest, exec) = if let Some(r) = rest.strip_prefix(".test(") {
        (r, false)
    } else {
        (rest.strip_prefix(".exec(")?, true)
    };
    let (subject, n) = js_string(rest)?;
    let rest = rest[n..].strip_prefix(')')?;
    let expect = match expect_prefix {
        Some(e) if !exec && (rest.starts_with(')') || rest.starts_with(',')) => e,
        None => {
            let arg = rest.strip_prefix(',')?.trim_start();
            if exec {
                if !arg.starts_with("null)") {
                    return None;
                }
                false
            } else if arg.starts_with("true)") || arg.starts_with("true,") {
                true
            } else if arg.starts_with("false)") || arg.starts_with("false,") {
                false
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some((body, flags, subject, expect))
}

#[test]
fn single_assertions_hold() {
    let mut files = Vec::new();
    js_files(&regexp_dir(), &mut files);
    let (mut ran, mut surrogates) = (0, 0);
    let mut wrong = Vec::new();
    for f in &files {
        let text = fs::read_to_string(f).unwrap();
        let (front, code) = split(&text);
        if front.contains("negative:") {
            continue;
        }
        for line in code.lines() {
            let Some((body, flags, subject, expect)) = assertion(line) else {
                continue;
            };
            let Some(pattern) = with_flags(&body, &flags) else {
                continue;
            };
            let Ok(subject) = String::from_utf16(&subject) else {
                surrogates += 1;
                continue;
            };
            ran += 1;
            match EcmaRegex::new(&pattern).and_then(|re| re.is_match(&subject)) {
                Ok(got) if got == expect => {}
                got => wrong.push(format!(
                    "{}: /{body}/{flags} on {subject:?}: expected {expect}, got {got:?}",
                    f.display()
                )),
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    assert!(ran >= 40, "ran {ran}");
    eprintln!("assertions: {ran} hold, {surrogates} skipped (lone surrogates)");
}

/// The code points of a `buildString({ loneCodePoints: [...], ranges: [[a, b], ...] })` call, sorted, without
/// surrogates.
fn build_string(src: &str) -> Vec<u32> {
    let nums = |s: &str| -> Vec<u32> {
        s.split(|c: char| !c.is_ascii_alphanumeric())
            .filter_map(|t| t.strip_prefix("0x"))
            .map(|h| u32::from_str_radix(h, 16).unwrap())
            .collect()
    };
    let split = src.find("ranges").unwrap();
    let mut cps = nums(&src[src.find("loneCodePoints").unwrap()..split]);
    for pair in nums(&src[split..]).chunks(2) {
        cps.extend(pair[0]..=pair[1]);
    }
    cps.retain(|&c| !(0xD800..0xE000).contains(&c));
    cps.sort_unstable();
    cps.dedup();
    cps
}

fn string_of(cps: &[u32]) -> String {
    cps.iter().filter_map(|&c| char::from_u32(c)).collect()
}

/// The code points of `cps` that `re` (a `^…+$` pattern) doesn't match, found by halving the failing parts.
fn misses(re: &EcmaRegex, cps: &[u32], out: &mut Vec<u32>) {
    if cps.is_empty() || re.is_match(&string_of(cps)).unwrap() {
        return;
    }
    if cps.len() == 1 {
        out.push(cps[0]);
        return;
    }
    let (a, b) = cps.split_at(cps.len() / 2);
    misses(re, a, out);
    misses(re, b, out);
}

const CODE_POINTS: usize = 0x110000;

/// `first..last ; value` records of a UCD file: the range and the first field after it.
fn records(path: &Path) -> Vec<(u32, u32, String)> {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap().trim();
        let mut fields = line.split(';').map(str::trim);
        let (Some(cps), Some(value)) = (fields.next(), fields.next()) else {
            continue;
        };
        let (lo, hi) = cps.split_once("..").unwrap_or((cps, cps));
        out.push((
            u32::from_str_radix(lo, 16).unwrap(),
            u32::from_str_radix(hi, 16).unwrap(),
            value.to_string(),
        ));
    }
    out
}

/// One Unicode version's pinned property files, read for the properties test262 tests, as per-code-point tables.
struct Ucd {
    dir: PathBuf,
    /// General_Category short name of every code point.
    gc: Vec<String>,
    /// Script short name of every code point (`Zzzz` where `Scripts.txt` lists none).
    sc: Vec<String>,
    /// Script_Extensions where `ScriptExtensions.txt` lists them; elsewhere it is the Script.
    scx: BTreeMap<u32, Vec<String>>,
    /// `PropertyValueAliases.txt` records of `gc` and `sc`: the fields after the property, and the comment.
    aliases: Vec<(String, Vec<String>, String)>,
    /// Binary property records of the files that hold them.
    binary: Vec<(u32, u32, String)>,
}

impl Ucd {
    fn new(version: &str) -> Ucd {
        let dir = data().join("unicode").join(version).join("ucd");
        let text = fs::read_to_string(dir.join("PropertyValueAliases.txt")).unwrap();
        let aliases: Vec<(String, Vec<String>, String)> = text
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .filter_map(|l| {
                let (fields, comment) = l.split_once('#').unwrap_or((l, ""));
                let mut fs = fields.split(';').map(|f| f.trim().to_string());
                let prop = fs.next()?;
                (prop == "gc" || prop == "sc")
                    .then(|| (prop, fs.collect(), comment.trim().to_string()))
            })
            .collect();
        let long_to_short: BTreeMap<String, String> = aliases
            .iter()
            .filter(|(p, _, _)| p == "sc")
            .map(|(_, f, _)| (f[1].clone(), f[0].clone()))
            .collect();
        let mut gc = vec![String::new(); CODE_POINTS];
        for (lo, hi, v) in records(&dir.join("extracted/DerivedGeneralCategory.txt")) {
            for c in lo..=hi {
                gc[c as usize] = v.clone();
            }
        }
        let mut sc = vec!["Zzzz".to_string(); CODE_POINTS];
        for (lo, hi, v) in records(&dir.join("Scripts.txt")) {
            for c in lo..=hi {
                sc[c as usize] = long_to_short[&v].clone();
            }
        }
        let mut scx = BTreeMap::new();
        for (lo, hi, v) in records(&dir.join("ScriptExtensions.txt")) {
            let list: Vec<String> = v.split_whitespace().map(str::to_string).collect();
            for c in lo..=hi {
                scx.insert(c, list.clone());
            }
        }
        let mut binary = Vec::new();
        for file in [
            "PropList.txt",
            "DerivedCoreProperties.txt",
            "emoji/emoji-data.txt",
            "extracted/DerivedBinaryProperties.txt",
            "DerivedNormalizationProps.txt",
        ] {
            binary.extend(records(&dir.join(file)));
        }
        Ucd {
            dir,
            gc,
            sc,
            scx,
            aliases,
            binary,
        }
    }

    /// The short name of value `value` of property `prop` (`gc` or `sc`), and its record's comment.
    fn alias(&self, prop: &str, value: &str) -> (String, String) {
        let (_, f, c) = self
            .aliases
            .iter()
            .find(|(p, f, _)| p == prop && f.iter().any(|a| a == value))
            .unwrap_or_else(|| panic!("{}: no {prop} value {value}", self.dir.display()));
        (f[0].clone(), c.clone())
    }

    /// Which code points have the property test262's file name names (`Script_-_Latin`, `ASCII`, ...).
    fn property(&self, name: &str) -> Vec<bool> {
        let mut has = vec![false; CODE_POINTS];
        if let Some(value) = name.strip_prefix("General_Category_-_") {
            let (short, comment) = self.alias("gc", value);
            // A grouping value's comment lists its members: `L ; Letter # Ll | Lm | Lo | Lt | Lu`.
            let members: Vec<String> = if comment.contains('|') {
                comment.split('|').map(|s| s.trim().to_string()).collect()
            } else {
                vec![short]
            };
            for (c, v) in self.gc.iter().enumerate() {
                has[c] = members.contains(v);
            }
        } else if let Some(value) = name.strip_prefix("Script_Extensions_-_") {
            let (short, _) = self.alias("sc", value);
            for (c, h) in has.iter_mut().enumerate() {
                *h = match self.scx.get(&(c as u32)) {
                    Some(list) => list.contains(&short),
                    None => self.sc[c] == short,
                };
            }
        } else if let Some(value) = name.strip_prefix("Script_-_") {
            let (short, _) = self.alias("sc", value);
            for (c, v) in self.sc.iter().enumerate() {
                has[c] = *v == short;
            }
        } else {
            match name {
                "Any" => has.fill(true),
                "ASCII" => has[..0x80].fill(true),
                "Assigned" => {
                    for (c, v) in self.gc.iter().enumerate() {
                        has[c] = v != "Cn";
                    }
                }
                _ => {
                    let mut found = false;
                    for (lo, hi, v) in &self.binary {
                        if v == name {
                            found = true;
                            has[*lo as usize..=*hi as usize].fill(true);
                        }
                    }
                    assert!(found, "{}: no data for {name}", self.dir.display());
                }
            }
        }
        has
    }
}

/// What one property escape file gave: escapes checked, expected code points skipped as changed in Unicode
/// 18.0.0, escapes skipped because their set is only surrogates, and failures.
#[derive(Default)]
struct Outcome {
    escapes: usize,
    allowed: usize,
    surrogates: usize,
    wrong: Vec<String>,
}

fn property_file(f: &Path, versions: &OnceLock<(Ucd, Ucd)>) -> Outcome {
    let mut out = Outcome::default();
    let text = fs::read_to_string(f).unwrap();
    let name = f.file_stem().unwrap().to_str().unwrap().to_string();
    let mut sets: BTreeMap<String, (Vec<u32>, String)> = BTreeMap::new();
    let mut changed: Option<Vec<bool>> = None;
    let mut rest = split(&text).1;
    loop {
        let next = [rest.find("const "), rest.find("testPropertyEscapes(")]
            .into_iter()
            .flatten()
            .min();
        let Some(k) = next else { break };
        let at = &rest[k..];
        if let Some(decl) = at.strip_prefix("const ") {
            let var = decl.split_whitespace().next().unwrap().to_string();
            let end = decl.find("});").unwrap();
            let cps = build_string(&decl[..end]);
            let text = string_of(&cps);
            sets.insert(var, (cps, text));
            rest = &decl[end..];
            continue;
        }
        let call = at["testPropertyEscapes(".len()..].trim_start();
        let (body, flags, n) = literal(call).unwrap();
        let var = call[n..]
            .trim_start_matches([',', ' ', '\n'])
            .split(',')
            .next()
            .unwrap()
            .trim();
        rest = &call[n..];
        let (expected, subject) = &sets[var];
        if expected.is_empty() {
            // Only surrogates (`\p{Cs}`), which a Rust string can't hold.
            out.surrogates += 1;
            continue;
        }
        out.escapes += 1;
        let pattern = with_flags(&body, &flags).unwrap();
        let re = match EcmaRegex::new(&pattern) {
            Ok(re) => re,
            Err(e) => {
                out.wrong
                    .push(format!("{name}: /{body}/{flags} refused: {e}"));
                continue;
            }
        };
        if re.is_match(subject).unwrap() {
            continue;
        }
        // A miss is allowed only where the property changed between Unicode 17.0.0 and 18.0.0: without those code
        // points, the pattern must match the whole string.
        let changed = changed.get_or_insert_with(|| {
            let (u17, u18) = versions.get_or_init(|| (Ucd::new("17.0.0"), Ucd::new("18.0.0")));
            let (a, b) = (u17.property(&name), u18.property(&name));
            a.iter().zip(&b).map(|(x, y)| x != y).collect()
        });
        let unchanged: Vec<u32> = expected
            .iter()
            .copied()
            .filter(|&c| !changed[c as usize])
            .collect();
        out.allowed += expected.len() - unchanged.len();
        if !unchanged.is_empty() && !re.is_match(&string_of(&unchanged)).unwrap() {
            let mut missed = Vec::new();
            misses(&re, &unchanged, &mut missed);
            out.wrong.push(format!(
                "{name}: /{body}/{flags} misses {} code points unchanged since Unicode 17.0.0: {}",
                missed.len(),
                missed
                    .iter()
                    .take(20)
                    .map(|c| format!("U+{c:04X}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
    }
    out
}

#[test]
fn property_escapes_match_unicode() {
    let dir = regexp_dir().join("property-escapes/generated");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "js"))
        .collect();
    files.sort();
    assert!(files.len() >= 400, "{} files", files.len());
    // The files are independent; check them on every core.
    let versions = OnceLock::new();
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let next = AtomicUsize::new(0);
    let total = Mutex::new(Outcome::default());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    let Some(f) = files.get(k) else { break };
                    let o = property_file(f, &versions);
                    let mut t = total.lock().unwrap();
                    t.escapes += o.escapes;
                    t.allowed += o.allowed;
                    t.surrogates += o.surrogates;
                    t.wrong.extend(o.wrong);
                }
            });
        }
    });
    let mut t = total.into_inner().unwrap();
    t.wrong.sort();
    assert!(
        t.wrong.is_empty(),
        "{} wrong:\n{}",
        t.wrong.len(),
        t.wrong.join("\n")
    );
    assert!(t.escapes >= 1500, "{} escapes", t.escapes);
    eprintln!(
        "property escapes: {} checked over {} files ({} skipped: surrogates only); {} expected code points skipped \
         as changed in Unicode 18.0.0",
        t.escapes,
        files.len(),
        t.surrogates,
        t.allowed
    );
}
