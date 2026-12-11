//! Names: identifiers as written, and how two of them match (wiki: CrossDB-CrossQL-Reference, "Identifiers and
//! case").
//!
//! Two unquoted identifiers match when their Unicode default case foldings are equal (The Unicode Standard, section
//! 3.13, `toCasefold`; `crossdb_unicode::case::fold`). When either is quoted they match only when their text is
//! equal, so `"ID"` doesn't name the column `id`, and `orders` doesn't name a table created as `"Orders"`.

use std::fmt;

use crossdb_unicode::case::{FoldOptions, fold};

/// One identifier, with the spelling it was written in.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Ident {
    pub text: String,
    pub quoted: bool,
}

impl Ident {
    pub fn new(text: impl Into<String>) -> Ident {
        Ident {
            text: text.into(),
            quoted: false,
        }
    }

    pub fn quoted(text: impl Into<String>) -> Ident {
        Ident {
            text: text.into(),
            quoted: true,
        }
    }

    /// The default case folding of the text: equal for every identifier this one can match.
    pub fn folded(&self) -> String {
        fold(&self.text, FoldOptions::default())
    }

    /// Whether `self` and `other` name the same thing.
    pub fn matches(&self, other: &Ident) -> bool {
        if self.quoted || other.quoted {
            self.text == other.text
        } else {
            self.text == other.text || self.folded() == other.folded()
        }
    }
}

impl fmt::Display for Ident {
    /// Unquoted when it can be read back unquoted (a regular identifier), else quoted with `"` doubled.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut chars = self.text.chars();
        let regular = match chars.next() {
            Some(c) => {
                (crossdb_unicode::ident::is_id_start(c) || crossdb_unicode::ident::is_pc(c))
                    && chars.all(crossdb_unicode::ident::is_id_continue)
            }
            None => false,
        };
        if regular && !self.quoted {
            f.write_str(&self.text)
        } else {
            write!(f, "\"{}\"", self.text.replace('"', "\"\""))
        }
    }
}

/// A name: one or more identifiers separated by `.`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Name {
    pub parts: Vec<Ident>,
}

impl Name {
    pub fn new(parts: Vec<Ident>) -> Name {
        Name { parts }
    }

    /// A one-part unquoted name.
    pub fn simple(text: &str) -> Name {
        Name {
            parts: vec![Ident::new(text)],
        }
    }

    /// Whether `self` and `other` have the same number of parts and each pair matches.
    pub fn matches(&self, other: &Name) -> bool {
        self.parts.len() == other.parts.len()
            && self
                .parts
                .iter()
                .zip(&other.parts)
                .all(|(a, b)| a.matches(b))
    }

    /// The last part.
    pub fn last(&self) -> &Ident {
        self.parts.last().expect("a name has at least one part")
    }

    /// The folded parts joined by `.`: equal for every name this one can match when no part is quoted.
    pub fn bucket(&self) -> String {
        self.parts
            .iter()
            .map(Ident::folded)
            .collect::<Vec<_>>()
            .join(".")
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, p) in self.parts.iter().enumerate() {
            if i > 0 {
                f.write_str(".")?;
            }
            write!(f, "{p}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unquoted_names_fold() {
        assert!(Ident::new("Orders").matches(&Ident::new("ORDERS")));
        assert!(Ident::new("straße").matches(&Ident::new("STRASSE")));
    }

    #[test]
    fn quoted_names_are_exact() {
        assert!(!Ident::quoted("ID").matches(&Ident::new("id")));
        assert!(Ident::quoted("id").matches(&Ident::new("id")));
        assert!(!Ident::new("orders").matches(&Ident::quoted("Orders")));
    }

    #[test]
    fn names_match_part_by_part() {
        let a = Name::new(vec![Ident::new("pim"), Ident::new("Item")]);
        assert!(a.matches(&Name::new(vec![Ident::new("PIM"), Ident::new("item")])));
        assert!(!a.matches(&Name::simple("item")));
        assert_eq!(a.bucket(), "pim.item");
    }

    #[test]
    fn display_quotes_when_needed() {
        assert_eq!(Ident::new("orders").to_string(), "orders");
        assert_eq!(Ident::quoted("Or\"ders").to_string(), "\"Or\"\"ders\"");
        assert_eq!(Ident::new("a b").to_string(), "\"a b\"");
    }
}
