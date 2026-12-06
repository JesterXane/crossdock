---
ticket: JAM-11
title: 07. Define 20 items with units of measure
summary: PIM foundation — Crossdock.Pim and Crossdock.Infrastructure; Rec 20/21 units with X12 and GS1 mappings; role-keyed pack hierarchy with FK-enforced containment; GTINs; conversion API; 20 seed items; normalization, no-DB-code and change-tracking rules
---

# Proof of done: JAM-11, 07. Define 20 items with units of measure (PIM 1)

- **Issue:** https://linear.app/jgodowns/issue/JAM-11/07-define-20-items-with-units-of-measure
- **Epic:** JAM-49, PIM: product information management (PIM 1 of 34)
- **Branch:** `jamesgodowns21/jam-11-07-define-20-items-with-units-of`, created from `origin/main` at `4ec780e`

## Summary

The user expanded JAM-11 from "20 items with units of measure" into the foundation of a from-scratch, industry-agnostic product information management system. Their decisions are recorded on the epic, JAM-49. This ticket delivers:

- **Two new projects.** `Crossdock.Pim` is a new module. `Crossdock.Infrastructure` is a new shared project for cross-cutting technical code: change tracking, UUIDv7 keys and normalization annotations.
- **Three new global rules in CLAUDE.md:**
  - **Rule 5, normalization:** BCNF at least, plus 4NF/5NF where they apply; no nullable columns without a written reason; indexed foreign keys and query paths.
  - **Rule 6:** no database code (stored procedures, triggers, views or functions).
  - **Rule 7:** change tracking is always on.
- **Rule 1 is widened:** modules may now reference `Infrastructure` as well as `Contracts`.
- **Units of measure:**
  - UN/CEFACT Rec 20 codes for units: `EA` is the base unit, plus mass and length units.
  - Rec 21 package types, used as units with the X prefix (`XCS`, `XPX`, `XPK`).
  - Data-driven mapping tables for external codes, seeded with X12 005010 and GS1 GDSN 3.1.39.
- **A pack hierarchy keyed by GS1 role:** BASE, INNER, CASE, PALLET, DISPLAY_SHIPPER, DISPLAY_READY_PALLET and TRANSPORT_LOAD.
  - Each level stores only what it directly contains, so eaches are always computed, never stored.
  - Which role may contain which is data, and foreign keys enforce it in the database.
- **GTINs with check-digit validation.** Seed GTINs use GS1 prefix 952, which GS1 reserves for demonstrations.
- **Decimal unit conversion,** returning a `Result<T, TError>` with typed errors.
- **The `/api/pim/v1` HTTP API:** keyset paging, lookup by ID and by SKU, and conversions. Errors use RFC 9457 Problem Details with a `code` and `traceId`, app-wide.
- **20 seed items,** a broadline mix of 4 verticals × 5 shapes, loaded at startup by the migration.
- **A BenchmarkDotNet project** that seeds 1,000,000 items.

## Steps

| Step | Status |
| -- | -- |
| Add `Crossdock.Pim`, referencing `Contracts` and `Infrastructure` only; ModuleBoundaryTests 5 → 6 | Done |
| Global rules 5–7 in CLAUDE.md; EF model normalization test | Done |
| Units: Rec 20 + Rec 21, X12 005010 and GS1 mappings, codes verified with sources | Done; sources below |
| `Crossdock.Infrastructure` (UUIDv7, normalization annotations, change tracking); rule 1 updated | Done |
| Change tracking (rule 7) with insert/update/delete/rollback tests | Done |
| No database code (rule 6) test | Done |
| Item: UUIDv7 key, unique SKU, description, base unit EA; no price (Pricing owns it, JAM-58) | Done |
| Pack hierarchy keyed by role with dims, weights, GTINs, contents/TI×HI | Done |
| HTTP API, Problem Details, OpenAPI | Done |
| Query-plan test and 1M-item benchmark | Done |
| Conversion with typed errors, fractional results flagged | Done |
| Test: 3 cases of a 12-pack equal 36 each | Done |
| Test: an unknown unit fails with a clear error | Done |
| Seed 20 items through a committed migration | Done |
| Load the 20 items at startup | Done |
| Data Model wiki page | Done |

## Done-when evidence

**Done when:** Both tests pass, the 20 items load at startup, and the normalization test passes on the whole model.

```
> dotnet build --no-incremental
Build succeeded.
    0 Warning(s)
    0 Error(s)

> dotnet test tests/Crossdock.Pim.Tests --no-build
Passed!  - Failed: 0, Passed: 91, Skipped: 0, Total: 91 - Crossdock.Pim.Tests.dll (net10.0)
> dotnet test tests/Crossdock.PostMerge.Tests --no-build
Passed!  - Failed: 0, Passed: 34, Skipped: 0, Total: 34 - Crossdock.PostMerge.Tests.dll (net10.0)
> dotnet test tests/Crossdock.Tests --no-build
Passed!  - Failed: 0, Passed: 22, Skipped: 0, Total: 22 - Crossdock.Tests.dll (net10.0)   (build agent's run)
```

