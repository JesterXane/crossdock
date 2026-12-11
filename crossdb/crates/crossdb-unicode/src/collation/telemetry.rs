//! DB 24's telemetry (approved by the user): the events that report the Unicode tables, the shipped collations'
//! versions and the indexes a version change makes stale. They go through DB 2's `EventSink`, and so to DB 11's
//! exporters. The catalog (DB 25) emits [`events`] with its indexes' recorded collations when it opens.

use crossdb_sys::events::Event;

use super::version::{Change, CollationVersion, IndexCollation, affected};
use super::{CLDR_VERSION, Collation, SORT_KEY_FORMAT};
use crate::UNICODE_VERSION;
use crate::generated::uca::TAILORING_TABLES;

/// Every collation CrossDB ships, by one canonical BCP 47 name each: the CLDR root, DUCET and each supported
/// tailoring.
pub const SHIPPED: &[&str] = &[
    "und",
    "und-u-co-ducet",
    "cs",
    "da",
    "de",
    "de-u-co-phonebk",
    "de-AT",
    "de-AT-u-co-phonebk",
    "es",
    "fr",
    "nb",
    "no",
    "pl",
    "sv",
    "tr",
];

/// A version as events write it: `<format>:<hash as 32 hex digits>`.
pub fn version_text(v: CollationVersion) -> String {
    format!("{}:{:032x}", v.format, v.tables)
}

/// `unicode.tables`: the versions of the data this binary was built with.
pub fn tables_event() -> Event {
    Event::UnicodeTables {
        unicode_version: UNICODE_VERSION,
        cldr_version: CLDR_VERSION,
        sort_key_format: SORT_KEY_FORMAT,
        tailorings: TAILORING_TABLES.len() as u32,
    }
}

/// `collation.versions`: the current version of every shipped collation.
pub fn versions_event() -> Event {
    Event::CollationVersions {
        versions: SHIPPED
            .iter()
            .map(|&name| {
                let c = Collation::resolve(name).expect("every shipped name resolves");
                (name, version_text(c.version()))
            })
            .collect(),
    }
}

/// One `collation.index_stale` per index whose recorded version is no longer current, in input order.
pub fn stale_events(indexes: &[IndexCollation]) -> Vec<Event> {
    affected(indexes)
        .into_iter()
        .map(|(index, change)| {
            let ix = indexes
                .iter()
                .find(|ix| ix.index == index)
                .expect("affected returns input indexes");
            let (current_version, reason) = match change {
                Change::Version(v) => (Some(version_text(v)), "version-changed"),
                Change::Gone(_) => (None, "no-longer-resolves"),
            };
            Event::CollationIndexStale {
                index,
                collation: ix.name.clone(),
                recorded_version: version_text(ix.version),
                current_version,
                reason,
            }
        })
        .collect()
}

/// Everything DB 24 reports at start: `unicode.tables`, `collation.versions`, then one `collation.index_stale`
/// per stale index.
pub fn events(indexes: &[IndexCollation]) -> Vec<Event> {
    let mut out = vec![tables_event(), versions_event()];
    out.extend(stale_events(indexes));
    out
}

#[cfg(test)]
mod tests {
    use super::super::{Base, TAILORINGS};
    use super::*;

    #[test]
    fn shipped_names_cover_every_supported_tailoring() {
        let mut seen = Vec::new();
        for name in SHIPPED {
            let c = Collation::resolve(name).unwrap();
            if let Base::Cldr(Some(t)) = c.base {
                seen.push((t.locale, t.kind));
            }
        }
        for t in TAILORINGS.iter().filter(|t| t.unsupported.is_none()) {
            assert!(
                seen.contains(&(t.locale, t.kind)),
                "{} {} has no shipped name",
                t.locale,
                t.kind
            );
        }
    }

    #[test]
    fn events_report_tables_versions_and_stale_indexes() {
        let sv = Collation::resolve("sv").unwrap().version();
        let old = CollationVersion {
            format: 1,
            tables: 0xab,
        };
        let indexes = [
            IndexCollation {
                index: 1,
                name: "sv".into(),
                version: sv,
            },
            IndexCollation {
                index: 2,
                name: "sv".into(),
                version: old,
            },
            IndexCollation {
                index: 3,
                name: "xx-u-co-nothing".into(),
                version: old,
            },
        ];
        let lines: Vec<String> = events(&indexes).iter().map(|e| e.kv_line()).collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(
            lines[0],
            format!(
                "event=unicode.tables unicode_version={UNICODE_VERSION} cldr_version={CLDR_VERSION} sort_key_format=uca-sortkey/1 tailorings={}",
                TAILORING_TABLES.len()
            )
        );
        assert!(lines[1].contains(&format!(" sv={}", version_text(sv))));
        assert_eq!(
            lines[2],
            format!(
                "event=collation.index_stale index=2 collation=sv recorded_version=1:000000000000000000000000000000ab current_version={} reason=version-changed",
                version_text(sv)
            )
        );
        assert_eq!(
            lines[3],
            "event=collation.index_stale index=3 collation=xx-u-co-nothing recorded_version=1:000000000000000000000000000000ab reason=no-longer-resolves"
        );
    }
}
