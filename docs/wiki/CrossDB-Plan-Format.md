# CrossDB Plan Format

_Last updated: 2026-12-14, during JAM-1057 (DB 46b and the CrossQL redesign)._

`crossdb-plan/3` is the shape of a **query plan as a result set**: what `EXPLAIN` returns, what the Rust plan API returns, and what the C ABI call `crossdb_explain` (planned, DB 27) will return. There is one row per plan node, and the rows are typed columns, so tools and tests read a plan as data rather than parsing text. This page defines the columns, what goes in each one, the order of the rows, and the text form used by the golden files.

Rule 14 applies (DB 46 decision 4). This page was written before any code produced the format. Version 1 is registered in `crossdb/formats.txt` as `crossdb-plan 1`, with its golden directory at `crossdb/crates/crossdb-opt/golden/crossdb-plan/v1/`; version 2 (DB 42, JAM-769, decision 16) as `crossdb-plan 2`, at `crossdb/crates/crossdb-opt/golden/crossdb-plan/v2/`; version 3 (JAM-1057, decision 25bs) as `crossdb-plan 3`, at `crossdb/crates/crossdb-opt/golden/crossdb-plan/v3/`. Before CrossDB's first release, epoch 1 writes version 3 (see [Version 3](#version-3)). Committed golden files are frozen, and every later version must read them.

- A column is never removed, renamed, retyped or reordered.
- The meaning of an existing value never changes.
- New columns, and new values in the `operator`, `access` and `scan_check` domains, need a new version. Version 2 added two `operator` values and one `access` value; version 3 added three `operator` values.

`estimate_rows` and `actual_rows` already exist and are always null in versions 1 to 3 unless DB 46a or DB 46b fills them. DB 46a (JAM-1007) and DB 46b (JAM-1057) fill them without a new version (DB 46 decision 5).

