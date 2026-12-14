# ORM Schema Format

_Last updated: 2026-12-14, during JAM-1057 (orm-compile version 2, for CrossQL 1's pipe-only reserved words). Before that 2026-12-12, during JAM-961 (ORM 4). Format 1 was approved by the user on 2026-12-09; ORM 3 added the `index`, `mvd`, `jd` and `check` members and delimited-list reasons to it on 2026-12-10 (user-approved: no module schema or stored data used format 1 yet). ORM 4 added `allow scan` on a path, `returns` on a query and nullable query parameters to it on 2026-12-11 (JAM-961 decision 2, user-approved: an amendment in place; every file and golden file valid before stays valid, with the same results), and the `bad-default` check on 2026-12-12 (JAM-961 decisions 26 to 29, user-approved; no module schema or golden file had a default that doesn't fit)._

A schema file, `<module>.cxs`, declares one module's data for Crossdock's own ORM (epic JAM-956): its tables, columns, types, keys, functional dependencies, query paths, the reasons rule 5 asks for, its declared CrossQL queries and rule 6's declarative engine policies. It is the single source the ORM generates the Rust and C# types, the migrations and CrossDB's catalog entries from. It sits next to the module's project, beside its `service.cxd` (for example `src/Modules/Crossdock.Pim/pim.cxs`).

Rule 14 applies: this page is written before the parser (`orm/crates/orm-schema`, planned), the format is versioned as `orm-schema/1` in `orm/formats.txt`, and the golden files in `orm/crates/orm-schema/golden/orm-schema/v1/` must be read the same way by every later version.

