//! The benchmark corpora of spike JAM-942, generated from a recorded seed and [`GENERATOR_VERSION`].
//!
//! The text comes from CLDR 49's exemplar characters for every locale CLDR rates "modern"
//! (`common/properties/coverageLevels.txt`). A sentence is drawn from one locale, chosen with equal probability:
//!
//! - 3 to 15 words, separated by U+0020;
//! - a word is 1 to 8 elements of the locale's main exemplar set (an element may be a multi-character string such
//!   as `{ch}`); one word in 10 is instead 1 to 4 elements of its `numbers` set, when it has one;
//! - after a word, with probability 1/8, one element of the locale's `punctuation` set;
//! - the sentence ends with an element of the `punctuation` set (`.` if the locale has none), then U+0020.
//!
//! Sentences are appended until the text reaches the target size. Every draw comes from [`SplitMix64`], so a seed
//! and the generator version reproduce the corpus byte for byte.

use crate::props::data_dir;
use std::collections::BTreeMap;

/// Bump when any rule above changes, so recorded results name the generator that made their corpus.
pub const GENERATOR_VERSION: u32 = 1;

/// SplitMix64 (Steele, Lea and Flood, "Fast Splittable Pseudorandom Number Generators", OOPSLA 2014).
pub struct SplitMix64(u64);