How the planner picks each access is on [CrossDB CrossQL Reference, "Plans and EXPLAIN"](CrossDB-CrossQL-Reference#plans-and-explain).

## Example

Setup:

```
CREATE TABLE stock (item_id BIGINT NOT NULL, site TEXT NOT NULL, qty BIGINT NOT NULL, PRIMARY KEY (item_id, site));
CREATE TABLE item (id BIGINT PRIMARY KEY, sku TEXT NOT NULL, name TEXT);
CREATE INDEX item_sku ON item (sku);
```

`EXPLAIN SELECT i.name, s.qty FROM item i JOIN stock s ON s.item_id = i.id WHERE i.sku = $1` returns these rows (`exemption`, `estimate_rows` and `actual_rows` are null in every row and left out):

| node | parent | operator | object | access | index | seek_columns | predicate | scan_check |
| -- | -- | -- | -- | -- | -- | -- | -- | -- |
| 1 | | Project | | | | | | |
| 2 | 1 | Filter | | | | | `eq(item.sku, $1)` | |
| 3 | 2 | IndexNestedLoopJoin | | | | | `eq(stock.item_id, item.id)` | |
| 4 | 3 | Scan | item | index-seek | item_sku | sku | `eq(item.sku, $1)` | indexed |
| 5 | 3 | Scan | stock | index-seek | PRIMARY KEY | item_id | `eq(stock.item_id, item.id)` | indexed |

`item` is read through `item_sku` with the parameter's value, and each `item` row then looks up its `stock` rows through `stock`'s primary key. Under `SCAN POLICY FORBID` the query runs. Drop `item_sku`, and node 4 becomes a `full-scan` with `scan_check` `refused`, so the query fails with `CQ-PLAN-0001`.

## Columns

| # | Column | Type | Null | Holds |
| -- | -- | -- | -- | -- |
| 1 | `node` | `INT32` | never | The node's number, from 1 (see [Rows and their order](#rows-and-their-order)). |
| 2 | `parent` | `INT32` | at a root | The number of the node this node is an input of. |
| 3 | `operator` | `TEXT` | never | What the node does (see [Operators](#operators)). |
| 4 | `object` | `TEXT` | when the operator names no object | The table, graph, index or schema the operator names (see [Names](#names)). |
| 5 | `access` | `TEXT` | except on `Scan` and `ElementScan` | `full-scan`, `index-seek`, `index-range` or (since version 2) `index-scan` (see [Access](#access)). |
| 6 | `index` | `TEXT` | unless `access` is `index-seek`, `index-range` or `index-scan` | The index or key read: its name, or for an unnamed key `PRIMARY KEY` or `UNIQUE (a, b)` with the key's columns in key order (DB 46, decision 25). |
| 7 | `seek_columns` | `TEXT` | when `index` is null | The index columns the access uses, in index order, as column names joined by `, `. For `index-range`, the last column is the one with the range. For `index-scan`, every column of the index: the key order the rows are read in. |
| 8 | `predicate` | `TEXT` | when the node has none | On `Scan` and `ElementScan`: the conjuncts the index seek or range applies, joined by `and(…)` when there are several; null for `full-scan` and `index-scan`. On `Filter`: its `pred`. On `Join`, `IndexNestedLoopJoin` and `MergeJoin`: its `on` (DB 46 decision 29). Written as an IR expression (see [Predicates](#predicates)). |
| 9 | `scan_check` | `TEXT` | except on `Scan` and `ElementScan` | What `SCAN POLICY FORBID` does with this access, whatever the session's policy is: `indexed`, `not-checked`, `exempt` or `refused` (see [Scan check](#scan-check)). |
| 10 | `exemption` | `TEXT` | unless `scan_check` is `exempt` | The exempt query path that allows the full scan, and its reason: `by_name: the reason text`. |
| 11 | `estimate_rows` | `INT64` | always, in versions 1 and 2 | Reserved for DB 46a: the planner's estimate of the rows the node returns. |
| 12 | `actual_rows` | `INT64` | always, in versions 1 and 2 | Reserved for DB 46b: the rows the node returned when `EXPLAIN ANALYZE` ran the statement. |

## Rows and their order

The rows are a **tree**: `node` and `parent` link each row to the node it feeds, so a console can draw the plan (DB 46 decisions 9 and 30). The admin console's plan visualizer (DB 138, planned) draws this feed.

- Rows are numbered in **depth-first pre-order** from the statement's root: the root is node 1 with a null `parent`, and each node's inputs follow it in input order, each with its whole subtree before the next input. Reading the rows top to bottom, indenting each row one level below its parent, draws the tree.
- A statement with several result relations (`TEE`, `FORK`) has several roots. They are numbered one after the other, in result order, and each has a null `parent`.
- A node the IR shares (a `WITH` query referenced twice, DB 37 decision 4) appears once **under each parent** (DB 46 decision 32), each copy with its own number. Each copy is planned with the predicates that reach it there, so two copies can read the same table differently. A plan of more than 1,000,000 nodes is refused with `CQ-PLAN-0002`, so nested sharing can't make a plan grow without bound.
- A `MergeJoin`'s inputs, like a `Join`'s, are listed in IR input order: left, then right.
- An `IndexNestedLoopJoin`'s inputs are listed in IR input order. The input whose `Scan` or `ElementScan` seeks on the other input's columns is the inner side, the one looked up for each row of the other.
- A chain of three or more inner and cross joins, or a cross join whose inputs a `WHERE` equality links, is planned as a whole (DB 42 decision 26), so its rows follow the planner's order, not the IR's. The chain becomes one join row fewer than it has inputs, as in the IR, but each `Join` or `IndexNestedLoopJoin` row joins the joins so far (its first input) to the next input the planner chose (its second): one an equality links to those already joined, one it can look up through an index first; only when none is linked, the next in written order (a cross product). The first input is one read through an index, or failing that one a conjunct restricts, or failing that the first. Each row's `predicate` holds the conjuncts applied at that join: the chain's `ON` conjuncts and the `WHERE` conjuncts whose columns its two inputs first provide. The `Filter` above the chain stays and still applies its own.
- An `ElementScan` row's parent is the graph node that reads it: a `Match` (versions 1 and 2), or since version 3 a `NodeScan`, `Expand` or `PathSearch` (see [Operators](#operators)). Its `ElementScan` rows come after its input subtree, in the order the planner reads the elements.

## Operators

Every node of the statement's logical IR is one row, named as on [CrossDB IR Text Format, "Operator catalogue"](CrossDB-IR-Text-Format#operator-catalogue): `Scan`, `Filter`, `Project`, `Join`, `Aggregate`, `Match`, `Insert`, `CreateTable`, `Session` and the rest. Four names are physical, added by the planner (DB 46 decision 26; DB 42 decision 16):

| Operator | Since | Replaces or adds | Meaning |
| -- | -- | -- | -- |
| `IndexNestedLoopJoin` | 1 | replaces a `Join` row | For each row of the outer input, the inner input's table is read through an index seek on the join's columns. |
| `ElementScan` | 1 | added under a `Match` | One read of one element table of the graph: a node or edge table. A pattern element whose label matches several element tables has one row per table; an edge searched in both directions has one row per endpoint. |
| `MergeJoin` | 2 | replaces a `Join` row | Both inputs arrive ordered on the join's equality columns, in the same direction, NULL placement and collation, and the join reads them side by side. The rest of the condition is tested on each pair. |
| `SortedAggregate` | 2 | replaces an `Aggregate` row | The input arrives ordered on the grouping columns (in some order of them), so each group's rows are next to each other and the aggregation keeps one group at a time. |

Version 3 adds the three IR graph operators that lowering emits for CrossQL's graph steps since JAM-1057 (decision 25az): `NodeScan` (`MATCH`), `Expand` (`FOLLOW`) and `PathSearch` (`REACH`). They are logical IR nodes, one row each, and each has `ElementScan` rows under it for the element tables it reads (decision 25bs):

| Operator | Its `ElementScan` rows, in this order |
| -- | -- |
| `NodeScan` | One per node table whose labels match the step's label expression. |
| `Expand` | One per edge table whose labels match, then, when the step binds a new node (its `TO` names no input column), one per node table that edge table's far endpoint references and whose labels match the target's. An edge searched in both directions (`EITHER`) has one row per endpoint. |
| `PathSearch` | The same as an `Expand` of its repeat unit: for an edge unit, its edge tables and their far node tables; for a unit of `FOLLOW` hops, each hop's in turn. |

The query states where a path starts, so the planner reads each step from the node the query gives it; unlike a version 1 or 2 `Match`, a graph step is never read backwards.

A `Join` or `Aggregate` row that stays as it is runs as a hash join or hash aggregation.

A statement that reads no table, such as `CREATE TABLE`, `START TRANSACTION` or `SET SESSION`, still has rows: one per IR node, with `access` null (DB 46 decision 31).

## Names

- A **table**, graph, index or schema name is printed as its name parts joined by `.`, each part as stored, with no quotes: `messaging.topics`.
- `object` holds:
  - the table, for `Scan`, `ElementScan`, `Insert`, `Update`, `Delete` and `Merge`;
  - the graph, for `Match`, `GraphChange` and (since version 3) `NodeScan`, `Expand` and `PathSearch`;
  - the created, altered or dropped object, for schema statements;
  - null otherwise, including `Values`, `WorkTable` and table functions, which name no stored table.
- An **index column name** in `seek_columns` is the column's name as stored.

## Access

| Value | Meaning |
| -- | -- |
| `full-scan` | Every row of the table is read. |
| `index-seek` | The rows are found through an index or key: each column in `seek_columns` is equal to a value known before the read. |
| `index-range` | As `index-seek` for every column but the last; the last column is bounded by `lt`, `le`, `gt`, `ge` or `between`. |
| `index-scan` | Since version 2. Every row of the table is read, through an index or key, in its key order (DB 42 decision 17). The planner reads a table this way, instead of a `full-scan`, only so a `MergeJoin` or `SortedAggregate` above gets its rows in order. It is still a read of the whole table. |

## Scan check

What `SCAN POLICY FORBID` does with the access. The value doesn't depend on the session's policy, so a test or tool sees the outcome under either policy (DB 46 decision 28).

| Value | When |
| -- | -- |
| `indexed` | The access is `index-seek` or `index-range`. |
| `not-checked` | A `full-scan` or `index-scan` of a table FORBID doesn't cover: a temporary table (DB 46 decision 14). |
| `exempt` | A `full-scan` or `index-scan` of a permanent table that an exempt query path allows; `exemption` names the path. |
| `refused` | A `full-scan` or `index-scan` of a permanent table with no exemption. Under FORBID, running the statement fails with `CQ-PLAN-0001`. `EXPLAIN` still returns the plan. |

An `index-scan` reads the whole table, so FORBID treats it as it treats a `full-scan`: reading a table in key order doesn't make reading all of it allowed.

## Predicates

A predicate is written in the expression syntax of [CrossDB IR Text Format, "Expressions"](CrossDB-IR-Text-Format#expressions), with one difference: a column is printed by name (DB 46 decision 33).

- A stored column (an IR column with a `base`) prints as its table's name and its column's name: `stock.item_id`, `messaging.topics.name`. A self-join prints the same name for both sides.
- Any other column prints as `#n`, with the number the statement's canonical IR text gives it.
- Parameters print as `$1` or `$name`, and constants as `lit(TYPE, value)`, as in the IR text.

## Text form

The golden files, the demo and the tests write the rows in PostgreSQL's **COPY text format** ([PostgreSQL, COPY, "Text Format"](https://www.postgresql.org/docs/current/sql-copy.html#id-1.9.3.55.9.2)), restricted as follows (DB 46 decision 27):

- The first line is a header: the twelve column names in column order, separated by one tab character.
- Then one line per row, in row order: the twelve fields in column order, separated by one tab character.
- A null field is `\N`.
- Inside a field, a backslash is written `\\`, a tab `\t`, a line feed `\n` and a carriage return `\r`. No other escape is written or read.
- An `INT32` or `INT64` is written in decimal, with `-` for a negative number and no leading zeros.
- The bytes are UTF-8 with no byte-order mark, and every line ends with one LF.

## Golden files

Each file is the plan of one statement over one schema (DB 46 decision 21). The extension is `.cxplan`, and the files sit directly in the golden directory.

```
crossdb-plan 3
-- setup
<a CrossQL script: the CREATE statements the statement needs>
-- statement
<one EXPLAIN statement>
-- rows
<the rows in text form, header first>
```

- The first line is exactly `crossdb-plan N` for a file in `vN/`.
- The marker lines are exactly `-- setup`, `-- statement` and `-- rows`, in that order, each once.
- The setup is bound into an empty catalog, statement by statement. The statement is bound, lowered and planned, and the rows it gives must equal the `-- rows` section byte for byte.
- The version 1 and 2 files are frozen with SQL statements, which CrossQL no longer parses (JAM-1057 decision 24). Their rows are still read and checked, and crossdb-opt's golden test plans a pipe CrossQL twin of each statement, kept in the test, which must give the file's rows; a twin that plans differently is listed in the test with the reason (decision 25br).
- A version 1 file's rows hold only version 1's values: no `MergeJoin`, `SortedAggregate` or `index-scan`. A version 1 or 2 file's rows hold no `NodeScan`, `Expand` or `PathSearch`.
- The bytes follow the text form's rules.

## Robustness (rule 19)

The text form is written by CrossDB and read only by tests and tools. The reader rejects, with a line and column, any file that breaks the rules above: a wrong header, a wrong field count, an unknown escape, a number that doesn't fit its type, or a value outside its column's domain. `crossdb-golden` reads every golden file's rows and checks that they write back to the same bytes. Its fuzz target lands in DB 46c (JAM-1058), deferred until the MVP ships; until then `crossdb/formats.txt` names it `pending:JAM-1058` for both versions.

## Version history

| Version | Since | Change |
| -- | -- | -- |
| 1 | DB 46 (JAM-773) | First version. |
| 2 | DB 42 (JAM-769) | The `operator` values `MergeJoin` and `SortedAggregate`, and the `access` value `index-scan` (decisions 16 and 17). The columns, their types and every version 1 value are unchanged. Version 1 files are still read. |
| 3 | JAM-1057 | The `operator` values `NodeScan`, `Expand` and `PathSearch`, each a parent of `ElementScan` rows (decision 25bs). The columns, their types and every version 2 value are unchanged. Version 1 and 2 files are still read. |

## Version 2

Version 2 adds three values and changes nothing else, so a version 1 reader fails on a version 2 plan only where one of the three appears. Epoch 1 writes version 2 (DB 42 decision 16): before CrossDB's first release no binary of epoch 1 has shipped, so no older binary must still read what epoch 1 writes, as for the WAL's version 2 (DB 17 decision 19). The version 1 golden files stay in `v1/` and are still read: their headers and markers are checked, their rows read and write back to the same bytes, and crossdb-opt's golden test still plans each statement and compares its rows, which version 2 gives unchanged.

## Version 3

Version 3 adds three `operator` values and changes nothing else, so a version 2 reader fails on a version 3 plan only where one of them appears. Epoch 1 writes version 3 (decision 25bs), for the reason version 2 gives: no binary of epoch 1 has shipped. Plans of the old GQL-shaped `Match` node are still read in version 1 and 2 files, but lowering no longer emits `Match`, so no new plan has a `Match` row.
