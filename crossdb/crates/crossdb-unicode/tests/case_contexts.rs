//! The conditional mappings of SpecialCasing.txt with other characters between the character and its context
//! (Unicode Standard, section 3.13, Table 3-17). `case_data.rs` checks single code points only; these cover the
//! look-back and look-ahead of each context (JAM-947's independent review).
#![forbid(unsafe_code)]

use crossdb_unicode::case::{CaseLanguage, to_lowercase};

const D: CaseLanguage = CaseLanguage::Default;

#[test]
fn final_sigma_skips_case_ignorable_characters() {
    // Before: a cased letter, skipping case-ignorables (U+0027 APOSTROPHE is Case_Ignorable).
    assert_eq!(to_lowercase("Α'Σ", D), "α'ς");
    // After: no cased letter, skipping case-ignorables.
    assert_eq!(to_lowercase("ΑΣ'", D), "ας'");
    // A cased letter after the ignorables: not final.
    assert_eq!(to_lowercase("ΑΣ'Α", D), "ασ'α");
    // Nothing cased before: not final.
    assert_eq!(to_lowercase("'Σ", D), "'σ");
}

#[test]
fn lithuanian_more_above_skips_marks_that_are_not_above() {
    let lt = CaseLanguage::Lithuanian;
    // U+0316 (ccc 220, below) may intervene; U+0301 (ccc 230, above) follows, so the dot is kept.
    assert_eq!(
        to_lowercase("I\u{316}\u{301}", lt),
        "i\u{307}\u{316}\u{301}"
    );
    // No mark above: plain i.
    assert_eq!(to_lowercase("I\u{316}", lt), "i\u{316}");
}

#[test]
fn turkish_before_dot_and_after_i_skip_marks_that_are_not_above() {
    let tr = CaseLanguage::Turkic;
    // I, then U+0316 (ccc 220), then U+0307: Before_Dot holds, so I lowercases to i and U+0307 is removed (After_I).
    assert_eq!(to_lowercase("I\u{316}\u{307}", tr), "i\u{316}");
    // U+0300 (ccc 230) blocks both contexts: I lowercases to dotless ı and U+0307 is kept.
    assert_eq!(to_lowercase("I\u{300}\u{307}", tr), "ı\u{300}\u{307}");
}
