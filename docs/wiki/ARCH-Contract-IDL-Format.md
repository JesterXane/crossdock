# ARCH Contract IDL Format

_Last updated: 2026-12-10, during JAM-1031 (ARCH 7a). Format 1 was approved by the user on 2026-12-10._

A **contract IDL** file, `<package>.cxi`, declares one contract package: the records, enums and services that a bounded context publishes, or the shared types of the Kernel. It is the only source of a contract. `arch-idlgen` (`arch/tools/arch-idlgen`) reads every `.cxi` file under `contracts/` and writes the C# that the .NET modules compile against and the Rust that `arch/` uses. A person runs the generator and commits its output. CI fails if a committed file differs from a fresh run.

Rule 14 applies: this page is written before the parser, the format is versioned, and golden files in `arch/crates/arch-idl/golden/idl/v1/` must be read the same way by every later version (see [Golden files](#golden-files)).

The syntax is a brace language of Crossdock's own, shaped like Protocol Buffers and Apache Thrift (option A of the syntax comparison, approved by the user on 2026-12-10). It is **not** Protocol Buffers: only the forms on this page exist.

## Example

```
/// PIM's published catalog contract.
@owner(team: "crossdock-core")
package pim 1.2.0;

use kernel.{Money, Page};

/// An item with every pack level.
record Item {
  1: id: uuid;
  2: sku: text;
  3: base_unit_code: text;
  4: pack_levels: list<PackLevel>;
  /// Set only once the item is retired.
  5: retired_on: date?;
  reserved 6;
}

record PackLevel {
  1: level_role_code: text;
  2: base_unit_quantity: decimal(18, 6);
  3: list_price: Money?;
}

enum CatalogErrorCode {
  1: item_not_found;
  2: invalid_cursor;
  3: invalid_limit;
}

record CatalogError {
  1: code: CatalogErrorCode;
  2: message: text;
}

service ItemCatalog {
  get_by_sku(1: sku: text) -> Item ! CatalogError;

  /// One call for up to 1,000 SKUs.
  @cache(max_age: 60s)
  get_many_by_sku(1: skus: list<text>) -> list<Item> ! CatalogError;

  list_items(1: cursor: text?, 2: limit: int32) -> Page<Item> ! CatalogError;
}
```

## Lexical rules

- **Encoding.** UTF-8 with no byte-order mark. Outside doc comments and string literals every byte is ASCII. Invalid UTF-8 is an `encoding` error.
- **Size.** A file is at most 1 MiB, rejected before parsing (`too-large`), so memory use is bounded.
- **Line endings.** LF or CRLF, mixed freely. A lone CR is a `line-ending` error.
- **White space.** Spaces, tabs and line endings separate tokens and are otherwise ignored.
- **Comments.** `//` to the end of the line. `///` to the end of the line is a **doc comment**: consecutive doc-comment lines attach to the package, declaration, field, enum value, method or parameter that follows them, and are written into the generated code as documentation. A doc comment followed by anything else is a `syntax` error. There are no block comments.
- **Identifiers.**
  - Package names, field names, enum value names, method names and parameter names are **lower snake case**: `[a-z][a-z0-9]*(_[a-z0-9]+)*`.
  - Record, enum and service names, and type parameters, are **Pascal case**: `[A-Z][A-Za-z0-9]*`.
  - An identifier is at most 64 bytes.
- **Keywords.** `package`, `use`, `record`, `enum`, `service`, `reserved`, `list`, `map`, `true`, `false`, and every scalar type name below. A keyword is never an identifier.
- **Numbers.** Decimal digits, no sign, no leading zeros (`0` alone is allowed where a number may be 0).
- **Durations** (in annotations only): a number followed by `ms`, `s`, `m`, `h` or `d`, for example `60s`.
- **Strings** (in annotations only): `"…"` on one line, with `\"` and `\\` as the only escapes.

## Grammar

In this notation, `{ x }` is zero or more, `[ x ]` is optional, and quoted text is literal.

```
file        = doc { annotation } package { use } { declaration }
package     = "package" package_name version ";"
version     = number "." number "." number
use         = "use" package_name "." "{" type_name { "," type_name } "}" ";"
declaration = doc { annotation } ( record | enum | service )

record      = "record" type_name [ "<" type_param { "," type_param } ">" ] "{" { field | reserved } "}"
field       = doc number ":" field_name ":" type ";"
enum        = "enum" type_name "{" { value | reserved } "}"
value       = doc number ":" value_name ";"
reserved    = "reserved" number { "," number } ";"
service     = "service" type_name "{" { method } "}"
method      = doc { annotation } method_name "(" [ param { "," param } ] ")" "->" type [ "!" type ] ";"
param       = doc number ":" param_name ":" type

type        = base [ "?" ]
base        = scalar | "list" "<" type ">" | "map" "<" type "," type ">" | type_ref
type_ref    = type_name [ "<" type { "," type } ">" ]
annotation  = "@" annotation_name [ "(" arg { "," arg } ")" ]
arg         = field_name ":" ( number | duration | string | "true" | "false" )
doc         = { doc_comment_line }
```

A trailing comma is not allowed anywhere.

## Types

### Scalars

The names follow DB 23's type system ([CrossDB Storage Format](CrossDB-Storage-Format), the type table), lower-cased (approved by the user on 2026-12-10). Two contract types have their own names, because a contract wants a point in time or a span, not a local wall-clock value: `instant` and `duration`. DB 23's naive `TIMESTAMP` is not a contract type.

| IDL | DB 23 type | C# | Rust |
| -- | -- | -- | -- |
| `boolean` | `BOOLEAN` | `bool` | `bool` |
| `int8`, `int16`, `int32`, `int64` | `INT8` … `INT64` | `sbyte`, `short`, `int`, `long` | `i8`, `i16`, `i32`, `i64` |
| `uint8`, `uint16`, `uint32`, `uint64` | `UINT8` … `UINT64` | `byte`, `ushort`, `uint`, `ulong` | `u8`, `u16`, `u32`, `u64` |
| `float32`, `float64` | `FLOAT32`, `FLOAT64` | `float`, `double` | `f32`, `f64` |
| `decimal(p, s)` | `DECIMAL(p, s)` | `decimal` | `crossdb_types::num::Decimal` |
| `text` | `TEXT` | `string` | `String` |
| `binary` | `BINARY` | `byte[]` | `Vec<u8>` |
| `uuid` | `UUID` | `Guid` | `crossdb_types::uuid::Uuid` |
| `date` | `DATE` | `DateOnly` | `crossdb_types::time::Date` |
| `time` | `TIME` | `TimeOnly` | `crossdb_types::time::Time` |
| `instant` | `TIMESTAMP WITH TIME ZONE`, offset 0 | `DateTimeOffset`, offset 0 | `crossdb_types::time::TimestampTz`, offset 0 |
| `duration` | `INTERVAL DAY TO SECOND` | `TimeSpan` | `crossdb_types::time::IntervalDs` |

- `decimal(p, s)`: precision p from 1 to 28 and scale s from 0 to p (approved by the user on 2026-12-10). DB 23 allows p up to 38, but .NET's `decimal` holds at most 28 or 29 significant digits ([System.Decimal](https://learn.microsoft.com/en-us/dotnet/api/system.decimal)), so a contract may not promise more than both sides can carry.
- `int128`, `int256`, `uint128`, `uint256`, `float16`, `float128` and `float256` are not contract types in format 1: .NET has no built-in type for most of them. They can be added in a later minor format revision.
- Generated Rust uses `crossdb-types`'s value types, so a value has one representation in a contract and in CrossDB (approved by the user on 2026-12-10). `arch/` depends on it by path (`[workspace.metadata.policy] path-workspaces`).

### Composite types

- `T?`: optional. C# uses a nullable type, Rust `Option<T>`. `T??` is a `syntax` error.
- `list<T>`: C# `IReadOnlyList<T>`, Rust `Vec<T>`. `T` may be optional.
- `map<K, V>`: `K` must be `boolean`, an integer type, `text`, `uuid` or `date` (`bad-key-type`). C# `IReadOnlyDictionary<K, V>`, Rust `std::collections::HashMap<K, V>` (approved by the user on 2026-12-10). Neither guarantees an iteration order ([HashMap](https://doc.rust-lang.org/std/collections/struct.HashMap.html), [Dictionary](https://learn.microsoft.com/en-us/dotnet/api/system.collections.generic.dictionary-2)), so code that needs a repeatable order, such as ARCH 7's codec, sorts the keys first. Every allowed key type implements Rust's `Hash` and `Eq`.
- A record, an enum, or a generic record with its type arguments: `Page<Item>`.

### Records

- Each field has a **number** from 1 to 65,535, unique in the record. The number, not the name, identifies the field to ARCH 7's codec, so a field can be renamed without breaking a peer. Reusing a number for a different field would make old and new peers disagree, so a removed field's number is listed in `reserved` and may never be used again.
- A record may take type parameters (`record Page<T>`), used as types inside it. Services, enums and type parameters cannot be generic. Every use of a generic record gives exactly as many type arguments as it declares (`generic-arity`).
- Every type parameter is used by at least one field, since Rust rejects an unused one ([E0392](https://doc.rust-lang.org/error_codes/E0392.html)). A type parameter is never optional, alone or inside a list or map (`T?`, `list<T?>`): for an unconstrained `T`, C#'s `T?` cannot hold null when `T` is a value type ([nullable reference types, generics](https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/builtin-types/nullable-reference-types#generics)). The caller passes an optional type argument instead (`Page<int32?>`). Both are `bad-generic`. Approved by the user on 2026-12-10.
- A record may have no fields (C# `record X();`, Rust `struct X {}`).
- A record may contain itself only inside `list` or `map` (`recursive-type`). Direct or optional self-containment would have no finite size in Rust without a box.

### Enums

- Each value has a number from 1 to 2,147,483,647, unique in the enum, with `reserved` as for fields. 0 is never used, so ARCH 7's codec can treat 0 as "not set".
- An enum has at least one value (`empty-enum`): Rust rejects a `#[repr(u32)]` enum with none ([E0084](https://doc.rust-lang.org/error_codes/E0084.html)). Approved by the user on 2026-12-10.
- C#: an `enum` with those explicit values. Rust: a `#[repr(u32)]` enum with those explicit discriminants.

### Services

- Each method has numbered **parameters**, with the same rules as record fields (approved by the user on 2026-12-10). ARCH 7 sends them as an implicit request record, so a new optional parameter is a compatible change. The generated C# and Rust methods take an ordinary parameter list.
- `-> T` is the result type and is required. `! E` names the error type, a record or enum. With `! E`, the C# method returns `Task<Result<T, E>>` and the Rust method returns `Result<T, E>`. Without it, they return `Task<T>` and `T`.
- With `! E`, neither the result nor the error may be optional, and the error must be a record or an enum (`bad-result`). `Crossdock.Contracts.Result<T, TError>` requires both to be non-null (`where T : notnull`), so "not found" is an error value, as in today's PIM contract. An optional result without an error (`-> Item?`) is allowed. Approved by the user on 2026-12-10.
### Annotations

Format 1 has two annotations. Any other annotation, one in the wrong place, one given twice, or a missing, extra or mistyped argument, is `bad-annotation`.

- `@owner(team: "<word>")` on the package, exactly once: the team that owns the contract. It is written into the generated `service.cxd` as its `owner`, so `<word>` follows that format's word grammar, `[A-Za-z][A-Za-z0-9_-]*` ([ARCH Service Descriptor Format](ARCH-Service-Descriptor-Format#value-types)). Approved by the user on 2026-12-10.
- `@cache(max_age: <duration>)` on a method: a hint that a reply may be reused for that long. The duration is a whole number of seconds (`1500ms` is `bad-annotation`), at least `1s` and at most `1d`.

## Packages and versions

- A file declares exactly one package, and its file name is `<package>.cxi`. Two files with the same package name are a `duplicate-name` error.
- The version is the package's semantic version (major.minor.patch, [semver.org 2.0.0](https://semver.org/spec/v2.0.0.html)). The package version is the only version in the format (approved by the user on 2026-12-10). ARCH 2 adds the test that checks each change against its version bump.
- `use pkg.{A, B};` imports those names from another package. A name is used unqualified, so two imports of the same name, or an import that equals a local name, are `duplicate-name`. An imported name that the other package does not declare is `unknown-type`. Packages may not use each other in a cycle (`use-cycle`).
- `Result` is not declared in any package. It is how a method's `! E` is generated.

## Generated code

Names are converted for each language:

| IDL | C# | Rust |
| -- | -- | -- |
| package `pim` | namespace `Crossdock.Pim.Contracts`; project `src/Crossdock.Pim.Contracts/` | crate `contract-pim` in `arch/contracts/pim/` |
| record, enum, service `ItemCatalog` | `ItemCatalog` (a service becomes the interface `IItemCatalog`) | `ItemCatalog` (a service becomes a trait) |
| field `base_unit_code` | `BaseUnitCode` | `base_unit_code` |
| enum value `item_not_found` | `ItemNotFound` | `ItemNotFound` |
| method `get_many_by_sku` | `GetManyBySkuAsync` | `get_many_by_sku` |
| parameter `max_age` | `maxAge` | `max_age` |

**Names the languages reserve** (approved by the user on 2026-12-10):

- A name that is a keyword in the target language is escaped: Rust `r#type` ([raw identifiers](https://doc.rust-lang.org/reference/identifiers.html#raw-identifiers)), C# `@class` ([verbatim identifiers](https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/tokens/verbatim)). The keyword lists are those of the Rust Reference ([Keywords](https://doc.rust-lang.org/reference/keywords.html), strict and reserved, edition 2024) and the C# reference ([C# keywords](https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/keywords/), the reserved list).
- Generated code names every type it did not declare by its full path (`global::System.Guid`, `::std::vec::Vec`), so a contract type called `Guid` or `Vec` cannot hide a built-in one.
- These names cannot be generated and are `reserved-name`:
  - `self`, `super` and `crate` as a field, parameter or method name, and `Self` as a type name or as an enum value (`self`), since Rust cannot write them as raw identifiers;
  - a record field whose C# property would have the record's name (C# error [CS0542](https://learn.microsoft.com/en-us/dotnet/csharp/misc/cs0542)), or the name of one of the record's type parameters;
  - a record field whose C# property would be a member every C# record or object already has: `EqualityContract`, `Equals`, `GetHashCode`, `ToString`, `PrintMembers`, `Deconstruct`, `Clone`, `GetType`, `MemberwiseClone`, `Finalize` or `ReferenceEquals` ([records](https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/builtin-types/record#value-equality));
  - a method parameter `cancellation_token`, which the generated C# method already has;
  - a declared type named `I` + a service's name in the same package, which is the service's C# interface.
- Two names in one scope that convert to the same name (`a_1` and `a1` both give `A1`) are `duplicate-name`.

**C#** (approved by the user on 2026-12-10; matches the hand-written contracts):

- A record becomes `public sealed record Name(...)`, with positional parameters in field-number order. Each parameter is marked `[property: ContractField(n)]`.
- A service becomes `public interface IName`. Each method is `Task<Result<T, E>> NameAsync(..., CancellationToken cancellationToken = default)`, or `Task<T>` without `! E`.
- `@cache(max_age: …)` becomes `[CacheHint(maxAgeSeconds: …)]` on the method.
- `ContractFieldAttribute` and `CacheHintAttribute` live in `Crossdock.Contracts` (namespace `Crossdock.Contracts.Wire`) until ARCH 2 moves them. `Result<T, TError>` is `Crossdock.Contracts.Result` until ARCH 2 moves it to the Kernel.

**Rust** (approved by the user on 2026-12-10):

- A record becomes `pub struct` with `pub` fields and `#[derive(Debug, Clone, PartialEq)]`.
- An enum becomes `#[repr(u32)] pub enum` with `#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]`.
- A service becomes `pub trait`, with `fn name(&self, ...) -> Result<T, E>`. ARCH 7 and ARCH 8 decide how calls become remote.
- `@cache(max_age: …)` becomes a module-level `pub const <SERVICE>_<METHOD>_CACHE_MAX_AGE_SECONDS: u32`, for example `ITEM_CATALOG_GET_MANY_BY_SKU_CACHE_MAX_AGE_SECONDS`, and a doc line on the method that names it. It is not an associated const, because a trait with one cannot be a trait object ([dyn compatibility](https://doc.rust-lang.org/reference/items/traits.html#dyn-compatibility)). Approved by the user on 2026-12-10.
- One crate per package. It depends on `crossdb-types` and on the crates of the packages it uses, and nothing else.

**Files.** `arch-idlgen generate` writes every file that follows from a package, so nothing kept by hand can drift from its `.cxi` (approved by the user on 2026-12-10). For package `pim`:

| File | Holds |
| -- | -- |
| `src/Crossdock.Pim.Contracts/Crossdock.Pim.Contracts.csproj` | A class library with a `ProjectReference` to `Crossdock.Contracts` and to the project of each package it uses. |
| `src/Crossdock.Pim.Contracts/service.cxd` | `kind: library`, `name: pim-contracts`, the `@owner` team, and `libraries:` listing `contracts` and each used package's library name. |
| `src/Crossdock.Pim.Contracts/Pim.g.cs` | The generated C#. |
| `arch/contracts/pim/Cargo.toml` | Crate `contract-pim`, layer `contract`, with path dependencies on `crossdb-types` and on each used package's crate. |
| `arch/contracts/pim/src/lib.rs` | The package's documentation, `#![forbid(unsafe_code)]`, `#[rustfmt::skip] mod contract;` and `pub use contract::*;`. |
| `arch/contracts/pim/src/contract.rs` | The generated Rust, in the generator's own layout. `#[rustfmt::skip]` keeps `cargo fmt --check` from reformatting it (approved by the user on 2026-12-10). |

A package name with an underscore is joined in Pascal case for C# (`sample_base` gives `Crossdock.SampleBase.Contracts`) and with hyphens for names (`sample-base-contracts`, `contract-sample-base`); its Rust directory keeps the package name (`arch/contracts/sample_base/`).

**Layers.** The contract crates are in a new lowest policy layer, `contract`, below `foundation`, so a contract crate may depend only on other contract crates and on `crossdb-types`, never on ARCH's tooling. `arch-idl` is in `catalog` and `arch-idlgen` in `checks`. Approved by the user on 2026-12-10.

**Every generated file** starts with a header naming the generator, the format version and the source file, and saying not to edit it. `arch-idlgen check` regenerates in memory and fails if any committed file differs, is missing, or is a generated file whose source no longer exists.

## Checks after parsing

`arch-idlgen` reads every file under `contracts/` before it checks references, so a `use` can name any package, and checks that each file is named `<package>.cxi` (`duplicate-name` otherwise names the file and its package). It then checks:

- names are unique within their scope (`duplicate-name`);
- numbers are in range (`bad-number`), unique (`duplicate-number`) and not reserved (`reserved-number`);
- every type name resolves (`unknown-type`), and generic arities match (`generic-arity`);
- map keys (`bad-key-type`), recursion (`recursive-type`) and `use` cycles (`use-cycle`);
- `decimal(p, s)` ranges (`bad-decimal`), annotations (`bad-annotation`) and the version (`bad-version`);
- type parameters (`bad-generic`), empty enums (`empty-enum`), the names above (`reserved-name`) and result and error types (`bad-result`).

## Errors

The checker stops at the first error in a file and reports `path:line:column: code: message`. Lines and columns start at 1, and the column counts bytes. Codes are stable across versions: `encoding`, `too-large`, `line-ending`, `syntax`, `duplicate-name`, `bad-number`, `duplicate-number`, `reserved-number`, `unknown-type`, `generic-arity`, `bad-key-type`, `recursive-type`, `use-cycle`, `bad-decimal`, `bad-annotation`, `bad-version`, `bad-generic`, `empty-enum`, `reserved-name`, `bad-result`.

When a file has more than one error after parsing, the one reported is the one with the smallest position. A number with a leading zero is reported by its context: `bad-version` in the version, `bad-number` for a field, parameter or enum number, `bad-decimal` in `decimal(p, s)`, and `bad-annotation` in a duration.

## Golden files

`arch/crates/arch-idl/golden/idl/v1/`, registered in `arch/formats.txt` so `crossdb-policy formats --root arch` freezes them. Git treats them as binary (`.gitattributes`), so line endings are never converted.

- A golden file's `use` is resolved from `<package>.cxi` in the same directory (approved by the user on 2026-12-10). The file-name rule is checked only for `contracts/`, so a golden case may have any file name.
- Each valid `<name>.cxi` has `<name>.model` (the canonical checked model, one fact per line), and the files the generator writes for it: `<name>.cs`, `<name>.rs` (`contract.rs`), `<name>.lib.rs`, `<name>.csproj`, `<name>.service.cxd` and `<name>.Cargo.toml`. `sample.cxi` uses `sample_base.cxi`, and `wiki-example.cxi` (this page's example) uses `kernel.cxi`. The set includes `sample.cxi`, which uses every construct on this page (approved by the user on 2026-12-10), and `sample-crlf.cxi`, a copy of `sample.cxi` with CRLF line endings. It must read to the same model, and generate the same files as `sample.cxi`, except that its headers name `sample-crlf.cxi`.
- Each invalid `<name>.cxi` has `<name>.error`: the code and `line:column` every reader must report. Every error code on this page is pinned by at least one file.
- `tests/Crossdock.ContractIdl.Tests` compiles the golden `.cs` files against `Crossdock.Contracts` and checks their `[ContractField]` numbers by reflection. `arch/testing/arch-idl-compile` includes the golden `.rs` files as modules and uses them. So the golden output is known to build (approved by the user on 2026-12-10).

## Fuzzing

Under rule 22 (2026-12-10), fuzzing waits until the MVP ships. The fuzz target `contract-idl` (rule 13) is planned for then. It will check that every input is either rejected with one of this page's error codes, or accepted, with the generated code unchanged when its model is written back and read again. Until then `arch/formats.txt` names its ticket, `pending:JAM-1032` (ARCH 7b), which the release gate refuses.

## Versioning

This is format 1. A later format must still read every format-1 golden file to the same model and generate the same code, and must reject every format-1 invalid golden file with the same error code.
