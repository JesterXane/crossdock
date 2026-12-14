# CrossDB CrossQL Corpus Format

_Last updated: 2026-12-14, during JAM-1057 (DB 46b and DB 167a): the withdrawn lists for versions 1 and 2._

`crossql-corpus/1` is the file format of the **CrossQL conformance corpus**: the test cases that pin down what [CrossQL 1](CrossDB-CrossQL-Reference) accepts, rejects and returns. Every implementation of CrossQL must agree with every case. The format is our own, a UTF-8 text format, and it is **test-only**: the crate that reads and writes it, `crossdb-crossql-corpus` (`crossdb/testing/crossdb-crossql-corpus`), is in the `test` layer and never ships.

Rule 14 applies. The format was specified on this page before any code read or wrote it. It is registered in `crossdb/formats.txt` as `crossql-corpus 1`. Its golden directory, `crossdb/testing/crossdb-crossql-corpus/golden/crossql-corpus/v1/`, **is the corpus itself**: every corpus file is a golden file, listed in that directory's `DIGESTS`, so the format gate (`crossdb-policy formats --base`) rejects any change to or deletion of a merged case. New cases go in new files. This keeps CrossQL 1's compatibility promise: a query the corpus says is valid stays valid, with the same result, in every later version. The format and the corpus layout were approved by the user on 2026-12-09 (JAM-894).

The case layout follows the record style of SQLite's [sqllogictest](https://sqlite.org/sqllogictest/doc/trunk/about.wiki), a header followed by the query text and a separator before the expected results. The keywords, fences and value notation are our own.

## Files

