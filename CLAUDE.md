# CLAUDE.md

Guidance for coding agents working in this repo.

## Project

Crossdock is a simulated distributor that runs order to cash. Orders come in from trading partners, the warehouse picks and ships them, invoices go out and payments come back. AI agents investigate exceptions and propose fixes. A human approves each fix. A scorecard shows how often the agent is right.

It is a public portfolio project. Use no client code, data or names.

## Stack

- C# and .NET 10, one deployable app (`Crossdock.App`, ASP.NET Core) with separate modules
- EF Core on SQLite
- TypeScript canvas front end
- Official MCP C# SDK and the Claude API
- Hosting: provider-neutral Linux machines, rented or owned, with no cloud provider's services. JAM-40 deploys with a minimal deployer of our own (SSH, a systemd service and our own reverse proxy with TLS); ARCH 58 and 59 replace it with our own orchestrator and process runner
- CrossDB (planned): Crossdock's own multi-model database engine, written in Rust with the standard library only (no external crates), in `crossdb/`. It runs embedded in the app or as its own server, and replaces SQLite and the storage engines of Messaging, OBS and PLN

## Layout

Solution: `Crossdock.slnx`. SDK pinned in `global.json`.

- `src/Crossdock.App`: the host. It wires the modules together.
- `src/Modules/Crossdock.{Orders,Warehouse,Billing,Partners,Simulation,Pim,Messaging}`: one class library per module. `Crossdock.Pim` is the product information management module. `Crossdock.Messaging` is the message broker: its segmented log storage engine (files on disk) and its topic metadata tables.
- `src/Crossdock.Contracts`: shared commands, events, DTOs and the `Result<T, TError>` type
- `src/Crossdock.Infrastructure`: cross-cutting technical code shared by modules
- `tests/Crossdock.Tests`: xUnit tests for the app and the global rules. `ModuleBoundaryTests` fails the build if a module references anything but `Contracts` and `Infrastructure`. The normalization and query-plan tests scan every module's DbContext.
- `tests/Crossdock.{Module}.Tests`: one test project per module, for example `tests/Crossdock.Pim.Tests` and `tests/Crossdock.Messaging.Tests`.
- `benchmarks/`: BenchmarkDotNet projects (`Crossdock.Pim.Benchmarks`, `Crossdock.Messaging.Benchmarks`), run by hand, not in CI.
- `tools/Crossdock.PostMerge`: post-merge automation (not part of the app). Tests: `tests/Crossdock.PostMerge.Tests`.
- `tools/Crossdock.TermRecord`: terminal recorder for visual demos (not part of the app). It runs commands and writes an animated SVG and a PNG of the last frame. Tests: `tests/Crossdock.TermRecord.Tests`.
- `demos/`: console apps that demonstrate a ticket's work, step by step, for its visual demo (not part of the app), for example `demos/Crossdock.Messaging.Demo`. Tests: `tests/Crossdock.Messaging.Demo.Tests`.
- `docs/proof/media/JAM-N/`: a ticket's visual demo files, stored in Git LFS (`.gitattributes`).
- `docs/proof/`: one proof-of-done document per ticket.
- `docs/wiki/`: source of the GitHub wiki pages.
- `.github/workflows/`: GitHub Actions workflows. `ci.yml` scans the full history for secrets (Gitleaks), then builds and tests every push and PR. `post-merge.yml` does the wrap-up. Actions are pinned to commit SHAs, with the version in a comment.
- `Directory.Build.props`: repo-wide build settings (warnings as errors).
- `.config/dotnet-tools.json`: local .NET tools (ReportGenerator for coverage).
- `crossdb/`: the CrossDB engine, a Cargo workspace (`crossdb/Cargo.toml`) using the standard library only. `crossdb/rust-toolchain.toml` pins the Rust version, as `global.json` pins the SDK. Engine features are planned; the crates exist as empty shells of the layered design:
  - `crossdb/crates/crossdb-*`: engine crates. Each declares its layer in `[package.metadata.crossdb] layer` (platform < storage < transactions < catalog < query < autonomy < distribution < interfaces) and depends only on its own or lower layers.
  - `crossdb/testing/`: test crates (simulation, fuzzing, Jepsen, certification, benchmarks); they may depend on any engine layer.
  - `crossdb/tools/`: CI tools that never ship: `crossdb-policy` (the std-only, crate-layering and `unsafe` gates; the counterpart of `ModuleBoundaryTests`) and `crossdb-testreport` (test results and durations for the run summary).
  - `crossdb/demos/`: demo programs for visual demos, for example `crossdb-gates-demo`.
  - CI: `.github/workflows/crossdb.yml` (Linux and Windows, called from `ci.yml`; "Build and test" needs it) and `.github/workflows/crossdb-nightly.yml` (Miri).

