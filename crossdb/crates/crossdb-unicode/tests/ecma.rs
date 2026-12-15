//! ECMA-262's property escape names and sets (DB 18, decisions 213 and 218 to 221), spot-checked against the UCD.
#![forbid(unsafe_code)]

use crossdb_unicode::ecma::property;

fn has(r: &[(u32, u32)], cp: u32) -> bool {
    r.iter().any(|&(lo, hi)| lo <= cp && cp <= hi)
}

#[test]
fn names_and_aliases_are_exact() {
    // A General_Category value, its long name and an extra alias, alone or after gc / General_Category.
    for v in ["Lu", "Uppercase_Letter"] {
        assert!(has(property(None, v).unwrap(), 'A' as u32));
        assert!(has(property(Some("gc"), v).unwrap(), 'A' as u32));
        assert!(has(
            property(Some("General_Category"), v).unwrap(),
            'A' as u32
        ));
    }
    assert!(has(property(None, "digit").unwrap(), '7' as u32));
    assert!(has(property(None, "punct").unwrap(), '!' as u32));
    // A group: L is every letter category.
    let l = property(None, "L").unwrap();
    assert!(has(l, 'a' as u32) && has(l, 'Z' as u32) && has(l, 0x4E00) && !has(l, '1' as u32));
    // Binary properties and their aliases.
    assert!(has(property(None, "White_Space").unwrap(), ' ' as u32));
    assert!(has(property(None, "space").unwrap(), ' ' as u32));
    assert!(
        property(None, "WSpace").is_none(),
        "not in ECMA-262's table 68"
    );
    assert!(has(property(None, "Any").unwrap(), 0x10FFFF));
    assert!(
        has(property(None, "ASCII").unwrap(), 0x7F) && !has(property(None, "ASCII").unwrap(), 0x80)
    );
    assert!(
        !has(property(None, "Assigned").unwrap(), 0x0378),
        "U+0378 is unassigned"
    );
    assert!(has(property(None, "Bidi_M").unwrap(), '(' as u32));
    assert!(has(property(None, "ExtPict").unwrap(), 0x1F600));
    // Scripts: sc and scx, short and long names.
    assert!(has(property(Some("sc"), "Greek").unwrap(), 0x03B1));
    assert!(has(property(Some("Script"), "Grek").unwrap(), 0x03B1));
    // U+0951 DEVANAGARI STRESS SIGN UDATTA is Script=Inherited, with Script_Extensions listing Devanagari.
    assert!(!has(property(Some("sc"), "Devanagari").unwrap(), 0x0951));
    assert!(has(property(Some("scx"), "Deva").unwrap(), 0x0951));
    assert!(
        has(property(Some("sc"), "Zzzz").unwrap(), 0x0378),
        "unassigned is Unknown"
    );
    // Case-sensitive, no loose matching, no unknown names.
    assert!(property(None, "lu").is_none());
    assert!(property(None, "Upper_Case").is_none());
    assert!(property(Some("Block"), "Basic_Latin").is_none());
    assert!(property(Some("gc"), "Greek").is_none());
    assert!(
        property(Some("White_Space"), "Yes").is_none(),
        "binary properties take no value"
    );
}
