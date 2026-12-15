//! ECMA-262's Unicode property escapes (`\p{…}` and `\P{…}`, ECMA-262 2026, section 22.2.2.9, UnicodeMatchProperty
//! and UnicodeMatchPropertyValue): the names a pattern may use and the code points each one matches, from the tables
//! [`crate::generated::regex`] holds (DB 18, JAM-745, decisions 213 and 218 to 221).
//!
//! Names are matched exactly, case-sensitively, with no loose matching: ECMA-262 accepts only a canonical name or
//! one of its listed aliases.

use crate::generated::regex::{
    BINARY_PROPERTIES, GENERAL_CATEGORIES, GENERAL_CATEGORY_NAMES, SCRIPT_EXTENSIONS_NAMES,
    SCRIPT_NAMES, SCRIPTS,
};

/// The code point ranges of `\p{name=value}` (when `name` is given) or of `\p{value}` (a General_Category value or a
/// binary property), sorted and disjoint; `None` when ECMA-262 doesn't accept the names (a `SyntaxError` when the
/// pattern is parsed).
pub fn property(name: Option<&str>, value: &str) -> Option<&'static [(u32, u32)]> {
    let general = || {
        GENERAL_CATEGORIES
            .iter()
            .find(|(names, _)| names.contains(&value))
            .map(|(_, r)| *r)
    };
    match name {
        None => general().or_else(|| {
            BINARY_PROPERTIES
                .iter()
                .find(|(names, _)| names.contains(&value))
                .map(|(_, r)| *r)
        }),
        Some(n) if GENERAL_CATEGORY_NAMES.contains(&n) => general(),
        Some(n) if SCRIPT_NAMES.contains(&n) => SCRIPTS
            .iter()
            .find(|(names, _, _)| names.contains(&value))
            .map(|(_, sc, _)| *sc),
        Some(n) if SCRIPT_EXTENSIONS_NAMES.contains(&n) => SCRIPTS
            .iter()
            .find(|(names, _, _)| names.contains(&value))
            .map(|(_, _, scx)| *scx),
        Some(_) => None,
    }
}