This page says what is **valid** and what the parser builds; in [Compilation](#compilation), what the schema compiler (ORM 3, `orm/crates/orm-compile`) checks and emits; and in [Query checking](#query-checking), how ORM 4 (`orm/crates/orm-query`) checks the CrossQL texts and what each declared query's typed signature is. Code generation and migrations are specified by later ORM tickets. A file the parser accepts can still be refused by the compiler.

## Example

```
format 1

/// Product information: items and their brands.
schema pim

/// A brand that items are sold under.
table brand {
  id    uuid  key
  name  text  collate "und" unique
}

/// A sellable item.
table item {
  id               uuid  key
  sku              text  unique
  name             text
  brand_id         uuid  -> brand.id
  discontinued_on  date?
    reason "only discontinued items have a date"

  fd sku -> name, brand_id
  path by_brand (brand_id)
}

/// Items of one brand, in SKU order.
query items_by_brand(brand uuid) returns item = `
  FROM item
  |> WHERE brand_id = $brand
  |> ORDER BY sku
`

publication item_changes tables (item, brand)
```

## Lexical rules

- **Encoding.** UTF-8 with no byte-order mark. Outside string literals, doc text, comments and query text every byte is ASCII. Inside them any UTF-8 is kept byte for byte, with no normalization. Invalid UTF-8 is an error.
- **Size.** A file is at most 1 MiB (1,048,576 bytes); a larger file is refused before parsing.
- **Line endings.** LF or CRLF, mixed freely. A lone CR is an error.
- **White space.** Spaces, tabs and line endings separate tokens and are otherwise ignored: the format is not indentation-sensitive. The canonical printer (below) fixes the layout.
- **Comments.** `//` to the end of the line. A comment is ignored except by the printer, which keeps it on its own line before the declaration or member that follows it.
- **Doc text.** `///` to the end of the line. One or more `///` lines directly before a `schema`, `table`, column, `query` or policy declaration are its documentation; the parser keeps their text (after `///` and one optional space) joined by LF. Doc text anywhere else is an error.
- **Identifiers.** `[a-z][a-z0-9_]*`, at most 63 bytes, case-sensitive. A keyword (below) is never an identifier. There is no quoting.
- **Reserved words.** `format schema table query key unique index fd mvd jd check path reason collate default true false max fixed precision with`. These are never identifiers, because a table member, a column option or a type's next word may start with them (white space is not significant, so a column named `max` after a column would read as an option). Every other word in the grammar below (`partition`, `on`, `by`, `from`, `to`, `label`, `years`, `allow`, `scan`, `returns`, …) is contextual: it is a keyword only where the grammar expects it, so `from`, `to` and `label` stay usable as column names. Type names are not reserved either.
- **Integers.** `0` or `[1-9][0-9]*`, at most 19 digits (fits a signed 64-bit integer), with an optional leading `-` where a default value allows it.
- **Decimals.** An integer, `.`, then one or more digits. At most 38 digits in all.
- **Strings.** `"` … `"` on one line. The escapes are `\"` and `\\`; any other `\` is an error. A string is at most 4,096 bytes.
- **Query text.** `` ` `` … `` ` ``, may span lines, kept byte for byte (decision 12). It cannot contain a backtick. At most 65,536 bytes. The parser checks only that it is closed; DB 35's CrossQL parser checks its content in a later ORM ticket, and its errors point at lines of this file.
- **Punctuation.** `{ } ( ) , . -> ->> ? =`. `->>` is one token, so `->` followed by `>` with nothing between them is always `->>`.

## File structure

```
file        = "format" "1" { doc } "schema" ident { declaration }
declaration = { doc } ( table | query | policy )
doc         = "///" text-to-end-of-line
```

- The first token of a file is `format` and the second is the format number. A number other than `1` is refused with `unsupported-format`.
- One `schema` per file. Its name is the module's schema name (`pim`, `messaging`); every table it declares belongs to it.
- Names are unique within a file across tables, queries and policies (`duplicate-name`).

## Tables

```
table   = "table" ident "{" { member } "}"
member  = { doc } ( column | table_key | table_unique | table_fk | index | fd | mvd | jd | check | path )
column  = ident type [ "?" ] { column_option }
column_option = "key" | "unique" | "->" ident "." ident
              | "collate" string | "max" integer | "fixed" integer | "precision" integer
              | "default" literal | "reason" string
table_key    = "key" "(" ident { "," ident } ")"
table_unique = "unique" "(" ident { "," ident } ")"
table_fk     = "(" ident { "," ident } ")" "->" ident "(" ident { "," ident } ")"
index        = "index" ident "(" ident { "," ident } ")"
fd           = "fd" ident { "," ident } "->" ident { "," ident }
mvd          = "mvd" ident { "," ident } "->>" ident { "," ident }
check        = "check" ident query_text
jd           = "jd" "(" ident { "," ident } ")" "," "(" ident { "," ident } ")" { "," "(" ident { "," ident } ")" }
path         = "path" ident "(" ident { "," ident } ")" [ "allow" "scan" string ]
literal      = string | integer | decimal | "true" | "false"
```

- **Primary key.** Exactly one per table: either one column marked `key`, or one `key (…)` member. None or two is `key`.
- **Nullable columns** are written `type?` and must have `reason "…"` (rule 5, decision 10); without it the error is `missing-reason`. `reason` on a column that is not nullable and not atomic-reason-bearing (below) is `unexpected-reason`.
- **Atomic reasons.** A `json` or `document` column (a payload kept verbatim as received, rule 5) must have `reason "…"` too. A column that is both nullable and `json` or `document` has one `reason`, which must explain both.
- **Delimited-list names.** A `text` or `binary` column whose name ends in `_list`, `_csv` or `_ids` looks like a list in one column (a 1NF break). It may carry `reason "…"`, an atomic reason saying why the value is one fact; the parser accepts it there, and the compiler refuses such a column without one (`delimited-list`).
- **Length and precision** are column options, not part of the type (DB 23): `max n` (1 ≤ n ≤ 2^31 − 1) on `text` (characters, counted as Unicode code points; decision 29) or `binary` (bytes); `fixed n` on `text`, a fixed length in characters padded with spaces on assignment, as SQL's `CHAR(n)`; `precision p` (0 ≤ p ≤ 7 fractional digits, DB 23's 100 ns ticks) on `time`, `time with time zone`, `timestamp` and `timestamp with time zone`. `max` and `fixed` together, or an option on another type, is `bad-option`.
- **Defaults** fit their column (ORM 4, decisions 26 to 29): `true` and `false` only a `boolean` column; a number only a numeric column (`int*`, `uint*`, `decimal`, `float*`); and every default must be a value DB 23's own parser (`crossdb-types`, `Value::parse`) makes for the column's CrossQL type, so it is in range, at the decimal's scale, and a valid date, time, uuid and so on. A `text` default has at most `max` or `fixed` code points (a shorter `fixed` value is padded on assignment), and a `binary` default at most `max` bytes. Otherwise it is `bad-default`, located at the column. CrossDB itself drops length parameters today (`crossdb-types`, `ty.rs`), so the length part is the ORM's own check.
- **Foreign keys.** `-> table.column` on a column, or `(a, b) -> table (x, y)` as a member, with equal column counts. The target may be in the same file only; cross-module references are forbidden by rule 1.
- **Functional dependencies.** `fd a, b -> c, d` declares that `a, b` determine `c, d` (rule 5). The parser checks only that each name is a column of the table.
- **Indexes.** `index name (a, b)` declares a non-unique index on the table, in column order. Its name shares the file's namespace (`duplicate-name`). A unique index is written `unique (…)`.
- **Multi-valued dependencies.** `mvd a ->> b` declares that `a` multi-determines `b` (Fagin 1977; rule 5's 4NF).
- **Join dependencies.** `jd (a, b), (b, c)` declares that the table is the join of its projections on the listed components (rule 5's 5NF). There are at least two components; the compiler checks that together they name every column.
- **CHECK constraints.** ``check name `expr` `` declares a CHECK constraint (decision 25). The expression is CrossQL over the table's columns, kept verbatim like query text; ORM 4 (JAM-961) binds it (decision 26). Its name shares the file's namespace (`duplicate-name`).
- **Query paths.** `path name (a, b)` declares a query path, which rule 5 requires to be indexed. A path's name is local to its table.
- **Scan exemptions.** `path name (a, b) allow scan "reason"` declares the path **exempt** (DB 46 decision 22, ORM 4 decision 12): a query whose equalities cover the path's columns may read the table whole, and the reason says why that is fine (for example a few rows of reference data). The reason is required after `allow scan` and is not empty (`syntax`). The path still gets its index. CrossDB's planner applies the exemption (wiki [CrossDB CrossQL Reference](CrossDB-CrossQL-Reference), "Scan policy").
- **Options appear at most once** per column, in any order; the printer writes them in the order of the grammar.
- **Where a column ends.** A column's options end at the first token that cannot continue them. `key` or `unique` followed by a parenthesized list starts a `key (…)` or `unique (…)` member, not an option of the column before it, unless the list's `)` is followed by `->`: then the word is the column's option and the list starts a foreign key member. So `id uuid key` followed by `(id) -> t (a)` is a keyed column and a foreign key.
- **Foreign key widths.** `(a, b) -> t (x, y)` needs as many target columns as columns; a mismatch is `syntax`.

## Types

A column's type is one of DB 23's canonical type names, written in lower case, with no aliases (decision 4). The names and ranges are DB 23's (wiki [CrossDB Storage Format](CrossDB-Storage-Format), "Values and types (DB 23)", and [CrossDB CrossQL Reference](CrossDB-CrossQL-Reference), "Types and conversions"; DB 23, JAM-750, approved 2026-12-09):

| Type | Notes |
| -- | -- |
| `boolean` | |
| `int8` `int16` `int32` `int64` `int128` `int256` | signed |
| `uint8` `uint16` `uint32` `uint64` `uint128` `uint256` | unsigned |
| `decimal(p, s)` | both parameters always: 1 ≤ p ≤ 38, 0 ≤ s ≤ p |
| `float16` `float32` `float64` `float128` `float256` | IEEE 754 |
| `text` | options `collate`, `max`, `fixed` |
| `binary` | option `max` |
| `date` | |
| `time`, `time with time zone` | option `precision` |
| `timestamp`, `timestamp with time zone` | option `precision` |
| `interval year to month`, `interval day to second` | |
| `uuid` | |
| `hierarchy` | |
| `node`, `edge` | |
| `json`, `document` | need a `reason` (rule 5: a payload kept verbatim as received) |

Composite types (`array`, `list`, `multiset`, `row`, `record`, `any`, `path`) are values only and are refused as column types (rule 5), with `unknown-type`. The words of a multi-word name are separated by white space; the printer writes one space.

```
type = "boolean" | int_name | "decimal" "(" integer "," integer ")" | float_name
     | "text" | "binary" | "date" | "time" [ "with" "time" "zone" ]
     | "timestamp" [ "with" "time" "zone" ] | "interval" ( "year" "to" "month" | "day" "to" "second" )
     | "uuid" | "hierarchy" | "node" | "edge" | "json" | "document"
