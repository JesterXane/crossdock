# ORM Code Guide

Crossdock's own object-relational mapper (epic JAM-956) replaces EF Core. It has a Rust core in the `orm/` Cargo workspace and a C# side, `src/Crossdock.Orm`: since ORM 6 the runtime that generated C# uses; the executor on CrossDB is planned (ORM 9). This guide teaches its code, one chapter per ORM ticket. Planned parts are marked planned; see [Architecture](Architecture#languages) and [Tech Stack Review](Tech-Stack-Review#the-orm-epic).

## ORM 1: the workspace, its CI job and its gates (JAM-958)

ORM 1 builds no ORM code yet. It builds the place the ORM's Rust code lives, and proves the rules on that place hold before any real crate arrives.

### Code map and flow

| File | What it is |
| -- | -- |
| `orm/Cargo.toml` | The workspace root: members `testing/*` and `demos/*`, the shared package settings, and `[workspace.metadata.policy]` with `layers = []` and `path-workspaces = ["../crossdb"]`. |
| `orm/rust-toolchain.toml` | Pins Rust 1.100.1, the same toolchain as `crossdb/` and `arch/`. |
| `orm/formats.txt` | The rule 14 format registry, empty until ORM 2 registers the schema language. |
| `orm/testing/orm-gates/src/lib.rs` | `orm_root` (line 13), the probe sources (lines 18–28) and `orm_with_probe` (line 33), which builds a throwaway workspace from `orm/`'s own root `Cargo.toml`. |
| `orm/testing/orm-gates/tests/gates.rs` | Five tests: the real workspace passes (line 19); the clean copy passes (line 26); a crates.io dependency is refused (line 33); an unjustified `unsafe` block is refused (line 46); the justified block passes (line 58). |
| `orm/demos/orm-gates-demo/src/main.rs` | The visual demo: `step` (line 39) runs one of `green`, `registry`, `unsafe`, `justified` and says whether the gates did what it expects. |
| `.github/workflows/orm.yml` | The CI job: on `ubuntu-latest`, `ubuntu-24.04-arm` and `windows-latest`, it installs the pinned toolchain with a checksum-verified `rustup-init`, builds `crossdb-policy` with `rustc`, and runs the policy and format gates, build, clippy, fmt and tests. |
| `.github/workflows/ci.yml` | Calls `orm.yml` as the job `orm` (line 34); **Build and test** needs it (line 44). |
| `crossdb/tools/crossdb-policy/src/workspace.rs` | Since ORM 1 an empty `layers` list is accepted (line 244): only the built-in `test`, `tool` and `demo` layers then exist. Test: `an_empty_layer_list_allows_only_the_built_in_layers` (`crossdb/tools/crossdb-policy/tests/policy_settings.rs:279`). |

**Where to start reading:** `orm/testing/orm-gates/tests/gates.rs`, then `orm_with_probe` in the library.

**The flow of one gate test.** `a_crates_io_dependency_is_refused` calls `orm_with_probe` with a manifest line `serde = "1.0"`. That writes, in a new temp folder: `orm/Cargo.toml` (the real root with its `members` line replaced by `["probe"]`), a lock file, a `probe` crate in layer `test`, and an empty `crossdb/` workspace, because the real root names `../crossdb` in `path-workspaces`. The test then calls `crossdb_policy::check` on the copy and asserts a `Rule::StdOnly` finding names `probe/Cargo.toml`, `serde` and "Rule 12". The `Scratch` value deletes the folder when it is dropped. Because the copy reuses `orm/`'s real root, a change there that weakened the gates would make the test fail.

### Designs and why

- **A gate-proof test crate as the first member** (decision 2). A workspace with no members would pass every gate trivially, so the proof would prove nothing. The probe crates are written outside the repository, so the repository never holds a crate that breaks a rule.
- **Copying the real root, not a hand-written one.** The breaches are tested against `orm/`'s actual policy settings. A hand-written root could drift from the real one.
- **`layers = []`** (decisions 3 and 7). `crossdb-policy` used to refuse an empty list. ORM 1 changed it to mean "only the built-in layers", so `orm/` declares no layer until a ticket creates a crate that needs one.
- **The demo shares the tests' builder** (decision 9), so the recording shows exactly what the tests check.
- **Rejected:** checking the gates only by hand in the proof (nothing would stop a later regression); a probe crate committed under `orm/` and excluded from the gates (it would weaken the gate it is meant to prove).

### Stack concepts

