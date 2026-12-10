# ORM Code Guide

Crossdock's own object-relational mapper (epic JAM-956) replaces EF Core. It has a Rust core in the `orm/` Cargo workspace and a planned C# wrapper, `src/Crossdock.Orm` (ORM 9). This guide teaches its code, one chapter per ORM ticket. Planned parts are marked planned; see [Architecture](Architecture#languages) and [Tech Stack Review](Tech-Stack-Review#the-orm-epic).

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