The two required tests are in `tests/Crossdock.Pim.Tests/PackConversionTests.cs`:

- 3 CASE of HK-1001 (case of 12) converts to 36 EA.
- An unknown unit returns `ConversionErrorCode.UnknownUnit` with a message naming the code.

**The 20 items load at startup:** `PimApiTests` starts the real app on a temporary database file. The startup service applies the migration, and `GET /api/pim/v1/items?limit=8` returns the 20 seed items across 3 pages.

**Normalization:** `NormalizationTests` passes on every module's DbContext, which is PimDbContext today. Negative tests confirm it catches each kind of violation:

- a non-key determinant, a partial-key determinant, an undeclared column;
- a nullable column without a reason;
- delimited-list, primitive-collection and JSON columns;
- a missing FK index, a missing business-key index, a missing query-path index.

**Query plans:** every SQL statement the catalog issues plans as an index SEARCH, never a SCAN. The scan allowlist is empty.

**No database code:** the migration and create scripts contain no TRIGGER, VIEW, PROCEDURE or FUNCTION. The model maps no views or functions.

**Change tracking:**
- An insert, an update and a delete each produce correct change-log rows, in the same SaveChanges.
- A failed save writes none, and a rolled-back transaction writes none.
- A missing actor throws.
- The migration writes no change-log rows; the migration file is the record of seed data.

**Containment rules are enforced by the database.** Inserts made straight through the DbContext, bypassing C# validation, fail with SQLite foreign-key error 787 for:
- a pallet configuration on a contents role;
- a contents row on a pallet-config role;
- a disallowed pairing, such as a TRANSPORT_LOAD containing BASE.

**Local test-run caveat:** on this machine `dotnet test` sometimes aborts with "vstest.console process failed to connect to testhost". The machine has run out of local TCP ports (about 20,000 sockets in TIME_WAIT, and about 8,700 stuck sockets traced to Autodesk CER Service). The tests themselves open no sockets. Rerunning works, and CI on Linux is the authoritative run.

**Benchmark** (`dotnet run -c Release --project benchmarks/Crossdock.Pim.Benchmarks -- --filter '*'`, 1,000,000 items, Intel Core Ultra 9 185H, .NET 10.0.15, BenchmarkDotNet ShortRun). This was run before the later schema changes (containment tables), which don't touch the benchmarked queries:

| Benchmark | Mean | Allocated |
| -- | -- | -- |
| GetById | 374.0 µs | 176 KB |
| GetBySku | 365.5 µs | 176 KB |
| KeysetPage100 | 2,741 µs | 2,064 KB |
| ConvertCasesToEaches | 306.5 µs | 155 KB |

## Unit-code sources (primary, provided by the user)

- **UN/ECE Recommendation 20, Revision 17** (`rec20_Rev17e-2021.xlsx`):
  - Package codes CS, PF, PK, BX, CA, CT, PA and PL have status X. The intro says they were "flagged for deletion", and that Rec 21 codes are used as units with an "X" prefix (example: Rec 21 `AE` becomes Rec 20 `XAE`).
  - EA "each" (informative annex, level 3), H87 and C62 are active.
  - KGM, GRM, LBR, ONZ, MMT, CMT, MTR, INH and FOT are active.
- **UN/ECE Recommendation 21, Revision 12** (`rec21_Rev12e_Annex-V-VI_2021.xls`):
  - CS "Case", PX "Pallet", PK "Package" ("Standard packaging unit").
  - There is no dedicated inner-pack code.
  - Rec 21 `IG` means "Package, paper wrapped", while X12 `IG` means Inner Package. That's why codes are never passed through between code sets.
