//! Lookups in the generated range tables.
//!
//! Binary search over sorted ranges: correct and simple. The table layout for speed is decided by the spike JAM-942
//! (rule 18); these functions are the interface the chosen layout will sit behind.

use crate::generated::props::{
    self, CANONICAL_COMBINING_CLASS, CASE_IGNORABLE, CASED, CONNECTOR_PUNCTUATION,
    EXTENDED_PICTOGRAPHIC, Gcb, ID_CONTINUE, ID_START, InCb, SOFT_DOTTED, Sb, Wb, XID_CONTINUE,
    XID_START,
};

/// The value of `cp` in a table of `(first, last, value)` ranges, or `default`.
pub fn ranged<T: Copy>(table: &[(u32, u32, T)], cp: u32, default: T) -> T {
    match table.binary_search_by(|&(lo, hi, _)| {
        if hi < cp {
            std::cmp::Ordering::Less
        } else if lo > cp {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    }) {
        Ok(i) => table[i].2,
        Err(_) => default,
    }
}

/// True if `cp` is in a table of `(first, last)` ranges.
pub fn in_ranges(table: &[(u32, u32)], cp: u32) -> bool {
    table
        .binary_search_by(|&(lo, hi)| {
            if hi < cp {
                std::cmp::Ordering::Less
            } else if lo > cp {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// The entry for `cp` in a table sorted by its first field.
pub fn keyed<T: Copy>(table: &[(u32, T)], cp: u32) -> Option<T> {
    table
        .binary_search_by_key(&cp, |e| e.0)
        .ok()
        .map(|i| table[i].1)
}

pub fn gcb(c: char) -> Gcb {
    ranged(props::GRAPHEME_CLUSTER_BREAK, c as u32, Gcb::Other)
}

pub fn wb(c: char) -> Wb {
    ranged(props::WORD_BREAK, c as u32, Wb::Other)
}

pub fn sb(c: char) -> Sb {
    ranged(props::SENTENCE_BREAK, c as u32, Sb::Other)
}

pub fn incb(c: char) -> InCb {
    ranged(props::INDIC_CONJUNCT_BREAK, c as u32, InCb::Other)
}

pub fn extended_pictographic(c: char) -> bool {
    in_ranges(EXTENDED_PICTOGRAPHIC, c as u32)
}

pub fn cased(c: char) -> bool {
    in_ranges(CASED, c as u32)
}

pub fn case_ignorable(c: char) -> bool {
    in_ranges(CASE_IGNORABLE, c as u32)
}

pub fn soft_dotted(c: char) -> bool {
    in_ranges(SOFT_DOTTED, c as u32)
}

pub fn ccc(c: char) -> u8 {
    ranged(CANONICAL_COMBINING_CLASS, c as u32, 0)
}

pub fn id_start(c: char) -> bool {
    in_ranges(ID_START, c as u32)
}

pub fn id_continue(c: char) -> bool {
    in_ranges(ID_CONTINUE, c as u32)
}

pub fn xid_start(c: char) -> bool {
    in_ranges(XID_START, c as u32)
}

pub fn xid_continue(c: char) -> bool {
    in_ranges(XID_CONTINUE, c as u32)
}

pub fn connector_punctuation(c: char) -> bool {
    in_ranges(CONNECTOR_PUNCTUATION, c as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_lookup_edges() {
        let t: &[(u32, u32, u8)] = &[(10, 20, 1), (30, 30, 2)];
        assert_eq!(ranged(t, 9, 0), 0);
        assert_eq!(ranged(t, 10, 0), 1);
        assert_eq!(ranged(t, 20, 0), 1);
        assert_eq!(ranged(t, 21, 0), 0);
        assert_eq!(ranged(t, 30, 0), 2);
        assert_eq!(ranged(t, 31, 0), 0);
        assert!(in_ranges(&[(5, 5)], 5) && !in_ranges(&[(5, 5)], 6));
    }

    #[test]
    fn known_properties() {
        assert_eq!(gcb('\r'), Gcb::CR);
        assert_eq!(gcb('\u{1F1E6}'), Gcb::RegionalIndicator);
        assert_eq!(wb('a'), Wb::ALetter);
        assert_eq!(sb('.'), Sb::ATerm);
        assert_eq!(incb('\u{094D}'), InCb::Linker);
        assert_eq!(ccc('\u{0301}'), 230);
        assert_eq!(ccc('a'), 0);
        assert!(cased('A') && !cased('1'));
        assert!(case_ignorable('\''));
        assert!(soft_dotted('i') && !soft_dotted('I'));
        assert!(extended_pictographic('\u{1F600}'));
    }
}
