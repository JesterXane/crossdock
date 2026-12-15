# CrossDB CrossQL Reference

_Last updated: 2026-12-11, during JAM-773 (DB 46): `EXPLAIN`, the scan policy and exempt query paths added as a CrossQL 1 minor revision._

**CrossQL** is CrossDB's query language. It combines SQL, pipe syntax, graph queries (GQL and SQL/PGQ), document paths and hierarchy steps in one language, so a single query can join tables, follow a graph, read inside documents and walk a tree. This page is the **specification of CrossQL 1**: its grammar, its meaning, its result model and its errors.

**Status: read and checked, not yet run.** The parser (DB 35, see [Parser](#parser)) and the binder (DB 36, see [Binder](#binder)) are built, with the grammar file and its checker, the error catalogue and the conformance corpus (see [Conformance](#conformance)). Each bound statement lowers to the logical IR (DB 37, [CrossDB IR Text Format](CrossDB-IR-Text-Format)), and its access paths are planned and checked against the scan policy, with `EXPLAIN` (DB 46, see [Plans and EXPLAIN](#plans-and-explain)). Planned: running queries end to end (DB 167a). Every statement below about what a query *does* when it runs is a requirement on those tickets.

For the engine, see [CrossDB Architecture](CrossDB-Architecture). The conformance corpus's file format is on [CrossDB CrossQL Corpus Format](CrossDB-CrossQL-Corpus-Format).

## Version and compatibility

This page specifies **CrossQL 1**. The promise:

- A statement that is valid in CrossQL 1 keeps the same meaning in every later version of CrossQL 1. A new minor revision may only add: new statements, new steps, new functions, new non-reserved words. It never changes or removes anything.
- A change that would break a valid statement needs a new major version, CrossQL 2, chosen with `DIALECT CROSSQL 2` (see [Dialects](#dialects)).
- The conformance corpus is frozen like golden files: a merged case never changes (`crossdb-policy formats` rejects the change). New cases go in new files.

The grammar file, `crossdb/crates/crossdb-crossql/grammar/crossql-1.ebnf`, is the single source of the syntax. The [Grammar](#grammar) section of this page is generated from it.

## Sources

CrossQL follows a published standard wherever one defines the behaviour, and says where it differs. The ISO standards' texts are not public, so this page cites what can be read and checked, and marks the rest **not verified against the ISO text**.

| Part of CrossQL | Follows | Source used |
| -- | -- | -- |
| SQL core (queries, data change, schema, transactions) | ISO/IEC 9075 (SQL) | PostgreSQL and SQLite documentation where they describe the standard; not verified against the ISO text |
| Pipe syntax | GoogleSQL pipe query syntax | [GoogleSQL "Pipe query syntax"](https://github.com/google/zetasql/blob/master/docs/pipe-syntax.md) (read 2026-12-09); Shute et al., "SQL Has Problems. We Can Fix Them: Pipe Syntax In SQL", PVLDB 17(12), 2024 |
| Plain graph queries | ISO/IEC 39075:2024 (GQL) | The [openGQL grammar](https://github.com/opengql/grammar), derived from the standard's BNF; not verified against the ISO text |
| `GRAPH_TABLE`, property graphs | ISO/IEC 9075-16 (SQL/PGQ) | Not verified against the ISO text |
| SQL/JSON functions and paths | ISO/IEC 9075-2 (SQL/JSON) | PostgreSQL's [JSON functions](https://www.postgresql.org/docs/current/functions-json.html); not verified against the ISO text |
| Grammar notation | W3C EBNF | [XML 1.0 (Fifth Edition), section 6, "Notation"](https://www.w3.org/TR/xml/#sec-notation) |
| Identifiers | Unicode identifier syntax | [UAX #31, Unicode Identifiers and Syntax](https://www.unicode.org/reports/tr31/) |
| SQLSTATE values and names | ISO/IEC 9075 and PostgreSQL | [PostgreSQL Appendix A, "Error Codes"](https://www.postgresql.org/docs/current/errcodes-appendix.html) |

CrossQL's own additions (`NAVIGATE`, `HAS`, the hierarchy steps, the pipe `MATCH`, `USE` and `UNNEST` steps, `EXPORT DATA ... TO`, the result model) are defined on this page alone.

## Dialects

Every statement is read in a **dialect**:

| Dialect | Name in `DIALECT` | What it is |
| -- | -- | -- |
| CrossQL 1 | `CROSSQL 1` | The default. Everything on this page. |
| GQL | `GQL` | CrossQL 1 with GQL's lexical rules, so plain GQL runs unchanged (see [Lexical structure](#lexical-structure)). |
| T-SQL | `TSQL` | **Planned (DB 50).** T-SQL syntax. Until DB 50, a T-SQL statement is read with CrossQL's lexical rules and rejected by the binder with `CQ-DIAL-0002`. |

- **The session default** is `CROSSQL 1` unless set. It is set at connect time (the C ABI's open options, DB 27, and the wire protocol's startup settings, DB 51), and changed with `SET SESSION DIALECT GQL` or `SET SESSION DIALECT CROSSQL 1`, which takes effect from the next statement. `SET SESSION DIALECT` is always read with CrossQL's rules, so it works from any dialect.
- **A statement header** overrides the session for one statement: `DIALECT GQL MATCH (n) RETURN n`. The header is part of the query text, so it shows in the Query Store fingerprint (DB 44) and in `EXPLAIN`.
- `DIALECT CROSSQL n` with any version but 1 is `CQ-DIAL-0001`.

## Lexical structure

The lexical rules are the capitalized rules of the [grammar](#grammar). By default CrossQL lexes as SQL does. Under `DIALECT GQL`, the GQL lexical mode replaces six rules with GQL's own: delimited identifiers, character strings, numbers, parameters and both kinds of comment.

| Text | CrossQL 1 | Under `DIALECT GQL` |
| -- | -- | -- |
| `'C:\temp'` | The 7 characters as written: a backslash is ordinary | `\t` is a tab, as GQL's escapes say; `@'C:\temp'` keeps the backslash |
| `"x"` | Always an identifier | An identifier in name positions; a string in value positions (see [Binder rules](#binder-rules)) |
| `` `x` `` | Not a token | An identifier |
| `1_000`, `0x1F`, `1.5e3f` | Not numbers | Numbers |
| `//` | Not a comment | Starts a line comment |
| `/* /* */ */` | One comment: block comments nest, as in standard SQL | Block comments don't nest |

### Identifiers and case

- A regular identifier follows [UAX #31](https://www.unicode.org/reports/tr31/)'s default identifier syntax: a character with `ID_Start` (or connector punctuation, such as `_`), then characters with `ID_Continue`.
- **Unquoted identifiers are case-insensitive, and the catalog keeps their spelling.** `Orders`, `ORDERS` and `orders` name the same table, compared with Unicode default case folding (DB 24). The table keeps the spelling it was created with. Two unquoted names that differ only in case can't both exist. This is meant to match how SQL Server and SQLite treat names, so schemas from them behave the same (not verified against their documentation in this ticket). PostgreSQL instead folds unquoted names to lower case, and its documentation says this "is incompatible with the SQL standard, which says that unquoted names should be folded to upper case" ([Lexical Structure](https://www.postgresql.org/docs/current/sql-syntax-lexical.html)).
- **Quoted identifiers are exact:** `"Orders"` and `"orders"` are different names. `""` inside quotes is one quote. `U&"..."` takes Unicode escapes, with an optional `UESCAPE 'c'` that is part of the same token.
- A keyword's text is an identifier only if the word is non-reserved (see [Reserved words](#reserved-words)), or if it is quoted.

### Literals

- Character strings are `'...'` with `''` for a quote. `N'...'` is a national string, `U&'...'` takes Unicode escapes, `X'...'` is a binary string. Two string literals separated only by whitespace that includes a line break are one string. PostgreSQL's [Lexical Structure](https://www.postgresql.org/docs/current/sql-syntax-lexical.html) documents this rule and says it "is specified by SQL".
- `U&'...'` and `U&"..."` take `\XXXX` (4 hex digits), `\+XXXXXX` (6) and a doubled escape character for itself; `UESCAPE 'c'` picks another escape character, which can't be a hex digit, `+`, a quote or whitespace, as PostgreSQL's [Lexical Structure](https://www.postgresql.org/docs/current/sql-syntax-lexical.html) documents. Under `DIALECT GQL`, strings, `"..."` and `` `...` `` names take GQL's backslash escapes (`\\`, `\'`, `\"`, `` \` ``, `\t`, `\b`, `\n`, `\r`, `\f`, `\uXXXX`, `\UXXXXXX`); `@'...'` keeps every backslash. An escape that names no Unicode character (a surrogate, a value above `10FFFF`, or digits that aren't hex) is `CQ-SYN-0009`.
- `X'...'` holds pairs of hex digits, with spaces ignored; its continuation parts continue the digits. An odd number of digits is `CQ-SYN-0010`.
- Adjacent parts are joined after each part is decoded by its own form.
- Exact numbers are `12`, `12.5`, `.5`; approximate numbers have an exponent, `1.5E3`.
- Typed literals: `DATE '2026-12-09'`, `TIME '...'`, `TIMESTAMP '...'`, `INTERVAL '3' DAY`, and GQL's `DATETIME '...'` and `DURATION '...'`.

### Parameters

| Marker | Kind | From |
| -- | -- | -- |
| `$name` | Named | GQL |
| `$1`, `$2` | Numbered | Named markers with numbers as names |
| `?` | Positional | SQL |

One statement can't mix named or numbered markers with `?` (`CQ-PARAM-0001`). Under `DIALECT GQL`, `$$name` is GQL's substituted parameter. T-SQL's `@name` comes with DB 50.

### Graph arrows

The lexer emits `<`, `-`, `>`, `[`, `]` and `~` as one-character tokens, and records whether each touches the token before it. Inside a graph pattern, an arrow such as `-[`, `]->` or `<-` is its characters with nothing between them, exactly as GQL accepts. In an expression the same characters are ordinary operators, so `a<-1` means `a < -1`. The grammar marks the touching pieces with `^` (see [Grammar notation](#grammar-notation)). Spaces inside an arrow are `CQ-SYN-0003`.

## Reserved words

A **keyword** is a word the grammar uses, such as `SELECT` or `NAVIGATE`. Keywords match without regard to case. A **reserved** keyword can never be an unquoted name: a column called `select` must be written `"select"`. A **non-reserved** keyword can also be a name wherever a name fits.

CrossQL 1 reserves only the words it must. `crossdb-crossql-corpus check-grammar` proves that the list is as short as it can be: every non-reserved word can be a name without making the grammar ambiguous, and making any reserved word non-reserved would create a conflict. `crossdb-crossql-corpus why-reserved WORD` shows the conflict that keeps a word reserved. Where the choice between two words mattered, common column names were freed first, so `TYPE`, `LEVEL`, `FIRST`, `LAST`, `CURRENT`, `NEXT`, `COLUMN`, `UNIQUE` and `NO` are names.

Some common words stay reserved because a real ambiguity needs them:

- `VALUE`, `KEY`, `DEFAULT`, `OBJECT` and `ARRAY`: for example, `x IS JSON VALUE` would otherwise also read as `x IS JSON` followed by an alias named `value`.
- Type names (`TEXT`, `DATE`, `PATH` and the others): `expr AS type` gives a NAVIGATE path its type, and `expr AS name` is an alias.
- The date parts `YEAR` to `SECOND`.
- Many words of the graph and document syntax, such as `NODE`, `EDGE`, `LABEL`, `MATCH` and `GRAPH`. `why-reserved` names the conflict for each.
- `TYPE` is a name everywhere except right after `CREATE [PROPERTY] GRAPH` and inside GQL graph types, where `GRAPH TYPE`, `NODE TYPE` and `EDGE TYPE` are keywords. A graph named `type` is written `"type"` there.

<!-- crossql:begin keywords -->
<!-- Generated by `crossdb-crossql-corpus render-grammar` from `crossdb/crates/crossdb-crossql/grammar/`: edit those files, not this region. -->

**Reserved words** (235): `ACYCLIC`, `ALL`, `AND`, `ANY`, `ARRAY`, `AS`, `ASC`, `ASYMMETRIC`, `AT`, `BETWEEN`, `BIGINT`, `BINARY`, `BINDING`, `BINDINGS`, `BLOB`, `BOOL`, `BOOLEAN`, `BOTH`, `BYTES`, `CALL`, `CASCADE`, `CASE`, `CAST`, `CHAR`, `CHARACTER`, `CLOB`, `COLLATE`, `COMMIT`, `CONNECTING`, `CROSS`, `CUBE`, `CURRENT_DATE`, `CURRENT_GRAPH`, `CURRENT_PROPERTY_GRAPH`, `CURRENT_TIME`, `CURRENT_TIMESTAMP`, `DATE`, `DATETIME`, `DAY`, `DEC`, `DECIMAL`, `DEFAULT`, `DELETE`, `DESC`, `DETACH`, `DIFFERENT`, `DISTINCT`, `DOCUMENT`, `DOUBLE`, `DROP`, `DURATION`, `EDGE`, `ELSE`, `END`, `ESCAPE`, `EXCEPT`, `EXISTS`, `EXTRACT`, `FALSE`, `FETCH`, `FILTER`, `FINISH`, `FLAG`, `FLOAT`, `FLOAT128`, `FLOAT16`, `FLOAT256`, `FLOAT32`, `FLOAT64`, `FOR`, `FROM`, `FULL`, `GRAPH`, `GRAPH_TABLE`, `GROUP`, `GROUPING`, `GROUPS`, `HAS`, `HAVING`, `HIERARCHY`, `HOME_GRAPH`, `HOME_PROPERTY_GRAPH`, `HOUR`, `IF`, `IGNORE`, `IN`, `INITIAL`, `INNER`, `INSERT`, `INT`, `INT128`, `INT16`, `INT256`, `INT32`, `INT64`, `INT8`, `INTEGER`, `INTERSECT`, `INTERVAL`, `IS`, `JOIN`, `JSON`, `JSON_ARRAY`, `JSON_ARRAYAGG`, `JSON_EXISTS`, `JSON_OBJECT`, `JSON_OBJECTAGG`, `JSON_QUERY`, `JSON_SCALAR`, `JSON_SERIALIZE`, `JSON_TABLE`, `JSON_VALUE`, `KEY`, `KEYS`, `LABEL`, `LABELS`, `LATERAL`, `LAX`, `LEADING`, `LEFT`, `LET`, `LIKE`, `LIKE_REGEX`, `LIMIT`, `LIST`, `LOCAL`, `LOCALTIME`, `LOCALTIMESTAMP`, `MATCH`, `MEASURES`, `MINUTE`, `MONTH`, `MULTISET`, `NATURAL`, `NESTED`, `NODE`, `NODETACH`, `NOT`, `NULL`, `NULLS`, `NUMERIC`, `OBJECT`, `OF`, `OFFSET`, `ON`, `ONE`, `OPTIONAL`, `OR`, `ORDER`, `OVERLAPS`, `OVERLAY`, `PARTITION`, `PATH`, `PATTERN`, `PERMUTE`, `PLACING`, `PRECISION`, `PROPERTY`, `RANGE`, `REAL`, `RECORD`, `RECURSIVE`, `RELATIONSHIP`, `REMOVE`, `REPEATABLE`, `RESPECT`, `RESTRICT`, `RETURN`, `RETURNING`, `RIGHT`, `ROLLBACK`, `ROLLUP`, `ROW`, `ROWS`, `SAVEPOINT`, `SCALAR`, `SECOND`, `SEEK`, `SELECT`, `SESSION`, `SET`, `SHORTEST`, `SIMILAR`, `SIMPLE`, `SKIP`, `SMALLINT`, `SOME`, `STRICT`, `STRING`, `SUBSTRING`, `SYMMETRIC`, `TABLE`, `TABLESAMPLE`, `TEXT`, `THEN`, `TIME`, `TIMESTAMP`, `TIMEZONE_HOUR`, `TIMEZONE_MINUTE`, `TO`, `TRAIL`, `TRAILING`, `TRANSACTION`, `TRIM`, `TRUE`, `TYPED`, `UBIGINT`, `UINT`, `UINT128`, `UINT16`, `UINT256`, `UINT32`, `UINT64`, `UINT8`, `UNBOUNDED`, `UNION`, `UNKNOWN`, `UNNEST`, `USE`, `USING`, `USMALLINT`, `UUID`, `VALUE`, `VALUES`, `VARBINARY`, `VARCHAR`, `VERTEX`, `WALK`, `WHEN`, `WHERE`, `WINDOW`, `WITH`, `XOR`, `YEAR`, `ZONED`.

**Non-reserved words** (151): `ABSENT`, `ACTION`, `ADD`, `AFTER`, `AGGREGATE`, `ALLOW`, `ALTER`, `ALWAYS`, `ANALYZE`, `ANCESTOR`, `ANCESTORS`, `ASCENDING`, `ASSERT`, `ATOMIC`, `BREADTH`, `BUSINESS`, `BY`, `CHAIN`, `CHARACTERISTICS`, `CHECK`, `CLOSE`, `COLUMN`, `COLUMNS`, `COMMITTED`, `COMPRESSION`, `CONDITIONAL`, `CONSTRAINT`, `COPY`, `CORRESPONDING`, `CREATE`, `CROSSQL`, `CURRENT`, `CURRENT_SCHEMA`, `CYCLE`, `DATA`, `DEFINE`, `DEPENDENCY`, `DEPTH`, `DESCENDANT`, `DESCENDANTS`, `DESCENDING`, `DESCRIBE`, `DESTINATION`, `DIALECT`, `DIRECTED`, `EDGES`, `ELEMENT`, `ELEMENTS`, `ELSEIF`, `EMPTY`, `ERROR`, `EXCLUDE`, `EXPLAIN`, `EXPORT`, `EXTEND`, `FIRST`, `FOLLOWING`, `FORBID`, `FOREIGN`, `FORK`, `FORMAT`, `FUNCTIONAL`, `GENERATED`, `GQL`, `HOME_SCHEMA`, `IDENTITY`, `INCLUDE`, `INCLUSIVE`, `INDEX`, `INTO`, `INVERTED`, `ISOLATION`, `KEEP`, `LABELED`, `LARGE`, `LAST`, `LEVEL`, `MATCHED`, `MATCHES`, `MATCH_RECOGNIZE`, `MAX`, `MERGE`, `MULTIVALUED`, `NAME`, `NAVIGATE`, `NEXT`, `NO`, `NULLABLE`, `OMIT`, `ONLY`, `ORDINALITY`, `OTHERS`, `OTHERWISE`, `OUTER`, `OVER`, `OVERWRITE`, `PARAMETER`, `PARAMETERS`, `PASSING`, `PAST`, `PATHS`, `PER`, `PERCENT`, `PIVOT`, `POLICY`, `PRECEDING`, `PRESERVE`, `PRIMARY`, `PROPERTIES`, `QUOTES`, `READ`, `REASON`, `REFERENCES`, `RELATIONSHIPS`, `RELEASE`, `RENAME`, `REPLACE`, `RESET`, `SCAN`, `SCHEMA`, `SEARCH`, `SERIALIZABLE`, `SETS`, `SHOW`, `SOURCE`, `START`, `SUBSET`, `TABLES`, `TEE`, `TEMP`, `TEMPORARY`, `TIES`, `TRUNCATE`, `TSQL`, `TYPE`, `UNCOMMITTED`, `UNCONDITIONAL`, `UNDIRECTED`, `UNIQUE`, `UNMATCHED`, `UNPIVOT`, `UPDATE`, `VARYING`, `VERSIONS`, `WITHIN`, `WITHOUT`, `WORK`, `WRAPPER`, `WRITE`, `YIELD`, `ZONE`.

<!-- crossql:end keywords -->

## Statements

A script is statements separated by `;`. Each statement is one of:

| Class | Statements |
| -- | -- |
| Queries | `SELECT`, `FROM ...`, `VALUES`, `TABLE t`, set operations, `WITH`, pipe steps, plain GQL queries |
| Data change | `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `TRUNCATE`, and GQL's `INSERT`, `SET`, `REMOVE`, `DELETE` on graphs |
| Schema | `CREATE`, `ALTER` and `DROP` for tables, indexes, property graphs and schemas |
| Transactions | `START TRANSACTION`, `COMMIT`, `ROLLBACK`, `SAVEPOINT`, `RELEASE SAVEPOINT`, `SET TRANSACTION` |
| Session | `SET SESSION DIALECT`, `SET SESSION CHARACTERISTICS`, `SET SESSION SCAN POLICY`, GQL's `SESSION SET`, `SESSION RESET`, `SESSION CLOSE` |
| Plans | `EXPLAIN [ANALYZE] statement` (see [Plans and EXPLAIN](#plans-and-explain)) |

Rule 5's declarations (functional dependencies, business keys, query paths), rule 6's declarative engine policies and security statements (`GRANT`, `DENY`) are not in CrossQL 1. Their tickets (DB 25, 26, 47, 57, 83, 103, 104) add them in a later revision.

## Queries

The SQL query core follows ISO SQL as PostgreSQL and SQLite document it: `SELECT` with `FROM`, `WHERE`, `GROUP BY` (with `ROLLUP`, `CUBE`, `GROUPING SETS`), `HAVING`, `WINDOW`; joins (`INNER`, `LEFT`, `RIGHT`, `FULL`, `CROSS`, `NATURAL`, `LATERAL`); `UNION`, `INTERSECT`, `EXCEPT` with `ALL`, `DISTINCT`, `CORRESPONDING` and `BY NAME`; `WITH [RECURSIVE]` with `SEARCH` and `CYCLE`; `ORDER BY`, `LIMIT`/`OFFSET` and `FETCH FIRST`; window functions with frames; `TABLESAMPLE`; `MATCH_RECOGNIZE`.

A query can also start with `FROM`. `FROM orders` alone returns every row of `orders`, and pipe steps can follow, as in GoogleSQL.

## Pipe syntax

`query |> step` applies a step to the whole result of the query before it. Steps chain left to right, so a query reads in the order it runs:

```sql
FROM orders AS o
|> WHERE o.status = 'late'
|> AGGREGATE COUNT(*) AS late_orders GROUP BY o.customer_id
|> ORDER BY late_orders DESC
|> LIMIT 10
```

CrossQL 1 adopts every operator of [GoogleSQL's pipe syntax](https://github.com/google/zetasql/blob/master/docs/pipe-syntax.md) with its documented meaning, except the two listed under [Dropped pipe operators](#dropped-pipe-operators). Pipe steps can follow any query. As GoogleSQL says, "A pipe operator can reference only columns from its immediate input table. Columns from earlier in the same query aren't visible."

| Step | Does |
| -- | -- |
| `SELECT list` | Replaces the columns with the list |
| `EXTEND list` | Adds computed columns, window functions included |
| `SET col = expr, ...` | Replaces the values of existing columns |
| `DROP cols` | Removes columns |
| `RENAME a AS b, ...` | Renames columns |
| `AS alias` | Gives the whole row a new table alias; earlier aliases are removed |
| `WHERE cond` | Keeps the rows where cond is true; also replaces `HAVING` and `QUALIFY` |
| `AGGREGATE items [GROUP [AND ORDER] BY keys]` | Aggregates the whole input, or per group; `ASC`/`DESC` on an item orders by it |
| `DISTINCT` | Removes duplicate rows |
| `[join type] JOIN source [ON or USING]` | Joins the input (left) with the source (right) |
| `UNION`, `INTERSECT`, `EXCEPT` | Set operations with one or more parenthesized queries |
| `RECURSIVE UNION {ALL or DISTINCT} [BY NAME] (query or subpipeline) [AS alias]` | Runs a recursive query, like `WITH RECURSIVE` |
| `ORDER BY`, `LIMIT [OFFSET]` | Sorts; limits |
| `TABLESAMPLE` | A random sample of rows |
| `WITH name AS (query), ...` | Defines common table expressions; the input passes through |
| `PIVOT`, `UNPIVOT` | Rows to columns, columns to rows |
| `MATCH_RECOGNIZE (...)` | Row pattern matching |
| `ASSERT cond [, payload, ...]` | Passes the input through if cond is true for every row; otherwise the statement fails with `CQ-PIPE-0004` |
| `DESCRIBE` | Returns the input's columns without running anything (see below) |
| `IF cond THEN (subpipeline) [ELSEIF ...] [ELSE (...)]` | Runs the first subpipeline whose condition is true; with none, passes the input through |
| `TEE [(subpipeline), ...]` | Returns each subpipeline's result, then continues with the input |
| `FORK (subpipeline), ...` | Terminal: returns each subpipeline's result |
| `FINISH` | Terminal: runs the input and returns no result |
| `CREATE [OR REPLACE] [TEMPORARY] TABLE ...` | Terminal: creates a table from the input (see [Schema definition](#schema-definition)) |
| `INSERT INTO target [(columns)]` | Terminal: inserts the input, as `INSERT INTO target [(columns)] query` does |
| `EXPORT DATA TO path FORMAT name [OVERWRITE] [COMPRESSION codec]` | Terminal: writes the input to a CrossDB FS file (see below) |

CrossQL adds its own steps, described with their models: [`MATCH` and `USE`](#graphs), [`UNNEST`](#documents), and [`ANCESTORS OF` and `DESCENDANTS OF`](#hierarchies).

**Subpipelines** are zero or more steps in parentheses, applied to the step's input: `(|> WHERE x > 1 |> SELECT x)`. `()` returns the input unchanged.

**Terminal steps** (`FORK`, `FINISH`, `CREATE TABLE`, `INSERT`, `EXPORT DATA`) must be the last step of the statement, and can't be used in a subquery (`CQ-PIPE-0005`).

**Several results.** A statement returns one or more relations, in order. `TEE` returns its subpipelines' results in the order written, then the result of the rest of the main pipeline. `FORK` returns its subpipelines' results in the order written. Every other statement returns one relation, or none (`FINISH`, data change without a result, schema statements).

**`IF` conditions** are `TRUE`, `FALSE`, a `BOOLEAN` parameter, or `NOT` of one of those (`CQ-PIPE-0006`). They are known before the statement runs, so the plan is chosen once per execution. GoogleSQL doesn't allow parameters here; CrossQL does, so a query sent from the ORM can switch steps on and off.

**`DESCRIBE`** doesn't run its input. It returns one row per input column, in order, with the columns `position INTEGER`, `name TEXT`, `type TEXT` and `model DOCUMENT` (the column's model metadata, see [Result model](#result-model)).

**`ASSERT`** fails with SQLSTATE `P0004` (`assert_failure`) and code `CQ-PIPE-0004` when the condition is `FALSE` or `NULL` for any row. The message is the payload values joined by spaces, or `assertion failed` when there is no payload.

**`EXPORT DATA`** writes the input to a file in CrossDB FS. The path is a string literal or a parameter. `FORMAT` names a file format from DB 85's list (CSV, JSON, Parquet, ORC and CrossDB's columnar format) and `COMPRESSION` a codec from DB 79's list. The binder checks both names (`CQ-PIPE-0008`), so adding a format never changes the grammar. `OVERWRITE` replaces an existing file; without it, an existing file is an error. **Planned:** until CrossDB FS (DB 127) and the file formats (DB 85) exist, `EXPORT DATA` is rejected with `CQ-PIPE-0007`.

### Dropped pipe operators

| GoogleSQL operator | Why it isn't in CrossQL 1 |
| -- | -- |
| `CALL` | It calls a table-valued function, which is user code stored in the database; rule 6 bans it |
| `WINDOW` | GoogleSQL deprecates it in favour of `EXTEND`, which takes window functions |

GoogleSQL's pipe `CREATE TABLE` options `PARTITION BY`, `CLUSTER BY` and `OPTIONS (...)`, and its pipe `INSERT` options `OR IGNORE`, `OR REPLACE`, `OR UPDATE`, `ASSERT_ROWS_MODIFIED` and `THEN RETURN`, are not in CrossQL 1 either. Partitioning is a rule 6 engine policy that comes with its ticket, and an upsert is written with `MERGE`.

## Graphs

A **property graph** in CrossQL is a mapping over normalized tables (SQL/PGQ, ISO/IEC 9075-16; not verified against the ISO text): `CREATE PROPERTY GRAPH supply NODE TABLES (...) EDGE TABLES (...)` names which tables hold nodes and edges, their keys, labels and properties. The data stays in the tables, so rule 5 holds and the mapping is rule 6's property-graph policy. DB 66 builds graphs and DB 68 GQL.

GQL's own catalog statements (`CREATE GRAPH`, graph types) are in the grammar so plain GQL parses, but the binder rejects them with `CQ-GRAPH-0003`, which points to `CREATE PROPERTY GRAPH`.

A query reads a graph in three ways:

1. **Plain GQL**: `MATCH (c:Customer)-[:SHIPS_TO]->(w:Warehouse) RETURN c.name, w.name`, with the graph chosen by `USE`, `SESSION SET GRAPH`, or the session.
2. **`GRAPH_TABLE`** in `FROM` (SQL/PGQ): `FROM GRAPH_TABLE (supply MATCH (c)-[:SHIPS_TO]->(w) COLUMNS (c.name, w.name))`.
3. **The `MATCH` pipe step**, which is CrossQL's own:

```sql
FROM orders AS o
|> WHERE o.status = 'late'
|> MATCH ON supply (c:Customer {id: o.customer_id})-[:SHIPS_TO]->(w:Warehouse)
|> SELECT o.id, w.name
```

- `MATCH` runs once per input row, like `LATERAL`. The input's columns can be used in the pattern (`o.customer_id`).
- Its output is the input columns plus one column per pattern variable, typed `NODE`, `EDGE` or `PATH`.
- A row with no match is dropped. `OPTIONAL MATCH` keeps it, with nulls for the pattern variables.
- `MATCH ON graph` names the graph for one step. `|> USE graph` sets the graph for the steps after it. `ON` wins over `USE`. With neither, the session graph is used, and with no session graph the step is `CQ-GRAPH-0002`.
- A pattern variable can't have the name of an input column or alias that the step can see (`CQ-GRAPH-0005`). Names are never shadowed silently.

### Path patterns

The pattern grammar is GQL's ([Graph patterns](#grammar-graph-patterns)). These rules are CrossQL's own where the grammar accepts more than one reading (DB 37 decisions 32 to 34). They follow GQL where GQL is known to agree, but they are not verified against the ISO/IEC 39075 text.

- **Search prefixes.** `ALL`, `ANY`, `ANY k`, `ALL SHORTEST`, `ANY SHORTEST`, `SHORTEST k` and `SHORTEST k GROUPS` keep GQL's meaning. A count `k` is a number or a parameter; a negative parameter value is an error when the statement runs. `SHORTEST` and `SHORTEST GROUP` with no count both mean `ALL SHORTEST`: every path of the least length for each pair of endpoints. So the result never depends on an arbitrary choice among paths of equal length.
- **Union and multiset alternation.** `a | b` is a path union and `a |+| b` a multiset alternation. One list can't mix them: `a | b |+| c` is `CQ-SYN-0008`, and parentheses say which is meant, as in `(a | b) |+| c`.
- **Quantifiers.** `*`, `+` and `?` are `{0,}`, `{1,}` and `{0,1}`, and `{,m}` is `{0,m}`. A lower bound above the upper bound is `CQ-GRAPH-0008`. A quantified node pattern, `(n){2}`, repeats the node as a parenthesized path of one node.
- **Unbounded quantifiers** (DB 18 decision 246). A quantifier with no upper bound (`*`, `+`, `{n,}`) must be inside a path pattern that has finitely many matches: its path pattern, or the statement's `KEEP`, has a selective search prefix (`ANY`, `ANY k`, `ANY SHORTEST`, `ALL SHORTEST`, `SHORTEST k`, `SHORTEST k GROUPS`) or a restrictive path mode (`TRAIL`, `ACYCLIC`, `SIMPLE`), or the quantifier is inside a parenthesized path with a restrictive mode. Otherwise it is `CQ-GRAPH-0009`. `ALL` alone is not selective, and a quantifier on a restrictive parenthesized path, `(ACYCLIC …)*`, is still unbounded, because each iteration is restricted but their repetition is not. GQL has a rule of this kind; this one is CrossQL's and is not verified against the ISO/IEC 39075 text.
- **Match modes** (DB 18 decision 247). With no match mode, a graph pattern is `DIFFERENT EDGES`: no edge is bound twice in one match, within a path pattern or across its path patterns. `REPEATABLE ELEMENTS` allows repeats. This follows GQL's default as we read it; it is not verified against the ISO/IEC 39075 text.
- **Evaluation order** (DB 18 decision 248). An element's `WHERE` and property map, and a parenthesized path's `WHERE`, hold while the pattern is matched; inside a quantifier they hold for each iteration, where the iteration's variables are single elements. Each path pattern's prefix then selects among its matches, by pair of end nodes; then `KEEP` applies its mode and selection to what each path pattern kept; the graph pattern's `WHERE` applies last, where a variable inside a quantifier is the list of its bindings.
- **Path counts** (DB 18 decision 249). A count parameter that is NULL or negative when the statement runs is `CQ-RUN-0022`.
- **Directions.** A property graph over tables has directed edges only: `~[ ]~` matches no edge, `<~[ ]~` reads as `<-[ ]-` and `~[ ]~>` as `-[ ]->`. A loop matches once under a pattern that allows both directions.
- **Simplified path patterns.** `-/ A B /->` is shorthand for full edge patterns. The binder rewrites it as follows, with `D` the direction of its delimiters: `-/ /->` right, `<-/ /-` left, `~/ /~` undirected, `<-/ /->` left or right, `<~/ /~` left or undirected, `~/ /~>` undirected or right, and `-/ /-` any direction:
  - A label `L` becomes the edge pattern `-[:L]->` in direction `D`, with no variable; `!L` becomes an edge labeled `!L`.
  - A direction override changes `D` for the item it marks: `<x` left, `x>` right, `~x` undirected, `<x>` left or right, `<~x` left or undirected, `~x>` undirected or right, `-x` any direction. `-x>` and `<~x>` are `CQ-GRAPH-0007`.
  - Items in a row become edges in a row, as in a full pattern: `-/ A B /->` is `-[:A]->-[:B]->`.
  - `|` and `|+|` become a path union and a multiset alternation, under the rule above.
  - `x&y` becomes one edge whose label expression is `x&y`. Each operand is a label or a negated label, with no override and no quantifier; any other operand is `CQ-GRAPH-0007`.
  - `(c)` becomes the parenthesized path `(…)` of `c`'s rewrite. `!(c)` is allowed when `c` rewrites to one edge, or to a union of single edges in one direction; it becomes one edge whose label is `!` of their labels joined by `|`. Any other `!(c)` is `CQ-GRAPH-0007`.
  - A quantifier stays on the rewritten edge or parenthesized path: `-/ A{1,3} /->` is `-[:A]->{1,3}`.

GQL's write statements (`INSERT`, `SET`, `REMOVE`, `DELETE` on nodes and edges) are accepted. They become inserts, updates and deletes on the tables the graph maps, with the same validation as SQL data change. A write the mapping can't express is a bind error.

## Documents

A `DOCUMENT` value is a JSON value stored in normalized tables and served through duality views (rule 5). CrossQL reads it with keywords, each of which maps to one plan operator.

### NAVIGATE

`doc NAVIGATE path` follows a path into a document:

```sql
FROM orders AS o
|> SELECT o.id, o.doc NAVIGATE shipping[0].zip AS TEXT AS zip
```

- The path starts at the value: no `$.`. Steps are `.name`, `.*`, `[n]`, `[n TO m]`, `[a, b]` and `[*]`, with the meaning of the same SQL/JSON path steps (not verified against the ISO text).
- A filter keeps some elements: `items[* WHERE qty > 1]`. Inside the filter, bare names are fields of the element, and `@` is the element itself, as `@` is the current item in SQL/JSON path filters: `tags[* WHERE @ = 'red']`. `@` anywhere else is `CQ-DOC-0007`.
- `LAX` is the default, as in SQL/JSON; `STRICT` right after `NAVIGATE` makes a missing member or an index out of range an error (`CQ-DOC-0001`, `CQ-DOC-0002`).
- Without `AS type`, the result is a `DOCUMENT`. `AS type` converts it to that type, as `JSON_VALUE ... RETURNING type` does (`CQ-DOC-0003` to `CQ-DOC-0005` when it can't).
- In `CAST(x AS type)`, the `AS` belongs to `CAST`. To give a path a type inside a CAST, use parentheses: `CAST((d NAVIGATE price AS TEXT) AS INT)`.

### Missing and null

A document can lack a field, or have it set to JSON `null`. CrossQL keeps SQL's one `NULL` and its three-valued logic unchanged:

- A missing path gives SQL `NULL`.
- A JSON `null` stays a `DOCUMENT` value (the JSON `null`) while you navigate. It becomes SQL `NULL` only when converted with `AS type`.
- `doc HAS path` tells the two apart. It is true when the path exists, even when its value is JSON `null`, with `JSON_EXISTS`'s meaning.

### UNNEST

The `UNNEST` step gives one row per element of an array inside a document:

```sql
FROM orders AS o
|> UNNEST o.doc NAVIGATE lines AS line WITH ORDINALITY AS n
|> SELECT o.id, n, line NAVIGATE sku AS TEXT AS sku
```

It keeps the input columns and adds the element (and its position, with `WITH ORDINALITY`). A row whose array is empty or missing is dropped; `OUTER UNNEST` keeps it, with nulls. `UNNEST (...)` in `FROM` works as in SQL.

### SQL/JSON functions

The standard functions are in CrossQL 1 with their standard meaning: `JSON_VALUE`, `JSON_QUERY`, `JSON_EXISTS`, `JSON_TABLE`, `JSON_OBJECT`, `JSON_ARRAY`, `JSON_OBJECTAGG`, `JSON_ARRAYAGG`, `JSON_SERIALIZE`, `JSON_SCALAR`, `JSON(...)` and the `IS JSON` predicate. Their paths are SQL/JSON path strings, written as a string literal or a parameter. `JSON_TABLE`'s paths, including `NESTED PATH`, are always a string literal or a parameter.

## Hierarchies

A `HIERARCHY` value is a node's position in a tree (DB 69). T-SQL's `HIERARCHYID` is an alias for it under `DIALECT TSQL` (DB 50).

```sql
FROM category AS c
|> WHERE c.name = 'Fasteners'
|> DESCENDANTS OF c.pos AS d WITH DEPTH AS lvl MAX DEPTH 3
```

| Syntax | Means |
| -- | -- |
| `\|> DESCENDANTS OF x [INCLUSIVE] AS d [WITH DEPTH AS n] [MAX DEPTH k]` | One row per descendant of x; `INCLUSIVE` adds x itself, so it gives a whole subtree |
| `\|> ANCESTORS OF x [INCLUSIVE] AS a [WITH DEPTH AS n] [MAX DEPTH k]` | One row per ancestor of x |
| `a IS DESCENDANT OF b`, `a IS ANCESTOR OF b` | Predicates |
| `LEVEL OF x` | x's depth: the root is at level 0 |

`WITH DEPTH` counts edges from the start node: a child (or parent) is at depth 1, and the start node itself, with `INCLUSIVE`, at depth 0. `MAX DEPTH k` keeps the rows up to depth k.

A negative `MAX DEPTH` is `CQ-HIER-0002`, and an operand that isn't a `HIERARCHY` is `CQ-HIER-0001`.

## Data change

`INSERT`, `UPDATE`, `DELETE`, `MERGE` and `TRUNCATE` follow ISO SQL. Every change is change-logged (rule 7), except row changes to a temporary table (see below). GQL's `INSERT`, `SET`, `REMOVE` and `DELETE` share their first keyword with SQL's statements, and the second token tells them apart.

## Schema definition

`CREATE`, `ALTER` and `DROP` cover tables, indexes, property graphs, schemas and [JSON Schemas](#json-schemas). A table is created with `CREATE TABLE name (elements)`, optionally with [table options](#key-value-tables), where the elements are columns (with `DEFAULT`, `GENERATED`, `COLLATE` and constraints) and table constraints (`PRIMARY KEY`, `UNIQUE`, `FOREIGN KEY`, `CHECK`).

### Temporary tables

`CREATE TEMPORARY TABLE` (or `TEMP`) makes a table that only its session can see. It is dropped when the session ends. It lives in the session's own temporary schema, so it can have the name of a permanent table, which it then hides for that session. PostgreSQL behaves the same way: its [CREATE TABLE](https://www.postgresql.org/docs/current/sql-createtable.html) says "identically named existing permanent tables are not chosen for new plans while the temporary table exists".

- `ON COMMIT PRESERVE ROWS` (the default) keeps its rows across transactions; `ON COMMIT DELETE ROWS` empties it at each commit. `ON COMMIT` on a table that isn't temporary is `CQ-DDL-0004`.
- Creating and dropping it are change-logged like any schema change. Changes to its rows are not: they are session scratch data that never becomes shared state. This is the one exception to rule 7 for tables.
- ISO SQL's `GLOBAL` and `LOCAL` temporary tables are not in CrossQL 1.

### CREATE OR REPLACE

`CREATE OR REPLACE [TEMPORARY] TABLE t ...` runs, in one transaction, `DROP TABLE t RESTRICT` (if t exists) and then `CREATE TABLE t ...`. If another object depends on t, such as another table's foreign key or a property graph's mapping, the statement fails with `CQ-DDL-0003` and nothing changes. t's own indexes and constraints are dropped with it. `OR REPLACE` and `IF NOT EXISTS` can't be used together.

### Rule 5 declarations

A table carries rule 5's declarations as table constraints and column options, so the catalog knows them and can check them at DDL time (DB 57, JAM-784, planned). ORM 3 (JAM-960) added them in a CrossQL 1 minor revision: every new word is non-reserved, so every statement that was valid before still is. The ORM's schema compiler emits them from the module's schema file (wiki [ORM Schema Format](ORM-Schema-Format), "Compilation").

| Clause | Kind | Declares |
| -- | -- | -- |
| `BUSINESS KEY (a, …)` | table constraint | A business key: a candidate key the business uses to name a row. It needs a unique index on the same columns. |
| `FUNCTIONAL DEPENDENCY (a, …) -> (b, …)` | table constraint | Equal values of the left columns always come with equal values of the right columns. BCNF needs the left side to be a superkey. |
| `MULTIVALUED DEPENDENCY (a, …) ->> (b, …)` | table constraint | For each value of the left columns, the right columns' values are independent of the other columns' values (Fagin 1977). 4NF needs the left side to be a superkey. |
| `JOIN DEPENDENCY (a, …), (b, …)[, …]` | table constraint | The table is the join of its projections on the listed components, at least two of them. 5NF needs it to be implied by the candidate keys (Fagin 1979). |
| `PATH name (a, …)` | table constraint | A declared query path. It needs an index whose leading columns are its columns. |
| `PATH name (a, …) ALLOW SCAN '…'` | table constraint | A declared query path that may be answered by a full scan, with the written reason (DB 46). See [Scan policy](#scan-policy). |
| `NULLABLE REASON '…'` | column option | Why a nullable column is not in a subtype table. |
| `ATOMIC REASON '…'` | column option | Why a `JSON`, `DOCUMENT` or list-like column holds one fact: a payload kept verbatim as received. |

- Each table constraint may be named with `CONSTRAINT name`, and added with `ALTER TABLE … ADD`, like any other constraint.
- `->` and `->>` are the touching tokens `-` `>` and `-` `>` `>`, as in graph arrows; a space inside them is `CQ-SYN-0003`.
- `PATH` is already reserved (a type name), so a table element starting with `PATH` is never a column. `QUERY PATH` was considered and refused, because `query PATH` already reads as a column named `query` of type `PATH`.
- `ALLOW SCAN` (DB 46, JAM-773) added the non-reserved words `ALLOW` and `SCAN`. The reason is a character string literal; an empty one is accepted by the grammar, and DB 57 decides whether to refuse it.
- What the engine does with each declaration (storing it, the DDL-time BCNF check and its errors, `VERIFY DEPENDENCIES`) is specified by DB 57. Until then, the grammar accepts the clauses and nothing checks them.

### JSON Schemas

DB 18 (JAM-745) adds JSON Schema Draft 2020-12 ([Core](https://json-schema.org/draft/2020-12/json-schema-core), [Validation](https://json-schema.org/draft/2020-12/json-schema-validation)) to CrossQL 1 as a minor revision. `JSON` and `SCHEMA` were already keywords, so every statement that was valid before still is.

- `CREATE JSON SCHEMA [IF NOT EXISTS] 'text'` registers a schema in the catalog (decisions 217 and 226). The text is the schema's JSON. Its `$id`, without an empty fragment, is its name and must be an absolute URI. The catalog checks the schema against its meta-schema, with `$ref`s resolved against the bundled 2020-12 meta-schemas and the schemas already registered; nothing is fetched over a network. An invalid schema is `CQ-DDL-0006`; a `$id` that is already registered is `CQ-DDL-0007`, unless `IF NOT EXISTS` is given.
- `JSON SCHEMA '<$id>'` is a column constraint for a `DOCUMENT` or `JSON` column (decisions 210 and 227). On any other type it is `CQ-DDL-0009`, and a `$id` that isn't registered is `CQ-NAME-0006`. Every `INSERT` and `UPDATE` checks each non-NULL value of the column against the schema; a value that doesn't match fails the statement with `CQ-DML-0009` (23514), and the statement changes nothing. NULL is not checked, as for `CHECK`.
- `DROP JSON SCHEMA [IF EXISTS] '<$id>'` removes a schema. An unknown `$id` is `CQ-NAME-0006`, unless `IF EXISTS` is given. A schema that a column declares can't be dropped: `CQ-DDL-0008`.
- `JSON_SCHEMA_VALID(s, v)` returns whether the `DOCUMENT` or `JSON` value `v` matches the schema `s` (decision 228): true or false, or NULL when either argument is NULL. When `s` starts with `{` (after white space), it is the schema's JSON text; otherwise it is a registered `$id`. An invalid or unknown schema is `CQ-DDL-0006`. A stored filter can't use it until its rule 19 conditions are met.

### Key-value tables

DB 18 (JAM-745) adds table options to CrossQL 1 as a minor revision: `CREATE TABLE t (elements) WITH (MODEL = KEY_VALUE)` makes a **key-value table** (decisions 53, 236 and 253 to 256). `WITH` was already a keyword. `MODEL`, `RELATIONAL` and `KEY_VALUE` are not keywords: the grammar reads `WITH (name = name, …)` and the binder checks the words, matched as identifiers (so `model = key_value` is the same).

- `WITH` comes after the element list and before `ON COMMIT`, in the pipe `CREATE TABLE` too.
- The options are `MODEL`, given at most once: `RELATIONAL` (the default, the same as no `WITH`), `KEY_VALUE` or `WIDE_COLUMN` ([wide-column tables](#wide-column-tables)); and `MAX_VERSIONS`, on a wide-column table only. Any other option name or model, or a repeated option, is `CQ-DDL-0011` (22023). An option's value is a name or, for `MAX_VERSIONS`, an unsigned number.
- A key-value table's rows are stored in one B+tree clustered by its primary key, with no UID and no Locator entry (wiki [CrossDB Storage Format](CrossDB-Storage-Format), leaf kind 7). So it has only its key and its values (decision 252): it needs a `PRIMARY KEY`, and a `UNIQUE` constraint or `BUSINESS KEY` on other columns than the primary key's, a `CREATE INDEX` on it, and its use as a vertex or edge table of a property graph are `CQ-DDL-0010` (42P16). An `ALTER TABLE` that would break these rules is refused the same way. `CHECK`, `NOT NULL`, `JSON SCHEMA` and foreign keys from the table are allowed.
- It is queried with the ordinary forms (decision 236): `FROM kv |> WHERE k = $1` is a get and a key-range `WHERE` is a scan, both read through the primary key [access path](#access-paths). `INSERT`, `UPDATE` and `DELETE` work as on any table. A put that inserts or replaces in one step comes with the pipe `UPSERT` step (JAM-1057, planned).
- The storage is `crossdb-table`'s `KvTable` (wiki CrossDB Architecture, "Key-value tables"). The executor's in-memory tables run a key-value table like any table; running the executor on `crossdb-table`'s durable storage is planned.

### Wide-column tables

DB 18 (JAM-745) adds **wide-column tables** (column families) to CrossQL 1 as a minor revision (decisions 54 and 257 to 268). A wide-column table is an ordinary `CREATE TABLE` with `WITH (MODEL = WIDE_COLUMN)`:

```
CREATE TABLE metrics (host TEXT, metric TEXT, taken TIMESTAMP, reading BIGINT,
                      PRIMARY KEY (host, metric, taken DESC))
  WITH (MODEL = WIDE_COLUMN, MAX_VERSIONS = 3)
```

- **Key order.** `PRIMARY KEY (…)` takes `ASC` or `DESC` after each column, on every table, as `CREATE INDEX` does (decision 258). `ASC` is the default.
- **Shape.** The primary key is one or more row-key columns, then one qualifier column, then one version column sorted `DESC`, and the table has exactly one other column, the value, of any type (decision 259). The version column is a `TIMESTAMP` or `TIMESTAMP WITH TIME ZONE` that the application supplies on `INSERT`; the engine reads no clock for it (decision 264). A table of another shape is `CQ-DDL-0010` (42P16).
- **Storage.** Its cells are stored as a key-value table's rows (leaf kind 7, no UID, no Locator entry; decision 260), so one (row key, qualifier)'s cells are contiguous, newest first. It has the same limits as a key-value table, with the same code: no index, no `UNIQUE` or business key beyond the primary key, no property-graph use (decision 261).
- **Retention.** `MAX_VERSIONS = n` (1 to 4294967295) keeps at most n cells per (row key, qualifier): an `INSERT` that leaves more deletes the oldest in the same statement, a new cell that is itself among the oldest included (decision 263). `MAX_VERSIONS` on another model, or a count out of range, is `CQ-DDL-0011` (22023). Retention by age is planned with the retention policy (CLAUDE.md rule 6's declarative policies), since it needs a clock.
- **Reads.** The pipe step `|> VERSIONS n` keeps the newest n cells of each (row key, qualifier) (decision 262). `VERSIONS` is a non-reserved word. Its input is the table, with only `WHERE` steps before it, for example `FROM metrics |> WHERE host = 'h1' |> VERSIONS 1` (decision 265); any other input is `CQ-PIPE-0009` (42601). n is an integer expression evaluated once, as `LIMIT`'s count is: a negative n is `CQ-RUN-0016` (2201W), 0 keeps no cell and `NULL` keeps every cell (decisions 266 and 268). It means `ROW_NUMBER() OVER (PARTITION BY` the row key and qualifier `ORDER BY` the version `DESC) <= n`, and the binder plans it so (decision 267); a `WHERE` on the row key before it is still read through the primary key [access path](#access-paths).

### Path and inverted indexes

DB 18 (JAM-745) adds two kinds of index on a `DOCUMENT` or `JSON` column to CrossQL 1 as a minor revision (decisions 278, 279, 284 and 285). `PATH` was already a keyword; `INVERTED` is a new non-reserved word, so every statement that was valid before still is.

```
CREATE INDEX orders_sku ON orders (doc PATH '$.lines[*].sku' AS TEXT, id DESC)
CREATE INVERTED INDEX orders_doc ON orders (doc)
```

- **Path key part.** In `CREATE [UNIQUE] INDEX`, a key part may be `column PATH 'path' AS type [ASC | DESC]`. The index then keys each row on the values the SQL/JSON path finds in the column, one entry per distinct value, as wiki [CrossDB Architecture](CrossDB-Architecture#path-indexes-db-18) describes: a NULL document, a path that finds nothing and JSON `null` items give no entry, and an item the type can't hold fails the write. An index has at most one path part, in any position among its column parts.
- **Inverted index.** `CREATE INVERTED INDEX [IF NOT EXISTS] i ON t (column)` keys each row on every leaf of the document as (path, value), as wiki [CrossDB Architecture](CrossDB-Architecture#inverted-indexes-db-18) describes. It takes one column, no `ASC` or `DESC` and no `UNIQUE`.
- **Checks.** The column of a path part or an inverted index must be `DOCUMENT` or `JSON`; a second path part, and a path part's type that can't be a key (`JSON`, `DOCUMENT`, or an array, multiset or row of them), are also `CQ-DDL-0012` (42P16). A path's text is parsed when the index is bound, and a path that doesn't parse is `CQ-JSON-0003` (42601), as it is at run time.
- **Catalog and IR.** The catalog's index records the path part (its position, column, path text, type and order) or the inverted column. The IR's `CreateIndex` prints a path part as its key text and an inverted index with the `inverted` flag (wiki [CrossDB IR Text Format](CrossDB-IR-Text-Format)).
- **Reads.** Which predicates the planner reads through these indexes is in [Access paths](#access-paths).

### The pipe CREATE TABLE

`query |> CREATE [OR REPLACE] [TEMPORARY] TABLE [IF NOT EXISTS] t [(elements)] [WITH (options)] [ON COMMIT ...]` creates t and fills it with the query's rows. The columns come from the input. The optional list declares, for input columns, the stored type and column options, and adds table constraints; each column it lists must be an input column (`CQ-DDL-0005`), and its values are assigned as `INSERT` assigns them. The new table follows rule 5 like any other.

## Transactions and sessions

`START TRANSACTION` with isolation level and access mode, `COMMIT [AND [NO] CHAIN]`, `ROLLBACK [TO SAVEPOINT]`, `SAVEPOINT` and `RELEASE SAVEPOINT` follow ISO SQL. GQL's `START TRANSACTION`, `COMMIT` and `ROLLBACK` forms after a GQL statement are accepted too. DB 28 to DB 34 build transactions.

`SET SESSION SCAN POLICY FORBID | ALLOW` sets the session's [scan policy](#scan-policy). Every session starts with `FORBID`.

## Plans and EXPLAIN

DB 46 (JAM-773) built CrossDB's first physical planning step, the **access-path planner**, in `crossdb/crates/crossdb-opt`. It takes a statement's logical IR ([CrossDB IR Text Format](CrossDB-IR-Text-Format)) and the catalog, and decides how each table is read: a full scan, an index seek or an index range. `EXPLAIN` shows what it decided, and the scan policy refuses full scans. It is rule-based: the choices below are fixed rules, with no statistics or costs. DB 40 (JAM-767, planned) replaces them with costed choices and join ordering, and DB 41 (JAM-768, planned) runs the plan (DB 46 decisions 1, 13 and 17).

### EXPLAIN

`EXPLAIN statement` binds, lowers and plans the statement without running it, and returns its plan as a relation in the [`crossdb-plan/2`](CrossDB-Plan-Format) format: one row per plan node, with the operator, the table, the access, the index, the seek columns, the predicate and what the scan policy does with it. The form follows PostgreSQL's `EXPLAIN [ANALYZE] statement` ([PostgreSQL, EXPLAIN](https://www.postgresql.org/docs/current/sql-explain.html)); PostgreSQL's parenthesized option list is not in CrossQL 1 (DB 46 decision 2).

- Any statement can be explained, including schema, transaction and session statements, which give one row per IR node and read no table (DB 46 decision 31).
- `EXPLAIN` never refuses a plan because of the scan policy: a full scan FORBID would refuse shows `scan_check` `refused` (DB 46 decision 28).
- `EXPLAIN ANALYZE statement` is accepted by the grammar and refused by the binder with `CQ-PLAN-0003` until DB 46b (JAM-1057, planned) runs the statement and fills `actual_rows` (DB 46 decision 3).
- `EXPLAIN EXPLAIN …` is `CQ-PLAN-0004` (DB 46 decision 18).
- `EXPLAIN`, `ANALYZE` and the words of the scan policy are non-reserved.

The same rows are available without SQL: the Rust plan API in `crossdb-opt` returns them for a lowered statement, and the C ABI call `crossdb_explain` (planned, DB 27, JAM-754) will return them as an ordinary result batch for `CrossDBCommand.ExplainAsync` (DB 54) (DB 46 decision 10).

### Access paths

The planner reads each `Scan` node, and each element table a graph `Match` reads, through one **access path** (DB 46 decision 13).

**Candidates.** A table's candidates are its indexes (in creation order), its primary key and each of its `UNIQUE` constraints. A key is read as a unique ascending index on its columns in key order; it is named by its constraint name, or `PRIMARY KEY` or `UNIQUE (a, b)` when it has none (DB 46 decision 25). A business key or a `PATH` is not a candidate by itself: rule 5 requires an index for it.

**Conjuncts.** The predicates that can restrict a read are split at `and` into conjuncts. A conjunct reaches a `Scan` from:

- a `Filter` above it, through any number of `Filter` and `Project` nodes, through either input of an inner or cross `Join`, through the left input of a `Left`, `Semi` or `Anti` join, the right input of a `Right` join, the left input of an `Apply`, and the input of a `Match` that isn't optional;
- the `on` of an inner or cross `Join` above it on the same path, and the `on` of a `Left`, `Semi` or `Anti` (`Right`) join to its right (left) input.

A conjunct passes into an input only when every column it names is an output of that input or a known column (below), so it never passes a `Project` that renames or computes the column. No conjunct passes a `Limit`, `Sample`, `Aggregate`, `Window`, `Distinct`, `Sort`, set operation, the right input of an `Apply`, or the null-supplying side of an outer join from above, because restricting the read there could change the result.

**Usable conjuncts.** A conjunct is usable for a read of table `t` when it is one of:

- `eq(c, v)` or `eq(v, c)`: an **equality**;
- `lt`, `le`, `gt` or `ge` between `c` and `v`, in either order, or `between(c, v1, v2)`: a **range**;

where `c` is a column of this read of `t`, and `v` is a **value known before the read**: a constant, a parameter, a **known column**, or `cast(…)` of one of these. The known columns are the outputs of an `Apply`'s left input (for reads in its right input), of a `Match`'s input (for its element tables), and of the outer input of a join planned as an index nested-loop join (for its inner input). Any other form, such as a function of `c`, `or`, `in`, `like` or `collate`, is not usable; it is still evaluated, by its `Filter`. A `v` that names columns of another input of a join makes the read a **lookup**: the join becomes an `IndexNestedLoopJoin` with this read as its inner side. A `v` that names an `Apply`'s outer columns makes the read a lookup per outer row.

**Document conjuncts** (DB 18, JAM-745, decisions 280, 282, 287 and 288). A [path or inverted index](#path-and-inverted-indexes) is a candidate only for these conjuncts on its document column `d`; it is never read for its order (`index-scan`):

- `JSON_EXISTS(d, 'P ? (@ op lit)')` or `JSON_EXISTS(d, 'P ? (lit op @)')`, where `op` is `==`, `<`, `<=`, `>` or `>=` and `lit` is a string, number or boolean literal. On a path index, `P` must be the index's path in the same mode (`lax` or `strict`) and `lit` of the JSON kind of the index's type; the conjunct is an equality for `==` and a range otherwise, widened to include its bound, because converting `lit` to the index's type may round it. On an inverted index, `P` is any chain of member and `[*]` steps; the read seeks every stored path `P` can match ([CrossDB Plan Format, "Inverted index seeks"](CrossDB-Plan-Format#inverted-index-seeks)), and is not used when there are more than 64. A boolean is sought only by `==`, and a numeric range seeks both the exact and the floating-point keys; for a range bounded by a number of more than 38 digits, which no exact key can bound, the executor reads every row and the `Filter` decides.
- `JSON_VALUE(d, 'P' RETURNING T) op v`, in either order, with `op` one of `eq`, `lt`, `le`, `gt`, `ge`, on a path index whose path is `P`, with no wildcard, and whose type is `T`; `v` is a value known before the read. When `T` is a text type, `v` must be a constant or a parameter.

The index isn't used for a `JSON_EXISTS` with `ERROR ON ERROR`, a `JSON_VALUE` with an `ON EMPTY` or `ON ERROR` other than `NULL ON …`, or a `PASSING` clause. A document conjunct matches the index's document key part as one column, and is still evaluated by its `Filter`.

**Choice.** For each candidate, the planner takes the longest prefix of its columns that each have a usable equality, and then, on the next column, a usable range if there is one. A candidate with no matched column is not used. Among the rest, the planner chooses the one with the most matched columns, then, on a tie, a path index before an inverted index (decision 288), then the most equalities, then a unique one, then the first in candidate order. The access is `index-seek` with only equalities and `index-range` with a range. With no candidate, it is `full-scan`.

**Joins.** For a `Join`, the planner considers the right input as the inner side, then, for an inner or cross join, the left input. A side can be the inner side when its read would be a lookup on the other input's columns. Of the sides that can, the planner takes the first whose outer input isn't a full scan, or else the first. The inner side's path from the join down to its `Scan` may pass only `Filter` and `Project` nodes. A `Left` join's inner side can only be its right input, a `Right` join's only its left, and a `Full` join gets no lookup. A join with no lookup stays a `Join`, and both inputs are planned on their own.

**Join chains** (DB 42, JAM-769, decision 26). A chain of three or more inner and cross joins (nested inner and cross `Join` nodes), or a cross join whose two inputs a conjunct from above links by an equality, is planned as a whole instead. The chain is flattened into its inputs, and its `on` conjuncts and the conjuncts that reach it are pooled. The planner starts with an input whose read isn't a `full-scan`, or failing that one a conjunct restricts, or failing that the first. It then adds one input at a time: among the inputs an equality links to those already joined (`eq(a, b)` with `a` over the joined inputs and `b` over the next, each side naming at least one of its own columns), the first it can read as a lookup, or else the first; when no input is linked, the next in written order, a cross product. Each join applies the pooled conjuncts whose columns the two inputs first provide; its equalities between the two inputs are its hash-join keys, and with a lookup the input is read through an index seek per row of the joins so far. The `Filter` above the chain still applies every conjunct. The planner estimates no costs: cost-based join order is deferred to the final phase (rule 20). Other joins are planned two at a time, as above.

**Scan filters** (DB 42, JAM-769, decision 25). Every conjunct that reaches a `Scan` and names only its columns and known columns, whether usable or not (an `in`, an `or`, a function of a column), is also applied as the table is read, so fewer rows reach the joins above. The `Filter` above still applies it, so the result is the same; an error the conjunct raises can be raised earlier than the `Filter` would raise it, on a row that a join above would have discarded, as a planner that pushes conditions down may do. Scan filters are not shown in the plan's rows.

**Order** (DB 42, JAM-769, decisions 1 and 17). The planner records the order each node delivers its rows in, as a list of columns, each with a direction and a NULL placement, compared under the column's collation:

- an `index-seek`, `index-range` or `index-scan` delivers its index's columns, ascending with NULLs first, up to the first index column the `Scan` doesn't output; a `full-scan` delivers no order;
- a `Sort` delivers its keys; a `Filter` delivers its input's order; a `Project` delivers its input's order up to the first column it doesn't pass through unchanged;
- a `MergeJoin` of kind inner, left, semi or anti delivers its left input's order; a `SortedAggregate` delivers its input's order up to the first column that isn't a grouping column;
- every other node delivers no order.

**Merge joins.** A `Join` that gets no lookup becomes a `MergeJoin` when every conjunct of its `on` of the form `eq(a, b)`, with `a` a column of one input and `b` a column of the other, of the same type and collation, can be lined up with the start of both inputs' orders: for some order of these pairs, the left input's order starts with their left columns and the right input's order with their right columns, in the same direction and NULL placement pair by pair. There must be at least one pair; the other conjuncts are tested on each pair of rows. Before planning the inputs, the planner looks at each input whose path down to its `Scan` passes only `Filter` and `Project` nodes: where that `Scan` would be a `full-scan`, it may be read as an `index-scan` of one of its candidates instead, and an index seek or range keeps its own order. The planner takes the first pairing, trying the left input's options and then the right's in candidate order, under which both inputs are ordered on the pairs, and reads those tables that way. A cross join and a join with no such pairing stay a `Join`, run as a hash join.

**Sorted aggregation.** An `Aggregate` with grouping columns and no grouping sets becomes a `SortedAggregate` when its input's order starts with all its grouping columns, in any order of them. Before planning the input, the planner gives it the first candidate order of the same kind as for a merge join under which this holds, reading a `full-scan` as an `index-scan` where that makes it hold. Any other `Aggregate` stays one, run as a hash aggregation.

An `index-scan` still reads the whole table, so `SCAN POLICY FORBID` refuses it as it refuses a `full-scan` (see [Scan policy](#scan-policy)).

**Graphs.** A `Match` reads its pattern's elements in order, and each element's element tables are planned like tables (DB 46 decision 15). A label expression selects the element tables whose labels satisfy it; an element with no label reads every node table or every edge table.

- The **first node** of each path pattern is read with the conjuncts of its element filter and the `Match`'s filter, where a property is its element table's column (`member<T>(n, 'p')` with `p` mapped to a column) and a value known before the read may also name the `Match`'s input columns.
- An **edge** after a node is a lookup on its endpoint columns for that node: the source columns for `-[ ]->`, the destination columns for `<-[ ]-`, and both, as two `ElementScan` rows, for an edge searched in either direction.
- A **node** after an edge, or after another node, is a lookup on its element table's key columns.
- If the first node gets no seek but the last node of the path does, the path is read from its last element back to its first instead.
- An alternation's branches are each read from the element before them, and the element after an alternation is read as if it followed the alternation's first branch. A quantified edge is read like an edge, once per hop; a parenthesized pattern's filter joins the `Match`'s filter.

Document paths, hierarchy steps, `JSON_TABLE` and `UNNEST` work on the rows their input gives, so they read through their input's access paths.

### Scan policy

Rule 5 says no API query does a full table scan. The **scan policy** enforces it in the engine (DB 46 decisions 6, 7 and 14):

- `SET SESSION SCAN POLICY FORBID` (the default for every session) refuses to run a statement whose plan reads a permanent table with a `full-scan`, unless an exempt path allows it. The error is `CQ-PLAN-0001`, SQLSTATE `42Z01`; its message names the table and the columns an index would need (the read's equality columns, or "no column is restricted"). It is raised when the statement is planned, before anything runs.
- `SET SESSION SCAN POLICY ALLOW` lets full scans run. Tools and migrations opt out explicitly.
- Temporary tables, `VALUES`, `WorkTable` and table functions are not checked.
- **Exempt paths.** `PATH name (a, …) ALLOW SCAN 'reason'` allows a full scan of its table when the read has a usable equality on every column of the path. `EXPLAIN` shows `scan_check` `exempt` and `exemption` `name: reason`. The ORM's schema language gets the matching syntax in ORM 4 (JAM-961) (DB 46 decision 22).

### Plan metrics

The planner records these in a DB 11 metrics registry (DB 46 decision 12):

| Metric | Kind | Labels |
| -- | -- | -- |
| `crossql.plan.duration` | histogram, in nanoseconds | `kind`: the statement kind |
| `crossql.plan.refused` | counter | `table` |
| `crossql.plan.exempt` | counter | `table`, `path` |
| `crossql.plan.explain` | counter | |

## Types and conversions

The [type names](#grammar-types) are the syntax. DB 23 (JAM-750) defines the type system: each type's values and ranges, its type code and its two encodings, on [CrossDB Storage Format, "Values and types"](CrossDB-Storage-Format#values-and-types-db-23). CrossQL accepts the ISO SQL names, GQL's names (such as `INT32`, `FLOAT64`, `ZONED DATETIME`, `DURATION`) so plain GQL parses, and its own model types. Every type has one **canonical name**, width-explicit where the type has a width; the other names are aliases for it.

| Canonical name | Aliases | Holds |
| -- | -- | -- |
| `BOOLEAN` | `BOOL` | true or false |
| `INT8`, `INT16`, `INT32`, `INT64`, `INT128`, `INT256` | `SMALLINT` = `INT16`; `INTEGER`, `INT` = `INT32`; `BIGINT` = `INT64` | signed integers of that many bits |
| `UINT8`, `UINT16`, `UINT32`, `UINT64`, `UINT128`, `UINT256` | `USMALLINT` = `UINT16`; `UINT` = `UINT32`; `UBIGINT` = `UINT64` | unsigned integers of that many bits |
| `DECIMAL(p, s)` | `DEC`, `NUMERIC` | exact decimals: up to p digits (1 to 38), s of them after the point (0 to p); `DECIMAL` alone is `DECIMAL(38, 0)` and `DECIMAL(p)` is `DECIMAL(p, 0)` |
| `FLOAT16`, `FLOAT32`, `FLOAT64`, `FLOAT128`, `FLOAT256` | `REAL` = `FLOAT32`; `DOUBLE PRECISION`, `DOUBLE`, `FLOAT` = `FLOAT64`; `FLOAT(p)` is `FLOAT32` for p 1 to 24 and `FLOAT64` for 25 to 53, as in PostgreSQL ([Floating-Point Types](https://www.postgresql.org/docs/current/datatype-numeric.html#DATATYPE-FLOAT)), `FLOAT128` for 54 to 113 and `FLOAT256` for 114 to 237 | IEEE 754 binary floating point, binary16 to binary256 |
| `TEXT` | `VARCHAR(n)`, `CHARACTER VARYING(n)`, `CHAR(n)`, `CHARACTER(n)`, `CHARACTER LARGE OBJECT`, `CLOB`, `STRING(n)` | Unicode text; `(n)` limits the length in characters; `CHAR(n)` pads with spaces to n on assignment, as the SQL standard's fixed-length strings do |
| `BINARY` | `BINARY(n)`, `BINARY VARYING(n)`, `VARBINARY(n)`, `BINARY LARGE OBJECT`, `BLOB`, `BYTES(n)` | bytes; `(n)` limits the length |
| `DATE` | | a calendar date, 0001-01-01 to 9999-12-31 |
| `TIME` | `TIME WITHOUT TIME ZONE`, `LOCAL TIME` | a time of day, to 100 ns |
| `TIME WITH TIME ZONE` | `ZONED TIME` | a time of day and its UTC offset |
| `TIMESTAMP` | `TIMESTAMP WITHOUT TIME ZONE`, `LOCAL DATETIME`, `DATETIME` | a date and time of day, to 100 ns |
| `TIMESTAMP WITH TIME ZONE` | `ZONED DATETIME` | an instant and the UTC offset it was given with; values are equal when they are the same instant |
| `INTERVAL YEAR TO MONTH` | `INTERVAL YEAR`, `INTERVAL MONTH`, `DURATION(YEAR TO MONTH)` | a number of months |
| `INTERVAL DAY TO SECOND` | every other `INTERVAL` qualifier (`DAY`, `HOUR TO MINUTE`, …), `INTERVAL` alone, `DURATION(DAY TO SECOND)` | a duration in 100 ns ticks |
| `UUID` | | a UUID; CrossDB generates version 7 (RFC 9562) |
| `JSON` | | a JSON text kept exactly as it was received |
| `DOCUMENT` | | a parsed JSON value, stored in binary (DB 62's duality views serve documents from normalized tables, rule 5) |
| `HIERARCHY` | `HIERARCHYID` under `DIALECT TSQL` (DB 50) | a node's position in a tree (an ORDPATH label) |
| `NODE`, `EDGE` | `VERTEX` = `NODE`; `RELATIONSHIP` = `EDGE` | a graph element, with its identity: graph, label and key |
| `PATH` | | a graph path: nodes and edges in order |
| `ARRAY` | `LIST<T>`, `T ARRAY[n]` | an ordered list of values of one type |
| `MULTISET` | | an unordered collection of values of one type |
| `ROW(name type, …)` | | a value with named, typed fields |
| `RECORD` | | a value with any named fields (GQL's open record type) |
| `ANY` | | a value of any type, with its type |

`ARRAY`, `MULTISET`, `ROW`, `RECORD`, `ANY`, `PATH` and `DOCUMENT` are values only: they appear in results, parameters and expressions, but a table column can't have one of these types (rule 5). The exception is a `DOCUMENT` or `JSON` column that keeps a payload verbatim as received, with a written reason.

**.NET types.** The C ABI (DB 27) and the `ADO.NET` provider (DB 54) hand values to .NET as these types. Where .NET has no type that holds every value, Crossdock has its own `readonly struct` in `Crossdock.Infrastructure.Types` (`src/Crossdock.Infrastructure/Types/`), tested against the Rust golden files (`tests/Crossdock.Tests/Types/CrossDbVectorTests.cs`).

| CrossDB type | .NET type | Notes |
| -- | -- | -- |
| `BOOLEAN` | `bool` | |
| `INT8`, `INT16`, `INT32`, `INT64`, `INT128` | `sbyte`, `short`, `int`, `long`, `Int128` | |
| `UINT8`, `UINT16`, `UINT32`, `UINT64`, `UINT128` | `byte`, `ushort`, `uint`, `ulong`, `UInt128` | |
| `INT256`, `UINT256` | `Int256`, `UInt256` | Crossdock's own; .NET has no 256-bit integer |
| `DECIMAL(p, s)` | `ExactDecimal` | Crossdock's own: an `Int128` coefficient and a scale, 38 digits. `System.Decimal` holds a 96-bit integer, 28 or 29 digits ([Decimal](https://learn.microsoft.com/en-us/dotnet/api/system.decimal)), so it is an explicit conversion that throws when the value has no exact `decimal` form |
| `FLOAT16`, `FLOAT32`, `FLOAT64` | `Half`, `float`, `double` | every bit kept, NaN payloads included |
| `FLOAT128`, `FLOAT256` | `Float128`, `Float256` | Crossdock's own IEEE 754 binary128 and binary256 |
| `TEXT` | `string` | |
| `BINARY` | `byte[]` | |
| `DATE` | `DateOnly` | the same range, 0001 to 9999 |
| `TIME` | `TimeOnly` | the same 100 ns ticks |
| `TIME WITH TIME ZONE` | `TimeWithTimeZone` | Crossdock's own: a `TimeOnly` and an offset in minutes |
| `TIMESTAMP` | `DateTime` | the same 100 ns ticks |
| `TIMESTAMP WITH TIME ZONE` | `DateTimeOffset` | the instant and its offset |
| `INTERVAL YEAR TO MONTH` | `IntervalYearToMonth` | Crossdock's own: a number of months |
| `INTERVAL DAY TO SECOND` | `TimeSpan` | the same 100 ns ticks |
| `UUID` | `Guid` | the key's byte order is `Guid.ToByteArray(bigEndian: true)` ([ToByteArray](https://learn.microsoft.com/en-us/dotnet/api/system.guid.tobytearray)); version 7 values from `Crossdock.Infrastructure.Keys.UuidV7` sort in the same order as CrossDB's |
| `HIERARCHY` | `Hierarchy` | Crossdock's own ORDPATH label |
| `JSON` | `string` | the text as received |
| `DOCUMENT`, `NODE`, `EDGE`, `PATH`, `ARRAY`, `MULTISET`, `ROW`, `RECORD`, `ANY` | not mapped yet | values only (rule 5); their .NET shapes are designed in DB 27 and DB 54 |

**Implicit conversions** happen only within a type family:

- numbers widen to numbers (exact to exact, exact to approximate);
- character strings to character strings;
- datetimes as the standard's assignment rules allow.

A **string literal with no type of its own takes the type its context needs**, as in PostgreSQL ([Type Conversion, Overview](https://www.postgresql.org/docs/current/typeconv-overview.html): "the placeholder type `unknown` is assigned initially, to be resolved in later stages"): in `qty = '5'`, `'5'` is read as `qty`'s type, and a malformed literal is `CQ-RUN-0003`. Any other mix, such as a `TEXT` column compared with an `INTEGER` column, is `CQ-TYPE-0001` and needs a `CAST`. SQLite converts more freely by column affinity; the tests where that gives different results are listed as known differences in DB 167a.

**Comparing model values:**

- `JSON` values compare as their text. Two `DOCUMENT` values are equal when they are the same JSON value: objects as unordered sets of members, arrays in order, numbers by numeric value, strings by code points. So `=`, `<>`, `DISTINCT`, `GROUP BY` and set operations work on documents. `<`, `>` and `ORDER BY` on a `DOCUMENT` are `CQ-TYPE-0001`; order by a typed path instead.
- Two `NODE` or `EDGE` values are equal when they have the same identity (graph, label, key). Two rows that reach the same node hold equal values.

## Name resolution

- Unquoted names compare case-insensitively, quoted names exactly (see [Identifiers and case](#identifiers-and-case)).
- In a pipe query, a step sees the columns and aliases of its input only, as GoogleSQL specifies.
- A `MATCH` step's pattern variables can't reuse a visible name (`CQ-GRAPH-0005`).
- Inside a NAVIGATE filter, bare names are fields of the current element, and `@` is the element.
- Under `DIALECT GQL`, `"x"` is a string in a value expression (where it isn't followed by `.` or `(`), and an identifier in name positions: labels, property keys, graph names, after `AS`, and variable declarations. A variable with special characters is written with backticks. Not verified against the ISO text.

## Result model

**A statement returns relations: rows of typed values.** One query can mix models, and its result is still one relation, whose values can be graph elements or documents next to ordinary columns:

| Column | Type | Model metadata |
| -- | -- | -- |
| `order_id` | `BIGINT` | |
| `ship_to` | `DOCUMENT` | the document's shape |
| `route` | `PATH` | graph `supply`, labels |

- **R1, self-describing schema:** every result column carries its type and its model metadata: the graph name and the pattern's labels for `NODE`, `EDGE` and `PATH`, and the declared or inferred shape for `DOCUMENT` (DB 62). Clients read it; nothing is guessed from text.
- **R4, identity for graph values:** `NODE` and `EDGE` values carry a stable identity (graph, label, key), so equal nodes compare equal, and the wire protocol (DB 51) can send each node once.
- **R7, model-native queries stay relations:** a plain GQL query, a document-only query or a hierarchy query still returns a relation, for example one `DOCUMENT` column.

A statement with `TEE` or `FORK` returns several relations, in order (see [Pipe syntax](#pipe-syntax)). The wire protocol's requirements (large values by handle, typed column batches) are on DB 51. The front end's views come with OBS 86.

## Error model

Every CrossQL error carries:

- a **SQLSTATE**, the standard five-character code, so drivers and the ORM behave normally;
- a **CrossQL code**, `CQ-<AREA>-<NNNN>`, from the [error catalogue](#error-catalogue). A code is never reused or renumbered once merged;
- the **span**, `line:column` to `line:column` in the statement text;
- for an error in a pipe step, the **step's index and keyword**;
- the **model** the error belongs to (`relational`, `graph`, `document`, `hierarchy`), where there is one;
- a **message**, and an optional "did you mean".

Each code belongs to one **stage**: `lex` (the text isn't a token), `parse` (the tokens don't fit the grammar), `bind` (names, types and the catalog), `lower` (the bound statement doesn't fit the logical IR's limits, [CrossDB-IR-Text-Format](CrossDB-IR-Text-Format#lowering)), `plan` (the access-path planner and the scan policy, [Plans and EXPLAIN](#plans-and-explain)) or `run` (evaluation). The conformance corpus's reject cases name the code and the span. DB 11 builds CrossDB's engine-wide error model on this catalogue.

### Lex and parse errors

These rules decide which of the `lex` and `parse` codes a script gets. The parser (DB 35, [Parser](#parser)) follows them.

- **The first error is the primary one.** Lexical errors come first, because the whole script is lexed before it is parsed; then parse errors in text order.
- **`CQ-SYN-0002` or `CQ-SYN-0001`.** `CQ-SYN-0002` when the parser needed more and the script ended; `CQ-SYN-0001` for any other token the grammar doesn't accept there. The message names what was found and what was expected at that point.
- **`CQ-SYN-0003`** when the characters of a graph arrow (see [Graph arrows](#graph-arrows)) or of a dependency arrow, `->` or `->>` in a [rule 5 declaration](#rule-5-declarations), don't touch.
- **`CQ-SYN-0004` or `CQ-SYN-0001` for a reserved word where a name could go.** It is `CQ-SYN-0004` when either:
  - (a) read as a quoted name, the word would let the parser accept the token after it, and that token is not the end of the statement (`SELECT order FROM t`; `SELECT FROM t`, where `from` would be a column and `t` its alias); or
  - (b) the word comes right after `AS`, where only a name can go (`SELECT a AS select`).

  Otherwise it is `CQ-SYN-0001`: in `SELECT a FROM t WHERE`, reading `WHERE` as a name would not help, so the end of input is reported. The diagnostics after a `CQ-SYN-0004` are the ones the statement gets with the word read as a name, so one mistake gives one error.
- **`CQ-SYN-0007`** when a statement nests more than 256 levels deep. A level is one nesting construct: a parenthesis, a subquery, a bracketed list, a function call's arguments, a `CASE`, a sign or `NOT` before an operand, a parenthesized table or query, a type, a pipe subpipeline, a GQL block, a path, label or row-pattern group, a `GROUPING SETS` group and a `JSON_TABLE` `NESTED` column list. The limit bounds the parser's recursion, so no input can exhaust its stack. Its SQLSTATE is `54001` (`statement_too_complex` in PostgreSQL's [Appendix A](https://www.postgresql.org/docs/current/errcodes-appendix.html)). The error is reported once, at the first token of the construct that would be level 257, and the rest of the statement is skipped.
- **Recovery.** After an error the parser resynchronises at the next pipe step (`|>`), the next clause of a `SELECT` (`FROM`, `WHERE`, `GROUP`, `HAVING`, `WINDOW`, `ORDER`, `LIMIT`, `OFFSET`, `FETCH`, or a set operator) or the next statement (`;`), and reports later errors too. It reports at most one error per token and at most 20 per script. A closing bracket that closes a bracket the failed statement opened is not a second error.
- **Help.** Each diagnostic lists what the grammar accepted at that point. A word of three or more letters that is one or two edits from an expected keyword gets a "did you mean" (optimal string alignment distance, and fewer edits than half the word's length). Common mistakes get a written hint, for example `TOP 5` (T-SQL), `LIMIT 5, 10` (MySQL), `BETWEEN 1 OR 2` or a misspelt `FROM` read as an alias.

### Error catalogue

The catalogue's source is `crossdb/crates/crossdb-crossql/grammar/errors-1.txt`. SQLSTATE values and their names are PostgreSQL's ([Appendix A](https://www.postgresql.org/docs/current/errcodes-appendix.html)), which includes the standard's codes.

<!-- crossql:begin errors -->
<!-- Generated by `crossdb-crossql-corpus render-grammar` from `crossdb/crates/crossdb-crossql/grammar/`: edit those files, not this region. -->

| Code | SQLSTATE | Stage | Model | Message |
| -- | -- | -- | -- | -- |
| `CQ-AUTH-0001` | `42501` | bind | - | the session isn't allowed this access to the object |
| `CQ-COLL-0001` | `42P21` | bind | - | the operands have different explicit collations |
| `CQ-COLL-0002` | `42P22` | bind | - | the operands have different implicit collations: add COLLATE |
| `CQ-COLL-0003` | `42704` | bind | - | no collation has this name |
| `CQ-DDL-0001` | `42P07` | bind | relational | a table with this name already exists |
| `CQ-DDL-0002` | `42710` | bind | - | an index or graph with this name already exists |
| `CQ-DDL-0003` | `2BP01` | run | relational | other objects depend on the table: DROP ... RESTRICT and CREATE OR REPLACE refuse |
| `CQ-DDL-0004` | `42P16` | bind | relational | ON COMMIT is only for a TEMPORARY table |
| `CQ-DDL-0005` | `42P16` | bind | relational | a column of the pipe's CREATE TABLE list isn't a column of its input |
| `CQ-DDL-0006` | `42P17` | run | document | a JSON Schema isn't valid: it fails its meta-schema, names an unknown $schema or reference, or loops while evaluating |
| `CQ-DDL-0007` | `42710` | run | document | a JSON Schema with this $id already exists |
| `CQ-DDL-0008` | `2BP01` | run | document | a column declares the JSON Schema: DROP JSON SCHEMA refuses |
| `CQ-DDL-0009` | `42804` | bind | document | JSON SCHEMA is only for a DOCUMENT or JSON column |
| `CQ-DDL-0010` | `42P16` | bind | relational | a KEY_VALUE table has only its primary key and values: it needs a PRIMARY KEY, and takes no index, no UNIQUE constraint or business key beyond its key, and no part in a property graph |
| `CQ-DDL-0011` | `22023` | bind | relational | an unknown or repeated table option, or an unknown MODEL: WITH takes MODEL = RELATIONAL or KEY_VALUE |
| `CQ-DDL-0012` | `42P16` | bind | document | a path or inverted index needs a DOCUMENT or JSON column, at most one PATH part and a key-able type |
| `CQ-DIAL-0001` | `0A000` | bind | - | this CrossQL version doesn't exist; DIALECT CROSSQL 1 is the only version |
| `CQ-DIAL-0002` | `0A000` | bind | - | the T-SQL dialect isn't available yet (DB 50) |
| `CQ-DML-0001` | `42601` | bind | relational | INSERT has a different number of values than target columns |
| `CQ-DML-0002` | `23502` | run | relational | a NOT NULL column would get a null |
| `CQ-DML-0003` | `23505` | run | relational | a unique key would be duplicated |
| `CQ-DML-0004` | `23503` | run | relational | a foreign key would reference no row |
| `CQ-DML-0005` | `23514` | run | relational | a CHECK constraint would be false |
| `CQ-DML-0006` | `21000` | run | relational | MERGE matched one target row with more than one source row |
| `CQ-DML-0007` | `428C9` | run | relational | an identity column GENERATED ALWAYS or a generated column was given a value |
| `CQ-DML-0008` | `21000` | run | relational | one statement would change the same row more than once |
| `CQ-DML-0009` | `23514` | run | document | a document doesn't match the JSON Schema its column declares |
| `CQ-DOC-0001` | `2203A` | run | document | STRICT path: the member doesn't exist |
| `CQ-DOC-0002` | `22033` | run | document | STRICT path: the subscript is out of range |
| `CQ-DOC-0003` | `22034` | run | document | the path found more than one item where its type needs one |
| `CQ-DOC-0004` | `2203F` | run | document | the path found an object or array where its type needs a scalar |
| `CQ-DOC-0005` | `2203G` | run | document | the item can't be converted to the path's type |
| `CQ-DOC-0006` | `42804` | bind | document | NAVIGATE needs a DOCUMENT or JSON operand |
| `CQ-DOC-0007` | `42601` | bind | document | `@` is only valid inside a NAVIGATE filter |
| `CQ-DOC-0008` | `22035` | run | document | ERROR ON EMPTY: the SQL/JSON path found no item |
| `CQ-EXEC-0001` | `57014` | run | - | the query was cancelled, or its deadline passed |
| `CQ-EXEC-0002` | `53200` | run | - | the query needs more memory than its grant, and the operator can't spill |
| `CQ-EXEC-0003` | `0A000` | run | - | the plan has an operator or feature the executor doesn't run yet |
| `CQ-EXEC-0004` | `58030` | run | - | a spill file couldn't be written or read back |
| `CQ-EXEC-0005` | `0A000` | run | - | the regular expression uses a back-reference, which the linear-time engine refuses |
| `CQ-GRAPH-0001` | `42704` | bind | graph | no graph has this name |
| `CQ-GRAPH-0002` | `42704` | bind | graph | MATCH has no graph: give MATCH ON, USE, or a session graph |
| `CQ-GRAPH-0003` | `0A000` | bind | graph | GQL catalog statements aren't supported: use CREATE PROPERTY GRAPH over tables |
| `CQ-GRAPH-0004` | `42804` | bind | graph | a variable bound to a node is used as an edge, or the other way round |
| `CQ-GRAPH-0005` | `42712` | bind | graph | a MATCH pattern variable has the name of a column or alias visible to the step |
| `CQ-GRAPH-0006` | `42704` | bind | graph | no element table of the graph has this label |
| `CQ-GRAPH-0007` | `42601` | bind | graph | a simplified path pattern has a form with no rewrite into edge patterns |
| `CQ-GRAPH-0008` | `42601` | bind | graph | a graph quantifier's lower bound is greater than its upper bound |
| `CQ-GRAPH-0009` | `42601` | bind | graph | an unbounded graph quantifier needs a search prefix (ANY, SHORTEST) or a restrictive path mode (TRAIL, ACYCLIC, SIMPLE) |
| `CQ-HIER-0001` | `42804` | bind | hierarchy | the operand isn't a HIERARCHY value |
| `CQ-HIER-0002` | `22023` | run | hierarchy | MAX DEPTH is negative |
| `CQ-JSON-0001` | `22030` | run | document | a JSON object would have a duplicate key WITH UNIQUE KEYS |
| `CQ-JSON-0002` | `22032` | run | document | the text isn't valid JSON |
| `CQ-JSON-0003` | `42601` | bind | document | the SQL/JSON path text isn't valid |
| `CQ-JSON-0004` | `2203G` | run | document | a strict SQL/JSON path found an item of the wrong type, or its item method can't apply |
| `CQ-LEX-0001` | `42601` | lex | - | the character string has no closing quote |
| `CQ-LEX-0002` | `42601` | lex | - | the delimited identifier has no closing quote |
| `CQ-LEX-0003` | `42601` | lex | - | no token starts with this character |
| `CQ-LOWER-0001` | `54001` | lower | - | the statement's logical IR would exceed a limit of the IR |
| `CQ-LOWER-0002` | `54001` | lower | - | the statement's expressions nest more than 256 levels deep |
| `CQ-NAME-0001` | `42P01` | bind | relational | no table has this name |
| `CQ-NAME-0002` | `42703` | bind | - | no column has this name |
| `CQ-NAME-0003` | `42702` | bind | - | the column name matches more than one column |
| `CQ-NAME-0004` | `42883` | bind | - | no function has this name and these argument types |
| `CQ-NAME-0005` | `42704` | bind | - | no index has this name |
| `CQ-NAME-0006` | `42704` | bind | document | no JSON Schema has this $id |
| `CQ-PARAM-0001` | `42601` | bind | - | a statement can't mix named ($name, $1) and positional (?) parameters |
| `CQ-PARAM-0002` | `42P02` | run | - | the parameter has no value |
| `CQ-PIPE-0001` | `42803` | bind | relational | AGGREGATE: the expression is neither aggregated nor grouped |
| `CQ-PIPE-0002` | `42703` | bind | relational | the pipe step names a column its input doesn't have |
| `CQ-PIPE-0003` | `42601` | bind | relational | the queries of a set operation have different numbers of columns |
| `CQ-PIPE-0004` | `P0004` | run | - | ASSERT: the condition is FALSE or NULL for a row |
| `CQ-PIPE-0005` | `42601` | bind | - | FORK, FINISH, CREATE TABLE, INSERT and EXPORT DATA must be the last step, outside subqueries |
| `CQ-PIPE-0006` | `42601` | bind | - | an IF condition is TRUE, FALSE, a BOOLEAN parameter, or NOT of one of those |
| `CQ-PIPE-0007` | `0A000` | bind | - | EXPORT DATA needs CrossDB FS (DB 127) and the file formats (DB 85) |
| `CQ-PIPE-0008` | `42704` | bind | - | no file format or compression codec has this name |
| `CQ-PIPE-0009` | `42601` | bind | relational | VERSIONS needs a wide-column table's rows, with only WHERE steps before it |
| `CQ-PLAN-0001` | `42Z01` | plan | relational | SCAN POLICY FORBID refuses a full scan of a permanent table: add an index or an exempt path |
| `CQ-PLAN-0002` | `54001` | plan | - | the statement's plan would have more than 1,000,000 nodes |
| `CQ-PLAN-0003` | `0A000` | bind | - | EXPLAIN ANALYZE isn't available yet (DB 46b) |
| `CQ-PLAN-0004` | `42601` | bind | - | EXPLAIN can't explain another EXPLAIN |
| `CQ-QRY-0001` | `42803` | bind | relational | the column must be grouped or used in an aggregate |
| `CQ-QRY-0002` | `42601` | bind | relational | the queries of a set operation have different numbers of columns |
| `CQ-QRY-0003` | `42P19` | bind | relational | WITH RECURSIVE: the query isn't of the form base UNION [ALL] recursive part |
| `CQ-QRY-0004` | `42P20` | bind | relational | a window function is used where windows aren't allowed |
| `CQ-QRY-0005` | `42P10` | bind | relational | ORDER BY position is out of range |
| `CQ-QRY-0006` | `42803` | bind | relational | an aggregate function is used where aggregates aren't allowed |
| `CQ-QRY-0007` | `42P10` | bind | relational | the column list names more columns than the query has |
| `CQ-QRY-0008` | `42P20` | bind | relational | the window frame is invalid |
| `CQ-QRY-0009` | `42803` | bind | relational | GROUPING takes at most 31 arguments, each a grouping key of its query |
| `CQ-RUN-0001` | `22012` | run | - | division by zero |
| `CQ-RUN-0002` | `22003` | run | - | the number is out of range for its type |
| `CQ-RUN-0003` | `22P02` | run | - | the text isn't a valid value of the target type |
| `CQ-RUN-0004` | `22007` | run | - | the text isn't a valid date or time |
| `CQ-RUN-0005` | `22008` | run | - | a date or time field is out of range |
| `CQ-RUN-0006` | `2201B` | run | - | the regular expression isn't valid |
| `CQ-RUN-0007` | `22025` | run | - | the LIKE pattern has an escape character with nothing valid after it |
| `CQ-RUN-0008` | `21000` | run | relational | a scalar subquery returned more than one row |
| `CQ-RUN-0009` | `2201E` | run | - | the logarithm of zero or a negative number |
| `CQ-RUN-0010` | `2201F` | run | - | zero to a negative power, or a negative number to a fractional power |
| `CQ-RUN-0011` | `22023` | run | - | an argument outside the function's domain |
| `CQ-RUN-0012` | `22014` | run | relational | NTILE's argument must be greater than zero |
| `CQ-RUN-0013` | `22016` | run | relational | NTH_VALUE's argument must be greater than zero |
| `CQ-RUN-0014` | `22003` | run | - | a percentile fraction must be between 0 and 1 |
| `CQ-RUN-0015` | `22001` | run | - | the value is too long for its type |
| `CQ-RUN-0016` | `2201W` | run | relational | LIMIT or OFFSET is negative |
| `CQ-RUN-0017` | `2202H` | run | relational | the TABLESAMPLE percentage must be between 0 and 100 |
| `CQ-RUN-0018` | `22013` | run | relational | a window frame's PRECEDING or FOLLOWING offset is negative |
| `CQ-RUN-0019` | `22004` | run | relational | a window frame's PRECEDING or FOLLOWING offset is NULL |
| `CQ-RUN-0020` | `22000` | run | relational | AFTER MATCH SKIP TO names a variable that maps no row of the match, or the match's first row |
| `CQ-RUN-0021` | `54001` | run | - | a regular expression used up its step budget while matching |
| `CQ-RUN-0022` | `22023` | run | graph | a path search count (ANY k, SHORTEST k) is negative or NULL |
| `CQ-SYN-0001` | `42601` | parse | - | unexpected token |
| `CQ-SYN-0002` | `42601` | parse | - | unexpected end of input |
| `CQ-SYN-0003` | `42601` | parse | - | the characters of a graph arrow or a dependency arrow (-> or ->>) must touch |
| `CQ-SYN-0004` | `42601` | parse | - | a reserved word can't be a name unless it is quoted |
| `CQ-SYN-0005` | `42601` | bind | - | adjacent string literals must be separated by a line break |
| `CQ-SYN-0006` | `42601` | bind | - | a MATCH_RECOGNIZE quantifier must follow a pattern primary |
| `CQ-SYN-0007` | `54001` | parse | - | the statement nests more than 256 levels deep |
| `CQ-SYN-0008` | `42601` | bind | - | a path pattern mixes \| and \|+\| without parentheses |
| `CQ-SYN-0009` | `42601` | bind | - | an escape names no Unicode character |
| `CQ-SYN-0010` | `42601` | bind | - | a binary string needs an even number of hex digits |
| `CQ-TXN-0001` | `25001` | run | - | a transaction is already active |
| `CQ-TXN-0002` | `25P01` | run | - | no transaction is active |
| `CQ-TXN-0003` | `3B001` | run | - | no savepoint has this name |
| `CQ-TXN-0004` | `25006` | run | - | the transaction is READ ONLY |
| `CQ-TXN-0005` | `40001` | run | - | the transaction can't be serialized with others: retry it |
| `CQ-TYPE-0001` | `42804` | bind | - | the types don't match |
| `CQ-TYPE-0002` | `42P18` | bind | - | the parameter's type can't be inferred |

<!-- crossql:end errors -->

## Functions

CrossQL 1's built-in functions are listed in `crossdb/crates/crossdb-crossql/grammar/functions-1.txt` (DB 36, JAM-763). The binder's overload table (`crossdb/crates/crossdb-bind/src/functions_table.rs`) is generated from it by `crossdb-crossql-corpus gen-functions`, and the table below is rendered from it by `render-grammar`; CI fails when either differs from the file. CrossQL has no user-defined functions (CLAUDE.md rule 6).

- **Kinds.** A `scalar` function works on one row. An `aggregate` works on a group, and is also a window function with `OVER`. A `window` function needs `OVER`. A `rowpattern` function is valid only in `MATCH_RECOGNIZE`'s `MEASURES` and `DEFINE`. Any other use is `CQ-NAME-0004`; an aggregate where aggregates aren't allowed (in `WHERE`, or inside another aggregate) is `CQ-QRY-0006`. A window function's arguments and its window may use aggregates of a grouped query, since windows run over the grouped rows, as in ISO SQL.
- **Parameter classes.** `any` is any type. `T` is any type; every `T` argument is converted to their common type, which is `T`. `numeric` is an integer, `DECIMAL` or float type; `integer` is an integer type; `element` is `NODE` or `EDGE`. `...` repeats the last parameter.
- **Results.** A canonical type name; `T` (with no `T` parameter, the type of the first `numeric` or `integer` argument); `T ARRAY`; or `sum` and `avg`: `SUM` of integers up to 64 bits is `INT128`, of 128- and 256-bit integers `INT256`, of `DECIMAL(p,s)` `DECIMAL(38,s)`, of floats `FLOAT64`; `AVG` of integers and floats is `FLOAT64`, of `DECIMAL(p,s)` `DECIMAL(38,max(s,6))`.
- **Sources.** `pg-agg`, `pg-win`, `pg-math`, `pg-str` and `pg-cond` are PostgreSQL's [aggregate](https://www.postgresql.org/docs/current/functions-aggregate.html), [window](https://www.postgresql.org/docs/current/functions-window.html), [mathematical](https://www.postgresql.org/docs/current/functions-math.html), [string](https://www.postgresql.org/docs/current/functions-string.html) and [conditional](https://www.postgresql.org/docs/current/functions-conditional.html) functions. `rpr` is row pattern recognition (ISO/IEC 9075-2), as Oracle documents [`MATCH_RECOGNIZE`](https://docs.oracle.com/en/database/oracle/oracle-database/23/dwhsg/sql-pattern-matching-data-warehouses.html). `gql` is GQL (ISO/IEC 39075); its names and meanings are not verified against the ISO text. `crossdb` is CrossDB's own result rule.

<!-- crossql:begin functions -->
<!-- Generated by `crossdb-crossql-corpus render-grammar` from `crossdb/crates/crossdb-crossql/grammar/`: edit those files, not this region. -->

| Function | Kind | Arguments | Result | Source |
| -- | -- | -- | -- | -- |
| `ABS` | scalar | `(numeric)` | `T` | pg-math |
| `ACOS` | scalar | `(FLOAT64)` | `FLOAT64` | pg-math |
| `ANY_VALUE` | aggregate | `(T)` | `T` | pg-agg |
| `ARRAY_AGG` | aggregate | `(T)` | `T ARRAY` | pg-agg |
| `ASIN` | scalar | `(FLOAT64)` | `FLOAT64` | pg-math |
| `ATAN` | scalar | `(FLOAT64)` | `FLOAT64` | pg-math |
| `ATAN2` | scalar | `(FLOAT64, FLOAT64)` | `FLOAT64` | pg-math |
| `AVG` | aggregate | `(numeric)` | `avg` | crossdb |
| `BOOL_AND` | aggregate | `(BOOLEAN)` | `BOOLEAN` | pg-agg |
| `BOOL_OR` | aggregate | `(BOOLEAN)` | `BOOLEAN` | pg-agg |
| `CEIL` | scalar | `(numeric)` | `T` | pg-math |
| `CEILING` | scalar | `(numeric)` | `T` | pg-math |
| `CHARACTER_LENGTH` | scalar | `(TEXT)` | `INT64` | pg-str |
| `CHAR_LENGTH` | scalar | `(TEXT)` | `INT64` | pg-str |
| `CLASSIFIER` | rowpattern | `()` | `TEXT` | rpr |
| `COALESCE` | scalar | `(T, …)` | `T` | pg-cond |
| `CONCAT` | scalar | `(TEXT, …)` | `TEXT` | pg-str |
| `COS` | scalar | `(FLOAT64)` | `FLOAT64` | pg-math |
| `COUNT` | aggregate | `(*)` | `INT64` | pg-agg |
| `COUNT` | aggregate | `(any)` | `INT64` | pg-agg |
| `CUME_DIST` | window | `()` | `FLOAT64` | pg-win |
| `DENSE_RANK` | window | `()` | `INT64` | pg-win |
| `EDGES` | scalar | `(PATH)` | `EDGE ARRAY` | gql |
| `ELEMENT_ID` | scalar | `(element)` | `TEXT` | gql |
| `EVERY` | aggregate | `(BOOLEAN)` | `BOOLEAN` | pg-agg |
| `EXP` | scalar | `(FLOAT64)` | `FLOAT64` | pg-math |
| `FIRST` | rowpattern | `(T)` | `T` | rpr |
| `FIRST_VALUE` | window | `(T)` | `T` | pg-win |
| `FLOOR` | scalar | `(numeric)` | `T` | pg-math |
| `GREATEST` | scalar | `(T, …)` | `T` | pg-cond |
| `JSON_SCHEMA_VALID` | scalar | `(TEXT, DOCUMENT)` | `BOOLEAN` | jschema |
| `JSON_SCHEMA_VALID` | scalar | `(TEXT, JSON)` | `BOOLEAN` | jschema |
| `LABELS` | scalar | `(element)` | `TEXT ARRAY` | gql |
| `LAG` | window | `(T)` | `T` | pg-win |
| `LAG` | window | `(T, INT64)` | `T` | pg-win |
| `LAG` | window | `(T, INT64, T)` | `T` | pg-win |
| `LAST` | rowpattern | `(T)` | `T` | rpr |
| `LAST_VALUE` | window | `(T)` | `T` | pg-win |
| `LEAD` | window | `(T)` | `T` | pg-win |
| `LEAD` | window | `(T, INT64)` | `T` | pg-win |
| `LEAD` | window | `(T, INT64, T)` | `T` | pg-win |
| `LEAST` | scalar | `(T, …)` | `T` | pg-cond |
| `LISTAGG` | aggregate | `(TEXT)` | `TEXT` | pg-agg |
| `LISTAGG` | aggregate | `(TEXT, TEXT)` | `TEXT` | pg-agg |
| `LN` | scalar | `(FLOAT64)` | `FLOAT64` | pg-math |
| `LOG` | scalar | `(FLOAT64, FLOAT64)` | `FLOAT64` | pg-math |
| `LOG10` | scalar | `(FLOAT64)` | `FLOAT64` | pg-math |
| `LOWER` | scalar | `(TEXT)` | `TEXT` | pg-str |
| `LPAD` | scalar | `(TEXT, INT64)` | `TEXT` | pg-str |
| `LPAD` | scalar | `(TEXT, INT64, TEXT)` | `TEXT` | pg-str |
| `LTRIM` | scalar | `(TEXT)` | `TEXT` | pg-str |
| `MATCH_NUMBER` | rowpattern | `()` | `INT64` | rpr |
| `MAX` | aggregate | `(T)` | `T` | pg-agg |
| `MIN` | aggregate | `(T)` | `T` | pg-agg |
| `MOD` | scalar | `(numeric, numeric)` | `T` | pg-math |
| `MODE` | aggregate | `() WITHIN GROUP (ORDER BY T)` | `T` | pg-agg |
| `NEXT` | rowpattern | `(T)` | `T` | rpr |
| `NEXT` | rowpattern | `(T, INT64)` | `T` | rpr |
| `NODES` | scalar | `(PATH)` | `NODE ARRAY` | gql |
| `NTH_VALUE` | window | `(T, INT64)` | `T` | pg-win |
| `NTILE` | window | `(INT64)` | `INT64` | pg-win |
| `NULLIF` | scalar | `(T, T)` | `T` | pg-cond |
| `OCTET_LENGTH` | scalar | `(TEXT)` | `INT64` | pg-str |
| `OCTET_LENGTH` | scalar | `(BINARY)` | `INT64` | pg-str |
| `PATH_LENGTH` | scalar | `(PATH)` | `INT64` | gql |
| `PERCENTILE_CONT` | aggregate | `(FLOAT64) WITHIN GROUP (ORDER BY numeric)` | `FLOAT64` | pg-agg |
| `PERCENTILE_DISC` | aggregate | `(FLOAT64) WITHIN GROUP (ORDER BY T)` | `T` | pg-agg |
| `PERCENT_RANK` | window | `()` | `FLOAT64` | pg-win |
| `PI` | scalar | `()` | `FLOAT64` | pg-math |
| `POSITION` | scalar | `(TEXT, TEXT)` | `INT64` | pg-str |
| `POWER` | scalar | `(FLOAT64, FLOAT64)` | `FLOAT64` | pg-math |
| `PREV` | rowpattern | `(T)` | `T` | rpr |
| `PREV` | rowpattern | `(T, INT64)` | `T` | rpr |
| `RANK` | window | `()` | `INT64` | pg-win |
| `REPLACE` | scalar | `(TEXT, TEXT, TEXT)` | `TEXT` | pg-str |
| `ROUND` | scalar | `(numeric)` | `T` | pg-math |
| `ROUND` | scalar | `(numeric, INT32)` | `T` | pg-math |
| `ROW_NUMBER` | window | `()` | `INT64` | pg-win |
| `RPAD` | scalar | `(TEXT, INT64)` | `TEXT` | pg-str |
| `RPAD` | scalar | `(TEXT, INT64, TEXT)` | `TEXT` | pg-str |
| `RTRIM` | scalar | `(TEXT)` | `TEXT` | pg-str |
| `SIGN` | scalar | `(numeric)` | `T` | pg-math |
| `SIN` | scalar | `(FLOAT64)` | `FLOAT64` | pg-math |
| `SQRT` | scalar | `(FLOAT64)` | `FLOAT64` | pg-math |
| `STARTS_WITH` | scalar | `(TEXT, TEXT)` | `BOOLEAN` | pg-str |
| `STDDEV_POP` | aggregate | `(numeric)` | `FLOAT64` | pg-agg |
| `STDDEV_SAMP` | aggregate | `(numeric)` | `FLOAT64` | pg-agg |
| `STRING_AGG` | aggregate | `(TEXT, TEXT)` | `TEXT` | pg-agg |
| `SUM` | aggregate | `(numeric)` | `sum` | crossdb |
| `TAN` | scalar | `(FLOAT64)` | `FLOAT64` | pg-math |
| `TRUNC` | scalar | `(numeric)` | `T` | pg-math |
| `TRUNC` | scalar | `(numeric, INT32)` | `T` | pg-math |
| `UPPER` | scalar | `(TEXT)` | `TEXT` | pg-str |
| `VAR_POP` | aggregate | `(numeric)` | `FLOAT64` | pg-agg |
| `VAR_SAMP` | aggregate | `(numeric)` | `FLOAT64` | pg-agg |

<!-- crossql:end functions -->

## Binder rules

The grammar accepts a little more than CrossQL in a few places, to stay LL(1) or to give a better error. The binder (DB 36) rejects the rest:

| Rule | Error |
| -- | -- |
| Terminal pipe steps come last, outside subqueries | `CQ-PIPE-0005` |
| `IF` conditions are known before the statement runs | `CQ-PIPE-0006` |
| `ON COMMIT` only on a temporary table | `CQ-DDL-0004` |
| `@` only inside a NAVIGATE filter | `CQ-DOC-0007` |
| One statement uses named or positional parameters, not both | `CQ-PARAM-0001` |
| GQL catalog statements (`CREATE GRAPH`, graph types) are rejected | `CQ-GRAPH-0003` |
| `DIALECT TSQL` is rejected until DB 50 | `CQ-DIAL-0002` |
| `EXPORT DATA` is rejected until DB 85 and DB 127 | `CQ-PIPE-0007` |
| Adjacent string literals are separated by a line break | `CQ-SYN-0005` |
| A `MATCH_RECOGNIZE` quantifier follows a pattern primary | `CQ-SYN-0006` |
| A path pattern doesn't mix `\|` and `\|+\|` without parentheses | `CQ-SYN-0008` |
| Every escape in a string, a quoted name or a quoted parameter names a Unicode character ([Literals](#literals)) | `CQ-SYN-0009` |
| A binary string has an even number of hex digits | `CQ-SYN-0010` |
| A simplified path pattern has a rewrite into edge patterns ([Path patterns](#path-patterns)) | `CQ-GRAPH-0007` |
| A graph quantifier's lower bound is at most its upper bound | `CQ-GRAPH-0008` |
| An unbounded graph quantifier is in a selective or restrictive path pattern ([Path patterns](#path-patterns)) | `CQ-GRAPH-0009` |
| `position(a IN b)` is an ordinary call whose one argument is an `IN` predicate; the binder reads it as the standard's `POSITION` | none |
| Under `DIALECT GQL`, `"x"` is a string or a name by position (see [Name resolution](#name-resolution)) | none |

## Grammar notation

The grammar uses W3C EBNF, the notation of [XML 1.0 (Fifth Edition), section 6](https://www.w3.org/TR/xml/#sec-notation): `A ::= ...` defines a rule, `'x'` is a terminal, `A?`, `A*` and `A+` are optional, zero or more and one or more, `A | B` is a choice, `[a-z]` and `[^a]` are character classes, and `#xN` is a character by code point. CrossQL adds:

- `^'x'`: the terminal must touch the token before it, with no whitespace or comment between (graph arrows).
- `\p{Name}` in a character class: the characters with that Unicode property, such as `\p{ID_Start}`.
- `A - B` in a syntactic rule, where both sides are sets of single tokens: A's tokens except B's. `(Identifier - 'TYPE')` is a name that isn't `TYPE`.
- Directive comments, starting with `/*@`, which the checker reads:
  - `start Rule`: the rule a script matches.
  - `tokens ...` and `keywords RULE`: the token rules, and the rule whose text can be a keyword.
  - `skip ...`: tokens the parser never sees (whitespace and comments).
  - `mode gql A=B ...`: under `DIALECT GQL`, lexical rule B replaces A.
  - `ll2 Rule: reason` (or `ll3`, `ll4`): Rule may look at 2 (3, 4) tokens to choose a branch; see [LL(1) exceptions](#ll1-exceptions).
  - `prefer-names ...`: the order in which words are tried as names when the reserved-word list is computed.

Rule names in capitals are lexical rules, which match characters; the others match tokens.

## Grammar

The grammar is LL(1): a parser chooses every branch from the next token, so parsing takes linear time with no backtracking. The few places that need more lookahead are listed below. `crossdb-crossql-corpus check-grammar` checks all of it mechanically on every CI run.

<!-- crossql:begin grammar -->
<!-- Generated by `crossdb-crossql-corpus render-grammar` from `crossdb/crates/crossdb-crossql/grammar/`: edit those files, not this region. -->

### Grammar: CrossQL 1

The grammar of CrossQL 1, the query language of CrossDB (DB 167, JAM-894). This file is the single source: the
wiki page CrossDB-CrossQL-Reference is rendered from it (`crossdb-crossql-corpus render-grammar`), and
`crossdb-crossql-corpus check-grammar` checks that it is LL(1) apart from the listed `llK` exceptions, that no
reserved word could be a name, and that the conformance corpus agrees with it.
Notation: W3C EBNF (XML 1.0 Fifth Edition, section 6), with the extensions listed on the wiki page ("Grammar
notation"): `^'x'` (the terminal touches the token before it), `\p{Name}` in a character class (a Unicode
property), `A - B` between token sets in syntactic rules, and the directive comments that start with `/*@`. Rule names in capitals are lexical; the others match tokens. Keywords
match without regard to case. The words in NonReservedWord can also be names; every other keyword is reserved.
The grammar accepts a superset of CrossQL in a few documented places; the binder rejects what it must (wiki:
"Binder rules").

### Grammar: Lexical structure

CrossQL lexes as SQL does by default. Under DIALECT GQL (a statement header, or the session default), the rules in
the GQL lexical mode replace their SQL counterparts, so plain GQL runs unchanged.

```ebnf
/* Whitespace: the same characters in both modes (ISO/IEC 39075's list as given by the opengql grammar). */
WHITESPACE ::= [#x20#x9#xA#xB#xC#xD#x1C-#x1F#xA0#x1680#x180E#x2000-#x200A#x2028#x2029#x202F#x205F#x3000]+

/* `--` to the end of the line. */
LINE_COMMENT ::= '--' [^#xA#xD]*

/* Block comments, which nest, as in standard SQL. */
BLOCK_COMMENT ::= '/*' BLOCK_COMMENT_ITEM* '*'* '*/'
BLOCK_COMMENT_ITEM ::= BLOCK_COMMENT | [^*/] | '*'+ [^*/] | '/'+ [^*/] | '/'+ BLOCK_COMMENT

/* GQL mode: `//` also starts a line comment, and block comments don't nest. */
GQL_LINE_COMMENT ::= ('--' | '//') [^#xA#xD]*
GQL_BLOCK_COMMENT ::= '/*' ([^*] | '*'+ [^*/])* '*'* '*/'

/* A regular identifier: UAX #31 identifier syntax (ID_Start or connector punctuation, then ID_Continue). When its
   text in capitals is a keyword, it is that keyword instead. */
IDENTIFIER ::= [\p{ID_Start}\p{Pc}] [\p{ID_Continue}]*

/* `"..."`, with `""` for a quote. The name is the text between the quotes, compared exactly. */
DELIMITED_IDENTIFIER ::= '"' ([^"] | '""')+ '"'
/* `U&"..."` with Unicode escapes; `UESCAPE 'c'` after it, with whitespace between, is part of the token. */
UNICODE_DELIMITED_IDENTIFIER ::= [Uu] '&"' ([^"] | '""')+ '"' UESCAPE_SPECIFIER?
UESCAPE_SPECIFIER ::= [#x20#x9#xA#xB#xC#xD]* [Uu] [Ee] [Ss] [Cc] [Aa] [Pp] [Ee] [#x20#x9#xA#xB#xC#xD]* "'" [^'] "'"

/* GQL mode: `"..."` or `` `...` ``, with backslash escapes unless prefixed with `@`. */
GQL_DELIMITED_IDENTIFIER ::= '"' (GQL_ESCAPE | [^"#x5C#xA#xD] | '""')+ '"'
                           | '`' (GQL_ESCAPE | [^`#x5C#xA#xD] | '``')+ '`'
                           | '@"' ([^"#xA#xD] | '""')+ '"'
                           | '@`' ([^`#xA#xD] | '``')+ '`'
GQL_ESCAPE ::= #x5C ([#x5C#x27#x22#x60tbnrf] | 'u' HEX HEX HEX HEX | 'U' HEX HEX HEX HEX HEX HEX)
HEX ::= [0-9A-Fa-f]

/* `'...'`, with `''` for a quote; a backslash is an ordinary character. */
CHARACTER_STRING ::= "'" ([^'] | "''")* "'"
NATIONAL_STRING ::= [Nn] "'" ([^'] | "''")* "'"
UNICODE_STRING ::= [Uu] "&'" ([^'] | "''")* "'" UESCAPE_SPECIFIER?
BINARY_STRING ::= [Xx] "'" [0-9A-Fa-f#x20]* "'"

/* GQL mode: backslash escapes, unless the string starts with `@`; no line breaks inside. */
GQL_CHARACTER_STRING ::= "'" (GQL_ESCAPE | [^'#x5C#xA#xD] | "''")* "'"
                       | "@'" ([^'#xA#xD] | "''")* "'"

DIGITS ::= [0-9]+
EXACT_NUMBER ::= DIGITS ('.' DIGITS?)? | '.' DIGITS
APPROXIMATE_NUMBER ::= (DIGITS ('.' DIGITS?)? | '.' DIGITS) [Ee] [+-]? DIGITS

/* GQL mode: `_` between digits, hexadecimal, octal and binary integers, and number suffixes (M exact; F, D
   approximate). */
GQL_DIGITS ::= [0-9] ('_'? [0-9])*
GQL_COMMON ::= GQL_DIGITS ('.' GQL_DIGITS?)? | '.' GQL_DIGITS
GQL_EXACT_NUMBER ::= GQL_COMMON ([Ee] [+-]? GQL_DIGITS)? [Mm] | GQL_COMMON
                   | '0x' ('_'? [0-9A-Fa-f])+ | '0o' ('_'? [0-7])+ | '0b' ('_'? [01])+
GQL_APPROXIMATE_NUMBER ::= GQL_COMMON [Ee] [+-]? GQL_DIGITS [FfDd]? | GQL_COMMON [FfDd]

/* `$name` (named) or `$1` (numbered). `?` (positional) is punctuation. */
PARAMETER ::= '$' ([\p{ID_Start}\p{Pc}] [\p{ID_Continue}]* | DIGITS)
/* GQL mode: `$name`, and `$$name` for a substituted parameter (a catalog object). */
GQL_PARAMETER ::= '$' '$'? ([\p{ID_Continue}]+ | GQL_DELIMITED_IDENTIFIER)
```

### Grammar: Scripts and statements

```ebnf
Script ::= Statement? (';' Statement?)*

/* `DIALECT ...` switches the language for one statement; `SET SESSION DIALECT` for the session. */
Statement ::= ('DIALECT' DialectName)? StatementBody
DialectName ::= 'CROSSQL' EXACT_NUMBER | 'GQL' | 'TSQL'

StatementBody ::= Query
                | GqlTop
                | 'INSERT' ('INTO' SqlInsertRest | InsertGraphBody GqlBlockRest GqlAfter)
                | 'SET' ('SESSION' SessionSettings | 'TRANSACTION' TransactionModes | SetGraphItems GqlBlockRest GqlAfter)
                | 'DELETE' ('FROM' SqlDeleteRest | DeleteItems GqlBlockRest GqlAfter)
                | UpdateStatement
                | MergeStatement
                | TruncateStatement
                | CreateStatement
                | AlterStatement
                | DropStatement
                | StartTransaction
                | CommitStatement
                | RollbackStatement
                | SavepointStatement
                | ReleaseStatement
                | SessionStatement
                | 'EXPLAIN' 'ANALYZE'? StatementBody
```

### Grammar: Queries

```ebnf
Query ::= WithClause? QueryPrimary QueryRest
QueryRest ::= IntersectPart* UnionPart* QueryTail
IntersectPart ::= 'INTERSECT' SetQuantifier? Corresponding? QueryPrimary
UnionPart ::= ('UNION' | 'EXCEPT') SetQuantifier? Corresponding? QueryPrimary IntersectPart*
QueryTail ::= OrderByClause? PagingClause? PipeStep*
QueryPrimary ::= SimpleQuery | '(' Query ')'
SimpleQuery ::= SelectQuery | FromClause | ValuesQuery | 'TABLE' Name
SetQuantifier ::= 'ALL' | 'DISTINCT'
Corresponding ::= 'BY' 'NAME' ('ON' '(' IdentifierList ')')?
                | 'STRICT'? 'CORRESPONDING' ('BY' '(' IdentifierList ')')?

SelectQuery ::= 'SELECT' SetQuantifier? SelectList FromClause? WhereClause? GroupByClause? HavingClause? WindowClause?
SelectList ::= SelectItem (',' SelectItem)*
SelectItem ::= '*' | Expr ('AS'? Identifier)?
ValuesQuery ::= 'VALUES' Expr (',' Expr)*

WithClause ::= 'WITH' 'RECURSIVE'? CommonTable (',' CommonTable)*
CommonTable ::= Identifier ('(' IdentifierList ')')? 'AS' '(' Query ')' SearchClause? CycleClause?
SearchClause ::= 'SEARCH' ('DEPTH' | 'BREADTH') 'FIRST' 'BY' IdentifierList 'SET' Identifier
CycleClause ::= 'CYCLE' IdentifierList 'SET' Identifier ('TO' Literal 'DEFAULT' Literal)? 'USING' Identifier

FromClause ::= 'FROM' TableReference (',' TableReference)*
TableReference ::= TablePrimary JoinPart*
JoinPart ::= 'CROSS' 'JOIN' TablePrimary
           | 'NATURAL' JoinType? 'JOIN' TablePrimary
           | JoinType? 'JOIN' TablePrimary JoinSpecification?
JoinType ::= 'INNER' | ('LEFT' | 'RIGHT' | 'FULL') 'OUTER'?
JoinSpecification ::= 'ON' Expr | 'USING' '(' IdentifierList ')' ('AS' Identifier)?

TablePrimary ::= Name Alias? TableSample?
               | 'LATERAL'? '(' ParenthesizedTable ')' Alias?
               | 'UNNEST' '(' Expr (',' Expr)* ')' ('WITH' 'ORDINALITY')? Alias?
               | JsonTable Alias?
               | GraphTable Alias?
/* Inside parentheses in FROM: a query, or a joined table. A parenthesized operand can continue as either. */
ParenthesizedTable ::= WithClause? SimpleQuery QueryRest
                     | TablePrimaryUnparenthesized JoinPart*
                     | '(' ParenthesizedTable ')' ParenthesizedTail
/* After a parenthesized operand: more of a query, or an alias and joins. */
ParenthesizedTail ::= QueryContinuation | Alias? JoinPart*
/* QueryRest that is not empty. */
QueryContinuation ::= IntersectPart+ UnionPart* QueryTail
                    | UnionPart+ QueryTail
                    | OrderByClause PagingClause? PipeStep*
                    | PagingClause PipeStep*
                    | PipeStep+
TablePrimaryUnparenthesized ::= Name Alias? TableSample?
                              | 'LATERAL' '(' ParenthesizedTable ')' Alias?
                              | 'UNNEST' '(' Expr (',' Expr)* ')' ('WITH' 'ORDINALITY')? Alias?
                              | JsonTable Alias?
                              | GraphTable Alias?
Alias ::= ('AS' Identifier | Identifier) ('(' IdentifierList ')')?
TableSample ::= 'TABLESAMPLE' Identifier '(' Expr ('PERCENT' | 'ROWS')? ')' ('REPEATABLE' '(' Expr ')')?

WhereClause ::= 'WHERE' Expr
GroupByClause ::= 'GROUP' 'BY' SetQuantifier? GroupingElement (',' GroupingElement)*
GroupingElement ::= 'ROLLUP' '(' Expr (',' Expr)* ')'
                  | 'CUBE' '(' Expr (',' Expr)* ')'
                  | 'GROUPING' 'SETS' '(' GroupingElement (',' GroupingElement)* ')'
                  | '(' ')'
                  | Expr
HavingClause ::= 'HAVING' Expr
WindowClause ::= 'WINDOW' WindowDefinition (',' WindowDefinition)*
WindowDefinition ::= Identifier 'AS' '(' WindowSpecification ')'
WindowSpecification ::= Identifier? ('PARTITION' 'BY' Expr (',' Expr)*)? OrderByClause? FrameClause?
FrameClause ::= ('ROWS' | 'RANGE' | 'GROUPS') (FrameBound | 'BETWEEN' FrameBound 'AND' FrameBound) FrameExclusion?
FrameBound ::= 'UNBOUNDED' ('PRECEDING' | 'FOLLOWING') | 'CURRENT' 'ROW' | Additive ('PRECEDING' | 'FOLLOWING')
FrameExclusion ::= 'EXCLUDE' ('CURRENT' 'ROW' | 'GROUP' | 'TIES' | 'NO' 'OTHERS')

OrderByClause ::= 'ORDER' 'BY' SortSpecification (',' SortSpecification)*
SortSpecification ::= Expr ('ASC' | 'ASCENDING' | 'DESC' | 'DESCENDING')? ('NULLS' ('FIRST' | 'LAST'))?
PagingClause ::= 'LIMIT' Expr ('OFFSET' Expr)?
               | ('OFFSET' | 'SKIP') Expr ('ROW' | 'ROWS')? FetchClause?
               | FetchClause
FetchClause ::= 'FETCH' ('FIRST' | 'NEXT') FetchCount
FetchCount ::= ('ROW' | 'ROWS') ('ONLY' | 'WITH' 'TIES')
             | Expr ('ROW' | 'ROWS') ('ONLY' | 'WITH' 'TIES')
```

### Grammar: Pipe steps

`|>` applies a step to the whole query before it (GoogleSQL pipe syntax; Shute et al., PVLDB 17(12), 2024). The
terminal steps (FORK, FINISH, CREATE TABLE, INSERT, EXPORT DATA) must come last and can't be used in a subquery:
the grammar accepts them anywhere and the binder checks it.

```ebnf
PipeStep ::= '|>' PipeOperator
/* Zero or more pipe steps in parentheses, applied to the step's input. */
Subpipeline ::= '(' PipeStep* ')'
PipeOperator ::= 'SELECT' SetQuantifier? SelectList
               | 'EXTEND' SelectList
               | 'SET' Identifier '=' Expr (',' Identifier '=' Expr)*
               | 'DROP' IdentifierList
               | 'RENAME' Identifier 'AS'? Identifier (',' Identifier 'AS'? Identifier)*
               | 'AS' Identifier
               | 'WHERE' Expr
               | 'AGGREGATE' (AggregateItem (',' AggregateItem)*)? ('GROUP' ('AND' 'ORDER')? 'BY' AggregateItem (',' AggregateItem)*)?
               | 'DISTINCT'
               | 'JOIN' TablePrimary JoinSpecification?
               | 'INNER' 'JOIN' TablePrimary JoinSpecification?
               | 'CROSS' 'JOIN' TablePrimary
               | 'NATURAL' JoinType? 'JOIN' TablePrimary
               | 'RIGHT' 'OUTER'? 'JOIN' TablePrimary JoinSpecification?
               | ('LEFT' | 'FULL') 'OUTER'? ('JOIN' TablePrimary JoinSpecification? | PipeSetOperation)
               | PipeSetOperation
               | 'ORDER' 'BY' SortSpecification (',' SortSpecification)*
               | 'LIMIT' Expr ('OFFSET' Expr)?
               | 'VERSIONS' Expr
               | 'TABLESAMPLE' Identifier '(' Expr ('PERCENT' | 'ROWS')? ')' ('REPEATABLE' '(' Expr ')')?
               | 'WITH' CommonTable (',' CommonTable)*
               | 'PIVOT' '(' PivotAggregate (',' PivotAggregate)* 'FOR' Additive 'IN' '(' PivotValue (',' PivotValue)* ')' ')' Alias?
               | 'UNPIVOT' (('INCLUDE' | 'EXCLUDE') 'NULLS')? '(' UnpivotColumns 'FOR' Identifier 'IN' '(' UnpivotSource (',' UnpivotSource)* ')' ')' Alias?
               | 'MATCH_RECOGNIZE' '(' RowPatternRecognition ')' Alias?
               | 'OPTIONAL'? 'MATCH' ('ON' GraphReference)? GraphPattern
               | 'USE' GraphReference
               | 'OUTER'? 'UNNEST' Expr 'AS' Identifier ('WITH' 'ORDINALITY' 'AS' Identifier)?
               | ('ANCESTORS' | 'DESCENDANTS') 'OF' Expr 'INCLUSIVE'? 'AS' Identifier ('WITH' 'DEPTH' 'AS' Identifier)? ('MAX' 'DEPTH' Expr)?
               | 'RECURSIVE' 'UNION' SetQuantifier ('BY' 'NAME')? '(' (Query | PipeStep*) ')' ('AS' Identifier)?
               | 'ASSERT' Expr (',' Expr)*
               | 'DESCRIBE'
               | 'IF' Expr 'THEN' Subpipeline ('ELSEIF' Expr 'THEN' Subpipeline)* ('ELSE' Subpipeline)?
               | 'TEE' (Subpipeline (',' Subpipeline)*)?
               | 'FORK' Subpipeline (',' Subpipeline)*
               | 'FINISH'
               | 'CREATE' CreateTableHead ('(' TableElement (',' TableElement)* ')')? TableOptions? OnCommit?
               | 'INSERT' 'INTO' Name ('(' IdentifierList ')')?
               | 'EXPORT' 'DATA' 'TO' (StringLiteral | PARAMETER | '?') 'FORMAT' FileFormatName 'OVERWRITE'? ('COMPRESSION' Identifier)?
/* A file format name, checked by the binder against DB 85's list. JSON is a keyword elsewhere, so it is listed. */
FileFormatName ::= Identifier | 'JSON'
PipeSetOperation ::= ('UNION' | 'INTERSECT' | 'EXCEPT') SetQuantifier Corresponding? '(' Query ')' (',' '(' Query ')')*
AggregateItem ::= Expr ('AS'? Identifier)? ('ASC' | 'DESC')? ('NULLS' ('FIRST' | 'LAST'))?
PivotAggregate ::= Expr ('AS' Identifier)?
PivotValue ::= Expr ('AS' Identifier)?
UnpivotColumns ::= Identifier | '(' IdentifierList ')'
UnpivotSource ::= (Identifier | '(' IdentifierList ')') ('AS' Literal)?

/* Row pattern recognition (MATCH_RECOGNIZE). The pattern is read as a flat sequence: the binder checks that each
   quantifier follows a pattern primary. */
RowPatternRecognition ::= ('PARTITION' 'BY' Expr (',' Expr)*)? OrderByClause?
                          ('MEASURES' Expr 'AS' Identifier (',' Expr 'AS' Identifier)*)?
                          RowsPerMatch? AfterMatchSkip? ('INITIAL' | 'SEEK')?
                          'PATTERN' '(' RowPattern ')'
                          ('SUBSET' Identifier '=' '(' IdentifierList ')' (',' Identifier '=' '(' IdentifierList ')')*)?
                          'DEFINE' Identifier 'AS' Expr (',' Identifier 'AS' Expr)*
RowsPerMatch ::= 'ONE' 'ROW' 'PER' 'MATCH'
               | 'ALL' 'ROWS' 'PER' 'MATCH' (('SHOW' | 'OMIT') 'EMPTY' 'MATCHES' | 'WITH' 'UNMATCHED' 'ROWS')?
AfterMatchSkip ::= 'AFTER' 'MATCH' 'SKIP' ('PAST' 'LAST' 'ROW' | 'TO' ('NEXT' 'ROW' | ('FIRST' | 'LAST')? Identifier))
RowPattern ::= RowPatternItem+ ('|' RowPatternItem+)*
RowPatternItem ::= Identifier | '$' | '^' | '(' RowPattern? ')' | 'PERMUTE' '(' RowPattern (',' RowPattern)* ')'
                 | '*' | '+' | '?' | '{' (^'-' RowPattern '-' ^'}' | RowPatternBounds '}')
RowPatternBounds ::= EXACT_NUMBER (',' EXACT_NUMBER?)? | ',' EXACT_NUMBER
```

### Grammar: Data change

GQL's INSERT, SET and DELETE share their first keyword with SQL's; the second token tells them apart.

```ebnf
SqlInsertRest ::= Name ('AS' Identifier)? ('(' (IdentifierList ')' InsertSource | WithClause? SimpleQuery QueryRest ')' QueryRest | '(' Query ')' QueryRest ')' QueryRest) | InsertSource)
InsertSource ::= 'DEFAULT' 'VALUES' | WithClause? SimpleQuery QueryRest
UpdateStatement ::= 'UPDATE' Name Alias? 'SET' SetClause (',' SetClause)* WhereClause?
SetClause ::= Identifier ('.' Identifier)* '=' Expr | '(' IdentifierList ')' '=' Expr
SqlDeleteRest ::= Name Alias? WhereClause?
MergeStatement ::= 'MERGE' 'INTO' Name Alias? 'USING' TablePrimary 'ON' Expr MergeWhen+
MergeWhen ::= 'WHEN' 'NOT'? 'MATCHED' ('AND' Expr)? 'THEN' MergeAction
MergeAction ::= 'UPDATE' 'SET' SetClause (',' SetClause)*
              | 'DELETE'
              | 'INSERT' ('(' IdentifierList ')')? ('VALUES' '(' Expr (',' Expr)* ')' | 'DEFAULT' 'VALUES')
TruncateStatement ::= 'TRUNCATE' 'TABLE'? Name
```

### Grammar: Schema definition

Tables, indexes and graphs, and rule 5's declarations (ORM 3, JAM-960). Rule 6's policies come with their own tickets.
A JSON Schema (DB 18, JAM-745) is registered by its text and named by its own $id; a DOCUMENT or JSON column's
JSON SCHEMA constraint names a registered $id, and DROP JSON SCHEMA names one too.

```ebnf
CreateStatement ::= 'CREATE' ( TemporaryWord? 'TABLE' IfNotExists? Name '(' TableElement (',' TableElement)* ')' TableOptions? OnCommit?
                             | 'UNIQUE' 'INDEX' IndexRest
                             | 'INDEX' IndexRest
                             | 'INVERTED' 'INDEX' InvertedIndexRest
                             | 'PROPERTY' 'GRAPH' ('TYPE' GraphTypeRest | (IfNotExists CatalogName | NewGraphName) (PropertyGraphTables | GqlGraphSpecification))
                             | 'GRAPH' ('TYPE' GraphTypeRest | (IfNotExists CatalogName | NewGraphName) GqlGraphSpecification)
                             | 'OR' 'REPLACE' ( TemporaryWord? 'TABLE' Name '(' TableElement (',' TableElement)* ')' TableOptions? OnCommit?
                                              | 'PROPERTY'? 'GRAPH' ('TYPE' CatalogName GraphTypeSource | NewGraphName GqlGraphSpecification) )
                             | 'SCHEMA' IfNotExists? SchemaPath
                             | 'JSON' 'SCHEMA' IfNotExists? CHARACTER_STRING )
IfNotExists ::= 'IF' 'NOT' 'EXISTS'
/* CREATE [OR REPLACE] [TEMPORARY] TABLE. OR REPLACE and IF NOT EXISTS contradict each other, so they never meet; ON
   COMMIT is only for a temporary table (the binder checks it, since the pipe form shares this head). */
CreateTableHead ::= TemporaryWord? 'TABLE' IfNotExists? Name
                  | 'OR' 'REPLACE' TemporaryWord? 'TABLE' Name
TemporaryWord ::= 'TEMPORARY' | 'TEMP'
OnCommit ::= 'ON' 'COMMIT' ('PRESERVE' | 'DELETE') 'ROWS'
/* Table options (DB 18, JAM-745): WITH (MODEL = RELATIONAL | KEY_VALUE). The binder checks the option names and
   values, so neither MODEL nor KEY_VALUE is a keyword. */
TableOptions ::= 'WITH' '(' TableOption (',' TableOption)* ')'
TableOption ::= Identifier '=' (Identifier | EXACT_NUMBER)
/* The name of a graph being created, right after GRAPH: there TYPE is the keyword (CREATE GRAPH TYPE), so a graph
   named type needs quotes. TYPE is a name everywhere else. */
NewGraphName ::= (Identifier - 'TYPE') ('.' Identifier)* | '/' Identifier ('/' Identifier)*
IfExists ::= 'IF' 'EXISTS'
IndexRest ::= IfNotExists? Identifier 'ON' Name '(' IndexKeyPart (',' IndexKeyPart)* ')'
IndexKeyPart ::= Identifier IndexPath? ('ASC' | 'DESC')?
IndexColumn ::= Identifier ('ASC' | 'DESC')?
/* A path key part (DB 18, JAM-745): one key column holding each value the SQL/JSON path finds in a DOCUMENT or JSON
   column, converted to the type. An index has at most one; the binder checks that, the path and the type. */
IndexPath ::= 'PATH' CHARACTER_STRING 'AS' Type
/* An inverted index (DB 18, JAM-745) keys every leaf of one DOCUMENT or JSON column by its path and value. */
InvertedIndexRest ::= IfNotExists? Identifier 'ON' Name '(' Identifier ')'

TableElement ::= ColumnDefinition | TableConstraint
ColumnDefinition ::= Identifier Type ColumnOption*
ColumnOption ::= 'DEFAULT' DefaultValue
               | 'GENERATED' ('ALWAYS' | 'BY' 'DEFAULT') 'AS' ('IDENTITY' | '(' Expr ')')
               | 'COLLATE' Name
               | ('NULLABLE' | 'ATOMIC') 'REASON' CHARACTER_STRING
               | ('CONSTRAINT' Identifier)? ColumnConstraint
/* A default is a literal, a signed number, a datetime function, NULL or a parenthesized expression, as in the
   standard's <default option> (a full expression would make `DEFAULT 1 NOT NULL` ambiguous). */
DefaultValue ::= Literal | ('+' | '-') (EXACT_NUMBER | APPROXIMATE_NUMBER)
               | 'CURRENT_DATE' | 'CURRENT_TIME' | 'CURRENT_TIMESTAMP' | 'LOCALTIME' | 'LOCALTIMESTAMP'
               | '(' Expr ')'
ColumnConstraint ::= 'NOT' 'NULL' | 'NULL' | 'PRIMARY' 'KEY' | 'UNIQUE'
                   | 'REFERENCES' Name ('(' IdentifierList ')')? ReferentialAction*
                   | 'CHECK' '(' Expr ')'
                   | 'JSON' 'SCHEMA' CHARACTER_STRING
TableConstraint ::= ('CONSTRAINT' Identifier)? ( 'PRIMARY' 'KEY' '(' IndexColumn (',' IndexColumn)* ')'
                                              | 'UNIQUE' '(' IdentifierList ')'
                                              | 'FOREIGN' 'KEY' '(' IdentifierList ')' 'REFERENCES' Name ('(' IdentifierList ')')? ReferentialAction*
                                              | 'CHECK' '(' Expr ')'
                                              | Rule5Declaration )
/* Rule 5's declarations (ORM 3, JAM-960; the catalog stores and checks them, DB 57). */
Rule5Declaration ::= 'BUSINESS' 'KEY' '(' IdentifierList ')'
                   | 'FUNCTIONAL' 'DEPENDENCY' '(' IdentifierList ')' '-' ^'>' '(' IdentifierList ')'
                   | 'MULTIVALUED' 'DEPENDENCY' '(' IdentifierList ')' '-' ^'>' ^'>' '(' IdentifierList ')'
                   | 'PATH' Identifier '(' IdentifierList ')' ('ALLOW' 'SCAN' CHARACTER_STRING)?
                   | 'JOIN' 'DEPENDENCY' '(' IdentifierList ')' (',' '(' IdentifierList ')')+
ReferentialAction ::= 'ON' ('DELETE' | 'UPDATE') ('CASCADE' | 'RESTRICT' | 'NO' 'ACTION' | 'SET' ('NULL' | 'DEFAULT'))
DropBehavior ::= 'CASCADE' | 'RESTRICT'

AlterStatement ::= 'ALTER' ( 'TABLE' Name AlterTableAction (',' AlterTableAction)*
                           | 'PROPERTY' 'GRAPH' Name AlterGraphAction )
AlterTableAction ::= 'ADD' ('COLUMN' ColumnDefinition | ColumnDefinition | TableConstraint)
                   | 'DROP' ('COLUMN' Identifier | 'CONSTRAINT' Identifier | Identifier) DropBehavior?
                   | 'ALTER' 'COLUMN'? Identifier ( 'SET' ('DEFAULT' DefaultValue | 'NOT' 'NULL' | 'DATA' 'TYPE' Type)
                                                  | 'DROP' ('DEFAULT' | 'NOT' 'NULL') )
                   | 'RENAME' ('COLUMN'? Identifier 'TO' Identifier | 'TO' Name | 'CONSTRAINT' Identifier 'TO' Identifier)
AlterGraphAction ::= 'ADD' ( ('VERTEX' | 'NODE') 'TABLES' '(' VertexTable (',' VertexTable)* ')'
                           | ('EDGE' | 'RELATIONSHIP') 'TABLES' '(' EdgeTable (',' EdgeTable)* ')' )
                   | 'DROP' ('VERTEX' | 'NODE' | 'EDGE' | 'RELATIONSHIP') 'TABLES' '(' Name (',' Name)* ')' DropBehavior?

DropStatement ::= 'DROP' ( 'TABLE' IfExists? Name DropBehavior?
                         | 'INDEX' IfExists? Name
                         | 'PROPERTY' 'GRAPH' ('TYPE' IfExists? CatalogName | IfExists? CatalogName DropBehavior?)
                         | 'GRAPH' ('TYPE' IfExists? CatalogName | IfExists? CatalogName)
                         | 'SCHEMA' IfExists? SchemaPath
                         | 'JSON' 'SCHEMA' IfExists? CHARACTER_STRING )

/* SQL/PGQ property graphs: a graph is a mapping over tables (ISO/IEC 9075-16; not verified against the ISO text). */
PropertyGraphTables ::= ('VERTEX' | 'NODE') 'TABLES' '(' VertexTable (',' VertexTable)* ')'
                        (('EDGE' | 'RELATIONSHIP') 'TABLES' '(' EdgeTable (',' EdgeTable)* ')')?
VertexTable ::= Name ('AS' Identifier)? ('KEY' '(' IdentifierList ')')? ElementLabels?
EdgeTable ::= Name ('AS' Identifier)? ('KEY' '(' IdentifierList ')')?
              'SOURCE' EdgeEndpoint 'DESTINATION' EdgeEndpoint ElementLabels?
EdgeEndpoint ::= ('KEY' '(' IdentifierList ')' 'REFERENCES')? Name ('(' IdentifierList ')')?
ElementLabels ::= ElementLabel+ | ElementProperties
ElementLabel ::= ('LABEL' Identifier | 'DEFAULT' 'LABEL') ElementProperties?
ElementProperties ::= 'NO' 'PROPERTIES'
                    | 'PROPERTIES' ('ALL' 'COLUMNS' ('EXCEPT' '(' IdentifierList ')')? | '(' Expr ('AS' Identifier)? (',' Expr ('AS' Identifier)?)* ')')

/* GQL catalog statements are in the grammar; the binder rejects them (0A000), pointing to CREATE PROPERTY GRAPH. */
/* A graph type given by a catalog path needs TYPED or `::`: GQL makes it optional, but then `CREATE GRAPH /a/b /c/t`
   reads the same as the one path `/a/b/c/t`. */
GqlGraphSpecification ::= 'LIKE' GraphReference GraphSource?
                        | ('TYPED' | '::') (GraphTypeShape | CatalogName) GraphSource?
                        | (GraphTypeShape | Name) GraphSource?
GraphTypeShape ::= 'ANY' ('PROPERTY'? 'GRAPH')?
                 | 'PROPERTY' 'GRAPH' NestedGraphType
                 | 'GRAPH' NestedGraphType
                 | NestedGraphType
GraphSource ::= 'AS' 'COPY' 'OF' GraphReference
GraphTypeRest ::= IfNotExists? CatalogName GraphTypeSource
GraphTypeSource ::= 'AS'? ('COPY' 'OF' CatalogName | NestedGraphType) | 'LIKE' GraphReference
NestedGraphType ::= '{' ElementType (',' ElementType)* '}'
ElementType ::= NodeTypeReference EdgeTypeArc?
              | ('NODE' | 'VERTEX') 'TYPE'? NodeTypeRest
              | ('DIRECTED' | 'UNDIRECTED')? ('EDGE' | 'RELATIONSHIP') 'TYPE'? EdgeTypeRest
NodeTypeReference ::= '(' Identifier? TypeLabelsAndProperties ')'
/* A node or edge type named type needs quotes in GQL graph types, where NODE TYPE and EDGE TYPE are keywords. */
NodeTypeRest ::= (Identifier - 'TYPE') (NodeTypeReference | TypeLabelsAndProperties ('AS' Identifier)?)
               | TypeLabelsAndProperties ('AS' Identifier)?
EdgeTypeArc ::= ( '-' ^'[' TypeLabelsAndProperties ']' ^'-' ^'>'
                | '<' ^'-' ^'[' TypeLabelsAndProperties ']' ^'-'
                | '~' ^'[' TypeLabelsAndProperties ']' ^'~' ) NodeTypeReference
EdgeTypeRest ::= (Identifier - 'TYPE') (NodeTypeReference EdgeTypeArc | TypeLabelsAndProperties 'CONNECTING' EndpointPair)
               | TypeLabelsAndProperties 'CONNECTING' EndpointPair
EndpointPair ::= '(' Identifier ('-' ^'>' | 'TO' | '<' ^'-' | '~') Identifier ')'
TypeLabelsAndProperties ::= LabelSetPhrase? PropertyTypes?
LabelSetPhrase ::= 'LABEL' Identifier | 'LABELS' LabelSet | (':' | 'IS') LabelSet
LabelSet ::= Identifier ('&' Identifier)*
PropertyTypes ::= '{' (PropertyType (',' PropertyType)*)? '}'
PropertyType ::= Identifier ('TYPED' | '::')? Type ('NOT' 'NULL')?
```

### Grammar: Transactions and sessions

```ebnf
StartTransaction ::= 'START' 'TRANSACTION' TransactionModes? GqlTop?
TransactionModes ::= TransactionMode (',' TransactionMode)*
TransactionMode ::= 'ISOLATION' 'LEVEL' ('READ' ('UNCOMMITTED' | 'COMMITTED') | 'REPEATABLE' 'READ' | 'SERIALIZABLE')
                  | 'READ' ('ONLY' | 'WRITE')
CommitStatement ::= 'COMMIT' 'WORK'? ('AND' 'NO'? 'CHAIN')?
RollbackStatement ::= 'ROLLBACK' 'WORK'? ('AND' 'NO'? 'CHAIN' | 'TO' 'SAVEPOINT' Identifier)?
SavepointStatement ::= 'SAVEPOINT' Identifier
ReleaseStatement ::= 'RELEASE' 'SAVEPOINT'? Identifier
/* `SET SESSION DIALECT` is always lexed with the CrossQL rules, so it works from any dialect. */
SessionSettings ::= 'DIALECT' DialectName | 'CHARACTERISTICS' 'AS' 'TRANSACTION' TransactionModes
                  | 'SCAN' 'POLICY' ('FORBID' | 'ALLOW')
/* GQL session commands; several may follow each other without `;`. */
SessionStatement ::= SessionCommand+
SessionCommand ::= 'SESSION' ( 'SET' SessionSet | 'RESET' SessionReset? | 'CLOSE' )
SessionSet ::= 'SCHEMA' SchemaReference
             | 'PROPERTY'? 'GRAPH' (IfNotExists? PARAMETER ('TYPED' | '::')? '=' GraphReference | GraphReference)
             | 'TIME' 'ZONE' CHARACTER_STRING
             | 'VALUE' IfNotExists? PARAMETER (('TYPED' | '::')? Type)? '=' Expr
             | 'BINDING'? 'TABLE' IfNotExists? PARAMETER '=' '{' GqlProcedureBody '}'
SessionReset ::= 'ALL'? ('PARAMETERS' | 'CHARACTERISTICS') | 'SCHEMA' | 'PROPERTY'? 'GRAPH' | 'TIME' 'ZONE'
               | 'PARAMETER'? PARAMETER
```

### Grammar: GQL

Plain GQL (ISO/IEC 39075:2024 as given by the opengql grammar; not verified against the ISO text). A GQL query
is a sequence of statements; `NEXT` chains blocks; set operators and OTHERWISE combine linear queries. GQL's
writes become inserts, updates and deletes on the tables a graph maps (DB 66, DB 68).

```ebnf
GqlTop ::= ('AT' SchemaReference BindingDefinition* | BindingDefinition+) GqlStatementBlock GqlAfter
         | GqlPartCommon GqlBlockRest GqlAfter
GqlAfter ::= PipeStep* ('COMMIT' | 'ROLLBACK')?
GqlProcedureBody ::= ('AT' SchemaReference)? BindingDefinition* GqlStatementBlock
BindingDefinition ::= 'PROPERTY'? 'GRAPH' Identifier ('TYPED' | '::')? '=' GraphReference
                    | 'BINDING' 'TABLE' Identifier '=' '{' GqlProcedureBody '}'
                    | 'VALUE' Identifier (('TYPED' | '::')? Type)? '=' Expr
GqlStatementBlock ::= GqlPart GqlBlockRest
GqlBlockRest ::= GqlPart* (QueryConjunction GqlPart+)* ('NEXT' YieldClause? GqlPart+ (QueryConjunction GqlPart+)*)*
QueryConjunction ::= ('UNION' | 'EXCEPT' | 'INTERSECT') SetQuantifier? | 'OTHERWISE'
GqlPart ::= GqlPartCommon | 'INSERT' InsertGraphBody | 'SET' SetGraphItems | 'DELETE' DeleteItems
GqlPartCommon ::= 'USE' GraphReference
                | MatchStatement
                | 'OPTIONAL' (MatchStatement | '{' MatchStatement+ '}' | '(' MatchStatement+ ')' | CallStatement)
                | 'LET' LetDefinition (',' LetDefinition)*
                | 'FOR' Identifier 'IN' Additive ('WITH' ('ORDINALITY' | 'OFFSET') Identifier)?
                | 'FILTER' 'WHERE'? Expr
                | OrderByClause
                | ('OFFSET' | 'SKIP') Expr
                | 'LIMIT' Expr
                | 'RETURN' ('NO' 'BINDINGS' | SetQuantifier? ('*' | ReturnItem (',' ReturnItem)*) GroupByClause?)
                | 'FINISH'
                | 'REMOVE' RemoveItem (',' RemoveItem)*
                | ('DETACH' | 'NODETACH') 'DELETE' DeleteItems
                | CallStatement
                | '{' GqlProcedureBody '}'
MatchStatement ::= 'MATCH' GraphPattern ('YIELD' Identifier (',' Identifier)*)?
LetDefinition ::= 'VALUE' Identifier (('TYPED' | '::')? Type)? '=' Expr
                | Identifier '=' Expr
ReturnItem ::= Expr ('AS' Identifier)?
YieldClause ::= 'YIELD' Identifier ('AS' Identifier)? (',' Identifier ('AS' Identifier)?)*
/* Inline procedure calls only: named procedure calls run stored user code, which rule 6 bans. */
CallStatement ::= 'CALL' ('(' IdentifierList? ')')? '{' GqlProcedureBody '}'
InsertGraphBody ::= InsertPath (',' InsertPath)*
InsertPath ::= InsertNode (InsertEdge InsertNode)*
InsertNode ::= '(' InsertFiller ')'
InsertEdge ::= '-' ^'[' InsertFiller ']' ^'-' ^'>'
             | '<' ^'-' ^'[' InsertFiller ']' ^'-'
             | '~' ^'[' InsertFiller ']' ^'~'
InsertFiller ::= Identifier? ((':' | 'IS') LabelSet)? PropertyMap?
PropertyMap ::= '{' (Identifier ':' Expr (',' Identifier ':' Expr)*)? '}'
SetGraphItems ::= SetGraphItem (',' SetGraphItem)*
SetGraphItem ::= Identifier ('.' Identifier '=' Expr | '=' PropertyMap | (':' | 'IS') Identifier)
RemoveItem ::= Identifier ('.' Identifier | (':' | 'IS') Identifier)
DeleteItems ::= Expr (',' Expr)*

SchemaReference ::= SchemaPath | 'HOME_SCHEMA' | 'CURRENT_SCHEMA'
SchemaPath ::= '/' (Identifier ('/' Identifier)*)?
GraphReference ::= CatalogName | 'CURRENT_GRAPH' | 'CURRENT_PROPERTY_GRAPH' | 'HOME_GRAPH' | 'HOME_PROPERTY_GRAPH'
CatalogName ::= Name | '/' Identifier ('/' Identifier)*
```

### Grammar: Graph patterns

Shared by GQL's MATCH, CrossQL's MATCH step and SQL/PGQ's GRAPH_TABLE. Arrows are written with single-character
tokens that must touch (`-[`, `]->`, `<-`, `~>` ...), so `a<-1` is still `a < -1` in an expression.

```ebnf
GraphPattern ::= MatchMode? PathPattern (',' PathPattern)* ('KEEP' PathPrefix)? ('WHERE' Expr)?
MatchMode ::= 'REPEATABLE' ('ELEMENT' 'BINDINGS'? | 'ELEMENTS')
            | 'DIFFERENT' ('EDGE' 'BINDINGS'? | 'EDGES' | 'RELATIONSHIP' 'BINDINGS'? | 'RELATIONSHIPS')
PathPattern ::= (Identifier '=')? PathPrefix? PathPatternExpression
PathPrefix ::= PathMode PathOrPaths?
             | 'ALL' 'SHORTEST'? PathMode? PathOrPaths?
             | 'ANY' ('SHORTEST' | PathCount)? PathMode? PathOrPaths?
             | 'SHORTEST' PathCount? PathMode? PathOrPaths? ('GROUP' | 'GROUPS')?
PathMode ::= 'WALK' | 'TRAIL' | 'SIMPLE' | 'ACYCLIC'
PathOrPaths ::= 'PATH' | 'PATHS'
PathCount ::= EXACT_NUMBER | PARAMETER
/* `|` is path union and `|+|` multiset alternation. */
PathPatternExpression ::= PathTerm ('|' (^'+' ^'|')? PathTerm)*
PathTerm ::= PathFactor+
PathFactor ::= PathPrimary GraphQuantifier?
GraphQuantifier ::= '*' | '+' | '?' | '{' (EXACT_NUMBER (',' EXACT_NUMBER?)? | ',' EXACT_NUMBER) '}'
PathPrimary ::= '(' ParenthesizedPathContent ')' | EdgePattern
/* After `(`: a node pattern, or a parenthesized path pattern (which may name a subpath, `(p = ...)`). */
ParenthesizedPathContent ::= Identifier ('=' SubpathBody | NodeFillerAfterVariable)
                           | NodeFillerAfterVariable
                           | PathMode PathOrPaths? PathPatternExpression ('WHERE' Expr)?
                           | PathPatternExpression ('WHERE' Expr)?
SubpathBody ::= (PathMode PathOrPaths?)? PathPatternExpression ('WHERE' Expr)?
NodeFillerAfterVariable ::= ((':' | 'IS') LabelExpression)? ('WHERE' Expr | PropertyMap)?
EdgePattern ::= '-' ( ^'[' ElementFiller ']' ^'-' ^'>'?
                    | ^'/' SimplifiedContents '/' ^'-' ^'>'?
                    | ^'>' )?
              | '<' ( ^'-' (^'[' ElementFiller ']' ^'-' ^'>'? | ^'/' SimplifiedContents '/' ^'-' ^'>'? | ^'>')?
                    | ^'~' (^'[' ElementFiller ']' ^'~' | ^'/' SimplifiedContents '/' ^'~')? )
              | '~' ( ^'[' ElementFiller ']' ^'~' ^'>'?
                    | ^'/' SimplifiedContents '/' ^'~' ^'>'?
                    | ^'>' )?
ElementFiller ::= Identifier? NodeFillerAfterVariable
LabelExpression ::= LabelTerm ('|' LabelTerm)*
LabelTerm ::= LabelFactor ('&' LabelFactor)*
LabelFactor ::= '!' LabelFactor | Identifier | '%' | '(' LabelExpression ')'
/* Simplified path patterns, `-/ A B /->`. */
SimplifiedContents ::= SimplifiedTerm ('|' (^'+' ^'|')? SimplifiedTerm)*
SimplifiedTerm ::= SimplifiedConjunction+
SimplifiedConjunction ::= SimplifiedTertiary GraphQuantifier? ('&' SimplifiedTertiary GraphQuantifier?)*
SimplifiedTertiary ::= ('<' ^'~'? | '~' | '-')? '!'? (Identifier | '(' SimplifiedContents ')') '>'?

/* SQL/PGQ: GRAPH_TABLE in FROM. */
GraphTable ::= 'GRAPH_TABLE' '(' GraphReference 'MATCH' GraphPattern 'COLUMNS' '(' Expr ('AS' Identifier)? (',' Expr ('AS' Identifier)?)* ')' ')'
```

### Grammar: Expressions

Precedence, loosest first: OR, XOR, AND, NOT, predicates (comparisons, IS, IN, LIKE, BETWEEN, HAS, label tests),
`+ - ||`, `* / %`, unary signs, NAVIGATE, postfix (member access, subscripts, calls, COLLATE, AT TIME ZONE).

```ebnf
Expr ::= XorExpr ('OR' XorExpr)*
XorExpr ::= AndExpr ('XOR' AndExpr)*
AndExpr ::= NotExpr ('AND' NotExpr)*
NotExpr ::= 'NOT' NotExpr | Predicate
Predicate ::= Additive PredicateTail*
PredicateTail ::= ComparisonOperator (('ALL' | 'ANY' | 'SOME') '(' Query ')' | Additive)
                | 'IS' 'NOT'? IsTest
                | 'NOT' NegatablePredicate
                | NegatablePredicate
                | ':' LabelExpression
                | 'OVERLAPS' Additive
NegatablePredicate ::= 'BETWEEN' ('ASYMMETRIC' | 'SYMMETRIC')? Additive 'AND' Additive
                     | 'IN' Additive
                     | 'LIKE' Additive ('ESCAPE' Additive)?
                     | 'SIMILAR' 'TO' Additive ('ESCAPE' Additive)?
                     | 'LIKE_REGEX' Additive ('FLAG' Additive)?
                     | 'HAS' DocumentPath
ComparisonOperator ::= '=' | '<>' | '!=' | '<' | '>' | '<=' | '>='
IsTest ::= IsTestWord
         | ('DISTINCT' 'FROM' | ('SOURCE' | 'DESTINATION' | 'ANCESTOR' | 'DESCENDANT') 'OF') Additive
IsTestWord ::= 'NULL' | 'TRUE' | 'FALSE' | 'UNKNOWN'
             | 'JSON' ('VALUE' | 'ARRAY' | 'OBJECT' | 'SCALAR')? (('WITH' | 'WITHOUT') 'UNIQUE' 'KEYS'?)?
             | 'LABELED' LabelExpression
             | 'DIRECTED'
             | 'TYPED' Type

Additive ::= Multiplicative (('+' | '-' | '||') Multiplicative)*
Multiplicative ::= Unary (('*' | '/' | '%') Unary)*
Unary ::= ('+' | '-') Unary | 'LEVEL' 'OF' Unary | Navigated
/* `doc NAVIGATE path`: a document path (DB 62), with JSON path semantics. `AS type` gives the value's type, as
   JSON_VALUE's RETURNING does. */
Navigated ::= Postfix ('NAVIGATE' DocumentPath ('AS' Type)?)*
/* CAST's operand: the same expressions, except that a NAVIGATE path takes no `AS type` (CAST's own `AS` follows),
   unless it is in parentheses: `CAST((d NAVIGATE p AS TEXT) AS INT)`. */
CastOperand ::= CastXor ('OR' CastXor)*
CastXor ::= CastAnd ('XOR' CastAnd)*
CastAnd ::= CastNot ('AND' CastNot)*
CastNot ::= 'NOT' CastNot | CastAdditive CastPredicateTail*
CastPredicateTail ::= ComparisonOperator (('ALL' | 'ANY' | 'SOME') '(' Query ')' | CastAdditive)
                    | 'IS' 'NOT'? CastIsTest
                    | 'NOT' CastNegatable
                    | CastNegatable
                    | ':' LabelExpression
                    | 'OVERLAPS' CastAdditive
CastNegatable ::= 'BETWEEN' ('ASYMMETRIC' | 'SYMMETRIC')? CastAdditive 'AND' CastAdditive
                | 'IN' CastAdditive
                | 'LIKE' CastAdditive ('ESCAPE' CastAdditive)?
                | 'SIMILAR' 'TO' CastAdditive ('ESCAPE' CastAdditive)?
                | 'LIKE_REGEX' CastAdditive ('FLAG' CastAdditive)?
                | 'HAS' DocumentPath
CastIsTest ::= IsTestWord
             | ('DISTINCT' 'FROM' | ('SOURCE' | 'DESTINATION' | 'ANCESTOR' | 'DESCENDANT') 'OF') CastAdditive
CastAdditive ::= CastMultiplicative (('+' | '-' | '||') CastMultiplicative)*
CastMultiplicative ::= CastUnary (('*' | '/' | '%') CastUnary)*
CastUnary ::= ('+' | '-') CastUnary | 'LEVEL' 'OF' CastUnary | Postfix ('NAVIGATE' DocumentPath)*

DocumentPath ::= ('LAX' | 'STRICT')? DocumentFirstStep DocumentStep*
DocumentFirstStep ::= Identifier | '*' | '[' DocumentSubscript ']'
DocumentStep ::= '.' (Identifier | '*') | '[' DocumentSubscript ']'
/* `[*]`, `[0, 2 TO 4]`, and a filter on the elements selected: `[* WHERE qty > 1]`. In the filter, bare names are
   fields of the element and `@` is the element itself, as in SQL/JSON paths; `@` anywhere else is a bind error. */
DocumentSubscript ::= ('*' | DocumentIndex (',' DocumentIndex)*) ('WHERE' Expr)?
DocumentIndex ::= Additive ('TO' Additive)?

Postfix ::= Primary PostfixOperator* ('COLLATE' Name)?
/* A call follows a name, as in the standard's <routine invocation> and <method invocation>: `f(x)`, `s.f(x)`,
   `v.m(x)`. */
PostfixOperator ::= '.' (Identifier CallTail? | '*')
                  | '[' Expr ']'
                  | 'AT' ('TIME' 'ZONE' Primary | 'LOCAL')
CallTail ::= '(' CallArguments? ')' CallModifier*
CallArguments ::= '*' | SetQuantifier? Expr (',' Expr)* OrderByClause?
CallModifier ::= 'FILTER' '(' 'WHERE' Expr ')'
               | 'WITHIN' 'GROUP' '(' OrderByClause ')'
               | 'OVER' (Identifier | '(' WindowSpecification ')')
               | ('RESPECT' | 'IGNORE') 'NULLS'

Primary ::= Literal
          | PARAMETER
          | '?'
          | '@'
          | Identifier CallTail?
          | '(' ParenthesizedExpr ')'
          | '[' (Expr (',' Expr)*)? ']'
          | 'LIST' '[' (Expr (',' Expr)*)? ']'
          | 'ARRAY' ('[' (Expr (',' Expr)*)? ']' | '(' Query ')')
          | 'PATH' '[' Expr (',' Expr)* ']'
          | 'RECORD'? '{' (Identifier ':' Expr (',' Identifier ':' Expr)*)? '}'
          | 'ROW' '(' Expr (',' Expr)* ')'
          | 'CASE' Expr? ('WHEN' Expr 'THEN' Expr)+ ('ELSE' Expr)? 'END'
          | 'CAST' '(' CastOperand 'AS' Type ')'
          | 'EXTRACT' '(' DatetimeField 'FROM' Expr ')'
          | 'SUBSTRING' '(' Expr 'FROM' Expr ('FOR' Expr)? ')'
          | 'TRIM' '(' (('LEADING' | 'TRAILING' | 'BOTH') Expr? 'FROM' Expr | Expr ('FROM' Expr)?) ')'
          | 'OVERLAY' '(' Expr 'PLACING' Expr 'FROM' Expr ('FOR' Expr)? ')'
          | 'CURRENT_DATE' | 'CURRENT_TIME' | 'CURRENT_TIMESTAMP' | 'LOCALTIME' | 'LOCALTIMESTAMP'
          | ('DATE' | 'TIME' | 'TIMESTAMP' | 'DATETIME' | 'DURATION') StringLiteral?
          | 'INTERVAL' StringLiteral IntervalQualifier
          | 'EXISTS' ('(' (Query | MatchStatement+) ')' | '{' (GraphPattern | GqlProcedureBody) '}')
          | 'GROUPING' '(' Expr (',' Expr)* ')'
          | 'VALUE' '{' GqlProcedureBody '}'
          | 'DEFAULT'
          | JsonFunction
/* In parentheses: a row value or scalar subquery; a parenthesized operand may continue as a query. */
ParenthesizedExpr ::= WithClause? SimpleQuery QueryRest
                    | Expr (',' Expr)* QueryRest
Literal ::= StringLiteral | NATIONAL_STRING | UNICODE_STRING | BINARY_STRING
          | EXACT_NUMBER | APPROXIMATE_NUMBER | 'TRUE' | 'FALSE' | 'UNKNOWN' | 'NULL'
/* Adjacent string literals are one string; the binder checks that a line break separates them. */
StringLiteral ::= CHARACTER_STRING+
DatetimeField ::= 'YEAR' | 'MONTH' | 'DAY' | 'HOUR' | 'MINUTE' | 'SECOND' | 'TIMEZONE_HOUR' | 'TIMEZONE_MINUTE'
IntervalQualifier ::= DatetimeField ('(' EXACT_NUMBER ')')? ('TO' DatetimeField ('(' EXACT_NUMBER ')')?)?
```

### Grammar: SQL/JSON

```ebnf
JsonFunction ::= 'JSON_VALUE' '(' JsonContext ',' Additive JsonPassing? ('RETURNING' Type)? JsonBehavior* ')'
               | 'JSON_QUERY' '(' JsonContext ',' Additive JsonPassing? ('RETURNING' JsonOutputType)? JsonWrapper? JsonQuotes? JsonBehavior* ')'
               | 'JSON_EXISTS' '(' JsonContext ',' Additive JsonPassing? JsonBehavior? ')'
               | 'JSON_OBJECT' '(' JsonObjectArgs ')'
               | 'JSON_ARRAY' '(' JsonArrayArgs ')'
               | 'JSON_OBJECTAGG' '(' JsonKeyValue JsonNullClause? JsonUniqueKeys? ('RETURNING' JsonOutputType)? ')'
               | 'JSON_ARRAYAGG' '(' Additive ('FORMAT' 'JSON')? OrderByClause? JsonNullClause? ('RETURNING' JsonOutputType)? ')'
               | 'JSON_SERIALIZE' '(' Additive ('FORMAT' 'JSON')? ('RETURNING' JsonOutputType)? ')'
               | 'JSON_SCALAR' '(' Expr ')'
               | 'JSON' '(' Additive ('FORMAT' 'JSON')? JsonUniqueKeys? ')'
JsonContext ::= Additive ('FORMAT' 'JSON')?
JsonPassing ::= 'PASSING' Additive 'AS' Identifier (',' Additive 'AS' Identifier)*
JsonBehavior ::= ('ERROR' | 'NULL' | 'TRUE' | 'FALSE' | 'UNKNOWN' | 'EMPTY' ('ARRAY' | 'OBJECT')? | 'DEFAULT' Additive) 'ON' ('EMPTY' | 'ERROR')
JsonWrapper ::= 'WITHOUT' 'ARRAY'? 'WRAPPER' | 'WITH' ('CONDITIONAL' | 'UNCONDITIONAL')? 'ARRAY'? 'WRAPPER'
JsonQuotes ::= ('KEEP' | 'OMIT') 'QUOTES' ('ON' 'SCALAR' 'STRING')?
JsonObjectArgs ::= JsonKeyValue (',' JsonKeyValue)* JsonConstructorOptions
                 | JsonConstructorOptions
JsonKeyValue ::= 'KEY'? Additive ('VALUE' | ':') Additive ('FORMAT' 'JSON')?
JsonArrayArgs ::= Additive ('FORMAT' 'JSON')? (',' Additive ('FORMAT' 'JSON')?)* JsonConstructorOptions
                | SimpleQuery QueryRest ('RETURNING' JsonOutputType)?
                | JsonConstructorOptions
JsonConstructorOptions ::= JsonNullClause? JsonUniqueKeys? ('RETURNING' JsonOutputType)?
JsonNullClause ::= ('NULL' | 'ABSENT') 'ON' 'NULL'
JsonUniqueKeys ::= ('WITH' | 'WITHOUT') 'UNIQUE' 'KEYS'?
JsonOutputType ::= ('JSON' | 'DOCUMENT' | 'TEXT' | 'VARCHAR' ('(' EXACT_NUMBER ')')? | ('CHARACTER' | 'CHAR') ('VARYING' '(' EXACT_NUMBER ')')? | 'CLOB' | 'BLOB' | 'BYTES') ('FORMAT' 'JSON')?

/* JSON_TABLE's paths are a string literal or a parameter, so `NESTED PATH [x]` can't be read two ways. */
JsonTable ::= 'JSON_TABLE' '(' JsonContext ',' JsonTablePath ('AS' Identifier)? JsonPassing? 'COLUMNS' '(' JsonTableColumn (',' JsonTableColumn)* ')' (('ERROR' | 'EMPTY' ('ARRAY')?) 'ON' 'ERROR')? ')'
JsonTablePath ::= StringLiteral | PARAMETER | '?'
JsonTableColumn ::= Identifier ('FOR' 'ORDINALITY' | Type ('FORMAT' 'JSON')? ('EXISTS')? ('PATH' JsonTablePath)? JsonWrapper? JsonQuotes? JsonBehavior*)
                  | 'NESTED' 'PATH'? JsonTablePath ('AS' Identifier)? 'COLUMNS' '(' JsonTableColumn (',' JsonTableColumn)* ')'
```

### Grammar: Types

The names here are the syntax; DB 23 defines the type system. GQL's type names are accepted so plain GQL parses.

```ebnf
Type ::= BaseType ('ARRAY' ('[' EXACT_NUMBER ']')? | 'MULTISET')*
BaseType ::= 'BOOLEAN' | 'BOOL'
           | 'SMALLINT' | 'INTEGER' | 'INT' | 'BIGINT'
           | 'INT8' | 'INT16' | 'INT32' | 'INT64' | 'INT128' | 'INT256'
           | 'UINT8' | 'UINT16' | 'UINT32' | 'UINT64' | 'UINT128' | 'UINT256' | 'USMALLINT' | 'UINT' | 'UBIGINT'
           | ('DECIMAL' | 'DEC' | 'NUMERIC') ('(' EXACT_NUMBER (',' EXACT_NUMBER)? ')')?
           | 'REAL' | 'DOUBLE' 'PRECISION'? | 'FLOAT' ('(' EXACT_NUMBER ')')?
           | 'FLOAT16' | 'FLOAT32' | 'FLOAT64' | 'FLOAT128' | 'FLOAT256'
           | ('CHARACTER' | 'CHAR') ('VARYING' '(' EXACT_NUMBER ')' | 'LARGE' 'OBJECT' | '(' EXACT_NUMBER ')')?
           | 'VARCHAR' '(' EXACT_NUMBER ')' | 'CLOB' | 'TEXT' | 'STRING' ('(' EXACT_NUMBER ')')?
           | 'BINARY' ('VARYING' '(' EXACT_NUMBER ')' | 'LARGE' 'OBJECT' | '(' EXACT_NUMBER ')')?
           | 'VARBINARY' '(' EXACT_NUMBER ')' | 'BLOB' | 'BYTES' ('(' EXACT_NUMBER ')')?
           | 'DATE'
           | ('TIME' | 'TIMESTAMP') ('(' EXACT_NUMBER ')')? (('WITH' | 'WITHOUT') 'TIME' 'ZONE')?
           | ('ZONED' | 'LOCAL') ('DATETIME' | 'TIME') | 'DATETIME'
           | 'INTERVAL' IntervalQualifier? | 'DURATION' '(' DatetimeField 'TO' DatetimeField ')'
           | 'UUID' | 'JSON' | 'DOCUMENT' | 'HIERARCHY'
           | 'NODE' | 'VERTEX' | 'EDGE' | 'RELATIONSHIP' | 'PATH'
           | 'ROW' '(' Identifier Type (',' Identifier Type)* ')'
           | 'RECORD'
           | 'LIST' '<' Type '>'
           | 'ANY'
```

### Grammar: Names

```ebnf
Identifier ::= IDENTIFIER | DELIMITED_IDENTIFIER | UNICODE_DELIMITED_IDENTIFIER | NonReservedWord
```

### Grammar: Reserved words

A keyword is reserved unless this rule lists it. The list is the largest that keeps the grammar LL(1) with its
exceptions: `check-grammar` checks that each word can be a name without a conflict and that no reserved word
could; `crossdb-crossql-corpus keywords` computes it, trying the keywords in alphabetical order.

```ebnf
NonReservedWord ::= 'ABSENT' | 'ACTION' | 'ADD' | 'AFTER' | 'AGGREGATE' | 'ALLOW' | 'ALTER' | 'ALWAYS'
                  | 'ANALYZE' | 'ANCESTOR' | 'ANCESTORS' | 'ASCENDING' | 'ASSERT' | 'ATOMIC' | 'BREADTH' | 'BUSINESS' | 'BY' | 'CHAIN'
                  | 'CHARACTERISTICS' | 'CHECK' | 'CLOSE' | 'COLUMN' | 'COLUMNS' | 'COMMITTED' | 'COMPRESSION'
                  | 'CONDITIONAL' | 'CONSTRAINT' | 'COPY' | 'CORRESPONDING' | 'CREATE' | 'CROSSQL' | 'CURRENT'
                  | 'CURRENT_SCHEMA' | 'CYCLE' | 'DATA' | 'DEFINE' | 'DEPENDENCY' | 'DEPTH' | 'DESCENDANT'
                  | 'DESCENDANTS' | 'DESCENDING' | 'DESCRIBE' | 'DESTINATION' | 'DIALECT' | 'DIRECTED' | 'EDGES'
                  | 'ELEMENT' | 'ELEMENTS' | 'ELSEIF' | 'EMPTY' | 'ERROR' | 'EXCLUDE' | 'EXPLAIN' | 'EXPORT' | 'EXTEND'
                  | 'FIRST' | 'FOLLOWING' | 'FORBID' | 'FOREIGN' | 'FORK' | 'FORMAT' | 'FUNCTIONAL' | 'GENERATED' | 'GQL' | 'HOME_SCHEMA'
                  | 'IDENTITY' | 'INCLUDE' | 'INCLUSIVE' | 'INDEX' | 'INTO' | 'INVERTED' | 'ISOLATION' | 'KEEP' | 'LABELED'
                  | 'LARGE' | 'LAST' | 'LEVEL' | 'MATCHED' | 'MATCHES' | 'MATCH_RECOGNIZE' | 'MAX' | 'MERGE'
                  | 'MULTIVALUED' | 'NAME' | 'NAVIGATE' | 'NEXT' | 'NO' | 'NULLABLE' | 'OMIT' | 'ONLY' | 'ORDINALITY'
                  | 'OTHERS' | 'OTHERWISE' | 'OUTER' | 'OVER' | 'OVERWRITE' | 'PARAMETER' | 'PARAMETERS' | 'PASSING'
                  | 'PAST' | 'PATHS' | 'PER' | 'PERCENT' | 'PIVOT' | 'POLICY' | 'PRECEDING' | 'PRESERVE' | 'PRIMARY'
                  | 'PROPERTIES' | 'QUOTES' | 'READ' | 'REASON' | 'REFERENCES' | 'RELATIONSHIPS'
                  | 'RELEASE' | 'RENAME' | 'REPLACE' | 'RESET' | 'SCAN' | 'SCHEMA' | 'SEARCH' | 'SERIALIZABLE' | 'SETS'
                  | 'SHOW' | 'SOURCE' | 'START' | 'SUBSET' | 'TABLES' | 'TEE' | 'TEMP' | 'TEMPORARY' | 'TIES'
                  | 'TRUNCATE' | 'TSQL' | 'TYPE' | 'UNCOMMITTED' | 'UNCONDITIONAL' | 'UNDIRECTED' | 'UNIQUE'
                  | 'UNMATCHED' | 'UNPIVOT' | 'UPDATE' | 'VARYING' | 'VERSIONS' | 'WITHIN' | 'WITHOUT' | 'WORK' | 'WRAPPER'
                  | 'WRITE' | 'YIELD' | 'ZONE'
IdentifierList ::= Identifier (',' Identifier)*
Name ::= Identifier ('.' Identifier)*
```


<!-- crossql:end grammar -->

### LL(1) exceptions

Each exception lets one rule look at more than one token to choose a branch. Every other rule is decided by one token, and the checker fails on any conflict that isn't listed here, or on an exception that no longer resolves a conflict.

<!-- crossql:begin exceptions -->
<!-- Generated by `crossdb-crossql-corpus render-grammar` from `crossdb/crates/crossdb-crossql/grammar/`: edit those files, not this region. -->

| Rule | Tokens of lookahead | Why |
| -- | -- | -- |
| `FetchCount` | 2 | ROW ONLY / ROW WITH (no count) vs ROW ( (a row value as the count) |
| `JsonObjectArgs` | 2 | NULL ON / ABSENT ON (the null clause) vs NULL VALUE / NULL : (a key) |
| `JsonArrayArgs` | 2 | NULL ON / ABSENT ON (the null clause) vs NULL , / NULL ) (an element) |
| `PathFactor` | 2 | { n or { , (a quantifier) vs { MATCH and the other statement starts (a nested statement block) |
| `IntervalQualifier` | 2 | TO DAY (the end field) vs TO and an expression (a document subscript range) |
| `Navigated` | 2 | AS and a type keyword (the path's type) vs AS and a name (an alias after the expression) |
| `CallTail` | 3 | FILTER ( WHERE (an aggregate filter) vs FILTER ( and a condition (the GQL FILTER statement after LET or FOR) |
| `IsTestWord` | 3 | IS JSON VALUE then WITH, or anything but a name and = (the JSON test) vs VALUE name = (a GQL VALUE binding after the test) |
| `Unary` | 2 | LEVEL OF (the hierarchy level) vs a column named level |
| `CastUnary` | 2 | LEVEL OF (the hierarchy level) vs a column named level |
| `FrameBound` | 2 | CURRENT ROW vs a column named current |
| `AfterMatchSkip` | 2 | TO NEXT ROW, TO FIRST x, TO LAST x vs a pattern variable named next, first or last |
| `AlterTableAction` | 2 | ADD COLUMN x, DROP COLUMN x, ALTER COLUMN x, ADD UNIQUE ( vs a column named column or unique |
| `TableElement` | 2 | UNIQUE ( (a constraint) vs a column named unique |
| `Rule5Declaration` | 2 | , ( (another JOIN DEPENDENCY component) vs , and the next table element |
| `GqlPartCommon` | 2 | RETURN NO BINDINGS vs a returned column named no |
| `DropStatement` | 2 | DROP GRAPH TYPE x vs a graph named type |
| `BaseType` | 2 | TIME WITH TIME ZONE vs a WITH that follows the type, such as WITH ORDINALITY |
| `GroupingElement` | 2 | ( ) (the empty grouping set) vs ( and an expression; GROUPING SETS vs GROUPING ( (the GROUPING function as a key) |

<!-- crossql:end exceptions -->

## Conformance

The **conformance corpus** pins down what CrossQL 1 accepts, rejects and returns. Every implementation must agree with every case. Its files are in `crossdb/testing/crossdb-crossql-corpus/golden/crossql-corpus/v1/`, in the [CrossQL corpus format](CrossDB-CrossQL-Corpus-Format), and they are frozen like golden files.

| Command (from `crossdb/`) | Checks |
| -- | -- |
| `cargo run -p crossdb-crossql-corpus -- check-grammar` | The grammar is LL(1) apart from its exceptions; the reserved-word list is as short as it can be; every corpus query and setup lexes and parses as its case expects |
| `cargo run -p crossdb-crossql-corpus -- check-corpus` | The corpus files: names, ids, references, spec anchors on this page, error codes against the catalogue |
| `cargo run -p crossdb-crossql-corpus -- render-grammar --check` | The generated sections of this page match the grammar file and the error catalogue |
| `cargo run -p crossdb-crossql-corpus -- check-parser` | Every setup and case through the parser (DB 35): every valid query, and every query whose error is a `bind` or `run` error, parses; each is printed and parses back to the same tree; every `lex` and `parse` error case gets its code and exact span as the parser's first diagnostic. T-SQL cases wait for DB 50 |
| `cargo run -p crossdb-crossql-corpus -- check-binder` | Every case through the binder (DB 36), after its setups are bound into an in-memory catalog: every `bind` error case gets its code and exact span; every valid case, and every case whose error is a `run` error, binds, with the result columns the case lists. Two frozen cases are overrides, listed with their reasons in `src/binder.rs`; their corrected cases are in `expr-02.cqc` and `ddl-03.cqc`, and `expr-02.cqc`, `query-02.cqc` and `gql-02.cqc` add cases for `CQ-QRY-0006`, `CQ-QRY-0007`, `CQ-COLL-0001`, `CQ-COLL-0002` and `CQ-GRAPH-0006`. `CQ-AUTH-0001` has no corpus case, since corpus sessions are allowed everything; a unit test in `crossdb-bind` covers it. T-SQL cases wait for DB 50 |
| `cargo run -p crossdb-crossql-corpus -- gen-functions --check` | The binder's overload table matches `grammar/functions-1.txt` |
| `cargo run -p crossdb-crossql-corpus -- check-lower` | Every case that binds is lowered to the logical IR (DB 37), and its IR text reads back canonically; a case that expects a lowering error gets its code |

The checker's recognizer only knows the grammar: it can't tell two `parse` errors apart, and it can't run `bind` or `run` checks. The parser (`check-parser`) tells the `lex` and `parse` codes apart; the binder (`check-binder`) checks the `bind` codes; the `run` checks need DB 167a, which must pass the same corpus.

## Parser

DB 35 (JAM-762) built CrossQL 1's lexer and parser, in `crossdb/crates/crossdb-crossql`. This section describes how it reads text; the language is the rest of this page. The binder (DB 36, [Binder](#binder)) checks names and types on its tree.

- **Lexer** (`src/lex.rs`). Hand-written, one pass over the script. It follows [Lexical structure](#lexical-structure), switches to the GQL lexical rules for GQL statements, and records whether each token touches the one before it (for graph arrows). Identifier characters come from `crossdb_unicode::ident` (DB 24b).
- **Parser** (`src/parse/`). Hand-written recursive descent: one function per grammar rule or small group of rules, choosing a branch by one token except at the [LL(1) exceptions](#ll1-exceptions), where it looks two or three tokens ahead. It parses every statement of this page, in both dialects; T-SQL statements wait for DB 50.
- **Tree** (`src/ast.rs`). Each statement gets its own arena of typed nodes (statements, queries, table references, expressions, pipe steps, graph patterns, types, SQL/JSON functions and the schema statements). Each node has its byte span in the text. Nodes the language keeps distinct stay distinct: `(a + b)` is a parenthesized expression, so printing the tree gives back the grouping as written.
- **Errors** (`src/error.rs`, `src/suggest.rs`). As [Lex and parse errors](#lex-and-parse-errors) says.
- **Canonical text** (`src/print.rs`). The tree printed back as CrossQL: keywords in capitals, one space between tokens, names and literals as written. Where the language has two spellings the printer writes one: `JOIN` for `INNER JOIN`, `OFFSET` for `SKIP`. The text parses to the same tree: `check-parser` checks this for every corpus query.
- **Fingerprints** (`src/fingerprint.rs`). For the Query Store (DB 44, planned). Two statements that differ only in literal values, parameters, the length of a list of constants, the case of unquoted names, spacing or comments get the same fingerprint. It is the canonical text with literals and parameters written `?`, lists of constants (an `IN` list, `VALUES` rows, a bracketed list) written `?...`, unquoted names case-folded (Unicode default case folding, The Unicode Standard section 3.13) and the `DIALECT` header left out; then its XXH3-64 hash with seed 0 (`crossdb_prims::xxhash`, DB 4). The JSON keys of `NAVIGATE` and `HAS` paths keep their case, because they match exactly. Plain dot access (`o.details.priority`) is folded: the parser can't tell a column from a document field there. The dialect is kept beside the hash, so the same text in two dialects gives two fingerprints.
- **Metrics** (`src/metrics.rs`). `parse` itself records nothing. `parse_observed` parses the same way, times the call, fingerprints each statement, and records in a `ParseMetrics` registered in a [DB 11](CrossDB-Architecture#errors-diagnostics-and-telemetry-db-11) metrics registry. It returns the script with its fingerprints. The metrics, all exported through DB 11's exporters:

  | Name | Kind | Unit | Attributes | What it counts |
  | -- | -- | -- | -- | -- |
  | `crossql.parse.duration` | exponential histogram, scale 3 | `ns` | | time to lex and parse one script, measured with `std::time::Instant` |
  | `crossql.parse.statements` | exponential histogram, scale 3 | `{statement}` | | statements parsed without error, per script |
  | `crossql.parse.errors` | counter | `{error}` | `code`, `sqlstate` | every diagnostic reported, by catalogue code |
  | `crossql.parse.fingerprints` | counter | `{statement}` | `dialect` | statements fingerprinted |
  | `crossql.parse.fingerprints.distinct` | gauge | `{fingerprint}` | `dialect` | estimated distinct fingerprints: a HyperLogLog sketch of the hashes, 4096 registers, one per dialect, read with Ertl's improved raw estimator ([arXiv 1702.01284](https://arxiv.org/abs/1702.01284), equation 32) |

  A series with attributes appears once its count is above zero. The standard error of a 4096-register HyperLogLog is about 1.04/√4096 = 1.6% (Flajolet et al., [HyperLogLog, 2007](https://algo.inria.fr/flajolet/Publications/FlFuGaMe07.pdf)); `tests/metrics.rs` checks 5,000 shapes come within 5%.
- **Stack.** With the 256-level limit, the parser needs up to 4 MiB of stack. Code that calls it runs it on a thread with at least that much: `tests/depth.rs` parses every nesting construct at the limit on a 4 MiB thread.

## Collations

A collation decides how text is compared and sorted: which letters are equal, which come first, and whether case and accents matter. In CrossDB a collation is named by a string. The planned `COLLATE` clause and index definitions take this string. Today `crossdb_unicode::collation::Collation::resolve` turns a name into a resolved collation (`crossdb/crates/crossdb-unicode/src/collation/mod.rs`).

Two naming forms are accepted: BCP 47 language tags with Unicode collation keys, and SQL Server Windows collation names. A name that is a SQL Server name is read as one; any other name is read as BCP 47.

Since DB 24 (JAM-751), a resolved collation also compares strings: `Collation::compare` and `Collation::sort_key` implement the Unicode Collation Algorithm ([UTS #10](https://www.unicode.org/reports/tr10/)) with the DUCET or the CLDR root and the CLDR tailorings, and an index on a collated `TEXT` column stores the sort key in the format [`uca-sortkey/1`](CrossDB-Sort-Key-Format). The planned `COLLATE` clause will use them.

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

- **Flags.** `CI`/`CS` (case), `AI`/`AS` (accents), `KS` (kana type), `WS` (width) and `VSS` (variation selectors) are kept exactly as given. UCA strengths cannot express every combination: `CS_AS` without `WS` is case-sensitive but width-insensitive, while UCA's tertiary level distinguishes both. So CrossDB adds its own comparison options for these flags, defined in [CrossDB Sort Key Format, "SQL Server names"](CrossDB-Sort-Key-Format): `_AS` keeps accents, `_KS` and `_WS` keep the tertiary level, `_CS` alone adds a case level, `_VSS` keeps variation selectors, and without `_CS` text is case-folded first (simple case folding).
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

Every resolved collation has a version: format 2, plus an XXH3-128 hash of everything an index's keys depend on. That is the Unicode and CLDR versions, the sort-key format (`uca-sortkey/1`), the base order, the tailoring rules, the resolved settings and flags, and digests of the generated root and tailoring tables, so even a generator fix under the same Unicode and CLDR versions changes it (DB 24, approved by the user; `crossdb/crates/crossdb-unicode/src/collation/version.rs`). Format 1 hashed the sources only.

- Two names with the same order have the same version. For example, `nb` and `no` share one, and so do `de`, `fr` and `und`.
- An index records the version it was built with. `affected()` lists the indexes to rebuild: those whose recorded version differs from the current one, or whose name no longer resolves.
- Rebuilds run on request. Automatic rebuild is planned (JAM-946).
- Versions are not yet written to disk. When the catalog stores them (DB 25), their encoding becomes a registered format (rule 14).
- The versions and the stale indexes are reported as the events `unicode.tables`, `collation.versions` and `collation.index_stale` (DB 24), through DB 11's exporters.

## Binder

DB 36 (JAM-763) built CrossQL 1's semantic analysis, in `crossdb/crates/crossdb-bind`, over the catalog interface in `crossdb/crates/crossdb-catalog`. It takes one parsed statement and a catalog and returns a bound tree: every name resolved, every expression typed with its nullability and collation, every call resolved to an overload, and the privileges the statement needs. Its errors are the `bind` codes of the [error catalogue](#error-catalogue), each with the span of the text it is about. How the code works is in the [Code Guide](CrossDB-Code-Guide#db-36-the-crossql-binder).

- **Tables.** A table name matches a table created with the same name parts; a temporary table hides a permanent one of the same name. There is no default schema or search path yet (planned: DB 25). A `REFERENCES` target is checked only when the catalog has it; a missing one is left to DB 25.
- **Parameters.** The caller may give a parameter's type, as PostgreSQL's Parse message may ([Message Formats](https://www.postgresql.org/docs/current/protocol-message-formats.html)). The rest take the type of their context, and a parameter with neither is `CQ-TYPE-0002`.
- **Numeric literals.** An integer is `INT32` if it fits, else `INT64`, `INT128`, `INT256`; a number with a point is `DECIMAL` with its own digits (`12.5` is `DECIMAL(3, 1)`); a number with an exponent is `FLOAT64`. An integer too large for `INT256` is `CQ-RUN-0002`.
- **Arithmetic.** Mixed numbers follow DuckDB's implicit casts ([Typecasting](https://duckdb.org/docs/stable/sql/data_types/typecasting)), extended to the 128- and 256-bit integers and the extra float widths. `DECIMAL` results follow SQL Server's precision and scale rules with the same 38-digit cap ([Precision, scale, and length](https://learn.microsoft.com/en-us/sql/t-sql/data-types/precision-scale-and-length-transact-sql)). `SUM` and `AVG` are in [Functions](#functions).
- **Collations.** Each `TEXT` expression has a collation and a derivation, as the SQL standard defines and PostgreSQL implements ([Collation Concepts](https://www.postgresql.org/docs/current/collation.html)): explicit (`COLLATE`), implicit (from a column) or none. Two different explicit collations are `CQ-COLL-0001`; two different implicit ones, where a collation is needed, are `CQ-COLL-0002`. A name that doesn't resolve is `CQ-COLL-0003`. `COLLATE` on a non-`TEXT` expression is `CQ-TYPE-0001`.
- **Grouping.** In a query with `GROUP BY`, aggregates or `HAVING`, every output reads grouping keys or aggregates only (`CQ-QRY-0001`). A window function runs over the grouped rows, so its arguments and window may use aggregates and grouping keys too. An aggregate where aggregates aren't allowed is `CQ-QRY-0006`.
- **Column lists.** A derived table's or common table expression's column list with more names than the query has columns is `CQ-QRY-0007`; fewer names rename the first columns, as in PostgreSQL.
- **Graphs.** A pattern label the graph doesn't have is accepted: no element table has it, so the pattern matches no rows. A GQL `INSERT` of an element whose label no element table of its kind has is `CQ-GRAPH-0006`, since the element would have no table to go in. An edge table's endpoint key with no `REFERENCES` is matched to a foreign key of the edge table; if none matches, it is `CQ-NAME-0002`.
- **Names the binder gives.** An expression with no alias and no column name has no name. `UNNEST` gives a column `unnest`, and `ordinality` with `WITH ORDINALITY`. `PIVOT` with one aggregate names each column by its value alias; with several, `<aggregate alias>_<value alias>` (`agg1`, `agg2`, … for an aggregate with no alias). `LEVEL OF`, a hierarchy step's depth column and a recursive query's `SEARCH ... SET` column are `INT64`.
- **Privileges.** Each privilege the statement needs is listed (action, object and, for column privileges, the columns), and an `Authorizer` decides; a refusal is `CQ-AUTH-0001` over the statement. Until roles and grants exist (planned: DB 103), every session is allowed everything.
- **`EXPORT DATA`** is `CQ-PIPE-0007` until DB 85 and DB 127 (`CQ-PIPE-0008` is not reported yet).
- **Metrics.** `bind_observed` records `crossql.bind.duration` (a histogram, in nanoseconds) and `crossql.bind.errors` (a counter by `code`, `sqlstate` and `model`) in a DB 11 metrics registry.

## Version history

| Version | Since | Change |
| -- | -- | -- |
| CrossQL 1 | DB 167 (JAM-894) | First version. The Collations section moved here unchanged from CrossDB SQL Reference (DB 24a). |
| CrossQL 1 | DB 35 (JAM-762) | The parser: [Lex and parse errors](#lex-and-parse-errors), [Parser](#parser), `check-parser`, and `CQ-SYN-0007` for statements nested more than 256 levels deep. |
| CrossQL 1, minor revision | ORM 3 (JAM-960) | [Rule 5 declarations](#rule-5-declarations): `BUSINESS KEY`, `FUNCTIONAL DEPENDENCY`, `MULTIVALUED DEPENDENCY`, `JOIN DEPENDENCY` and `PATH` table constraints, and the `NULLABLE REASON` and `ATOMIC REASON` column options. New non-reserved words: `ATOMIC`, `BUSINESS`, `DEPENDENCY`, `FUNCTIONAL`, `MULTIVALUED`, `NULLABLE`, `REASON`. Corpus file `ddl-02.cqc`. |
| CrossQL 1, minor revision | DB 46 (JAM-773) | [Plans and EXPLAIN](#plans-and-explain): `EXPLAIN [ANALYZE]`, `SET SESSION SCAN POLICY FORBID \| ALLOW`, `PATH … ALLOW SCAN '…'`, the `plan` stage and `CQ-PLAN-0001` to `CQ-PLAN-0004`. New non-reserved words: `ALLOW`, `ANALYZE`, `EXPLAIN`, `FORBID`, `POLICY`, `SCAN`. Corpus file `plan-01.cqc`. |
| CrossQL 1, minor revision | DB 18 (JAM-745) | [JSON Schemas](#json-schemas): `CREATE JSON SCHEMA`, `DROP JSON SCHEMA`, the `JSON SCHEMA` column constraint and `JSON_SCHEMA_VALID`; codes `CQ-DDL-0006` to `CQ-DDL-0009`, `CQ-DML-0009` and `CQ-NAME-0006`. No new words. |
| CrossQL 1, minor revision | DB 18 (JAM-745) | [Key-value tables](#key-value-tables): `WITH (MODEL = RELATIONAL \| KEY_VALUE)` on `CREATE TABLE`; codes `CQ-DDL-0010` and `CQ-DDL-0011`. No new words. Corpus file `ddl-04.cqc`. |
| CrossQL 1, minor revision | DB 18 (JAM-745) | [Wide-column tables](#wide-column-tables): `MODEL = WIDE_COLUMN` and `MAX_VERSIONS = n`; `ASC` and `DESC` in `PRIMARY KEY (…)`; the pipe step `VERSIONS n`; code `CQ-PIPE-0009`. One new non-reserved word, `VERSIONS`. Corpus file `ddl-05.cqc`. |
