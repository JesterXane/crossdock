# ARCH Code Guide

_Last updated: 2026-12-12, during JAM-671 (ARCH 4)._

This page teaches the code in `arch/`, the Rust workspace of the ARCH services. It is written so you can read the code, change it by hand and explain it. It grows ticket by ticket: each ARCH ticket adds its chapter. For the design as built see [Architecture](Architecture#service-catalog-and-fitness-functions-arch-1); for the descriptor format see [ARCH Service Descriptor Format](ARCH-Service-Descriptor-Format).

Paths are relative to `arch/` unless they start with `src/`, `.github/`, `crossdb/` or `docs/`.

## Workspace overview

```
arch/
  Cargo.toml              workspace root: members, [workspace.metadata.policy] (layers, path-workspaces,
                          fuzz-targets) and [workspace.metadata.arch] (deployable-layers, empty)
  Cargo.lock              committed; only workspace crates and the crossdb-policy path dependency
  rust-toolchain.toml     Rust 1.100.1 + clippy + rustfmt (the same pin as crossdb/)
  formats.txt             the format registry: service-descriptor, contract-idl, and ARCH 59's artifact, run-api,
                          run-log and run-state (rule 14)
  crates/decl-lex         foundation: the shared lexer of the declaration formats (ORM 2 will reuse it)
  crates/arch-catalog-model  model: ServiceDescriptor and its parts (arch-chassis until ARCH 4)
  crates/arch-json        foundation: strict JSON parser and canonical writer (ARCH 4)
  crates/arch-http        foundation: HTTP/1.1 and HTTP/2 server on crossdb-rt, and a test client (ARCH 4)
  crates/arch-chassis     runtime: the service chassis (ARCH 4)
  crates/arch-descriptor  catalog: the service.cxd parser, writer and canonical form, with golden files
  crates/arch-msbuild     catalog: .csproj project references, through an XML subset reader
  crates/arch-idl         catalog: the contract IDL (.cxi) lexer, parser, checker and canonical model, with golden files
  crates/arch-artifact    catalog: the signed artifact format, the content-addressed store and the arch-artifact tool
  tools/arch-run          node: the process runner (ARCH 59): serve, hold, record, log and the client commands
  tools/arch-fitness      checks: the fitness functions and the generated wiki pages
  tools/arch-idlgen       checks: writes the C# and Rust contract packages, and checks they are current
  testing/arch-fuzz       test: the fuzz targets and their seeded mutation driver
  testing/arch-bench      test: the rule 17 benchmark, run by hand
  testing/arch-idl-compile(-base)  test: compile and use the golden generated Rust
  demos/arch-fitness-demo demo: the ARCH 1 visual demo
  demos/arch-idlgen-demo  demo: the ARCH 7a visual demo
  testing/arch-run-probe  test: the static probe the runner's tests start, one step per argument
  demos/arch-run-demo     demo: the ARCH 59 visual demo
  demos/arch-chassis-demo demo: the ARCH 4 visual demo, a chassis service and its client
```

Layers, lowest first: contract < foundation < model < catalog < runtime < checks < node (`runtime` since ARCH 4). `contract` holds the crates `arch-idlgen` generates into `arch/contracts/` (none yet; ARCH 2 adds the first). A crate may depend on its own layer or a lower one; `test` and `demo` crates on anything; `tool` crates on tools only. `crossdb-policy check --root arch` enforces it, and the std-only and `unsafe` gates, before any cargo command in CI ([CrossDB Architecture](CrossDB-Architecture#the-build-gates)).

## ARCH 1: service catalog and fitness functions

### 1. Code map and flow

#### Where to start reading

| File | What it holds |
| -- | -- |
| `tools/arch-fitness/src/lib.rs` | `code` (the 13 finding codes, line 31), `Finding` (line 81) and `check` (line 115): discover, then run the checks, then sort and dedupe |
| `tools/arch-fitness/src/discover.rs` | `load` (line 81): walks `src/` and each Rust workspace; `csharp` (line 193) and `rust` (line 278) turn project files into `Project`s with their references |
| `tools/arch-fitness/src/checks.rs` | `run` (line 25) and one function per check: `pairing`, `names`, `references`, `declared_equals_actual` (line 212), `rule_1` (line 299), `cycles` (line 338), `tiers` (line 481) |
| `tools/arch-fitness/src/pages.rs` | `render` (line 41): the Context Map (`context_map`, line 74) and Services (`services`, line 171) pages |
| `tools/arch-fitness/src/cli.rs` | `run` (line 21): `check` and `pages`, exit codes, GitHub annotations (`report`, line 126) |
| `crates/arch-descriptor/src/lib.rs` | `parse` (line 53): bytes to `ServiceDescriptor` or the first error |
| `crates/arch-descriptor/src/schema.rs` | the closed key sets per place (lines 14-41) and `descriptor` (line 177), which walks the lexer's tree |
| `crates/decl-lex/src/tree.rs` | `parse` (line 98): lines to a tree of fields and list items, by indentation |
| `crates/arch-msbuild/src/lib.rs` | `references` (line 58): the `ProjectReference` items of one project file, or an error |
| `crates/arch-msbuild/src/xml.rs` | `parse` (line 46): the XML subset reader |

#### Flow 1: one `arch-fitness check --root ..`

1. `cli::run` parses the arguments and calls `arch_fitness::check(root)`.
2. `discover::load` walks `src/` once, skipping `bin`, `obj`, `target` and dot-folders (`walk`, line 148). Every `.csproj` goes to `csharp`; every `service.cxd` is kept for later. The set of walked files (`Known`, line 176) answers every "does this file exist?" question under `src/` without another system call.
3. For each Rust workspace in `RUST_WORKSPACES` (`arch`, `msg`, `orm`; line 26) that has a `Cargo.toml`, `rust` reads the root manifest. If `[workspace.metadata.arch]` is absent or exactly `deployable-layers = []`, and the workspace holds no descriptor, it stops there. Otherwise it loads the workspace with `crossdb_policy::workspace::load_alone` and turns each member in a deployable layer into a `Project`.
4. Each descriptor is parsed with `arch_descriptor::parse`. A parse error becomes a finding with the parser's own code (`syntax`, `unknown-key`, …).
5. `checks::run` runs the checks in order and returns the findings; `check` sorts and dedupes them.
6. `cli::report` prints each as `file:line:column: code: message` (and, with `--github`, an `::error` annotation) and the run exits 0 or 1.

#### Flow 2: one `.csproj`

`csharp` builds the list of files to read: the project file, then the nearest `Directory.Build.props` and the nearest `Directory.Build.targets` at or above the project's folder, up to the repository root (`nearest`, line 259). Each goes through `arch_msbuild::references`. Each `Include` is resolved against the **project's** folder, also when it came from a `Directory.Build` file, and must name an existing file; the target's folder is what the checks compare against descriptors.

#### Flow 3: one finding about a cycle

`cycles` builds a graph: each service points at the services it consumes from. `strongly_connected` (line 384) finds the groups of services that can all reach each other. A group of two or more, or one service that consumes itself, is a cycle. `cycle_path` (line 446) finds the shortest way round it by breadth-first search, so the message shows a real cycle, `billing (Billing) -> orders (Orders) -> billing (Billing)`, at the line of its first `from:`.

### 2. Designs and why

#### The descriptors are the catalog

- **Problem:** the catalog needs a home that C# and Rust projects can both write, and that the build can read without running the app.
- **Design:** one `service.cxd` per project, next to it, in a versioned format of our own (decisions 2 and 13). The files are the source of truth; the pages are generated from them, and a later ticket loads them into CrossDB tables (decision 6).
- **Alternatives rejected:** registration at app startup (the build could not check it); a C# type generated from the Rust one (two sources of truth).

#### Declared equals actual, both ways

- **Design:** for each project, the set of described projects it really references must equal its declared `libraries` (plus `services` for the host). An extra reference is `undeclared-reference` (or `rule-1` when a service references a service); a missing one is `not-referenced`. Both messages name both sides by name and context (`checks.rs:212`).
- **Why both ways:** a stale declaration is as wrong as a missing one; the context map would draw a dependency that does not exist.
- **What is not a reference:** a service consuming another service's API or events adds no project reference. Under rule 1 modules talk through contracts and events, so `consumes` is checked for cycles and tiers, not against project files.

#### Rule 1 on two levels

- **One table of what each kind may use** (ARCH 2): `may_use` in `arch/tools/arch-fitness/src/checks.rs`. A service uses the Kernel, Chassis libraries and contract packages; a contract package uses the Kernel and contract packages; a Chassis library uses the Kernel and Chassis libraries; the Kernel uses nothing; a host uses anything. Until ARCH 4 builds the Chassis, every `kind: library` counts as a Chassis library. The table replaced ARCH 1's per-name lists (Contracts, Infrastructure, Eventing) and applies to C# and Rust projects alike.
- The real references: `declared_equals_actual` flags a project reference the table forbids as `rule-1`, not `undeclared-reference`, so the message says which rule it breaks.
- The declarations: `rule_1` flags a `libraries` entry the table forbids.
- Cycles: `library_cycles` finds cycles among libraries, contract packages and the Kernel through `libraries`, with the same Tarjan components and shortest-cycle search as the services' `consumes` check.
- A contract package's `context` must name a `service` (`wrong-kind` otherwise), and the Services page lists each package under that service ("Contract packages it owns").

#### Read project files exactly, or not at all

- **Problem:** MSBuild is a full language: conditions, imports, properties, wildcards and item updates can all change a project's references. A reader that approximates them could pass a project that MSBuild builds differently.
- **Design:** `arch-msbuild` reads only what it can evaluate exactly: `ProjectReference` items with a literal `Include`, directly under `Project/ItemGroup`, in a project with no imports. Everything else that could change the result is an `unsupported` error, so `arch-fitness` reports a `project-file` finding instead of guessing (`arch-msbuild/src/lib.rs:58-180`).
- **What MSBuild does that the reader follows** (Microsoft Learn, [Customize your build by folder](https://learn.microsoft.com/en-us/visualstudio/msbuild/customize-by-directory)): MSBuild imports the first `Directory.Build.props` it finds going up from the project and stops scanning; `Directory.Build.props` is imported early (from `Microsoft.Common.props`) and `Directory.Build.targets` late (from `Microsoft.Common.targets`); setting `ImportDirectoryBuildProps` or `ImportDirectoryBuildTargets` to `false` turns the import off. The reader fails closed on those two properties. An item's `Include` "is a path that is interpreted relative to the project file's folder … even if the item is in an imported file" ([MSBuild items](https://learn.microsoft.com/en-us/visualstudio/msbuild/msbuild-items)).
- **The XML subset** (`xml.rs`): elements, attributes, comments, an optional BOM and XML declaration, and the five predefined entities (`&lt;`, `&gt;`, `&amp;`, `&apos;`, `&quot;`; [XML 1.0, section 4.6](https://www.w3.org/TR/xml/#sec-predefined-ent)). It refuses a document type declaration, processing instructions, CDATA and character references as unsupported, and nesting deeper than 64 elements.

#### Load only what is needed

- **Problem:** the first version loaded every Rust workspace and its `path-workspaces` siblings with `crossdb-policy`'s loader; on this machine that cost 32 ms of a 40.9 ms run, though no Rust package is deployable yet.
- **Design:** `rust` reads only the root manifest unless the workspace lists a deployable layer or holds a descriptor, and then loads it with `load_alone` (no siblings). Any other content in `[workspace.metadata.arch]` is still loaded and validated, so a typo fails closed (`discover.rs:309-322`). Under `src/`, existence checks are answered from the walk (`Known`). The run on this repository fell to 6.4 ms (see the proof's Performance section).

#### Tarjan's algorithm, iterative

- Tarjan's algorithm finds every strongly connected component in one depth-first pass, in time linear in nodes plus edges (R. E. Tarjan, "Depth-first search and linear graph algorithms", *SIAM Journal on Computing* 1(2), 1972, [doi:10.1137/0201010](https://doi.org/10.1137/0201010)).
- The textbook version is recursive. Here an explicit work stack of `(node, next edge)` pairs replaces the call stack, so a long chain of services cannot overflow the thread's stack; `deep_chains_do_not_overflow` runs a 100,000-node chain (`checks.rs`, tests module).
- Every map is a `BTreeMap`, so the components, the cycle shown and the finding order are the same on every run and every OS.

#### Generated pages, checked in CI

- `pages` writes `docs/wiki/Context-Map.md` and `docs/wiki/Services.md`; `pages --check` compares them, with CRLF read as LF, and fails with `stale-page`. CI runs it, so the wiki cannot drift from the descriptors.
- The map is a Mermaid flowchart. GitHub draws Mermaid in fenced `mermaid` blocks, wikis included ([Creating diagrams](https://docs.github.com/en/get-started/writing-on-github/working-with-advanced-formatting/creating-diagrams)). It uses only forms shown on the [Mermaid flowchart page](https://mermaid.js.org/syntax/flowchart.html): `A-->|text|B` for a solid arrow with text, `A-. text .->B` for a dotted one, and entity codes (`#quot;`, `#35;`) to escape characters in quoted node text (`pages.rs:67`). Link text is built only from the fixed pattern labels, so it never needs escaping.
- Node ids come from the service name (`svc_<name>`, with `_` written `_u` and `-` written `_h`), so adding a service never renames another's node.

### 3. Stack concepts

- **Bounded context and context map** (Eric Evans, *Domain-Driven Design*, 2003, Part IV): a bounded context is the boundary inside which one model's words have one meaning; a context map names how two contexts relate. The patterns in the format (Anticorruption Layer, Open Host Service, Conformist, Partnership, Published Language) are Evans's.
- **Fitness functions** (Ford, Parsons and Kua, *Building Evolutionary Architectures*, O'Reilly, 2017): automated checks that the architecture keeps the properties chosen for it. Every `arch-fitness` check is one.
- **`[workspace.metadata]`:** Cargo ignores this table; tools may use it ([The Cargo Book, Workspaces](https://doc.rust-lang.org/cargo/reference/workspaces.html#the-metadata-table)). `crossdb-policy` reads `[workspace.metadata.policy]`, `arch-fitness` `[workspace.metadata.arch]`.
- **GitHub annotations:** a line `::error file=<f>,line=<l>,col=<c>::<message>` printed by a step shows the error on the PR's diff ([Workflow commands](https://docs.github.com/en/actions/reference/workflow-commands-for-github-actions)). That page lists `col` as a parameter but does not document how to escape special characters. `cli.rs` escapes `%`, CR and LF in the message, and also `:` and `,` in property values (lines 148-156). That escaping is not documented on an official GitHub page, so it is marked not verified.

### 4. Change it yourself

#### A. Add a module under `src/`

1. Create the project and its `.csproj` as usual.
2. Add `service.cxd` next to it: `format: 1`, `kind: service`, `name`, `context`, `owner`, `tier`, and `libraries` listing exactly the projects it references.
3. Give it its own host in `src/Hosts/Crossdock.<Module>.Host` (`kind: host`, `services:` listing it, and a `ProjectReference` to it), and a unit in every `topology/*.cxt` (ARCH 9).
4. From `arch/`: `cargo run -p arch-fitness -- check --root ..`, then `cargo run -p arch-fitness -- pages --root ..`, and commit both pages.

#### B. Declare that one service consumes another

Add a `consumes` item to the downstream descriptor. For events: `from`, `mode: async`, `pattern`, `events`; the upstream must `publish` each `event`. For a call: `from`, `mode: sync`, `pattern`, `api`, `reason`, `deadline`, `policy`, and `fallback` or `no-fallback` (rule 10); the upstream must publish the `api`. Then regenerate the pages: the map gains an arrow and the table a row.

#### C. Add a check

Add a code to `code` and to `code::ALL` in `lib.rs`, a function in `checks.rs` called from `run`, a test in `tests/fitness.rs` that builds a small repository with `Scratch` and expects the code, and a line in the format page's "Checks after parsing".

#### D. Make a Rust package deployable

List its layer in the workspace's `[workspace.metadata.arch] deployable-layers` and add a `service.cxd` in its folder. `arch-fitness` then loads the workspace and compares the package's path dependencies (also `workspace = true` ones) with its descriptor.

### 5. Explain it

#### 2-minute version

Every project declares, in a small file next to it, which context it is, who owns it, how critical it is, what data it owns and which contracts it publishes and consumes. A Rust tool reads those files and the real project files and fails the build when they disagree, when a module references another module, when services depend on each other in a circle, or when a critical service calls a non-critical one synchronously. The same files generate the Context Map and Services wiki pages, and CI fails if those pages are stale.

#### 10-minute version

Add: the format is our own, versioned and specified on the wiki first, with golden files (rule 14) and a fuzz target. The tool reads `.csproj` files with a reader that refuses anything it cannot evaluate exactly, so it never guesses at MSBuild. It loads Cargo workspaces only when they hold something deployable. Cycles are found with Tarjan's algorithm, written iteratively, and shown as the shortest cycle. Every finding has a stable code and points at a file, line and column. It replaced the C# `ModuleBoundaryTests`, so `dotnet test` no longer checks rule 1; the ARCH CI job does, on Linux and Windows.

### 6. Q&A drill

1. **Q: Why does a `consumes` entry not need a project reference?** A: Rule 1: modules talk through contracts and events, never by referencing each other. `consumes` is checked for cycles and tiers instead.
2. **Q: What happens if someone adds `Condition` to an `ItemGroup` with a `ProjectReference`?** A: `arch-msbuild` returns `unsupported`, and `arch-fitness` reports `project-file` at that line. It never guesses which way the condition goes.
3. **Q: Why is Simulation the only tier-3 service, and what does the tier rule stop?** A: Stopping it delays no order, shipment, invoice or payment (decision 22). The rule stops a tier-1 service from failing because a tier-3 one is down.
4. **Q: Why iterative Tarjan?** A: Recursion depth equals the longest path; a long chain could overflow the stack. The work stack lives on the heap.
5. **Q: Why does `arch-fitness` not load `crossdb/`?** A: It only needs deployable packages, and `crossdb/` is not one of `arch`, `msg`, `orm`; `load_alone` skips `path-workspaces` siblings.

### 7. Glossary

| Term | Meaning |
| -- | -- |
| Descriptor | A `service.cxd` file: one project's declaration of what it is. |
| Catalog | All descriptors together, read into memory by `arch-fitness`. |
| Declared / actual | What a descriptor lists / what the project file really references. |
| Deployable layer | A Cargo layer whose packages need a descriptor (`[workspace.metadata.arch]`). |
| Fail closed | Refuse input that cannot be read exactly, instead of guessing. |
| Strongly connected component | A largest set of nodes that can all reach each other. |

### 8. Exercises (with answers)

1. **Add `<ProjectReference Include="..\Crossdock.Billing\Crossdock.Billing.csproj" />` to Orders. What does `check` print?** *Answer:* one `rule-1` finding at the new line, naming `orders (Orders)` and `billing (Billing)` (the demo's step 2).
2. **Delete `- infrastructure` from Pim's descriptor. What changes?** *Answer:* `undeclared-reference` at Pim's `.csproj` line that references Infrastructure (the demo's step 3).
3. **Give Simulation `tier: 1`. Does anything fail?** *Answer:* `check` passes; `pages --check` fails with `stale-page` until the pages are regenerated, because the Context Map moves Simulation to the Tier 1 group.

## ARCH 7a: the contract IDL and its generators

ARCH 7a (JAM-1031) adds a small language for contracts, `.cxi` files, and a tool that turns each file into a C# class library and a Rust crate. The format is specified on [ARCH Contract IDL Format](ARCH-Contract-IDL-Format); this chapter teaches the code.

### 1. Code map and flow

#### Where to start reading

| File | What to read first |
| -- | -- |
| `crates/arch-idl/src/lib.rs` | `code` (the 20 error codes, line 39), `parse` (line 100), `read_case` (line 133) and `read_contracts` (line 159) |
| `crates/arch-idl/src/lex.rs` | `lex` (line 64): bytes to tokens, with doc comments kept as tokens |
| `crates/arch-idl/src/parse.rs` | `Parser::file` and `Parser::decl`: one function per grammar rule; `KEYWORDS` (line 12) |
| `crates/arch-idl/src/ast.rs` | `File`, `Decl`, `Record`, `Field`, `Type`, `Base` and `Scalar`: the syntax tree, with a position on everything an error can point at |
| `crates/arch-idl/src/check.rs` | `check` (line 99), `Ctx::file` (line 148), `Ctx::ty` (line 579), and `Recursion` (line 725) for `recursive-type` |
| `crates/arch-idl/src/names.rs` | `pascal`, `camel`, `kebab`, `screaming`, and the Rust and C# keyword lists |
| `crates/arch-idl/src/canonical.rs` | `canonical` (line 12): the text the golden `.model` files freeze |
| `tools/arch-idlgen/src/lib.rs` | `package_outputs` (line 42): the six files of a package; `compare` (line 118) and `generated_files` (line 137): what `check` reports |
| `tools/arch-idlgen/src/cs.rs`, `rs.rs`, `project.rs` | one generator each: `cs::generate` (line 18), `rs::contract` (line 62) and `rs::lib` (line 26), `project::csproj`, `service_cxd` and `cargo_toml` |
| `tools/arch-idlgen/src/cli.rs` | `run` (line 23): `generate` and `check` |

#### Flow: one `arch-idlgen check --root ..`

1. `cli::run` reads the options and calls `arch_idl::read_contracts(<root>/contracts)`.
2. `read_contracts` lists `*.cxi` in name order. For each file, `parse` runs `decl_lex::check_source` (size, UTF-8, line endings; shared with `service.cxd`), then `lex::lex`, then `parse::parse`. A file not named after its package is `duplicate-name`.
3. `check::check` takes every file at once, because a `use` can name any package. For each file in order it runs `Ctx::file`, which collects every error it finds, plus `Recursion::check`. It returns the error with the smallest position in the first file that has one.
4. With a `Model`, `all_outputs` calls `package_outputs` for each package, and `compare` reads each target file (as LF) and lists what differs, is missing, or is stale.
5. `run` prints one line per finding (and a `::error` annotation with `--github`) and exits 1, or prints OK and exits 0.

#### Flow: one type name

`Item` in `6: price: Money?;` is a `Type { base: Base::Named(Ident "Money", []), optional: true }`. `check::resolve` looks it up in this order: the record's type parameters, the file's own declarations, then the names its `use` lines import. `Ctx::ty` checks the result (an unknown name, a service, the wrong number of type arguments, an optional type parameter). The generators call the same `resolve`, through `Model::resolve`, so they cannot disagree with the checker: C# writes `global::Crossdock.SampleBase.Contracts.Money?`, Rust `::core::option::Option<::contract_sample_base::Money>`.

### 2. Designs and why

#### Numbers, not names, identify fields

- **Problem:** two services built at different times must agree on a message. If fields were identified by name or position, renaming or reordering one would break the other.
- **Design:** every field, enum value and parameter has a number, `reserved` lists retired numbers, and the checker enforces both (`Ctx::numbers`). This is the Protocol Buffers rule ([Reserved fields](https://protobuf.dev/programming-guides/proto3/#reserved)). C# carries the number as `[ContractField(n)]`, Rust as the enum discriminant, and ARCH 7's codec will read them.
- **Rejected:** a version number per type (the user chose package semver only). Evolution then comes from numbers alone.

#### Every error is collected, the smallest position is reported

`Ctx` pushes each error into a list instead of returning at the first one, then `check` reports the smallest position. So the reported error does not depend on the order of the checks in the code, and the golden `.error` files stay stable when a check is added or moved.

#### What the IDL accepts, both languages can compile

A valid `.cxi` that generated broken code would be worse than a rejected one. So the checker refuses, up front, everything that cannot be generated: names that cannot be written (`reserved-name`), an optional type parameter that C# cannot express (`bad-generic`), an empty enum Rust rejects (`empty-enum`), and an optional result inside `Result<T, E>` (`bad-result`). Keywords that *can* be written are escaped instead (`r#type`, `@class`). The golden sample uses each escape, and the compile tests prove the output builds.

#### Full paths for everything not declared

Generated code writes `global::System.Guid` and `::std::vec::Vec`, never `Guid` or `Vec`. A contract may then declare a record called `Guid` or `Vec` without changing what the generated code means.

#### Generated files are committed, and checked

`dotnet build` must not need Rust, so the C# is committed, not generated at build time. `arch-idlgen check` in the ARCH job is what keeps it honest: a hand edit, a missing file or a stale package fails CI. Comparing as LF makes a Windows checkout with `core.autocrlf` pass.

#### rustfmt skips the generated Rust

`cargo fmt --check` would otherwise require the generator to reproduce rustfmt's exact line breaking. `lib.rs`, which rustfmt does format, is small and fixed; the types are in `contract.rs`, declared with `#[rustfmt::skip] mod contract;`. Verified locally with the pinned toolchain: `cargo fmt --check` reports nothing for a badly formatted module declared that way.

### 3. Stack concepts

- **Recursive descent:** one function per grammar rule, each consuming tokens and calling the functions of the rules inside it (`Parser::decl` calls `Parser::field`, which calls `Parser::ty`). It suits a small grammar with one token of lookahead, as this one is.
- **Positional records (C#):** `public sealed record Item(Guid Id, string Sku)` declares the properties, a constructor, value equality and `Deconstruct` in one line. `[property: ...]` puts an attribute on the generated property, not on the constructor parameter ([Records, positional syntax](https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/builtin-types/record#positional-syntax-for-property-definition)).
- **Verbatim identifiers (C#):** `@class` is the identifier `class` ([verbatim identifiers](https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/tokens/verbatim)). **Raw identifiers (Rust):** `r#type` is the identifier `type`, except `self`, `super`, `crate` and `Self` ([Raw identifiers](https://doc.rust-lang.org/reference/identifiers.html#raw-identifiers)).
- **Dyn compatibility (Rust):** a trait can be used as `dyn Trait` only if it has no associated constants, among other rules ([Dyn compatibility](https://doc.rust-lang.org/reference/items/traits.html#dyn-compatibility)). That is why cache hints are module-level constants, and `arch-idl-compile`'s test calls the generated trait through `Box<dyn ItemStore>`.
- **Tool attributes (Rust):** `#[rustfmt::skip]` is an attribute for a tool, which the compiler ignores ([Tool attributes](https://doc.rust-lang.org/reference/attributes.html#tool-attributes)).
- **`#[path]` (Rust):** `#[path = "..."] mod contract;` loads a module from any file. The compile-test crates use it to compile the golden `.rs` files in place ([The `path` attribute](https://doc.rust-lang.org/reference/items/modules.html#the-path-attribute)).

### 4. Change it yourself

#### A. Add a contract package

1. Write `contracts/<package>.cxi` with `@owner(team: "...")` and `package <package> 1.0.0;`.
2. If it is the first package, add `"contracts/*"` to `members` in `arch/Cargo.toml`.
3. From `arch/`: `cargo run -p arch-idlgen -- generate --root ..`, then add the new C# project to `Crossdock.slnx`.
4. Run `cargo run -p arch-fitness -- check --root ..` and `pages --root ..` (the new `service.cxd` is a library), and commit everything generated.

#### B. Add a scalar type

1. Add it to `Scalar` and `Scalar::ALL` (`ast.rs`), to `KEYWORDS` (`parse.rs`), and to `cs::scalar` and `rs::scalar`.
2. Specify it on the format page first (rule 14): it is a minor format revision.
3. Add it to a new golden file (never change `sample.cxi`, which is frozen) and run the golden tests with `ARCH_GOLDEN_WRITE=1`, then `crossdb-policy formats --root ../arch --write-digests`.
4. What can break: `crossdb-policy formats` fails if a committed golden file changed.

#### C. Add a check

Add the code to `code` and `code::ALL`, push the error from `Ctx` at the position it is about, add it to the format page's Errors section, and add a `bad-<case>.cxi` golden file. `version_1_golden_files_read_to_their_model_or_error` fails until every code is pinned by a file.

### 5. Explain it

#### 2-minute version

Services in Crossdock talk through contracts: the records, enums and calls one context offers another. Until now those were hand-written C#, and Rust services would have needed a second copy. ARCH 7a adds one source of truth, a small IDL like Protocol Buffers. A `.cxi` file declares a package, and `arch-idlgen` generates a C# library and a Rust crate from it. Every field has a stable number, so fields can be renamed safely. The checker rejects anything either language could not compile, and CI fails if the committed generated code drifts from the IDL.

#### 10-minute version

Start from the problem: contracts are the seams between bounded contexts, and ARCH 2 will split them into one package per context. With C# and Rust both in the system, a hand-written copy per language would drift. So the contract is written once: package, owner and semver; records with numbered fields; enums with numbered values; services with numbered parameters, a result and an optional error. The parser is a hand-written lexer plus recursive descent, with exact positions. The checker resolves names across packages and enforces numbering, generics, recursion (a record may contain itself only through a list or map, computed as a fixed point over generic records), cycles between packages, and the names each language reserves. The generators share the checker's name resolution, write full paths for everything they did not declare, and produce six files per package, including the `.csproj`, `service.cxd` and `Cargo.toml`, so nothing hand-kept can drift. Generated files are committed so the .NET build needs no Rust, and `arch-idlgen check` in CI fails on any drift. Rule 14 freezes the format: 48 golden `.cxi` files (6 valid, 42 invalid) pin a model or an error each, every one of the 20 error codes is pinned, and two compile tests build and use the generated sample in both languages.

### 6. Q&A drill

1. **Q: Why numbers on fields?** A: The number identifies the field on the wire, so a rename changes nothing for a peer. A removed number goes in `reserved`, and the checker refuses to reuse it.
2. **Q: What stops a valid `.cxi` from generating code that does not compile?** A: The checker refuses names, generics, empty enums and results that cannot be generated, and two compile tests build the golden sample, which uses every construct and every escape.
3. **Q: Why is the generated C# committed?** A: So `dotnet build` and the .NET CI job need no Rust. `arch-idlgen check` in the ARCH job fails if a committed file differs from a fresh run.
4. **Q: How does `recursive-type` handle generics?** A: `Recursion` first computes, as a fixed point, which type parameters each generic record contains directly. `Box<A>` then contains `A` directly only if `Box`'s parameter is used directly, not through a list.
5. **Q: Why is `T?` refused for a type parameter?** A: For an unconstrained `T`, C#'s `T?` cannot hold null when `T` is a value type. The caller writes `Box<int32?>` instead, which both languages express exactly.
6. **Q: Why HashMap in Rust?** A: The user chose it. Iteration order is unspecified in both languages, so code that needs a repeatable order sorts the keys.

### 7. Glossary

- **IDL:** interface definition language, a language for declaring types and calls independent of any programming language.
- **Package:** one `.cxi` file; one C# library and one Rust crate.
- **Field number:** a field's stable identity, from 1 to 65,535.
- **Reserved number:** a retired number that may never be used again in that record or enum.
- **Canonical model:** the one-fact-per-line text of a checked package, frozen by the golden `.model` files.
- **Golden file:** a committed input with its expected output, which every later version of the code must reproduce (rule 14).
- **Stale file:** a generated file whose package no longer exists in `contracts/`.

### 8. Exercises

1. In `arch/crates/arch-idl/golden/idl/v1/sample.cxi`, find field 7 of `Item`. What does the generated Rust call it, and why? *Answer:* `r#type`, because `type` is a Rust keyword (`sample.rs`).
2. Copy `sample.cxi` and `sample_base.cxi` to a new folder, change `9: ratings` to `8: ratings`, and run `cargo run -p arch-idlgen -- check --contracts <folder> --out <empty folder>`. *Answer:* `sample.cxi:43:3: duplicate-number: number 8 is already used`.
3. In the same copy, add `1: value: T?;` to a new `record Box<T>`. Which code, and why? *Answer:* `bad-generic`: a type parameter cannot be optional.
4. Run `cargo run -p arch-idlgen -- generate --contracts <folder> --out <out>`, then add a line to `<out>/arch/contracts/sample/src/contract.rs` and run `check` with the same options. *Answer:* exit 1, `differs from a fresh run`.

## ARCH 59: the process runner

ARCH 59 (JAM-727) starts Crossdock's programs without a container runtime: `arch-artifact` packs and signs a program, and `arch-run` starts it on a Linux machine in its own namespaces and cgroup, with a system call allow-list, and supervises it. This is an MVP ticket under rule 22, so this chapter is short. The fuzz targets of the four new formats wait for JAM-1010; the benchmarks wait for the final phase (rule 20).

### 1. Code map and flow

Start with `crates/arch-artifact/src/signed.rs`: `open` (`:105`) is the trust boundary. It checks the size, then the 104-byte signature block, then that the signer is a trusted key, then the Ed25519 signature over the SHA-512 of the manifest bytes, and only then parses one manifest field (`Manifest::decode`, `manifest.rs:502`).

One `arch-run start`, through `serve` (`tools/arch-run/src/serve.rs`):

1. The daemon's loop (`Daemon::serve`, `serve.rs:709`) reads a frame of the run API (`api::decode`, `api.rs:431`) and `Daemon::start` (`:1015`) takes a slot: a uid range and an address (`slots.rs`). A worker thread (`worker`, `:405`) runs the slow part.
2. `start::open_artifact` (`start.rs:170`) opens `artifacts/<unit>/<release>.cxa` from the source store, checks it, and copies any missing file into the node's store by its SHA-512 (`Store::fill_from`, `crates/arch-artifact/src/store.rs:146`).
3. `start::start` (`start.rs:234`) compiles the seccomp filter (`seccomp::compile`, `seccomp.rs:157`), builds the root from hard links to the store (`root::build`, `root.rs:31`), creates the cgroup (`Tree::create`, `cgroup.rs:99`), opens the run log, and hands everything to `spawn::launch`.
4. `spawn::launch` (`spawn.rs:170`) starts `arch-run init` with `clone3` in six new namespaces (`spawn_gated`, `crossdb/crates/crossdb-sys/src/isolation.rs:293`). While init waits at a gate, the runner writes its uid and gid maps, puts it in the cgroup, sets its `oom_score_adj`, opens the gate, builds the veth pair over rtnetlink (`rtnl.rs`), and writes the handoff (`handoff.rs`).
5. `init::main` (`init.rs:56`) is PID 1 inside. `setup` (`:132`) mounts `/tmp`, a minimal `/dev`, `/proc`, the volumes and the secrets tmpfs, makes the root read-only and `pivot_root`s into it. `entry_child` (`:316`) drops the capability bounding set, becomes uid and gid 1000, sets `no_new_privs`, installs the seccomp filter and execs the entry. `supervise` (`:397`) writes each line of its output to the run log and, when it exits, the exit.
6. The runner watches init's pidfd. When it is readable, `Daemon::run_ended` (`serve.rs:1365`) reaps init, takes the exit from the run log, reports an OOM kill from `memory.events`, and deletes the root and the host link, named `cx<slot>` (`slots::host_interface`, `slots.rs:18`).

At start, `Daemon::open` (`serve.rs:549`) takes over the instances' cgroup (`Tree::adopt_at`, `cgroup.rs:52`), and `Daemon::reattach` (`:637`) reads every state file (`state.rs`) and reattaches to each instance still running: its pidfd, and its init in its own cgroup.

### 2. Designs and why

- **No container runtime.** The isolation is the kernel's own: namespaces, cgroup v2, seccomp, a read-only root. There is no image format, daemon or shim to trust or patch; the runner is one static binary.
- **Sign, then parse.** `signed::open` refuses an artifact before reading any manifest field, so a tampered or untrusted file never reaches the parser. The files themselves are named by their SHA-512, and the store checks each hash as it copies (`Store::ingest`).
- **An init per instance.** The runner's own `arch-run init` is PID 1 of each instance. It reaps orphans, forwards signals, keeps logging, and protects itself from the OOM killer (`oom_score_adj` -1000, decision 82) so an OOM kill is always reported. The entry goes back to 0.
- **Instances outlive the runner, in their own unit** (decisions 70 and 134 to 136). With `Delegate=yes`, systemd gives the unit's cgroup to its processes. The instances live in `arch-run-instances.service`, which holds only `arch-run hold`. The runner's unit stays plain, so systemd can restart a runner that stopped or crashed: the kernel refuses processes in a cgroup that has controllers enabled for its children, so a runner could not be started again in a cgroup that held the instances'. The state files and the pidfds let it reattach.
- **Allow-lists recorded, not guessed.** `arch-run record` runs a program under a seccomp listener and writes the system calls it made; the per-profile lists in `seccomp/` were made that way on x86_64 and aarch64 (decisions 119, 120 and 126).

### 3. Stack concepts

- **Namespaces** give a process its own view of users, processes, mounts, host name, IPC and network ([`namespaces(7)`](https://man7.org/linux/man-pages/man7/namespaces.7.html)). `clone3` creates them with the child ([`clone(2)`](https://man7.org/linux/man-pages/man2/clone.2.html)); `CLONE_PIDFD` returns a file descriptor for the child, so the runner never signals a reused PID.
- **User namespaces** map uid 0 inside to an unprivileged uid range outside ([`user_namespaces(7)`](https://man7.org/linux/man-pages/man7/user_namespaces.7.html)), so root in an instance is nobody on the host.
- **cgroup v2** limits and counts a group of processes through files: `memory.max`, `pids.max`, `cpu.max`, `io.weight`, `cgroup.kill` ([kernel documentation](https://docs.kernel.org/admin-guide/cgroup-v2.html)). Delegation and `DelegateSubgroup=` are in [`systemd.resource-control(5)`](https://www.freedesktop.org/software/systemd/man/latest/systemd.resource-control.html).
- **seccomp** filters system calls with a small BPF program the kernel runs on each call ([kernel documentation](https://docs.kernel.org/userspace-api/seccomp_filter.html)). `no_new_privs` is required first.
- **`pivot_root`** swaps the mount namespace's root, and detaching the old one leaves only the new ([`pivot_root(2)`](https://man7.org/linux/man-pages/man2/pivot_root.2.html)).
- **Ed25519** is the signature scheme of [RFC 8032](https://www.rfc-editor.org/rfc/rfc8032); `crossdb-crypto` implements it, checked against RFC 8032's vectors and Wycheproof.

### 4. Change it yourself

- **Change an instance limit:** the manifest's `Resources` (`crates/arch-artifact/src/manifest.rs:35`) is written to cgroup files by `cgroup::settings` (`cgroup.rs:119`). A new limit is a new manifest field, so a new artifact format version (rule 14).
- **Allow a system call for one program:** declare it in the program's `service.cxd`, as a `syscalls` item under `run` with a `reason` ([ARCH Service Descriptor Format](ARCH-Service-Descriptor-Format)); the manifest carries it and `start::enforcing_filter` (`start.rs:148`) adds it.
- **Allow one for a whole profile:** re-record with `arch-run record` on both architectures and update `seccomp/<profile>.<arch>.list`, as the wiki Setup-and-Run page describes.
- **Add a run API request:** specify it on ARCH-Run-API-Format first, add it to `Request` (`api.rs:54`), its encoding and decoding, a golden file, and a `Daemon::request` arm (`serve.rs:960`).

### 5. Explain it

**2 minutes:** "Each of our programs ships as one signed file listing its files by hash. On a server, our runner checks the signature, links the files into a fresh read-only root, and starts the program as PID 1's child in its own Linux namespaces, so it sees only itself, with cgroup limits on memory, CPU, I/O and processes, and a list of the system calls it may make. Its output goes to a run log. If the runner restarts, the programs keep running and it reattaches."

**10 minutes:** walk through one start (steps 1 to 6 above), then why init is our own (signals, orphans, logging, the OOM report), then why the instances live in their own systemd unit.

### 6. Q&A drill

- *What stops a tampered artifact?* `signed::open` checks the signature before parsing, and every file's SHA-512 is checked as it enters the store. `an_artifact_with_a_bad_signature_is_refused` in `tests/serve.rs` proves the refusal through the API.
- *Can an instance see another instance?* No: `the_entry_sees_only_its_own_user_host_name_processes_and_interfaces` in `tests/isolation.rs`, and the demo's scene 7.
- *What happens on an OOM kill?* The cgroup's `memory.oom.group` kills the whole instance but init, which is protected; init logs the exit and the runner reports `oom-killed` (`an_oom_kill_is_reported`).
- *What if the runner crashes?* The instances run on in their own unit; systemd restarts the runner and it reattaches (`a_restarted_runner_reattaches_to_its_instances`).

### 7. Glossary

- **Artifact (`.cxa`):** a signed manifest that names a program's files by SHA-512, its entry, its limits and its system call profile.
- **Store:** a directory of read-only files named by their SHA-512; roots are hard links into it.
- **Instance:** one program started from an artifact, with its id, slot, cgroup, state file and run logs.
- **Slot:** an instance's uid range and address, from `--first-uid` and `--instance-subnet`.
- **Run log (`.cxl`):** one start's output lines and its exit.
- **Handoff:** what the runner tells an instance's init on a pipe: root, volumes, secrets, entry, network and filter.

### 8. Exercises (with answers)

1. Run `cargo test -p arch-artifact --test format sealed_artifacts_open_only_for_trusted_keys_and_intact_bytes`. *It flips bytes of a sealed artifact and checks every flip is refused.*
2. In `cgroup::settings` (`cgroup.rs:119`), change `memory.swap.max` from `0` to `max`, then run `cargo test -p arch-run --lib cgroup`. *`settings_follow_the_manifest_and_decisions_60_and_61` fails: decision 60 makes `memory.max` a hard limit on RAM.*
3. In `seccomp::compile` (`seccomp.rs:157`), add `numbers.remove(0);` after `numbers.sort_unstable();`, then run `cargo test -p arch-run --lib seccomp`. *`allowed_calls_pass_and_everything_else_is_eperm` fails: `read`, the lowest number on its list, now returns EPERM.*

## ARCH 4: the service chassis

ARCH 4 (JAM-671) is an MVP ticket (CLAUDE.md rule 22), so this chapter is short: a code map, the main designs and how to change them. The wire format is on [ARCH Chassis HTTP Format](ARCH-Chassis-HTTP-Format); the problem codes are on [Problem Types](Problem-Types).

### Code map and flow

Start at `crates/arch-chassis/src/lib.rs`. A service is a type that implements `ServiceModule` (`lib.rs:97`): its descriptor, the stores it uses and `configure`, which registers routes (`Setup::route`, `lib.rs:212`), readiness checks (`lib.rs:258`) and metrics.

One request, from the socket to the handler:

1. `arch_chassis::run` (`lib.rs:698`) starts a one-core crossdb-rt runtime and the stop-signal watcher (`crossdb/crates/crossdb-sys/src/stop.rs:20`), then calls `start` (`lib.rs:472`).
2. `start` runs `check_descriptor` (`lib.rs:306`): the descriptor parses, is a `service`, its `stores:` equal `ServiceModule::stores`, and the listen address is its single `tcp` port or `CROSSDOCK_LISTEN`. Then `configure` runs, and any registration error refuses the start with every message at once.
3. `arch_http::server::serve` (`crates/arch-http/src/server.rs:36`) accepts connections. Each one is sniffed (`server.rs:22`): the HTTP/2 connection preface goes to `h2::server::serve` (`h2/server.rs:808`), anything else to `h1::serve` (`h1.rs:683`).
4. HTTP/1.1 parses the head (`h1.rs:94`) and the framing (`h1.rs:252`); HTTP/2 decodes frames in `Ctx::on_frame` (`h2/server.rs:424`) and header blocks with the HPACK `Decoder` (`hpack/mod.rs:120`). Both build the same `Request`.
5. The chassis handler counts the request and calls `dispatch` (`lib.rs:575`): the chassis endpoints first, then the routes, then HEAD answered by GET, 404 or 405 with `Allow`. A route's future runs inside `CatchPanic` (`lib.rs:663`), so a panic becomes 500 `chassis-internal`.
6. The `Response` goes back the same way. Errors the protocol layer detects before routing are rendered by the chassis as problem details too.

### Designs and why

- **One port, sniffed.** HTTP/2 "prior knowledge" (RFC 9113 §3.3) starts with a fixed 24-byte preface, so the first bytes tell the two protocols apart and one `run: ports` entry is enough (decision 5).
- **Single-threaded per connection.** Everything a connection touches is `Rc` and `RefCell` on one core, so no locks. Spreading connections over cores needs `SO_REUSEPORT` or a hand-off, which is performance work (JAM-1068).
- **Streamed bodies with a capacity-1 channel.** A handler reads `Body::chunk()` as content arrives and a response can be produced piece by piece; back-pressure is the channel and, on HTTP/2, the flow-control windows (decision 18).
- **Problem types are data.** Each module has a `ProblemTable`; `arch-fitness pages` generates the Problem Types page from them, so the `type` URI of every problem points to a real anchor (decision 14).
- **The descriptor is checked by the code it describes.** The stores the code names must equal the descriptor's, so the catalog cannot drift from the binary (decision 15).
- **One clock.** `RuntimeClock` is the runtime's monotonic time plus a start time, so under the simulator a day passes in milliseconds and `Date` follows (decision 13).

### Change it yourself

- **Add a route:** in your module's `configure`, call `setup.route("PUT", "/items/{id}", |mut ctx| async move { ... })`. Return a `Response`, a `Json` or a `Result<_, E>` where `E: Problem`. Run `cargo test -p arch-chassis`.
- **Add a problem type:** add a `ProblemType` to your module's table with a code that starts with the module name, register the table in `tools/arch-fitness/src/pages.rs`, then run `cargo run -p arch-fitness -- pages --root ..` and commit the page.
- **Change a limit:** the defaults are `arch_http::Limits::default()` (`crates/arch-http/src/lib.rs`). Change them there and on the wiki format page together; `crates/arch-http/tests/server.rs` covers each limit.

### Exercises (with answers)

1. Run `target/debug/arch-chassis-demo serve`, then `target/debug/arch-chassis-demo request DELETE /items/1`. *405 with `Allow: GET, HEAD`, from `not_allowed` in `lib.rs`.*
2. In `crates/arch-chassis/tests/data/catalog.cxd`, rename the store `catalog` to `catalogue`, then run `cargo test -p arch-chassis --test chassis`. *Every test that starts the service fails with both store messages: the code's store is undeclared and the descriptor's is unused.*

## ARCH 5: the golden-path service template and the rule test kit

ARCH 5 (JAM-672) is an MVP ticket (CLAUDE.md rule 22), so this chapter is short: a code map, the main designs and how to change them. How to run the tools is on [Setup and Run](Setup-and-Run#arch). The new format is on [ARCH Problem Catalog Format](ARCH-Problem-Catalog-Format), and the two deployment modes rule 9 names are on [Deployment Modes](Deployment-Modes).

### Code map and flow

Three crates and one change to `arch-fitness`:

- `tools/arch-scaffold`: the template and the two commands. Start at `src/lib.rs`.
  - The template is the list `TEMPLATE` (`lib.rs:48`): ten files under `template/service/`, embedded with `include_str!`, each with the path it is written to.
  - `render` (`lib.rs:211`) fills the `%%key%%` placeholders from `Params` (`lib.rs:63`) and formats each `.rs` file with `rustfmt` (`lib.rs:226`).
  - `new` (`lib.rs:372`) does one scaffold, in this order:
    1. it checks the name (`check_name`, `lib.rs:86`) and that nothing it would write exists (`taken`, `lib.rs:297`);
    2. it saves the seven shared files it edits (`EDITED`, `lib.rs:268`);
    3. it writes the files and joins the workspace, the solution and the contract tests (`join_*`, `lib.rs:530`–`578`);
    4. it runs `arch-idlgen` generate and snapshot in process, then `cargo update --workspace --offline`, then `arch-fitness pages`, then `dotnet test` for the C# surface snapshot.

    On any error it deletes what it created and restores what it edited.
  - `drift` (`lib.rs:728`) reads the parameters back from the service's `service.cxd` (`params_of`, `lib.rs:695`), renders the current template with them, and compares file by file. The comparison uses `src/diff.rs`, Myers' O(ND) shortest edit script (E. W. Myers, "An O(ND) Difference Algorithm and Its Variations", *Algorithmica* 1, 1986) printed as unified hunks with 3 lines of context.
- `testing/arch-rulekit`: the rule test kit. `schemas` (`lib.rs:43`) finds one `<store>.cxs` per relational store in the service's descriptor. Four checks run on those files:
  - `check_normalization` (`lib.rs:98`) runs the ORM's compiler, `orm-compile`, for rules 5 and 6.
  - `check_no_database_code` (`lib.rs:126`) runs the ORM's query checker, `orm-query`, which binds every CHECK, query and policy text with CrossDB's binder. It runs on a thread with a 16 MiB stack, because CrossDB's parser needs a deep stack.
  - `check_query_plans` (`lib.rs:159`) plans each declared query and path under `SCAN POLICY FORBID` (`orm-plan-paths`).
  - `check_boundary` (`lib.rs:190`) runs `arch-fitness` on the whole repository and keeps the findings under the service's folder.

  The panicking wrappers (`lib.rs:218`–`234`) are what a service's `tests/rules.rs` calls.
- `crates/arch-problems`: the problem catalog format. `parse` (`lib.rs:81`) reads a `problems.cxp` with `decl-lex`, `generate` (`lib.rs:359`) writes one `ProblemType` constant per code plus a `PROBLEMS` table, and `build` (`lib.rs:387`) is what a service's `build.rs` calls. The output goes to `OUT_DIR/problems.rs`, which the service `include!`s.
- `tools/arch-fitness`:
  - `discover.rs:201` parses every catalog, and `checks.rs:84` checks them.
  - `pages.rs:58` adds them to the Problem Types page.
  - `discover.rs:164` maps a path dependency on `arch/contracts/<package>` to the descriptor package `<package>-contracts`, so a Rust service's contract crate counts as its contract package under rule 1.

### Designs and why

- **The parameters live in the descriptor.** `drift` needs nothing besides the service itself: the name, context, owner, tier and port are read from `service.cxd`, and each generated file's first line names the template version it came from (decision 7). So there is no separate state file to keep in step.
- **Generated, then owned.** A scaffolded service is ordinary code that its owners edit freely. Drift reports the differences; it never rewrites a file.
- **All or nothing.** The scaffolder edits seven shared files (the workspace, the lock file, the solution, the contract tests' project and three wiki pages). A failure halfway would leave the repository broken, so every edit is undone on error. The test `a_failure_part_way_undoes_every_change` checks this.
- **One contract, two languages.** The scaffolder writes `contracts/<name>.cxi` and runs `arch-idlgen`, so the service gets a Rust contract crate and a C# contract package from one source (decision 4). C# modules reach the service only through that package (rule 1).
- **The kit checks the real files.** The rule tests run the same compiler, checker and planner that the ORM and CrossDB use. A schema that passes the kit passes those tools (decision 5).
- **Problem types are a format, not code.** `problems.cxp` is declarative and versioned (`problem-catalog/1`, rule 14). `build.rs` generates the constants from it, and `arch-fitness` lists every catalog on the Problem Types page, so the `type` URI of a service's problem resolves to a real anchor (decisions 14 to 16).
- **CI proves the golden path on every run.** Nothing generated is committed. The ARCH job scaffolds `foo` on a clean worktree and runs every ARCH check on it, including the whole workspace's tests, so a change that breaks the template, or that breaks a test once a service exists, fails CI (decision 9).

### Change it yourself

- **Change the template:**
  1. Edit a file in `tools/arch-scaffold/template/service/` and bump `VERSION` in `src/lib.rs`.
  2. Run `ARCH_SNAPSHOT_WRITE=1 cargo test -p arch-scaffold` and review the diff under `snapshots/foo/`.
  3. Run `cargo test -p arch-scaffold-demo`.
  4. Existing services see the change through `arch-scaffold drift`.
- **Add a template file:** add it under `template/service/` and append a `TemplateFile` to `TEMPLATE`, giving its output path. Then rewrite the snapshot. The test `the_rendered_template_matches_its_snapshot` fails until you do.
- **Add a rule to the kit:**
  1. Add a `check_<rule>` function returning `Result<usize, String>`, plus its panicking wrapper, in `testing/arch-rulekit/src/lib.rs`.
  2. Add a test in `tests/kit.rs` with one passing case and one break.
  3. Call the wrapper from `template/service/tests/rules.rs.tmpl`, then bump the template version.

  DB 56 (rule 7), OBS 3 (rule 8) and ARCH 10 (mode equivalence) have notes on Linear to do this.
- **Add a problem type to a service:** add a `type` block to its `problems.cxp` with a code that starts with the module name. `cargo build` regenerates the constant. Then run `cargo run -p arch-fitness -- pages --root ..` and commit the page.

### Exercises (with answers)

1. Run `cargo run -q -p arch-scaffold -- new Foo --root ..`. *Exit code 2: the name must start with a lowercase letter and hold only lowercase letters and digits. `check_name` refuses it before anything is written.*
2. Run `cargo run -q -p arch-scaffold-demo -- --scene 3`, then open `<temp>/arch-scaffold-demo/repo/arch/services/foo/foo.cxs` and add `fd name -> id` to table `items`. Run `CARGO_TARGET_DIR=../../target cargo test -p foo --test rules` there. *The normalization, no-database-code and query-plan tests fail. `fd name -> id` makes `name` determine every column, but `name` is not declared as a key, so the compiler reports `foo.cxs:13:3: error[undeclared-key] (rule 5)` and says to declare it with `unique`. The other two checks cannot run on a file rule 5 refuses, and they say so.*
3. In the same copy, delete `services/foo/tests/contract.rs` and run `cargo run -q -p arch-scaffold -- drift foo --root ..`. *Exit code 1, with `missing  arch/services/foo/tests/contract.rs` and `1 of 10 template files differ; 0 extra files.`*

## ARCH 7: the internal RPC protocol and its codecs

ARCH 7 (JAM-674) is an MVP ticket (CLAUDE.md rule 22), so this chapter is short: a code map, the main designs and how to change them. The formats are on [ARCH RPC Format](ARCH-RPC-Format) (the wire) and [ARCH Contract IDL Format](ARCH-Contract-IDL-Format) (streams, the generated wire packages and the C# wire API). How to run the demo is on [Setup and Run](Setup-and-Run#arch).

### Code map and flow

Two Rust crates, one C# library, and two generators in `arch-idlgen`:

- `arch/crates/arch-wire`: the message layer. Start at `src/lib.rs`, which lists the modules.
  - `cxw.rs`: the cxw primitives, `Writer` (`cxw.rs:70`) and `Reader` (`cxw.rs:131`). They use Protocol Buffers' wire types, with shortest-form varints only.
  - `codec.rs`: the codec values each IDL type maps to. `Codec<T>` (`codec.rs:25`) handles one value, `Field<T>` (`codec.rs:43`) one record field, and `RecordCodec<T>` (`codec.rs:61`) a whole record. `encode`, `decode`, `encode_json` and `decode_json` (`codec.rs:94`–`124`) are the entry points.
  - `frame.rs`: gRPC's 5-byte message prefix, `Deframer` (`frame.rs:109`), `Status` and `grpc-timeout` (`parse_timeout`, `frame.rs:192`).
  - `call.rs`: what generated code calls. `CallContext` (`call.rs:115`) carries the deadline, cancellation and metadata. The `Channel` trait (`call.rs:180`) is the client side and the `Service` trait the server side. `check_command_key` (`call.rs:493`) refuses an `@command` call whose key is missing or differs.
  - `error.rs`: the stable reader error codes (`Code`, `error.rs:7`), which C# reports with the same names.
- `arch/crates/arch-rpc`: the transport on `arch-http`'s HTTP/2.
  - `RpcServer::handle` (`server.rs:87`) checks the method, version and content type, finds the method by path, then runs `binary` (`server.rs:467`) or `json` (`server.rs:517`). `guarded` (`server.rs:258`) races the handler against the deadline and the client's reset, and turns a panic into `INTERNAL`.
  - `RpcChannel` (`client.rs:26`) is a `Channel` over one HTTP/2 connection. `start` (`client.rs:131`) sends the headers, and the call reads the status from the trailers.
  - The chassis mounts a server with `Setup::rpc` (`arch/crates/arch-chassis/src/lib.rs:262`).
- `src/Crossdock.Rpc`: the same protocol in C#, on ASP.NET Core and `HttpClient`.
  - `Cxw.cs`, `Codec.cs`, `Json.cs`, `Scalars.cs` and `WireText.cs` mirror `arch-wire`'s codec.
  - `RpcEndpoints.Map<TService>` (`RpcEndpoints.cs:49`) mounts one generated dispatch on Kestrel. Calls go through `HandleAsync` (`RpcEndpoints.cs:69`), then `BinaryAsync` (`RpcEndpoints.cs:189`) or `JsonAsync` (`RpcEndpoints.cs:380`).
  - `RpcChannel` (`RpcChannel.cs:25`) is the client. `RpcScope.Begin` (`RpcScope.cs:66`) sets the deadline and metadata for the calls made inside it.
- `arch/tools/arch-idlgen`: `wire_rs.rs` writes `arch/contracts/<package>-wire/src/wire.rs`, and `wire_cs.rs` writes `src/Crossdock.<Ctx>.Contracts.Wire/<Ctx>.Wire.g.cs`. Each output holds one codec per record and enum, a client per service and a dispatch per service. `wire_outputs` (`lib.rs:79`) lists them.

One unary call, from the C# client to a Rust service:

1. The generated C# client encodes the parameters as a record (`WireCodec.Encode`, `Codec.cs:124`) and opens a call on `RpcChannel`. The channel sends `POST /pim.ItemCatalog/get_by_sku` with `content-type: application/grpc+cxw`, plus `grpc-timeout` when a deadline is set.
2. `RpcServer::handle` finds the generated dispatch by path, and `binary` reads one length-prefixed message.
3. The dispatch decodes the parameters and calls the service's handler inside `guarded`.
4. The reply record is written as one message, then `grpc-status: 0` in the trailers.
5. The C# client reads the message, checks the status and decodes the reply.

### Designs and why

- **gRPC's wire protocol, our own message encoding.** The transport is gRPC's HTTP/2 protocol ([PROTOCOL-HTTP2.md](https://github.com/grpc/grpc/blob/master/doc/PROTOCOL-HTTP2.md)), so the framing, status codes, trailers and deadlines follow a published spec instead of a new one. The messages are cxw, Protocol Buffers' wire format keyed by the IDL's field numbers. Protocol Buffers has no decimal, date, time or UUID types, so cxw adds its own encodings for them (decisions in the proof).
- **One spec, two implementations, one set of golden files.** Rust and C# are written separately from the same page, and both read and write every file in `arch/crates/arch-wire/golden/rpc/v1/`. The cross-language tests then run each side's client against the other side's server. The C# golden run found two bugs: optional list items were refused as null, and NaN read from JSON had the wrong sign bit.
- **Codecs are values, not reflection.** The generated code builds each record codec from small codec objects (`Req`, `Opt`, `List`, ...), so nothing is looked up at run time and one codec serves both cxw and JSON.
- **Deadlines and cancellation travel with the call.** The client sends `grpc-timeout` and resets the stream on cancel. The server races the handler against both, so a handler that never returns still ends the call with `DEADLINE_EXCEEDED` or `CANCELLED`.
- **JSON debug mode on the same paths.** `application/json` on the same path gives a person a curl-friendly unary call. Errors come back as problem details, the same as the chassis's HTTP routes.

### Change it yourself

- **Add a method to a service:** add it to `contracts/<package>.cxi`, bump the package's minor version, then from `arch/` run `cargo run -p arch-idlgen -- generate --root ..` and `snapshot --root ..`. Both the Rust trait and the C# interface gain the method, so every implementation fails to compile until it has one. Run `cargo test --workspace` and `dotnet test`.
- **Add an IDL type:** add its codec to `arch-wire/src/codec.rs` and `src/Crossdock.Rpc/Codec.cs`, map it in `wire_rs.rs` and `wire_cs.rs`, and add golden cases (`ARCH_GOLDEN_WRITE=1`, then `crossdb-policy formats --root ../arch --write-digests`). A new encoding is a new format version (rule 14).
- **Add a metadata header:** parse it in `arch-wire/src/meta.rs` and `src/Crossdock.Rpc/Metadata.cs`, send it in both `RpcChannel`s, and describe it on [ARCH RPC Format](ARCH-RPC-Format) first.

### Exercises (with answers)

1. Run `target/debug/arch-rpc-demo serve` from `arch/`, then `curl -s -H 'content-type: application/json' -d '{"sku":"NOPE"}' http://127.0.0.1:8080/pim.ItemCatalog/get_by_sku`. *`422 Unprocessable Content` with `application/problem+json`, code `rpc-contract-error` and `"error":{"code":"item_not_found",...}`: the handler returned the method's IDL error (`! Error<CatalogErrorCode>`), and the JSON debug mode renders it as problem details. With `"WIDGET-12"` the answer is 200 and the item as JSON.*
2. In `src/Crossdock.Rpc/Scalars.cs`, set `ScalarRules.F64NaN` to `double.NaN` and run `dotnet test tests/Crossdock.Rpc.Tests --filter GoldenTests`. *The `floats-special` JSON case fails: .NET's `double.NaN` has the sign bit set (`0xFFF8000000000000`), but the format's quiet NaN is `0x7FF8000000000000`.*
3. Run `target/debug/arch-rpc-demo --scene 5`. *A call with a 200 ms deadline to a handler that never returns ends with `4 DEADLINE_EXCEEDED`, and one cancelled after 100 ms ends with `1 CANCELLED`. The server drops both handlers with their cancellation signal fired, and the same connection still answers `ping()`.*

## ARCH 8: location-transparent generated clients

ARCH 8 (JAM-675) is an MVP ticket (CLAUDE.md rule 22), so this chapter is short. The formats are on [ARCH RPC Format](ARCH-RPC-Format) (the new header fields and the minimum budget), [ARCH RPC FFI Format](ARCH-RPC-FFI-Format) (`rpc-ffi/1`, the native-library path) and [ARCH Contract IDL Format](ARCH-Contract-IDL-Format) (`@batch`, the generated `Local` adapters and bindings, and the chatty-interface checks). How to run the demo is on [Setup and Run](Setup-and-Run#arch).

### Code map and flow

- **The binding table.** C#: `RpcBindings` (`src/Crossdock.Rpc/RpcBindings.cs:36`) maps a service name to `Local`, `Remote(address)` or `Native(library)` (`RpcBindings.cs:53`–`60`). Rust: `Bindings` (`arch/crates/arch-wire/src/bindings.rs:26`), re-exported as `arch_rpc::Bindings`, with `local` and `remote` only.
- **What the generator writes per service** (here PIM's `ItemCatalog`, in `src/Crossdock.Pim.Contracts.Wire/Pim.Wire.g.cs` and `arch/contracts/pim-wire/src/wire.rs`):
  - `ItemCatalogLocal`, the in-process adapter (C# `Pim.Wire.g.cs:1251`, Rust `wire.rs:1272`): it calls the implementation directly, but applies the same deadline, minimum budget, call context and cancellation as a remote call; in strict mode it also round-trips each request and reply through cxw (`src/Crossdock.Rpc/RpcLocal.cs:103` and `:133`).
  - C#: `AddItemCatalogImplementation<T>()` and `AddItemCatalog(bindings)` (`Pim.Wire.g.cs:1469`–`1473`), which register `IItemCatalog` as the binding says. Rust: the `ItemCatalogCaller` enum (`wire.rs:1374`) with a `Remote` and a `Local` variant, which `Bindings` gives through `ItemCatalogBinding` (`wire.rs:1435`).
- **The minimum budget.** `RpcBudget.Check` (`src/Crossdock.Rpc/RpcScope.cs:152`) and `check_budget` (`arch/crates/arch-wire/src/call.rs:217`) run before anything is sent: an expired deadline, or less time left than the channel's `MinBudget`, fails with `DEADLINE_EXCEEDED`.
- **The call context.** `RpcMetadata` gains `Baggage`, `Actor`, `CorrelationId`, `Tenant` and `Cell` (`src/Crossdock.Rpc/Metadata.cs:107`–`119`), sent as the headers on [ARCH RPC Format](ARCH-RPC-Format).
- **The actor link (rule 7 across hops).** `IRpcActorLink` (`src/Crossdock.Rpc/RpcActorLink.cs:27`) reads the caller's actor and correlation ID into outgoing calls (`RpcActorLinkedChannel`, `RpcActorLink.cs:82`) and sets them on the callee's per-call DI scope. `ActorContextRpcLink` (`src/Crossdock.Infrastructure/ChangeLog/ActorContextRpcLink.cs:11`) implements it over the change log's `ActorContext`, so the callee's change set records the original caller (`tests/Crossdock.Rpc.Tests/ChangeLogHop.cs`).
- **The native-library path.** `arch-rpc-ffi`'s `export!` macro (`arch/crates/arch-rpc-ffi/src/lib.rs:48`) writes the `rpc-ffi/1` exports for one service; `arch/demos/arch-rpc-demo-native` is a one-line cdylib. On the C# side, `NativeRpcChannel` (`src/Crossdock.Rpc.Native/NativeRpcChannel.cs:36`) is an `IRpcChannel` over a generated function-pointer table, and `UseNativeRpc()` (`NativeRpcChannel.cs:540`) lets `RpcBindings.Native` resolve.
- **The chatty checks.** C#: `ChattyCallAnalyzer` (`src/Crossdock.Rpc.Analyzers/ChattyCallAnalyzer.cs:59`) reports CXRPC001, a generated-contract call inside a loop, and CXRPC002, a suppression without a reason; every C# project gets it from the root `Directory.Build.props`. Rust: `arch-chatty` (`arch/tools/arch-chatty/src/lib.rs:64`) reads the generated method names (`scan.rs:66`) and finds awaited or collected calls to them inside loops and iterator closures (`scan.rs:156`). At run time, strict mode counts calls per method in one call context and fails a repeat (`arch/crates/arch-wire/src/call.rs:138`, `RpcCallCounter` in `src/Crossdock.Rpc/RpcScope.cs:42`).

One call, from an Orders-like caller to a callee bound `Local`:

1. The caller's request scope has an `ActorContext` (actor and correlation ID) and resolves `IItemCatalog`: `AddItemCatalog(bindings)` gave it an `ItemCatalogLocal`.
2. `ItemCatalogLocal` checks the deadline and minimum budget, copies the caller's actor and correlation ID through the actor link, and opens a new DI scope for the callee.
3. In that scope the link sets the callee's `ActorContext`, and the callee's implementation runs. Its `SaveChanges` writes a change set with the caller's actor and correlation ID.
4. Bound `Remote` instead, the same steps run in `ItemCatalogClient` and the server's endpoint, with the values carried in the `crossdock-actor` and `crossdock-correlation-id` headers.

### Designs and why

- **The binding is data, not code.** A caller only asks for `IItemCatalog`. Which implementation it gets is one line in a binding table (decision 11), so the same code runs in-process, over loopback or through a native library, and ARCH 9 can fill the table from a topology manifest.
- **Direct in-process calls, with strict mode in tests.** The `Local` adapter calls the implementation directly, so monolith mode costs no serialization (decision 2). Strict mode round-trips through cxw, so tests catch what only the wire would show: the demo's decimals print as `1` directly and `1.000000` after cxw (`tests/Crossdock.Rpc.Demo.Tests/LocationTests.cs`).
- **Refuse early.** A call with too little time left fails before it is sent (decision 6), so a caller close to its deadline does not load a callee with work nobody waits for.
- **The actor link is an interface.** `Crossdock.Rpc` can't reference `Crossdock.Infrastructure` without pulling EF Core into every wire package, so the link is a small interface that Infrastructure implements (decision 31).
- **Chatty calls fail the build.** A loop over a remote call is slow only when the call is remote, so a test in monolith mode would never show it. The analyzer and `arch-chatty` make it a build error, with a written reason as the only way out (decision 36).

### Change it yourself

- **Bind a service elsewhere:** change its `RpcBindings` entry (`Local`, `Remote(address)` or `Native(library)` after `UseNativeRpc()`). Run `dotnet test tests/Crossdock.Rpc.Demo.Tests`.
- **Mark a new batch method:** add `@batch` to a unary method with a list or map parameter in `contracts/<package>.cxi`, bump the minor version, run `arch-idlgen generate` and `snapshot`. The C# method gains `[BatchApi]`, and both checks exempt it.
- **Allow one chatty call:** C# `[SuppressMessage("Crossdock.Rpc", "CXRPC001", Justification = "<reason>")]`; Rust `// arch-chatty: allow <reason>` on the line above the call. An empty reason is itself an error.

### Exercises (with answers)

1. In `tests/Crossdock.Rpc.Demo.Tests/LocationTests.cs`, remove `Strict()` from the local binding in `The_same_test_gives_identical_results_in_process_and_remotely` and run the test. *It fails: the local output shows `BASE x1, CASE x12` and the remote one `BASE x1.000000, CASE x12.000000`. The values are equal, but cxw writes decimals at its own scale.*
2. Run `dotnet run --project demos/Crossdock.Rpc.Demo -- location --scene 3`. *The C# build fails with `error CXRPC001` on the loop and passes with `GetManyBySkuAsync`; `arch-chatty` fails the Rust loop with exit code 1 and passes the batch call.*
3. In `src/Crossdock.Infrastructure/ChangeLog/ChangeLogServiceCollectionExtensions.cs`, remove the `IRpcActorLink` registration and run `dotnet test tests/Crossdock.Rpc.Tests --filter ChangeLogHop`. *Both cases fail: the callee's change set no longer carries `orders-clerk@example` and `corr-order-42`.*