impl SplitMix64 {
    pub fn new(seed: u64) -> SplitMix64 {
        SplitMix64(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A value in `0..n` (`n` > 0), by Lemire's multiply-and-shift; its bias is below 2^-32 for the small `n` used.
    pub fn below(&mut self, n: usize) -> usize {
        ((u128::from(self.next_u64()) * n as u128) >> 64) as usize
    }
}

/// A locale's exemplar sets: each element is one or more characters.
#[derive(Clone, Debug, Default)]
pub struct Exemplars {
    pub main: Vec<String>,
    pub numbers: Vec<String>,
    pub punctuation: Vec<String>,
}

/// The locales CLDR 49 rates `modern`, sorted.
pub fn modern_locales() -> Result<Vec<String>, String> {
    let path = data_dir().join("cldr/49/common/properties/coverageLevels.txt");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out: Vec<String> = text
        .lines()
        .filter_map(|l| {
            let mut f = l.split(';').map(str::trim);
            let (locale, level) = (f.next()?, f.next()?);
            (!l.starts_with('#') && level == "modern").then(|| locale.to_string())
        })
        .collect();
    out.sort();
    Ok(out)
}

fn unescape_xml(s: &str) -> Result<String, String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let end = rest[i..]
            .find(';')
            .ok_or_else(|| format!("unterminated entity in {s:?}"))?;
        out.push(match &rest[i + 1..i + end] {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            e => return Err(format!("unknown entity &{e};")),
        });
        rest = &rest[i + end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Parses a UnicodeSet of the form CLDR uses for exemplars (UTS 35 Part 1, "Unicode Sets"): `[...]` with single
/// characters, ranges `a-z`, strings `{ch}`, and the escapes `\uXXXX`, `\U00XXXXXX`, `\x{X...}` and `\c` (a quoted
/// character). Anything else (property syntax, nested sets, set operations) is an error, not a guess.
pub fn parse_unicode_set(s: &str) -> Result<Vec<String>, String> {
    let s = s.trim();
    let inner = s
        .strip_prefix('[')
        .and_then(|r| r.strip_suffix(']'))
        .ok_or_else(|| format!("not a [set]: {s:?}"))?;
    let chars: Vec<char> = inner.chars().collect();
    let mut i = 0;
    let mut out: Vec<String> = Vec::new();
    let mut prev: Option<char> = None;
    let one = |chars: &[char], i: &mut usize| -> Result<char, String> {
        let c = chars[*i];
        *i += 1;
        if c != '\\' {
            return Ok(c);
        }
        let e = *chars.get(*i).ok_or("trailing backslash")?;
        *i += 1;
        let hexn = |chars: &[char], i: &mut usize, n: usize| -> Result<char, String> {
            let h: String = chars
                .get(*i..*i + n)
                .ok_or("short escape")?
                .iter()
                .collect();
            *i += n;
            if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("bad escape \\{e}{h}"));
            }
            let v = u32::from_str_radix(&h, 16).map_err(|x| x.to_string())?;
            char::from_u32(v).ok_or_else(|| format!("not a scalar value: {h}"))
        };
        match e {
            'u' => hexn(chars, i, 4),
            'U' => hexn(chars, i, 8),
            'x' => {
                if chars.get(*i) != Some(&'{') {
                    return Err("\\x without {".into());
                }
                let end = chars[*i..]
                    .iter()
                    .position(|&c| c == '}')
                    .ok_or("unterminated \\x{")?;
                let n = end - 1;
                *i += 1;
                let c = hexn(chars, i, n)?;
                *i += 1;
                Ok(c)
            }
            c if !c.is_ascii_alphanumeric() => Ok(c),
            c => Err(format!("unknown escape \\{c}")),
        }
    };
    while i < chars.len() {
        match chars[i] {
            c if c.is_whitespace() => i += 1,
            '[' | ']' | '$' | '&' => {
                return Err(format!("unsupported set syntax {:?} in {s:?}", chars[i]));
            }
            '{' => {
                let mut st = String::new();
                i += 1;
                while chars.get(i) != Some(&'}') {
                    if i >= chars.len() {
                        return Err(format!("unterminated string in {s:?}"));
                    }
                    st.push(one(&chars, &mut i)?);
                }
                i += 1;
                out.push(st);
                prev = None;
            }
            '-' if prev.is_some() && i + 1 < chars.len() => {
                i += 1;
                let from = prev.take().expect("checked");
                let to = one(&chars, &mut i)?;
                if to < from {
                    return Err(format!("reversed range {from}-{to}"));
                }
                // `from` is already in the set.
                for c in (from as u32 + 1)..=(to as u32) {
                    if let Some(c) = char::from_u32(c) {
                        out.push(c.to_string());
                    }
                }
            }
            _ => {
                let c = one(&chars, &mut i)?;
                out.push(c.to_string());
                prev = Some(c);
            }
        }
    }
    Ok(out)
}

/// The exemplar sets of `locale`: its `common/main/<locale>.xml`, with every set it lacks or marks `↑↑↑` (CLDR's
/// "inherit" marker, UTS 35 Part 1, "Inheritance and Validity") taken from its parent locale, recursively.
pub fn exemplars(locale: &str) -> Result<Exemplars, String> {
    let get = |kind: &str| -> Result<Vec<String>, String> {
        let mut l = locale.to_string();
        loop {
            match own_exemplars(&l)?.remove(kind) {
                Some(Some(set)) => return Ok(set),
                _ if l == "root" => return Ok(Vec::new()),
                _ => l = parent(&l)?,
            }
        }
    };
    let main = get("main")?;
    if main.is_empty() {
        return Err(format!("{locale}: no main exemplarCharacters"));
    }
    Ok(Exemplars {
        main,
        numbers: get("numbers")?,
        punctuation: get("punctuation")?,
    })
}

/// `locale`'s parent: CLDR's explicit `parentLocales` (the default list, not a component's), else truncation of the
/// last subtag, else `root` (UTS 35 Part 1, "Locale Inheritance and Matching").
fn parent(locale: &str) -> Result<String, String> {
    let path = data_dir().join("cldr/49/common/supplemental/supplementalData.xml");
    let xml = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut rest = xml.as_str();
    while let Some(i) = rest.find("<parentLocales") {
        rest = &rest[i..];
        let end = rest
            .find("</parentLocales>")
            .ok_or("unterminated parentLocales")?;
        let block = &rest[..end];
        let head = &block[..block.find('>').ok_or("bad parentLocales")?];
        if !head.contains("component=") {
            for entry in block.split("<parentLocale ").skip(1) {
                let attr = |name: &str| {
                    entry
                        .split(&format!("{name}=\""))
                        .nth(1)
                        .and_then(|v| v.split('"').next())
                };
                if let (Some(p), Some(ls)) = (attr("parent"), attr("locales"))
                    && ls.split_whitespace().any(|l| l == locale)
                {
                    return Ok(p.to_string());
                }
            }
        }
        rest = &rest[end..];
    }
    Ok(match locale.rsplit_once('_') {
        Some((p, _)) => p.to_string(),
        None => "root".to_string(),
    })
}

/// The exemplar sets `common/main/<locale>.xml` states itself, by type: `Some(set)`, or `None` for `↑↑↑`.
fn own_exemplars(locale: &str) -> Result<BTreeMap<String, Option<Vec<String>>>, String> {
    let path = data_dir().join(format!("cldr/49/common/main/{locale}.xml"));
    let xml = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if xml.starts_with("version https://git-lfs") {
        return Err(format!(
            "{} is a Git LFS pointer: run `git lfs pull`",
            path.display()
        ));
    }
    let mut sets = BTreeMap::new();
    let mut rest = xml.as_str();
    while let Some(i) = rest.find("<exemplarCharacters") {
        rest = &rest[i + "<exemplarCharacters".len()..];
        let close = rest.find('>').ok_or("unterminated tag")?;
        let attrs = &rest[..close];
        if attrs.ends_with('/') {
            rest = &rest[close..];
            continue;
        }
        let kind = attrs
            .split("type=\"")
            .nth(1)
            .and_then(|t| t.split('"').next())
            .unwrap_or("main")
            .to_string();
        let body_end = rest
            .find("</exemplarCharacters>")
            .ok_or("unterminated exemplarCharacters")?;
        let body = unescape_xml(&rest[close + 1..body_end])?;
        // Alternates (`alt=`) are skipped; the first set of each type is the one used.
        if !attrs.contains("alt=") && !sets.contains_key(&kind) {
            let set = if body.trim() == "↑↑↑" {
                None
            } else {
                Some(parse_unicode_set(&body).map_err(|e| format!("{locale} {kind}: {e}"))?)
            };
            sets.insert(kind, set);
        }
        rest = &rest[body_end..];
    }
    Ok(sets)
}

fn pick<'a>(rng: &mut SplitMix64, set: &'a [String]) -> &'a str {
    &set[rng.below(set.len())]
}

