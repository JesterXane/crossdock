# CrossDB IR Text Format

_Last updated: 2026-12-11, during JAM-764 (DB 37)._

`crossdb-ir-text/1` is the text form of CrossDB's **unified logical IR** (intermediate representation), the one tree every CrossQL statement lowers into before the optimizer and executor see it. The format is our own, UTF-8 text, and **test-only**: the engine never stores or sends it. Lowering tests, the optimizer's tests (DB 38–40), the plan API's tests (DB 46) and the demo compare IR as this text. `crossdb-ir`'s `text` module (`crossdb/crates/crossdb-ir/src/text/`) reads and writes it.

Rule 14 applies (DB 37 decision 3). This page was written before any code read or wrote the format, and revised while the reader and writer were built (DB 37 decision 24). It is registered in `crossdb/formats.txt` as `crossdb-ir-text 1`, with its golden directory at `crossdb/crates/crossdb-ir/golden/crossdb-ir-text/v1/`. Committed golden files are frozen, so every later version must read them. Adding an operator, a field value or a function keeps old files valid and stays version 1; changing how an existing construct is printed needs version 2.

The line layout follows LLVM IR's numbered values ([LLVM Language Reference, "Identifiers"](https://llvm.org/docs/LangRef.html#identifiers): unnamed values are `%` followed by a number); the operators, fields and properties are our own (DB 37 decision 11).

The IR's design (an arena DAG, column ids, eager properties) is on [CrossDB Architecture, "The logical IR"](CrossDB-Architecture#the-logical-ir-db-37).

## Example

```
crossdb-ir-text 1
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
- The first line is exactly `crossdb-ir-text 1`.
- Then, in this order: `param` lines, `col` lines, node lines (each optionally followed by its property line), and one `return` line.
- Comment lines (`#` alone, or `#`, a space and text) and blank lines may appear between lines in hand-written inputs. The writer never prints them, so golden files have none.
- A file holds the IR of **one statement**.
- Tokens on a line are separated by exactly one space, with no space at the start or end of a line, except the two leading spaces of a property line.

## Canonical form and numbering

The writer's output is canonical, and `write(read(file)) == file` for every golden file.

