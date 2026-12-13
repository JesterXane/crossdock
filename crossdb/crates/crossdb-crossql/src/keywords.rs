//! CrossQL 1's keywords (wiki: CrossDB-CrossQL-Reference, "Reserved words").
//!
//! The table in `keywords_table.rs` is generated from the grammar: `tests/keywords.rs` derives it from
//! `grammar/crossql-1.ebnf` and fails when the two differ (`UPDATE_KEYWORDS=1` rewrites it). A keyword is every
//! capitalized quoted word of a syntactic rule; it is reserved unless `NonReservedWord` lists it.

#[path = "keywords_table.rs"]
mod table;

pub use table::{COUNT, Kw};

impl Kw {
    /// The keyword's text, in capitals.
    pub fn text(self) -> &'static str {
        table::TABLE[self as usize].0
    }

    /// Whether the word can't be a name unless it is quoted.
    pub fn is_reserved(self) -> bool {
        table::TABLE[self as usize].2
    }

    /// The keyword spelled by `word`, compared without regard to ASCII case. Words with other characters are never
    /// keywords.
    pub fn lookup(word: &str) -> Option<Kw> {
        if word.len() > 32 || !word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return None;
        }
        let mut buf = [0u8; 32];
        let up = &mut buf[..word.len()];
        up.copy_from_slice(word.as_bytes());
        up.make_ascii_uppercase();
        let up = std::str::from_utf8(up).ok()?;
        table::TABLE
            .binary_search_by(|(t, _, _)| (*t).cmp(up))
            .ok()
            .map(|i| table::TABLE[i].1)
    }

    /// Every keyword, in [`Kw`] order.
    pub fn all() -> impl Iterator<Item = Kw> {
        table::TABLE.iter().map(|(_, k, _)| *k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_ignores_ascii_case_only() {
        assert_eq!(Kw::lookup("select"), Some(Kw::Select));
        assert_eq!(Kw::lookup("SeLeCt"), Some(Kw::Select));
        assert_eq!(Kw::lookup("selectx"), None);
        assert_eq!(Kw::lookup("ſelect"), None);
        assert_eq!(Kw::lookup("match_recognize"), Some(Kw::MatchRecognize));
    }

    #[test]
    fn the_table_is_sorted_and_indexed_by_kw() {
        for (i, (t, k, _)) in table::TABLE.iter().enumerate() {
            assert_eq!(*k as usize, i, "{t}");
            assert_eq!(k.text(), *t);
        }
        assert!(table::TABLE.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(Kw::all().count(), COUNT);
    }

    #[test]
    fn reserved_words_follow_the_grammar() {
        assert!(Kw::From.is_reserved());
        assert!(Kw::Match.is_reserved());
        assert!(!Kw::Select.is_reserved());
        assert!(!Kw::Where.is_reserved());
        assert!(!Kw::Type.is_reserved());
        assert!(!Kw::Level.is_reserved());
        assert_eq!(Kw::all().filter(|k| k.is_reserved()).count(), 137);
    }
}