- **X12 element 355** (via Stedi's 004010, 005010 and 008010 pages):
  - CA Case, IG Inner Package (005010 and later), PL Pallet/Unit Load, EA, KG, GR, LB, OZ, MM, CM, MR, IN (inch), FT.
  - X12 `CS` is Cassette.
- **GS1 GDSN and Shared Code Lists, release 3.1.39, 2026-10-05** (`GDSN_and_Shared_Code_Lists_r3p1p39_i1_5October2026.xlsx`), TradeItemUnitDescriptorCode: BASE_UNIT_OR_EACH, PACK_OR_INNER_PACK, CASE, PALLET, DISPLAY_SHIPPER, MIXED_MODULE ("Display Ready Pallet") and TRANSPORT_LOAD, all current.

## Data model: functional dependencies and normal form

The full detail is on the wiki Data Model page. No table has a nullable column. Every FD below is declared in the model and checked by `NormalizationTests`. No table has a non-trivial multi-valued or join dependency, so all are also in 4NF and 5NF.

| Table | Functional dependencies | NF |
| -- | -- | -- |
| `pim_measure_dimensions`, `pim_units_of_measure`, `pim_package_types`, `pim_pack_level_roles`, `pim_code_schemes`, `pim_locales`, `pim_channels` | Code → Name (units also → DimensionCode) | BCNF |
| `pim_contents_roles`, `pim_pallet_config_roles` | key only (LevelRoleCode) | BCNF, 5NF |
| `pim_contents_rules`, `pim_pallet_config_rules` | key only (LevelRoleCode, ContainedLevelRoleCode) | BCNF, 5NF |
| `pim_external_{unit,package_type,level_role}_codes` | (Scheme, Version, ExternalCode) → InternalCode | BCNF |
| `pim_external_{unit,package_type,level_role}_outbound` | (Scheme, Version, InternalCode) → ExternalCode; (Scheme, Version, ExternalCode) → InternalCode | BCNF (both determinants are candidate keys) |
| `pim_items` | Id → Sku, BaseUnitCode; Sku → Id, BaseUnitCode | BCNF |
| `pim_item_descriptions` | (ItemId, LocaleCode, ChannelCode) → Text | BCNF |
| `pim_pack_levels` | (ItemId, LevelRoleCode) → Length, Width, Height, LengthUnitCode, GrossWeight, NetWeight, WeightUnitCode | BCNF |
| `pim_pack_level_package_types` | (ItemId, LevelRoleCode) → PackageTypeCode | BCNF (subtype) |
| `pim_pack_level_contents` | (ItemId, LevelRoleCode) → ContainedLevelRoleCode, Quantity | BCNF (subtype) |
| `pim_pallet_configs` | (ItemId, LevelRoleCode) → ContainedLevelRoleCode, Ti, Hi | BCNF (subtype; Ti × Hi never stored) |
| `pim_pack_level_gtins` | (ItemId, LevelRoleCode) → Gtin; Gtin → ItemId, LevelRoleCode | BCNF |
| `pim_change_sets` | Id → Actor, OccurredAtUtc, CorrelationId | BCNF |
| `pim_changes` | (ChangeSetId, Seq) → TableName, Operation | BCNF |
| `pim_change_keys` | (ChangeSetId, Seq, KeyColumn) → KeyValue | BCNF |
| `pim_change_columns` | key only | BCNF, 5NF |
| `pim_change_old_values` / `pim_change_new_values` | (ChangeSetId, Seq, Column) → OldValue / NewValue | BCNF |

## Seed items

There are 20 items: 4 verticals (home & kitchen HK, industrial MRO, food & beverage FB, health & personal care HP), each with 5 hierarchy shapes:

- each → case → pallet
- each → inner (100) → case → pallet
- each → inner (6 or 12) → case → pallet
- each → case
- each only

All GTINs are under GS1 demo prefix 952, with valid check digits. The full list is in `PimSeed.Items.cs` and on the Data Model page.

## Commits and branch

| Commit | Message |
| -- | -- |
| `e4c0001` | JAM-11: PIM foundation: items, units, pack hierarchy, GTINs, conversion |
| (next) | JAM-11: proof of done |

## Files changed

74 files in `e4c0001`, about 13,350 lines added. The main groups:

| Area | Files |
| -- | -- |
| Rules and config | `CLAUDE.md` (rules 1, 5, 6, 7, layout), `.config/dotnet-tools.json` (dotnet-ef 10.0.15), `.gitignore` (SQLite files), `Crossdock.slnx` |
| App host | `Program.cs`, `ErrorResponses.cs` (new; global Problem Details), `appsettings.json` (connection string), `Crossdock.App.csproj` |
| Contracts | `Result.cs`, `Pim/ItemDto.cs`, `Pim/ConversionResult.cs`, `Pim/Errors.cs`, `Pim/IItemCatalog.cs` |
| Infrastructure (new) | `Keys/UuidV7.cs`, `Normalization/NormalizationAnnotations.cs`, `ChangeLog/*` (interceptor, model, builder, base context, actor context, formatter) |
| PIM module (new) | `PimModule.cs`, `Data/PimDbContext.cs`, entities, seed, `ContainmentRulesReader.cs`, design-time factory, migration `20261206010104_PimFoundation`, `Domain/Gtin.cs`, `LevelRoles.cs`, `PackHierarchy.cs`, `ContainmentRules.cs`, `Catalog/ItemCatalog.cs`, `ItemCursor.cs`, `Http/PimEndpoints.cs`, `Startup/PimDatabaseMigrator.cs` |
| Tests | `tests/Crossdock.Pim.Tests` (new: GTIN, conversion, hierarchy, containment constraints, seed, change log, catalog, API, query plans); `tests/Crossdock.Tests` (module boundaries, normalization, declared query paths, no DB code, change-log rule, error responses, Result) |
| Benchmarks (new) | `benchmarks/Crossdock.Pim.Benchmarks` |
| Wiki | `Data-Model.md` (new), `Architecture.md`, `Domain-Guide.md`, `Setup-and-Run.md`, `Home.md` |

## Decisions

Approved by the user unless marked Claude.

| Decision | Approved by |
| -- | -- |
| Expand JAM-11 into the start of a from-scratch PIM; epic JAM-49 with sub-issues (PIM-N titles); Learn sections for SME growth | User |
| Module `Crossdock.Pim`; attribute model = schema-driven families (PIM 3) with typed normalized value tables | User |
| Global normalization rule: BCNF minimum, 4NF/5NF where applicable; event payloads normalized too | User |
| Normalization checks: automated model test (1NF structure, declared FDs, nullables, 2NF/3NF, indexes), query-plan test, 1M-item benchmark, FD notes, Data Model wiki | User |
| No stored procedures, triggers, views or user-defined functions (rule 6) | User |
| Change tracking always on, via an app-level interceptor into normalized per-module log tables in the same transaction; actor from `IActorContext` | User |
| `Crossdock.Infrastructure` shared project; rule 1 widened | User |
| Change tracking built in JAM-11 | User |
| Seed data recorded by the migration itself, not as change-log rows (migration ~2.7 MB → ~370 KB) | User |
| UUIDv7 primary keys; SKU unique business key; SKU + GTIN per pack level; GS1 prefix 952 for seed | User |
| Prices live outside the PIM (Pricing, JAM-58 / OMS 14) | User |
| Locale and channel scoping from day one (en-US; DEFAULT and EDI channels) | User |
| Units: Rec 20 + Rec 21 canonical, base unit EA; data-driven external-code mapping split per kind (inbound many→1, outbound 1→1); X12 005010 (inner = IG, pallet = PL); GS1 GDSN 3.1.39 | User |
| Pack levels keyed by role; parent-child "contains" (eaches computed); optional facts in subtype tables; descriptions scoped (item, locale, channel) | User |
| Three extra GS1 roles (DISPLAY_SHIPPER, DISPLAY_READY_PALLET, TRANSPORT_LOAD) with GS1-based containment; PALLET may hold CASE, INNER or BASE | User |
| Containment rules enforced by foreign keys, split by kind (contents vs pallet-config roles and rules), strict BCNF | User |
| Conversion: role codes plus EA alias; decimal quantities; fractional results returned and flagged; `Result<T, TError>` | User |
| API: versioned REST `/api/pim/v1`, Problem Details with `code`, OpenAPI, keyset paging (default 100, max 1000), items by ID and by SKU | User |
| Error codes and status mapping (ItemNotFound 404, InvalidItemId 400, InvalidQuantity 400, UnknownUnit 400, UnitNotSupportedByItem 422, QuantityOutOfRange 422); global Problem Details with `traceId` and generic codes (RouteNotFound, InternalError, BadRequest, …); no stack traces | User |
| Error test via a throwing catalog registered only by the test host | User |
| Packages: EF Core Sqlite/Design, Mvc.Testing, OpenApi 10.0.15; BenchmarkDotNet 0.15.8 | User (latest 10.0.x, exact pins) |
| Tests: per-module project plus global rule tests in `Crossdock.Tests` | User |
| Broadline seed: 4 verticals × 5 items, industry-agnostic code | User |
| Seed names, SKU format (HK-/MRO-/FB-/HP-), deterministic seed IDs, pallet tare weights | Claude (build agent). **Open for review.** |
| Change-log details: inserts and deletes log every column, updates only changed ones; `ChangeLoggedDbContext` base refuses to save without the interceptor | Claude. **Open for review.** |
| DTO field shapes, cursor format (base64url of last Id), first page searches `Id > Guid.Empty` | Claude, within approved API. **Open for review.** |
| Normalization annotation names (`HasFunctionalDependency`, `HasQueryPath`, `IsNullableBecause`, `IsAtomicBecause`) | Claude. **Open for review.** |
| Table, entity, FK and index names (EF defaults for FKs and indexes); `Restrict` on rule foreign keys; `ContainmentRules` throws on broken reference data | Claude. **Open for review.** |
| Check constraints (Ti > 0, Hi > 0, GTIN length 14, Operation in I/U/D) | Claude. **Open for review.** |

## Open items

- **Study (30 min):** learn the pack hierarchy (each, inner pack, case, pallet; search "GS1 packaging levels"), and write five sentences on why unit-of-measure errors are a common cause of order problems.
- **Local port exhaustion** (Autodesk CER Service sockets): restarting the service didn't clear it; a reboot is needed.
- **Rerun the benchmark** after the containment-table changes, for current numbers.
