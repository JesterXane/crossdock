//! FSST, the Fast Static Symbol Table (Boncz, Neumann and Leis, "FSST: Fast Random Access String Compression",
//! PVLDB 13(11): 2649–2661, 2020).
//!
//! A **symbol table** holds up to 255 symbols of 1 to 8 bytes; code `c` (0 to 254) stands for symbol `c`, and code
//! 255 is the escape: the byte after it is copied as is (§3, §3.2). A string is compressed on its own, by replacing,
//! at each position, the longest symbol that matches with its code, or escaping the byte if none does (§3.3,
//! Algorithm 2). Because the table never changes, any one string decodes without the others (§3).
//!
//! The table is built bottom-up as §4.2 and §4.3 (Algorithm 3) describe: five generations, each of which compresses
//! a sample with the current table while counting how often each code and each pair of successive codes occurs,
//! then keeps the 255 candidates with the highest apparent gain (length times count). The candidates are every
//! single byte, every symbol of the previous generation and every concatenation of two successive codes, cut to 8
//! bytes. Following §4.4 the sample is at most 16 KB, and each generation uses a growing share of it, from 6% in the
//! first to 100% in the fifth.
//!
//! Decisions the paper leaves open (each recorded in the report for approval):
//! - candidates with the same bytes add their gains; ties in gain go to the lexicographically smaller symbol;
//! - the sample is the strings at evenly spaced positions of the input, in order, until 16 KB is reached.

use std::collections::HashMap;

/// The escape code.
pub const ESCAPE: u8 = 255;
/// The most symbols a table holds.
pub const MAX_SYMBOLS: usize = 255;
/// The longest symbol, in bytes.
pub const MAX_SYMBOL_LEN: usize = 8;
/// The sample size the table is built from, at most (§4.4).
pub const SAMPLE_BYTES: usize = 16 * 1024;
/// The number of generations (§4.4).
pub const GENERATIONS: usize = 5;

/// A symbol table: up to 255 symbols of 1 to 8 bytes; symbol `c` has code `c`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SymbolTable {
    symbols: Vec<Vec<u8>>,
    /// For each first byte, the codes of the symbols starting with it, longest first.
    by_first: Vec<Vec<u8>>,
}

impl SymbolTable {
    /// A table of `symbols` (at most 255, each 1 to 8 bytes, all different), or `None` if they break those rules.
    pub fn new(symbols: Vec<Vec<u8>>) -> Option<SymbolTable> {
        if symbols.len() > MAX_SYMBOLS
            || symbols
                .iter()
                .any(|s| s.is_empty() || s.len() > MAX_SYMBOL_LEN)
        {
            return None;
        }
        let mut by_first: Vec<Vec<u8>> = vec![Vec::new(); 256];
        for (code, s) in symbols.iter().enumerate() {
            if by_first[s[0] as usize]
                .iter()
                .any(|&c| symbols[c as usize] == *s)
            {
                return None;
            }
            by_first[s[0] as usize].push(code as u8);
        }
        for list in &mut by_first {
            list.sort_by(|&a, &b| {
                symbols[b as usize]
                    .len()
                    .cmp(&symbols[a as usize].len())
                    .then(a.cmp(&b))
            });
        }
        Some(SymbolTable { symbols, by_first })
    }

    /// The symbols, by code.
    pub fn symbols(&self) -> &[Vec<u8>] {
        &self.symbols
    }

    /// The code of the longest symbol that `text` starts with, and its length. `text` is not empty.
    #[inline]
    fn longest(&self, text: &[u8]) -> Option<(u8, usize)> {
        self.by_first[text[0] as usize].iter().find_map(|&c| {
            let s = &self.symbols[c as usize];
            text.starts_with(s).then_some((c, s.len()))
        })
    }

    /// Compresses one string, appending the codes to `out` (Algorithm 2).
    pub fn encode_into(&self, mut text: &[u8], out: &mut Vec<u8>) {
        while !text.is_empty() {
            match self.longest(text) {
                Some((code, len)) => {
                    out.push(code);
                    text = &text[len..];
                }
                None => {
                    out.extend_from_slice(&[ESCAPE, text[0]]);
                    text = &text[1..];
                }
            }
        }
    }

    /// Decompresses one string's codes, appending the bytes to `out`. A code with no symbol, or an escape at the end,
    /// is refused with its offset in `codes`.
    pub fn decode_into(&self, codes: &[u8], out: &mut Vec<u8>) -> Result<(), usize> {
        let mut i = 0;
        while i < codes.len() {
            let c = codes[i];
            if c == ESCAPE {
                out.push(*codes.get(i + 1).ok_or(i)?);
                i += 2;
            } else {
                out.extend_from_slice(self.symbols.get(c as usize).ok_or(i)?);
                i += 1;
            }
        }
        Ok(())
    }
}