/// Appends one sentence of `ex` to `out`.
pub fn sentence(rng: &mut SplitMix64, ex: &Exemplars, out: &mut String) {
    let words = 3 + rng.below(13);
    for w in 0..words {
        if !ex.numbers.is_empty() && rng.below(10) == 0 {
            for _ in 0..1 + rng.below(4) {
                out.push_str(pick(rng, &ex.numbers));
            }
        } else {
            for _ in 0..1 + rng.below(8) {
                out.push_str(pick(rng, &ex.main));
            }
        }
        if w + 1 < words {
            if !ex.punctuation.is_empty() && rng.below(8) == 0 {
                out.push_str(pick(rng, &ex.punctuation));
            }
            out.push(' ');
        }
    }
    if ex.punctuation.is_empty() {
        out.push('.');
    } else {
        out.push_str(pick(rng, &ex.punctuation));
    }
    out.push(' ');
}

/// Sentences from the given locales (each sentence's locale drawn by `choose`), until `target` bytes.
pub fn generate(
    seed: u64,
    target: usize,
    locales: &[(String, Exemplars)],
    mut choose: impl FnMut(&mut SplitMix64) -> usize,
) -> String {
    let mut rng = SplitMix64::new(seed);
    let mut out = String::with_capacity(target + 256);
    while out.len() < target {
        let i = choose(&mut rng);
        sentence(&mut rng, &locales[i].1, &mut out);
    }
    out
}

/// The exemplars of every modern locale, sorted by locale.
pub fn modern_exemplars() -> Result<Vec<(String, Exemplars)>, String> {
    modern_locales()?
        .into_iter()
        .map(|l| exemplars(&l).map(|e| (l, e)))
        .collect()
}

/// The primary corpus: every sentence from a modern locale chosen with equal probability.
pub fn mixed(seed: u64, target: usize, locales: &[(String, Exemplars)]) -> String {
    let n = locales.len();
    generate(seed, target, locales, |r| r.below(n))
}

/// ASCII-heavy text: 9 sentences in 10 from `en`, the rest from any modern locale.
pub fn ascii_heavy(seed: u64, target: usize, locales: &[(String, Exemplars)]) -> String {
    let en = locales
        .iter()
        .position(|(l, _)| l == "en")
        .expect("en is a modern locale");
    let n = locales.len();
    generate(seed, target, locales, |r| {
        if r.below(10) < 9 { en } else { r.below(n) }
    })
}

/// One script's text: every sentence from `locale`.
pub fn single(seed: u64, target: usize, locales: &[(String, Exemplars)], locale: &str) -> String {
    let i = locales
        .iter()
        .position(|(l, _)| l == locale)
        .unwrap_or_else(|| panic!("{locale} is not a modern locale"));
    generate(seed, target, locales, |_| i)
}

/// The scripts of the single-script workload and the locale each one's text comes from.
pub const SCRIPTS: [(&str, &str); 16] = [
    ("Latin", "en"),
    ("Cyrillic", "ru"),
    ("Greek", "el"),
    ("Arabic", "ar"),
    ("Hebrew", "he"),
    ("Devanagari", "hi"),
    ("Bengali", "bn"),
    ("Tamil", "ta"),
    ("Thai", "th"),
    ("Han", "zh"),
    ("Japanese", "ja"),
    ("Hangul", "ko"),
    ("Ethiopic", "am"),
    ("Georgian", "ka"),
    ("Armenian", "hy"),
    ("Khmer", "km"),
];

/// Code points drawn uniformly from every assigned code point (General_Category not Cn), surrogates excluded,
/// until `target` bytes of UTF-8.
pub fn uniform_assigned(seed: u64, target: usize) -> Result<String, String> {
    let assigned = assigned()?;
    let mut rng = SplitMix64::new(seed);
    let mut out = String::with_capacity(target + 4);
    while out.len() < target {
        out.push(assigned[rng.below(assigned.len())]);
    }
    Ok(out)
}

/// Every assigned code point, from `UnicodeData.txt` (ranges are given by `<..., First>` and `<..., Last>`).
pub fn assigned() -> Result<Vec<char>, String> {
    let path = data_dir()
        .join("unicode")
        .join(crossdb_unicode::UNICODE_VERSION)
        .join("ucd/UnicodeData.txt");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::new();
    let mut first: Option<u32> = None;
    for line in text.lines().filter(|l| !l.is_empty()) {
        let f: Vec<&str> = line.split(';').collect();
        let cp = u32::from_str_radix(f[0], 16).map_err(|e| format!("{line}: {e}"))?;
        if f[1].ends_with(", First>") {
            first = Some(cp);
            continue;
        }
        let from = if f[1].ends_with(", Last>") {
            first
                .take()
                .ok_or_else(|| format!("Last without First: {line}"))?
        } else {
            cp
        };
        out.extend((from..=cp).filter_map(char::from_u32));
    }
    Ok(out)
}

/// The code points of `text`, decoded once, for the lookups that run over code points.
pub fn code_points(text: &str) -> Vec<u32> {
    text.chars().map(|c| c as u32).collect()
}
