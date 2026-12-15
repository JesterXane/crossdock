# Data Model

_Last updated: 2026-12-14, during JAM-680 (ARCH 13): the retry policy's BackoffMultiplier is integer hundredths._

This page describes every relational table, as built. Each module owns its tables, prefixed with the module name. Two modules have tables so far: PIM (`Crossdock.Pim`, prefix `pim_`, migration `PimFoundation`) and Messaging (`Crossdock.Messaging`, prefix `messaging_`, migrations `MessagingFoundation` to `MessagingRequestReply`). Both are SQLite, accessed through EF Core. Since MSG 9 a module can also opt in to the transactional outbox and inbox tables of the shared `Crossdock.Eventing` project, under its own prefix; no production module has done so yet (see [Transactional outbox and inbox](#transactional-outbox-and-inbox-opt-in-per-module)).

## Rules every table follows

From rule 5 in `CLAUDE.md`, checked automatically:

- **BCNF at least.** Every determinant is a candidate key. Each table declares its functional dependencies in the EF model (`HasFunctionalDependency`), and `NormalizationTests` fails if a determinant is not the primary key or a unique index, or if a non-key column is not covered by a dependency from a candidate key.
- **1NF structure.** Every table has a primary key. No JSON columns, no primitive collections, no delimited lists.
- **No nullable columns** without a written reason (`IsNullableBecause`). The PIM tables have none: optional facts live in their own subtype tables.
- **Copied columns** carry a written reason too (`IsCopiedBecause`, since MSG 8): a column that repeats a fact of another table says which one and why, and application code keeps the copy equal (in `messaging_unstored_late_replies`, below, and since MSG 9 the `AggregateId` column of each outbox event table, which carries the same reason annotation). It is not checked automatically beyond the reason being present in the model; the module's own tests check the copy rule.
- **Indexes.** Every foreign key, business key (SKU, GTIN) and declared query path has an index. `QueryPlanTests` runs `EXPLAIN QUERY PLAN` on every SQL statement the PIM API and the Messaging topic registry issue and fails on a table scan.
- **No database code** (rule 6): no triggers, views, stored procedures or user-defined functions. Check constraints are allowed.
- **Change log** (rule 7): every insert, update and delete is logged in the module's change-log tables, in the same transaction.

### Rule 5 from schema files (ORM 3)

PIM and Messaging also have schema files, written for the ORM that replaces EF Core: `src/Modules/Crossdock.Pim/pim.cxs` and `src/Modules/Crossdock.Messaging/messaging.cxs` ([ORM Schema Format](ORM-Schema-Format)). The app does not read them yet; ORM 12 (JAM-969) moves the modules onto them, and until then the EF model and the tests above are what the app runs. The ORM's compiler (`orm/crates/orm-compile`) checks rule 5 on a schema file before any code is generated, and refuses it with the file, line, column and rule:

- **Keys and 1NF.** Every table has a primary key (the parser). Every nullable column has a written reason, and so does a `json` or `document` column (the parser). A text or binary column named `*_list`, `*_csv` or `*_ids` needs a reason too (`delimited-list`).
- **Foreign keys** point at a primary key or a `unique` set, with the same types (`bad-foreign-key`).
- **BCNF.** For each written `fd X -> Y`, X's closure under the candidate keys' dependencies and the written ones must be every column (`not-bcnf`), and X must hold a declared key (`undeclared-key`).
- **4NF and 5NF.** An `mvd`'s left side must be a superkey (`not-4nf`). A `jd` must be implied by the candidate keys, tested with the chase (`not-5nf`).
- **Optional facts.** A table whose primary key is also a foreign key to another table's primary key is recorded as a subtype table.
- **Indexes.** Every primary key, business key, foreign key and query path gets an index; the compiler derives any that no declared index covers.

The schema files leave out the change-log tables, which CrossDB's engine owns (rule 7), and drop the module prefix from table names (`pim.items`; JAM-960 decisions 27 and 28). Compiled, PIM has 24 tables and Messaging 81 (`cargo run -q -p orm-compile-demo -- modules` in `orm/`). The DDL the compiler emits carries the declarations (`BUSINESS KEY`, `FUNCTIONAL DEPENDENCY`, `PATH`, `NULLABLE REASON`, …), which CrossDB will store and re-check at DDL time (DB 57, planned).

The ORM's query checker (`orm/crates/orm-query`, ORM 4) then binds every CHECK constraint and declared query against that DDL with CrossDB's binder, and plans each declared query under `SCAN POLICY FORBID`: a query no index serves fails the build (`query-scan`), which is rule 5's "no API query does a full table scan" checked before the code exists. Both module files check: PIM's 3 CHECK constraints and Messaging's 53 (`cargo run -q -p orm-query-demo -- modules` in `orm/`). Neither declares a query yet; ORM 12 (JAM-969) adds them. A column `default` must fit its type, range, scale and length (`bad-default`).

Keys: entities use UUIDv7 primary keys (time-ordered). Weak entities use composite natural keys. Reference tables use their code as the key.

## Diagram

```mermaid
erDiagram
    pim_measure_dimensions ||--o{ pim_units_of_measure : "measures"
    pim_units_of_measure ||--o{ pim_items : "base unit"
    pim_items ||--o{ pim_item_descriptions : "described by"
    pim_locales ||--o{ pim_item_descriptions : "locale"
    pim_channels ||--o{ pim_item_descriptions : "channel"
    pim_items ||--|{ pim_pack_levels : "packed as"
    pim_pack_level_roles ||--o{ pim_pack_levels : "role"
    pim_pack_level_roles ||--o| pim_contents_roles : "holds a quantity"
    pim_pack_level_roles ||--o| pim_pallet_config_roles : "holds Ti x Hi"
    pim_contents_roles ||--|{ pim_contents_rules : "may contain"
    pim_pallet_config_roles ||--|{ pim_pallet_config_rules : "may be built from"
    pim_pack_level_roles ||--o{ pim_contents_rules : "contained role"
    pim_pack_level_roles ||--o{ pim_pallet_config_rules : "contained role"
    pim_contents_rules ||--o{ pim_pack_level_contents : "allows"
    pim_pallet_config_rules ||--o{ pim_pallet_configs : "allows"
    pim_units_of_measure ||--o{ pim_pack_levels : "length / weight unit"
    pim_pack_levels ||--o| pim_pack_level_package_types : "package type"
    pim_package_types ||--o{ pim_pack_level_package_types : "type"
    pim_pack_levels ||--o| pim_pack_level_contents : "contains"
    pim_pack_levels ||--o| pim_pallet_configs : "pallet of"
    pim_pack_levels ||--o| pim_pack_level_gtins : "identified by"
    pim_code_schemes ||--o{ pim_external_unit_codes : "scheme"
    pim_units_of_measure ||--o{ pim_external_unit_codes : "inbound"
    pim_external_unit_codes ||--o| pim_external_unit_outbound : "preferred"
    pim_package_types ||--o{ pim_external_package_type_codes : "inbound"
    pim_external_package_type_codes ||--o| pim_external_package_type_outbound : "preferred"
    pim_pack_level_roles ||--o{ pim_external_level_role_codes : "inbound"
    pim_external_level_role_codes ||--o| pim_external_level_role_outbound : "preferred"
    pim_change_sets ||--|{ pim_changes : "contains"
    pim_changes ||--|{ pim_change_keys : "row key"
    pim_changes ||--|{ pim_change_columns : "columns"
    pim_change_columns ||--o| pim_change_old_values : "old"
    pim_change_columns ||--o| pim_change_new_values : "new"

    pim_items {
        TEXT Id PK "UUIDv7"
        TEXT Sku UK
        TEXT BaseUnitCode FK
    }
    pim_pack_levels {
        TEXT ItemId PK
        TEXT LevelRoleCode PK
        TEXT Length
        TEXT Width
        TEXT Height
        TEXT LengthUnitCode FK
        TEXT GrossWeight
        TEXT NetWeight
        TEXT WeightUnitCode FK
    }
    pim_pack_level_contents {
        TEXT ItemId PK
        TEXT LevelRoleCode PK
        TEXT ContainedLevelRoleCode FK
        TEXT Quantity
    }
    pim_pallet_configs {
        TEXT ItemId PK
        TEXT LevelRoleCode PK
        TEXT ContainedLevelRoleCode FK
        INTEGER Ti
        INTEGER Hi
    }
    pim_pack_level_gtins {
        TEXT ItemId PK
        TEXT LevelRoleCode PK
        TEXT Gtin UK "14 digits"
    }
```

SQLite stores EF decimals as TEXT. Quantities, dimensions and weights are `decimal` in C#.

## Tables

For each table: its key, its functional dependencies (FDs), and the normal form it reaches. "→" means "determines".

### Reference data (seeded by the migration)

| Table | Key | FDs | Normal form and why |
| -- | -- | -- | -- |
| `pim_measure_dimensions` | `Code` | Code → Name | BCNF: the only determinant is the key. Seed: COUNT, MASS, LENGTH. |
| `pim_units_of_measure` | `Code` (UN/CEFACT Rec 20) | Code → Name, DimensionCode | BCNF: the only determinant is the key. A unit's dimension is a fact about the unit, so it lives here, not on the rows that use the unit. |
| `pim_package_types` | `Code` (UN/CEFACT Rec 21) | Code → Name | BCNF. Seed: XPK Package, XCS Case, XPX Pallet. |
| `pim_pack_level_roles` | `Code` | Code → Name | BCNF. Seed: BASE, INNER, CASE, PALLET, DISPLAY_SHIPPER, DISPLAY_READY_PALLET, TRANSPORT_LOAD. |
| `pim_contents_roles` | `LevelRoleCode` | none (all-key) | BCNF, 5NF. A subtype of the role: roles whose levels hold a quantity of one contained level. Seed: INNER, CASE, DISPLAY_SHIPPER, TRANSPORT_LOAD. |
| `pim_pallet_config_roles` | `LevelRoleCode` | none (all-key) | BCNF, 5NF. A subtype of the role: roles whose levels hold Ti × Hi of one contained level. Seed: PALLET, DISPLAY_READY_PALLET. |
| `pim_contents_rules` | (LevelRoleCode, ContainedLevelRoleCode) | none (all-key) | BCNF, 4NF and 5NF: one row per allowed pair. The FK to `pim_contents_roles` means only a contents role can have contents rules. |
| `pim_pallet_config_rules` | (LevelRoleCode, ContainedLevelRoleCode) | none (all-key) | BCNF, 4NF and 5NF: one row per allowed pair. The FK to `pim_pallet_config_roles` means only a pallet-config role can have these rules. |
| `pim_code_schemes` | `Code` | Code → Name | BCNF. Seed: X12, GS1_GDSN_TIUD. |
| `pim_locales` | `Code` | Code → Name | BCNF. Seed: en-US. |
| `pim_channels` | `Code` | Code → Name | BCNF. Seed: DEFAULT, EDI. |

Seeded containment rules (from the GS1 trade item unit descriptor definitions):

| Role | Roles table | May contain |
| -- | -- | -- |
| INNER | `pim_contents_roles` | BASE |
| CASE | `pim_contents_roles` | BASE, INNER |
| PALLET | `pim_pallet_config_roles` | BASE, INNER, CASE |
| DISPLAY_SHIPPER | `pim_contents_roles` | BASE, CASE |
| DISPLAY_READY_PALLET | `pim_pallet_config_roles` | CASE |
| TRANSPORT_LOAD | `pim_contents_roles` | PALLET, DISPLAY_READY_PALLET |

A new rule is a new row, not new code. The kind of containment is not a column anywhere: it is which roles table a role is in, so every table stays in BCNF with no constant columns.

The database enforces the rules itself, with foreign keys only (no triggers):
- `pim_pack_level_contents` (LevelRoleCode, ContainedLevelRoleCode) → `pim_contents_rules`, covered by `IX_pim_pack_level_contents_LevelRoleCode_ContainedLevelRoleCode`.
- `pim_pallet_configs` (LevelRoleCode, ContainedLevelRoleCode) → `pim_pallet_config_rules`, covered by `IX_pim_pallet_configs_LevelRoleCode_ContainedLevelRoleCode`.

So a contents row is accepted only for a contents role and an allowed pair, and a pallet configuration only for a pallet-config role and an allowed pair. These keys sit beside the existing ones from each row to its own level (ItemId, LevelRoleCode) and to the contained level of the same item (ItemId, ContainedLevelRoleCode). One rule the schema cannot express: a role must not be in both roles tables. The rules are reference data changed only by migrations, so a test checks the migrated data.

### External code mapping

One pair of tables per internal kind (unit, package type, level role), so each mapping has a real foreign key to the table it maps to.

| Table | Key | FDs | Normal form and why |
| -- | -- | -- | -- |
| `pim_external_<kind>_codes` (inbound) | (SchemeCode, SchemeVersion, ExternalCode) | (SchemeCode, SchemeVersion, ExternalCode) → InternalCode | BCNF: the only determinant is the key. Many external codes may map to one internal code, so InternalCode determines nothing. |
| `pim_external_<kind>_outbound` | (SchemeCode, SchemeVersion, InternalCode); unique (SchemeCode, SchemeVersion, ExternalCode) | key → ExternalCode; (SchemeCode, SchemeVersion, ExternalCode) → InternalCode | BCNF: both determinants are candidate keys. The outbound choice is one to one, so it is its own table instead of a nullable "preferred" flag on the inbound table. A foreign key to the inbound table makes every outbound code a valid inbound code too. |

Seeded mappings (X12 version 005010, element 355): EA→EA, KG→KGM, GR→GRM, LB→LBR, OZ→ONZ, MM→MMT, CM→CMT, MR→MTR, IN→INH, FT→FOT; packages CA→XCS, IG→XPK, PL→XPX. GS1 GDSN TradeItemUnitDescriptorCode (version 3.1.39, both directions): BASE_UNIT_OR_EACH↔BASE, PACK_OR_INNER_PACK↔INNER, CASE↔CASE, PALLET↔PALLET, DISPLAY_SHIPPER↔DISPLAY_SHIPPER, MIXED_MODULE↔DISPLAY_READY_PALLET, TRANSPORT_LOAD↔TRANSPORT_LOAD.

### Items and pack levels

| Table | Key | FDs | Normal form and why |
| -- | -- | -- | -- |
| `pim_items` | `Id` (UUIDv7); unique `Sku` | Id → Sku, BaseUnitCode; Sku → Id, BaseUnitCode | BCNF: both determinants are candidate keys. |
| `pim_item_descriptions` | (ItemId, LocaleCode, ChannelCode) | key → Text | BCNF: the whole key determines the text; no part of the key does on its own, so it is in 2NF. |
| `pim_pack_levels` | (ItemId, LevelRoleCode) | key → Length, Width, Height, LengthUnitCode, GrossWeight, NetWeight, WeightUnitCode | BCNF: every column depends on the whole key. Every level, including the each (BASE), is one row. |
| `pim_pack_level_package_types` | (ItemId, LevelRoleCode) | key → PackageTypeCode | BCNF. A subtype of the level: only non-BASE levels have a package type, so it is a separate table, not a nullable column. |
| `pim_pack_level_contents` | (ItemId, LevelRoleCode) | key → ContainedLevelRoleCode, Quantity | BCNF. Subtype for levels whose role is a contents role (INNER, CASE, DISPLAY_SHIPPER, TRANSPORT_LOAD): what the level directly contains. (LevelRoleCode, ContainedLevelRoleCode) must be a row of `pim_contents_rules` (foreign key); that is a constraint, not a dependency, so the FDs are unchanged. |
| `pim_pallet_configs` | (ItemId, LevelRoleCode) | key → ContainedLevelRoleCode, Ti, Hi | BCNF. Subtype for levels whose role is a pallet-config role (PALLET, DISPLAY_READY_PALLET); (LevelRoleCode, ContainedLevelRoleCode) must be a row of `pim_pallet_config_rules` (foreign key). Quantity = Ti × Hi is derived, so it is not stored (storing it would be a dependency Ti, Hi → Quantity). |
| `pim_pack_level_gtins` | (ItemId, LevelRoleCode); unique `Gtin` | key → Gtin; Gtin → ItemId, LevelRoleCode | BCNF: both determinants are candidate keys. One table for every level's GTIN. |

The number of eaches in a level is computed by walking `pim_pack_level_contents` and `pim_pallet_configs` down to BASE. It is never stored, so it cannot disagree with the hierarchy.

Rules the database cannot express are checked in C# (`PackHierarchy.Validate`, against the containment rules loaded from the tables above) and by the seed tests: every item has exactly one BASE level; each non-BASE level has exactly one of contents or a pallet configuration (the database also enforces the kind and the allowed pair); the hierarchy has no cycles and reaches BASE; the base unit is a COUNT unit, dimensions use a LENGTH unit and weights a MASS unit.

### Change log (rule 7)

The same six tables exist in every module, with the module's prefix (`pim_change_sets`, `messaging_change_sets`, and so on). They are defined once in `Crossdock.Infrastructure` (`ApplyChangeLog`).

| Table | Key | FDs | Normal form and why |
| -- | -- | -- | -- |
| `pim_change_sets` | `Id` (UUIDv7) | Id → Actor, OccurredAtUtc, CorrelationId | BCNF. One row per `SaveChanges`. |
| `pim_changes` | (ChangeSetId, Seq) | key → TableName, Operation | BCNF. One row per inserted (I), updated (U) or deleted (D) row. |
| `pim_change_keys` | (ChangeSetId, Seq, KeyColumn) | key → KeyValue | BCNF. A composite row key gets one row per key column, not a delimited string. |
| `pim_change_columns` | (ChangeSetId, Seq, Column) | none (all-key) | BCNF, and 4NF/5NF trivially: the columns a change touched. |
| `pim_change_old_values` | (ChangeSetId, Seq, Column) | key → OldValue | BCNF. Present for U and D. A null old value is an absent row, not a nullable column. |
| `pim_change_new_values` | (ChangeSetId, Seq, Column) | key → NewValue | BCNF. Present for I and U. A null new value is an absent row. |

Values are stored as invariant-culture text. The migration's seed rows are inserted by the migration, not by `SaveChanges`, so they are not in the change log: the committed migration is their record. The change log covers every change the running app makes, from startup on.

### Multi-valued and join dependencies (4NF, 5NF)

No PIM table holds two independent multi-valued facts about the same key, so there are no non-trivial multi-valued or join dependencies. For example, an item's descriptions and its pack levels are separate tables, not one table that would pair every description with every level.

## Messaging module (`messaging_`)

The Messaging module (`Crossdock.Messaging`) keeps its messages in segment files on disk, not in tables (see [Messaging Storage Format](Messaging-Storage-Format)); rule 5 does not apply to those files. Its broker metadata is relational and follows every rule above. Schema: the committed migrations `MessagingFoundation` (topics and their config), `MessagingPartitions` (partitions, seals, lineage, bounds and auto-scaling, JAM-157) `MessagingExchanges` (exchanges, queues and bindings, JAM-158) `MessagingConsumerGroups` (consumer groups, and the lag limit column of `messaging_topic_autoscale`, JAM-159) and `MessagingRetriesAndDeadLetters` (retry policies, dead-letter queues and the dead-letter audit, JAM-160).

```mermaid
erDiagram
    messaging_topics ||--|| messaging_topic_configs : "configured by"
    messaging_cleanup_policies ||--o{ messaging_topic_configs : "cleanup.policy"
    messaging_fsync_policies ||--o{ messaging_topic_configs : "fsync policy"
    messaging_topic_configs ||--o| messaging_topic_retention_bytes : "size limit"
    messaging_topic_configs ||--o| messaging_topic_flush_messages : "PERIODIC message limit"
    messaging_topic_configs ||--o| messaging_topic_flush_intervals : "PERIODIC time limit"
    messaging_topics ||--|| messaging_topic_partition_bounds : "bounded by"
    messaging_topics ||--o| messaging_topic_autoscale : "auto-scaling on"
    messaging_topics ||--|{ messaging_partitions : "split into"
    messaging_partitions ||--o| messaging_partition_seals : "sealed"
    messaging_partitions ||--o{ messaging_partition_lineage : "child of"
    messaging_partitions ||--o{ messaging_partition_lineage : "parent of"

    messaging_topics {
        TEXT Id PK "UUIDv7"
        TEXT Name UK "max 249"
    }
    messaging_topic_configs {
        TEXT TopicId PK
        INTEGER SegmentBytes
        INTEGER SegmentMs
        INTEGER IndexIntervalBytes
        INTEGER RetentionMs
        TEXT CleanupPolicyCode FK
        INTEGER DeleteRetentionMs
        REAL MinCleanableDirtyRatio
        TEXT FsyncPolicyCode FK
    }
    messaging_topic_retention_bytes {
        TEXT TopicId PK
        INTEGER RetentionBytes
    }
    messaging_topic_flush_messages {
        TEXT TopicId PK
        INTEGER Messages
    }
    messaging_topic_flush_intervals {
        TEXT TopicId PK
        INTEGER IntervalMs
    }
    messaging_topic_partition_bounds {
        TEXT TopicId PK
        INTEGER MinActive
        INTEGER MaxActive
    }
    messaging_topic_autoscale {
        TEXT TopicId PK
        INTEGER WindowMs
        INTEGER SplitBytesPerSecond
        INTEGER SplitMessagesPerSecond
        INTEGER SplitSustainMs
        REAL MergeLoadRatio
        INTEGER MergeSustainMs
        INTEGER CooldownMs
        REAL HotKeyRatio
        REAL MinSideRatio
        REAL MultiWayLoadFactor
        INTEGER MaxSplitWays
        INTEGER KeySampleSize
        INTEGER SplitLagGrowthPerSecond
    }
    messaging_partitions {
        TEXT Id PK "UUIDv7"
        TEXT TopicId FK
        INTEGER HashStart "sign bit flipped"
        INTEGER HashEnd "sign bit flipped"
        TEXT CreatedAt
    }
    messaging_partition_seals {
        TEXT PartitionId PK
        TEXT SealedAt
        INTEGER EndOffset
    }
    messaging_partition_lineage {
        TEXT ChildId PK
        TEXT ParentId PK
    }
```

| Table | Key | FDs | Normal form and why |
| -- | -- | -- | -- |
| `messaging_cleanup_policies` | `Code` | Code → Name | BCNF. Reference data. Seed: DELETE, COMPACT, DELETE_COMPACT. |
| `messaging_fsync_policies` | `Code` | Code → Name | BCNF. Reference data. Seed: OS (left to the operating system, the default), ACK (fsync before acknowledgement), PERIODIC (every n messages or n ms, whichever comes first). |
| `messaging_topics` | `Id` (UUIDv7); unique `Name` | Id → Name; Name → Id | BCNF: both determinants are candidate keys. Names follow Kafka's rules (1 to 249 characters from a-z, A-Z, 0-9, `.`, `_`, `-`). |
| `messaging_topic_configs` | `TopicId` (FK to the topic) | TopicId → SegmentBytes, SegmentMs, IndexIntervalBytes, RetentionMs, CleanupPolicyCode, DeleteRetentionMs, MinCleanableDirtyRatio, FsyncPolicyCode | BCNF: one row per topic, every setting a typed, required column that depends only on the topic. Defaults are Kafka's (1 GiB segments, 7-day segment.ms and retention, 4096-byte index interval, 24 h tombstone retention, dirty ratio 0.5, DELETE, OS). Check constraints keep each value in range. |
| `messaging_topic_retention_bytes` | `TopicId` (FK to the config) | TopicId → RetentionBytes | BCNF. Subtype: only a topic with a size limit has a row. No row means unlimited, so there is no nullable column and no sentinel value. |
| `messaging_topic_flush_messages` | `TopicId` (FK to the config) | TopicId → Messages | BCNF. Subtype: the message limit of the PERIODIC fsync policy (flush once this many records are unflushed). No row: no message limit. |
| `messaging_topic_flush_intervals` | `TopicId` (FK to the config) | TopicId → IntervalMs | BCNF. Subtype: the time limit of the PERIODIC fsync policy (flush once this many ms have passed since the last flush). No row: no time limit. |
| `messaging_topic_partition_bounds` | `TopicId` (FK to the topic) | TopicId → MinActive, MaxActive | BCNF. Every topic has a row (default 1 and 1,024). Checks: MinActive ≥ 1, MaxActive ≥ MinActive. |
| `messaging_topic_autoscale` | `TopicId` (FK to the topic) | TopicId → WindowMs, SplitBytesPerSecond, SplitMessagesPerSecond, SplitSustainMs, MergeLoadRatio, MergeSustainMs, CooldownMs, HotKeyRatio, MinSideRatio, MultiWayLoadFactor, MaxSplitWays, KeySampleSize, SplitLagGrowthPerSecond | BCNF. Subtype: a row means auto-scaling is on for the topic; no row means off (the default). Every setting is a typed, required column. Defaults: 60,000 ms window, 1,048,576 B/s, 1,000 messages/s, 60,000 ms sustain, merge under 0.25 of the limit for 600,000 ms, 300,000 ms cooldown, hot key at 0.25, each side at least 0.30, N-way at 4x, at most 4 ways, 1,024 sampled keys, consumer lag growing 100 messages/s (JAM-159; the migration fills existing rows with 100). Check constraints keep each value in range (window 1 s to 15 min, ways 2 to 4, side ratio at most 0.5, lag limit above 0). |
| `messaging_partitions` | `Id` (UUIDv7) | Id → TopicId, HashStart, HashEnd, CreatedAt | BCNF: the only determinant is the key. HashStart and HashEnd are the inclusive bounds of the partition's range of the unsigned 64-bit hash space, stored as signed integers with the sign bit flipped so they order like the unsigned values (converted in C#); check HashStart ≤ HashEnd. (TopicId, HashStart) is not a key: a sealed parent and its first child share a start. Indexed on TopicId. |
| `messaging_partition_seals` | `PartitionId` (FK to the partition) | PartitionId → SealedAt, EndOffset | BCNF. Subtype: a partition is active exactly when it has no seal row; the active count is derived, never stored. EndOffset is the exact offset after the last record the partition took (check ≥ 0). |
| `messaging_partition_lineage` | (`ChildId`, `ParentId`), both FKs to partitions | none beyond the key | All-key table: BCNF, and 4NF and 5NF (see below). A split adds one row per child (one parent each); a merge adds two rows for its child. Indexed on ParentId too, for the "children of" path. |

A PERIODIC topic has a message limit, a time limit or both, and flushes at whichever is reached first. The code checks one rule the schema cannot express without a constant discriminator column: a PERIODIC topic has at least one of the two flush rows, and an OS or ACK topic has neither. The topic registry writes the config and its subtype rows together in one `SaveChanges`, and refuses to read a topic whose rows break the rule.

The schema does not enforce that a topic's active ranges tile the hash space (that would need a database-side check across rows, which rule 6 rules out). The topic commands keep it: every split and merge writes the seals, the new partitions and the lineage in one `SaveChanges`, and the broker refuses to build a range map whose active ranges leave a gap or overlap.

`messaging_partition_lineage` is the one table that relates two multi-valued facts, a child's parents and a parent's children, but they are the same binary relation read both ways, not two independent facts about one key; with only two columns it has no non-trivial multi-valued or join dependency. No other messaging table has multi-valued or join dependencies, so every one is also in 4NF and 5NF. The module's change-log tables (`messaging_change_sets` and the rest) are the shared ones described below. The queries of the registry and of every topic command are checked by the module's query-plan test: each is a primary key or index search.

### Exchanges, queues and bindings (JAM-158)

The routing metadata of [Messaging exchanges](Architecture#messaging-exchanges-routing). The messages themselves are in the exchange logs and queues, which are topics (`__exchange.<name>` and `__queue.<name>`) with their own rows in the tables above.

```mermaid
erDiagram
    messaging_exchange_types ||--o{ messaging_exchanges : "type"
    messaging_topics ||--o| messaging_exchanges : "exchange log"
    messaging_exchanges ||--o| messaging_exchange_alternates : "has alternate"
    messaging_exchanges ||--o{ messaging_exchange_alternates : "is alternate of"
    messaging_topics ||--o| messaging_queues : "queue log"
    messaging_exchanges ||--o{ messaging_bindings : "source of"
    messaging_bindings ||--o| messaging_binding_queue_targets : "to a queue"
    messaging_queues ||--o{ messaging_binding_queue_targets : "bound by"
    messaging_bindings ||--o| messaging_binding_exchange_targets : "to an exchange"
    messaging_exchanges ||--o{ messaging_binding_exchange_targets : "bound by"
    messaging_bindings ||--o| messaging_binding_routing_keys : "direct, topic"
    messaging_bindings ||--o| messaging_binding_header_modes : "headers"
    messaging_header_match_modes ||--o{ messaging_binding_header_modes : "mode"
    messaging_binding_header_modes ||--o{ messaging_binding_header_args : "arguments"
    messaging_bindings ||--o| messaging_binding_weights : "consistent-hash"

    messaging_exchange_types {
        TEXT Code PK
    }
    messaging_header_match_modes {
        TEXT Code PK
    }
    messaging_exchanges {
        TEXT Id PK "UUIDv7"
        TEXT Name UK "max 238"
        TEXT TypeCode FK
        TEXT CreatedAt
        TEXT ExchangeTopicId FK,UK
    }
    messaging_exchange_alternates {
        TEXT ExchangeId PK
        TEXT AlternateExchangeId FK
    }
    messaging_queues {
        TEXT Id PK "UUIDv7"
        TEXT Name UK "max 241"
        TEXT TopicId FK,UK
    }
    messaging_bindings {
        TEXT Id PK "UUIDv7"
        TEXT ExchangeId FK
        TEXT CreatedAt
    }
    messaging_binding_queue_targets {
        TEXT BindingId PK
        TEXT QueueId FK
    }
    messaging_binding_exchange_targets {
        TEXT BindingId PK
        TEXT DestinationExchangeId FK
    }
    messaging_binding_routing_keys {
        TEXT BindingId PK
        TEXT Pattern "max 255"
    }
    messaging_binding_header_modes {
        TEXT BindingId PK
        TEXT ModeCode FK
    }
    messaging_binding_header_args {
        TEXT BindingId PK
        TEXT Name PK
        TEXT Value
    }
    messaging_binding_weights {
        TEXT BindingId PK
        INTEGER Weight "1 to 1000"
    }
```

| Table | Key | FDs | Normal form and why |
| -- | -- | -- | -- |
| `messaging_exchange_types` | `Code` | none beyond the key | All-key reference table: BCNF, 4NF, 5NF. Seed: direct, topic, headers, fanout, consistent-hash. |
| `messaging_header_match_modes` | `Code` | none beyond the key | All-key reference table. Seed: all, any, all-with-x, any-with-x. |
| `messaging_exchanges` | `Id` (UUIDv7); unique `Name`; unique `ExchangeTopicId` | Id → Name, TypeCode, CreatedAt, ExchangeTopicId; Name → Id; ExchangeTopicId → Id | BCNF: all three determinants are candidate keys. The exchange log topic is one-to-one with its exchange. Indexed on TypeCode (FK). The default exchange has no row. |
| `messaging_exchange_alternates` | `ExchangeId` (FK to the exchange) | ExchangeId → AlternateExchangeId | BCNF. Subtype: only an exchange with an alternate has a row, so there is no nullable column. Indexed on AlternateExchangeId (the "is it someone's alternate" check on delete). |
| `messaging_queues` | `Id` (UUIDv7); unique `Name`; unique `TopicId` | Id → Name, TopicId; Name → Id; TopicId → Id | BCNF: every determinant is a candidate key. |
| `messaging_bindings` | `Id` (UUIDv7) | Id → ExchangeId, CreatedAt | BCNF. The source exchange; the destination and the rule are in the subtype tables below. Indexed on ExchangeId. |
| `messaging_binding_queue_targets` | `BindingId` | BindingId → QueueId | BCNF. Destination subtype: a binding to a queue. Indexed on QueueId (bindings deleted with a queue). |
| `messaging_binding_exchange_targets` | `BindingId` | BindingId → DestinationExchangeId | BCNF. Destination subtype: an exchange-to-exchange binding. Indexed on DestinationExchangeId. |
| `messaging_binding_routing_keys` | `BindingId` | BindingId → Pattern | BCNF. Rule subtype for direct and topic exchanges. |
| `messaging_binding_header_modes` | `BindingId` | BindingId → ModeCode | BCNF. Rule subtype for headers exchanges. Indexed on ModeCode (FK). |
| `messaging_binding_header_args` | (`BindingId`, `Name`) | (BindingId, Name) → Value | BCNF: the key is the only determinant. One row per argument, so a binding's arguments are not a repeating group (1NF). FK to the header mode row, so arguments exist only for a headers binding. Value is TEXT, compared with the message header's value decoded as UTF-8. |
| `messaging_binding_weights` | `BindingId` | BindingId → Weight | BCNF. Rule subtype for consistent-hash exchanges; check constraint 1 ≤ Weight ≤ 1,000. Fanout bindings have no rule row. |

Rules the schema cannot express without database code (rule 6) are kept in C#, inside the bind command's serializable transaction under the broker's binding lock, and checked again when the bindings are read:

- A binding has exactly one destination row (queue or exchange) and the rule rows its exchange type needs (a routing key for direct and topic, a mode for headers, a weight for consistent-hash, none for fanout). `ExchangeRegistry` refuses to load a binding that breaks this.
- No two bindings of one exchange have the same destination and rule (identity: destination plus routing key, plus mode and the set of arguments, or for consistent-hash the destination alone). A single-table unique index cannot say this because the identity spans the subtype tables; the duplicate check and its concurrency test cover it.
- Exchange-to-exchange bindings form no cycle (checked with a breadth-first search at bind time).

`messaging_binding_header_args` holds one multi-valued fact (a binding's arguments) and nothing independent of it, so it has no non-trivial multi-valued or join dependency; every other table here has a single-column key or is all-key with no independent facts. Every table is therefore in 4NF and 5NF. The exchange commands, the registry lookups and the broker's startup listing (a range search on the unique topic name index for the `__exchange.` and `__queue.` prefixes) are checked by the module's query-plan test.

### Consumer groups (JAM-159)

The metadata of [Messaging consumer groups](Architecture#messaging-consumer-groups). What a group has consumed is not in these tables: each partition's committed offset and acked ranges are records of the compacted internal topic `__consumer_offsets` (see [Messaging Storage Format](Messaging-Storage-Format#consumer-offsets-__consumer_offsets)), a log, so rule 5 does not apply to them. That topic has its own row in `messaging_topics`, created on first use. Which member owns which partition, leases and nack timers live in memory only.

```mermaid
erDiagram
    messaging_consumer_groups ||--|| messaging_group_settings : "configured by"
    messaging_consumer_groups ||--o{ messaging_group_subscriptions : "reads"
    messaging_topics ||--o{ messaging_group_subscriptions : "read by"
    messaging_consumer_groups ||--o{ messaging_group_static_members : "static members"

    messaging_consumer_groups {
        TEXT Id PK "UUIDv7"
        TEXT Name UK "max 249"
        TEXT CreatedAt
    }
    messaging_group_settings {
        TEXT GroupId PK
        INTEGER SessionTimeoutMs
        INTEGER VisibilityTimeoutMs
        INTEGER MaxKeysInFlight
    }
    messaging_group_subscriptions {
        TEXT GroupId PK
        TEXT TopicId PK
    }
    messaging_group_static_members {
        TEXT GroupId PK
        TEXT InstanceId PK "max 249"
    }
```

| Table | Key | FDs | Normal form and why |
| -- | -- | -- | -- |
| `messaging_consumer_groups` | `Id` (UUIDv7); unique `Name` | Id → Name, CreatedAt; Name → Id | BCNF: both determinants are candidate keys. Names follow the topic name rules. |
| `messaging_group_settings` | `GroupId` (FK to the group, cascade) | GroupId → SessionTimeoutMs, VisibilityTimeoutMs, MaxKeysInFlight | BCNF. Every group has a row (defaults 45,000 ms, 30,000 ms, 1,000). Checks: both timeouts above 0, MaxKeysInFlight at least 1. |
| `messaging_group_subscriptions` | (`GroupId`, `TopicId`), FKs to the group and the topic (cascade) | none beyond the key | All-key table: BCNF, 4NF, 5NF. A subscription to a queue is stored as its queue topic (`__queue.<name>`), found through `messaging_queues`. Indexed on TopicId (the "groups reading this topic" path, and deletes). Deleting a topic or a queue removes its rows through EF, so the change log records it. |
| `messaging_group_static_members` | (`GroupId`, `InstanceId`), FK to the group (cascade) | none beyond the key | All-key table: BCNF, 4NF, 5NF. A row is written when a static member first joins, and removed by `RemoveStaticMember` or with the group. |

`messaging_group_subscriptions` and `messaging_group_static_members` each hold one multi-valued fact about a group and nothing independent of it, so neither has a non-trivial multi-valued or join dependency; the other two have a single-column key. Every table here is in 4NF and 5NF, and none has a nullable column. The group commands and the registry lookups (by name, by id, groups reading a topic) are checked by the module's query-plan test.

### Retries and dead letters (JAM-160)

The metadata of [Messaging retries and dead letters](Architecture#messaging-retries-and-dead-letters). The letters themselves are records of each group's hidden DLQ topic, and the failed attempts, parked keys and redrive progress are records of `__consumer_offsets` (offsets record v2 and record type 2, see [Messaging Storage Format](Messaging-Storage-Format#consumer-offsets-__consumer_offsets)): logs, so rule 5 does not apply to them. The tables hold the retry policy of each subscription, which topic is which DLQ, and the audit of every action on dead letters.

```mermaid
erDiagram
    messaging_group_subscriptions ||--|| messaging_subscription_retry_policies : "retried by"
    messaging_consumer_groups ||--o{ messaging_dead_letter_queues : "has"
    messaging_topics ||--o| messaging_dead_letter_queues : "is the DLQ"
    messaging_consumer_groups ||--o{ messaging_dead_letter_actions : "audited"
    messaging_dead_letter_action_codes ||--o{ messaging_dead_letter_actions : "code"
    messaging_dead_letter_actions ||--o| messaging_dead_letter_records : "DEAD_LETTERED"
    messaging_dead_letter_reason_codes ||--o{ messaging_dead_letter_records : "reason"
    messaging_dead_letter_records ||--o| messaging_dead_letter_reason_details : "nack reason"
    messaging_dead_letter_records ||--o| messaging_dead_letter_keys : "record key"
    messaging_dead_letter_records ||--o| messaging_dead_letter_redrive_origins : "failed again in"
    messaging_dead_letter_actions ||--o{ messaging_redrive_filter_keys : "REDRIVEN filter"
    messaging_dead_letter_actions ||--o| messaging_redrive_filter_time_ranges : "REDRIVEN filter"
    messaging_dead_letter_actions ||--o| messaging_redrive_filter_reasons : "REDRIVEN filter"
    messaging_dead_letter_actions ||--o{ messaging_redrive_filter_partitions : "REDRIVEN filter"
    messaging_dead_letter_actions ||--o{ messaging_redrive_filter_dead_letters : "REDRIVEN filter"
    messaging_dead_letter_actions ||--o{ messaging_redrive_items : "REDRIVEN took"
    messaging_dead_letter_actions ||--o| messaging_redrive_completions : "REDRIVE_COMPLETED"
    messaging_dead_letter_actions ||--o| messaging_dead_letter_releases : "RELEASED"
    messaging_dead_letter_actions ||--o| messaging_dead_letter_discards : "DISCARDED"
    messaging_dead_letter_records ||--o{ messaging_redrive_items : "letter"
    messaging_dead_letter_records ||--o| messaging_redrive_completions : "letter"
    messaging_dead_letter_records ||--o{ messaging_dead_letter_releases : "letter"
    messaging_dead_letter_records ||--o| messaging_dead_letter_discards : "letter"

    messaging_subscription_retry_policies {
        TEXT GroupId PK
        TEXT TopicId PK
        INTEGER MaxAttempts
        INTEGER InitialBackoffMs
        INTEGER BackoffMultiplier
        INTEGER MaxBackoffMs
    }
    messaging_dead_letter_queues {
        TEXT GroupId PK
        TEXT SourceTopicId PK
        TEXT DlqTopicId UK
    }
    messaging_dead_letter_actions {
        TEXT Id PK "UUIDv7"
        TEXT GroupId FK
        TEXT TopicId "source topic, no FK"
        TEXT ActionCode FK
        TEXT Actor "max 256"
        TEXT At
    }
    messaging_dead_letter_records {
        TEXT ActionId PK
        TEXT DeadLetterId UK
        TEXT SourcePartitionId
        INTEGER SourceOffset
        TEXT DlqPartitionId UK
        INTEGER DlqOffset UK
        TEXT ReasonCode FK
        INTEGER Attempts
        TEXT DeadLetteredAt
    }
```

| Table | Key | FDs | Normal form and why |
| -- | -- | -- | -- |
| `messaging_subscription_retry_policies` | (`GroupId`, `TopicId`), FK to the subscription (cascade) | (GroupId, TopicId) → MaxAttempts, InitialBackoffMs, BackoffMultiplier, MaxBackoffMs | BCNF: one row per subscription (a 1:1 subtype of `messaging_group_subscriptions`). Checks: MaxAttempts 1 to 1,000, InitialBackoffMs at least 0, BackoffMultiplier 100 to 1,000 (hundredths: 200 is ×2; ARCH 13), MaxBackoffMs from InitialBackoffMs to 86,400,000. Indexed on TopicId. Unsubscribe, group delete and topic delete remove the row through EF (never by the cascade), so the change log records it. |
| `messaging_dead_letter_queues` | (`GroupId`, `SourceTopicId`); unique `DlqTopicId` (FK to `messaging_topics`, restrict); FK GroupId (restrict) | (GroupId, SourceTopicId) → DlqTopicId; DlqTopicId → GroupId, SourceTopicId | BCNF: both determinants are candidate keys. SourceTopicId has no FK: the mapping outlives a deleted source topic, so its letters can still be listed and discarded. Deleted with the group, through EF, before the DLQ topic. |
| `messaging_dead_letter_action_codes` | `Code` | Code → Name | BCNF. Seeded: DEAD_LETTERED, REDRIVEN, REDRIVE_COMPLETED, RELEASED, DISCARDED, and SUPERSEDED (JAM-161: a rewind delivered the letter's source message again). |
| `messaging_dead_letter_reason_codes` | `Code` | Code → Name | BCNF. Seeded: NACK, VISIBILITY_TIMEOUT. |
| `messaging_dead_letter_actions` | `Id` (UUIDv7) | Id → GroupId, TopicId, ActionCode, Actor, At | BCNF. One row per action, its supertype. TopicId is the source topic (no FK: audit rows outlive a deleted topic). Indexed on (GroupId, TopicId), TopicId and ActionCode. Deleted only with the group, through EF. |
| `messaging_dead_letter_records` | `ActionId` (FK to its DEAD_LETTERED action, cascade); unique `DeadLetterId`; unique (`DlqPartitionId`, `DlqOffset`) | ActionId → DeadLetterId, SourcePartitionId, SourceOffset, DlqPartitionId, DlqOffset, ReasonCode, Attempts, DeadLetteredAt; DeadLetterId → ActionId; (DlqPartitionId, DlqOffset) → ActionId | BCNF: all three determinants are candidate keys. Subtype of a DEAD_LETTERED action: the letter. Checks: offsets at least 0, Attempts at least 1. Written idempotently (the letter's id is unique), so recovery after a crash never records a letter twice. The row is the letter's commit point: the letter is appended to the DLQ first and this row is written just after, and the dead-letter commands list, redrive, inspect and discard only a letter that has its row, found by (DlqPartitionId, DlqOffset) (`Groups/DeadLetters/DeadLetterCommands.cs:14-19, 209-227`). |
| `messaging_dead_letter_reason_details` | `ActionId` (FK to the letter, cascade) | ActionId → Detail | BCNF. Optional fact in its own subtype table: a nack's reason (at most 4,096 UTF-8 bytes). No row when the nack gave none or the lease expired. |
| `messaging_dead_letter_keys` | `ActionId` (FK to the letter, cascade) | ActionId → Key | BCNF. Optional fact: the record key. No row for a keyless record. |
| `messaging_dead_letter_redrive_origins` | `ActionId` (FK to the letter, cascade); FK RedriveActionId (restrict, indexed) | ActionId → RedriveActionId | BCNF. Optional fact: a letter written again because a redrive of it failed again names that REDRIVEN action. |
| `messaging_redrive_filter_keys` | (`RedriveActionId`, `Key`), FK to the action (cascade) | none beyond the key | All-key table: BCNF, 4NF, 5NF. The keys a redrive's filter named (any of them). |
| `messaging_redrive_filter_time_ranges` | `RedriveActionId` (FK, cascade) | RedriveActionId → FromUtc, ToUtc | BCNF. Check: FromUtc before ToUtc. At most one range per filter. |
| `messaging_redrive_filter_reasons` | `RedriveActionId` (FK, cascade) | RedriveActionId → Text | BCNF. At most one reason text (1 to 1,024 characters) per filter. |
| `messaging_redrive_filter_partitions` | (`RedriveActionId`, `SourcePartitionId`), FK to the action (cascade) | none beyond the key | All-key table: BCNF, 4NF, 5NF. The source partitions a filter named. |
| `messaging_redrive_filter_dead_letters` | (`RedriveActionId`, `DeadLetterActionId`); FKs to the action (cascade) and the letter (restrict, indexed) | none beyond the key | All-key table: BCNF, 4NF, 5NF. The letter ids a filter named. |
| `messaging_redrive_items` | (`RedriveActionId`, `DeadLetterActionId`); FKs to the action (cascade) and the letter (restrict, indexed) | none beyond the key | All-key table: BCNF, 4NF, 5NF. The letters a redrive took. |
| `messaging_redrive_completions` | `ActionId` (FK to its REDRIVE_COMPLETED action, cascade); unique `DeadLetterActionId` | ActionId → RedriveActionId, DeadLetterActionId; DeadLetterActionId → ActionId | BCNF: both determinants are candidate keys. A redriven letter is completed once, whatever crashes or repeats; RedriveActionId is indexed. |
| `messaging_dead_letter_releases` | `ActionId` (FK to its RELEASED action, cascade) | ActionId → DeadLetterActionId | BCNF. The letter skipped (it stays open); indexed on DeadLetterActionId. A letter can be released more than once (redriven, failed again and released again). |
| `messaging_dead_letter_discards` | `ActionId` (FK to its DISCARDED action, cascade); unique `DeadLetterActionId` | ActionId → DeadLetterActionId; DeadLetterActionId → ActionId | BCNF: both determinants are candidate keys. A letter is discarded at most once. |

**4NF and 5NF.** The four filter-list tables and `messaging_redrive_items` are all-key tables, each holding one multi-valued fact about a redrive. The filter's keys, partitions and named letters are independent of each other, so each sits in its own table: putting two in one table would create a non-trivial multi-valued dependency (RedriveActionId →→ Key | SourcePartitionId), which 4NF forbids. No table here has a join dependency not implied by its keys, so all are in 5NF. No table has a nullable column: each optional fact (a nack's reason, a key, a redrive origin, each filter criterion, each action's details) is a subtype table.

**Query paths.** Every foreign key, business key (`DeadLetterId`, the DLQ position) and declared query path has an index. The dead-letter commands (list queues, list, inspect, redrive with every filter criterion, release, discard), dead-lettering, completions, unsubscribe and group delete are checked by the module's query-plan test. The startup backfill of retry policies (an anti-join over every subscription) is not an API query and is not in that test.

### Replay and shadows (JAM-161)

The metadata of [Messaging replay and shadows](Architecture#messaging-replay-and-shadows). A rewind's new positions, a start position's snapshots and a promotion's switch are records of `__consumer_offsets` (with the MSG 6 marker records, see [Messaging Storage Format](Messaging-Storage-Format#consumer-offsets-__consumer_offsets)), and the handlers' results are records of the hidden result topics: logs, so rule 5 does not apply to them. The tables hold which group is a shadow of which, which topic is a group's result sink, and the audit of every replay and shadow action.

```mermaid
erDiagram
    messaging_group_action_codes ||--o{ messaging_group_actions : "code"
    messaging_group_actions ||--o| messaging_rewinds : "REWOUND"
    messaging_position_codes ||--o{ messaging_rewinds : "target"
    messaging_rewinds ||--o| messaging_rewind_times : "to a time"
    messaging_rewinds ||--o{ messaging_rewind_partitions : "partitions"
    messaging_rewinds ||--o{ messaging_rewind_waiting_partitions : "waiting"
    messaging_rewinds ||--o{ messaging_dead_letter_supersedes : "superseded"
    messaging_dead_letter_actions ||--o| messaging_dead_letter_supersedes : "SUPERSEDED"
    messaging_dead_letter_records ||--o| messaging_dead_letter_supersedes : "letter"
    messaging_group_actions ||--o| messaging_start_positions : "START_POSITION"
    messaging_position_codes ||--o{ messaging_start_positions : "position"
    messaging_start_positions ||--o| messaging_start_position_times : "at a time"
    messaging_start_positions ||--o{ messaging_start_position_partitions : "partitions"
    messaging_consumer_groups ||--o| messaging_shadow_groups : "is a shadow"
    messaging_consumer_groups ||--o{ messaging_shadow_groups : "has shadows"
    messaging_consumer_groups ||--o| messaging_result_sinks : "results in"
    messaging_topics ||--o| messaging_result_sinks : "is a sink"
    messaging_group_actions ||--o| messaging_shadow_creations : "SHADOW_CREATED"
    messaging_group_actions ||--o| messaging_shadow_removals : "SHADOW_REMOVED"
    messaging_group_actions ||--o| messaging_shadow_comparisons : "SHADOW_COMPARED"
    messaging_shadow_comparisons ||--o{ messaging_shadow_comparison_ignored_headers : "ignored"
    messaging_group_actions ||--o| messaging_promotions : "PROMOTED"

    messaging_group_actions {
        TEXT Id PK "UUIDv7"
        TEXT GroupId
        TEXT ActionCode FK
        TEXT Actor "max 256"
        TEXT At
    }
    messaging_rewinds {
        TEXT ActionId PK
        TEXT TopicId
        TEXT TargetCode FK
    }
    messaging_rewind_partitions {
        TEXT ActionId PK
        TEXT PartitionId PK
        INTEGER FromCommitted
        INTEGER ToOffset
        INTEGER StragglersSkipped
        INTEGER RetriesCleared
        INTEGER ParksCleared
    }
    messaging_dead_letter_supersedes {
        TEXT ActionId PK
        TEXT DeadLetterActionId UK
        TEXT RewindActionId FK
    }
    messaging_start_positions {
        TEXT ActionId PK
        TEXT TopicId
        TEXT PositionCode FK
    }
    messaging_shadow_groups {
        TEXT ShadowGroupId PK
        TEXT LiveGroupId FK
    }
    messaging_result_sinks {
        TEXT GroupId PK
        TEXT TopicId UK
    }
    messaging_shadow_comparisons {
        TEXT ActionId PK
        TEXT ShadowGroupId
        TEXT LiveGroupId
        INTEGER Matches
        INTEGER Mismatches
        INTEGER Missing
        INTEGER Extra
        INTEGER Duplicates
        INTEGER LatencyMinMs
        INTEGER LatencyMedianMs
        INTEGER LatencyP95Ms
        INTEGER LatencyMaxMs
    }
    messaging_promotions {
        TEXT ActionId PK
        TEXT ShadowGroupId
        TEXT RetiredLiveGroupId
        INTEGER DrainTimeoutMs
        INTEGER LeasesRevoked
    }
```

| Table | Key | FDs | Normal form and why |
| -- | -- | -- | -- |
| `messaging_group_action_codes` | `Code` | Code → Name | BCNF. Seeded: REWOUND, START_POSITION, SHADOW_CREATED, SHADOW_REMOVED, SHADOW_COMPARED, PROMOTED. |
| `messaging_position_codes` | `Code` | Code → Name | BCNF. Seeded: OFFSETS, EARLIEST, LATEST, TIME. |
| `messaging_group_actions` | `Id` (UUIDv7); FK ActionCode (restrict) | Id → GroupId, ActionCode, Actor, At | BCNF. One row per action, its supertype. GroupId has no FK, so the audit outlives a group retired by a promotion. Indexed on GroupId and ActionCode. |
| `messaging_rewinds` | `ActionId` (FK to its REWOUND action, cascade); FK TargetCode (restrict) | ActionId → TopicId, TargetCode | BCNF. TopicId has no FK (the audit outlives a deleted topic); indexed on TopicId and TargetCode. |
| `messaging_rewind_times` | `ActionId` (FK to the rewind, cascade) | ActionId → AtUtc | BCNF. Optional fact in its own subtype table: the time of a rewind to a time. |
| `messaging_rewind_partitions` | (`ActionId`, `PartitionId`), FK to the rewind (cascade) | (ActionId, PartitionId) → FromCommitted, ToOffset, StragglersSkipped, RetriesCleared, ParksCleared | BCNF. One row per partition reset. Checks: offsets and counts at least 0. Indexed on PartitionId. |
| `messaging_rewind_waiting_partitions` | (`ActionId`, `PartitionId`), FK to the rewind (cascade) | none beyond the key | All-key table: BCNF, 4NF, 5NF. The descendants that wait for a rewound parent. |
| `messaging_dead_letter_supersedes` | `ActionId` (FK to its SUPERSEDED dead-letter action, cascade); unique `DeadLetterActionId` (FK to the letter, restrict); FK RewindActionId (restrict, indexed) | ActionId → DeadLetterActionId, RewindActionId; DeadLetterActionId → ActionId | BCNF: both determinants are candidate keys. A letter is superseded at most once. |
| `messaging_start_positions` | `ActionId` (FK to its START_POSITION action, cascade); FK PositionCode (restrict) | ActionId → TopicId, PositionCode | BCNF. Check: PositionCode is not OFFSETS (a start is earliest, latest or a time). Indexed on TopicId and PositionCode. |
| `messaging_start_position_times` | `ActionId` (FK to the start, cascade) | ActionId → AtUtc | BCNF. Optional fact: the time of a start at a time. |
| `messaging_start_position_partitions` | (`ActionId`, `PartitionId`), FK to the start (cascade) | (ActionId, PartitionId) → Offset | BCNF. Each partition's first offset. Check: Offset at least 0. Indexed on PartitionId. |
| `messaging_shadow_groups` | `ShadowGroupId` (FK to the group, restrict); FK LiveGroupId (restrict, indexed) | ShadowGroupId → LiveGroupId | BCNF. Check: a group is not its own shadow. A live group can have several shadows; a shadow cannot have one (checked by the command). Removed with the shadow or by its promotion, through EF. |
| `messaging_result_sinks` | `GroupId` (FK to the group, restrict); unique `TopicId` (FK to `messaging_topics`, restrict) | GroupId → TopicId; TopicId → GroupId | BCNF: both determinants are candidate keys. A live group's row exists while it has a shadow. |
| `messaging_shadow_creations` | `ActionId` (FK to its SHADOW_CREATED action, cascade) | ActionId → ShadowGroupId, LiveGroupId | BCNF. No FKs to the groups (the audit outlives them); indexed on ShadowGroupId. |
| `messaging_shadow_removals` | `ActionId` (FK to its SHADOW_REMOVED action, cascade) | ActionId → ShadowGroupId, LiveGroupId | BCNF. As above. |
| `messaging_shadow_comparisons` | `ActionId` (FK to its SHADOW_COMPARED action, cascade) | ActionId → ShadowGroupId, LiveGroupId, Matches, Mismatches, Missing, Extra, Duplicates, LatencyMinMs, LatencyMedianMs, LatencyP95Ms, LatencyMaxMs | BCNF. The report's counts and latency (the mismatched values themselves are in the result topics). Check: counts at least 0. Indexed on ShadowGroupId. |
| `messaging_shadow_comparison_ignored_headers` | (`ActionId`, `HeaderName`), FK to the comparison (cascade) | none beyond the key | All-key table: BCNF, 4NF, 5NF. The headers left out (at most 100, each 1 to 256 characters). |
| `messaging_promotions` | `ActionId` (FK to its PROMOTED action, cascade) | ActionId → ShadowGroupId, RetiredLiveGroupId, DrainTimeoutMs, LeasesRevoked | BCNF. Checks: both at least 0. Indexed on ShadowGroupId and RetiredLiveGroupId (deleting a promoted group finds the retired groups' audit). |

**4NF and 5NF.** `messaging_rewind_waiting_partitions` and `messaging_shadow_comparison_ignored_headers` are all-key tables, each holding one multi-valued fact about one action; a rewind's partitions and its waiting partitions are independent facts, so they sit in separate tables (one table would carry the multi-valued dependency ActionId →→ PartitionId | WaitingPartitionId). No table has a join dependency not implied by its keys, so all are in 5NF. No table has a nullable column: each optional fact (a rewind's or a start's time, a superseded letter, ignored headers) is a subtype table.

**Query paths.** Every foreign key, business key and declared query path has an index. Rewind (with a superseded letter), subscribe with a start, create, compare, remove and promote a shadow, and deleting groups with replay audit rows are checked by the module's query-plan test.

### Delayed, TTL and priority messages (JAM-162)

The metadata of [Messaging delayed, TTL and priority messages](Architecture#messaging-delayed-ttl-and-priority-messages). The waiting messages themselves, the release intents and the outcomes are records of the hidden `__delay` topic (see [Messaging Storage Format](Messaging-Storage-Format#delay-log-__delay)), and each message's expiry and lane are reserved headers on its record: logs, so rule 5 does not apply to them. The tables hold the TTL and lane settings and the audit of every scheduled message.

```mermaid
erDiagram
    messaging_topics ||--o| messaging_topic_ttls : "TTL"
    messaging_queues ||--o| messaging_queue_lanes : "lanes"
    messaging_schedule_action_codes ||--o{ messaging_schedule_actions : "code"
    messaging_schedule_actions ||--o| messaging_scheduled_messages : "SCHEDULED"
    messaging_schedule_target_kinds ||--o{ messaging_scheduled_messages : "target kind"
    messaging_schedule_actions ||--o| messaging_schedule_release_failures : "RELEASED, failed"

    messaging_topic_ttls {
        TEXT TopicId PK
        INTEGER TtlMs
    }
    messaging_queue_lanes {
        TEXT QueueId PK
        INTEGER HighWeight
        INTEGER NormalWeight
        INTEGER LowWeight
    }
    messaging_schedule_actions {
        TEXT Id PK "UUIDv7"
        TEXT ScheduleId
        TEXT ActionCode FK
        TEXT Actor "max 256"
        TEXT At
    }
    messaging_scheduled_messages {
        TEXT ActionId PK
        TEXT TargetKindCode FK
        TEXT TargetId
        TEXT DueAt
        TEXT DelayPartitionId
        INTEGER DelayOffset
    }
    messaging_schedule_release_failures {
        TEXT ActionId PK
        TEXT Reason "max 1024"
    }
```

| Table | Key | FDs | Normal form and why |
| -- | -- | -- | -- |
| `messaging_topic_ttls` | `TopicId` (FK to `messaging_topics`, restrict) | TopicId → TtlMs | BCNF. Optional fact in its own subtype table: a topic's (or a queue's topic's) TTL. No row means no TTL. Check: TtlMs above 0. Removed with the topic or queue through EF. |
| `messaging_queue_lanes` | `QueueId` (FK to `messaging_queues`, restrict) | QueueId → HighWeight, NormalWeight, LowWeight | BCNF. Optional fact: a queue with priority lanes and its weights. No row means no lanes. Check: each weight 1 to 100. |
| `messaging_schedule_action_codes` | `Code` | Code → Name | BCNF. Seeded: SCHEDULED, RELEASED, CANCELLED. |
| `messaging_schedule_target_kinds` | `Code` | Code → Name | BCNF. Seeded: TOPIC, QUEUE, EXCHANGE. |
| `messaging_schedule_actions` | `Id` (UUIDv7); unique (`ScheduleId`, `ActionCode`); FK ActionCode (restrict, indexed) | Id → ScheduleId, ActionCode, Actor, At; (ScheduleId, ActionCode) → Id | BCNF: both determinants are candidate keys. One row per action, the supertype. A message has at most one action of each code (SCHEDULED, then RELEASED or CANCELLED), so a crash and the startup reconciliation never write one twice. |
| `messaging_scheduled_messages` | `ActionId` (FK to `messaging_schedule_actions`, cascade; the broker writes it only for a SCHEDULED action); unique (`DelayPartitionId`, `DelayOffset`); FK TargetKindCode (restrict) | ActionId → TargetKindCode, TargetId, DueAt, DelayPartitionId, DelayOffset; (DelayPartitionId, DelayOffset) → ActionId | BCNF: both determinants are candidate keys. TargetId has no FK (the audit outlives a deleted topic, queue or exchange; which table it names depends on the kind); indexed on (TargetKindCode, TargetId). Check: DelayOffset at least 0. |
| `messaging_schedule_release_failures` | `ActionId` (FK to `messaging_schedule_actions`, cascade; the broker writes it only for a RELEASED action) | ActionId → Reason | BCNF. Optional fact: why a release failed (its target was deleted or did not route it). No row means the message was published. |

**4NF and 5NF.** No table has a multi-valued dependency or a join dependency not implied by its keys, so all are in 5NF. No table has a nullable column: each optional fact (a topic's TTL, a queue's lanes, a schedule's details, a release failure) is a subtype table.

**Query paths.** Every foreign key, business key (the schedule id with its action code, the delay-log position) and declared query path has an index. Scheduling, cancel, list, inspect (of a waiting and of an ended message), the release and its audit, declaring and changing a queue's TTL and lanes, and creating and changing a topic's TTL are checked by the module's query-plan test.

### Request/reply (JAM-163)

The metadata and audit of [Messaging request/reply](Architecture#messaging-requestreply). The requests and replies themselves are records of ordinary topics and of the hidden inbox topics `__rpc.inbox.<id>`, and the cancels are records of the hidden compacted topic `__rpc.cancels` (see [Messaging Storage Format](Messaging-Storage-Format#requestreply-msg-8)): logs, so rule 5 does not apply to them. The tables hold the inboxes that exist and the exceptions: requests that ended without a reply, replies that reached no caller, and cancelled requests a group skipped. Successful round trips are counted in memory, not stored.

```mermaid
erDiagram
    messaging_topics ||--o| messaging_reply_inboxes : "inbox topic"
    messaging_request_end_codes ||--o{ messaging_request_ends : "code"
    messaging_request_target_kinds ||--o{ messaging_request_ends : "target kind"
    messaging_late_reply_reasons ||--o{ messaging_late_replies : "reason"
    messaging_late_replies ||--o| messaging_late_reply_responders : "replied by"
    messaging_late_replies ||--o| messaging_late_reply_positions : "inbox position"
    messaging_late_replies ||--o| messaging_unstored_late_replies : "never stored"

    messaging_reply_inboxes {
        TEXT Id PK "UUIDv7, the reply-to"
        TEXT TopicId FK "unique"
        TEXT InstanceId "unique, max 249"
        TEXT CreatedAt
    }
    messaging_request_ends {
        TEXT CorrelationId PK "UUIDv7"
        TEXT EndCode FK
        TEXT Actor "max 256"
        TEXT At
        TEXT InboxId
        TEXT TargetKindCode FK
        TEXT TargetId
        INTEGER TimeoutMs
    }
    messaging_late_replies {
        TEXT Id PK "UUIDv7"
        TEXT CorrelationId
        TEXT ReasonCode FK
        TEXT Actor "max 256"
        TEXT At
        TEXT InboxId
    }
    messaging_late_reply_responders {
        TEXT LateReplyId PK
        TEXT RepliedBy "max 256"
    }
    messaging_late_reply_positions {
        TEXT LateReplyId PK
        TEXT InboxPartitionId
        INTEGER InboxOffset
    }
    messaging_unstored_late_replies {
        TEXT LateReplyId PK
        TEXT CorrelationId "copy, unique with the next two"
        TEXT ReasonCode "copy, max 32"
        TEXT RepliedBy "max 256"
    }
    messaging_cancelled_request_skips {
        TEXT Id PK "UUIDv7"
        TEXT CorrelationId
        TEXT GroupId
        TEXT PartitionId
        INTEGER Offset
        TEXT Actor "max 256"
        TEXT At
    }
```

| Table | Key | FDs | Normal form and why |
| -- | -- | -- | -- |
| `messaging_reply_inboxes` | `Id` (UUIDv7, the inbox incarnation the requests name as reply-to); unique `TopicId` (FK to `messaging_topics`, restrict); unique `InstanceId` (business key) | Id → TopicId, InstanceId, CreatedAt; TopicId → Id; InstanceId → Id | BCNF: all three determinants are candidate keys. One row per inbox that exists: written with its topic in one transaction, deleted with it when the inbox expires. An instance has at most one inbox. |
| `messaging_request_end_codes` | `Code` | Code → Name | BCNF. Seeded: TIMED_OUT, CANCELLED. |
| `messaging_request_target_kinds` | `Code` | Code → Name | BCNF. Seeded: TOPIC, QUEUE, EXCHANGE. |
| `messaging_request_ends` | `CorrelationId` (the request's UUIDv7); FK EndCode and TargetKindCode (restrict, indexed) | CorrelationId → EndCode, Actor, At, InboxId, TargetKindCode, TargetId, TimeoutMs | BCNF. One row per request that ended without a reply: TIMED_OUT (actor `system`) or CANCELLED (the caller's actor). A request ends once, so the key is its correlation id, and the startup reconciliation from the cancel log never writes a row twice. InboxId and TargetId have no FK (the audit outlives the inbox and the target); indexed on InboxId and on (TargetKindCode, TargetId). Check: TimeoutMs above 0. |
| `messaging_late_reply_reasons` | `Code` | Code → Name | BCNF. Seeded: TIMED_OUT, CANCELLED, DUPLICATE, UNMATCHED, INBOX_EXPIRED. |
| `messaging_late_replies` | `Id` (UUIDv7); FK ReasonCode (restrict, indexed) | Id → CorrelationId, ReasonCode, Actor, At, InboxId | BCNF. One row per reply that reached no caller, the supertype; actor `system` (the broker recorded it). Not keyed by correlation id: one request can have several late replies (a retried request answered twice, then once more after a redrive). Each row has exactly one of two subtypes, which hold its natural key: a stored reply has a `messaging_late_reply_positions` row (key: its inbox position), and a reply whose inbox was gone has a `messaging_unstored_late_replies` row (key: correlation id, reason, responder). Indexed on CorrelationId and InboxId. |
| `messaging_late_reply_responders` | `LateReplyId` (FK to `messaging_late_replies`, cascade) | LateReplyId → RepliedBy | BCNF. Optional fact of a stored reply: the responder's actor, from the reply's `__rpc.replied-by` header. A stored reply written without that header has no row. An unstored reply's responder is in `messaging_unstored_late_replies`, never here, so each fact is stored once. |
| `messaging_late_reply_positions` | `LateReplyId` (FK to `messaging_late_replies`, cascade); unique (`InboxPartitionId`, `InboxOffset`) (business key) | LateReplyId → InboxPartitionId, InboxOffset; (InboxPartitionId, InboxOffset) → LateReplyId | BCNF: both determinants are candidate keys. Optional fact: where the reply lies in its inbox. A reply to an inbox that no longer exists was never stored, so it has no row. A reply is recorded at most once per position, so reading an inbox again after a crash never records it twice. Check: InboxOffset at least 0. |
| `messaging_unstored_late_replies` | `LateReplyId` (FK to `messaging_late_replies`, cascade); unique (`CorrelationId`, `ReasonCode`, `RepliedBy`) (business key) | LateReplyId → CorrelationId, ReasonCode, RepliedBy; (CorrelationId, ReasonCode, RepliedBy) → LateReplyId | BCNF: both determinants are candidate keys. Subtype of a late reply that was never stored, because its inbox was gone when it was sent (INBOX_EXPIRED). Such a reply has no inbox position, so its natural key is the request, the reason and the responder: recording the same refused reply again (a retried responder, or a retried audit batch) adds nothing (rule 4). `CorrelationId` and `ReasonCode` are copies of the supertype row's, with a written reason in the model (`IsCopiedBecause`): they let one unique index cover the key. The copies are kept equal in application code, not in the database (rule 6): `MessagingDbContext` refuses a save that adds or changes either side so that they differ (`RequestReplyAuditTests.A_save_whose_copied_correlation_id_or_reason_differs_from_its_late_reply_is_refused`). |
| `messaging_cancelled_request_skips` | `Id` (UUIDv7); unique (`GroupId`, `PartitionId`, `Offset`) (business key) | Id → CorrelationId, GroupId, PartitionId, Offset, Actor, At; (GroupId, PartitionId, Offset) → Id | BCNF: both determinants are candidate keys. One row per cancelled request a consumer group acked without delivering; actor `system`. GroupId and PartitionId have no FK (the audit outlives the group and a split partition). Indexed on CorrelationId. Check: Offset at least 0. |

**4NF and 5NF.** No table has a multi-valued dependency or a join dependency not implied by its keys, so all are in 5NF. No table has a nullable column: each optional fact (a stored late reply's responder and its inbox position, and an unstored one's natural key) is a subtype table.

**Query paths.** Every foreign key, business key (the instance id, the inbox position, an unstored late reply's key, the group position of a skip) and declared query path has an index. Sending (which creates the inbox), a timeout, a cancel, a skip, late replies (TIMED_OUT and CANCELLED), detaching (which deletes the inbox), a reply to a deleted inbox recorded twice (the unstored key lookup and the copy check), and after a restart the reconciliation of the cancel log, an attach, replies to a kept inbox and its expiry are checked by the module's query-plan test (`QueryPlanTests.Every_request_reply_inbox_cancel_and_audit_query_searches_an_index_and_never_scans_a_table`). Loading every inbox at startup reads the whole table once, like the module's other startup loads; that one statement is not part of the check.

## Transactional outbox and inbox (opt-in per module)

MSG 9 (JAM-164). These tables are defined in the shared project `src/Crossdock.Eventing` (`EventingModel.cs`) and live in the database of the module that uses them, with that module's table prefix (written `{p}` below). A producing module calls `ApplyOutbox(prefix)` and `OutboxEvent<TEvent>()` per event type in its `OnModelCreating`, plus `OutboxEventDraining<TOld>()` for an older version whose rows are still waiting; a consuming module calls `ApplyInbox(prefix)`. No production module does yet, so no committed migration creates them; today they exist only in the test modules' databases (prefixes `tprod_` and `tcons_`, created with `EnsureCreated`, `tests/Crossdock.Messaging.Tests/Events/EventsTestKit.cs:72-150`) and the demo's (`orders_` and `warehouse_`). Every change to them goes through the module's change log (rule 7), with the actors `system:outbox:<module>` and `system:event-handler:<module>.<handler>`.

```mermaid
erDiagram
    p_outbox_aggregate_sequences ||--o{ p_outbox_messages : "sequences"
    p_outbox_messages ||--|| p_outbox_event_NAME : "fields of"
    p_outbox_event_NAME ||--o| p_outbox_event_NAME_FIELD : "nullable field"
    p_outbox_event_NAME ||--o{ p_outbox_event_NAME_LIST : "list field"
    p_inbox_handlers ||--o{ p_inbox_messages : "handled"
    p_inbox_messages ||--o{ p_inbox_message_positions : "delivered from"

    p_outbox_aggregate_sequences {
        TEXT AggregateId PK "UUIDv7"
        TEXT AggregateType "max 128"
        INTEGER LastSequence "concurrency token"
    }
    p_outbox_messages {
        TEXT Id PK "UUIDv7, the message id"
        TEXT AggregateId FK "unique with AggregateSequence"
        INTEGER AggregateSequence
        TEXT EventName "max 128"
        INTEGER EventVersion
        TEXT OccurredAt
        TEXT CorrelationId
    }
    p_outbox_event_NAME {
        TEXT OutboxMessageId PK, FK
        TEXT AggregateId "copy"
        any FIELD "one column per scalar field"
    }
    p_outbox_event_NAME_FIELD {
        TEXT OutboxMessageId PK, FK
        any Value
    }
    p_outbox_event_NAME_LIST {
        TEXT OutboxMessageId PK, FK
        INTEGER Position PK
        any FIELD
    }
    p_inbox_handlers {
        TEXT Id PK "UUIDv7"
        TEXT Name "unique, max 128"
    }
    p_inbox_messages {
        TEXT HandlerId PK, FK
        TEXT MessageId PK
        TEXT HandledAt
    }
    p_inbox_message_positions {
        TEXT HandlerId PK, FK
        TEXT QueuePartitionId PK
        INTEGER QueueOffset PK
        TEXT MessageId FK
    }
```

(Mermaid names cannot contain `{` or `<`; `p_` stands for the module's prefix, `NAME` for an event's table name with its version (for example `test_order_placed_v1`) and `FIELD` and `LIST` for its field tables.)

**Event tables.** Each version of an event type mapped with `OutboxEvent<TEvent>()` or `OutboxEventDraining<TEvent>()` gets its own tables, built by convention from its `[WireField]`s (`src/Crossdock.Eventing/Outbox/EventLayout.cs:58-73`) and mapped as EF Core property-bag entities (`EventingModel.cs:152-200`). A model maps one current version per wire name; older versions are mapped only to drain, and the outbox writer refuses them (`EventingModel.cs:203-217`; `Outbox/OutboxWriter.cs:32-33`).

- `{p}outbox_event_<wire name>_v<version>`, with '.' and '-' turned into '_' (for example `tprod_outbox_event_test_shipment_planned_v1`, `EventLayout.cs:127-128`), keyed by `OutboxMessageId` (FK to `{p}outbox_messages`, cascade): one column per scalar field, and a nested record's fields inline as `<Field>_<Sub>`;
- a subtype table `<event table>_<field>` per nullable field, keyed like its parent, with a row only when the field has a value; a scalar's value is in the column `Value`;
- a child table `<event table>_<field>` per list field, keyed by the parent's key plus `Position` (`Position2` for a list inside a list); each child table's FK to its parent cascades.

Every column is required (no nullable column). Decimals are stored as invariant text so their scale survives (`EventingModel.cs:33-35`). Doubles are stored as their IEEE 754 bit pattern in a 64-bit integer, so NaN and -0.0 survive (`EventingModel.cs:37-43`). `tests/Crossdock.Messaging.Tests/Events/OutboxMappingTests.cs:18-39` lists the seven tables of an event with every kind of field.

| Table | Key | FDs | Normal form and why |
| -- | -- | -- | -- |
| `{p}outbox_aggregate_sequences` | `AggregateId` (UUIDv7) | AggregateId → AggregateType, LastSequence | BCNF. One row per aggregate that has raised an event: the last sequence number given to its events. Published outbox rows are deleted, so the next number cannot come from `{p}outbox_messages`. `LastSequence` is a concurrency token: two transactions that take the same number cannot both commit. `AggregateType` is stored here only: in `{p}outbox_messages` the aggregate id is not a key, so AggregateId → AggregateType there would break BCNF. |
| `{p}outbox_messages` | `Id` (UUIDv7, the message id every republish carries); unique (`AggregateId`, `AggregateSequence`) (business key); FK AggregateId to `{p}outbox_aggregate_sequences` (restrict) | Id → AggregateId, AggregateSequence, EventName, EventVersion, OccurredAt, CorrelationId; (AggregateId, AggregateSequence) → Id | BCNF: both determinants are candidate keys. One row per committed event not yet published; deleted, with its event rows, once the broker has it. |
| `{p}outbox_event_<name>_v<N>` | `OutboxMessageId` (FK to `{p}outbox_messages`, cascade) | OutboxMessageId → every field column | BCNF. The event's scalar and nested fields. Its `AggregateId` column repeats `{p}outbox_messages.AggregateId` for the same message, so that the event's row holds every field of the event. It carries a written copy reason (`EventingModel.cs:176-178`), and the outbox writer writes both from the same event (`Outbox/OutboxWriter.cs:61, 69-73`). |
| `{p}outbox_event_<name>_v<N>_<field>` (nullable field) | the parent's key (FK to the parent, cascade) | parent key → Value (or the nested record's columns) | BCNF. Subtype table: a row only when the field has a value, so no nullable column. |
| `{p}outbox_event_<name>_v<N>_<field>` (list field) | the parent's key plus `Position` (FK to the parent, cascade) | (parent key, Position) → the element's columns | BCNF. One row per list element, in order. |
| `{p}inbox_handlers` | `Id` (UUIDv7); unique `Name` (business key, `<module>.<handler>`) | Id → Name; Name → Id | BCNF: both determinants are candidate keys. One row per handler, created when its runner starts (`Inbox/InboxHandlerRunner.cs:356-379`). |
| `{p}inbox_messages` | (`HandlerId`, `MessageId`); FK HandlerId to `{p}inbox_handlers` (restrict); index (`HandlerId`, `HandledAt`) | (HandlerId, MessageId) → HandledAt | BCNF. One row per event a handler has handled, written in the same transaction as the handler's effect; a delivery whose key is already here is skipped. A row is deleted once it has no position left and was handled longer ago than the prune grace (`<Module>:Inbox:PruneGrace`, by default the handler queue's time retention; never for a queue that deletes nothing by age). MessageId has no FK: the event's outbox row is in another module's database and is deleted after publishing. |
| `{p}inbox_message_positions` | (`HandlerId`, `QueuePartitionId`, `QueueOffset`); FK (`HandlerId`, `MessageId`) to `{p}inbox_messages` (restrict, indexed) | (HandlerId, QueuePartitionId, QueueOffset) → MessageId | BCNF. One row per queue position a copy of a handled message was delivered from: the handler's queue, or its dead-letter queue for a redrive. A message can have several (a republish after a crash, a split, a redrive). Each copy's position is written when it is handled or skipped as a duplicate, in the same transaction, before the ack. A position holds one record, so it names one message. The handler is part of the key because the inbox does not assume a partition id is unique across handlers (`EventingModel.cs:103-115`). Rows below their partition's retained log start are pruned. |

**4NF and 5NF.** No table has a multi-valued dependency or a join dependency not implied by its keys, so all are in 5NF: each list field is its own child table, never two independent lists in one. No table has a nullable column: every optional field is a subtype table (`tests/Crossdock.Messaging.Tests/Events/OutboxRulesTests.cs:46-47` checks that no outbox property is nullable).

**Query paths.** Every foreign key, business key and declared query path has an index:

- the dispatcher pages the outbox by its primary key, then reads one aggregate's waiting events through the unique (AggregateId, AggregateSequence) index (query path `dispatch-aggregate`), and each event's rows by their primary keys;
- the handler runner looks up (HandlerId, MessageId) by the primary key of `{p}inbox_messages` (query path `handled`) and a copy's position by the primary key of `{p}inbox_message_positions`;
- the pruner deletes positions through that primary key's prefix (HandlerId, QueuePartitionId) (query path `prune`), and finds the messages to forget through the index (HandlerId, HandledAt) (query path `forget`), checking each for a position left through the index (HandlerId, MessageId) (query path `positions-of-message`, which also serves the foreign key);
- the FKs of the event tables are the leading columns of their primary keys.

`OutboxRulesTests.The_outbox_event_and_inbox_tables_follow_every_normalization_rule` (line 29) runs the normalization rules on the test modules' models, and `OutboxRulesTests.Every_outbox_dispatch_handler_inbox_and_prune_query_searches_an_index_and_never_scans_a_table` (line 51) runs `EXPLAIN QUERY PLAN` on every statement of a dispatch, a handling, a duplicate skip and a prune (both passes: with the default grace of 7 days the forget query runs too), and fails on a table scan.