```

## Declared queries

```
query = "query" ident "(" [ param { "," param } ] ")" [ "returns" ident ] "=" query_text
param = ident type [ "?" ]
```

- The text is one CrossQL statement. A parameter is referred to in it as `$name`, CrossQL's named marker (ORM 4 decision 3). The parser keeps the text and its location; it does not read it. [Query checking](#query-checking) says what the text may be.
- A parameter's type is a column type name from [Types](#types), with no column options. `type?` means the parameter accepts NULL; without `?` it does not (decision 6). Parameter names are unique within the query (`duplicate-name`).
- `returns t` says the query's rows are **tracked entities** of table `t`, which must be declared in the file (`unknown-table`). Without `returns`, rows are read-only **views** (decision 5).

## Policies

Rule 6's closed list of declarative engine policies. Each form is fixed here so format 1 never changes for them; what each does is specified when a ticket builds it.

```
policy = partition | retain | downsample | row_security | mask
       | duality | graph | projection | publication
duration = integer ( "years" | "months" | "days" | "hours" | "minutes" | "seconds" )

partition    = "partition" ident "on" ident "by" ( "range" "(" ident ")" "every" duration
             | "hash" "(" ident { "," ident } ")" "into" integer
             | "list" "(" ident ")" )
retain       = "retain" ident "on" ident "by" ident "for" duration
downsample   = "downsample" ident "on" ident "by" ident "every" duration "into" ident "=" query_text
row_security = "row_security" ident "on" ident "for" verb { "," verb } "using" query_text
verb         = "read" | "insert" | "update" | "delete"
mask         = "mask" ident "on" ident "." ident "with" ident [ "(" literal { "," literal } ")" ]
duality      = "duality" ident "=" query_text
graph        = "graph" ident "{" { graph_part } "}"
graph_part   = "node" ident "label" ident
             | "edge" ident "from" ident "to" ident "label" ident
projection   = "projection" ident "=" query_text
publication  = "publication" ident "tables" "(" ident { "," ident } ")"
```

- `row_security`'s `using` text is a predicate in rule 6's restricted predicate language; `downsample`, `duality` and `projection` texts are restricted declarative CrossQL. Both are specified in [Restricted languages](#restricted-languages). Like declared queries, the parser keeps them verbatim.
- A policy starts with its kind word (`partition`, `retain`, …); there is no `policy` keyword.
- Tables named by a policy must be declared in the same file (`unknown-table`), and columns named by one must be columns of its table (`unknown-column`).
- A duration's count and a hash partition's count are at least 1 (`syntax`).
- A `row_security` verb listed twice is `duplicate-option`.

## Errors

Every error has a code, the file, a 1-based line and column (counted in bytes from the start of the line), and a message. The parser stops at the first error. Comments may appear wherever white space may; the parser attaches each to the next declaration, table member or graph part, or to the end of its block.

| Code | When |
| -- | -- |
| `encoding` | Invalid UTF-8, a byte-order mark, a non-ASCII byte outside strings, doc text, comments and query text |
| `too-large` | The file is over 1 MiB, or a string, query text or identifier is over its limit |
| `line-ending` | A lone CR |
| `token` | A character that starts no token, an unclosed string or query text, a bad escape, an integer out of range |
| `syntax` | A token where the grammar does not allow it, a count below its minimum, or a foreign key whose column counts differ |
| `unsupported-format` | `format` is not `1` |
| `depth` | Nesting deeper than 32 (format 1's grammar nests at most two levels, so this guards later versions) |
| `duplicate-name` | Two declarations, or two columns of one table, with the same name |
| `unknown-type` | A type name DB 23 does not define, or wrong parameters |
| `key` | A table with no primary key, or with two |
| `missing-reason` | A nullable, `json` or `document` column without `reason` |
| `unexpected-reason` | `reason` on a column that needs none |
| `bad-option` | `max`, `fixed`, `precision` or `collate` on a type that doesn't take it, out of range, or `max` with `fixed` |
| `duplicate-option` | A column option, or a `row_security` verb, given twice |
| `unknown-column` | A key, unique, foreign key, index, fd, mvd, jd, path or policy naming a column the table does not have |
| `unknown-table` | A foreign key, policy or `returns` naming a table not declared in the file |
| `misplaced-doc` | `///` before something that takes no documentation |
| `bad-default` | A `default` that doesn't fit its column's type, range, scale or length |