/// The training sample: whole strings from evenly spaced positions, in order, until [`SAMPLE_BYTES`] is reached.
pub fn sample<'a>(strings: &[&'a [u8]]) -> Vec<&'a [u8]> {
    let total: usize = strings.iter().map(|s| s.len()).sum();
    if total <= SAMPLE_BYTES {
        return strings.to_vec();
    }
    // Take every k-th string, k chosen so that the strings taken hold about SAMPLE_BYTES.
    let step = total.div_ceil(SAMPLE_BYTES).max(1);
    let mut out = Vec::new();
    let mut bytes = 0;
    for s in strings.iter().step_by(step) {
        if bytes >= SAMPLE_BYTES {
            break;
        }
        bytes += s.len();
        out.push(*s);
    }
    out
}

/// Builds a symbol table for `strings` (§4.3, Algorithm 3, on the sample of §4.4).
pub fn build(strings: &[&[u8]]) -> SymbolTable {
    let sample = sample(strings);
    let mut table = SymbolTable::new(Vec::new()).expect("the empty table is valid");
    for generation in 1..=GENERATIONS {
        // 6% of the sample in the first generation, growing linearly to 100% in the last.
        let share = 6 + (100 - 6) * (generation - 1) / (GENERATIONS - 1);
        let take = (sample.len() * share).div_ceil(100);
        let (count1, count2) = compress_count(&table, &sample[..take]);
        table = make_table(&table, &count1, &count2);
    }
    table
}

/// A code in the counting pass: 0 to 255 is that byte escaped (a pseudo-symbol), 256 + c is symbol c.
type Code = u16;

fn symbol_bytes(table: &SymbolTable, code: Code) -> Vec<u8> {
    if code < 256 {
        vec![code as u8]
    } else {
        table.symbols[code as usize - 256].clone()
    }
}

/// Compresses `sample` with `table`, counting each code and each pair of successive codes (Algorithm 3,
/// `compressCount`). Where a real symbol matched, its first byte alone is counted too, so that single bytes and
/// one-byte extensions stay candidates (§4.2, footnote 2).
fn compress_count(
    table: &SymbolTable,
    sample: &[&[u8]],
) -> (HashMap<Code, u64>, HashMap<(Code, Code), u64>) {
    let mut count1: HashMap<Code, u64> = HashMap::new();
    let mut count2: HashMap<(Code, Code), u64> = HashMap::new();
    for text in sample {
        let mut pos = 0;
        let mut prev: Option<Code> = None;
        while pos < text.len() {
            let (code, len) = match table.longest(&text[pos..]) {
                Some((c, len)) => (256 + Code::from(c), len),
                None => (Code::from(text[pos]), 1),
            };
            *count1.entry(code).or_default() += 1;
            if let Some(p) = prev {
                *count2.entry((p, code)).or_default() += 1;
            }
            if code >= 256 {
                let byte = Code::from(text[pos]);
                *count1.entry(byte).or_default() += 1;
                if let Some(p) = prev {
                    *count2.entry((p, byte)).or_default() += 1;
                }
            }
            prev = Some(code);
            pos += len;
        }
    }
    (count1, count2)
}

/// The next generation: the 255 candidates with the highest apparent gain (Algorithm 3, `makeTable`).
fn make_table(
    table: &SymbolTable,
    count1: &HashMap<Code, u64>,
    count2: &HashMap<(Code, Code), u64>,
) -> SymbolTable {
    let mut gains: HashMap<Vec<u8>, u64> = HashMap::new();
    for (&code, &n) in count1 {
        let s = symbol_bytes(table, code);
        *gains.entry(s.clone()).or_default() += s.len() as u64 * n;
    }
    for (&(a, b), &n) in count2 {
        let mut s = symbol_bytes(table, a);
        s.extend_from_slice(&symbol_bytes(table, b));
        s.truncate(MAX_SYMBOL_LEN);
        *gains.entry(s.clone()).or_default() += s.len() as u64 * n;
    }
    let mut ranked: Vec<(Vec<u8>, u64)> = gains.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(MAX_SYMBOLS);
    SymbolTable::new(ranked.into_iter().map(|(s, _)| s).collect())
        .expect("candidates are distinct and 1 to 8 bytes")
}

