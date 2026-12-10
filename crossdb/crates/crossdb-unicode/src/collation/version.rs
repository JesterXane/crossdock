//! Collation versions: a content hash per collation (approved 2026-12-08), and the indexes a version change
//! affects.
//!
//! An index built under one collation version must be rebuilt when the version changes, because its keys were
//! computed under the old order. Rebuilds run on request for now (approved 2026-12-08; automatic rebuilds are a
//! follow-up): [`affected`] lists the indexes whose recorded version no longer matches.
//!
//! The hash is XXH3-128 (crossdb-prims) over a canonical encoding of everything an index's keys depend on
//! (version format 2, approved by the user in DB 24): the Unicode and CLDR versions, the sort-key format
//! ([`super::SORT_KEY_FORMAT`]), the base, the tailoring's rules, the resolved settings, and digests of the
//! generated tables the collation uses: the shared root tables (mappings, implicit-weight ranges, digit values,
//! width and kana folds, and the constants) and its tailoring's tables. A change to any weight, even one from a
//! generator fix under the same Unicode and CLDR versions, changes the version. Versions are not yet written to
//! disk; when the catalog stores them, this encoding becomes a registered format (rule 14, `crossdb/formats.txt`).

use crossdb_prims::xxhash::xxh3_128;

use std::sync::OnceLock;

use super::{Alternate, Base, CLDR_VERSION, CaseFirst, Collation, SORT_KEY_FORMAT, Strength};
use crate::UNICODE_VERSION;
use crate::generated::uca::{
    CLDR_LAST_VARIABLE, COMMON, CORE_HAN, DECIMAL, DUCET_LAST_VARIABLE, KANA_FOLD, NUMERIC_GAP,
    OTHER_HAN, ROOT_CES, ROOT_CONTRACTIONS, ROOT_SINGLE, SINIFORM, TAILORING_TABLES, WIDTH,
};

/// The version of the hash input encoding below.
pub const VERSION_FORMAT: u16 = 2;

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

fn words(out: &mut Vec<u8>, name: &str, len: usize, mut each: impl FnMut(&mut Vec<u8>, usize)) {
    field(out, name);
    out.extend_from_slice(&(len as u64).to_le_bytes());
    for i in 0..len {
        each(out, i);
    }
}

fn u32s(out: &mut Vec<u8>, xs: &[u32]) {
    for x in xs {
        out.extend_from_slice(&x.to_le_bytes());
    }
}

/// Appends a mapping table: its elements, single code points and contractions. An empty table and no table
/// encode the same, so a locale whose tailoring is empty has the root's version.
fn table(
    out: &mut Vec<u8>,
    ces: &[(u32, u32, u32)],
    single: &[(u32, u32)],
    contractions: &[(&[u32], u32)],
) {
    words(out, "ces", ces.len(), |o, i| {
        u32s(o, &[ces[i].0, ces[i].1, ces[i].2])
    });
    words(out, "single", single.len(), |o, i| {
        u32s(o, &[single[i].0, single[i].1])
    });
    words(out, "contractions", contractions.len(), |o, i| {
        let (k, v) = contractions[i];
        o.extend_from_slice(&(k.len() as u32).to_le_bytes());
        u32s(o, k);
        u32s(o, &[v]);
    });
}

/// XXH3-128 of the shared root tables, computed once.
pub(crate) fn root_digest() -> u128 {
    static DIGEST: OnceLock<u128> = OnceLock::new();
    *DIGEST.get_or_init(|| {
        let mut out = Vec::new();
        u32s(
            &mut out,
            &[DUCET_LAST_VARIABLE, CLDR_LAST_VARIABLE, NUMERIC_GAP, COMMON],
        );
        table(&mut out, ROOT_CES, ROOT_SINGLE, ROOT_CONTRACTIONS);
        words(&mut out, "siniform", SINIFORM.len(), |o, i| {
            let (a, b, c, d) = SINIFORM[i];
            u32s(o, &[a, b, c, d])
        });
        for (name, pairs) in [
            ("core-han", CORE_HAN),
            ("other-han", OTHER_HAN),
            ("width", WIDTH),
            ("kana-fold", KANA_FOLD),
        ] {
            words(&mut out, name, pairs.len(), |o, i| {
                u32s(o, &[pairs[i].0, pairs[i].1])
            });
        }
        words(&mut out, "decimal", DECIMAL.len(), |o, i| {
            u32s(o, &[DECIMAL[i].0, u32::from(DECIMAL[i].1)])
        });
        xxh3_128(&out, 0)
    })
}

/// XXH3-128 of a tailoring's tables (of an empty table when it has none), computed once per tailoring.
pub(crate) fn tailoring_digest(locale: &str, kind: &str) -> u128 {
    static DIGESTS: OnceLock<Vec<u128>> = OnceLock::new();
    static EMPTY: OnceLock<u128> = OnceLock::new();
    let all = DIGESTS.get_or_init(|| {
        TAILORING_TABLES
            .iter()
            .map(|t| {
                let mut out = Vec::new();
                table(&mut out, t.ces, t.single, t.contractions);
                xxh3_128(&out, 0)
            })
            .collect()
    });
    match TAILORING_TABLES
        .iter()
        .position(|t| t.locale == locale && t.kind == kind)
    {
        Some(i) => all[i],
        None => *EMPTY.get_or_init(|| {
            let mut out = Vec::new();
            table(&mut out, &[], &[], &[]);
            xxh3_128(&out, 0)
        }),
    }
}

/// The canonical hash input of a collation.
pub fn encode(c: &Collation) -> Vec<u8> {
    let mut out = Vec::new();
    field(&mut out, "crossdb-collation");
    out.extend_from_slice(&VERSION_FORMAT.to_le_bytes());
    field(&mut out, UNICODE_VERSION);
    match c.base {
        Base::CodePoint => out.push(0),
        Base::Ducet => {
            out.push(1);
            field(&mut out, SORT_KEY_FORMAT);
            out.extend_from_slice(&root_digest().to_le_bytes());
        }
        Base::Cldr(t) => {
            out.push(2);
            field(&mut out, CLDR_VERSION);
            // Only the rules and the tables built from them: two locales with the same rules (nb and no; de, fr
            // and und, which use the root order) have the same order, so they have the same version.
            field(&mut out, t.map_or("", |t| t.rules));
            field(&mut out, SORT_KEY_FORMAT);
            out.extend_from_slice(&root_digest().to_le_bytes());
            let digest = t.map_or_else(
                || tailoring_digest("", ""),
                |t| tailoring_digest(t.locale, t.kind),
            );
            out.extend_from_slice(&digest.to_le_bytes());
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
    fn the_hash_covers_the_tables_and_the_key_format() {
        let c = Collation::resolve("sv").unwrap();
        let input = encode(&c);
        let has = |needle: &[u8]| input.windows(needle.len()).any(|w| w == needle);
        assert!(has(SORT_KEY_FORMAT.as_bytes()));
        assert!(has(&root_digest().to_le_bytes()));
        assert!(has(&tailoring_digest("sv", "standard").to_le_bytes()));
        assert_ne!(tailoring_digest("sv", "standard"), tailoring_digest("", ""));
        assert_eq!(
            tailoring_digest("de", "standard"),
            tailoring_digest("", ""),
            "an empty tailoring is the root"
        );
        assert_eq!(c.version().format, 2);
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