## Compilation

The schema compiler (ORM 3, JAM-960; crate `orm/crates/orm-compile`, layer `compile`) reads a file the parser accepted. It builds the **model** that the code generators (ORM 5, ORM 6) and the migration differ (ORM 7) consume, checks rules 5 and 6, and emits the file's **DDL**: CrossQL statements that carry rule 5's declarations to CrossDB's catalog (DB 57). Like the parser, it stops at the first error, in file order.

### The model

For each table, the model holds:

- its columns, in file order, with their types, nullability, options and reasons;
- its **candidate keys**: the primary key and each `unique` column or `unique (…)` member. Each `unique` is also a **business key** (decision 4);
- its **functional dependencies**: the primary key's implied one, from the key to every other column (decision 5), plus each written `fd`;
- its multi-valued and join dependencies, foreign keys, CHECK constraints and query paths, as written, each path with its scan exemption's reason if it has one;
- its **indexes**: the explicit `index` members, plus the derived ones (below);
- whether it is a **subtype** of another table. A table is a subtype of T when its primary key is also a foreign key to T's primary key (decision 9). ORM 5 generates a subtype table as an entity of its own, like any other table; generating it as an optional one-to-zero-or-one part of T is planned and not built. Subtype tables are where rule 5 puts optional facts.

The model is a set of Rust types with no on-disk form (decision 13).

### Rule 5 checks

