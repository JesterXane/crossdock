//! Rule 18 step 5: every design answers exactly what the flat property values say, for every code point
//! (U+0000 to U+10FFFF), and every fold of a corpus gives the same checksum.
#![forbid(unsafe_code)]

use crossdb_unicode_tables::corpus;
use crossdb_unicode_tables::designs::{
    BlockCached, Combined, CpTrieFast, CpTrieSmall, Design, Flat, MultiStage, Record, SimdBatched,
    Table, Utf8Driven,
};
use crossdb_unicode_tables::props::{self, Property};
use std::sync::OnceLock;

fn properties() -> &'static [Property] {
    static P: OnceLock<Vec<Property>> = OnceLock::new();
    P.get_or_init(|| props::all().expect("pinned UCD data"))
}

/// A corpus with every code point class the designs special-case: ASCII, 2-, 3- and 4-byte UTF-8, and code points
/// past every table's high cutoff.
fn sample() -> String {
    let mut s = String::from(
        "ASCII text, Ünïcödé, Ελληνικά, Кириллица, עברית, العربية, हिन्दी, 中文, 한국어, ",
    );
    s.extend([
        '\u{7FF}',
        '\u{800}',
        '\u{FFFF}',
        '\u{10000}',
        '\u{1F468}',
        '\u{E0001}',
        '\u{10FFFF}',
    ]);
    let mut rng = corpus::SplitMix64::new(7);
    let assigned = corpus::assigned().expect("UnicodeData.txt");
    for _ in 0..20_000 {
        s.push(assigned[rng.below(assigned.len())]);
    }
    s
}

fn check_table(design: &str, p: &Property, t: &dyn Table, text: &str, cps: &[u32]) {
    for (c, &want) in p.values.iter().enumerate() {
        let got = t.get(c as u32);
        assert_eq!(got, want, "{design} {}: U+{c:04X}", p.name);
    }
    let want: u64 = cps.iter().fold(0u64, |a, &c| {
        a.wrapping_add(u64::from(p.values[c as usize]))
    });
    assert_eq!(t.fold_cps(cps), want, "{design} {}: fold_cps", p.name);
    assert_eq!(t.fold_text(text), want, "{design} {}: fold_text", p.name);
}

fn check_design<D: Design>() {
    let ps = properties();
    let text = sample();
    let cps = corpus::code_points(&text);
    let c = Combined::<D>::build(ps);
    for (p, t) in ps.iter().zip(c.tables()) {
        check_table(D::NAME, p, t, &text, &cps);
    }
    let want: u64 = cps
        .iter()
        .map(|&c| {
            ps.iter()
                .map(|p| u64::from(p.values[c as usize]))
                .sum::<u64>()
        })
        .fold(0u64, u64::wrapping_add);
    assert_eq!(c.fold_cps(&cps), want, "{}: combined fold_cps", D::NAME);
    assert_eq!(c.fold_text(&text), want, "{}: combined fold_text", D::NAME);
}

#[test]
fn flat() {
    check_design::<Flat>();
}

#[test]
fn codepointtrie_fast() {
    check_design::<CpTrieFast>();
}

#[test]
fn codepointtrie_small() {
    check_design::<CpTrieSmall>();
}

#[test]
fn multi_stage() {
    check_design::<MultiStage>();
}

#[test]
fn block_cache() {
    check_design::<BlockCached>();
}

#[test]
fn utf8_driven() {
    check_design::<Utf8Driven>();
    let ps = properties();
    let text = sample();
    let c = Combined::<Utf8Driven>::build(ps);
    assert_eq!(c.fold_utf8(&text), c.fold_text(&text), "combined fold_utf8");
}

#[test]
fn combined_record() {
    let ps = properties();
    let text = sample();
    let cps = corpus::code_points(&text);
    let r = Record::build(ps);
    macro_rules! each {
        ($($i:literal)*) => {$(
            check_table(Record::NAME, &ps[$i], &r.property::<$i>(), &text, &cps);
        )*};
    }
    each!(0 1 2 3 4 5 6 7 8 9);
    let flat = Combined::<Flat>::build(ps);
    assert_eq!(r.fold_cps(&cps), flat.fold_cps(&cps));
    assert_eq!(r.fold_text(&text), flat.fold_text(&text));
}

#[test]
fn simd_batches() {
    check_design::<SimdBatched>();
    let ps = properties();
    let text = sample();
    let c = Combined::<SimdBatched>::build(ps);
    let cps = corpus::code_points(&text);
    assert_eq!(
        c.fold_cps_batched(&cps),
        c.fold_cps(&cps),
        "combined fold_cps_batched"
    );
    assert_eq!(
        c.fold_batched(&text),
        c.fold_text(&text),
        "combined fold_batched"
    );
}
