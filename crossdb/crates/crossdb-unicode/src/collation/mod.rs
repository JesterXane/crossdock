//! Collation names, settings and versions (DB 24, JAM-751).
//!
//! A collation is named in one of two ways:
//! - a BCP 47 language tag with Unicode `-u-` collation keys (UTS 35 Part 1, "Unicode Locale Identifier", and
//!   Part 5, "Collation Settings"), for example `de-u-co-phonebk-ks-level2` ([`bcp47`]);
//! - a SQL Server Windows collation name, for example `Finnish_Swedish_100_CI_AS` ([`sqlserver`]).
//!
//! Both resolve to a [`Collation`]: a base order (code point, DUCET, or a CLDR tailoring) and the settings that
//! apply to it. [`Collation::sort_key`] and [`Collation::compare`] order text under it (`key`, UTS 10 with the
//! `uca-sortkey/1` format, wiki CrossDB-Sort-Key-Format), including the comparison options SQL Server names need
//! ([`SqlSensitivity`]). [`version`] identifies an order, and [`telemetry`] reports the versions and stale indexes.

pub mod bcp47;
mod key;
pub mod sqlserver;
pub mod telemetry;
pub mod version;

use std::fmt;

pub use crate::generated::collation::{CLDR_VERSION, TAILORINGS, Tailoring};
pub use version::{CollationVersion, IndexCollation, affected};

/// The sort-key format collated keys are written in (wiki CrossDB-Sort-Key-Format, `crossdb/formats.txt`).
pub const SORT_KEY_FORMAT: &str = "uca-sortkey/1";

/// The comparison strength (UTS 10, section 3.1; UTS 35 Part 5, `ks`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Strength {
    Primary,
    Secondary,
    Tertiary,
    Quaternary,
    Identical,
}

/// Handling of variable collation elements (UTS 10, section 4; UTS 35 Part 5, `ka`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Alternate {
    NonIgnorable,
    Shifted,
}

/// Case ordering (UTS 35 Part 5, `kf`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum CaseFirst {
    Off,
    Upper,
    Lower,
}

/// The UCA settings of a collation. The default is CLDR's default for every setting (UTS 35 Part 5, "Collation
/// Settings" table): tertiary strength, non-ignorable, no case level, no case ordering, no numeric ordering.
/// Non-ignorable is also CrossDB's approved default (DB 24, 2026-12-08).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct Settings {
    pub strength: Strength,
    pub alternate: Alternate,
    pub case_level: bool,
    pub case_first: CaseFirst,
    pub numeric: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            strength: Strength::Tertiary,
            alternate: Alternate::NonIgnorable,
            case_level: false,
            case_first: CaseFirst::Off,
            numeric: false,
        }
    }
}

/// The comparison flags of a SQL Server collation name, kept exactly (approved 2026-12-08: "exact via custom
/// level"). SQL Server distinguishes case, accents, kana type, width and variation selectors independently; UCA
/// strengths cannot express every combination, so CrossDB adds its own options for them, defined in the wiki
/// CrossDB-Sort-Key-Format, "SQL Server names" (approved by the user in DB 24).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct SqlSensitivity {
    pub case: bool,
    pub accent: bool,
    pub kana: bool,
    pub width: bool,
    pub variation_selectors: bool,
}

/// The order a collation starts from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Base {
    /// Code point order, which is UTF-8 byte order (SQL Server `_BIN` and `_BIN2`).
    CodePoint,
    /// The DUCET order of UTS 10 (`allkeys.txt`): `und-u-co-ducet`.
    Ducet,
    /// A CLDR collation: the CLDR root order when `None` (`und`), otherwise a shipped tailoring.
    Cldr(Option<&'static Tailoring>),
}

/// A resolved collation.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Collation {
    /// The canonical form of the name it was resolved from.
    pub name: String,
    pub base: Base,
    pub settings: Settings,
    /// Set for SQL Server names, whose comparison flags replace the UCA strength and case level.
    pub sql: Option<SqlSensitivity>,
}

impl Collation {
    /// Resolves a collation name: a SQL Server Windows collation name, or else a BCP 47 tag.
    pub fn resolve(name: &str) -> Result<Collation, Error> {
        match sqlserver::parse(name) {
            Some(result) => result,
            None => bcp47::parse(name),
        }
    }

    /// The collation's version: a content hash of everything its order depends on.
    pub fn version(&self) -> CollationVersion {
        version::of(self)
    }
}

/// A collation name that does not resolve.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Error {
    pub name: String,
    pub reason: String,
}

impl Error {
    fn new(name: &str, reason: impl Into<String>) -> Error {
        Error {
            name: name.to_string(),
            reason: reason.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "collation {:?}: {}", self.name, self.reason)
    }
}

impl std::error::Error for Error {}

/// The shipped tailoring of `locale` (a CLDR locale ID such as `de_AT`) and `kind` (a CLDR type such as
/// `phonebook`).
fn tailoring(locale: &str, kind: &str) -> Option<&'static Tailoring> {
    TAILORINGS
        .iter()
        .find(|t| t.locale == locale && t.kind == kind)
}

/// Applies a tailoring's own settings (for example Danish `[caseFirst upper]`) on top of the defaults.
fn tailoring_settings(t: Option<&Tailoring>) -> Settings {
    let mut s = Settings::default();
    if let Some(t) = t {
        for &(key, value) in t.settings {
            // The generator emits only canonical values of supported keys, so this cannot fail.
            let applied = bcp47::apply(&mut s, key, value);
            debug_assert!(applied.is_ok(), "{key}-{value}");
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_either_form() {
        assert!(matches!(
            Collation::resolve("de-u-co-phonebk").unwrap().base,
            Base::Cldr(Some(_))
        ));
        assert!(
            Collation::resolve("Finnish_Swedish_100_CI_AS")
                .unwrap()
                .sql
                .is_some()
        );
        assert!(Collation::resolve("klingon").is_err());
    }

    #[test]
    fn danish_tailoring_sets_upper_first() {
        let da = Collation::resolve("da").unwrap();
        assert_eq!(da.settings.case_first, CaseFirst::Upper);
        let explicit = Collation::resolve("da-u-kf-false").unwrap();
        assert_eq!(explicit.settings.case_first, CaseFirst::Off);
    }
}