## Rules

1. **Modules reference `Contracts` and `Infrastructure` only.** A module never references another module. Modules talk through contracts and the outbox event bus. `Crossdock.Infrastructure` holds cross-cutting technical code only (change tracking, UUIDv7 keys, normalization annotations); it never references a module and holds no business logic.
2. **Every feature ships with a test.**
3. **Model calls live in one module.** The model never changes data directly. It creates a proposal. The proposal goes through the same validation as a human command, and a human approves it. That module does not exist yet; it is named when the agent work starts. Until then, add no model calls anywhere.
4. **Event handlers are idempotent.** Handling the same event twice has no extra effect.
5. **Every relational table is normalized.** This applies to every module and to event payloads (no serialized blobs, no JSON columns):
   - Every table is in **BCNF** at least: every determinant is a candidate key. That covers 1NF, 2NF and 3NF.
   - A table with multi-valued or join dependencies is also in **4NF and 5NF**.
   - Optional facts go in their own subtype tables, not nullable columns. A nullable column needs a written reason.
   - Every foreign key, business key and declared query path has an index, and no API query does a full table scan.
   - The broker's file-based segment logs (Crossdock.Messaging) are not relational tables, so the table rules don't apply to them; broker metadata tables still follow rule 5.
   - On CrossDB:
     - the declarations (functional dependencies, business keys, query paths, nullable and atomic reasons) are also stored in the engine catalog and checked at DDL time; a migration that breaks BCNF fails;
     - API queries run with full scans forbidden; a full scan is an error, not just a test failure;
     - documents are served through duality views over normalized tables. A raw document column is allowed only for a payload kept verbatim as received (for example an inbound EDI file), with a written reason, like a nullable column;
     - columnar, time-series, log-structured and file-based storage are physical layouts of normalized tables, not exemptions. Only CrossDB FS files and external tables follow the broker-log exemption;
     - engine-maintained hierarchy paths are indexes, not stored facts.
   - How it's checked:
     - an automated EF model test (keys, 1NF structure, declared functional dependencies, nullables, indexes)
     - a query-plan test
     - functional-dependency notes in the ticket's proof
     - the wiki Data Model page
6. **No database code, under any circumstances.** That means no stored procedures, triggers, views, user-defined functions or any other user code stored in or executed by the database. The database holds tables, keys, constraints, indexes and **declarative engine policies** only. Business logic lives in C#.
   - Declarative engine policies are a closed list, each generated from the C# model and reviewed in migrations: partitioning; retention and downsampling; row-level security predicates in the restricted predicate language; masking; duality mappings; property-graph mappings; incremental projections in restricted declarative CrossQL; change-data-capture publications.
   - CrossDB's own engine code (in `crossdb/`) is not database code.
