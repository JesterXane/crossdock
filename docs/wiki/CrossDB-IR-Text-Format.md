# CrossDB IR Text Format

_Last updated: 2026-12-11, during JAM-764 (DB 37). **Draft: nothing reads or writes this format yet.**_

`crossdb-ir-text/1` is the text form of CrossDB's **unified logical IR** (intermediate representation), the one tree every CrossQL statement lowers into before the optimizer and executor see it. The format is our own, UTF-8 text, and **test-only**: the engine never stores or sends it. Lowering tests, the optimizer's tests (DB 38–40), the plan API's tests (DB 46) and the demo compare IR as this text.

Rule 14 applies (DB 37 decision 3). This page was written before any code reads or writes the format. It will be registered in `crossdb/formats.txt` as `crossdb-ir-text 1`, with its golden directory at `crossdb/crates/crossdb-ir/golden/crossdb-ir-text/v1/`. Committed golden files are frozen, so every later version must read them. Adding an operator, a field value or a function keeps old files valid and stays version 1; changing how an existing construct is printed needs version 2.

The line layout follows LLVM IR's numbered values ([LLVM Language Reference, "Identifiers"](https://llvm.org/docs/LangRef.html#identifiers): unnamed values are `%` followed by a number); the operators, fields and properties are our own (DB 37 decision 11).

The IR's design (an arena DAG, column ids, eager properties) is on [CrossDB Architecture, "The logical IR"](CrossDB-Architecture#the-logical-ir-db-37) (planned with this ticket).

## Example

```
crossdb-ir-text 1
param $1 TEXT not-null
col #1 "id" UUID not-null base pim.product.id
col #2 "sku" TEXT not-null collate "und" base pim.product.sku
col #3 "name" TEXT not-null collate "und" base pim.product.name
%1 = Scan table(pim.product) cols(#1, #2, #3)
  {keys: (#1) (#2); fds: (#1) -> (#2, #3), (#2) -> (#1, #3); card: 0..inf; prov: #1 pim.product, #2 pim.product, #3 pim.product; rowids: pim.product}
%2 = Filter %1 pred(eq(#2, $1))
  {keys: (); fds: () -> (#1, #2, #3); card: 0..1; prov: #1 pim.product, #2 pim.product, #3 pim.product; rowids: pim.product}
%3 = Project %2 out(#1, #3)
  {keys: (); fds: () -> (#1, #3); card: 0..1; prov: #1 pim.product, #3 pim.product; rowids: pim.product}
return %3
```

The filter makes `#2` constant, so the key `(#2)` becomes the empty key `()`: the result has at most one row.

## Files

- The extension is `.cxir`. Files sit directly in their golden directory.
- The bytes are UTF-8 with no byte-order mark. Lines end with LF only; a CR byte is an error. The last line ends with LF.
- The first line is exactly `crossdb-ir-text 1`.
- Then, in this order: `param` lines, `col` lines, node lines (each optionally followed by its property line), and one `return` line. Comment lines (`#` alone, or `#`, a space and text) and blank lines may appear between lines, but not inside a node line.
- A file holds the IR of **one statement**.
- Tokens on a line are separated by exactly one space, with no space at the start or end of a line, except the two leading spaces of a property line.

## Canonical form and numbering

Every file the writer produces is canonical, and `write(read(file)) == file` for every golden file.

