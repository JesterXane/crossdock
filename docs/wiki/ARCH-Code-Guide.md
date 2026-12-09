# ARCH Code Guide

_Last updated: 2026-12-09, during JAM-668 (ARCH 1)._

This page teaches the code in `arch/`, the Rust workspace of the ARCH services. It is written so you can read the code, change it by hand and explain it. It grows ticket by ticket: each ARCH ticket adds its chapter. For the design as built see [Architecture](Architecture#service-catalog-and-fitness-functions-arch-1); for the descriptor format see [ARCH Service Descriptor Format](ARCH-Service-Descriptor-Format).

Paths are relative to `arch/` unless they start with `src/`, `.github/`, `crossdb/` or `docs/`.

## Workspace overview

```
arch/
  Cargo.toml              workspace root: members, [workspace.metadata.policy] (layers, path-workspaces,
                          fuzz-targets) and [workspace.metadata.arch] (deployable-layers, empty)
  Cargo.lock              committed; only workspace crates and the crossdb-policy path dependency
  rust-toolchain.toml     Rust 1.100.1 + clippy + rustfmt (the same pin as crossdb/)
  formats.txt             the format registry: service-descriptor v1 (rule 14)
  crates/decl-lex         foundation: the shared lexer of the declaration formats (ORM 2 will reuse it)
  crates/arch-chassis     model: ServiceDescriptor and its parts
  crates/arch-descriptor  catalog: the service.cxd parser, writer and canonical form, with golden files
  crates/arch-msbuild     catalog: .csproj project references, through an XML subset reader
  tools/arch-fitness      checks: the fitness functions and the generated wiki pages
  testing/arch-fuzz       test: the fuzz targets and their seeded mutation driver
  testing/arch-bench      test: the rule 17 benchmark, run by hand
  demos/arch-fitness-demo demo: the ARCH 1 visual demo
```

Layers, lowest first: foundation < model < catalog < checks. A crate may depend on its own layer or a lower one; `test` and `demo` crates on anything; `tool` crates on tools only. `crossdb-policy check --root arch` enforces it, and the std-only and `unsafe` gates, before any cargo command in CI ([CrossDB Architecture](CrossDB-Architecture#the-build-gates)).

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

- The real references: `declared_equals_actual` flags a C# service that references a service, or a library outside Contracts, Infrastructure and Eventing, as `rule-1` (`checks.rs:244-247`).
- The declarations: `rule_1` flags a C# descriptor that lists a library rule 1 forbids: a service anything outside the three, Eventing anything but Contracts and Infrastructure, Infrastructure anything (`checks.rs:308-313`).
- Rust services may list any library, never a service (decision 27): rule 1 is about the C# module graph.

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
3. Add it to the host's `services` in `src/Crossdock.App/service.cxd`, and the host's `ProjectReference`.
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
