//! The DDL emitter's copy of CrossQL 1's reserved words matches the wiki page generated from the grammar.
#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;

#[test]
fn the_reserved_word_copy_matches_the_crossql_reference() {
    let page = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../docs/wiki/CrossDB-CrossQL-Reference.md");
    let text = fs::read_to_string(&page).unwrap();
    let line = text
        .lines()
        .find(|l| l.starts_with("**Reserved words** ("))
        .expect("the generated reserved word line");
    let words: Vec<&str> = line
        .split('`')
        .enumerate()
        .filter(|(i, _)| i % 2 == 1)
        .map(|(_, w)| w)
        .collect();
    assert_eq!(words, orm_compile::reserved::RESERVED.to_vec());
}
