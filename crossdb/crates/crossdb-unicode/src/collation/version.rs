//! Collation versions: a content hash per collation (approved 2026-12-08), and the indexes a version change
//! affects.
//!
//! An index built under one collation version must be rebuilt when the version changes, because its keys were
//! computed under the old order. Rebuilds run on request for now (approved 2026-12-08; automatic rebuilds are a
//! follow-up): [`affected`] lists the indexes whose recorded version no longer matches.
//!
//! The hash is XXH3-128 (crossdb-prims) over a canonical encoding of everything the order depends on. Until the
//! sort-key spike JAM-944 generates the weight tables, that is the sources the tables will be built from: the
//! Unicode and CLDR versions, the base, the tailoring's rules and the resolved settings. When the generated tables
//! exist, the hash covers them and [`VERSION_FORMAT`] increases. Versions are not yet written to disk; when the
//! catalog stores them, this encoding becomes a registered format (rule 14, `crossdb/formats.txt`).

use crossdb_prims::xxhash::xxh3_128;

use super::{Alternate, Base, CLDR_VERSION, CaseFirst, Collation, Strength};
use crate::UNICODE_VERSION;

/// The version of the hash input encoding below.
pub const VERSION_FORMAT: u16 = 1;

/// A collation's version.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct CollationVersion {
    /// The encoding of the hash input.
    pub format: u16,
    /// XXH3-128, seed 0, of the encoded input.
    pub tables: u128,
}

/// Appends a length-prefixed string, so concatenated fields cannot be confused.
fn field(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

/// The canonical hash input of a collation.
pub fn encode(c: &Collation) -> Vec<u8> {
    let mut out = Vec::new();
    field(&mut out, "crossdb-collation");
    out.extend_from_slice(&VERSION_FORMAT.to_le_bytes());
    field(&mut out, UNICODE_VERSION);
    match c.base {
        Base::CodePoint => out.push(0),
        Base::Ducet => out.push(1),
        Base::Cldr(t) => {
            out.push(2);
            field(&mut out, CLDR_VERSION);
            // Only the rules: two locales with the same rules (nb and no; de, fr and und, which use the root
            // order) have the same order, so they have the same version.
            field(&mut out, t.map_or("", |t| t.rules));
        }
    }
    if c.base != Base::CodePoint {
        let s = c.settings;
        out.push(match s.strength {
            Strength::Primary => 1,
            Strength::Secondary => 2,
            Strength::Tertiary => 3,
            Strength::Quaternary => 4,
            Strength::Identical => 5,
        });
        out.push(match s.alternate {
            Alternate::NonIgnorable => 0,
            Alternate::Shifted => 1,
        });
        out.push(u8::from(s.case_level));
        out.push(match s.case_first {
            CaseFirst::Off => 0,
            CaseFirst::Upper => 1,
            CaseFirst::Lower => 2,
        });
        out.push(u8::from(s.numeric));
        match c.sql {
            None => out.push(0),
            Some(q) => {
                out.push(1);
                for flag in [q.case, q.accent, q.kana, q.width, q.variation_selectors] {
                    out.push(u8::from(flag));
                }
            }
        }
    }
    out
}

pub(super) fn of(c: &Collation) -> CollationVersion {
    CollationVersion {
        format: VERSION_FORMAT,
        tables: xxh3_128(&encode(c), 0),
    }
}

/// An index's collation as recorded when the index was built.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IndexCollation {
    pub index: u64,
    pub name: String,
    pub version: CollationVersion,
}

/// Why an index is affected.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Change {
    /// The name resolves to a different version now.
    Version(CollationVersion),
    /// The name no longer resolves.
    Gone(super::Error),
}

/// The indexes whose collation changed since they were built, in input order.
pub fn affected(indexes: &[IndexCollation]) -> Vec<(u64, Change)> {
    indexes
        .iter()
        .filter_map(|ix| match Collation::resolve(&ix.name) {
            Ok(c) if c.version() == ix.version => None,
            Ok(c) => Some((ix.index, Change::Version(c.version()))),
            Err(e) => Some((ix.index, Change::Gone(e))),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(name: &str) -> CollationVersion {
        Collation::resolve(name).unwrap().version()
    }

    #[test]
    fn same_order_same_version() {
        assert_eq!(v("de-u-ks-level1"), v("DE-U-KS-LEVEL1"));
        assert_eq!(v("nb"), v("nb-NO"));
        assert_eq!(
            v("Latin1_General_BIN"),
            v("French_BIN2"),
            "code point order does not depend on the designator"
        );
        assert_eq!(v("de"), v("de-u-ks-level3"), "explicit default");
    }

    #[test]
    fn different_order_different_version() {
        let all = [
            "und",
            "und-u-co-ducet",
            "de-u-co-phonebk",
            "de-AT-u-co-phonebk",
            "sv",
            "da",
            "da-u-kf-false",
            "sv-u-ks-level2",
            "sv-u-ka-shifted",
            "sv-u-kn",
            "sv-u-kc",
            "Finnish_Swedish_CI_AS",
            "Finnish_Swedish_CS_AS",
            "Latin1_General_BIN2",
        ];
        let versions: std::collections::HashSet<_> = all.iter().map(|n| v(n)).collect();
        assert_eq!(versions.len(), all.len());
    }

    #[test]
    fn same_rules_same_version() {
        assert_eq!(v("nb"), v("no"), "nb inherits no's rules");
        assert_eq!(v("de"), v("und"), "de standard is the root order");
        assert_eq!(v("fr"), v("und"));
        assert_eq!(v("de-AT"), v("und"));
    }

    #[test]
    fn affected_indexes() {
        let current = v("sv");
        let stale = CollationVersion {
            format: VERSION_FORMAT,
            tables: current.tables ^ 1,
        };
        let recorded = [
            IndexCollation {
                index: 1,
                name: "sv".into(),
                version: current,
            },
            IndexCollation {
                index: 2,
                name: "sv".into(),
                version: stale,
            },
            IndexCollation {
                index: 3,
                name: "fr-CA".into(),
                version: current,
            },
        ];
        let out = affected(&recorded);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], (2, Change::Version(current)));
        assert!(matches!(&out[1], (3, Change::Gone(_))));
    }
}
