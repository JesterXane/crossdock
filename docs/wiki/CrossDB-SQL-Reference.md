# CrossDB SQL Reference

_Last updated: 2026-12-09, during JAM-947 (DB 24a)._

CrossDB's query languages (CrossQL and SQL) are **planned** (DB 35 onwards). This page documents the parts of the SQL surface that exist as engine code today, so the language is built on them. For the engine itself, see [CrossDB Architecture](CrossDB-Architecture).

## Collations

A collation decides how text is compared and sorted: which letters are equal, which come first, and whether case and accents matter. In CrossDB a collation is named by a string. The planned `COLLATE` clause and index definitions take this string. Today `crossdb_unicode::collation::Collation::resolve` turns a name into a resolved collation (`crossdb/crates/crossdb-unicode/src/collation/mod.rs`).

Two naming forms are accepted: BCP 47 language tags with Unicode collation keys, and SQL Server Windows collation names. A name that is a SQL Server name is read as one; any other name is read as BCP 47.

The comparison itself (collation elements and sort keys) is built in DB 24 (JAM-751), after spike JAM-944. Until then, names resolve, and versions identify the order, but strings are not yet compared by a collation.

### BCP 47 names

The syntax is the Unicode locale identifier of [UTS 35 Part 1](https://www.unicode.org/reports/tr35/#Unicode_locale_identifier), with collation keys from [UTS 35 Part 5, "Collation Settings"](https://www.unicode.org/reports/tr35/tr35-collation.html#Setting_Options).

```
<language>[-<region>][-u-<key>[-<value>]...]
```

- Subtags are case-insensitive. `-` and `_` both separate them.
- A key with no value means `true`: `sv-u-kn` is `sv-u-kn-true`.

**Languages.**

| Tag | Collation |
| -- | -- |
| `und` (also `root`, which takes no region) | The CLDR 49 root collation |
| `cs`, `da`, `de`, `es`, `fr`, `nb`, `no`, `pl`, `sv`, `tr` | The CLDR 49 tailoring of that language. `de` and `fr` use the root order. `nb` has no rules of its own and uses `no`'s, through CLDR's parent locales. |

**Regions.** A region is two letters or three digits.
- **Canonical region.** An alias in CLDR's `territoryAlias` data is replaced, as [UTS 35 Part 1, Annex C](https://www.unicode.org/reports/tr35/#LocaleId_Canonicalization) says: `de-DD` becomes `de-DE`, and `de-276` becomes `de-DE`.
  - An alias with several replacements takes the language's likely region if it is one of them, and otherwise the first. For example, `de-CS` becomes `de-RS`, because German's likely region, DE, is neither RS nor ME.
- **Validity.** The region must then be listed in CLDR's `common/validity/region.xml` ([UTS 35 Part 1, "Validity Data"](https://www.unicode.org/reports/tr35/#Validity_Data)); otherwise the name is rejected (`de-ZY`).
- **Inheritance.** The region then follows CLDR inheritance: its `parentLocales` entry, else truncation, up to the language. For example, `es-AR` goes to `es_419`, which has no collation data of its own, and then to `es`.
- CLDR 49 has its own collation data for two regions of these languages:
  - `de-AT`: its phonebook order makes ä, ö and ü separate letters. It is supported, and so is `de-040`, its alias.
  - `fr-CA`: it sets backwards secondary weights, which CrossDB does not support, so `fr-CA` is rejected.
- Any other region, for example `de-CH`, uses its language's collation.
- The canonical name keeps the canonical region.

**Keys.** Values are the canonical values of CLDR's `common/bcp47/collation.xml`.

| Key | Values | Default | Meaning |
| -- | -- | -- | -- |
| `co` | `standard`; `phonebk` (de, de-AT); `ducet` (und only) | `standard` | The collation type. `und-u-co-ducet` is the plain DUCET order of [UTS 10](https://www.unicode.org/reports/tr10/). A type the locale does not have in CLDR, even by inheritance, falls back to `standard`, as [UTS 35 Part 5, "Collation Element"](https://www.unicode.org/reports/tr35/tr35-collation.html#Collation_Element) says. For example, `sv-u-co-phonebk` is Swedish standard order. |
| `ks` | `level1`, `level2`, `level3`, `level4`, `identic` | `level3` | Strength: base letters only; plus accents; plus case and variants; plus the quaternary level; plus code points. |
| `ka` | `noignore`, `shifted` | `noignore` | Whether spaces and punctuation are ignored (`shifted`) or compared (`noignore`). |
| `kc` | `true`, `false` | `false` | A case level between the secondary and tertiary levels. |
| `kf` | `upper`, `lower`, `false` | `false`, except `da`: `upper` | Whether upper or lower case sorts first. |
| `kn` | `true`, `false` | `false` | Numeric ordering: digit sequences compare by value, so `A-21` sorts before `A-123`. |

The defaults are CLDR's (UTS 35 Part 5, "Collation Settings"). A language's own CLDR settings apply on top of them, for example Danish `[caseFirst upper]`, and keys in the name apply last.

**Not accepted, with the reason given in the error:**
- `kb` (backwards secondary weights);
- `kk` (normalization setting);
- `kr` (script reordering);
- `kv` and `vt` (variable top);
- `kh` (deprecated by CLDR);
- `co` types that CLDR has for the locale but CrossDB does not ship, for example `search`, `eor`, or `trad` for Spanish and Swedish;
- `co` values that are not CLDR collation types;
- keys that are not collation keys, for example `ca`;
- script and variant subtags;
- extensions other than `-u-`, private use, and `-u-` attributes;
- repeated keys.

An older LDML alias value, for example `ks-primary` or `kn-yes`, is mapped to its canonical value (`ks-level1`, `kn-true`), as UTS 35 Part 1, Annex C says. Aliases longer than 8 characters, for example `secondary`, cannot be a subtag, so they never reach this step.

**Canonical form.** The canonical form follows [UTS 35 Part 1](https://www.unicode.org/reports/tr35/#Canonical_Unicode_Locale_Identifiers): lowercase language, the canonical region in uppercase, keys in alphabetical order, canonical values, and `true` values omitted. A `co` type that fell back keeps the value given, so `sv-u-co-phonebk` stays as written; its version is the same as `sv`'s. For example, `DE_at-U-KS-Level1-CO-phonebk` becomes `de-AT-u-co-phonebk-ks-level1`.

### SQL Server names

SQL Server Windows collation names are accepted as aliases ([Windows collation name (Transact-SQL)](https://learn.microsoft.com/en-us/sql/t-sql/statements/windows-collation-name-transact-sql)):

```
<designator>[_<version>]_{CI|CS}_{AI|AS}[_KS][_WS][_VSS][_SC][_UTF8]
<designator>[_<version>]_{BIN|BIN2}[_UTF8]
```

Matching is case-insensitive. The flags must come in this order.

| Designator | CrossDB collation |
| -- | -- |
| `Latin1_General` | CLDR root (`und`) |
| `German_PhoneBook` | `de-u-co-phonebk` |
| `Finnish_Swedish` | `sv` |
| `Modern_Spanish` | `es` |
| `French` | `fr` |
| `Polish` | `pl` |
| `Turkish` | `tr` |
| `Czech` | `cs` |
| `Norwegian` | `no` |
| `Danish_Norwegian`, `Danish_Greenlandic` | `da` |

- **Flags.** `CI`/`CS` (case), `AI`/`AS` (accents), `KS` (kana type), `WS` (width) and `VSS` (variation selectors) are kept exactly as given. UCA strengths cannot express every combination: `CS_AS` without `WS` is case-sensitive but width-insensitive, while UCA's tertiary level distinguishes both. So CrossDB adds its own comparison options for these flags. Their weights are designed in spike JAM-944.
- **Version.** None (version 80), `90`, `100` or `140`. Every version maps to CrossDB's current tables (Unicode 18.0.0 and CLDR 49), not to Microsoft's tables for that version. The order can therefore differ from SQL Server's for the same name.
- **`_BIN` and `_BIN2`** both mean code point order, which for UTF-8 is byte order. SQL Server's legacy `_BIN` order compares the first character as a UTF-16 code unit and then bytes ([Collation and Unicode support](https://learn.microsoft.com/en-us/sql/relational-databases/collations/collation-and-unicode-support)); CrossDB does not reproduce it.
- **`_SC` and `_UTF8`** are accepted and change nothing: CrossDB stores UTF-8 and covers every code point.
- **CrossDB extensions.** Every designator takes every version and every flag combination of the grammar above, including combinations SQL Server rejects. This was approved on 2026-12-09. According to [Collation and Unicode support](https://learn.microsoft.com/en-us/sql/relational-databases/collations/collation-and-unicode-support):
  - `_VSS` exists only on `Japanese_Bushu_Kakusu_140` and `Japanese_XJIS_140`;
  - `_UTF8` cannot be applied to a collation without supplementary-character (`_SC`) or `_VSS` support, nor to the `_BIN` collations.

  So `Latin1_General_CI_AS_VSS`, `Latin1_General_CI_AS_UTF8` and `Latin1_General_BIN_UTF8` resolve in CrossDB but not in SQL Server. The same goes for a version that SQL Server does not have for a designator.
- **Canonical form.** Microsoft's spelling of the designator and the flags, without the version, `_SC` or `_UTF8`. `_BIN` is written `_BIN2`. For example, `finnish_swedish_140_cs_ai_ks_ws_vss` becomes `Finnish_Swedish_CS_AI_KS_WS_VSS`.

`Norwegian` and `Danish_Greenlandic` are named on Microsoft Learn's System Center VMM collation mapping page. The SQL Server collation pages listed above do not list them; this is not verified against a SQL Server instance.

### Versions and rebuilds

Every resolved collation has a version: format 1, plus an XXH3-128 hash of everything its order depends on. That is the Unicode and CLDR versions, the base order, the tailoring rules, and the resolved settings and flags (`crossdb/crates/crossdb-unicode/src/collation/version.rs`).

- Two names with the same order have the same version. For example, `nb` and `no` share one, and so do `de`, `fr` and `und`.
- An index records the version it was built with. `affected()` lists the indexes to rebuild: those whose recorded version differs from the current one, or whose name no longer resolves.
- Rebuilds run on request. Automatic rebuild is planned (JAM-946).
- Versions are not yet written to disk. When the catalog stores them (DB 25), their encoding becomes a registered format (rule 14).