- **Nodes** are numbered `%1`, `%2`, … in post-order: a depth-first walk from the `return` list, left to right, visiting each node's inputs in order before the node itself. A node reached a second time (a shared subplan, DB 37 decision 4) keeps its first number and is not printed again.
- **Columns** are numbered `#1`, `#2`, … in the order their defining nodes are printed, and within a node in the order the node's fields name them. Each column is defined by exactly one node: a `Scan` defines its table's columns; a `Project` its computed columns; and so on (the "Outputs" column of the [catalogue](#operator-catalogue)).
- **Parameters** keep their markers: `$1`, `$2`, … for positional ones, `$name` for named ones. `param` lines are sorted: positional ones by number, then named ones by name.

Because numbering depends only on the shape of the IR, a pipe query and the SQL query it is equivalent to print the same bytes (DB 37 decision 21). With `--no-names`, the writer prints every column name as `""`, so aliases don't count.

The reader accepts any numbering and any field spelling the grammar allows; `read_canonical` also requires the file to be exactly what the writer prints (golden files always are).

## Params

`param $<marker> <type> <nullability>`. `<marker>` is a number with no leading zero, or a lowercase name. `<nullability>` is `null` or `not-null`. The type is the parameter's resolved type (DB 36 decision 26).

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

- **A literal's value** is written as DB 23 writes a value inside a composite (`crossdb_types::value::element_text`): numbers and booleans bare, every other scalar in single quotes.
- **Predicates** return `BOOLEAN` and carry no type: `and`, `or`, `not`, `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `is_null`, `is_not_null`, `is_distinct`, `is_not_distinct`, `like`, `similar`, `in_list`, `between`, `is_descendant`, `is_ancestor`. `and`, `or` and `not` take `BOOLEAN` arguments; the comparisons, `in_list` and `between` take arguments of one type.
- **Every other call** carries its result type in angle brackets: `add`, `sub`, `mul`, `div`, `mod`, `neg`, `concat`, `coalesce`, `nullif`, `level`, `case`, and the built-in functions of `grammar/functions-1.txt` (DB 36 decision 11) as `fn.<name>`. The type comes from the binder, so the IR never re-implements its typing rules. `coalesce` and `nullif` take arguments of their result type.
- **`case<T>(c1, v1, c2, v2, …[, else])`** is a searched CASE: conditions are `BOOLEAN`, values are `T`, and an odd final argument is the `ELSE`. A simple CASE lowers to `eq` conditions.
- **Special forms:** `cast(<expr>, <type>)`; `collate(<expr>, "<collation>")`; `navigate(<expr>, '<path>', lax|strict[, <type>])` for `NAVIGATE`, which is `DOCUMENT` without a type; `has(<expr>, '<path>')` for `HAS`. A path is CrossQL path syntax in single quotes, and its operand is a `DOCUMENT` or `JSON` value.
- Every implicit conversion is an explicit `cast` (DB 37 decision 6).
- Subqueries never appear inside expressions. They lower to `Apply` (DB 37 decision 9), whose output column the expression then names.
- Expressions nest at most 256 deep; a deeper statement is `CQ-LOWER-0002` when lowered, and a read error here.

## Operator catalogue

Fields are listed in printed order. `?` marks an optional field; a bare word is a flag, printed only when set; `a|b` is a flag that is always one of its words. **Defines** means the node defines those columns; **passes** means it outputs its input's columns.

Lists of CrossQL text (`'…', '…'`) keep clauses the grammar already specifies, such as a column definition or a frame, exactly as CrossQL writes them.

### Relational

| Operator | Inputs | Fields | Outputs |
| -- | -- | -- | -- |
| `Scan` | 0 | `table(t)`, `cols(#a, …)`, `rowid(#r)?`, `keys((#a, …), …)?`, `fds((#a, …) -> (#b, …), …)?` | defines `cols`, then `rowid`. `keys` and `fds` are the table's candidate keys and declared dependencies from the catalog (rule 5); the row id is always a key |
| `Values` | 0 | `cols(…)`, `rows((e, …), …)` | defines `cols` |
| `Filter` | 1 | `pred(e)` | passes |
| `Project` | 1 | `out(#a, #b := e, …)` | the listed columns, in order; defines each `#b := e` |
| `Join` | 2 | `kind(inner|left|right|full|cross|semi|anti)`, `on(e)?` (none for `cross`, required otherwise) | both inputs' columns; `semi` and `anti`: the left's |
| `Apply` | 2 (outer, inner) | `kind(inner|left|semi|anti|scalar)`, `params(#a, …)`, `out(#s)?` (exactly for `scalar`) | outer, then inner (`inner`, `left`); outer (`semi`, `anti`); outer, then `#s` (`scalar`: the subquery's one value, with a max-one-row check). `params` are exactly the outer columns the inner side uses |
| `Aggregate` | 1 | `group(#a, …)`, `sets((#a, …), …)?`, `grouping(#g)?`, `aggs(#x := f(args) [distinct] [filter(e)] [order(…)], …)` | `group`, `grouping`, then `aggs` |
| `Window` | 1 | `funcs(#x := f(args) over(partition(#a, …) order(…) [frame('…')]), …)` | passes; defines `funcs` |
| `Sort` | 1 | `keys(#a asc|desc nulls-first|nulls-last, …)` | passes |
| `Limit` | 1 | `count(e)?`, `offset(e)?`, `ties` | passes |
| `Distinct` | 1 | `on(#a, …)?` | passes |
| `SetOp` | 2 or more | `kind(union|intersect|except)`, `all|distinct`, `map((#a, #b, …) -> #c, …)` | the `map` targets: one source column per input |
| `RecursiveUnion` | 2 (anchor, step) | `all|distinct`, `work(#w, …)`, `map(…)`, `search('…')?`, `cycle('…')?` | the `map` targets. `work` names the columns of the `WorkTable` inside the step |
| `WorkTable` | 0 | `cols(…)` | defines `cols`: the rows of the previous recursive step |
| `Sample` | 1 | `method(bernoulli|system)`, `percent(e)`, `seed(e)?` | passes |
| `Pivot` | 1 | `group(#a, …)`, `for(#p)`, `cells((e, #x := f(args) …), …)` | `group`, then each cell's column |
| `Unpivot` | 1 | `cols(#a, …)`, `value(#v)`, `name(#n)`, `include-nulls` | the input's other columns, then `name`, `value` |
| `MatchRecognize` | 1 | `partition(…)`, `order(…)`, `measures(#x := '…', …)`, `rows(one|all)`, `skip('…')`, `pattern('…')`, `define(v := '…', …)` | `partition` (one row per match) or the input (all rows), then `measures` |
| `Assert` | 1 | `cond(e)`, `payload(e, …)?` | passes |
| `Choose` | 2 or more | `when(e, …)`, `map(…)` | the `map` targets. One condition per input, or one fewer (the last input is the else). Lowers the pipe `IF` |

`TEE` and `FORK` lower to several roots that share their input. `DESCRIBE` lowers to `Values`. `WITH` lowers to a shared node, not an operator. `ASOF` reads lower to `AsOf` over a `Scan`.

### Graph

| Operator | Inputs | Fields | Outputs |
| -- | -- | -- | -- |
| `Match` | 0 or 1 | `graph(g)`, `pattern('…')`, `vars(#v := node|edge|path, …)`, `mode(walk|trail|acyclic|simple)?`, `optional` | the input's columns, then `vars` |
| `Expand` | 1 | `graph(g)`, `from(#n)`, `edge(label, out|in|any)`, `to(#m)`, `via(#e)?` | passes; defines `to`, `via` |
| `PathSearch` | 1 | `graph(g)`, `from(#n)`, `edge(label, out|in|any)`, `hops(min..max)` (`max` a number or `inf`), `mode(…)`, `select(all|any|shortest k)`, `to(#m)`, `path(#p)` | passes; defines `to`, `path` |
| `WcojJoin` | 2 or more | `vars(#a, …)`, `order(#a, …)` | every input's columns, each once |

Lowering emits only `Match` (DB 37 decision 15). The optimizer rewrites it into the others.

### Documents, hierarchies, search and time series

| Operator | Inputs | Fields | Outputs |
| -- | -- | -- | -- |
| `DocNavigate` | 1 | `src(#d)`, `path('…')`, `strict|lax`, `as(type)?`, `out(#x)` | passes; defines `out` |
| `Unnest` | 1 | `src(e)`, `elem(#e)`, `ordinality(#o)?`, `outer` | passes; defines |
| `TreeDescendants`, `TreeAncestors` | 1 | `src(#h)`, `out(#d)`, `depth(#n)?`, `max(e)?`, `inclusive` | passes; defines |
| `TopKByScore` | 1 | `score(e)`, `k(e)`, `out(#s)` | passes; defines `out` |
| `AsOf` | 1 | `at(e)` | passes: the input as of that time |
| `TimeBucket` | 1 | `src(#t)`, `width(e)`, `origin(e)?`, `out(#b)` | passes; defines `out` |
| `GapFill` | 1 | `bucket(#b)`, `from(e)`, `to(e)`, `width(e)`, `partition(…)?`, `fill(#a locf|null, …)` | passes |

`navigate` and `has` stay expressions wherever CrossQL writes them; `DocNavigate` is the operator the optimizer extracts when one path is computed once and reused (DB 37 decision 23).

### Data change

| Operator | Inputs | Fields | Outputs |
| -- | -- | -- | -- |
| `Insert` | 1 (the rows) | `table(t)`, `map(#a -> column, …)`, `returning(…)?` | `returning` |
| `Update` | 1 (the rows, with their row ids) | `table(t)`, `rowid(#r)`, `set(column := e, …)`, `returning(…)?` | `returning` |
| `Delete` | 1 | `table(t)`, `rowid(#r)`, `returning(…)?` | `returning` |
| `Merge` | 2 (target, source) | `table(t)`, `rowid(#r)`, `on(e)`, `when(matched|not-matched [if(e)] then update(column := e, …)|delete|insert(column := e, …), …)`, `returning(…)?` | `returning` |
| `Truncate` | 0 | `tables(t, …)` | none |
| `Export` | 1 | `path(e)`, `format(name)`, `compression(name)?`, `overwrite` | none |

`returning` is a `Project`-style list over the input's columns. GQL's graph writes lower to these operators on the tables the graph maps.

### Schema, transactions and sessions

Every statement lowers into the IR (DB 37 decision 10).

| Operator | Inputs | Fields |
| -- | -- | -- |
| `CreateTable` | 0, or 1 for a pipe `CREATE TABLE` (its rows fill the table) | `table(t)`, `temporary`, `replace`, `if-not-exists`, `on-commit(preserve|delete)?`, `columns('…', …)`, `constraints('…', …)` |
| `AlterTable` | 0 | `table(t)`, `actions('…', …)` |
| `DropTable`, `DropIndex`, `DropPropertyGraph`, `DropSchema` | 0 | `name(n)`, `if-exists`, `cascade|restrict` |
| `CreateIndex` | 0 | `name(n)`, `table(t)`, `keys('…', …)`, `unique`, `include('…', …)?`, `where('…')?` |
| `CreatePropertyGraph` | 0 | `name(g)`, `nodes('…', …)`, `edges('…', …)` |
| `CreateSchema` | 0 | `name(s)`, `if-not-exists` |
| `Transaction` | 0 | `action(start|commit|rollback|savepoint|release|set)`, `name(n)?`, `isolation('…')?`, `access(read-only|read-write)?`, `chain` |
| `Session` | 0 | `action(set|reset|close)`, `item('…')?`, `value(e)?` |

None of them outputs columns.

## Errors

A read error names the line, the column (counted in Unicode scalar values from 1) and what was expected. The format is test-only, so its errors have no CrossQL code. The reader rejects, among others:

- a wrong first line, a CR byte, or a missing final LF;
- lines out of order, or a missing or second `return` line;
- a reference to a node, column or parameter not defined above it; a column declared or defined twice; a column never defined; a node the `return` line doesn't reach;
- an unknown operator; the wrong number of inputs; an unknown field, a field out of order, or a missing required field;
- a call with the wrong number or types of arguments, or a computed column whose declared type differs from its expression's;
- a column a node uses that neither its inputs nor an enclosing `Apply` provide; `Apply` `params` that aren't exactly the inner side's outer columns;
- expressions or brackets nested too deep;
- a property line that differs from the derived properties.

## Robustness (rule 19)

The reader is test-only and reads only files from this repository, so rule 19's untrusted-input bar doesn't apply. It still never panics, and its parsers are bounded: expressions nest at most 256 deep and brackets 512, and the node walk is iterative. Planned: its fuzz target comes with the deferred machinery (rule 22, ticket JAM-1039), so `crossdb/formats.txt` names it `pending:JAM-1039`.

## Version history

| Version | Since | Change |
| -- | -- | -- |
| 1 | DB 37 (JAM-764) | First version. |
