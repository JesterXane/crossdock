# ARCH Service Descriptor Format

_Last updated: 2026-12-11, during JAM-669 (ARCH 2). Format 1 was approved by the user on 2026-12-09. ARCH 2 added the kinds `contracts` and `kernel` and the new rule 1 check (approved by the user on 2026-12-11); every earlier file reads the same._

A service descriptor is a small text file, `service.cxd`, that sits next to a project's `.csproj` or `Cargo.toml`. It declares what the project is: its bounded context, owner, tier, the data it owns, the contracts it publishes and the contracts it consumes. The planned tool `arch-fitness` (`arch/tools/arch-fitness`) reads every descriptor in the repo, checks them against the real project references, and generates the [Context Map](Context-Map) and [Services](Services) pages (both planned).

Rule 14 applies: this page is written before the parser, the format is versioned, and golden files in `arch/crates/arch-descriptor/golden/service-descriptor/v1/` must be read the same way by every later version (see [Golden files](#golden-files)).

The syntax is a small indented-key language of Crossdock's own (option B of the syntax canvas, approved 2026-12-09). It looks like YAML but is **not** YAML: only the forms on this page exist. No anchors, no flow style (`{}` / `[]`), no multi-line strings and no type guessing.

## Example

```
# Crossdock service descriptor
format: 1
kind: service
name: pim
context: Product information
owner: crossdock-core
tier: 2

libraries:
  - kernel
  - pim-contracts
  - infrastructure

stores:
  - relational: pim

publishes:
  - event: ItemCreated v1
  - api: PimHttp v1 http

consumes:
  - from: partners
    mode: sync
    pattern: acl
    api: PartnerLookup v1
    reason: Check the supplier when an item is created
    deadline: 200ms
    policy: standard
    fallback: Use the last supplier record read
  - from: orders
    mode: async
    pattern: conformist
    events: OrderPlaced v1, OrderCancelled v1

slo:
  availability: 99.9%
  latency: p99 50ms
```

The values are illustrative. Today no module consumes another module (each references only the shared libraries), so the real descriptors have no `consumes` block yet.

## Lexical rules

- **Encoding.** UTF-8 with no byte-order mark. Outside quoted text every byte is ASCII. Quoted and unquoted text values may hold any UTF-8 and are kept byte for byte: no normalization, no case folding. Invalid UTF-8 is an error.
- **Size.** A file is at most 64 KiB. Larger files are rejected before parsing, so memory use is bounded.
- **Line endings.** LF or CRLF, mixed freely (Windows checkouts). A lone CR is an error.
- **Lines.** Each line is blank, a comment, or an entry. A comment is `#` after optional indentation. An entry may end with a comment: one or more spaces, then `#`, outside quotes.
- **Indentation.** Spaces only, two per level. A tab anywhere outside quoted text is an error. A line may be indented at most one level deeper than the line that opens its block, and only after a line that opens a block. Nesting deeper than 16 levels is an `indent` error, which keeps the parser's memory and recursion bounded; format 1 itself never nests deeper than 3.
- **Keys.** `[a-z][a-z0-9-]*`, followed by `:`. A key the format does not allow at that place is an error that lists the allowed keys. A duplicate key in one mapping is an error.

## Entry forms

| Form | Meaning |
| -- | -- |
| `key: value` | A field. Exactly one space after the colon. |
| `key:` | Opens a block. The next entry must be indented one level deeper. An empty block is an error. |
| `- value` | A list item holding one value. |
| `- key: value` | A list item holding a mapping. Its other keys follow on the next lines, indented to line up with `key` (the item's indent plus two). |

## Value types

| Type | Grammar | Example |
| -- | -- | -- |
| word | `[A-Za-z][A-Za-z0-9_-]*` | `crossdock-core` |
| text | the rest of the line, trimmed, not starting with `"` and not containing ` #`; or a quoted string `"…"` on one line, whose only escapes are `\"` and `\\` | `Product information` |
| tier | `1`, `2` or `3` | `2` |
| version | `v` and a decimal integer from 1 to 65535, no leading zero | `v1` |
| versioned name | word, one space, version | `ItemCreated v1` |
| duration | a decimal integer from 1 to 3,600,000, no leading zero, then `ms` or `s` (at most one hour) | `200ms` |
| percent | 1 to 3 integer digits, an optional `.` and 1 to 4 digits, then `%`; at most 100 | `99.9%` |

Numbers are parsed as integers only (the percent is stored as an integer count of ten-thousandths of a percent), so no floating point is involved.

## Schema, format 1

Every file starts with `format: 1` as its first entry. Any other number is an error: "format N is not supported by this reader".

`kind` decides which keys are allowed:

| Key | `service` | `library` | `host` | `contracts` | `kernel` | Type |
| -- | -- | -- | -- | -- | -- | -- |
| `format` | required | required | required | required | required | `1` |
| `kind` | required | required | required | required | required | `service`, `library`, `host`, `contracts` or `kernel` |
| `name` | required | required | required | required | required | word, unique across the repo |
| `context` | required | – | – | required | – | `service`: text. `contracts`: word, the name of the `service` whose package it is |
| `owner` | required | required | required | required | required | word |
| `tier` | required | – | – | – | – | tier |
| `libraries` | optional | optional | optional | optional | – | list of words, each the name of a `library`, `contracts` or `kernel` descriptor |
| `stores` | optional | – | – | – | – | list, below |
| `publishes` | optional | – | – | – | – | list, below |
| `consumes` | optional | – | – | – | – | list, below |
| `slo` | optional | – | – | – | – | block, below |
| `services` | – | – | required | – | – | list of words, each a `service` name |

- **`kind: library`** is a shared technical project that is not a bounded context: today Infrastructure, Eventing and Wire. Until ARCH 4 builds the Chassis, every library counts as a **Chassis library** (approved by the user on 2026-12-11). It has no tier and is not a node on the context map.
- **`kind: contracts`** is a context's contract package, generated from `contracts/<package>.cxi` ([ARCH Contract IDL Format](ARCH-Contract-IDL-Format)), for example `pim-contracts` with `context: pim`. It is not a node on the context map; the Services page lists it under its context.
- **`kind: kernel`** is the Kernel, `Crossdock.Kernel`: the few types every context shares. There is at most one, named `kernel`, and it uses nothing.
- **`kind: host`** is a deployable that wires services together: today `Crossdock.App`. Its `services` list is checked against its project references. It is not a node on the context map and is left out of the cycle check.

**`stores` items.** `- relational: <word>`, `- log: <word>` or `- files: <word>`. The word names the store (for example a database or a topic namespace).

**`publishes` items.** `- event: <versioned name>` or `- api: <versioned name> <protocol>`, where protocol is the word `http` (format 1 knows no other).

**`consumes` items.** A mapping that starts with `- from: <service name>`, then:

| Key | `mode: sync` | `mode: async` | Type |
| -- | -- | -- | -- |
| `mode` | required | required | `sync` or `async` |
| `pattern` | required | required | `acl`, `ohs`, `conformist`, `partnership` or `published-language` |
| `api` | required | – | versioned name, published by `from` |
| `events` | – | required | versioned names separated by `, `, each published by `from` |
| `reason` | required | – | text: why this call is synchronous (rule 10) |
| `deadline` | required | – | duration |
| `policy` | required | – | word; the policy catalog is planned in ARCH 13, so format 1 accepts any word |
| `fallback` | one of the two | – | text: what happens when the call fails |
| `no-fallback` | one of the two | – | text: why there is none |

**`slo` block.** `availability: <percent>` and `latency: p<P> <duration>`, where P is `50`, `90`, `95`, `99` or `99.9`. Both optional; the block may not be empty.

## Checks after parsing

Parsing checks one file. `arch-fitness` then checks the whole set:

- every `.csproj` under `src/` has exactly one descriptor next to it. So does every Cargo package under `arch/`, `msg/` and `orm/` whose layer its workspace lists as deployable, in the root `Cargo.toml`'s `[workspace.metadata.arch] deployable-layers` (amended 2026-12-09, user-approved: tooling, test, tool and demo crates need none; `arch/` lists no deployable layer). Every descriptor has exactly one project next to it;
- names are unique, and every name a descriptor refers to (`libraries`, `from`, `services`, consumed `api` and `events`, a `contracts` descriptor's `context`) exists with the right kind;
- declared equals actual: each project's references to other described projects are exactly its `libraries`, plus, for a host, its `services`. A service consuming another service by `sync` or `async` does not add a project reference: under rule 1 modules talk through contracts;
- rule 1 (services own their boundaries; ARCH 2): a service uses only the Kernel, Chassis libraries and contract packages (its own or another context's), never another service. A contract package uses only the Kernel and other contract packages. A Chassis library uses only the Kernel and other Chassis libraries, never a contract package. The Kernel uses nothing. A host may use anything;
- no cycles between libraries, contract packages and the Kernel through `libraries`;
- no cycles between services through `consumes`;
- no `sync` consume from a tier-1 service to a tier-3 service.

Each error names the file, line and column, and, for a dependency error, both contexts.

## Errors

The parser stops at the first error in a file and reports `path:line:column: code: message`. Lines and columns start at 1; the column counts bytes, so after non-ASCII text it is larger than the number of characters. Codes are stable across versions, so tests can match them: `encoding`, `too-large`, `line-ending`, `tab`, `indent`, `syntax`, `unknown-key`, `duplicate-key`, `missing-key`, `bad-value`, `format-version`.

## Golden files

`arch/crates/arch-descriptor/golden/service-descriptor/v1/`, checked by `version_1_golden_files_parse_to_their_model_or_error` (`arch/crates/arch-descriptor/tests/golden.rs`) and registered in `arch/formats.txt`, so `crossdb-policy formats --root arch` freezes them. Git treats them as binary (`.gitattributes`), so line endings are never converted.

Each `<name>.cxd` has exactly one of:

- `<name>.model`: the canonical model the file reads to (`arch_descriptor::canonical`: one fact per line, with the positions of references). The set covers the example on this page (also as a CRLF copy, which must read to the same model), a library, a host, a minimal service, quoted text with escapes, non-ASCII text and a tab inside quotes, the largest version and deadline, and several async events.
- `<name>.error`: the code and `line:column` every reader must report. Every error code on this page is pinned by at least one file.

Every valid file also round-trips: writing its model (`arch_descriptor::write`) and parsing that gives the same facts.

## Fuzzing

The fuzz target `service-descriptor` (`arch/testing/arch-fuzz/src/targets/service_descriptor.rs`, rule 13) checks that every input is either rejected with one of this page's error codes, or accepted and round-tripped through the writer. Until DB 6's coverage-guided driver can run targets from other workspaces, `cargo test` drives it with a seeded mutator over the golden files (`arch/testing/arch-fuzz/tests/mutate.rs`, 20,000 inputs by default), and `.github/workflows/arch-nightly.yml` runs it every night with 10,000,000 inputs.

## Versioning

The version is the `format` entry. A later format 2 must still read every format-1 golden file to the same model, and reject every format-1 invalid golden file with the same error code.