A table's columns are written U below, and X⁺ is the **closure** of a column set X under the table's functional dependencies. The closure is every column that X determines, found by applying the dependencies until nothing changes (Armstrong's axioms; Beeri and Bernstein 1979, "Computational problems related to the design of normal form relational schemas", ACM TODS 4(1)). X is a **superkey** when X⁺ = U.

For each table, in this order:

1. **Delimited lists.** A `text` or `binary` column named `*_list`, `*_csv` or `*_ids` with no `reason` is `delimited-list`.
2. **Foreign keys.** A foreign key's target columns must be the target table's primary key or one of its `unique` sets, in any order, with the same types in the same pairing. Otherwise it is `bad-foreign-key`.
3. **Functional dependencies (BCNF).** For each written `fd X -> Y`:
   - Y ⊆ X is `fd-trivial`;
   - X not a superkey is `not-bcnf`. The determinant then decides columns it isn't a key for, so the same fact would be stored in many rows;
   - X a superkey, but containing no declared candidate key, is `undeclared-key`: X holds a key that has no `unique`, so it would have no unique index.
4. **Multi-valued dependencies (4NF).** For each `mvd X ->> Y`, with Y′ = Y − X:
   - Y′ empty, or X ∪ Y = U, is `mvd-trivial`;
   - X not a superkey is `not-4nf` (Fagin 1977, "Multivalued dependencies and a new normal form for relational databases", ACM TODS 2(3)).
5. **Join dependencies (5NF).** For each `jd (R1), (R2), …`:
   - components that together don't name every column are `jd-cover`;
   - a component that names every column is `jd-trivial`;
   - a join dependency not implied by the table's candidate keys is `not-5nf`. A table is in 5NF (projection-join normal form) when every join dependency that holds is implied by its candidate keys (Fagin 1979, "Normal forms and relational database operators", SIGMOD).
   - The test is **the chase** (Maier, Mendelzon and Sagiv 1979, "Testing implications of data dependencies", ACM TODS 4(4)). Build a tableau with one row per component. A row holds the shared symbol aᵢ in each column of its component, and a symbol of its own in every other column. Then apply each candidate key K as the dependency K → U: when two rows agree on every column of K, make them equal in every column, keeping aᵢ over a row's own symbol. Repeat until nothing changes. The join dependency is implied exactly when some row is then aᵢ in every column.
6. **Indexes.** The compiler derives an index for each need that no explicit or earlier index covers. An index **covers** a need when its leading columns are the need's columns, in any order, as in the C# `NormalizationRules`. A key is the exception: it needs a unique index on exactly its columns, in order, because a unique index on more columns would not enforce it. In this order:
   - the primary key: unique, kind `pk`;
   - each `unique`: unique, kind `uq`;
   - each foreign key: kind `fk`;
   - each `path`: kind `path`, named after the path.

   After this step every foreign key, business key and query path has an index; a test proves it.
7. **Index names.** A derived index is named `ix_<table>_<kind>_<columns joined by _>`, or `ix_<table>_path_<path name>` for a path (decision 20). For example, `ix_item_pk_id`, `ix_item_uq_sku`, `ix_item_fk_brand_id` and `ix_item_path_by_brand`. A name over 63 bytes is cut to 54 bytes, followed by `_` and the 8 lower-case hex digits of the 32-bit FNV-1a hash of the full name. A derived name equal to any other name in the file is `index-name`.

### Rule 6 checks

The parser accepts only the nine policy forms, so no other kind of policy can be written. The compiler checks each policy's structure. Every failure below is `bad-policy`:

- **`partition … by range (c)`:** c is an integer, decimal, float, date, time or timestamp column. **`by list (c)`** and **`by hash (…)`:** no column is `json`, `document`, `node`, `edge` or `hierarchy`.
- **`retain` and `downsample`:** the `by` column is a `date` or `timestamp` column, with or without time zone. A `downsample`'s `into` table is another table, not the source.
- **`graph`:** each node names a different table. Each edge's table has a foreign key to its `from` table and one to its `to` table, and both are nodes of the same graph.
- **`publication`:** no table is listed twice.

The texts of `row_security`, `downsample`, `duality` and `projection` are checked by ORM 4 (JAM-961), with CrossDB's parser and binder (decision 11); see [Query checking](#query-checking).

### Errors

Compiler errors have the parser's form (code, file, line, column, message), plus the rule they enforce. Printed: `pim.cxs:34:3: error[not-bcnf] (rule 5): fd sku -> name: (sku) is not a superkey of item`. The location is the declaration at fault: the column, member or policy.

| Code | Rule | When |
| -- | -- | -- |
| `delimited-list` | 5 | A `*_list`, `*_csv` or `*_ids` text or binary column with no atomic `reason` |
| `bad-foreign-key` | 5 | A foreign key whose target isn't the target table's primary key or a `unique` set, or whose column types differ |
| `fd-trivial` | 5 | An `fd` whose right side is inside its left side |
| `not-bcnf` | 5 | An `fd` whose determinant is not a superkey |
| `undeclared-key` | 5 | An `fd` whose determinant is a superkey containing no declared candidate key |
| `mvd-trivial` | 5 | An `mvd` that is trivial |
| `not-4nf` | 5 | A non-trivial `mvd` whose left side is not a superkey |
| `jd-cover` | 5 | A `jd` whose components don't name every column |
| `jd-trivial` | 5 | A `jd` with a component that names every column |
| `not-5nf` | 5 | A `jd` not implied by the candidate keys |
| `index-name` | 5 | A derived index name equal to another name in the file |
| `bad-policy` | 6 | A policy whose structure breaks a rule above |

### DDL

The compiler emits one CrossQL script per file. Its rule 5 clauses are specified on [CrossDB CrossQL Reference](CrossDB-CrossQL-Reference), "Rule 5 declarations" (decision 18). Layout:

- Tables come in **foreign-key order**: a table comes after every table it references (a reference to itself doesn't count), and ties keep file order. When the remaining tables form a cycle, the first of them in file order is created next, and each of its foreign keys to a table not yet created is added at the end of the script, with `ALTER TABLE … ADD CONSTRAINT … FOREIGN KEY`.
- Names are schema-qualified (`pim.item`). Index and constraint names are not. A name that is a CrossQL reserved word is written as a delimited identifier (`"at"`). The reserved words are the list on [CrossDB CrossQL Reference](CrossDB-CrossQL-Reference#reserved-words), copied into `orm-compile/src/reserved.rs` and checked against the page by `orm-compile/tests/reserved.rs`. Version 1 quoted the words CrossQL 1 reserved before its pipe-only revision, such as `"value"` and `"order"` ([version 2](#version-2-of-the-compiler-output)).
- Each table is one `CREATE TABLE` statement, followed by a `CREATE INDEX` for each non-unique index (explicit, `fk` and `path`). Statements end with `;` and a line feed, and a blank line separates tables.
- Inside `CREATE TABLE`, in this order:
  - each column, in file order: name, type, `NOT NULL` or `NULL`, `COLLATE "…"`, `DEFAULT …`, then `NULLABLE REASON '…'` (nullable) or `ATOMIC REASON '…'` (`json`, `document`, or a delimited-list name). A column that is both nullable and atomic gets both clauses, with the same text;
  - `CONSTRAINT <pk index name> PRIMARY KEY (…)`;
  - `CONSTRAINT <uq index name> UNIQUE (…)` and `BUSINESS KEY (…)` for each `unique`;
  - each foreign key, as `CONSTRAINT fk_<table>_<columns> FOREIGN KEY (…) REFERENCES <schema>.<table> (…)`, named by the same truncation rule;
  - each `check`, as `CONSTRAINT name CHECK (expr)`;
  - each written `fd`, `mvd` and `jd`, as `FUNCTIONAL DEPENDENCY (…) -> (…)`, `MULTIVALUED DEPENDENCY (…) ->> (…)` and `JOIN DEPENDENCY (…), (…)`. The primary key's implied dependency is not written: the catalog knows it from the key;
  - each `path`, as `PATH name (…)`, followed by ` ALLOW SCAN '…'` when it is exempt.
- Strings are single-quoted, with `'` doubled. `true` and `false` become `TRUE` and `FALSE`.
- Policies are not emitted. Each policy's DDL comes with the ticket that builds it.

Types are written with DB 23's canonical CrossQL names:

| Schema | CrossQL |
| -- | -- |
| `boolean`, `int8` … `int256`, `uint8` … `uint256`, `float16` … `float256`, `date`, `uuid`, `hierarchy`, `node`, `edge`, `json`, `document` | the same name in capitals |
| `decimal(p, s)` | `DECIMAL(p, s)` |
| `text`; with `max n`; with `fixed n` | `TEXT`; `CHARACTER VARYING(n)`; `CHARACTER(n)` |
| `binary`; with `max n` | `BINARY`; `BINARY VARYING(n)` |
| `time`, `timestamp`, `… with time zone`; with `precision p` | `TIME`, `TIMESTAMP`, `… WITH TIME ZONE`; `TIME(p) …`, `TIMESTAMP(p) …` |
| `interval year to month`, `interval day to second` | `INTERVAL YEAR TO MONTH`, `INTERVAL DAY TO SECOND` |

Example, for the table `item` of [Example](#example):

```
CREATE TABLE pim.item (
  id UUID NOT NULL,
  sku TEXT NOT NULL,
  name TEXT NOT NULL,
  brand_id UUID NOT NULL,
  discontinued_on DATE NULL NULLABLE REASON 'only discontinued items have a date',
  CONSTRAINT ix_item_pk_id PRIMARY KEY (id),
  CONSTRAINT ix_item_uq_sku UNIQUE (sku),
  BUSINESS KEY (sku),
  CONSTRAINT fk_item_brand_id FOREIGN KEY (brand_id) REFERENCES pim.brand (id),
  FUNCTIONAL DEPENDENCY (sku) -> (name, brand_id),
  PATH by_brand (brand_id)
);
CREATE INDEX ix_item_fk_brand_id ON pim.item (brand_id);
```

The path `by_brand` needs no index of its own: `ix_item_fk_brand_id`'s leading column already covers it.

### Compiler golden files

`orm/crates/orm-compile/golden/orm-compile/v1/` holds valid files with their expected model dump (`.model`; an exempt path's line ends with ` allow scan "reason"`) and DDL (`.ddl`), and invalid files with their expected error (`.error`: code, rule, line, column). They are registered as the format `orm-compile 1` in `orm/formats.txt` (decision 32), with a `DIGESTS` file, so rule 14's gate freezes them: once merged, a change to what a schema file compiles to needs a new version. The DDL is what ORM 7's migrations emit and DB 57 stores, so it is treated as a format, like the schema language. Its fuzz target comes with ORM 3m (JAM-1029).

#### Version 2 of the compiler output

JAM-1057 revised CrossQL 1 in place to its pipe-only syntax, which reserves 137 words instead of 235 (decision 25 on that ticket). `value`, `order` and the other words it no longer reserves are no longer delimited in the DDL; nothing else changes. So the compiler's output is version 2, `orm-compile 2` in `orm/formats.txt` (JAM-1057 decision 25cc, user-approved 2026-12-14), with its golden files in `orm/crates/orm-compile/golden/orm-compile/v2/`: every version 1 schema file, with its model dump or error and the DDL it now compiles to. Only `names.ddl` and `policies.ddl` differ from version 1.

Version 1's files stay frozen. `tests/golden.rs` still compiles each of its schema files and compares the model dump or the error, but no longer compares its `.ddl` files, which quote the old words.

## Query checking

ORM 4 (JAM-961; crate `orm/crates/orm-query`, layer `query`) checks every CrossQL text in a schema file with CrossDB's own parser, binder and planner, so the ORM never has a second CrossQL parser. It reads a file `orm-compile` accepted, and gives each declared query a typed **signature**. The code generators build typed methods from the signatures: ORM 5 for Rust ([ORM Rust Output](ORM-Rust-Output)), ORM 6 for C# ([ORM C# Output](ORM-CSharp-Output)). A test runs these checks over every module schema file on each `cargo test` in `orm.yml`, so a wrong query fails **Build and test** (decision 13). Like the parser and the compiler, the checker stops at the first error, in file order.

### Steps

1. **Compile** the file with `orm-compile` ([Compilation](#compilation)).
2. **Bind the DDL.** The compiled DDL, with the schema prefix left out of every table name, is bound in order into an empty catalog. CrossQL has no default schema yet (planned: DB 25), and a schema file only names its own module's tables (rule 1), so its texts write `item`, not `pim.item` (decision 22). CHECK expressions are bound here, as part of `CREATE TABLE`; a failure inside one is `check-bind`, located in the CHECK's text. Any other failure is `ddl-bind`: the compiler emitted DDL CrossDB refuses, which is a compiler bug. No file the compiler accepts reaches it, so it has no golden file; `orm/crates/orm-query/tests/ddl_bind.rs` alters a compiled model by hand to prove it.
3. **Each declared query**, in file order:
   1. **Parse** the text in CrossQL 1. A syntax error is `query-syntax`. The text must be exactly one statement: a query (`SELECT`, a pipe query or `MATCH`) or one `INSERT`, `UPDATE`, `DELETE` or `MERGE` (decision 10). Anything else (a second statement, DDL, a session or transaction statement, `EXPLAIN`) is `query-kind`.
   2. **Parameters.** Every marker is named (`$name`); `$1` or `?` is `query-params`. Every marker names a header parameter, and every header parameter is used (`query-params`).
   3. **Bind** the statement against the catalog, giving the binder each header parameter's type (decision 6). Any binder error, a misspelled column or a type mismatch for example, is `query-bind`. A `MATCH` over a schema `graph` fails here until the property-graph mapping ticket emits graph DDL (decision 25).
   4. **`returns t`.** Only a query may have it. Its result must be every column of `t`, in schema order, each read straight from `t` with no expression or rename (decision 18). Filters, sorts, limits and joins that only filter are allowed; `SELECT *` or a pipe query with no `SELECT` qualifies. A join only filters when it is an inner join, not `LATERAL`, whose other side is one table, and whose `ON` is a conjunction of equalities that equates every column of one of that table's candidate keys (its primary key or a unique key) with a column of the rest of the query, a parameter or a literal: it then matches at most one row and never repeats a row of `t`. Otherwise it is `query-returns`.
   5. **Plan** the statement under `SCAN POLICY FORBID` with CrossDB's planner (DB 46). A full scan of a table, with no exempt path covering the query, is `query-scan`, naming the table and the columns an index would need. Any other refusal from the planner is `query-plan`.
   6. **Signature** ([Signatures](#signatures)).
4. **Each policy text**, in file order, is parsed and bound as below and checked against its [restricted language](#restricted-languages). It is not planned: a projection or downsample may read its tables whole.
   - A `row_security` predicate is bound as the condition of `SELECT * FROM t WHERE (<text>)`, so its names are `t`'s columns and its type must be `BOOLEAN`. The parsed condition must be the whole text, so the text can't close the parenthesis and add clauses.
   - A `projection`, `duality` or `downsample` text must be one query (`query-kind`) and binds like a declared query, with no parameters.

Every error located in a text gives the line and column in the `.cxs` file: CrossQL's span inside the text, offset from the opening backtick.

### Restricted languages

Rule 6 allows declarative engine policies only. These two languages say what a policy text may contain (decision 9). Each is a whitelist over the binder's bound tree; anything not listed is `policy-restricted`, naming what was found.

**The restricted predicate language** (`row_security`):

- columns of the policy's table, literals, and casts and `COLLATE` of an allowed expression;
- the operators `NOT`, `AND`, `OR`, `=`, `<>`, `<`, `>`, `<=`, `>=`, `IS [NOT] NULL`, `IS [NOT] TRUE`, `IS [NOT] FALSE`, `IS [NOT] UNKNOWN`, `IS [NOT] DISTINCT FROM`, `[NOT] BETWEEN`, `[NOT] IN (list)`, `[NOT] LIKE`, `+`, `-`, `*`, `/`, `%`, unary `-`, `||`, `CASE`, `EXTRACT`, `SUBSTRING`, `TRIM`, typed literals and interval literals;
- calls of built-in scalar functions (the `scalar` kind in CrossQL's function list). Every built-in scalar function is deterministic: its result depends only on its arguments.

Not allowed: subqueries, parameters, other tables, aggregate and window functions, and the current date and time (`CURRENT_DATE`, `CURRENT_TIMESTAMP` and the like), which are not deterministic. **Planned:** session values such as the current user and roles, once CrossQL has them; the ticket that builds row-level security adds them (decision 20).

**Restricted declarative CrossQL** (`projection`, `duality`, `downsample`):

- one query built from table reads, `WHERE` filters, projections (`SELECT`, `EXTEND`), aggregation (`AGGREGATE`, `GROUP BY`) and joins;
- a join is inner or left, and its condition is the equality of a declared foreign key's columns to the columns they reference, in either direction, joined by `AND`;
- expressions are those of the restricted predicate language, over any column of the query's inputs, plus calls of built-in aggregate functions without `OVER`.

Not allowed: data changes, DDL, session statements, `EXPORT DATA`, subqueries, set operations, sorts and limits, `WITH`, `MATCH`, window functions, row pattern recognition, sampling, parameters and the current date and time.

### Signatures

A declared query's signature is what the code generators need:

- its **statement kind**: `query`, `insert`, `update`, `delete` or `merge`;
- its **rows**: `entity t` (with `returns t`), `view` (a query without `returns`) or `none` (a data change);
- its **parameters**, in header order: name, type, and whether it accepts NULL;
- its **result columns**, in order: name, type, nullability and collation. A data change has none;
- the **reads** its plan makes: the table, the access (`index-seek` or `index-range`, or `full-scan` through an exempt path), the index and the columns it seeks on;
- its **run text**: the statement as CrossDB receives it at run time, with each table name schema-qualified. It is the text with `schema.` inserted before every table name the binder resolved, so it is otherwise byte for byte the text written.

A CHECK's and a policy text's signature is its result type, and for a projection, duality or downsample, its result columns.

#### The signature dump

The signatures of a file have one canonical text form, `orm-query/1` (decision 21), registered in `orm/formats.txt` with golden files in `orm/crates/orm-query/golden/orm-query/v1/`. It is UTF-8 with LF line endings, one fact per line, indented by two spaces under its declaration:

```
schema pim
query items_by_brand @40:1
  statement query
  rows entity item
  param brand UUID
  param since DATE nullable
  column id UUID
  column sku TEXT collate "und"
  column discontinued_on DATE nullable
  read item index-seek ix_item_fk_brand_id (brand_id)
  run "FROM pim.item\n  |> WHERE brand_id = $brand\n  |> ORDER BY sku\n"
check item.ti_positive @11:3 BOOLEAN
policy row_security item_owner @60:1 BOOLEAN
policy projection brand_counts @64:1
  column brand_id UUID
  column items INT64
```

- The first line is `schema` and the schema's name.
- Then each declared query, CHECK and policy text, in file order, with its location (`@line:column` of its name):
  - `query <name> @l:c`, then `statement`, `rows` (`entity <table>`, `view` or `none`), one `param` line per parameter (`nullable` when it accepts NULL), one `column` line per result column (unnamed columns are `?`), one `read` line per read in plan order, and `run` with the run text;
  - `check <table>.<name> @l:c <type>`;
  - `policy <kind> <name> @l:c`, followed by its type on the same line (`row_security`) or one `column` line per result column.
- Types are written with DB 23's canonical CrossQL names, as in the DDL. A `column` line ends with ` nullable` when the column can be NULL, and ` collate "<name>"` for a `TEXT` column with a collation other than the default.
- A `read` line is `read <table> <access> <index> (<columns>)`; a read through an exempt path adds ` exempt <path>`. The compiler gives every path an index, and CrossDB's planner applies an exemption only when no index serves the query (`crossdb-opt`, `access.rs`), so with today's compiler no read is `exempt`. The form stays in `orm-query/1` for a catalog where no index serves an exempt path.
- Strings are double-quoted, with `\"`, `\\` and `\n` escapes.

Once merged, a change to what a file's signatures are needs a new version (rule 14). Its fuzz target comes with ORM 4m (JAM-1061).

### Errors

Checker errors have the compiler's form, with the CrossQL code in place of the rule when one caused them: `pim.cxs:42:20: error[query-bind] (CQ-NAME-0002): no column has this name: brnd_id`.

| Code | When |
| -- | -- |
| `check-bind` | A CHECK expression doesn't bind |
| `ddl-bind` | The compiled DDL doesn't bind outside a CHECK (a compiler bug) |
| `query-syntax` | A declared query's or policy's text doesn't parse |
| `query-kind` | A text isn't one statement of a kind its declaration allows |
| `query-params` | A positional marker, a marker with no header parameter, or a header parameter the text never uses |
| `query-bind` | A declared query or policy text doesn't bind |
| `query-returns` | `returns` on a data change, or a result that isn't the table's row |
| `query-scan` | The plan reads a table whole with no exempt path covering it |
| `query-plan` | The planner refuses the statement for another reason |
| `policy-restricted` | A policy text uses something its restricted language doesn't allow |

### Dynamic queries

A query built at run time goes through the same checks (decision 11). `orm-query`'s builder (`orm/crates/orm-query/src/dynamic.rs`) starts from a table of a checked file (`Checked`, what `check_source` returns), and its `prepare()` returns the same signature as a declared query, or the same errors (decision 24):

```
let q = Dynamic::from(&checked, "item")?
    .join("fk_item_brand_id")?             // a declared foreign key
    .filter("brand.name", Cmp::Eq)?        // $p1, typed from the column
    .filter("item.discontinued_on", Cmp::IsNull)?
    .order_by("item.sku", Dir::Asc)?
    .limit(50)
    .returns_entity()                      // or .select(&[&"item.id", &"item.sku"])?
    .prepare()?;                           // parse, bind, plan under FORBID, signature
```

- Each step is checked when it is called. A table the file doesn't have, a column not of a table in the query (columns are named `table.column`), an unknown foreign key, or a join whose tables are both, or neither, in the query already is `query-bind` (decision 30), with no CrossQL code, the position 0:0 and a message naming the step: `filter("item.nme"): item has no column nme`.
- `join(fk)` follows a declared foreign key from either end: from the table that declares it to the table it references, or back. It is an inner join on the key's columns.
- `Cmp` is `Eq`, `NotEq`, `Lt`, `LtEq`, `Gt`, `GtEq`, `IsNull` or `IsNotNull`. Each comparison other than the two null tests adds a parameter `$p1`, `$p2`, … in filter order, typed from its column and not accepting NULL. Filters are joined by `AND`.
- `prepare()` renders a pipe query (`FROM`, then `|> JOIN`, `|> WHERE`, `|> ORDER BY`, `|> LIMIT` and `|> SELECT` steps; no `SELECT` without `returns_entity()` or `select`) and checks it as a declared query named `dynamic`, with no `returns`, or with `returns` of the start table after `returns_entity()`, which selects the start table's columns in schema order. Its errors are located in the rendered text (line 1, column 1 is its first byte), which `text()` returns.
- Each step takes any `DynamicName`: a string, or one of the typed handles ORM 5 generates (`item::TABLE`, `item::NAME`, `item::FK_ITEM_BRAND_ID`; see [ORM Rust Output](ORM-Rust-Output#dynamic-queries)). `select` takes `&[&dyn DynamicName]`, so `select(&[&"item.id", &"item.sku"])` or `select(&[&item::ID, &item::SKU])`. ORM 9 (planned) exposes the builder to C#.

## Canonical form

The printer writes a parsed file in one layout, so `parse(print(x)) == x` for every file the parser accepts, and `print(parse(print(x))) == print(x)`:

- `format 1`, a blank line, the schema's doc text and `schema`, a blank line, then each declaration in file order, separated by one blank line.
- Two spaces of indentation inside braces; one member per line; column names, types and options aligned in columns per table.
- Comments and doc text kept, each on its own line before what follows it.
- LF line endings and a final LF. Query text is written byte for byte, so line endings inside it are kept.

## Golden files

`orm/crates/orm-schema/golden/orm-schema/v1/` holds valid files with their expected trees and canonical prints, and invalid files with their expected error (code, line, column). Every later version of the parser must give the same results for them; `crossdb-policy formats` enforces that they never change.

See also: [ORM Code Guide](ORM-Code-Guide), [Data Model](Data-Model), [Architecture](Architecture), [CrossDB CrossQL Reference](CrossDB-CrossQL-Reference).