- **Nodes** are numbered `%1`, `%2`, … in post-order: a depth-first walk from the `return` list, left to right, visiting each node's inputs in the order its line lists them before the node itself. A node reached a second time (a shared subplan, DB 37 decision 4) keeps its first number and is not printed again.
- **Columns** are numbered `#1`, `#2`, … in the order they are first defined while printing nodes in that order. Each column is defined by exactly one node: the node that produces it (a `Scan` defines its table's columns; a `Project` defines its computed columns; and so on).
- **Parameters** keep their names from the statement: `$1`, `$2`, … for positional markers, `$name` for named ones. `param` lines are sorted: positional ones by number, then named ones by name.

Because numbering depends only on the shape of the IR, a pipe query and the SQL query it is equivalent to print the same bytes (DB 37 decision 21). With `--no-names`, the writer leaves out the column names (it prints `""`), so aliases don't count.

The reader accepts the node, column and parameter numbers of any file, renumbers them, and rejects a file that isn't canonical only when asked to check canonical form (golden files always are).

## Params

`param <marker> <type> <nullability>`, where `<nullability>` is `null` or `not-null`. The type is the parameter's resolved type (DB 36 decision 26).

## Columns

`col #<n> "<name>" <type> <nullability> [collate "<collation>"] [base <schema>.<table>.<column>]`

- `<name>` is the display name, in double quotes, with `""` for a quote. It may be empty.
- `<type>` is the CrossQL [canonical type name](CrossDB-CrossQL-Reference#types-and-conversions), for example `INT64`, `DECIMAL(10,2)` or `TIMESTAMP WITH TIME ZONE`.
- `collate` is given for text columns: the collation DB 36 derived (its decision 9). The name is a CrossQL collation name ([Collations](CrossDB-CrossQL-Reference#collations)).
- `base` is given for a column that is a base table's stored column, and names it (DB 37 decision 14). The table's row id is the pseudo-column `rowid`, for example `base pim.product.rowid`.

## Nodes

`%<n> = <Operator> <inputs> <fields>`

- `<inputs>` are zero or more `%<n>` references, separated by spaces, in the operator's input order. Each must be a node defined above.
- `<fields>` are zero or more `name(value)` groups, in the fixed order the [operator catalogue](#operator-catalogue) lists for that operator. An optional field that is absent is not printed.
- A list value is items separated by `, `. An empty list is `()`, as in `group()`.

### Property line

The line after a node may give its properties, starting with two spaces and `{`:

```
  {keys: <keys>; fds: <fds>; order: <ordering>; card: <min>..<max>; prov: <provenance>; rowids: <tables>}
```

- `keys`: the node's known keys, each `(#a, #b)`, separated by spaces. `()` is the empty key (at most one row). Omitted when there are none.
- `fds`: functional dependencies, each `(#a, …) -> (#b, …)`, separated by `, `. Omitted when there are none.
- `order`: the output order the node guarantees, `#a asc, #b desc nulls-first`. Omitted when none.
- `card`: the proven row-count bounds (DB 37 decision 8). `<max>` is a number or `inf`.
- `prov`: row-id provenance per output column (DB 37 decision 16): `#a <table>|<table>, …`. A column that comes from no base table is left out.
- `rowids`: the base tables whose row ids the node's rows still carry, separated by `|`. Omitted when none.

Properties are derived, never stored facts: the reader computes every node's properties itself. If a property line is present and differs from what the reader derived, the read fails, naming the node and the property. The writer always prints the line, so golden files test property derivation too. Hand-written test inputs may leave property lines out.

## Return

`return <outputs>`, where `<outputs>` is `%<n>` references separated by `, ` (a statement can return several relations: `TEE`, `FORK`), or `none` (`FINISH`, DDL, data change without `RETURNING`).

## Expressions

Scalar expressions are written in one prefix form, so that each has exactly one spelling:

| Form | Example |
| -- | -- |
| Column | `#3` |
| Parameter | `$1`, `$customer` |
| Literal | `lit(INT32, 42)`, `lit(TEXT, 'O''Brien')`, `lit(DATE, '2026-12-11')` |
| Typed null | `null(INT64)` |
| Call | `<name>(<args>)`, for example `and(eq(#2, $1), gt(#4, lit(INT32, 0)))` |

- **Literal values** use the [value notation of the corpus format](CrossDB-CrossQL-Corpus-Format#value-notation), without its type keyword (the type is the first argument).
- **Built-in operators** have fixed names: `and`, `or`, `not`, `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `is_null`, `is_not_null`, `is_distinct`, `is_not_distinct`, `add`, `sub`, `mul`, `div`, `mod`, `neg`, `concat`, `like`, `similar`, `in_list`, `between`, `case`, `coalesce`, `nullif`, `cast(<expr>, <type>)`, `collate(<expr>, "<collation>")`.
- **Built-in functions** from `grammar/functions-1.txt` (DB 36 decision 11) are `fn.<name>`, for example `fn.upper(#3)`. Aggregate and window functions appear only in the `aggs` and `funcs` fields.
- **Model expressions:** `navigate(<expr>, <path>, <lax|strict>[, <type>])` for `NAVIGATE`, `has(<expr>, <path>)` for `HAS`, `is_descendant(a, b)`, `is_ancestor(a, b)`, `level(x)`. A path is written in the CrossQL path syntax inside single quotes, for example `'shipping[0].zip'`.
- Every implicit conversion is an explicit `cast` (DB 37 decision 6), so every call's argument types are exact.
- Subqueries never appear inside expressions. They lower to `Apply` (DB 37 decision 9), whose output column the expression then names.
- Expressions nest at most 256 deep; a deeper statement is `CQ-LOWER-0002` when lowered, and a read error here.

## Operator catalogue

Fields are listed in their printed order. `?` marks an optional field. "Outputs" says which columns the node produces: **defines** means new column ids; **passes** means its inputs' columns.

### Relational

| Operator | Inputs | Fields | Outputs |
| -- | -- | -- | -- |
| `Scan` | none | `table(t)`, `cols(…)`, `rowid(#r)?`, `asof(expr)?` | defines `cols` (and `rowid`) |
| `Values` | none | `cols(…)`, `rows((e, …), …)` | defines `cols` |
| `Filter` | 1 | `pred(expr)` | passes |
| `Project` | 1 | `out(#a, #b := expr, …)` | passes the listed ids; defines each `#b := expr` |
| `Join` | 2 | `kind(inner|left|right|full|cross|semi|anti)`, `on(expr)?` | passes both (semi and anti: left only) |
| `Apply` | 2 | `kind(inner|left|semi|anti|scalar)`, `params(#a, …)`, `out(#s)?` | outer's columns, plus the inner's (inner, left), or `#s` (scalar: the subquery's one value, with a max-one-row check) |
| `Aggregate` | 1 | `group(#a, …)`, `sets((#a, …), …)?`, `aggs(#x := fn(args) [distinct] [filter(expr)] [order(…)], …)` | passes `group`; defines `aggs` (and `grouping(#g)` when `sets` is given) |
| `Window` | 1 | `funcs(#x := fn(args) over(partition(…) order(…) frame(…)), …)` | passes; defines `funcs` |
| `Sort` | 1 | `keys(#a asc nulls-last, …)` | passes |
| `Limit` | 1 | `count(expr)?`, `offset(expr)?`, `ties` | passes |
| `Distinct` | 1 | `on(#a, …)?` | passes |
| `SetOp` | 2 or more | `kind(union|intersect|except)`, `all` or `distinct`, `map((#a, #b, …) -> #c, …)` | defines the `map` targets |
| `RecursiveUnion` | 2 | `all` or `distinct`, `work(#w, …)`, `map(…)`, `search(…)?`, `cycle(…)?` | defines the `map` targets |
| `WorkTable` | none | `of(%n)`, `cols(…)` | defines `cols`: the rows of the current recursive step |
| `Sample` | 1 | `method(bernoulli|system)`, `percent(expr)`, `seed(expr)?` | passes |
| `Pivot` | 1 | `group(…)`, `aggs(…)`, `for(#a)`, `in((lit, #x), …)` | defines |
| `Unpivot` | 1 | `cols(#a, …)`, `value(#v)`, `name(#n)`, `include-nulls`? | defines `value`, `name` |
| `MatchRecognize` | 1 | `partition(…)`, `order(…)`, `measures(…)`, `rows(one|all)`, `skip(…)`, `pattern('…')`, `define(…)` | defines |
| `Assert` | 1 | `cond(expr)`, `payload(expr, …)?` | passes |
| `Choose` | 2 or more | `when(expr, …)` | the chosen input's columns; for `IF` steps, decided once per execution |

`Choose` lowers the pipe `IF`: its conditions are known before the statement runs. `TEE` and `FORK` lower to a `return` list with several outputs that share their input node. `DESCRIBE` lowers to `Values`, since it reads only the input's columns. `WITH` lowers to a shared node, not an operator.

### Graph (logical: `Match`; physical choices: the rest)

| Operator | Inputs | Fields | Outputs |
| -- | -- | -- | -- |
| `Match` | 0 or 1 | `graph(g)`, `pattern('…')`, `vars(#v := node|edge|path, …)`, `mode(walk|trail|acyclic|simple)?`, `optional`? | passes the input; defines `vars` |
| `Expand` | 1 | `graph(g)`, `from(#n)`, `edge(label, out|in|any)`, `to(#m := …)`, `via(#e := …)?` | passes; defines `to`, `via` |
| `PathSearch` | 1 | `graph(g)`, `from(#n)`, `edge(…)`, `hops(min..max)`, `mode(…)`, `select(all|any|shortest k)`, `path(#p := …)` | passes; defines |
| `WcojJoin` | 2 or more | `vars(#a, …)`, `order(#a, …)` | the union of its inputs' columns |

Lowering emits only `Match` (DB 37 decision 15). The optimizer rewrites it into the others.

### Documents, hierarchies, search and time series

| Operator | Inputs | Fields | Outputs |
| -- | -- | -- | -- |
| `DocNavigate` | 1 | `src(#d)`, `path('…')`, `lax` or `strict`, `as(type)?`, `out(#x)` | passes; defines `out` |
| `Unnest` | 1 | `src(expr)`, `elem(#e)`, `ordinality(#o)?`, `outer`? | passes; defines |
| `TreeDescendants` | 1 | `src(#h)`, `out(#d)`, `depth(#n)?`, `max(expr)?`, `inclusive`? | passes; defines |
| `TreeAncestors` | 1 | the same as `TreeDescendants` | passes; defines |
| `TopKByScore` | 1 | `score(expr)`, `k(expr)`, `out(#s)` | passes; defines `out` |
| `AsOf` | 1 | `at(expr)` | passes: the input read as of that time |
| `TimeBucket` | 1 | `src(#t)`, `width(expr)`, `origin(expr)?`, `out(#b)` | passes; defines `out` |
| `GapFill` | 1 | `bucket(#b)`, `from(expr)`, `to(expr)`, `width(expr)`, `partition(…)?`, `fill(#a locf|null, …)` | passes |

### Data change

| Operator | Inputs | Fields | Outputs |
| -- | -- | -- | -- |
| `Insert` | 1 | `table(t)`, `map(#a -> column, …)`, `returning(#x := expr, …)?` | defines `returning` |
| `Update` | 1 | `table(t)`, `rowid(#r)`, `set(column := expr, …)`, `returning(…)?` | defines `returning` |
| `Delete` | 1 | `table(t)`, `rowid(#r)`, `returning(…)?` | defines `returning` |
| `Merge` | 2 | `table(t)`, `on(expr)`, `when(matched [and expr] then update(…)|delete, not-matched [and expr] then insert(…), …)`, `returning(…)?` | defines `returning` |
| `Truncate` | none | `table(t, …)` | none |
| `Export` | 1 | `path(expr)`, `format(name)`, `compression(name)?`, `overwrite`? | none |

GQL's graph writes lower to these operators on the tables the graph maps.

### Schema, transactions and sessions

Every statement lowers into the IR (DB 37 decision 10). These operators have no relational inputs, except `CreateTable` from a pipe `CREATE TABLE`, which takes the query that fills it.

| Operator | Fields |
| -- | -- |
| `CreateTable` | `table(t)`, `temporary`?, `replace`?, `if-not-exists`?, `on-commit(preserve|delete)?`, `columns(…)`, `constraints(…)` |
| `AlterTable` | `table(t)`, `actions(…)` |
| `DropTable`, `DropIndex`, `DropPropertyGraph`, `DropSchema` | `name(n)`, `if-exists`?, `cascade` or `restrict` |
| `CreateIndex` | `name(n)`, `table(t)`, `keys(…)`, `unique`?, `include(…)?`, `where(expr)?` |
| `CreatePropertyGraph` | `name(g)`, `nodes(…)`, `edges(…)` |
| `CreateSchema` | `name(s)`, `if-not-exists`? |
| `Transaction` | `action(start|commit|rollback|savepoint|release|set)`, `name(n)?`, `isolation(…)?`, `access(read-only|read-write)?`, `chain`? |
| `Session` | `action(set|reset|close)`, `item(…)?`, `value(expr)?` |

The `columns`, `constraints` and `actions` lists use CrossQL's own clause text for each element (for example `"sku" TEXT NOT NULL COLLATE "und"`), in single quotes, because those clauses are already specified by the grammar.

## Errors

A read error names the line, the column (counted in Unicode scalar values from 1) and what was expected. The format is test-only, so its errors have no CrossQL code. The reader rejects:

- a wrong first line, a CR byte, or a missing final LF;
- a reference to a node, column or parameter that isn't defined above it, or a column defined twice;
- an operator with the wrong number of inputs, an unknown field, a field out of order, or a missing required field;
- an expression whose argument types don't match its call, a column used outside the scope its node can see, or nesting past 256;
- a property line that differs from the derived properties;
- a missing or second `return` line.

## Robustness (rule 19)

The reader is test-only and reads only files from this repository, so rule 19's untrusted-input bar doesn't apply to it. It still never panics and uses memory bounded by its input. Planned: its fuzz target arrives with the deferred machinery (rule 22); until then `crossdb/formats.txt` names it `pending:` with that ticket.

## Version history

| Version | Since | Change |
| -- | -- | -- |
| 1 | DB 37 (JAM-764) | First version (draft). |