7. **Change tracking is always on.** Every insert, update and delete in every module is written to normalized change-log tables. Each entry records the table, the row key, the column, the old and new values, who made the change, when, and a correlation ID. On SQLite and other providers an EF Core `SaveChanges` interceptor writes them, in application code because triggers are banned (rule 6). On CrossDB the engine writes them natively in the same transaction, from the session's actor and correlation ID. Both must produce identical rows, proven by a parity test. Branch writes are change-logged per branch, and personal-data columns are change-logged as ciphertext under crypto-shredding. Seed data inserted by a migration is recorded by the committed migration itself; change tracking covers every change from startup on. The broker's file-based logs, including internal topics such as consumer offsets, are immutable records of their own history and are not change-logged; broker metadata tables are.

Rules 8 to 11 are approved and are added by the tickets that build them: rule 8 (every module is observable) by OBS 3, rules 9 to 11 by ARCH 1–6.

12. **Build from scratch.** Everything that ships (the app, its modules, demos and the CrossDB engine) uses no third-party open-source library or tool. Allowed platform:
   - the .NET shared frameworks and EF Core;
   - the Microsoft packages already in use: `Microsoft.AspNetCore.OpenApi`, `System.IO.Hashing`, the `Microsoft.EntityFrameworkCore.*` packages and `Microsoft.Extensions.TimeProvider.Testing`;
   - for CrossDB, the Rust standard library only, with no crates.

   YARP, gRPC libraries and Polly are not allowed; we build their equivalents. Build, test and CI tools that never ship are allowed only if they are on this list: BenchmarkDotNet, xUnit, coverlet, GitHubActionsTestLogger, ReportGenerator, Gitleaks, `Microsoft.NET.Test.Sdk` and `Microsoft.AspNetCore.Mvc.Testing`. For CrossDB only, also Clippy and rustfmt (components of the pinned Rust toolchain), and for its tests and benchmarks only: SQLite, PostgreSQL and SQL Server as reference oracles and for comparisons, TLC (the TLA+ model checker) and the Java runtime it needs, Miri, `fio`, the YCSB tool, Apache Arrow and DuckDB as reference readers (DuckDB also as a speed competitor), SQLite's public-domain sqllogictest scripts, the reference and competitor code of the DB 4 primitives, built locally from pinned sources and never committed (the SipHash authors' reference C, veorq/SipHash; the FastLanes authors' C++, cwida/FastLanes; corsix/fast-crc32; Intel ISA-L; the xxHash library, Cyan4973/xxHash, without the GPL `xxhsum` tool; Google Highway; MaskedVByte; SPIDER, sux and pasta (with its pasta-toolbox/utils and tlx dependencies) for rank and select; DuckDB's official prebuilt library; NASM, the assembler ISA-L needs; and, in a separate cargo project outside the std-only workspace, the Rust crates `varint-simd`, `bumpalo`, `crossbeam-epoch` and `seize`), and the Linux NFS server (`nfs-kernel-server`) for loopback network-storage tests in CI; none of them ships or appears in the product's bill of materials. Published standards data (the Unicode Character Database, the IANA time zone database, NIST and Wycheproof test vectors, TPC and LDBC specs and data) and public benchmark datasets (IMDB / Join Order Benchmark, ANN, TREC, FSST and ALP, UBL and cXML, OGC samples) may be used as data, with their licences recorded. Adding anything to these lists needs the user's approval.

13. **CrossDB correctness gates.** No CrossDB feature that stores, replicates or recovers data ships unless it passes deterministic simulation within the seed budget, the crash harness, and fuzzing of every new format. A change to a durability or consensus protocol updates its TLA+ spec in the same PR.
14. **Formats are forever.** Every CrossDB on-disk and wire format is specified on the wiki before it is written, is versioned, and is covered by golden files that every later version must read.
15. **`unsafe` is justified.** Every Rust `unsafe` block has a `SAFETY:` comment and is covered by tests, and by Miri where possible.
16. **Self-tuning is logged and reversible.** Every automatic physical change CrossDB makes is recorded in its decision log and can be undone. Every logical change (schema, or indexes in the EF model) is a proposal a human approves, as in rule 3.

## Design decisions