- A corpus file has the extension `.cqc` and sits directly in the golden directory (no subdirectories, because `DIGESTS` lists the files of one directory).
- Its name is `<family>-<nn>.cqc`: a [family](#families) and a two-digit number from `01`, for example `pipe-01.cqc`. A new file in a family takes the next number.
- The bytes are **UTF-8**, with no byte-order mark. Lines end with **LF** (U+000A) only. A CR byte (U+000D) anywhere is an error. The last line ends with LF.
- The first line is exactly `crossql-corpus 1`.
- After it come **items**, each starting on its own line: [cases](#cases), [setups](#setups), comment lines and blank lines.
  - A **comment line** is `#` alone, or `#` followed by a space and any text. Comments may appear only between items.
  - A **blank line** is empty. Blank lines may appear only between items.

**Canonical form.** The reader is strict: tokens on header lines are separated by exactly one space, with no space at the start or end of a line. So every file the reader accepts is in canonical form, and writing what was read gives back the same bytes. The tests check this on every golden file (`write(read(file)) == file`).

Corpus files are checked out with their bytes unchanged on every platform: `.gitattributes` marks golden files `-text`. It also sets `diff` for `*.cqc`, so that reviews show corpus changes as text.

## Cases

A case is one query and what must happen when it runs:

```
case pipe-where-after-from
spec CrossDB-CrossQL-Reference#pipe-syntax
given orders-basic
expect valid
FROM orders
|> WHERE status = 'late'
|> SELECT id
----
order any
column id BIGINT
row 10231
row 10244
====
```

The header lines come first, in this order:

| Line | Count | Content |
| -- | -- | -- |
| `case <id>` | 1 | The case's [id](#ids). |
| `spec <page>#<anchor>` | 1 or more | The section of the spec that the case tests: a page in `docs/wiki/` (without `.md`) and a heading anchor on it, as GitHub derives it. The anchor must exist. |
| `dialect <dialect>` | 0 or 1 | The dialect the query is written in: `crossql-1`, `gql` or `tsql` ([CrossQL Reference, "Dialects"](CrossDB-CrossQL-Reference#dialects)). The default is `crossql-1`. CrossQL has had no dialects since the 2026-12 revision, so only withdrawn cases carry this line (see [Withdrawn cases](#withdrawn-cases)). |
| `given <setup-id>` | 0 or more | A [setup](#setups) that runs before the query, in the order listed. |
| `param <marker> <value>` | 0 or more | A parameter value. The marker is `$name`, `$<n>` or `?<n>` (the n-th `?`, from 1), and the value is in the [value notation](#value-notation). |
| `equiv <case-id>` | 0 or 1 | An **equivalence pair**: this query has the same meaning as an earlier case's query. Both must be `expect valid`. Used for pipe syntax against SQL, and GQL against `MATCH` against `GRAPH_TABLE`. |
| `expect valid` or `expect error <sqlstate> <code> <span>` | 1 | The outcome. |

The **query** follows the `expect` line: every line up to the next line that is exactly `----` or `====`, kept byte for byte. The query must not be empty. Its text is those lines joined with LF, without the LF before the fence. A query line can't be exactly `----` or `====`.

- `====` ends the case.
- `----` starts the [expected result](#expected-results), which then ends at `====`.

**Outcomes.**

- `expect valid`: the query is accepted.
- `expect error <sqlstate> <code> <span>`: the query fails with this error.
  - `<sqlstate>` is the five-character SQLSTATE: two class characters and three subclass characters, each a digit or an uppercase letter.
  - `<code>` is a CrossQL error code from the [error catalogue](CrossDB-CrossQL-Reference#error-catalogue), for example `CQ-SYN-0003`. The catalogue gives each code its SQLSTATE, and the two must match.
  - `<span>` is `<line>:<col>-<line>:<col>`, where the error starts and ends in the query text. Lines and columns count from 1. Columns count Unicode scalar values (not bytes, and not grapheme clusters). The start is inclusive and the end exclusive, so `2:1-2:3` covers the first two characters of line 2. The start must come before the end, with one exception: an error at the end of the input (`CQ-SYN-0002`, unexpected end of input) has an empty span just after the last character, such as `1:15-1:15` for `SELECT id FROM`. An empty span anywhere else is an error.

## Setups

A setup is a named list of statements that cases run first, for example the tables and rows that a result depends on:

```
setup orders-basic
CREATE TABLE orders (id BIGINT PRIMARY KEY, status TEXT NOT NULL);
INSERT INTO orders VALUES (10231, 'late'), (10244, 'late'), (10260, 'open');
====
```

- The first line is `setup <id>`. The statements follow, kept byte for byte, up to a line that is exactly `====`. They are CrossQL, separated by `;`.
- A case may name a setup from any file in the corpus, before or after it: the checker reads every file before it resolves `given` lines. (An `equiv` must still name an earlier case, in reading order: files in name order, items in file order.)

## Expected results

The lines between `----` and `====` give what the query returns. There are two forms.

**Rows.** Used for a query:

```
order exact
column id BIGINT
column ship_to DOCUMENT
column route PATH graph=supply labels=Customer|Warehouse
row 10231, DOCUMENT '{"city":"Leeds"}', PATH(NODE(supply, Customer, 'C-88'), EDGE(supply, SHIPS_TO, 1), NODE(supply, Warehouse, 'W-02'))
====
```

- `order exact` or `order any` comes first. `exact` means the rows must come back in this order, because the query orders them. `any` means they're compared as a multiset.
- Then one or more `column <name> <type> [<key>=<value> ...]` lines, one per result column, in order. This is the self-describing schema of the [result model](CrossDB-CrossQL-Reference#result-model) (R1).
  - `<name>` is an identifier: a regular identifier, or a `"`-delimited one.
  - `<type>` is a CrossQL data type, written as the grammar's `Type` rule accepts it (for example `DECIMAL(10,2)` or `DOUBLE PRECISION`). It runs up to the first following token that contains `=`.
  - The metadata keys are `graph=<identifier>`, `labels=<label>|<label>...` and `shape=<string>`, each at most once, in that order. `graph` and `labels` apply to NODE, EDGE and PATH columns. `shape` applies to DOCUMENT columns. Its string is not interpreted in version 1, because the document shape notation is DB 62's (JAM-789).
- Then zero or more `row <value>, <value>, ...` lines, one value per column.

**Affected count.** Used for an `INSERT`, `UPDATE`, `DELETE` or `MERGE`: one line, `affected <n>`, the number of rows the statement changed.

`check-corpus` checks that each result is well formed: every row has one value per column, and every value parses. `check-results` runs the cases and compares what they return ([Running results](#running-results)).

## Value notation

Values in `row` and `param` lines use this notation. Each value has exactly one written form, so that equal values are written the same way.

| Value | Written | Example |
| -- | -- | -- |
| SQL null | `NULL` | `NULL` |
| Boolean | `TRUE`, `FALSE` | `TRUE` |
| Exact number | optional `-`, digits, optionally `.` and digits. No leading zeros except a single `0` before the point. No `+`, no exponent. | `-12.50` |
| Approximate number | optional `-`, digits, optionally `.` and digits, then `E`, an optional `-` and digits; or one of `NaN`, `Infinity`, `-Infinity` | `1.5E-3` |
| Text | `'...'` with `''` for a quote, when the text has no character below U+0020 and no U+007F; otherwise `U&'...'`, where those characters and `\` are written as `\XXXX` (four hex digits) or `\+XXXXXX` (six), and every other character as itself | `'O''Brien'`, `U&'a\000Ab'` |
| Typed literal | a type keyword, then a text value: `DATE`, `TIME`, `TIMESTAMP`, `TIMESTAMPTZ`, `INTERVAL`, `UUID`, `HIERARCHY` | `DATE '2026-12-09'` |
| Binary | `X'` then an even number of uppercase hex digits, then `'` | `X'00FF'` |
| Document | `DOCUMENT` then a text value that holds one JSON text ([RFC 8259](https://www.rfc-editor.org/rfc/rfc8259)) | `DOCUMENT '{"a":[1,null]}'` |
| Graph node | `NODE(<graph>, <label>, <key>)`: the node's identity (R4). `<key>` is a value. | `NODE(supply, Customer, 'C-88')` |
| Graph edge | `EDGE(<graph>, <label>, <key>)` | `EDGE(supply, SHIPS_TO, 1)` |
| Path | `PATH(` then nodes and edges, alternating, starting and ending with a node, then `)` | see above |

- Graph and label names are identifiers, written as in `column` names.
- The checker validates the content of typed literals only where version 1 can: `DATE` is `YYYY-MM-DD`, `UUID` is 36 characters in the 8-4-4-4-12 hex form, and `DOCUMENT` text is valid JSON. The rest are checked by DB 167a against DB 23's types.
- Values nest at most 64 deep, so that reading never uses more stack than that.

## Ids

Case ids and setup ids are lowercase ASCII letters, digits and `-`. They are 1 to 64 characters, start with a letter, and don't end with `-`. Each id is unique across the whole corpus, cases and setups together, once withdrawn cases are left out (below).

## Withdrawn cases

Committed corpus files are frozen: a later version must read them byte for byte (rule 14). When the language changes so that a committed case no longer says what CrossQL does, the case is **withdrawn**, not edited. CrossQL's redesign in DB 46b (JAM-1057: pipe syntax only, CrossQL's own graph steps, no GQL, no SQL/JSON, no dialects) withdrew 210 of version 1's cases and setups.

- The withdrawn list is in `crossdb/testing/crossdb-crossql-corpus/src/withdrawn.rs`. Each entry names the file that holds the originals, the reason, and the ids.
- A withdrawn case is replaced by a case with **the same id** in a later file of the same family, for example `query-select-where-order` in `query-01.cqc` by the case of that id in `query-03.cqc`. A `given` or `equiv` that names the id then names the replacement.
- Where the case's subject no longer exists, the entry names a **successor** instead: `plan-explain-analyze-not-yet` (the 0A000 refusal of `EXPLAIN ANALYZE`) has the successor `plan-explain-analyze`, since `EXPLAIN ANALYZE` is now built.
- Version 2 has its own list, `WITHDRAWN_V2`, checked against version 2's families. Its two `abi-01.cqc` cases were written in SQL-form CrossQL; their replacements, with the same ids, are in `abi-02.cqc`.
- Every tool that reads a golden directory leaves the withdrawn originals out after checking that each file still writes back to its bytes.
- A replacement can itself be withdrawn later, with its own entry naming its own file: `customer-orders` in `fixture-01.cqc` was replaced in `fixture-02.cqc`, and that one in `fixture-03.cqc` (decision 25db).
- The list's own checks fail on: an entry whose original isn't in its file, a same-id original with no replacement in a later file of its family, a successor that isn't a live case, and an id listed twice for one file. A live case may not have a `dialect` line, since CrossQL has no dialects.

## Families

Every corpus file belongs to one family, named by its file name. `check-corpus` fails if a family has no file, so the corpus covers every construct family of the spec:

| Family | What its cases cover |
| -- | -- |
| `lexical` | Tokens: identifiers, keywords, literals, comments and parameters |
| `query` | Queries: `FROM`, `VALUES`, joins, grouping, set operations, subqueries, `WITH`, ordering |
| `expr` | Value expressions, predicates, `CASE`, `CAST`, functions, three-valued logic |
| `dml` | The pipe change steps: `INSERT INTO`, `UPDATE`, `DELETE`, `MERGE INTO`, `UPSERT INTO` |
| `ddl` | `CREATE`, `ALTER` and `DROP` for tables, indexes and graphs |
| `txn` | Transaction control |
| `plan` | `EXPLAIN`, the scan policy and exempt query paths (DB 46) |
| `pipe` | Pipe syntax: every pipe step |
| `match` | The `MATCH`, `FOLLOW` and `REACH` steps, `USE` and `OPTIONAL` |
| `gql` | What GQL queries do, written in CrossQL's graph steps and graph writes, and the refusal of GQL syntax |
| `pgq` | `GRAPH_TABLE` with CrossQL's graph steps inside |
| `document` | Building documents, `NAVIGATE`, `HAS`, `UNNEST`, and the refusal of SQL/JSON |
| `hierarchy` | `ANCESTORS OF`, `DESCENDANTS OF`, `IS ANCESTOR OF`, `LEVEL OF` |
| `result` | The result model: typed values and column metadata |
| `dialect` | The refusal of `DIALECT` headers and other languages' statements |
| `error` | The error catalogue: one or more reject cases per code that a parser can raise |
| `fixture` | Setups shared by other families |

## Checks

`crossdb-crossql-corpus check-corpus` reads every `.cqc` file in the golden directory and fails on:

- any file that doesn't read (the error names the file, the line, the byte offset and the field);
- a file that doesn't write back to the same bytes;
- a file name that isn't `<family>-<nn>.cqc` with a known family, or a family with no file;
- a duplicate id, a `given` that names no setup, an `equiv` that names no case or names its own case, or an `equiv` where either side isn't `expect valid`;
- a `spec` anchor that isn't a heading on that page;
- an error code that isn't in the catalogue, or whose SQLSTATE differs from the catalogue's;
- a result row whose value count differs from its column count.

`crossdb-crossql-corpus check-grammar` then runs every query and setup through the [grammar](CrossDB-CrossQL-Reference#grammar): an `expect valid` query must be accepted. A case whose error code is of the `lex` or `parse` stage (the catalogue's stage column) must be rejected, and the recognizer must stop at the span's start. The recognizer only knows the grammar, so it doesn't choose between codes of one stage: DB 35's parser must also give the exact code. A case whose code is of a later stage (`bind`, `run`) must be accepted by the grammar, since those errors come after parsing; its code and span are checked by DB 36 and DB 167a.

### Running results

`crossdb-crossql-corpus check-results` (JAM-1057) runs every live version 1 case. It calls crossdb-ffi's C ABI exports in process, the same way the C conformance driver does: prepare, bind, execute, fetch. Each case gets a fresh database:

1. It runs `SET SESSION SCAN POLICY ALLOW`, so a case may scan a table without an index (decision 25cu).
2. It runs the case's setups.
3. It runs the case's statements and compares the last statement's outcome with the case's expectation. This is the comparison the C ABI conformance suite uses: the SQLSTATE, the CrossQL code and the span of an error, and the columns, rows and affected count of a result.

The rules:

- **A valid case with no result block** must only succeed (decision 25cv).
- **Named parameters.** A case that uses them is on the known list. The C ABI binds parameters by number only, so it must be refused with `InvalidArgument`, naming the parameter (decision 25cw).
- **The known list.** It holds cases whose construct isn't built yet (`known.rs`), each with the ticket that builds it. Until that ticket lands, such a case must be refused with exactly `CQ-EXEC-0006`, "not yet supported: … (planned in DB N)". Transaction control is on it until DB 25 (decision 25cx). Any other outcome fails the check, including the case's own expectation, so the list shrinks as each ticket lands.
- **Frozen cases with a wrong expectation.** A golden file never changes (rule 14). Under user decision 31, such a case is listed with the outcome it really has and the reason, and a later file adds the corrected case:
  - `binder.rs`'s overrides hold the bind errors;
  - `run.rs`'s corrections hold the run errors.
- **Equivalence pairs** (`equiv`) must return the same result, unless either case is on the known list.

The check reports every case whose outcome differs, with its file, its line, the expected outcome and the outcome it got. It fails if there is any.

## Robustness (rule 19)

The reader handles hostile input: it never panics, it uses memory bounded by its input (values nest at most 64 deep), and it rejects every input it doesn't round-trip. Its fuzz target, `crossql-corpus` in `crossdb-fuzz`, will check exactly that: no panic, and read, write, read gives the same corpus. Planned: JAM-1003 adds it; until then `crossdb/formats.txt` names it `pending:JAM-1003` (DB 6 decision AL), and `crossdb-policy formats --release` fails.

## Version 2

`crossql-corpus/2` adds what the C ABI's conformance suite needs ([CrossDB-C-ABI, "Conformance"](CrossDB-C-ABI#conformance)). It was specified here before any code read or wrote it, and approved by the user on 2026-12-11 (JAM-754, DB 27 decisions 33 to 35). Everything not listed below is as in version 1. The reader reads both versions; each file is read by the version on its first line, and a version 1 file may not use version 2's additions.

- **First line:** `crossql-corpus 2`.
- **Golden directory:** `crossdb/testing/crossdb-crossql-corpus/golden/crossql-corpus/v2/`. Version 1's directory keeps the CrossQL corpus; version 2's holds the `abi` family. `check-corpus` checks each directory against its own version's family list.
- **Families:** version 2 has one family, `abi`: cases that the C ABI drivers run.
- **Header lines.** Two optional lines, in this order after `dialect` and before `given`:

  | Line | Count | Content |
  | -- | -- | -- |
  | `language crossql` or `language command` | 0 or 1 | The statement language passed to `crossdb_prepare`. The default is `crossql`. A `command` case's query is one of the [built-in commands](CrossDB-C-ABI#built-in-commands); `dialect`, `given` and `equiv` are not allowed with it. |
  | `connection <name>` | 0 or 1 | The connection the case runs on, an [id](#ids). The default is `main`. |

- **Outcomes.** In `expect error <sqlstate> <code> <span>`, `<code>` may also be a code name from DB 11's registry (`crossdb/errors.txt`, for example `ConnectionPoisoned`), checked against that registry's SQLSTATE; and `<span>` may be `-` when the error has no span (every error that is not a CrossQL one).
- **Typed values.** Version 2's [value notation](#value-notation) adds a typed literal for every DB 23 scalar type that version 1 writes only as a bare number: `INT8`, `INT16`, `INT32`, `INT64`, `INT128`, `INT256`, `UINT8` to `UINT256`, `FLOAT16`, `FLOAT32`, `FLOAT64`, `FLOAT128`, `FLOAT256`, `DECIMAL(<p>,<s>)` and `BOOLEAN`, followed by a text value that holds the value's [canonical text](CrossDB-Storage-Format#canonical-text) (DB 23), for example `INT128 '170141183460469231731687303715884105727'` or `DECIMAL(10,2) '12.50'`. A `param` value must be typed in an `abi` case, so that the drivers know the parameter's type. In a `row`, the drivers compare `INT128`, `INT256`, `UINT128`, `UINT256`, `FLOAT16`, `FLOAT128`, `FLOAT256` and `DECIMAL` values by their canonical text, through `crossdb_value_text`, and every other value natively (DB 27 decision 35).
- **Robustness.** The version 2 reader has the same rules as version 1's. Its fuzz target is deferred with the C ABI's machinery to JAM-1011.

## Version history

| Version | Since | Change |
| -- | -- | -- |
| 1 | DB 167 (JAM-894) | First version. |
| 2 | DB 27 (JAM-754) | `language` and `connection` headers, DB 11 code names and `-` spans in outcomes, typed number literals, and the `abi` family in its own directory. |