- **Cargo workspaces** share one lock file and one output directory across crates; `[workspace.package]` lets members inherit fields such as `edition` ([The Cargo Book: Workspaces](https://doc.rust-lang.org/cargo/reference/workspaces.html)). `[workspace.metadata]` is ignored by Cargo and free for tools, which is where `crossdb-policy` reads its settings ([The Cargo Book: the metadata table](https://doc.rust-lang.org/cargo/reference/workspaces.html#the-metadata-table)).
- **`rust-toolchain.toml`** makes `rustup` use the named toolchain in that directory ([rustup book: Overrides](https://rust-lang.github.io/rustup/overrides.html#the-toolchain-file)).
- **`#![forbid(unsafe_code)]`** makes any `unsafe` in the crate a compile error that inner attributes cannot relax ([rustc book: Lint levels](https://doc.rust-lang.org/rustc/lints/levels.html#forbid)). `crossdb-policy` requires it in every crate with no `unsafe`.
- **Reusable workflows** (`workflow_call`) let `ci.yml` call `orm.yml` as one job ([GitHub Docs: Reusing workflows](https://docs.github.com/en/actions/using-workflows/reusing-workflows)).

### Change it yourself

- **Add the first real crate (ORM 2 on).** Add its layer to `layers` in `orm/Cargo.toml`, create the crate under `crates/` with `[package.metadata.policy] layer = "<layer>"` and `#![forbid(unsafe_code)]`, add `"crates/*"` to `members`, and run the commands on [Setup and Run](Setup-and-Run#orm). If you forget the layer, `crossdb-policy check` fails with a layering finding.
- **Prove a new gate.** Add a probe source to `orm-gates/src/lib.rs`, a test in `tests/gates.rs` and, if it belongs in the recording, a step in the demo.

### Explain it

**2 minutes.** Crossdock is replacing EF Core with its own ORM. Before writing any ORM code, I set up its Rust workspace with the same rules as the database: the standard library only, and a written reason for every `unsafe` block. CI enforces those rules on three platforms. To prove CI really enforces them, a test crate builds throwaway copies of the workspace with one breach each and checks that the gate refuses it.

**10 minutes.** Add: why the copies reuse the real root `Cargo.toml`; why the policy tool had to learn that an empty layer list is valid; how the CI job pins the toolchain and verifies `rustup-init` by checksum; and how CLAUDE.md's rules 5 to 7 now describe checks on the ORM schema, which ORM 11 and 12 bring the code to.

### Q&A drill

- **Why test the gate at all?** A gate that silently stops matching would let a crate dependency in unnoticed. The tests fail if the gate stops refusing either breach.
- **Why not commit a broken crate and expect CI to fail?** Then `main` would always fail. Throwaway copies keep the repository clean.
- **What does `path-workspaces = ["../crossdb"]` allow?** Path dependencies into `crossdb/` crates, which the std-only gate then checks too.

### Glossary

- **Gate:** a check that fails CI when a rule is broken.
- **Layer:** the rank `crossdb-policy` gives a crate; a crate may depend only on its own or lower layers.
- **Probe crate:** the one-crate member written into a throwaway workspace by `orm_with_probe`.
- **Format registry:** `formats.txt`, the list of format versions the rule 14 gate checks.

### Exercises

1. Run `cargo run -q -p orm-gates-demo -- unsafe` from `orm/`. **Answer:** one `FAIL [unsafe] probe/src/lib.rs:4` line and "refused, as expected".
2. In `JUSTIFIED_LIB`, delete the `// SAFETY:` line and run `cargo test -p orm-gates`. **Answer:** `the_same_block_with_its_safety_comment_passes` fails.
3. Change `layers = []` to `layers = ["core"]` in `orm/Cargo.toml` and run the policy check. **Answer:** it still passes (no crate uses `core`); a crate declaring an undeclared layer would fail.

## ORM 2: the schema language (JAM-959)

ORM 2 builds the first real ORM crate, `orm-schema`: the reader and printer for `.cxs` schema files, format 1 ([ORM Schema Format](ORM-Schema-Format)). A later ORM ticket compiles the tree it builds into Rust and C# code, migrations and catalog entries (planned). This crate only reads, checks and prints.

### Code map and flow

| File | What it is |
| -- | -- |
| `orm/crates/orm-schema/src/lib.rs` | The entry point `read` (line 119): lex, parse, check. The error codes and `code::ALL` (line 47), `Pos` (line 70) and `Error` (line 89), whose `located` prints `file:line:column: code: message`. |
| `orm/crates/orm-schema/src/lex.rs` | The lexer. `lex` (line 49) checks the size, the byte-order mark and UTF-8 first, then `Lexer::run` (line 163) splits the bytes into `Tok` values (line 17), each with its line and column. Words, numbers, strings and query text have their own functions (`word` line 248, `number` line 281, `string` line 334, `query` line 386). The limits are constants at the top (lines 6–14). |
| `orm/crates/orm-schema/src/parse.rs` | The parser, one function per grammar rule: `file` (line 332), `table` (line 386), `column` (line 485), `ty` (line 584), `query` (line 692) and `policy` (line 745). `RESERVED` (line 15) lists the reserved words. `check_depth` (line 59) enforces the nesting limit before parsing starts. |
| `orm/crates/orm-schema/src/check.rs` | The checks that need the whole file: duplicate names, exactly one primary key, reasons, column options, and the tables and columns that keys, foreign keys, fds, paths and policies name. `check` (line 14), `table` (line 84), `column` (line 168), `policy` (line 233). |
| `orm/crates/orm-schema/src/ast.rs` | The tree: `Schema` (line 34), `Decl` (line 46), `Table` (line 71), `Member` (line 93), `Column` (line 144), `Type` (line 164), `Policy` and `PolicyKind` (lines 342 and 349). `Loc` (line 10) holds where a node was written. |
| `orm/crates/orm-schema/src/print.rs` | `print` (line 57) writes the canonical layout. `dump` (line 324) writes the tree with positions, one node per line, for the golden `.tree` files. |
| `orm/crates/orm-schema/golden/orm-schema/v1/` | The rule 14 golden files: 5 valid `.cxs` files, each with a `.tree` and a `.print`, and 45 invalid ones, each with an `.error` (`code line:column`). `DIGESTS` freezes them. |
| `orm/crates/orm-schema/tests/golden.rs` | Reads every golden file (line 40). Every error code must be pinned by a file. Every valid file must round-trip through the printer (line 87). |
| `orm/crates/orm-schema/tests/limits.rs` | Each limit at its boundary and one past it: file size (line 14), identifier, string and query text (line 27), nesting depth (line 54), integers (line 68), decimals (line 79). |
| `orm/demos/orm-schema-demo/src/main.rs` | The demo: `step` (line 117) runs `parse`, `errors` or `round-trip`; `check` (line 95) reads any file; `located` (line 234) prints the caret under the column. |
| `orm/formats.txt` | Registers `orm-schema 1`, with its golden directory and source files. |

**Where to start reading:** `read` in `lib.rs`, then `Parser::table` and `Parser::column` in `parse.rs`, using `golden/orm-schema/v1/pim-example.cxs` as the input to trace.

**The flow of one file.** `read(bytes)`:

1. `lex::lex` refuses a file over 1 MiB, a byte-order mark or invalid UTF-8 at once. It then walks the bytes and emits tokens: words, numbers, strings, query text, `//` comments, `///` doc lines and punctuation. A non-ASCII byte outside a string, comment, doc line or query text is refused here. Every token records its 1-based line and byte column.
2. `parse::parse` first counts brace and parenthesis depth (`check_depth`), then descends from `file`. Each grammar rule is a method that consumes tokens and returns a node, or the first `syntax`-family error. Comments are skipped by `skip_comments` into a buffer, and `lead` attaches the buffer, plus any `///` lines, to the next item. So a comment anywhere ends up before the item that follows it.
3. `check::check` walks the finished tree. Name lookups need every table first, which is why these rules aren't in the parser: a foreign key may name a table declared later in the file.

### Designs and why

- **A hand-written lexer and recursive-descent parser** (Aho, Lam, Sethi and Ullman, *Compilers: Principles, Techniques, and Tools*, 2nd ed., section 4.4, "Top-Down Parsing"). Rule 12 rules out parser generators, and a hand-written parser gives each error its own message and exact position.
- **Three passes that each stop at the first error** (wiki "Errors"). One error with an exact position is simpler to test and to read than a list in which later errors may be caused by the first.
- **Reserved words are few** (wiki "Lexical rules"). Only words that can start a member or a column option, or continue a type, are reserved. Policy words such as `from`, `to` and `label` stay usable as column names. White space has no meaning, so a column named `max` after another column would read as that column's `max` option; that is why `max`, `fixed`, `precision` and `with` are reserved.
- **One ambiguity, settled by lookahead.** `id uuid key` followed by `(id) -> t (a)` could be read as `key (id)` followed by a stray `->`. `starts_list_member` (`parse.rs:156`) looks past the `)`: if `->` follows, `key` is the column's option and the list starts a foreign key. The rule is in the wiki ("Where a column ends"), and the golden file `bad-syntax-foreign-key-columns` pins it.
- **Locations that never compare.** `Loc`'s `PartialEq` always returns true (`ast.rs:12`), so a derived `==` on the whole tree compares content only. That is what lets the test say `parse(print(x)) == x`, even though printing moves every node to a new line and column.
- **Comments are kept, not placed.** The printer can't keep a comment at the end of a line, because it rewrites the line. It writes each comment on its own line before the next item, which the spec states. Printing is still a fixed point: `print(parse(print(x))) == print(x)`.
- **Golden `.tree` files from our own dump**, not `{:?}`. Rust documents `Debug` output as not stable ([`std::fmt::Debug`](https://doc.rust-lang.org/std/fmt/trait.Debug.html): "Derived Debug formats are not stable"), and a golden file must never change.
- **The 1 MiB limit is tested in code, not by a golden file**, so the repository holds no 1 MiB file. The golden test exempts only that one case.
- **Rejected:** reusing ARCH's `decl-lex` (it is indentation-based, and decision 1 chose a brace syntax); error recovery that reports many errors (the approved spec stops at the first error); a `policy` keyword before each policy (the kind word alone is unambiguous).

### Stack concepts

- **`std::str::from_utf8`** checks a byte slice is valid UTF-8 and, on failure, `Utf8Error::valid_up_to` gives the index of the first bad byte ([docs](https://doc.rust-lang.org/std/str/fn.from_utf8.html)). The lexer turns that index into a line and column with `pos_of` (`lex.rs:80`).
- **Manual `PartialEq`.** `#[derive(PartialEq)]` compares every field with that field's own `PartialEq` ([docs](https://doc.rust-lang.org/std/cmp/trait.PartialEq.html#derivable)). Giving `Loc` an `eq` that always returns `true` removes positions from every derived comparison that contains it.
- **`include_str!`** embeds a file's contents in the binary at compile time ([docs](https://doc.rust-lang.org/std/macro.include_str.html)). The demo uses it to show the exact golden file the tests read.
- **`env!("CARGO_MANIFEST_DIR")`** is the directory of the crate's `Cargo.toml`, set by Cargo at build time ([The Cargo Book: environment variables](https://doc.rust-lang.org/cargo/reference/environment-variables.html#environment-variables-cargo-sets-for-crates)). The golden test finds its files with it, whatever the working directory.
- **Git attributes.** `orm/**/golden/** binary` stops Git from converting line endings in golden files ([gitattributes](https://git-scm.com/docs/gitattributes#_using_macro_attributes): `binary` is `-diff -merge -text`), so `crlf.cxs` keeps its CRLF bytes on every checkout.

### Change it yourself

- **Add a column option** (for example `check "<predicate>"`):
  1. Specify it on the wiki: the grammar, the "Tables" rules and the errors.
  2. Add a field to `Column` (`ast.rs:144`), a branch in `Parser::column`, and a line in `column_options` (`print.rs:97`) and in `Dump::member`.
  3. If the word must be reserved, add it to `RESERVED` and to the wiki's list.
  4. Add a new golden file that uses it. Never edit an existing one; the format gate refuses it.
  5. Run `ORM_GOLDEN_WRITE=1 cargo test -p orm-schema`, review the new expected files, then `crossdb-policy formats --root . --write-digests`.

  A change that alters how an existing file reads is a new format version (rule 14): `format 2`, a new golden directory and a new `formats.txt` line.
- **Add an error code:** add the constant and its place in `code::ALL`, the wiki's error table, and a golden file that triggers it. The golden test fails until a file pins it.
- **What breaks:** the golden test (a changed tree, print or error position), the round-trip test (a printer that writes something the parser reads differently), and `crossdb-policy formats` in CI (a changed golden file, or a source change with no wiki and golden change).

### Explain it

**2 minutes.** Each module's tables, keys, functional dependencies, query paths, declared queries and engine policies will live in one small text file, in a language we designed and specified on the wiki before writing code. ORM 2 is the reader and printer for that language. It refuses anything wrong with an exact file, line and column: a nullable column with no written reason, a type name that isn't CrossDB's, a table with no primary key, a foreign key to another module. It can print any file in one canonical layout, and the tests prove that reading the printed file gives back exactly the same tree. Fifty golden files freeze the format's behaviour forever.

**10 minutes.** Add: why our own language and not C# attributes or SQL DDL (one neutral source for Rust and C#; rule 5's facts sit beside each column). The three passes and why each stops at the first error. How comments survive printing. The single grammar ambiguity and the lookahead that settles it. Why positions are excluded from equality. How rule 14 works here: the wiki first, then a registered format version, golden files with digests, and a CI gate that refuses any change to them. What's deferred: fuzzing and the parse benchmark (ORM 2m, JAM-1025), and turning the tree into code (later ORM tickets).

### Q&A drill

- **Why not reuse `decl-lex` from ARCH?** It reads an indentation-based format of key-value entries. The schema language has braces, lists, arrows and multi-line query text, so the token set and grammar differ.
- **How do you know the printer is right?** Two properties are tested on every valid golden file: reading the print gives an equal tree, and printing that tree again gives the same text. The `.print` golden files also pin the exact layout.
- **What happens on an error in the middle of a table?** The parser returns at once with the first error. There is no recovery; a later ticket can add it without changing what a valid file means.
- **Why is the depth limit there if format 1 never nests?** It bounds the parser's work on hostile input, and future versions may nest. The test shows 32 levels reach the grammar and fail there, and 33 fail with `depth`.
- **Can a column be named `from`?** Yes: `from` is a keyword only inside policies. The golden file `every-policy.cxs` has a table with columns `from` and `to`.

### Glossary

- **Token:** the smallest unit the parser sees: a word, a number, a string, query text, a comment, a doc line or a punctuation mark.
- **Reserved word:** a word that can never be an identifier.
- **Contextual keyword:** a word that is a keyword only where the grammar expects it.
- **Lead:** the comments and doc lines before an item.
- **Canonical form:** the one layout the printer writes.
- **Round trip:** printing a tree and reading it back. It holds when the tree comes back equal.
- **Golden file:** a saved input with its expected output, which every later version must reproduce.
- **`DIGESTS`:** the file that records each golden file's length and XXH64, so the format gate can tell if one changed.

### Exercises

1. Run `cargo run -q -p orm-schema-demo -- check crates/orm-schema/golden/orm-schema/v1/pim-example.cxs`, then copy the file, delete its `reason` line and check the copy. *Answer: `missing-reason` at the column's line and column 3.*
2. In a copy of `pim-example.cxs`, change `uuid` to `UUID`. Which pass refuses it, and with which code? *Answer: the lexer, `token`: "identifiers and keywords are lower case".*
3. Change `Type::Decimal`'s name in `Type::name` (`ast.rs`) to print `decimal({p},{s})` with no space, and run `cargo test -p orm-schema`. *Answer: the golden test fails at the first expected file holding a decimal type, `comments-and-docs.tree` (files are checked in name order, the tree before the print); `every-type`'s tree and print would fail too. The round-trip test still passes, because the parser accepts both spellings.*
4. Read `bad-syntax-foreign-key-columns.cxs` and explain why its error is at 10:3 and not 10:8. *Answer: `key` followed by `(id) ->` is the column's option, so `(id) -> t (a, b)` is a foreign key at column 3, which the check refuses for its unequal widths.*

## ORM 3: the schema compiler (JAM-960)

ORM 3 adds the crate `orm-compile`, at the new layer `compile` above `syntax`. It takes the tree `orm-schema` reads and:

- checks rule 5 (keys, 1NF, BCNF, 4NF, 5NF and indexes) and rule 6 (each policy's structure);
- builds the intermediate model the later ORM tickets consume (code generators in ORM 5 and 6, the migration differ in ORM 7, all planned);
- emits the CrossQL DDL, with the rule 5 declarations DB 57 will store.

Everything it checks is specified on [ORM Schema Format](ORM-Schema-Format#compilation). ORM 3 also adds four members to schema format 1: `index`, `mvd`, `jd` and `check`. It also adds the rule 5 clauses to CrossQL 1's grammar ([CrossQL Reference](CrossDB-CrossQL-Reference), "Rule 5 declarations"). PIM and Messaging now have schema files, `src/Modules/Crossdock.Pim/pim.cxs` and `src/Modules/Crossdock.Messaging/messaging.cxs`, and both compile. The app still runs on EF Core and SQLite until ORM 12 (JAM-969).

### Code map and flow

| File | What it is |
| -- | -- |
| `orm/crates/orm-compile/src/lib.rs` | The entry points. `compile` (line 124) builds the model and then runs the policy checks. `compile_source` (line 131) parses first and returns a `Refusal` (line 108): `Parse` or `Compile`. The 12 error codes and their rule tags are in `code` (line 26), and `code::rule` gives a code's rule. `Error::located` (line 86) prints `file:line:column: error[code] (rule N): message`. |
| `orm/crates/orm-compile/src/build.rs` | Rule 5. `build` (line 14) builds every table's skeleton first (`skeleton`, line 61: columns, primary key, uniques), so foreign keys can be checked against their targets. Then it walks the tables in file order: `delimited_lists` (line 120), `foreign_keys` (line 151), `dependencies` (line 230), `paths`, `subtype` (line 394) and `indexes` (line 412). `covered` (line 516) decides whether an index already serves a need. `fit_name` (line 138) truncates long names. |
| `orm/crates/orm-compile/src/deps.rs` | The dependency theory: `Fd` (line 11), `closure` (line 27), `is_superkey` (line 43) and `jd_implied_by_keys` (line 55), the chase. Unit tests cover textbook cases. |
| `orm/crates/orm-compile/src/policy.rs` | Rule 6's structure checks, in `one` (line 42). It checks a range partition's column type, a retention or downsample column's type, and that a downsample doesn't feed its own table. It checks graph nodes are unique and every edge's endpoints are nodes with foreign keys. It checks a publication doesn't list a table twice. Policy texts are left to ORM 4. |
| `orm/crates/orm-compile/src/model.rs` | The intermediate model, Rust types only (decision 13): `Model`, `TableModel` (line 25), `ColumnModel`, `ForeignKey`, `CheckModel`, `PathModel`, `IndexKind` and `IndexModel`. |
| `orm/crates/orm-compile/src/ddl.rs` | The DDL. `emit` (line 134) writes the script. `order` (line 88) puts tables in foreign-key order and returns a cycle's foreign keys for `ALTER TABLE` at the end. `crossql_type` (line 32) maps schema types to CrossQL names. `ident` (line 11) quotes CrossQL reserved words. |
| `orm/crates/orm-compile/src/reserved.rs` | CrossQL 1's 235 reserved words, for `ident`. `tests/reserved.rs` checks the copy against the generated line on the CrossQL Reference page. |
| `orm/crates/orm-compile/src/dump.rs` | The model as text, for the `.model` golden files and the demo. |
| `orm/crates/orm-compile/golden/orm-compile/v1/` | The registered format `orm-compile 1` (decision 32). Valid files each have a `.model` and a `.ddl`; `bad-<code>…` files each have an `.error`. `tests/golden.rs` fails unless every code has a failing file. |
| `orm/demos/orm-compile-demo/src/main.rs` | The demo. `step` (line 150) runs `modules`, `errors` or `ddl`. `check` (line 124) compiles any file, and prints its DDL with `--ddl`. `BROKEN` holds one refused schema per compiler code. |

**Where to start reading:** `compile_source` in `lib.rs`, then `build` and `dependencies` in `build.rs`. Trace the input `golden/orm-compile/v1/subtype-and-reasons.cxs` and compare what you read with its `.model` and `.ddl` files.

**The flow of one file.** `compile_source(bytes)`:

1. `orm_schema::read` lexes, parses and checks the file (ORM 2). Any error is a `Refusal::Parse`.
2. `build::build` makes each table's skeleton. Then, per table in file order, it runs the seven rule 5 checks in the wiki's order and stops at the first error.
3. `policy::check` walks the policies in file order.
4. The result is a `Model`. `ddl::emit` and `dump::dump` are separate calls, so a code generator can use the model without the DDL.

### Designs and why

- **The textbook tests, not a heuristic** (decisions 14 and 15).
  - **BCNF.** For each written `fd X -> Y`, X's attribute closure, under every candidate key's dependency and the written ones, must be every column. The closure algorithm is Beeri and Bernstein's (ACM TODS 4(1), 1979).
  - **4NF.** An `mvd`'s left side must be a superkey (Fagin, ACM TODS 2(3), 1977).
  - **5NF.** A `jd` must be implied by the candidate keys. The chase on a tableau decides it (Maier, Mendelzon and Sagiv, ACM TODS 4(4), 1979; Fagin, SIGMOD 1979, PJ/NF).
- **Every candidate key determines every column.** The primary key and each `unique` both enter the closure (decision 4). An earlier draft added only the primary key's dependency, and the wiki's own example (`fd sku -> name, brand_id`, with `sku unique`) was wrongly refused. The golden file `unique-determinant.cxs` pins the fix.
- **A key the closure finds but nobody declared is an error** (`undeclared-key`). Without it, the engine would not enforce the key, and two rows could break the FD that was written.
- **Indexes are derived, not just checked** (decision 10). The compiler adds the missing ones and names them `ix_<table>_<kind>_<cols>`.
  - A key is covered only by a unique index on exactly its columns. A wider unique index doesn't enforce the narrower key.
  - A foreign key or path is covered by any index whose leading columns are its columns, in any order, as in the C# `NormalizationRules`.
- **Long names keep a hash.** A name over 63 bytes is cut to 54 bytes plus `_` and an 8-hex FNV-1a hash of the full name, so two long names stay distinct.
- **DDL in foreign-key order, cycles at the end.** Each `CREATE TABLE` can name its targets. A cycle's back edges are `ALTER TABLE … ADD CONSTRAINT` statements after every table exists (golden file `cycle.ddl`).
- **CHECK and policy texts are kept verbatim** (decisions 11 and 26). CrossDB's parser and binder check them in ORM 4, so the ORM never has a second, drifting CrossQL parser.
- **The output is a registered format** (decision 32). The DDL is what migrations will emit and DB 57 will store, so rule 14 freezes it like any format.
- **Rejected:**
  - checking every non-key column against a written FD (decision 5: the primary key's dependency covers them);
  - error recovery that lists many errors (the spec stops at the first);
  - an on-disk model format (decision 13).

### Stack concepts

- **`BTreeSet`** keeps column sets sorted, so equality and subset tests are direct ([docs](https://doc.rust-lang.org/std/collections/struct.BTreeSet.html)). `is_subset` is how the closure applies an FD.
- **Let chains** (`if let … && let …`), used in `build.rs` and `policy.rs`, are stable in the Rust 2024 edition ([The Rust Reference: `if let` chains](https://doc.rust-lang.org/reference/expressions/if-expr.html#chains-of-conditions)).
- **`include_str!`** embeds the two module schema files in the demo at build time ([docs](https://doc.rust-lang.org/std/macro.include_str.html)). The demo always shows the files in the commit it was built from.
- **Delimited identifiers.** CrossQL, like SQL, reads `"value"` as a name, not a keyword ([CrossQL Reference](CrossDB-CrossQL-Reference)). That is how `ident` lets a column be named `order`.

### Change it yourself

- **Add a rule 5 check:**
  1. Specify it on [ORM Schema Format](ORM-Schema-Format#compilation): its place in the order, its code and its message.
  2. Add the code to `code` and `code::ALL` in `lib.rs`, with its rule.
  3. Add it to `build.rs` at its place in the order.
  4. Add a `bad-<code>.cxs` golden file and an entry in the demo's `BROKEN`.
  5. Run `ORM_GOLDEN_WRITE=1 cargo test -p orm-compile` and review the new `.error`. Then run `crossdb-policy formats --root . --write-digests`.

  Changing the model or DDL of an existing valid file is a new version of `orm-compile` (rule 14).
- **Change how a type maps to CrossQL:** edit `crossql_type`. Every `.ddl` golden file that uses the type then differs, which is a format change: specify it, then add `orm-compile 2`.
- **Add a table to a module:** add it to the module's `.cxs` file, then run `cargo run -q -p orm-compile-demo -- check <file> --ddl`. A refusal names the line, column and rule to fix.
- **What breaks:**
  - the golden test (a changed model, DDL or error);
  - the demo's test (a module file stops compiling, or an error changes code);
  - `tests/reserved.rs` (CrossQL reserves a new word);
  - `crossdb-policy formats` in CI.

### Explain it

**2 minutes.** Each module's tables live in one schema file. ORM 3 is the compiler that checks those files against our two database rules before any code exists. Rule 5 is normalization. The compiler proves each table is in BCNF, 4NF and 5NF from the dependencies written in the file, using the textbook algorithms: attribute closure and the chase. Every key, foreign key and query path gets an index, and the compiler derives any that are missing. Rule 6 is no code in the database: only the closed list of declarative policies is accepted, and their structure is checked. A failure names the file, line, column and rule. The compiler then emits CrossQL DDL that carries the declarations, so the database can re-check them. PIM's 24 tables and Messaging's 81 compile cleanly.

**10 minutes.** Add:
- the seven checks and why they run in that order;
- why a key determines every column, and the bug that showed it;
- the chase, worked through on the supplier, part and project example (`bad-not-5nf.cxs`);
- how index coverage differs for keys and for foreign keys;
- the naming and truncation rule;
- foreign-key order and cycles;
- why CHECK and policy texts wait for ORM 4's binder;
- why the output is a frozen format;
- what's deferred: fuzzing and the benchmark (ORM 3m, JAM-1029, after the MVP ships).

### Q&A drill

- **Why is `fd sku -> name` allowed when `sku` isn't the primary key?** `sku` is `unique`, so it is a candidate key and determines every column. Its closure is the whole table, which is what BCNF asks of a determinant.
- **What does the chase do?** It writes one tableau row per join component, with shared symbols where the component has the column. Then it applies the keys' dependencies, equating rows that agree on a key. If a row ends up all shared symbols, the join dependency is implied. If not, the table is not in 5NF.
- **Why not accept a wider unique index as a key's index?** Unique on (a, b) allows two rows with the same a. It doesn't enforce the key (a).
- **What if two tables reference each other?** The first in file order is created first, without its foreign key to the second. That foreign key is added by `ALTER TABLE` at the end.
- **Why doesn't the compiler parse CHECK expressions?** The expression is CrossQL. CrossDB's own parser and binder will check it in ORM 4, against the real grammar and types.

### Glossary

- **Functional dependency (FD):** X → Y, where the values of X decide the values of Y.
- **Attribute closure (X⁺):** every column X determines, under a set of FDs.
- **Superkey:** a column set whose closure is the whole table. A candidate key is a minimal one.
- **Multi-valued dependency (MVD):** X ↠ Y, where for each X the set of Y values is independent of the other columns.
- **Join dependency (JD):** the table equals the join of its projections on the given components.
- **Chase:** the tableau algorithm that tests whether dependencies imply another.
- **Business key:** a `unique` column set, declared to CrossDB as `BUSINESS KEY`.
- **Subtype table:** a table whose primary key is also a foreign key to another table's primary key. It holds an optional fact.
- **Derived index:** an index the compiler adds for a key, foreign key or path that no index covers.

### Exercises

1. Run `cargo run -q -p orm-compile-demo -- check crates/orm-compile/golden/orm-compile/v1/cycle.cxs --ddl`. Where is `fk_department_head_id`, and why? *Answer: in the `ALTER TABLE` at the end. `department` comes first in the file and references `employee`, which doesn't exist yet when `department` is created.*
2. In a copy of `school.cxs`, change `mvd id ->> teacher` to `mvd title ->> teacher` and check it. *Answer: `not-4nf`, because `title` isn't a superkey.*
3. In a copy of `unique-determinant.cxs`, delete `unique` after `sku` and check it. *Answer: `not-bcnf` at 12:3. Without `unique`, `sku` is no longer a key, and its closure is only (sku, name). Then change the FD to `fd sku -> id, name, note`: the closure is now the whole table, but no key is declared on `sku`, so the error is `undeclared-key`.*
4. Make a column `tag_ids text` with no `reason`. Which check refuses it, and at which column? *Answer: `delimited-list`, at the column's first character (column 3).*

## ORM 4: declared CrossQL queries checked at build time (JAM-961)

ORM 4 adds the crate `orm-query`, at the new layer `query` above `compile`. It checks every CrossQL text in a schema file with CrossDB's own parser, binder and planner, before any code is generated:

- each CHECK constraint, bound as part of its table's `CREATE TABLE`;
- each declared query: parsed, its `$name` parameters checked, bound, its `returns` checked, and planned under `SCAN POLICY FORBID`, so a query that would read a table whole fails the build;
- each policy text, against its restricted language (rule 6).

Each declared query gets a typed signature (statement kind, rows, parameters, columns, plan reads and the schema-qualified text to run), with one frozen text form, `orm-query/1`. ORM 5 (JAM-962, planned) generates code from it. A dynamic builder gives queries built at run time the same checks. The spec is [ORM Schema Format](ORM-Schema-Format#query-checking). ORM 4 also amends schema format 1: `allow scan` on a path, `returns` on a query, nullable parameters (`type?`) and the `bad-default` check.

### Code map and flow

| File | What it is |
| -- | -- |
| `orm/crates/orm-query/src/lib.rs` | The entry points. `check_source` (line 295) reads the bytes; `check` (line 302) compiles the file, binds its DDL twice (bare and schema-qualified table names), then walks the declarations in file order. The 10 error codes are in `code` (line 39). `Error` (line 68) carries the code, the CrossQL code that caused it, if any, and the position; `located` prints `file:line:column: error[code] (CQ-…): message`. The signature types are `QuerySig` (line 222), `CheckSig`, `PolicySig` and `Signatures` (line 264). |
| `orm/crates/orm-query/src/ddl.rs` | Step 2. `bind` (line 22) parses the DDL `orm-compile` emits, binds each statement and applies it to a `MemoryCatalog`. `locate` (line 83) maps a refusal back to the schema file: inside a CHECK's text is `check-bind`; anything else is `ddl-bind`, a compiler bug. |
| `orm/crates/orm-query/src/query.rs` | Step 3. `check_text` (line 60) runs the steps over one text: `parse_one` (line 215), `markers` (line 255, named `$name` only), `bind_statement` with the header's types, `kind_of` (line 284), `check_returns` (line 317, with `check_joins` at line 356 for its joins), `crossdb_lower::lower`, then `plan_statement` under `ScanPolicy::Forbid`. The plan's accesses become the `read` lines. |
| `orm/crates/orm-query/src/origin.rs` | `origin` (line 12) follows a result column down the bound tree to the table column it reads, or `None` if it is computed. `returns` and the policy checks use it. `source` (line 21) does the same but yields the table scan's relation, `contains` (line 63) tells whether a relation sits under another, and `single_table` (line 73) finds the one table a join side reads; `check_joins` uses them. |
| `orm/crates/orm-query/src/policy.rs` | Step 4 and CHECKs. `Wrapped` binds a text inside a wrapper query and maps offsets back. `check_expr` (line 81) types a CHECK. `row_security` (line 110) binds `SELECT * FROM t WHERE (<text>)` and allows one filter on its table. `declarative` (line 157) whitelists the relational operators of projections, duality views and downsamples, and `joins_on_a_foreign_key` (line 243) allows only a join on a declared foreign key. `op_refused` (line 369) refuses non-deterministic functions such as `CURRENT_DATE`. |
| `orm/crates/orm-query/src/render.rs` | `run_text` (line 13) inserts the schema name before every module table the text names (CTE names skipped), giving the text the app runs. |
| `orm/crates/orm-query/src/text.rs` | `pos` (line 8) maps a byte offset in a backtick text to the schema file's line and column. |
| `orm/crates/orm-query/src/dump.rs` | `dump` (line 8): the `orm-query/1` text form. |
| `orm/crates/orm-query/src/dynamic.rs` | The builder: `Dynamic::from` (line 108), `join` (line 161, either end of a declared foreign key), `filter`, `order_by`, `limit`, `returns_entity`, `select`, and `prepare` (line 342), which renders a pipe query and calls `check_text`. |
| `orm/crates/orm-query/golden/orm-query/v1/` | The registered format `orm-query 1`. `queries.cxs` and `policies.cxs` have `.sig` files; `bad-<code>…` files have `.error` files. `tests/golden.rs` checks them all on a 4 MiB thread, and binds each run text against the qualified catalog. |
| `orm/crates/orm-query/tests/` | `modules.rs` checks `pim.cxs` and `messaging.cxs`; `dynamic.rs` covers the builder; `ddl_bind.rs` reaches `ddl-bind` through a hand-altered model. |
| `orm/crates/orm-schema/src/check.rs` | `default` (line 264): the `bad-default` check, which uses `crossdb-types`' `Value::parse` and counts text lengths in code points. |
| `orm/demos/orm-query-demo/src/main.rs` | The demo: `step` runs `signatures`, `errors`, `policies`, `modules` or `dynamic`; `check` checks any file. |

**Where to start reading:** `check` in `lib.rs`, then `check_text` in `query.rs`. Run `cargo run -q -p orm-query-demo -- check crates/orm-query/golden/orm-query/v1/queries-pipe.cxs` and compare each signature with its query.

**The flow of one declared query.** `items_by_brand(brand uuid) returns item = `…``:

1. `parse_one` parses the text with CrossDB's parser and requires one query, `INSERT`, `UPDATE`, `DELETE` or `MERGE`.
2. `markers` lexes the text and collects `$brand`. A marker the header doesn't declare, a header parameter never used, or a positional `?` is `query-params`.
3. `bind_statement` binds it against the bare-name catalog, with `$brand` given the type `UUID`. A wrong name or type is `query-bind`, with CrossDB's code (`CQ-NAME-0002`, `CQ-TYPE-0001`).
4. `check_returns` checks that the result is every column of `item`, in order, read straight from it.
5. `lower` and `plan_statement` plan it under `FORBID`. A full scan is `query-scan` (`CQ-PLAN-0001`).
6. The signature records the plan's read, `item index-seek ix_item_fk_brand_id (brand_id)`, and the run text `FROM pim.item …`.

### Designs and why

- **CrossDB's own front end, not a second parser** (decision 4). The checker binds against a catalog built from the exact DDL the compiler emits, so a query that checks here binds the same way in the engine. The rejected option, a CrossQL subset parsed by the ORM, would drift.
- **Unqualified names in the file, qualified at run time** (decision 22). CrossQL has no default schema yet (DB 25, planned), so the file's texts bind against a catalog with bare table names, and `render` adds `pim.` for the text the app runs. The golden test proves every run text binds against the qualified catalog with the same column types.
- **`returns` is explicit and strict** (decisions 5 and 18). A query marked `returns item` must return the whole entity unchanged, so ORM 5 can track it as an entity. Anything else is a view. A join is allowed only if it filters: an inner join whose `ON` equates every column of a candidate key of the other table, so it matches at most one row and cannot repeat the entity (decision 31; golden files `bad-query-returns-join.cxs` and `query-returns-join.cxs`).
- **Restricted languages as whitelists over the bound tree** (decision 9). The policy checks walk CrossDB's bound operators and expressions and allow a closed list, so a new CrossQL feature is refused until someone allows it.
- **`bad-default` uses the engine's value parser** (decisions 26 to 29). A default that doesn't fit its column (`int8 default 1000`, `date default "2026-13-45"`) used to pass every check. Now it fails at its column. `Value::parse` is CrossDB's own conversion, so the ORM and the engine agree; text lengths count Unicode code points, as PostgreSQL counts `varchar(n)` in characters.
- **The stack contract.** CrossDB's parser needs up to 4 MiB of stack ([CrossQL Reference](CrossDB-CrossQL-Reference), "Stack"), so the tests and the demo run the checker on a thread with that much. A long `a + b + …` chain overflows the binder even then (JAM-1062, found here).
- **Rejected:** a schema-qualified style for texts (decision 22); session values in row-security predicates (decision 20, until CrossQL has them); a fuzz target and benchmarks now (decisions 16 and 17: ORM 4m, JAM-1061, after the MVP ships).

### Stack concepts

- **Builder by value.** Each `Dynamic` step takes `self` and returns `Result<Self, Error>`, so `?` chains steps and a failed step ends the chain ([The Rust Book: the `?` operator](https://doc.rust-lang.org/book/ch09-02-recoverable-errors-with-result.html)).
- **`std::thread::Builder::stack_size`** sets a spawned thread's stack ([docs](https://doc.rust-lang.org/std/thread/struct.Builder.html#method.stack_size)). The main thread's stack is set by the OS, so the demo does its work on a spawned one.
- **Lifetimes on a borrowed builder.** `Dynamic<'a>` borrows the `Checked` file, so a builder can't outlive the schema it checks against ([The Rust Book: lifetimes](https://doc.rust-lang.org/book/ch10-03-lifetime-syntax.html)).
- **`SCAN POLICY FORBID`** is CrossDB's planner mode that refuses any full scan of a table not covered by an exempt path (DB 46; [CrossQL Reference](CrossDB-CrossQL-Reference), "Scan policy").

### Change it yourself

- **Declare a query in a module:** add `query name(p type) [returns t] = `…`` to its `.cxs` file and run `cargo run -q -p orm-query-demo -- check <file>`. A refusal names the line and column; a `query-scan` names the columns an index would need, so add a `path` for them.
- **Allow a new construct in a restricted language:** specify it on [ORM Schema Format](ORM-Schema-Format#restricted-languages), add it to `declarative`'s operator list or `op_refused` in `policy.rs`, and add a golden file that uses it.
- **Add a checker code:** add it to `code` and `code::ALL` in `lib.rs` and to the wiki's errors table, return it from the step, and add a `bad-<code>….cxs` golden file. Run `ORM_GOLDEN_WRITE=1 cargo test -p orm-query`, review the `.error`, then `crossdb-policy formats --root . --write-digests`.
- **What breaks:** the golden test (a changed signature or error, which is a new `orm-query` version under rule 14), `modules.rs` (a module file stops checking), the demo's test, and `crossdb-policy formats` in CI.

### Explain it

**2 minutes.** Our ORM writes each module's queries as CrossQL text inside the schema file. ORM 4 checks every one of them at build time with the database's own parser, binder and planner, against the exact tables the schema compiles to. A misspelled column, a parameter of the wrong type, or a query that would scan a whole table fails the build with the file, line and column. A query that passes gets a typed signature (its parameters, its result columns, and which index each read uses), which the code generator turns into typed methods. Policy texts are held to small whitelisted languages, so no logic slips into the database. A query built at run time goes through exactly the same checks.

**10 minutes.** Add:
- the six steps, and why binding comes before planning;
- the two catalogs, and why texts are written without the schema name;
- how `returns` is proved with `origin`, and why its joins must match a key;
- the restricted languages and the foreign-key join rule;
- the signature format and why it is frozen;
- the dynamic builder, and why its errors are the declared ones;
- what this ticket found: the `length()` CHECK in `pim.cxs` (CrossQL has `char_length`), defaults that didn't fit, and the binder's stack overflow (JAM-1062).

### Q&A drill

- **Why not trust the database to reject a bad query at run time?** It would, but only when that code path runs. Checking at build time means no query ships that can't bind, and none that scans a table.
- **How does the checker know a query does a full scan?** It plans it with CrossDB's planner under `SCAN POLICY FORBID`, which refuses a scan with `CQ-PLAN-0001`. No heuristic is involved.
- **Why does `items_by_brand` read an index on `brand_id`?** The compiler gives every foreign key an index, `ix_item_fk_brand_id`, and the planner seeks it for `brand_id = $brand`.
- **What is a run text?** The query with its module's tables schema-qualified, ready for the engine, which has no default schema yet.
- **What does `allow scan` do?** It declares a path whose full scan is acceptable. The planner applies it only when no index serves the query, and the compiler always emits the path's index, so today it never changes a plan.

### Glossary

- **Declared query:** a named CrossQL text with typed parameters in a schema file.
- **Signature:** what a declared query checks to: statement kind, rows, parameters, columns, plan reads and run text.
- **Entity query:** a query with `returns t`, whose rows are whole rows of `t`.
- **Run text:** the text the app sends, with schema-qualified table names.
- **Restricted language:** the whitelisted subset of CrossQL a policy text may use.
- **Exempt path:** a `path … allow scan "reason"`, whose full scan the planner accepts.
- **Scan policy:** CrossDB's planner setting; `FORBID` refuses full scans.
- **Origin:** the table column a result column reads, found by walking the bound tree.

### Exercises

1. Run `cargo run -q -p orm-query-demo -- check crates/orm-query/golden/orm-query/v1/bad-query-params-unused.cxs`. Where does the error point, and why there? *Answer: at 18:19, the parameter `id` in the header, because the text never uses it.*
2. Copy `queries.cxs`, delete the line `path by_kind (kind) allow scan "…"`, and check the copy. *Answer: `query-scan` at 50:7 on `units`: without the path, no index leads with `kind`.*
3. In a copy of `queries.cxs`, change the `names` join to `ON b.name = i.name` and check it. Does it pass, and how does brand's read change? *Answer: it passes; declared queries may join on any columns. Brand's read becomes `index-seek ix_brand_uq_name (name)`. The same join in a projection is `policy-restricted`, which allows only foreign-key joins.*
4. Build `Dynamic::from(&checked, "unit")?.filter("unit.kind", Cmp::Eq)?.prepare()?` (see `tests/dynamic.rs`). Which index does it read? *Answer: `ix_unit_path_by_kind`, the exempt path's index.*

## ORM 5: Rust code generation (JAM-962)

ORM 5 adds two crates. `orm-runtime`, at the new lowest layer `runtime`, is what generated code uses. `orm-codegen`, at the new highest layer `codegen`, reads a file that ORM 2 to ORM 4 accept and writes one Rust file: per table an entity with dirty bits, a borrowed view, a column enum and a handle module; per view query a row type; and a `queries` module with a typed function per declared query. The spec is [ORM Rust Output](ORM-Rust-Output).

### Code map and flow

| File | What it is |
| -- | -- |
| `orm/crates/orm-codegen/src/lib.rs` | The entry points: `generate_source` (line 86) checks a file with `orm_query::check_source`, then calls `rust::generate`; `generate_file` (line 92) does it on a 4 MiB thread; `build` (line 113) is what a `build.rs` calls. `Error` (line 30) has the one code `rust-name`; `Refusal` (line 62) is either ORM 4's refusal or the generator's. |
| `orm/crates/orm-codegen/src/rust.rs` | The emitter. `generate` (line 408) first claims every generated name (`Names`), so any collision is refused before a line is written; then it writes, per table, `entity` (line 540), `view` (line 796) and `handles` (line 874), per view query a `view`, and per query `query` (line 942). The layout helpers at the top, `Expr` (line 37) and `Out` (line 94) with `expr`, `assign`, `assign_typed`, `sig` and `struct_lit`, apply rustfmt's width rules. |
| `orm/crates/orm-codegen/src/names.rs` | `ident` (line 20; raw identifiers for keywords), `camel` (line 29), `upper` (line 45), and `Names::claim` (line 64), which refuses a second claim of one name in one scope. |
| `orm/crates/orm-codegen/src/types.rs` | The type mapping: `rust` (line 49) gives each `Kind`'s owned type, how getters lend it (`Lend`) and its `Param` variant; `read` (line 91) the `BatchRef` call a view getter makes; `view_type` (line 134); `kind_expr` (line 144). |
| `orm/crates/orm-runtime/src/batch.rs` | `BatchRef<'b>` (line 98), a borrowed batch in DB 41's layout; `check` (line 137) validates a batch against a row type's kinds; then the typed accessors (`i32_at`, `text`, `decimal_at`, …) that getters call. |
| `orm/crates/orm-runtime/src/entity.rs` | `Bits<N>` (line 6), the dirty bits; `Same` (line 53), exact equality; `track` (line 140), which every setter calls; `Own` and `own`, which turn a view's borrowed text, bytes or element into the entity's owned field. |
| `orm/crates/orm-runtime/src/exec.rs` | `Param`, the `Execute` (line 62), `ResultSet` and `RowKind` traits, `Rows` (its `new` at line 119 checks every batch) and `Batch`, and `query_rows`, `query_entities` (line 214) and `change`, which generated functions call. |
| `orm/crates/orm-runtime/src/handle.rs` | `Table`, `Column` (line 19, `qualified` at line 64) and `ForeignKey`, with `const` constructors so handles are constants. |
| `orm/crates/orm-runtime/src/kind.rs` | `Kind`, one variant per schema type, and `fits`, how DB 41 holds each kind. |
| `orm/crates/orm-runtime/src/mem.rs` | `MemBatch` (line 54) builds a batch from `Value`s; `MemExecutor` (line 317) answers registered run texts and records each call. |
| `orm/crates/orm-query/src/dynamic.rs` | `DynamicName` (line 66): the trait the builder's steps take, for strings and handles. |
| `orm/crates/orm-codegen/snapshots/` and `tests/` | The six snapshots and `snapshots.rs` (byte compare plus `rustfmt --check`); `refusals.rs`, the `rust-name` errors. |
| `orm/testing/orm-codegen-compile/` | `build.rs` generates the six snapshot schemas; `src/lib.rs` includes them; `tests/behavior.rs` runs them on `MemExecutor`; `tests/dynamic_handles.rs` drives the builder with handles. |
| `orm/demos/orm-codegen-demo/` | The demo: `scene` runs `generate`, `dirty`, `views`, `queries` or `modules`; `generate_file` prints any file's Rust. |

**Where to start reading:** `generate` in `rust.rs`, next to `snapshots/queries.rs`, the output for orm-query's golden `queries.cxs`. Then `track` in `entity.rs` and `check` in `batch.rs`.

**The flow of one `returns` query.** `items_by_brand(brand uuid) returns item`:

1. At build time, `build.rs` calls `orm_codegen::build("pim.cxs")`. ORM 4 checks the file and gives the query a signature: rows `Entity("item")`, one parameter `brand UUID`, and its run text.
2. `query` writes `ITEMS_BY_BRAND` and `items_by_brand<E: Execute>(exec, brand: Uuid)`, whose body builds `[Param::Uuid(brand)]` and calls `query_entities::<ItemView<'static>, E, _>(…, Item::from_view)`.
3. At run time, `query_entities` calls `exec.query(ITEMS_BY_BRAND, &params)`, wraps the result in `Rows::new`, which calls `BatchRef::check(ItemView::KINDS)` on every batch, then calls `Item::from_view` on each live row.
4. `from_view` reads each column through the view's getters (`self.batch.uuid_at(0, self.row)`, `self.batch.text(1, self.row)`, …), copies text into `String`s with `own`, and sets the state to `Loaded`.
5. Later, `item.set_name(v)` swaps the value in and calls `track`, which sets bit 2 and keeps `"Bolt"` in the boxed originals until the name is set back.

### Designs and why

- **Generated code depends on a small runtime, not on the generator** (decision 2). The crate that runs queries needs only `orm-runtime`; the parser, binder and planner run only in `build.rs`. The rejected option, a runtime inside `orm-codegen`, would link CrossDB's front end into every app.
- **`build.rs` into `OUT_DIR`, not committed files** (decision 3). Generated code can't drift from its schema file, and cargo reruns the generator only when the file changes (`rerun-if-changed`). The snapshots in `orm-codegen` let a reviewer see the output anyway.
- **Bits plus lazy originals** (decision 7). One bit per column answers "what changed" in a few word operations. Originals are boxed and allocated only on the first change, so a loaded entity that is only read costs no extra allocation. Reverting a change clears its bit (decision 8: exact equality), so ORM 8 won't write an `UPDATE` that changes nothing.
- **A concrete borrowed batch, checked once** (decisions 1, 17 and 20). DB 41 isn't on `main`, so `BatchRef` borrows slices in DB 41's layout. `Rows::new` checks every batch once; after that, getters index slices without checks that can fail, and with no `unsafe`. The rejected option, unchecked UTF-8 behind `unsafe`, would turn an engine bug into undefined behavior.
- **Two levels of iteration** (decision 18). A row borrows its batch, and Rust's `Iterator` can't yield items that borrow the iterator itself, so a flat `rows.iter()` over all batches isn't possible in safe Rust. `batches()` then `rows()`, plus `try_for_each`, give every row with the borrow checker's guarantees.
- **The emitter writes rustfmt's layout** (decision 12). A build needs no rustfmt, and the snapshot test proves the output is rustfmt's. The cost is a small layout model of rustfmt's width rules, and the emitter keeps to constructs that model covers (a `let params = [...]` before each call, so no call ends in an array argument rustfmt would overflow).
- **Refuse, don't rename** (decisions 4, 19 and 21). Names keep the schema's words; a collision is an error at the table or query, so the developer chooses the new name in the schema file.

### Stack concepts

- **Build scripts.** Cargo compiles and runs `build.rs` before the crate, and the script writes generated files to `OUT_DIR` ([The Cargo Book, Build Scripts](https://doc.rust-lang.org/cargo/reference/build-scripts.html)). `cargo:rerun-if-changed` limits reruns to the listed files.
- **`include!`** pastes a file's tokens into the module where it is called ([std::include](https://doc.rust-lang.org/std/macro.include.html)); `concat!(env!("OUT_DIR"), "/pim.rs")` builds the path at compile time.
- **Lifetimes and borrowing.** `ItemView<'b>` holds `&'b BatchRef<'b>`, so the compiler rejects any use of a view after its batch is dropped ([The Rust Book, Validating References with Lifetimes](https://doc.rust-lang.org/book/ch10-03-lifetime-syntax.html)).
- **Generic associated types.** `RowKind::Row<'b>` is a type with a lifetime parameter inside a trait, which lets one `'static` marker type name its row at any batch's lifetime ([The Rust Reference, Associated types](https://doc.rust-lang.org/reference/items/associated-items.html#associated-types)).
- **Const generics.** `Bits<const N: usize>` is a fixed array whose length is a type parameter, so the dirty bits need no heap ([The Rust Reference, Const generics](https://doc.rust-lang.org/reference/items/generics.html#const-generics)).
- **Raw identifiers.** `r#type` lets a keyword be a name ([The Rust Reference, Identifiers](https://doc.rust-lang.org/reference/identifiers.html)); `self`, `super` and `crate` can't be raw, hence `self_`.

### Change it yourself

- **Add a method to every entity.** Add its name to the fixed list in `check_entity_names` (`rust.rs`), so a column of that name is refused, and write it in `entity`. Run `ORM_SNAPSHOT_WRITE=1 cargo test -p orm-codegen`, review the snapshot diffs, then `cargo clippy --workspace --all-targets -- -D warnings`. If the snapshot test then reports "not in rustfmt's layout", the new code uses a construct the layout helpers don't model; restate it with the helpers or simpler lines.
- **Change a type mapping.** Edit `rust`, `read` or `view_type` in `types.rs`, and the matching accessor in `batch.rs` if the batch side changes. The `types` snapshot shows every kind; `orm-codegen-compile` proves it compiles.
- **Support a new schema type.** Add the `Kind` variant and its `of`, `ty`, `fits` and `is_encoded` arms in `kind.rs`, a `ColumnData` arm and an accessor in `batch.rs`, a `Param` variant in `exec.rs`, a `MemBatch` arm in `mem.rs`, the three functions in `types.rs`, a column in `snapshots/types.cxs`, and its row in ORM-Rust-Output's type table.

### Explain it

**In 2 minutes.** Our modules describe their tables and queries in schema files. ORM 5 turns each file into Rust at build time. Each table becomes a struct with typed getters and setters. A setter on a loaded row flips one bit and keeps the old value, so saving later writes only the changed columns, and setting a value back undoes the change. Queries become typed functions: the parameters have Rust types, and the results come back either as those structs or as views. A view reads straight out of the engine's columnar batch without copying, and the compiler guarantees it's never used after the batch is gone. The generated code is checked like hand-written code: it passes rustfmt and clippy, and tests run it.

**In 10 minutes,** add: why a runtime crate separate from the generator (apps don't link the parser); how a batch is validated once so the getters can be simple slice reads with no `unsafe`; why rows are walked batch by batch (an iterator can't lend out items that borrow itself); the exact-equality rule that makes reverting a change free; how the emitter matches rustfmt's layout so builds need no formatter; and why collisions are errors rather than renames. Then show the demo's `dirty` and `views` scenes.

### Q&A drill

- *Why not derive the setters with a macro?* A procedural macro would need a crate such as `syn`, which rule 12 rules out, and a `macro_rules!` macro can't read the schema file. A build script generates plain code that is readable and debuggable.
- *What stops a view from outliving its batch?* The lifetime `'b`: a view holds `&'b BatchRef<'b>`, and `Rows` owns the result the batches borrow from. Code that keeps a row after `rows` is dropped doesn't compile.
- *What happens if the engine sends invalid UTF-8?* `Rows::new` calls `BatchRef::check`, which refuses it as `QueryError::Shape` before any getter runs (test `text_must_be_utf8` in `orm-runtime/tests/batch.rs`).
- *Why are `1.0` and `1.00` different?* Equality is exact: same coefficient and scale (decision 8). The database stores the scale, so changing it is a real change.
- *How do you know the output is rustfmt's?* `tests/snapshots.rs` runs `rustfmt --check` on every snapshot, including pim's and Messaging's full files.

### Glossary

- **Entity:** a generated struct for one table row that owns its values and tracks changes.
- **View:** a generated struct that borrows one row of a batch; it owns nothing.
- **Row type:** the view generated for a view query, with exactly its result columns.
- **Dirty bit:** one bit per column, set while the column differs from its loaded value.
- **Originals:** the loaded values of the changed columns, kept only while they differ.
- **Batch:** up to 2048 rows held column by column, as DB 41's executor produces them.
- **Selection vector:** the list of a batch's live rows, ascending, when some rows are filtered out.
- **String view:** 16 bytes per text value: its length, then the bytes inline (up to 12) or a prefix and the bytes' place in a buffer.
- **Handle:** a typed constant naming a table, column or foreign key, for the dynamic builder.
- **`rust-name`:** the generator's error for a name generated Rust can't hold.

### Exercises

1. Run `cargo run -q -p orm-codegen-demo -- generate crates/orm-query/golden/orm-query/v1/queries-pipe.cxs` and find `set_discontinued_on`. Which bit does it pass to `track`? *Answer: 4, the column's position in `item`.*
2. In a copy of `queries.cxs`, add a column `set_name text` to `item` and generate it. *Answer: `rust-name`: the getter of column `set_name` and the setter of column `name` both become `set_name`.*
3. In `orm-runtime/tests/batch.rs`, change `a_valid_text_column_passes_inline_and_out_of_line` so the out-of-line view's prefix is `b"a sx"`. What does `check` say? *Answer: "a view outside its buffers": the prefix must match the buffer's first four bytes.*
4. In `testing/orm-codegen-compile/tests/behavior.rs`, add `item.set_name("Bolt".into())` right after loading, and assert `item.changed().count()`. *Answer: 0: setting a column to the value it already has records nothing.*

## ORM 6: C# code generation and the MSBuild target (JAM-963)

ORM 6 makes the same schema files produce C#. `orm-codegen` gains a second emitter, `csharp.rs`, beside the Rust one. A new crate, `orm/tools/orm-codegen-cli` (layer `cli`, the new top layer), runs it from the command line. A new C# library, `src/Crossdock.Orm`, is the runtime generated C# uses. The root `Directory.Build.targets` runs the compiler before `CoreCompile` for every `OrmSchema` item, so `dotnet build` on `Crossdock.Pim` or `Crossdock.Messaging` generates their C#. The spec is [ORM C# Output](ORM-CSharp-Output).

### Code map and flow

| File | What it is |
| -- | -- |
| `Directory.Build.targets` | The MSBuild target. `_OrmPrepare` (line 26) hashes the compiler's inputs and each schema file and decides, per file, whether to run; `_OrmToolchain` (line 75) checks `cargo --version`; `_OrmReport` (line 94) is the inline task that logs a failed run and stops the build; `_OrmRun` (line 128) runs the compiler once per file (target batching) and writes the stamp; `OrmGenerate` (line 153) runs the steps in order before `CoreCompile` and adds each `.g.cs` to `Compile`. |
| `orm/tools/orm-codegen-cli/src/main.rs` | `parse` (line 24) reads `csharp <schema.cxs> --out <dir> --namespace <ns>`; `run` (line 57) generates and writes `<stem>.g.cs` through a `.partial` file and a rename; `main` (line 90) maps the outcome to exit codes 0, 1 (refused) and 2 (usage or I/O). |
| `orm/crates/orm-codegen/src/lib.rs` | `generate_csharp_source` (line 144) and `generate_csharp_file` (line 151), the C# entry points; `Refusal::msbuild` (line 103) prints any refusal in MSBuild's canonical format; `CSHARP_NAME` (line 34), the generator's own error code. |
| `orm/crates/orm-codegen/src/csharp.rs` | The emitter. `generate` (line 519) checks the namespace, claims every generated name (`check_view_names` line 347, `check_entity_names` line 398), then writes per table `entity` (line 688), `column_enum` (line 881), `view` (line 900) and `handles` (line 1065), per view query a `view`, and one `<Schema>Queries` class of `query` methods (line 1135). `cs` (line 202) is the type mapping; `pascal` (line 108) and `camel` (line 121) make names. |
| `src/Crossdock.Orm/Batch.cs` | `OrmBatch` (line 9), a batch in DB 27's C ABI layout; `BatchReader` (line 112), the ref struct every getter reads through; `BatchShape.Check` (line 297), which validates a batch against a row type once; `Rows<TRow>` (line 395) and `Batch<TRow>` (line 468), the two levels of iteration. |
| `src/Crossdock.Orm/Entities.cs` | `EntityState`, `Original<T>` (line 16), `Same.Equal` (line 42, exact equality) and `Track.Change` (line 112), which every setter calls. |
| `src/Crossdock.Orm/Exec.cs` | `IOrmExecutor` (line 8), `OrmParam` (line 29), and `Query` (line 239): `RowsAsync`, `EntitiesAsync` and `ChangeAsync`, which generated methods call. |
| `src/Crossdock.Orm/Values.cs`, `Kinds.cs`, `Handles.cs` | The value types with no .NET equivalent (`Decimal128`, `Int256`, `Hierarchy`, …), `OrmKind` and `ColumnKind`, and the typed handles `Table<T>`, `Column<T, TValue>`, `ForeignKey<T, TTo>`. |
| `src/Crossdock.Orm/Mem.cs` | `MemBatchBuilder` (line 11) lays out a batch exactly as DB 27 does; `MemExecutor` (line 262) answers registered run texts and records each call. |
| `orm/crates/orm-codegen/snapshots/*.cs`, `tests/snapshots.rs`, `tests/csharp_refusals.rs` | The six C# snapshots, compared byte for byte, and the `csharp-name` refusals. |
| `tests/Crossdock.Orm.Tests` | The runtime's tests; it also compiles the six `.cs` snapshots and runs them (`SnapshotCodeTests.cs`). |
| `tests/Crossdock.Orm.Generated.Tests` | Code generated through the target itself: `GeneratedTests.cs` (the target's output equals the snapshot, the stamp, nulls) and `TargetTests.cs` (a throwaway project built again and again: generate, skip, regenerate, refuse, missing cargo or toolchain, cargo failure). |
| `demos/Crossdock.Orm.Demo` | The demo: `BuildScenes.cs` (build, skip, error) on `BuildFixture.cs`'s throwaway project, and `RunScene.cs` on the code its own build generated. |

**Where to start reading:** `OrmGenerate` and `_OrmRun` in `Directory.Build.targets`, then `generate` in `csharp.rs` next to `snapshots/queries.cs`, then `BatchShape.Check` and `Track.Change`.

**The flow of one build.** `dotnet build src/Modules/Crossdock.Pim`:

1. MSBuild imports `Directory.Build.targets` after the project file. `OrmGenerate` runs before `CoreCompile` because the project has `<OrmSchema Include="pim.cxs"/>`.
2. `_OrmPrepare` hashes the compiler's sources into `obj/…/orm/compiler.inputs` and hashes that file; hashes `pim.cxs`; and compares `schema-hash namespace compiler-hash` with `obj/…/orm/pim.cxs.stamp`. A match marks the file as skipped.
3. If not skipped, `_OrmToolchain` runs `cargo --version` in `orm/` (rustup reads `orm/rust-toolchain.toml` there), and `_OrmRun` deletes the stamp and runs `cargo run -q --release --locked … -p orm-codegen-cli -- csharp pim.cxs --out obj/…/orm --namespace Crossdock.Pim.Orm`.
4. The CLI parses and checks the file with ORM 2 to ORM 4 (`orm_query::check_source`), emits C# with `csharp::generate`, and writes `pim.g.cs`. On a refusal it prints `pim.cxs(30,17): error ORM-…: …` and exits 1.
5. On exit 0, `_OrmRun` writes the stamp. On any other exit, `_OrmReport` logs the captured lines (canonical ones become located errors) and fails, so the build stops before compiling stale code.
6. `OrmGenerate` adds `pim.g.cs` to `Compile`, and Roslyn compiles it with the module's own code.

**The flow of one query at run time.** `await PimQueries.ItemsByBrandAsync(exec, brand)`:

1. The generated method rents an `OrmParam[]` from `ArrayPool`, sets `_p[0] = OrmParam.Uuid(brand)`, and calls `Query.EntitiesAsync<ItemView, Item>`.
2. `Query.RowsAsync` awaits `exec.QueryAsync(text, params)`, returns the array to the pool, and wraps the result in `Rows<ItemView>`, which calls `BatchShape.Check(batch, ItemView.Columns)` on every batch.
3. `EntitiesAsync` walks each batch's rows; `ItemView.Create(reader, row)` is a ref struct over the batch's memory, and `Item.FromView` copies each column into the entity and sets `Loaded`.
4. Later, `item.Name = "Hex bolt"` calls `Track.Change`, which sets the column's bit and keeps `"Bolt"` in the boxed originals until the name is set back.

### Designs and why

- **One schema compiler, two emitters** (decisions 6 and 22). The C# comes from the same checked model as the Rust, so both languages refuse the same files with the same errors. The rejected option, a C# source generator, would mean a second parser and checker in C#, and Roslyn source generators can't call the Rust core.
- **`cargo run` from MSBuild, skipped by content hashes** (decisions 6 and 7). Cargo builds the compiler on first use and whenever its sources change; the stamp makes an unchanged build skip cargo entirely. Times aren't used, so a fresh checkout, a touch or a branch switch back doesn't regenerate. The rejected option, MSBuild's `Inputs`/`Outputs` timestamps, can't notice a namespace change and reruns after every checkout.
- **Errors in MSBuild's canonical format, and a stop** (decisions 8 and 37). The IDE links each error to the schema file's line and column. The inline task exists because `Exec` can either let the build go on (compiling the stale `.g.cs`) or add a generic MSB3073 error; logging the lines itself and failing gives one located error and a stop.
- **Views over DB 27's batch, checked once** (decisions 2, 14 and 26). A view is a `ref struct` over native memory: a TEXT getter returns the UTF-8 bytes in place, and a `…String()` method allocates only when asked. `BatchShape.Check` validates the layout once per batch, so getters are plain reads. C# can't prove at compile time that a view is never read after its batch is released, so each read checks the batch's released flag and throws `ObjectDisposedException` instead of reading freed memory.
- **Entities as in Rust** (decision 13). A `ulong` dirty bitset per 64 columns, originals boxed on the first change, a revert clears the bit by exact equality. So ORM 8 won't write an `UPDATE` that changes nothing.
- **`global::` everywhere, refuse instead of rename** (decisions 32, 30 and the `csharp-name` code). Generated code never depends on what `using` lines or type names a project has, and a name the C# can't hold is an error at the schema line, so the developer picks the new name.
- **The targets in `Directory.Build.targets` itself** (decision 36). `arch-fitness` reads project files with a reader that fails closed on `Import`, so the targets are written inline, and with no CDATA, which the same reader refuses.

### Stack concepts

- **`Directory.Build.targets`.** MSBuild imports the nearest one above a project after the project's own content ([Customize your build by folder](https://learn.microsoft.com/en-us/visualstudio/msbuild/customize-by-directory)).
- **Target ordering and batching.** `BeforeTargets="CoreCompile"` hooks a target in front of the compiler; `Outputs="%(_OrmJob.Identity)"` runs `_OrmRun` once per item ([Target build order](https://learn.microsoft.com/en-us/visualstudio/msbuild/target-build-order), [MSBuild batching](https://learn.microsoft.com/en-us/visualstudio/msbuild/msbuild-batching)). A target's `Condition` is evaluated before its `DependsOnTargets` run, which is why `OrmGenerate` lists every step.
- **`GetFileHash`**, MSBuild's built-in SHA-256 task ([GetFileHash task](https://learn.microsoft.com/en-us/visualstudio/msbuild/getfilehash-task)).
- **Inline tasks.** `RoslynCodeTaskFactory` compiles a task written in C# inside the project file ([MSBuild inline tasks with RoslynCodeTaskFactory](https://learn.microsoft.com/en-us/visualstudio/msbuild/msbuild-roslyn-codetaskfactory)); `TaskLoggingHelper.LogMessageFromText` parses a canonical diagnostic line ([API reference](https://learn.microsoft.com/en-us/dotnet/api/microsoft.build.utilities.tasklogginghelper.logmessagefromtext)).
- **`ref struct` and `allows ref struct`.** A ref struct lives only on the stack, so it can hold a span over native memory ([ref structure types](https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/builtin-types/ref-struct)); C# 13's `allows ref struct` lets a generic method take one as a type argument, which is how `Rows<TRow>` works over views.
- **Static abstract interface members.** `IRowKind<TSelf>.Create` and `Columns` are static members a generic method calls through its type parameter ([Static abstract members in interfaces](https://learn.microsoft.com/en-us/dotnet/csharp/whats-new/tutorials/static-virtual-interface-members)).
- **`ArrayPool<T>`** lends arrays to avoid an allocation per call ([ArrayPool<T>](https://learn.microsoft.com/en-us/dotnet/api/system.buffers.arraypool-1)).

### Change it yourself

- **Add a method to every entity.** Add its name to `check_entity_names` in `csharp.rs` (so a column of that name is refused) and write it in `entity`. Run `ORM_SNAPSHOT_WRITE=1 cargo test -p orm-codegen` in `orm/` and review the `.cs` diffs; then `dotnet test tests/Crossdock.Orm.Tests tests/Crossdock.Orm.Generated.Tests`, which compile the snapshots and the target's output.
- **Change a type mapping.** Edit `cs` in `csharp.rs` and, if the read changes, the matching `BatchReader` getter in `Batch.cs`, `OrmParam` in `Exec.cs` and `MemBatch` in `Mem.cs`. The `types` snapshot shows every kind, and `SnapshotCodeTests` round-trips them.
- **Change what the target hashes.** Edit the `_OrmToolInput` items in `_OrmPrepare`. Any change to the stamp's contents makes every project regenerate once. `TargetTests` covers skip and regenerate.
- **Use generated code in a project.** Add `<OrmSchema Include="x.cxs" />` and a reference to `Crossdock.Orm` (plus `- orm` in the project's `service.cxd` libraries), then build; the types are in `<RootNamespace>.Orm`, or the item's `Namespace` metadata.

### Explain it

**In 2 minutes.** Our modules describe their tables and queries in schema files. When you run `dotnet build`, a build step hands each schema file to our Rust compiler, which checks it against the database's own parser and planner and writes C#: a class per table with change tracking, a zero-copy view per row, and a typed method per query. If the file hasn't changed, the step is skipped by comparing content hashes. If a query is wrong, the build fails with one error that points at the line and column in the schema file, and stops before compiling anything stale. At run time the generated code reads the database's columnar batches in place, checking each batch's layout once.

**In 10 minutes,** add: why one compiler serves both Rust and C#; how the stamp works and why hashes beat timestamps; the MSBuild details (BeforeTargets, batching, the inline task and why `Exec` alone couldn't stop the build cleanly); how ref struct views avoid copies and what replaces Rust's borrow checker (a released flag per read); the entity's dirty bits and revert rule; and why names are refused instead of renamed. Then show the demo's error and run scenes.

### Q&A drill

- *Why not a Roslyn source generator?* It would need the schema checker in C#; the checker is the Rust core with CrossDB's binder and planner. Running the real compiler from MSBuild means one source of truth.
- *What does a clean build cost, and an unchanged one?* In this container: the first build of Pim took 43 s, most of it compiling the compiler in release mode; a rebuild with nothing changed skipped the compiler and took 2.6 s for the whole build (measured during JAM-963, not a benchmark).
- *What stops a view from being read after its batch is freed?* Nothing at compile time; each getter checks the batch's released flag and throws `ObjectDisposedException` (decision 26), tested in `BatchTests`.
- *Why does a refused build leave no stamp?* `_OrmRun` deletes the stamp before running and writes it only on exit 0, so the next build always reruns the compiler on a file that was refused (`TargetTests.It_generates_skips_regenerates_and_fails_located`).
- *Why did the CI build need a separate `cargo --version`?* The parallel build has several projects run cargo in `orm/` at once; on a fresh machine each one made rustup install the pinned toolchain's components, and the downloads collided. The CI step installs them once first.

### Glossary

- **`OrmSchema` item:** a project's schema file, which turns the target on for that project.
- **Stamp:** `obj/…/orm/<file>.stamp`, holding the schema hash, the namespace and the compiler hash the `.g.cs` was made from.
- **Compiler hash:** the SHA-256 of `compiler.inputs`, the list of hashes of every source the compiler is built from.
- **Canonical format:** MSBuild's `file(line,col): error CODE: message` diagnostic line.
- **`ORM-toolchain`:** the error for a missing cargo or toolchain, or a cargo failure before the compiler ran.
- **`csharp-name`:** the generator's error for a name the generated C# can't hold.
- **View:** a generated `ref struct` over one row of a batch; it owns nothing.
- **Batch:** a result chunk in DB 27's C ABI layout: a header, then per column a validity bitmask and fixed slots, offsets or element tables.

### Exercises

1. Run `dotnet run --project demos/Crossdock.Orm.Demo -- error`. Which line and column does the error name, and why that column? *Answer: the line of the appended query, and the column of `skew` inside the query text: ORM 4 maps CrossDB's position back into the schema file.*
2. Build `src/Modules/Crossdock.Pim` twice, then change only a `///` comment in `pim.cxs` and build again. Does `obj/Debug/net10.0/orm/pim.g.cs` change? *Answer: yes: doc comments become `<summary>` lines, so the schema hash and the output change.*
3. Add `<OrmSchema Include="pim.cxs" Namespace="Pim.Data" />` in place of the item in `Crossdock.Pim.csproj` and build. What happens, and why does it regenerate? *Answer: it builds, and the compiler runs again because the namespace is part of the stamp; `pim.g.cs` now starts with `namespace Pim.Data;`. Nothing in Pim uses the generated types yet (ORM 12 ports it), so nothing else breaks. Revert it.*
4. In `tests/Crossdock.Orm.Tests/ValueTests.cs`, assert that `OrmParam.Date(new DateOnly(2026, 1, 2)).ToString()` equals `"Date 2026-01-02"` under `de-DE`. Why does it pass? *Answer: `OrmParam.ToString` formats with the invariant culture and dates in ISO 8601's "O" form (`Parameters_print_the_same_in_every_culture`).*