- **Never make a design choice alone.** Ask follow-up questions before every design decision. Make no assumptions and do not guess in any area: naming, layout, libraries, patterns, data model, formats, wording or process. If something is unclear, ask.
- **Ignore effort when designing.** Choose for quality, scalability and modularity, however complex the solution is. Never pick an option because it is less work.
- Record each decision, and who approved it, in the ticket's proof-of-done document.

## Definition of done

- `dotnet build` passes with no warnings. `Directory.Build.props` treats warnings as errors in every project.
- `dotnet test` passes.
- The required CI check **Build and test** is green on the PR. CI runs on Linux, so code and tests must work there and not only on Windows.
- The Linear issue's "Done when" is met.
- The proof of done is complete: documented proof always, plus a visual demo where applicable (see [Visual demo](#visual-demo)).

## Work tracking

Work is tracked in Linear, in the Crossdock project (team key `JAM`). Issue titles start with a step number. Work them in order.

- Work that isn't covered by a ticket gets a Linear ticket first.
- **Every changeset gets its own branch for its ticket, created from the latest `main`:** run `git fetch origin`, then `git checkout -b <issue git branch name> origin/main`. Never start from a stale local `main` or from another ticket's branch. Move the ticket to In Progress at the same time.
- A follow-up fix to a ticket that is already merged but not yet Done gets a new branch containing the same key, for example `jamesgodowns21/jam-46-fix-...`. Its merge re-runs that ticket's wrap-up.
- Branch names use the issue's git branch name, for example `jamesgodowns21/jam-6-...`. The ticket key in the branch name is how automation finds the ticket. Commit messages start with the issue key.
- Tick each step in the issue description as it is done.

### Tickets with no repo changes

Some tickets change nothing in the repo, for example the LinkedIn ticket JAM-9. They follow a Linear-only path:

- No branch, no PR, no commit. The agent moves the ticket to In Progress when work starts.
- The proof of done goes in Linear only: the Linear document `Proof of done: JAM-N` and the same file uploaded as `Proof of done: JAM-N.md (file)`. Its "Commits and branch" and "Files changed" sections say "None", and "Files changed" lists the changes made outside the repo instead.
- **The user moves the ticket to Done.** The agent never does.
- The ticket does not appear in the wiki Progress Log, which is built from `docs/proof/` and the squash commits on `main`.

If a ticket turns out to need any repo change, it takes the normal path below instead.

### Status flow

The PR drives the ticket status after the branch exists. Set only In Progress by hand. Never set In Review or Done by hand.

| Event | Status | Moved by |
| -- | -- | -- |
| Ticket branch created from `origin/main` | In Progress | The agent, through Linear, at branch creation |
| PR opened / review requested | In Review | Linear GitHub automation (Team settings > Issues > Rules > Pull request and commit automations) |
| PR merged by the user | Wrap-up runs, then **Done** | `.github/workflows/post-merge.yml` |

Tickets with no repo changes skip this table: the agent sets In Progress and the user sets Done (see above).

Linear has no "branch pushed" trigger, so In Progress is set by the agent. Linear's own "on merge" automation is set to **No action**, so a ticket never reaches Done before its wrap-up has finished. If the workflow fails, the ticket stays in In Review. Fix the cause and re-run the workflow; every step is safe to repeat.

### Pull requests (required for every merge to `main`)

- Never commit or push to `main` directly. Branch protection rejects it, admins included.
- Every ticket reaches `main` through a pull request. Its title starts with `JAM-N:`, and its body links the Linear issue and the proof-of-done document. The squash commit takes the PR title, and the Progress Log finds each ticket's commit by that prefix.
- A PR can merge only when the required check **Build and test** (`.github/workflows/ci.yml`) is green **and** the branch is up to date with `main`. If `main` moves while a PR is open, GitHub blocks the merge until the branch is updated; ask the user how to update it.
- **The agent never merges a PR.** The user reviews it and merges it on GitHub. That merge is the approval. GitHub does not let you approve your own PR, so required approvals are 0.
- Merge method: **squash merge only**.
- Order at the end of a ticket:
  1. On the branch, commit the proof-of-done document and any changes to the `docs/wiki/` pages.
  2. Push and open the PR. Attach the proof's GitHub link to the issue, and create the Linear proof document. The agent finishes all of step 2, including the Linear proof document and attachments, before telling the user the PR is ready to merge.
  3. The user merges. The post-merge workflow then publishes the wiki, adds the Merged section to the Linear proof document, re-uploads the proof file, comments on the ticket, and moves it to Done.

### Proof of done (required at the end of every ticket)

For a ticket with repo changes, write `docs/proof/JAM-N.md` and deliver it in all three places. (A ticket with no repo changes uses places 2 and 3 only; see [Tickets with no repo changes](#tickets-with-no-repo-changes).)

1. Commit it to the repo and attach its GitHub link to the issue.
2. Upload the same file as an attachment on the issue. The post-merge workflow re-uploads the merged version under the title `Proof of done: JAM-N.md (file)`.
3. Create a Linear document on the issue titled exactly `Proof of done: JAM-N`, with the same content minus the front matter. The workflow adds its Merged section.

Every proof-of-done document starts with front matter. The Progress Log is generated from it:

```
---
ticket: JAM-N
title: <issue title>
summary: <one line for the Progress Log>
---
```

Every proof-of-done document contains:

- **Summary:** what was built and why.
- **Steps:** each step from the issue and its status.
- **Done-when evidence:** the exact commands run and their output.
- **Commits and branch:** hashes, messages, branch and merge status.
- **Files changed:** every file added, changed or removed.
- **Decisions:** each design decision, the options weighed and who approved it.
- **Visual demo:** what the demo shows, how it was made and how to reproduce it, or the approved reason there is none.
- **How to read the proof:** a guide to each attachment (see [How to read the proof](#how-to-read-the-proof)).
- **LinkedIn demo:** the hook and key result, the media to post and a draft post (see [LinkedIn demo](#linkedin-demo)).
- **Technical learning:** a guide that teaches the user the code built in the ticket (see [Technical learning](#technical-learning)).
- **Open items:** anything left, such as the Study notes.

#### Visual demo

Documented proof is always required. Now that the project is in its implementation phases, every ticket also gets a visual demo of the work where one can be made:

- Forms: a screen recording (GIF or MP4), a terminal recording, screenshots, or a live demo link.
- Files go in `docs/proof/media/JAM-N/`, tracked with Git LFS (`.gitattributes`). The proof embeds or links them, and they are uploaded to the Linear issue and the Linear proof document, so the demo is in all three places.
- The agent proposes the demo with the ticket's design questions, or says why none is possible (for example a docs-only or Linear-only ticket). The user approves either way.
- The proof's "Visual demo" section says what the demo shows, how it was made and how to reproduce it, or gives the approved reason there is none.

#### How to read the proof

Every proof of done has a "How to read the proof" section. It walks a reader through each attachment and evidence block: what it shows, what to look for, and where the key moment is (a step, a line or a time in a recording). A reader who has never seen the code can tell from it that the "Done when" is met.

#### LinkedIn demo

Every proof of done has a "LinkedIn demo" section, written for a public LinkedIn post:

- **Hook and key result:** a one-line hook, plus the single most impressive result that a reader can check in the proof.
- **Media to post:** which attachment to post, which frame or time range shows the key moment, and a format LinkedIn shows (images or video; LinkedIn does not show SVG).
- **Draft post:** a ready-to-edit post in plain language that links to the repo and the proof. It contains no client code, data or names.

A ticket with nothing worth posting says so, with the reason.

#### Technical learning

Every ticket that is worked gets a "Technical learning" section. It teaches the user the code built in the ticket, so they can change it by hand, explain it in a conversation, and become the subject matter expert of their own work, its tech stack and its domains. The "Learn" section on a Linear issue teaches the domain before the work; "Technical learning" teaches the code as actually built, so it is written at the end of the ticket.

It goes in three places:

- the proof of done (and so the repo, the Linear file and the Linear proof document);
- the Linear issue, as a `## Technical learning` section after its `## Learn` section;
- the module's code guide on the wiki, `docs/wiki/<Module>-Code-Guide.md` (for example `Messaging-Code-Guide`), which grows ticket by ticket into one guide to the whole module.

It contains:

- **Code map and flow:** which files and classes matter, where to start reading, and how one request or message flows through the code, with `file:line` pointers.
- **Designs and why:** each pattern and strategy used, the problem it solves, the alternatives that were rejected, and the trade-offs.
- **Stack concepts:** the C#, .NET, EF Core, SQLite (and later Rust and CrossDB) features the code relies on, explained from first principles, with links to the official documentation.
- **Change it yourself:** step-by-step walkthroughs of likely manual changes: which files to touch, which tests to run, and what can break.
- **Explain it:** a 2-minute plain-language explanation for a meeting or interview, and a deeper 10-minute version.
- **Q&A drill:** questions a senior engineer or interviewer would likely ask about the work, with model answers.
- **Glossary:** every term used in the code and the domain, in one or two sentences.
- **Exercises:** small hands-on tasks against the real code (read this, run that, change this and watch which test fails), with answers.

A ticket with no repo changes says so in this section and teaches only what was done outside the repo, if anything.

#### Accuracy

Everything written for a ticket is accurate by the standards of the IT field, with no assumptions or guesses. This covers the Technical learning section, the Learn sections, the whole proof (including the LinkedIn draft post) and the wiki.

- Every factual claim about a tool, standard, protocol or library cites an official source: its documentation, specification or paper.
- Every comparison ("faster than", "better than", "unlike Kafka") is quantified: backed by a measurement in this repo (a benchmark or test, with its numbers and how it was run) or by a cited published figure. A comparison that can't be backed is not made.
- Every claim about this repo's code points to the code (`file:line`) or to the test that proves it.
- Anything that can't be verified is left out, or clearly marked as not verified.

### Wiki (update in every ticket's PR; tickets with no PR leave it unchanged)

The GitHub wiki (https://github.com/JesterXane/crossdock/wiki) must match the latest state of the code. **Its source is `docs/wiki/` in this repo.** Edit the pages there, in the ticket's branch, so they are reviewed in the PR. Never edit the wiki on GitHub. On merge, the post-merge workflow publishes `docs/wiki/` to the wiki. It adds and updates pages and never deletes them.

- **Home:** what the project is and links to the other pages.
- **Architecture:** modules, the Contracts rule, the event bus and data flow, as built.
- **Domain-Guide:** order to cash, warehouse and EDI terms (850, 856, 810, 820), as the simulator implements them.
- **Setup-and-Run:** prerequisites, build, test, run and deploy.
- **<Module>-Code-Guide:** one per module, for example `Messaging-Code-Guide`: the technical learning for that module's code, grown ticket by ticket (see [Technical learning](#technical-learning)).
- **Progress-Log:** generated by the workflow from `docs/proof/*.md` and the squash commits on `main`. Do not create `docs/wiki/Progress-Log.md`.

Describe only what exists. Mark planned work as planned.

### Post-merge automation

- Code: `tools/Crossdock.PostMerge`, a C# console app with the commands `publish-wiki` and `wrap-up`. Tests: `tests/Crossdock.PostMerge.Tests`.
- Workflow: `.github/workflows/post-merge.yml`, triggered by a merged PR into `main`.
- Secret: `LINEAR_API_KEY`, a Linear personal API key, stored as a repo secret.

## Commands

```
dotnet build
dotnet test
```

CrossDB, from `crossdb/` (warnings are errors through `crossdb/.cargo/config.toml`):

```
cargo run -p crossdb-policy -- check
cargo build --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo fmt --all --check
cargo test --workspace --locked
```
