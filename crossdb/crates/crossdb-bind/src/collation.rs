//! Collation derivation (user decision 9): the SQL standard's, as PostgreSQL implements it ([Collation
//! Support](https://www.postgresql.org/docs/current/collation.html), "Concepts"):
//!
//! - `COLLATE` gives an **explicit** collation; a `TEXT` column gives its declared collation **implicitly**; a
//!   literal, a parameter and a column with no `COLLATE` have the **default** collation.
//! - Combining operands: if any is explicit, all explicit ones must be the same (else `CQ-COLL-0001`) and the result
//!   is it. Otherwise any non-default implicit collation wins over the default; two different non-default implicit
//!   collations make the result **indeterminate**, which is an error (`CQ-COLL-0002`) only where a collation is
//!   needed: a comparison, `LIKE`, `ORDER BY`, `GROUP BY`, `DISTINCT`, `MIN`, `MAX` and set operations.
//!
//! Names are compared after `crossdb_unicode::collation::Collation::resolve`, by their canonical form, so
//! `"de_AT"` and `"de-AT"` are one collation.

use std::fmt;

/// A text expression's collation and how it was derived.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Coll {
    /// The database's default collation.
    Default,
    /// A column's declared collation (canonical name).
    Implicit(String),
    /// `COLLATE name` (canonical name).
    Explicit(String),
    /// Two different implicit collations met.
    Indeterminate,
}

impl Coll {
    /// The collation name when there is one.
    pub fn name(&self) -> Option<&str> {
        match self {
            Coll::Implicit(n) | Coll::Explicit(n) => Some(n),
            _ => None,
        }
    }
}

impl fmt::Display for Coll {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Coll::Default => f.write_str("default"),
            Coll::Implicit(n) => write!(f, "\"{n}\" implicit"),
            Coll::Explicit(n) => write!(f, "\"{n}\" explicit"),
            Coll::Indeterminate => f.write_str("indeterminate"),
        }
    }
}

/// Why two collations can't be combined: the two explicit names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict(pub String, pub String);

/// Combines the collations of several operands, in order. `Err` for two different explicit collations.
pub fn combine<'a>(items: impl IntoIterator<Item = &'a Coll>) -> Result<Coll, Conflict> {
    let mut explicit: Option<&str> = None;
    let mut implicit: Option<&str> = None;
    let mut indeterminate = false;
    for c in items {
        match c {
            Coll::Explicit(n) => match explicit {
                Some(e) if e != n => return Err(Conflict(e.to_string(), n.clone())),
                _ => explicit = Some(n),
            },
            Coll::Implicit(n) => match implicit {
                Some(i) if i != n => indeterminate = true,
                _ => implicit = Some(n),
            },
            Coll::Indeterminate => indeterminate = true,
            Coll::Default => {}
        }
    }
    Ok(match (explicit, implicit, indeterminate) {
        (Some(e), _, _) => Coll::Explicit(e.to_string()),
        (None, _, true) => Coll::Indeterminate,
        (None, Some(i), false) => Coll::Implicit(i.to_string()),
        (None, None, false) => Coll::Default,
    })
}

/// The canonical name of a collation name, or the reason it doesn't resolve.
pub fn resolve(name: &str) -> Result<String, String> {
    crossdb_unicode::collation::Collation::resolve(name)
        .map(|c| c.name)
        .map_err(|e| e.reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn i(n: &str) -> Coll {
        Coll::Implicit(n.into())
    }
    fn e(n: &str) -> Coll {
        Coll::Explicit(n.into())
    }

    #[test]
    fn explicit_wins_and_must_agree() {
        assert_eq!(combine(&[i("de"), e("sv")]), Ok(e("sv")));
        assert_eq!(combine(&[e("sv"), e("sv"), i("de")]), Ok(e("sv")));
        assert_eq!(
            combine(&[e("sv"), e("de")]),
            Err(Conflict("sv".into(), "de".into()))
        );
    }

    #[test]
    fn implicit_over_default_else_indeterminate() {
        assert_eq!(combine(&[Coll::Default, i("de")]), Ok(i("de")));
        assert_eq!(combine(&[Coll::Default, Coll::Default]), Ok(Coll::Default));
        assert_eq!(combine(&[i("de"), i("sv")]), Ok(Coll::Indeterminate));
        assert_eq!(combine(&[i("de"), i("sv"), e("en")]), Ok(e("en")));
    }

    #[test]
    fn names_resolve_to_canonical_form() {
        assert_eq!(resolve("DE_at").unwrap(), "de-AT");
        assert!(resolve("xx-ZY").is_err());
    }
}