/// An FSST-compressed column of byte strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fsst {
    pub table: SymbolTable,
    /// The codes of every string, one string after another.
    pub codes: Vec<u8>,
    /// The exclusive end of each string's codes in `codes`.
    pub ends: Vec<u64>,
}

/// Compresses `strings` with a table built from them.
pub fn encode(strings: &[&[u8]]) -> Fsst {
    let table = build(strings);
    let mut codes = Vec::new();
    let mut ends = Vec::with_capacity(strings.len());
    for s in strings {
        table.encode_into(s, &mut codes);
        ends.push(codes.len() as u64);
    }
    Fsst { table, codes, ends }
}

/// String `i` of `f` (random access, §6.2), or an error with the offset of the bad code in `f.codes`.
pub fn get(f: &Fsst, i: usize) -> Option<Result<Vec<u8>, usize>> {
    let end = *f.ends.get(i)? as usize;
    let start = if i == 0 { 0 } else { f.ends[i - 1] as usize };
    let mut out = Vec::new();
    Some(
        f.table
            .decode_into(&f.codes[start..end], &mut out)
            .map(|_| out)
            .map_err(|o| start + o),
    )
}

/// Every string of `f`.
pub fn decode(f: &Fsst) -> Result<Vec<Vec<u8>>, usize> {
    (0..f.ends.len())
        .map(|i| get(f, i).expect("i is in range"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<&[u8]> {
        text.lines().map(str::as_bytes).collect()
    }

    #[test]
    fn urls_compress_and_round_trip() {
        let mut corpus = String::new();
        for i in 0..2000 {
            corpus.push_str(&format!("http://www.example{}.org/page/{}\n", i % 17, i));
        }
        let strings = lines(&corpus);
        let f = encode(&strings);
        let raw: usize = strings.iter().map(|s| s.len()).sum();
        assert!(
            f.codes.len() * 3 < raw,
            "{} codes for {raw} bytes",
            f.codes.len()
        );
        let back = decode(&f).unwrap();
        assert_eq!(back.len(), strings.len());
        assert!(back.iter().zip(&strings).all(|(a, b)| a == b));
        assert!(f.table.symbols().len() <= MAX_SYMBOLS);
        assert!(f.table.symbols().iter().all(|s| (1..=8).contains(&s.len())));
    }

    #[test]
    fn unseen_bytes_escape_and_empty_strings_are_fine() {
        let table = SymbolTable::new(vec![b"ab".to_vec(), b"a".to_vec()]).unwrap();
        let mut out = Vec::new();
        table.encode_into(b"abaz\xff", &mut out);
        assert_eq!(out, vec![0, 1, ESCAPE, b'z', ESCAPE, 0xff]);
        let mut back = Vec::new();
        table.decode_into(&out, &mut back).unwrap();
        assert_eq!(back, b"abaz\xff");
        let f = encode(&[b"".as_slice(), b"", b"x"]);
        assert_eq!(
            decode(&f).unwrap(),
            vec![b"".to_vec(), b"".to_vec(), b"x".to_vec()]
        );
    }

    #[test]
    fn bad_codes_are_refused_with_their_offset() {
        let table = SymbolTable::new(vec![b"q".to_vec()]).unwrap();
        let mut out = Vec::new();
        assert_eq!(table.decode_into(&[0, 7], &mut out), Err(1));
        assert_eq!(table.decode_into(&[0, ESCAPE], &mut out), Err(1));
    }

    #[test]
    fn invalid_tables_are_refused() {
        assert!(SymbolTable::new(vec![Vec::new()]).is_none());
        assert!(SymbolTable::new(vec![vec![1; 9]]).is_none());
        assert!(SymbolTable::new(vec![b"a".to_vec(), b"a".to_vec()]).is_none());
        assert!(SymbolTable::new((0..256).map(|b| vec![b as u8, 0]).collect()).is_none());
    }

    #[test]
    fn the_longest_symbol_wins() {
        let table =
            SymbolTable::new(vec![b"h".to_vec(), b"http://w".to_vec(), b"ht".to_vec()]).unwrap();
        let mut out = Vec::new();
        table.encode_into(b"http://www", &mut out);
        assert_eq!(out, vec![1, ESCAPE, b'w', ESCAPE, b'w']);
    }

    #[test]
    fn building_is_deterministic() {
        let corpus: String = (0..500)
            .map(|i| format!("name{} street {}\n", i % 31, i % 7))
            .collect();
        let s = lines(&corpus);
        assert_eq!(build(&s), build(&s));
    }
}
