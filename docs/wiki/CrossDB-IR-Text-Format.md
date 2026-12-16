# CrossDB IR Text Format

_Last updated: 2026-12-14, during JAM-1057 (DB 46b and DB 167a)._

`crossdb-ir-text/2` is the text form of CrossDB's **unified logical IR** (intermediate representation), the one tree every CrossQL statement lowers into before the optimizer and executor see it. The format is our own, UTF-8 text, and **test-only**: the engine never stores or sends it. Lowering tests, the optimizer's tests (DB 38–40), the plan API's tests (DB 46) and the demo compare IR as this text. `crossdb-ir`'s `text` module (`crossdb/crates/crossdb-ir/src/text/`) reads and writes it.

Rule 14 applies (DB 37 decision 3). This page was written before any code read or wrote the format, and revised while the reader and writer were built (DB 37 decision 24). It is registered in `crossdb/formats.txt` as `crossdb-ir-text 1` and `crossdb-ir-text 2`, with golden directories at `crossdb/crates/crossdb-ir/golden/crossdb-ir-text/v1/` and `…/v2/`. Committed golden files are frozen, so every later version must read them. Adding an operator, a field value or a function keeps old files valid and stays in the current version; changing how an existing construct is printed needs a new version. Version 2 (DB 41, JAM-768, decisions 50 to 54) changed how window frames and `MatchRecognize` are printed; the writer prints version 2 only, and the reader reads both ([Reading version 1](#reading-version-1)).

The line layout follows LLVM IR's numbered values ([LLVM Language Reference, "Identifiers"](https://llvm.org/docs/LangRef.html#identifiers): unnamed values are `%` followed by a number); the operators, fields and properties are our own (DB 37 decision 11).

The IR's design (an arena DAG, column ids, eager properties) is on [CrossDB Architecture, "The logical IR"](CrossDB-Architecture#the-logical-ir-db-37).

## Example

```
crossdb-ir-text 2
param $1 TEXT not-null
col #1 "id" UUID not-null base pim.product.id
col #2 "sku" TEXT not-null collate "und" base pim.product.sku
col #3 "name" TEXT not-null collate "und" base pim.product.name
%1 = Scan table(pim.product) cols(#1, #2, #3) keys((#1), (#2))
  {keys: (#1) (#2); card: 0..inf; nonnull: #1, #2, #3; prov: #1 pim.product, #2 pim.product, #3 pim.product}
%2 = Filter %1 pred(eq(#2, $1))
  {keys: (); card: 0..1; nonnull: #1, #2, #3; prov: #1 pim.product, #2 pim.product, #3 pim.product}
%3 = Project %2 out(#1, #3)
  {keys: (); card: 0..1; nonnull: #1, #3; prov: #1 pim.product, #3 pim.product}
return %3
```

The filter makes `#2` constant, and `#2` is a key, so the empty key `()` holds: the result has at most one row.

## Files

- The extension is `.cxir`. Files sit directly in their golden directory.
- The bytes are UTF-8 with no byte-order mark. Lines end with LF only; a CR byte is an error. The last line ends with LF.
- The first line is exactly `crossdb-ir-text 2`, or `crossdb-ir-text 1` in a version 1 file.
- Then, in this order: `param` lines, `col` lines, node lines (each optionally followed by its property line), and one `return` line.
- Comment lines (`#` alone, or `#`, a space and text) and blank lines may appear between lines in hand-written inputs. The writer never prints them, so golden files have none.
- A file holds the IR of **one statement**.
- Tokens on a line are separated by exactly one space, with no space at the start or end of a line, except the two leading spaces of a property line.

## Canonical form and numbering

The writer's output is canonical, and `write(read(file)) == file` for every golden file.

- **Nodes** are numbered `%1`, `%2`, … in post-order: a depth-first walk from the `return` list, left to right, visiting each node's inputs in order before the node itself. A node reached a second time (a shared subplan, DB 37 decision 4) keeps its first number and is not printed again.
- **Columns** are numbered `#1`, `#2`, … in the order their defining nodes are printed, and within a node in the order the node's fields name them. Each column is defined by exactly one node: a `Scan` defines its table's columns; a `Project` its computed columns; and so on (the "Outputs" column of the [catalogue](#operator-catalogue)).
- **Parameters** keep their markers: `$1`, `$2`, … for positional ones, `$name` for named ones. `param` lines are sorted: numbered ones by number, then named ones by name (compared as strings of Unicode scalar values).

Because numbering depends only on the shape of the IR, a pipe query and the SQL query it is equivalent to print the same bytes (DB 37 decision 21). With `--no-names`, the writer prints every column name as `""`, so aliases don't count.

The reader accepts any numbering and any field spelling the grammar allows; `read_canonical` also requires the file to be exactly what the writer prints (golden files always are).

## Params

`param $<marker> <type> <nullability>`. `<marker>` is a number with no leading zero, or a name printed as the [names](#columns) rule says: plain when it is a lowercase letter or `_` followed by lowercase letters, digits and `_`, otherwise in double quotes (`$"Customer"`, `$"order id"`) (DB 37 decision 39). Names are exact: `$Customer` and `$customer` are different parameters. `<nullability>` is `null` or `not-null`. The type is the parameter's resolved type (DB 36 decision 26).

## Columns

`col #<n> "<name>" <type> <nullability> [collate "<collation>"] [base <table>.<column>]`

- `<name>` is the display name, in double quotes, with `""` for a quote. It may be empty.
- `<type>` is DB 23's canonical type name as `crossdb-types` prints it ([Types and conversions](CrossDB-CrossQL-Reference#types-and-conversions)), for example `INT64`, `DECIMAL(10, 2)` or `TIMESTAMP WITH TIME ZONE`.
- `collate` gives a text column's collation, as DB 36 derived it (its decision 9).
- `base` names the base table and stored column the column reads (DB 37 decision 14). A table's row id is the pseudo-column `rowid`, for example `base pim.product.rowid`.
- **Names** (tables, columns, graphs, labels, functions) are printed plain when they are a lowercase ASCII letter or `_` followed by lowercase letters, digits and `_`; otherwise in double quotes with `""` for a quote. Qualified names join their parts with `.`.

Every declared column must be defined by a node, and every node must be reachable from the `return` line.

## Nodes

`%<n> = <Operator> <inputs> <fields>`

- `<inputs>` are zero or more `%<n>` references, in the operator's input order. Each names a node defined above.
- `<fields>` are `name(value)` groups and bare flag words, in the order the [operator catalogue](#operator-catalogue) lists them. An absent optional field is not printed.
- A list value is items separated by `, `. An empty list is printed `()`, for example `group()`.

### Property line

The line after a node may give its properties, starting with two spaces and `{`:

```
  {keys: <keys>; fds: <fds>; order: <ordering>; card: <min>..<max>; nonnull: <cols>; prov: <provenance>; rowids: <tables>; outer: <cols>}
```

- `keys`: the node's minimal keys, each `(#a, #b)`, separated by spaces, sorted. `()` is the empty key: at most one row.
- `fds`: functional dependencies not implied by a key, each `(#a, …) -> (#b, …)`, one per left side, separated by `, `.
- `order`: the output order the node guarantees, `#a asc nulls-last, …`.
- `card`: the proven row-count bounds (DB 37 decision 8). `<max>` is a number or `inf`.
- `nonnull`: the output columns proven never null at this node (DB 37 decision 25). A column's `col` line gives its nullability where a node defines it; above that, an outer join, a left `Apply`, a grouping set that leaves it out or `GapFill` can make it null, and a filter can prove it not null.
- `prov`: row-id provenance per output column (DB 37 decision 16): `#a <table>|<table>, …`, the tables separated by `|`. A column that comes from no base table is left out.
- `rowids`: the base tables whose row-id column is still an output, separated by `|`.
- `outer`: the columns the node's subtree uses that no node in it produces. They are correlated references that an enclosing `Apply` provides.

Every field except `card` is left out when empty. Inside each field, columns are sorted by their printed number.

Properties are derived, never stored facts: the reader derives every node's properties itself. If a property line is present and differs from what the reader derived, the read fails, naming the line and the derived value. The writer always prints the line, so golden files test property derivation too. Hand-written test inputs may leave property lines out. The derivation rules are in [CrossDB Architecture, "The logical IR"](CrossDB-Architecture#the-logical-ir-db-37).

## Return

`return %<a>, %<b>, …`: the statement's **root** nodes, at least one. A root that outputs columns returns its rows as a relation, in the order listed (several for `TEE` and `FORK`). A root with no output columns (DDL, data change without `RETURNING`, `FINISH`) returns nothing. `FINISH` lowers to `Project %n out()`.

## Expressions

Scalar expressions are written in one prefix form, so each has exactly one spelling:

| Form | Example |
| -- | -- |
| Column | `#3` |
| Parameter | `$1`, `$customer` |
| Literal | `lit(INT32, 42)`, `lit(TEXT, 'O''Brien')`, `lit(DATE, '2026-12-11')` |
| Typed null | `null(INT64)` |
| Predicate | `<name>(<args>)`, for example `and(eq(#2, $1), gt(#4, lit(INT32, 0)))` |
| Other call | `<name><<type>>(<args>)`, for example `add<INT64>(#1, #2)`, `fn.upper<TEXT>(#3)` |
| Current element | `@`, inside a path filter |
| Version 1 text | `legacy('…')`, only in `MatchRecognize`, read from a version 1 file ([Reading version 1](#reading-version-1)) |

- **A literal's value** is written as DB 23 writes a value inside a composite (`crossdb_types::value::element_text`): numbers and booleans bare, every other scalar in single quotes. CrossQL's typed literals (`DATE '…'`, `TIMESTAMP '…'`) and `INTERVAL` literals are literals here too, of their type.
- **Predicates** return `BOOLEAN` and carry no type. **Every other call** carries its result type in angle brackets. The type comes from the binder, so the IR never re-implements its typing rules.
- **Arguments** are expressions, followed in some functions by **modifiers**, in the fixed order the tables below give:
  - a **word**, lowercase, written bare: `extract<INT32>(year, #3)`, `is_json(#2, object, unique)`;
  - a **name** in single quotes, which is not a value: a field, a property, a record field or a `PASSING` name, `member<TEXT>(#4, 'zip')`;
  - a **type**: `is_typed(#3, INT64)`;
  - an **option group**, `word(…)`, holding words and expressions: `on_empty(default, lit(INT64, 0))`, `passing('a', #3)`.
- `case<T>(c1, v1, c2, v2, …[, else])` is a searched CASE: conditions are `BOOLEAN`, values are `T`, and an odd final argument is the `ELSE`. A simple CASE lowers to `eq` conditions.
- **Negation** is `not(…)` around the positive form: `NOT LIKE` is `not(like(…))`, `IS NOT TRUE` is `not(is_true(…))`. `IS NOT NULL` and `IS NOT DISTINCT FROM` have their own predicates.
- **Special forms:** `cast(<expr>, <type>)`; `collate(<expr>, "<collation>")`.
- Every implicit conversion is an explicit `cast` (DB 37 decision 6).
- Subqueries never appear inside expressions. They lower to `Apply` (DB 37 decision 9), whose output column the expression then names.
- Expressions nest at most 256 deep; a deeper statement is `CQ-LOWER-0002` when lowered, and a read error here.

### Predicates

| Function | Arguments |
| -- | -- |
| `and`, `or` | two or more `BOOLEAN` |
| `xor` | two `BOOLEAN` |
| `not`, `is_true`, `is_false`, `is_unknown` | one `BOOLEAN` |
| `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `is_distinct`, `is_not_distinct` | two of one type |
| `is_null`, `is_not_null` | one |
| `between`, `between_symmetric` | three of one type: value, low, high |
| `in_list` | a value, then one or more of its type |
| `like`, `similar` | text, pattern, then an optional escape |
| `like_regex` | text, pattern, then optional flags |
| `overlaps` | two `ROW`s of two values each |
| `is_descendant`, `is_ancestor` | two `HIERARCHY` |
| `is_json` | text or a document; a word `value`, `object`, `array` or `scalar`; then the word `unique` for `WITH UNIQUE KEYS` |
| `is_labeled` | a node or edge; the label expression as a name (`'Customer|Supplier'`) |
| `is_directed` | an edge |
| `is_typed` | a value; a type |
| `is_source_of`, `is_destination_of` | a node, an edge |
| `has` | a document; a [path](#paths) |
| `json_exists` | a JSON context; a path expression; then the modifiers `format_json`, `passing(…)` and `on_error(error|true|false|unknown)`. Read and written; the executor refuses to run it (`CQ-EXEC-0003`, JAM-1057 decision 25by), and CrossQL no longer lowers to it |

### Other calls

| Function | Arguments |
| -- | -- |
| `add`, `sub`, `mul`, `div`, `mod` | two |
| `neg` | one |
| `concat` | two |
| `coalesce` | two or more, of the result type |
| `nullif` | two, of the result type |
| `level` | one `HIERARCHY` |
| `case` | see above |
| `member` | a document, record, row or graph element; a name |
| `element` | the graph's name; the element table's name; its key columns' values, in key order. The `NODE` or `EDGE` that row is (JAM-1057, decision 25bn): graph writes return it |
| `element_key` | a node or edge; an element table's name; one of its key columns' names. That key column's value, null when the element is from another table (decision 25bn): graph writes find the row behind an element, and fill an edge's endpoint columns, with it |
| `subscript` | an array, multiset or document; an index |
| `at_time_zone` | a time or timestamp; a zone |
| `at_local` | a time or timestamp |
| `extract` | a word (`year`, `month`, `day`, `hour`, `minute`, `second`, `timezone_hour`, `timezone_minute`); a datetime or interval |
| `substring` | text, start, then an optional length |
| `trim` | a word `both`, `leading` or `trailing`; text; then optional characters |
| `overlay` | text, the text placed, start, then an optional length |
| `current_date`, `current_time`, `current_timestamp`, `local_time`, `local_timestamp` | none |
| `row`, `array`, `list`, `path` | zero or more |
| `record` | pairs of a name and a value |
| `navigate` | a document; a [path](#paths) |
| `format_json` | text: CrossQL's `FORMAT JSON` on a value |
| `json_value` | a JSON context; a path expression; then the modifiers `format_json`, `passing(…)`, `on_empty(…)`, `on_error(…)`, each from `error`, `null`, `default` followed by an expression. Read and written; the executor refuses to run it (`CQ-EXEC-0003`, JAM-1057 decision 25by), and CrossQL no longer lowers to it |
| `json_query` | a JSON context; a path expression; then the modifiers `format_json`, `passing(…)`, `wrapper(without|conditional|unconditional)`, `quotes(keep|omit)`, `on_empty(…)`, `on_error(…)`, each from `error`, `null`, `empty_array`, `empty_object`. Read and written; the executor refuses to run it (`CQ-EXEC-0003`, JAM-1057 decision 25by), and CrossQL no longer lowers to it |
| `json_object` | pairs of a key and a value; then a word `null_on_null` or `absent_on_null`, then the word `unique` |
| `json_array` | zero or more values; then a word `null_on_null` or `absent_on_null` |
| `json_serialize`, `json_scalar` | one |
| `json_parse` | text, then the word `unique` |
| `default` | none: a column's default in `Insert`, `Update` and `Merge`. It may also be a whole cell of a `Values` node whose rows reach an `Insert` or `Merge` only through `Project`s that pass the column or cast it: that row then doesn't give the column, and its default or identity value fills it (JAM-1057 decision 25da). The executor reads the cells of every `Values` node that reaches an `Insert` or `Merge` this way straight from the IR, so this doesn't depend on row order. Reading them this way also lets a refused row or cell point at its text (decision 25dc). A `default` anywhere else fails when it runs |
| `doc_set` | a document; one or more member names; the new value. The document with the member at that path replaced, or added: `UPDATE t SET doc.a.b = v` (DB 37 decision 52) |
| `fn.<name>` | a built-in function of `grammar/functions-1.txt` (DB 36 decision 11) |

### Row-pattern functions

These appear only in `MatchRecognize`'s `measures` and `define` (DB 41 decisions 51 and 54). They follow row pattern recognition (ISO/IEC 9075-2), as Oracle documents [`MATCH_RECOGNIZE`](https://docs.oracle.com/en/database/oracle/oracle-database/23/dwhsg/sql-pattern-matching-data-warehouses.html), the source the CrossQL Reference names for these functions. A plain column `#c` is the column at the current row: in `define` the row being classified, in `measures` the last row of the match so far.

| Function | Arguments | Value |
| -- | -- | -- |
| `pattern_col<T>` | a pattern variable or subset name; a column | the column at the last row mapped to that variable so far (CrossQL's `d.qty`); null when no row is mapped to it yet |
| `prev<T>`, `next<T>` | a value; an optional `INT64` offset, 1 when absent | the value at the row that many rows before (`prev`) or after (`next`) the row the value refers to, in the partition's order; null outside the partition |
| `first<T>`, `last<T>` | a value | the value at the first or last row mapped to the value's variable (every row of the match for a plain column) |
| `classifier<TEXT>` | none | the variable the current row is mapped to |
| `match_number<INT64>` | none | the match's number in its partition, from 1 |
| `pattern_agg<T>` | the aggregate's name as a word (`count`, `sum`, `avg`, `min`, `max`, …); then `var('v')`, the variable it runs over; then the aggregate's arguments | the aggregate over the rows mapped to `v` so far, or over every row of the match so far without `var`. `COUNT(e.*)` is `pattern_agg<INT64>(count, var('e'))`, `COUNT(*)` is `pattern_agg<INT64>(count)`, `SUM(d.qty)` is `pattern_agg<INT64>(sum, var('d'), #3)` |

`passing('<name>', e)` repeats once per `PASSING` item. The aggregates `json_objectagg` (key, value, then `null_on_null` or `absent_on_null`, then `unique`) and `json_arrayagg` (a value, then `null_on_null` or `absent_on_null`) appear only in `Aggregate`'s `aggs`, with any `ORDER BY` as their `order(…)`.

### Paths

`navigate<T>(d, lax|strict, <path>)` and `has(d, lax|strict, <path>)` follow CrossQL's document path (CrossDB CrossQL Reference, `NAVIGATE`). `<path>` is a run of steps with no spaces between them:

| Step | Meaning |
| -- | -- |
| `.name` | a member (a name, plain or in double quotes) |
| `.*` | every member |
| `[*]` | every element |
| `[e, e to e, …]` | the elements at these indexes and ranges (`INT64` expressions) |
| `[* where p]`, `[e, … where p]` | those elements for which `p` holds; inside `p`, `@` is the element, and a bare name in CrossQL is `member<T>(@, 'name')` here |

Example: `navigate<TEXT>(#2, lax, .shipping[lit(INT64, 0)].zip)`. A path with no `AS` type is `DOCUMENT`. `@` has type `DOCUMENT`.

## Operator catalogue

Fields are listed in printed order. `?` marks an optional field; a bare word is a flag, printed only when set; `a|b` is a flag that is always one of its words. **Defines** means the node defines those columns; **passes** means it outputs its input's columns.

Lists of CrossQL text (`'…', '…'`) keep clauses the grammar already specifies, such as a column definition, exactly as CrossQL writes them.

### Relational

| Operator | Inputs | Fields | Outputs |
| -- | -- | -- | -- |
| `Scan` | 0 | `table(t)`, `cols(#a, …)`, `rowid(#r)?`, `keys((#a, …), …)?`, `fds((#a, …) -> (#b, …), …)?` | defines `cols`, then `rowid`. `keys` and `fds` are the table's candidate keys and declared dependencies from the catalog (rule 5); the row id is always a key |
| `Values` | 0 | `cols(…)`, `rows((e, …), …)` | defines `cols` |
| `Filter` | 1 | `pred(e)` | passes |
| `Project` | 1 | `out(#a, #b := e, …)` | the listed columns, in order; defines each `#b := e` |
| `Join` | 2 | `kind(inner|left|right|full|cross|semi|anti)`, `on(e)?` (none for `cross`, required otherwise) | both inputs' columns; `semi` and `anti`: the left's |
| `Apply` | 2 (outer, inner) | `kind(inner|left|semi|anti|scalar|mark)`, `params(#a, …)`, `on(e)?` (exactly for `mark`), `out(#s)?` (exactly for `scalar` and `mark`) | outer, then inner (`inner`, `left`); outer (`semi`, `anti`); outer, then `#s` (`scalar`: the subquery's one value, with a max-one-row check; `mark`: a `BOOLEAN` mark, see below). `params` are exactly the outer columns the inner side uses |
| `Aggregate` | 1 | `group(#a, …)`, `sets((#a, …), …)?`, `grouping(#g)?`, `aggs(#x := f(args) [distinct] [filter(e)] [order(…)], …)` | `group`, `grouping`, then `aggs` |
| `Window` | 1 | `funcs(#x := f(args) over(partition(#a, …) order(…) [frame(…)]), …)` | passes; defines `funcs`. See [Frames](#frames) |
| `Sort` | 1 | `keys(#a asc|desc nulls-first|nulls-last, …)` | passes |
| `Limit` | 1 | `count(e)?`, `offset(e)?`, `ties` | passes |
| `Distinct` | 1 | `on(#a, …)?` | passes |
| `SetOp` | 2 or more | `kind(union|intersect|except)`, `all|distinct`, `map((#a, #b, …) -> #c, …)` | the `map` targets: one source column per input |
| `RecursiveUnion` | 2 (anchor, step) | `all|distinct`, `work(#w, …)`, `map(…)`, `search(depth|breadth, by(#a, …), set(#s))?`, `cycle(by(#a, …), set(#c), mark(v, d)?, using(#p))?` | the `map` targets, then `#s`, then `#c` and `#p`. `work` names the columns of the `WorkTable` inside the step. `search` orders the rows depth or breadth first by `by` and numbers them in `#s` (`INT64`). `cycle` sets `#c` to `v` on a row whose `by` values are already on its path, else `d` (`TRUE` and `FALSE`, `BOOLEAN`, without `mark`), and `#p` (an `ARRAY` of `ROW`s) to that path; `by` names `map` targets (DB 37 decision 50) |
| `WorkTable` | 0 | `cols(…)` | defines `cols`: the rows of the previous recursive step |
| `Sample` | 1 | `method(bernoulli|system)`, `percent(e)`, `seed(e)?` | passes |
| `Pivot` | 1 | `group(#a, …)`, `for(#p)`, `cells((e, #x := f(args) …), …)` | `group`, then each cell's column |
| `Unpivot` | 1 | `groups((#a, …) e, …)`, `values(#v, …)`, `name(#n)`, `include-nulls` | the input's other columns, then `name`, then `values`. Each input row gives one row per group, in order: the group's label `e` in `name` and its columns in `values`. Every group has as many columns as `values`, and every label has `name`'s type. Without `include-nulls`, a row whose `values` are all null is dropped (DB 37 decision 42) |
| `MatchRecognize` | 1 | `partition(…)`, `order(…)`, `measures(#x := e, …)`, `rows(one|all|all-show-empty|all-omit-empty|all-with-unmatched)`, `skip('…')`, `mode(initial|seek)?`, `pattern(…)`, `subsets(u := (a, …), …)?`, `define(v := e, …)` | `partition` (one row per match) or the input (every other `rows`), then `measures`. `all` is `ALL ROWS PER MATCH`, the default `SHOW EMPTY MATCHES` spelled as written; `all-with-unmatched` also keeps the rows no match covers, with null measures (DB 37 decision 45). Only `skip('PAST LAST ROW')` keeps every input row in at most one match, so only then does a node with every row keep its input's keys |
| `Assert` | 1 | `cond(e)`, `payload(e, …)?` | passes |
| `Choose` | 2 or more | `when(e, …)`, `map(…)` | the `map` targets. One condition per input, or one fewer (the last input is the else). Lowers the pipe `IF` |

`MatchRecognize`'s `measures` and `define` are expressions with the [row-pattern functions](#row-pattern-functions); each `define` condition is a predicate. `skip` keeps CrossQL's words (`'PAST LAST ROW'`, `'TO NEXT ROW'`, `'TO FIRST v'`, `'TO LAST v'`, `'TO v'`). `pattern(…)` is printed in canonical row-pattern syntax, unquoted:

- alternatives are joined by ` | ` and the items of a sequence by one space; a group is `(…)`, the empty pattern `()`, `PERMUTE(a, b, …)` and an exclusion `{- … -}`; `^` and `$` are the partition's start and end;
- a variable is printed as the [names](#columns) rule says;
- a quantifier follows its item with no space: `*`, `+`, `?`, `{n}`, `{n,}`, `{,m}` or `{n,m}`, with `{0,}` printed `*`, `{1,}` `+`, `{0,1}` `?` and `{0,m}` `{,m}`; a reluctant quantifier adds `?`;
- brackets are printed only where the structure needs them: around an alternation inside a sequence or under a quantifier, and around a sequence under a quantifier.

Example: `pattern(a (d | f)+? $)`.

#### Frames

A window's frame (DB 41 decisions 50 and 54) is `frame(<unit>, <start>, <end>)` or `frame(<unit>, <start>, <end>, exclude(<what>))`:

- `<unit>` is `rows`, `range` or `groups`;
- each bound is `unbounded-preceding`, `preceding(e)`, `current-row`, `following(e)` or `unbounded-following`, where `e` is the offset expression as the binder typed it;
- a CrossQL frame with one bound has `current-row` as its end, as ISO SQL says;
- `<what>` is `current-row`, `group` or `ties`; `EXCLUDE NO OTHERS`, the default, prints no `exclude`.

A window with no frame clause prints no `frame`. Example: `frame(rows, preceding(lit(INT64, 2)), current-row, exclude(ties))`.

A `mark` Apply (DB 37 decision 38) is HyPer's mark join ([Neumann, Leis and Kemper, "The Complete Story of Joins (in HyPer)", BTW 2017](https://www.btw2017.informatik.uni-stuttgart.de/slidesandpapers/F1-10-37/paper_web.pdf)): for each outer row, `#s` is `TRUE` if `on` is true for some inner row, else `NULL` if `on` is null for some inner row, else `FALSE` (also when the inner side is empty). `on` may use the outer and inner columns. It gives SQL's three-valued `EXISTS`, `IN`, `ANY` and `ALL` where they are values.

`TEE` and `FORK` lower to several roots that share their input. `DESCRIBE` lowers to `Values`, one row per column of its input (DB 37 decision 29). `WITH` lowers to a shared node, not an operator. `ASOF` reads lower to `AsOf` over a `Scan`.

### Graph

| Operator | Inputs | Fields | Outputs |
| -- | -- | -- | -- |
| `Match` | 0 or 1 | `graph(g)`, `pattern(<path pattern>, …)`, `keep(<prefix>)?`, `match-mode(repeatable-elements|different-edges)?`, `where(e)?`, `optional` | the input's columns, then each element and path variable the pattern defines, in pattern order |
| `NodeScan` | 0 or 1 | `graph(g)`, `node(#n)`, `labels(<labels>)?`, `where(e)?`, `optional` | the input's columns, then `node` |
| `Expand` | 1 | `graph(g)`, `from(#n)`, `edge(<labels>, out|in|any)`, `to(#m)`, `via(#e)?`, `edge-where(e)?`, `to-labels(<labels>)?`, `to-where(e)?`, `optional` | passes; defines `via`, and `to` unless the input has it |
| `PathSearch` | 1 | `graph(g)`, `from(#n)`, `edge(<labels>, out|in|any)` or `steps(<hop>, …)`, `hops(min..max)`, `mode(walk|trail|acyclic|simple)`, `select(<selection>)`, `to(#m)`, `path(#p)`, `to-labels(<labels>)?`, `where(e)?`, `each-edge(#e, e)` and `each-node(#v, e)` (each zero or more times), `optional` | passes; defines `to`, `path` |
| `WcojJoin` | 2 or more | `vars(#a, …)`, `order(#a, …)` | every input's columns, each once |

Lowering emits `NodeScan`, `Expand` and `PathSearch`, one per CrossQL graph step (JAM-1057, decision 25az): `MATCH` is a `NodeScan`, `FOLLOW` an `Expand` and `REACH` a `PathSearch`. Version 2 files written before that hold GQL-shaped `Match` nodes (DB 37 decision 15); the reader still reads them, and lowering no longer makes them.

- **`NodeScan`** reads the nodes of the graph whose labels match `labels` and for which `where` holds. With no input it starts a query (`MATCH ON g NODE n`); with an input it runs once for each input row, like an `Apply`, and `where` may use the input's columns. `optional` keeps an input row that finds no node, with `node` null.
- **`Expand`** takes one hop from the node in `from` along an edge whose labels match `edge`'s, in the direction given (`any` is CrossQL's `EITHER`), to the node `to`. `via` is the edge's column, present when the step names the edge (`AS e`). `edge-where` filters the edge, and `to-labels` and `to-where` the node reached. When `to` is a column the input already has (a cycle closed by following to a bound variable), the hop must reach that node, and no column is defined. `optional` keeps an input row with no such hop, with the new columns null.
- **`PathSearch`** searches paths from `from` that repeat a unit `min` to `max` times. The unit is one edge, `edge(<labels>, <direction>)`, or a sequence of hops, `steps(…)`, each `hop(edge(<labels>, <direction>), to(#x)[, via(#e)][, edge-where(e)][, to-labels(<labels>)][, to-where(e)])`. `min` and `max` are counts (a number at least 0, or a parameter), and `max` may be `inf`. `mode` is the repetition rule: `acyclic` is `NO REPEATED NODES`, `trail` is `NO REPEATED EDGES` and `walk` is `REPEATS ALLOWED`. `to-labels` and `where` filter the path's last node, and `each-edge` and `each-node` give the condition every edge or node on the path must meet; the search checks them as it goes, so a pruned path is never built. `to` is the last node and `path` the path (`PATH`, defined whether or not the step names it). `optional` keeps an input row with no path.
- A `<selection>` is `all` (`ALL PATHS`), `any` (`ANY PATH`), `any k` (`ANY k PATHS`), `shortest k` (`SHORTEST k PATHS`; `SHORTEST PATH` is `shortest lit(INT64, 1)`) or `all-shortest` (`ALL SHORTEST PATHS`). A count `k` is an `INT64` literal or a parameter, as in patterns.
- An `optional` step with an input pads a row that finds nothing with nulls, so every output column it defines is declared `null`; the reader refuses one declared `not-null`.
- The columns a `steps` hop or an `each-edge`/`each-node` condition defines are local to one repetition: the `PathSearch` defines them, but they are not among its outputs, and only its own conditions may use them (decision 25am).
- `<labels>` is a label expression, printed as the **Labels** rule below says. A single name prints as before (`"ROUTE"`), so version 2 files written before these fields read unchanged.

**Patterns** are structured (DB 37 decision 30), in GQL's own notation ([ISO/IEC 39075:2024](https://www.iso.org/standard/76120.html), "Graph pattern"), with each variable written as the column it defines and every filter an IR expression:

| Form | Text |
| -- | -- |
| Path pattern | `[#p = ][<prefix> ]<term>` |
| Prefix | `all`, `any`, `any k`, `all-shortest`, `any-shortest`, `shortest k`, `shortest k groups`, each optionally followed by a path mode `walk`, `trail`, `simple` or `acyclic`; or a path mode alone. A count `k` is an `INT64` literal or a parameter (DB 37 decision 35): `any lit(INT64, 2)`, `shortest $k groups` |
| Node | `(#v[ :<labels>][ where(e)])` |
| Edge | `-[#v[ :<labels>][ where(e)]]->`, with GQL's seven directions: `-[ ]->`, `<-[ ]-`, `~[ ]~`, `<-[ ]->`, `<~[ ]~`, `~[ ]~>`, `-[ ]-` |
| Concatenation | terms with nothing between them: `(#1)-[#2]->(#3)` |
| Union | `a | b`; multiset alternation `a |+| b` |
| Quantified | `<edge>{m,n}` or `<parenthesized>{m,n}`, with `n` a number or `inf`, as GQL allows; `*`, `+` and `?` are `{0,inf}`, `{1,inf}` and `{0,1}` |
| Parenthesized | `[#p = ](<prefix-mode> <term>[ where(e)])` |

- A count literal is at least 0. A parameter count is `INT64`, and a negative value is an error when the statement runs.
- Every element defines a column, named or not, so `Match` outputs one per element; inside a quantifier the column is a group variable, typed `NODE ARRAY` or `EDGE ARRAY` as DB 36 types it.
- **Labels** use GQL's label expressions: names, `%`, `!x`, `x&y`, `x|y`, and parentheses, printed with the fewest parentheses that keep the meaning (`!` binds tightest, then `&`, then `|`). CrossQL's words map onto them: `ANY LABEL` is `%`, `NOT` is `!`, `AND` is `&` and `OR` is `|`. The graph operators above use the same printing.
- A property map `{p: e}` lowers to `eq(member<T>(#v, 'p'), e)` in that element's `where`. An element's own `WHERE` stays on the element, since inside a quantifier it holds per iteration; the pattern's final `WHERE` is the `Match`'s `where`.
- An element with no variable in CrossQL still gets a column; one that repeats a variable of the same pattern or of the input refers to that column instead of defining one.

### Documents, hierarchies, search and time series

| Operator | Inputs | Fields | Outputs |
| -- | -- | -- | -- |
| `DocNavigate` | 1 | `src(#d)`, `lax|strict`, `path(<path>)`, `out(#x)` | passes; defines `out`, of the column's type ([paths](#paths)) |
| `JsonTable` | 0 | `ctx(e)`, `format-json`, `path(e)`, `passing('<name>' := e, …)?`, `cols(<column>, …)`, `on-error(error|empty)?` (`EMPTY ARRAY` is `empty`) | defines the columns. A context that reads another table's columns is correlated through `Apply` |
| `Unnest` | 1 | `src(e)`, `elem(#e)`, `ordinality(#o)?`, `outer` | passes; defines |
| `TreeDescendants`, `TreeAncestors` | 1 | `src(#h)`, `out(#d)`, `depth(#n)?`, `max(e)?`, `inclusive` | passes; defines |
| `TopKByScore` | 1 | `score(e)`, `k(e)`, `out(#s)` | passes; defines `out` |
| `AsOf` | 1 | `at(e)` | passes: the input as of that time |
| `TimeBucket` | 1 | `src(#t)`, `width(e)`, `origin(e)?`, `out(#b)` | passes; defines `out` |
| `GapFill` | 1 | `bucket(#b)`, `from(e)`, `to(e)`, `width(e)`, `partition(…)?`, `fill(#a locf|null, …)` | passes |

A `JsonTable` column is `#a ordinality`; or `#a path(e)?` followed by the flags and groups `exists`, `format-json`, `wrapper(without|conditional|unconditional)`, `quotes(keep|omit)`, `on-empty(…)`, `on-error(…)`; or `nested(path(e) cols(…))`. A regular column's type is its `col` line's. `on-empty(…)` and `on-error(…)` hold `error`, `null`, or `default, e` (an expression of the column's type); with `format-json` also `empty_array` or `empty_object`; and for an `exists` column, which takes only `on-error`, `error`, `true`, `false` or `unknown`. For example `#2 path(lit(TEXT, '$.sku')) on-empty(default, lit(TEXT, 'none')) on-error(error)`.

`navigate` and `has` stay expressions wherever CrossQL writes them; `DocNavigate` is the operator the optimizer extracts when one path is computed once and reused (DB 37 decision 23).

### Data change

| Operator | Inputs | Fields | Outputs |
| -- | -- | -- | -- |
| `Insert` | 1 (the rows) | `table(t)`, `map(#a -> column, …)`, `returning(…)?` | `returning` |
| `Update` | 1 (the rows, with their row ids) | `table(t)`, `rowid(#r)`, `set(column := e, …)`, `returning(…)?` | `returning` |
| `Delete` | 1 | `table(t)`, `rowid(#r)`, `returning(…)?` | `returning` |
| `Merge` | 2 (target, source) | `table(t)`, `rowid(#r)`, `on(e)`, `when(matched|not-matched [if(e)] then update(column := e, …)|delete|insert(column := e, …), …)`, `returning(…)?` | `returning` |
| `GraphChange` | 1 (the bindings) | `graph(g)`, `action(insert|set|remove|delete)`, `items(…)`, `detach` | passes; `insert` also defines the variables of the elements it creates |
| `Truncate` | 0 | `tables(t, …)` | none |
| `Export` | 1 | `path(e)`, `format(name)`, `compression(name)?`, `overwrite` | none |

`returning` is a `Project`-style list over the input's columns (a `Merge`'s input is the target's columns, then the source's). Each input column whose `base` is a column of the changed table reads the row as written: the new values for `Insert`, `Update` and `Merge` (DB 42 decision 20), the deleted row for `Delete` and a `Merge` delete. A `Merge`'s `when` clauses are in their written order; a matched pair takes the first `matched` clause whose `if` holds, an unmatched source row the first `not-matched` clause.

GQL's graph writes lower to `GraphChange` (DB 37 decision 28). Its `items` by action:

- `insert`: insert paths, `(#v :A&B {p := e, …})-[#e :R {…}]->(#w)`, with only the directions `-[ ]->`, `<-[ ]-` and `~[ ]~`. An element that names a column of the input refers to it; any other defines a column.
- `set`: `#v.p := e` (one property), `#v := {p := e, …}` (all properties), `#v :L` (a label).
- `remove`: `#v.p`, `#v :L`.
- `delete`: the expressions to delete; `detach` for `DETACH DELETE`.

### Schema, transactions and sessions

Every statement lowers into the IR (DB 37 decision 10).

| Operator | Inputs | Fields |
| -- | -- | -- |
| `CreateTable` | 0, or 1 for a pipe `CREATE TABLE` (its rows fill the table) | `table(t)`, `temporary`, `replace`, `if-not-exists`, `on-commit(preserve|delete)?`, `columns('…', …)`, `constraints('…', …)`, `model(key-value|wide-column)?` (DB 18; absent for a relational table), `max-versions(n)?` (DB 18, a wide-column table's `MAX_VERSIONS`, 1 to 4294967295) |
| `AlterTable` | 0 | `table(t)`, `actions('…', …)` |
| `DropTable`, `DropIndex`, `DropPropertyGraph`, `DropSchema` | 0 | `name(n)`, `if-exists`, `cascade|restrict` |
| `CreateIndex` | 0 | `name(n)`, `table(t)`, `keys('…', …)`, `unique`, `if-not-exists`, `include('…', …)?`, `where('…')?`, `inverted` (DB 18: `CREATE INVERTED INDEX`, whose one key is the document column). A key is its CrossQL text, so a path key part is `doc NAVIGATE lines[*].sku AS TEXT` (JAM-1057 decision 250; DB 18 wrote `doc PATH '$.lines[*].sku' AS TEXT`, which version 2 files may still hold and the reader still reads) |
| `CreatePropertyGraph` | 0 | `name(g)`, `if-not-exists`, `nodes('…', …)`, `edges('…', …)` |
| `AlterPropertyGraph` | 0 | `name(g)`, `actions('…', …)` (DB 37 decision 56) |
| `CreateSchema` | 0 | `name(s)`, `if-not-exists` |
| `CreateJsonSchema` | 0 | `text('…')` (the schema's JSON text; the catalog names it by its `$id`), `if-not-exists` (DB 18, JAM-745) |
| `DropJsonSchema` | 0 | `id('…')` (the schema's `$id`), `if-exists` (DB 18, JAM-745) |
| `Transaction` | 0 | `action(start|commit|rollback|savepoint|release|set)`, `name(n)?`, `isolation('…')?`, `access(read-only|read-write)?`, `chain` |
| `Session` | 0, or 1 for `SESSION SET TABLE` (its rows are the parameter's value, DB 37 decision 57) | `action(set|reset|close)`, `item('…')?`, `value(e)?` |

None of them outputs columns.

## Lowering

`crossdb-lower` turns one DB 36 bound statement into one IR (DB 37 decisions 10 and 12). The rules below fix the shape it builds, so a pipe query and its SQL equivalent print the same bytes (decision 21).

**Columns and expressions**

- Every bound relation's output column becomes an IR column, except where a node passes its input's column on. A base-table column records `base` (decision 14).
- A literal lowers to `lit(T, v)`, `T` its bound type and `v` its value: string escapes are resolved by `crossdb-crossql`'s decoder (decision 36) and the text parsed as `T`. A literal whose text isn't a valid `T` lowers to `cast(lit(TEXT, '…'), T)`, which fails when it runs (`CQ-RUN-0003`, decision 37). `NULL` is `null(T)`; a string literal with no type of its own is `TEXT`.
- An `INTERVAL '…' <qualifier>` literal is read with its qualifier, as ISO/IEC 9075-2's `<interval literal>` says (decision 46): `INTERVAL '1:30' HOUR TO MINUTE` is `lit(INTERVAL DAY TO SECOND, 0 01:30:00)`. One that doesn't fit its qualifier lowers to `cast(lit(TEXT, '…'), T)`, as above.
- An implicit conversion is a `cast` (decision 6). A parameter keeps its marker; a positional `?` is numbered `$1`, `$2`, … in order. Every parameter is `null`: any can be bound to NULL (decision 47).
- A `Scan`'s keys are the table's primary key and its unique and business keys whose columns are all NOT NULL; its `fds` are the declared functional dependencies (decision 48).
- A binder operator lowers to its [function](#expressions); a negated form is `not(…)` around it, except `is_not_null` and `is_not_distinct`. A simple `CASE` lowers to `eq` conditions.

**Queries**

- `SELECT` lowers bottom-up: `Scan` or `Values` for each source, `Join` for joins (a `LATERAL` join is an `Apply`), `Filter`, `Aggregate`, `Window`, `Project`, `Distinct`, `Sort`, then `Limit`.
- A projection that passes its input's columns through, in their order and under their names, adds no `Project`: a pipe's `FROM` and `SELECT *` lower to their input. So `FROM t |> WHERE p |> SELECT a` prints the same bytes as `SELECT a FROM t WHERE p`, and `FROM t |> EXTEND x AS c |> SELECT a, c` as `SELECT a, c FROM (SELECT *, x AS c FROM t) AS s` (decision 21; `crossdb-lower/tests/lower.rs`).
- `Aggregate` groups by columns. A grouping key that is an expression is computed by a `Project` under it. Window functions are computed by a `Window` node under the `Project` that uses them.
- A `WITH` query is lowered once and shared by every reference (decision 4). Each reference after the first reads it through a `Project` that defines fresh columns (`#5 := #1`), so a self-join's two sides have their own columns (decision 49). `WITH RECURSIVE` lowers to `RecursiveUnion` with a `WorkTable`; the recursive part's references to the query read the `WorkTable`, and the query's `ORDER BY` and paging lower above the `RecursiveUnion`.
- A subquery lowers to an `Apply` under the node whose expression holds it, and the expression names its output (decision 9). A scalar subquery is `scalar`. `EXISTS`, `NOT EXISTS` and `IN` that are top-level conjuncts of a `WHERE` are `semi` or `anti`; anywhere else, `EXISTS`, `IN`, `ANY` and `ALL` are `mark` (decision 38): `x IN q` and `x op ANY q` are `mark` with `on(op(x, #c))`, and `x op ALL q` is `not` of the `mark` with `on(not(op(x, #c)))`. `ARRAY(q)` is `scalar` over an `Aggregate` with `fn.array_agg`.
- `PIVOT` lowers to `Pivot`. An aggregate inside an expression (`sum(qty) * 2`) fills its cell in a hidden column, and a `Project` above computes the expression (decision 43); a `FOR` expression that isn't a column is computed by a `Project` below. `UNPIVOT` lowers to one `Unpivot`; a group with no `AS` label is labelled with its columns' names joined by `_` as `TEXT` (`(jan_q, jan_amt)` gives `'jan_q_jan_amt'`, one column its own name), as BigQuery's [UNPIVOT operator](https://docs.cloud.google.com/bigquery/docs/reference/standard-sql/query-syntax#unpivot_operator) does (decision 44).
- Pipe steps lower to the operators they name; `IF` to `Choose`, `TEE` and `FORK` to several roots, `FINISH` to `Project out()`, `DESCRIBE` to `Values` (decision 29), and `ASSERT` to `Assert`.

**Graphs and documents**

- Each graph step lowers to one operator (JAM-1057, decision 25az): `MATCH` to `NodeScan`, `FOLLOW` to `Expand` and `REACH` to `PathSearch`, with `OPTIONAL` as the operator's `optional` flag. A `MATCH` that starts a query has no input; any other graph step takes the rows before it as its input.
- `JSON_TABLE` lowers to `JsonTable`; one whose context reads another source's columns is the inner side of an `Apply`.
- GQL writes lower to `GraphChange` (decision 28). An inserted element whose variable the input binds refers to that column; any other defines a new column, which later mentions in the same `INSERT` share. `DELETE` without `DETACH` is `NODETACH`.

**Data change, schema and sessions**

- `INSERT` lowers to `Insert` over its rows; `UPDATE` and `DELETE` to `Update` and `Delete` over a `Scan` with its `rowid`; `MERGE` to `Merge` over the target's `Scan` and the source; `TRUNCATE` to `Truncate` (decision 54). `SET doc.a.b = v` sets `doc := doc_set(doc, 'a', 'b', v)` (decision 52). `SET (a, b) = (x, y)` sets each column to its element; another row value is computed once by a `scalar` `Apply`, and each column takes `member<T>(#row, 'field')` of it (decision 53).
- In a NAVIGATE filter, `@` is `DOCUMENT`; where the binder gave it another type, lowering casts it: `cast(@, TEXT)` (decision 51). A join whose right side reads the left side's columns (`FROM t, JSON_TABLE(t.doc …)`) is an `Apply`, `LATERAL` or not.
- DDL lowers to its operator. The binder records each clause (column definition, table constraint, `ALTER` action, index key, element table) as the canonical CrossQL printer (`crossdb_crossql::print::clause`) writes it, and the operator keeps that text (decision 55). A drop without `CASCADE` is `restrict`. `ALTER PROPERTY GRAPH` lowers to `AlterPropertyGraph` (decision 56). A pipe `CREATE TABLE` takes its input. Transaction and session statements lower to `Transaction` and `Session`, one node per session item; `SESSION SET TABLE`'s query is its `Session`'s input (decision 57).

**Errors**

A statement whose IR would exceed a limit is `CQ-LOWER-0001` (54001), and one whose expressions nest deeper than 256 is `CQ-LOWER-0002` (54001), each located at the statement. Anything else that stops lowering is an internal error (`XX000`): the binder gave a shape lowering doesn't accept.

## Errors

A read error names the line, the column (counted in Unicode scalar values from 1) and what was expected. The format is test-only, so its errors have no CrossQL code. The reader rejects, among others:

- a wrong first line, a CR byte, or a missing final LF;
- lines out of order, or a missing or second `return` line;
- a reference to a node, column or parameter not defined above it; a column declared or defined twice; a column never defined; a node the `return` line doesn't reach;
- two inputs that output the same column, in a node that sees its inputs' columns together (every node but `SetOp`, `RecursiveUnion` and `Choose`, whose `map` names each input's source) (decision 49);
- an unknown operator; the wrong number of inputs; an unknown field, a field out of order, or a missing required field;
- a call with the wrong number or types of arguments, or a computed column whose declared type differs from its expression's;
- a column a node uses that neither its inputs nor an enclosing `Apply` provide; `Apply` `params` that aren't exactly the inner side's outer columns;
- expressions or brackets nested too deep;
- a property line that differs from the derived properties.

## Robustness (rule 19)

The reader is test-only and reads only files from this repository, so rule 19's untrusted-input bar doesn't apply. It still never panics, and its parsers are bounded: expressions nest at most 256 deep and brackets 512, and the node walk is iterative. Planned: its fuzz target comes with the deferred machinery (rule 22, ticket JAM-1039), so `crossdb/formats.txt` names it `pending:JAM-1039`.

## Reading version 1

The reader reads every version 1 file into the version 2 IR, and the writer then prints it as version 2. Everything except frames and `MatchRecognize` reads as in version 2 (DB 41 decisions 52 and 53):

- `frame('…')` holds CrossQL's frame clause as text. The reader parses it with CrossQL's `FrameClause` grammar (CrossDB CrossQL Reference); an offset must be an unsigned integer and reads as `lit(INT64, n)`. Any other text is a read error.
- `measures(#x := '…')` and `define(v := '…')` hold CrossQL text, which the reader keeps as `legacy('…')`. Lowering never makes `legacy`, and the executor refuses it (`CQ-EXEC-0003`). A `legacy` measure has its column's type; a `legacy` condition is `BOOLEAN`.
- `pattern('…')` holds CrossQL's row pattern as text, which the reader parses into the structured pattern.

The version 1 golden files are checked by reading each one and printing it: the output is exactly the version 2 golden file of the same name.

## Version history

| Version | Since | Change |
| -- | -- | -- |
| 1 | DB 37 (JAM-764) | First version. Revised before its first merge for DB 37 decisions 26 to 30 (the functions of the binder's operators, structured paths and patterns, `JsonTable` and `GraphChange`), 35 (path counts are expressions), 38 (the `mark` Apply) and 39 (parameter names). |
| 2 | DB 41 (JAM-768) | Window frames are structured (unit, bounds with offset expressions, `exclude`); `MatchRecognize`'s `measures` and `define` are expressions with the row-pattern functions, and its `pattern` is structured (decisions 50 to 54). Version 1 files still read. JAM-1057 (decision 25az) added `NodeScan`, label expressions, filters, `steps`, `each-edge`, `each-node`, `optional` and the `any k` and `all-shortest` selections to the graph operators: additions, so still version 2. |
