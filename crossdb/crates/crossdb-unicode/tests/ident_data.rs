//! Checks `ident::is_id_start`, `is_id_continue`, `is_xid_start`, `is_xid_continue` and `is_pc` against the UCD
//! files directly, for every code point from U+0000 to U+10FFFF: `ID_Start`, `ID_Continue`, `XID_Start` and
//! `XID_Continue` in `DerivedCoreProperties.txt`, and General_Category `Pc` in `UnicodeData.txt`. The files are
//! parsed here on their own, not through `crossdb-ucdgen`.
#![forbid(unsafe_code)]

use std::path::PathBuf;

use crossdb_unicode::ident::{is_id_continue, is_id_start, is_pc, is_xid_continue, is_xid_start};

const CODE_POINTS: usize = 0x11_0000;

fn ucd(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/unicode")
        .join(crossdb_unicode::UNICODE_VERSION)
        .join("ucd")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "reading {}: {e} (LFS files need `git lfs pull`)",
            path.display()
        )
    })
}

fn hex(s: &str) -> usize {
    usize::from_str_radix(s.trim(), 16).unwrap()
}

/// The code points `DerivedCoreProperties.txt` lists for `property`, and the file's own `# Total code points` line
/// for that property.
fn derived(text: &str, property: &str) -> (Vec<bool>, usize) {
    let mut set = vec![false; CODE_POINTS];
    let mut total = None;
    let mut inside = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# Derived Property: ") {
            inside = rest.trim() == property;
        }
        if inside
            && total.is_none()
            && let Some(n) = line.strip_prefix("# Total code points: ")
        {
            total = Some(n.trim().parse().unwrap());
        }
        let data = line.split('#').next().unwrap();
        let f: Vec<&str> = data.split(';').map(str::trim).collect();
        if f.len() != 2 || f[1] != property {
            continue;
        }
        let (lo, hi) = match f[0].split_once("..") {
            Some((a, b)) => (hex(a), hex(b)),
            None => (hex(f[0]), hex(f[0])),
        };
        for (cp, listed) in set.iter_mut().enumerate().take(hi + 1).skip(lo) {
            assert!(!*listed, "{property}: U+{cp:04X} listed twice");
            *listed = true;
        }
    }
    (set, total.expect("no total line"))
}

/// The code points whose General_Category in `UnicodeData.txt` is `gc`, joining `<..., First>`/`<..., Last>` pairs.
/// Code points the file doesn't list are `Cn` (UAX 44, section 5.7.1), so they never match `Pc`.
fn general_category(text: &str, gc: &str) -> Vec<bool> {
    let mut set = vec![false; CODE_POINTS];
    let mut first = None;
    for line in text.lines() {
        let f: Vec<&str> = line.split(';').collect();
        let cp = hex(f[0]);
        let range = if f[1].ends_with(", First>") {
            first = Some(cp);
            continue;
        } else if f[1].ends_with(", Last>") {
            first.take().unwrap()..=cp
        } else {
            cp..=cp
        };
        if f[2] == gc {
            for c in range {
                set[c] = true;
            }
        }
    }
    set
}

/// Compares `f` with `expected` for every code point. A surrogate (U+D800 to U+DFFF) is not a Rust `char`, so it
/// can't be passed to `f`; for those the test checks that the UCD doesn't give them the property, which is the
/// value `f` would have to return. Returns the number of code points with the property.
fn check_all(name: &str, expected: &[bool], f: fn(char) -> bool) -> usize {
    let mut checked = 0;
    for (cp, &want) in expected.iter().enumerate() {
        match char::from_u32(cp as u32) {
            Some(c) => assert_eq!(f(c), want, "{name}(U+{cp:04X})"),
            None => assert!(!want, "the UCD gives surrogate U+{cp:04X} {name}"),
        }
        checked += 1;
    }
    assert_eq!(checked, 1_114_112);
    expected.iter().filter(|&&b| b).count()
}

#[test]
fn id_start_matches_derived_core_properties() {
    let (set, total) = derived(&ucd("DerivedCoreProperties.txt"), "ID_Start");
    assert_eq!(check_all("is_id_start", &set, is_id_start), total);
}

#[test]
fn id_continue_matches_derived_core_properties() {
    let (set, total) = derived(&ucd("DerivedCoreProperties.txt"), "ID_Continue");
    assert_eq!(check_all("is_id_continue", &set, is_id_continue), total);
}

#[test]
fn xid_start_matches_derived_core_properties() {
    let (set, total) = derived(&ucd("DerivedCoreProperties.txt"), "XID_Start");
    assert_eq!(check_all("is_xid_start", &set, is_xid_start), total);
}

#[test]
fn xid_continue_matches_derived_core_properties() {
    let (set, total) = derived(&ucd("DerivedCoreProperties.txt"), "XID_Continue");
    assert_eq!(check_all("is_xid_continue", &set, is_xid_continue), total);
}

#[test]
fn pc_matches_unicode_data() {
    let set = general_category(&ucd("UnicodeData.txt"), "Pc");
    // Ten in Unicode 18.0.0: U+005F, U+203F, U+2040, U+2054, U+FE33, U+FE34, U+FE4D to U+FE4F, U+FF3F.
    assert_eq!(check_all("is_pc", &set, is_pc), 10);
}
