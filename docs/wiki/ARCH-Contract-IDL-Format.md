# ARCH Contract IDL Format

_Last updated: 2026-12-13, during JAM-675 (ARCH 8). Format 1 was approved by the user on 2026-12-10 and amended in place by ARCH 2 on 2026-12-11 (constants, `@command`, the Kernel and the snapshots; see [Versioning](#versioning)). Format 2 (streams) is ARCH 7's, and format 3 (`@batch`) and the location-transparent callers are ARCH 8's._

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
- **Keywords.** `package`, `use`, `record`, `enum`, `service`, `const`, `reserved`, `list`, `map`, `true`, `false`, and every scalar type name below. A keyword is never an identifier.
- **Numbers.** Decimal digits, no sign, no leading zeros (`0` alone is allowed where a number may be 0). Only a constant's value may be negative: a `-` directly before its number.
- **Durations** (in annotations only): a number followed by `ms`, `s`, `m`, `h` or `d`, for example `60s`.
- **Strings** (in annotations and constant values only): `"…"` on one line, with `\"` and `\\` as the only escapes.

## Grammar

In this notation, `{ x }` is zero or more, `[ x ]` is optional, and quoted text is literal.

```
file        = doc { annotation } package { use } { declaration }
package     = "package" package_name version ";"
version     = number "." number "." number
use         = "use" package_name "." "{" type_name { "," type_name } "}" ";"
declaration = doc { annotation } ( record | enum | service ) | const
const       = doc "const" const_name ":" type "=" const_value ";"
const_value = [ "-" ] number | string | "true" | "false"

record      = "record" type_name [ "<" type_param { "," type_param } ">" ] "{" { field | reserved } "}"
field       = doc number ":" field_name ":" type ";"
enum        = "enum" type_name "{" { value | reserved } "}"
value       = doc number ":" value_name ";"
reserved    = "reserved" number { "," number } ";"
service     = "service" type_name "{" { method | const } "}"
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
- With `! E`, neither the result nor the error may be optional, and the error must be a record or an enum (`bad-result`). `Crossdock.Kernel.Result<T, TError>` requires both to be non-null (`where T : notnull`), so "not found" is an error value, as in today's PIM contract. An optional result without an error (`-> Item?`) is allowed. Approved by the user on 2026-12-10.
### Constants

Added to format 1 by ARCH 2 (approved by the user on 2026-12-11). A **constant** is a named value that both languages know at compile time, such as a page size limit.

- `const max_page_size: int32 = 1000;` may appear at package level, among the declarations, or inside a service, among its methods. Its name is lower snake case.
- Its type is `boolean`, an integer type (`int8` … `int64`, `uint8` … `uint64`) or `text`, and is not optional. Its value is `true` or `false`, a number in the type's range (`-` only for signed types), or a string. Anything else is `bad-const`.
- C#: a service constant becomes a constant of the service's interface (`public const int MaxPageSize = 1000;` in `IItemCatalog`). A package constant becomes a constant of a generated static class named after the package, `<Package>Constants` (`PimConstants`).
- Rust: a module-level `pub const`. A service constant is named `<SERVICE>_<NAME>` (`ITEM_CATALOG_MAX_PAGE_SIZE: i32`), as `@cache`'s constants are, because an associated constant would make the trait not dyn-compatible. A package constant is named `<NAME>` (`MAX_PAGE_SIZE`). A `text` constant is a `&str`.
- Names are unique after conversion: a constant may not share its converted name with another constant, method or generated constant of the same scope (`duplicate-name`), and no declaration may be named `<Package>Constants` when the package has constants (`reserved-name`).

### Annotations

Format 1 has three annotations. Any other annotation, one in the wrong place, one given twice, or a missing, extra or mistyped argument, is `bad-annotation`.

- `@owner(team: "<word>")` on the package, exactly once: the team that owns the contract. It is written into the generated `service.cxd` as its `owner`, so `<word>` follows that format's word grammar, `[A-Za-z][A-Za-z0-9_-]*` ([ARCH Service Descriptor Format](ARCH-Service-Descriptor-Format#value-types)). Approved by the user on 2026-12-10.
- `@cache(max_age: <duration>)` on a method: a hint that a reply may be reused for that long. The duration is a whole number of seconds (`1500ms` is `bad-annotation`), at least `1s` and at most `1d`.
- `@command` on a method, with no arguments (added by ARCH 2, approved by the user on 2026-12-11): the method changes state. Its parameter numbered 1 must have the type `IdempotencyKey` declared by package `kernel`, not optional, so every command carries an explicit idempotency key (CLAUDE.md rule 4). Anything else is `bad-command`. ARCH 17 builds the machinery that carries the key across hops.

## Format 2: streams

_Approved by the user in ARCH 7 (JAM-674, decisions 4 and 17 to 20) and built there._

Format 2 adds **streaming methods** for ARCH 7's RPC protocol ([ARCH RPC Format](ARCH-RPC-Format)). A format-2 reader reads every format-1 file to the same model and generates the same code, so a file needs no version marker.

```
method       = doc { annotation } method_name "(" [ params ] ")" "->" result [ "!" type ] ";"
params       = param { "," param } | stream_param
stream_param = doc number ":" param_name ":" "stream" type_ref
result       = type | "stream" type_ref
```

- **`-> stream T`** is a server-streaming method: one request, then zero or more items of `T`.
- **`(1: name: stream T)`** is a client-streaming method: zero or more items of `T`, then one reply.
- **`stream` is a contextual word.** It means a stream only directly before a type in those two places. Everywhere else it is still an identifier, so a format-1 file with a field or parameter named `stream` reads the same. No type can be called `stream`, because types are scalars or Pascal case.
- These are `bad-stream`, a new error code:
  - a client-streaming method with any other parameter, or whose parameter is not numbered 1;
  - a streamed type that is not a record or a generic record with its type arguments (a scalar, list, map, enum, type parameter or optional type);
  - a method that streams both ways. Bidirectional streaming is left for a later format.
- `@cache` on a streaming method is `bad-annotation`.
- A client-streaming method can't be `@command`, since parameter 1 is not an `IdempotencyKey` (`bad-command`). A server-streaming method can be.
- **`! E` on a streaming method:** the error comes before the stream, never part-way through it. A failure part-way through is a transport status ([ARCH RPC Format](ARCH-RPC-Format#status-codes)).

**Generated code for a streaming method:**

| | C# interface | Rust sync trait |
| -- | -- | -- |
| `-> stream T` | `IAsyncEnumerable<T> NameAsync(..., CancellationToken cancellationToken = default)` | `fn name(&self, ...) -> ::std::boxed::Box<dyn ::core::iter::Iterator<Item = T>>` |
| `-> stream T ! E` | `Task<Result<IAsyncEnumerable<T>, E>> NameAsync(...)` | `-> Result<Box<dyn Iterator<Item = T>>, E>` |
| `(1: items: stream T)` | the parameter `IAsyncEnumerable<T> items` | the parameter `items: Box<dyn Iterator<Item = T>>` |

The paths are written in full in generated code, as for every other type. The header of a file generated from a source with a streaming method names format 2; every other source's headers still name format 1, so its generated files are unchanged.

**Snapshots and bumps.** The snapshot prints `stream` where the source has it. A new streaming method is a minor change. Adding or removing `stream` on an existing method is a type change, so it is major.

**Golden files.** `arch/crates/arch-idl/golden/idl/v2/` holds the streaming cases, valid and invalid, with every `bad-stream` case. `golden/idl/v1/` is unchanged and still read. `arch/formats.txt` registers `contract-idl 2`.

## Format 3: batch methods

_Approved by the user in ARCH 8 (JAM-675, decisions 10, 17, 18 and 23) and built there._

Format 3 adds the annotation **`@batch`** for ARCH 8's chatty-interface checks: it marks a method that takes many inputs in one call, so a loop is not needed to call it. A format-3 reader reads every format-1 and format-2 file to the same model and generates the same code, so a file needs no version marker. Formats 1 and 2 refuse `@batch` as `bad-annotation`.

- **`@batch`**, on a method, with no arguments. The method must be unary (no `stream` on either side) and have at least one parameter whose type is `list<T>` or `map<K, V>` (optional or not). Anything else, and `@batch` given twice, is `bad-annotation`. `@batch` may be combined with `@cache` and `@command`.
- **Bumps.** Adding or removing `@batch` is a minor change, like `@cache`. The snapshot prints `@batch` where the source has it, so a snapshot of a package that uses it is a format-3 file.
- **Generated code.** C#: `[BatchApi]` on the interface method. `BatchApiAttribute` is hand-written in the Kernel, beside `CacheHintAttribute` and `CommandAttribute` (decision 23, with its reason in `contracts/kernel.changes`). Rust: `pub const <SERVICE>_<METHOD>_IS_BATCH: bool = true;` and a doc line on the trait method that names it, as for `@command`; the wire package's client, `Local` and caller methods carry the doc line `Batch API (\`@batch\`): exempt from the chatty-interface check.`, which `arch-chatty` reads ([Location transparency](#location-transparency-arch-8)). The header of a file generated from a source that uses `@batch` names format 3; every other source's headers are unchanged.
- **Golden files.** `arch/crates/arch-idl/golden/idl/v3/` holds the `@batch` cases, valid and invalid. `golden/idl/v1/` and `golden/idl/v2/` are unchanged and still read. `arch/formats.txt` registers `contract-idl 3`.

## Wire packages (ARCH 7)

_Approved by the user in ARCH 7 (JAM-674, decisions 5, 7, 9, 17, 21, 23, 47 to 52 and 55) and built there._

`arch-idlgen generate` also writes a **wire package** for every contract package: the cxw codec ([ARCH RPC Format](ARCH-RPC-Format)), the async server binding and the typed client. It is separate from the contract package, so the contract package's generated files stay as format 1 defines them, and a project that only needs the types doesn't take the RPC code.

| File | Holds |
| -- | -- |
| `arch/contracts/pim-wire/Cargo.toml` | Crate `contract-pim-wire`, layer `foundation` (decision 23), with path dependencies on `contract-pim`, `arch-wire`, `arch-json`, `crossdb-types` and, for each package `pim` uses, both its contract crate and its wire crate (the generated codecs name the used package's types and their codecs) |
| `arch/contracts/pim-wire/src/lib.rs` | `#![forbid(unsafe_code)]`, `#[rustfmt::skip] mod wire;` and `pub use wire::*;` |
| `arch/contracts/pim-wire/src/wire.rs` | For each record, a codec value implementing `arch_wire::RecordCodec` (decision 28), and for each enum, `arch_wire::WireEnum`; together they give cxw and the JSON mapping. For each service, an async server trait, `ItemCatalogServer`, the dispatch that `arch-rpc` calls, `ItemCatalogService<S>`, and a typed client, `ItemCatalogClient<C>`, over any `arch_wire::Channel` ([Rust wire API](#rust-wire-api)). |
| `src/Crossdock.Pim.Contracts.Wire/Crossdock.Pim.Contracts.Wire.csproj` | A class library with `ProjectReference`s to `Crossdock.Pim.Contracts`, to `Crossdock.Rpc` and to each used package's wire project |
| `src/Crossdock.Pim.Contracts.Wire/service.cxd` | `kind: wire`, `name: pim-wire`, `context: pim`, the `@owner` team, and `libraries:` listing `pim-contracts`, `rpc` and each used package's wire package |
| `src/Crossdock.Pim.Contracts.Wire/Pim.Wire.g.cs` | The C# codec for every record and enum, a client class implementing `IItemCatalog` over HTTP/2, and an ASP.NET Core endpoint binding that serves any `IItemCatalog` |

- **The Kernel** gets `contract-kernel-wire` (`arch/contracts/kernel-wire/`) and `Crossdock.Kernel.Wire` (`src/Crossdock.Kernel.Wire/`). Its `service.cxd` has the kind `kernel-wire` (decision 55), with `name: kernel-wire` and no context: it uses only the Kernel and libraries (`kernel`, `rpc`), and wire packages, services and hosts may use it. See [ARCH Service Descriptor Format](ARCH-Service-Descriptor-Format).
- **Hand-written code.** The shared code is hand-written: `arch/crates/arch-wire` (layer `foundation`, beside `arch-json`, which its JSON mapping uses (decision 23): the cxw primitives, the codec values, `CallContext`, the `Channel` and `Call` traits, `ItemSink`, `ItemStream` and the `Service` trait) and `src/Crossdock.Rpc` (`kind: library`: the same for C#, on .NET's `HttpClient` and ASP.NET Core).
- **The new kind `wire`** (decision 21) uses the Kernel, contract packages, Chassis libraries and other wire packages, and holds no business logic. Services and hosts may use it. See [ARCH Service Descriptor Format](ARCH-Service-Descriptor-Format).
- **Checking.** `arch-idlgen check` checks the wire packages as it checks the contract packages. A wire package has no snapshot of its own: its surface follows from its contract package's.
- **Tests** (decisions 32 and 53). `tools/arch-idlgen/snapshots/wire/` holds the wire code generated from the rpc/v1 golden contracts: for `sample.cxi` and `kernel.cxi`, the Rust and the C# (`<pkg>.contract.cs`, `<pkg>.wire.cs` and the project files); for `sample-next.cxi` (sample 1.1.0), the Rust only. `ARCH_SNAPSHOT_WRITE=1 cargo test -p arch-idlgen` rewrites them.
  - `testing/arch-wire-compile` compiles the Rust and runs every rpc/v1 golden file through it: its bytes and JSON must equal the reference codec's (`testing/arch-wire-ref`, decision 25). `testing/arch-wire-compile-next` compiles the 1.1.0 code, which `arch-rpc-demo` uses.
  - `tests/Crossdock.Rpc.Tests` compiles the C# and runs the same golden files through it (`Golden.cs`): every value case round-trips through cxw and JSON, every reply goes through the generated client and dispatch, each skip case reads as the older reader must, and every `bad-` case is refused with its code. It also runs the generated client and dispatch over Kestrel (`Transport.cs`) and against the Rust demo, both ways (`CrossLanguage.cs`).

### Rust wire API

_Approved by the user in ARCH 7 (decisions 33 to 36) and built there._

For `service Catalog` of package `sample`, `wire.rs` holds the items below. Futures are not `Send`: crossdb-rt runs each core's tasks on that core (decision 33).

```rust
#[allow(async_fn_in_trait)]
pub trait CatalogServer {
    // unary, `! E`: CallError<E> (decision 34)
    async fn get(&self, ctx: &CallContext, id: Uuid) -> Result<Money, CallError<CatalogError>>;
    // unary, no `! E`: Failure
    async fn find(&self, ctx: &CallContext, name: String, limit: Option<i32>) -> Result<Option<Money>, Failure>;
    // server streaming: the handler sends into a sink (decision 35)
    async fn watch(&self, ctx: &CallContext, name: String, items: &mut ItemSink<'_, Money>) -> Result<(), Failure>;
    // server streaming with `! E`: the head is sent before the first item (decision 36)
    async fn follow(&self, ctx: &CallContext, name: String, items: &mut ItemSink<'_, Money>) -> Result<(), CallError<CatalogError>>;
    // client streaming: the handler reads a stream
    async fn upload(&self, ctx: &CallContext, items: ItemStream<'_, Money>) -> Result<i64, Failure>;
}

pub struct CatalogService<S>(pub S);              // impl<S: CatalogServer> arch_wire::Service
pub struct CatalogClient<C> { /* channel */ }     // impl<C: arch_wire::Channel>

impl<C: Channel> CatalogClient<C> {
    pub fn new(channel: C) -> Self;
    pub async fn get(&self, ctx: &CallContext, id: Uuid) -> Result<Money, CallError<CatalogError>>;
    pub async fn watch<'c>(&'c self, ctx: &'c CallContext, name: String) -> Result<ItemStream<'c, Money>, Failure>;
    pub async fn follow<'c>(&'c self, ctx: &'c CallContext, name: String) -> Result<ItemStream<'c, Money>, CallError<CatalogError>>;
    pub async fn upload<'c>(&'c self, ctx: &'c CallContext) -> Result<ClientStream<'c, Money, i64>, Failure>;
}
```

A method's parameters come in field-number order, as in the contract trait. `arch-wire` holds the shared types:

| Type | What it is |
| -- | -- |
| `CallError<E>` | `Contract(E)` or `Status(Failure)`; `From<Failure>`, so `?` works on a `Failure` (decision 34) |
| `Failure` | A gRPC status and message ([Status codes](ARCH-RPC-Format#status-codes)) |
| `CallContext` | The deadline (on the runtime's monotonic clock, `Duration` since it started), the cancellation signal `Cancel` and the `Metadata`. `CallContext::new()`, `with_deadline`, `with_metadata`. A handler passes its own `ctx` to the calls it makes, so its deadline and cancellation carry on to them. |
| `Metadata` | `traceparent: Option<TraceParent>`, `identity: Option<Vec<u8>>`, `idempotency_key: Option<Uuid>`, `priority: Priority`, with the header parsers and writers of [Metadata](ARCH-RPC-Format#metadata), so both ends share them |
| `Cancel` | A one-shot signal: `is_cancelled()`, `cancelled().await`, and `fire()` for the transport |
| `Channel` | The client side of a transport: `start(CallStart { path, ctx, idempotency_key })` opens a call. `arch-rpc` implements it on HTTP/2; a test can implement it in memory. A command's client sets `idempotency_key` from parameter 1, never from `ctx`. |
| `Call` | One open call, at either end: `send(message)`, `close()` (the end of this side's messages), and `recv()`, which gives the peer's next message, `None` at its end, or the `Failure` the call ended with. Messages are cxw records; the transport frames them. |
| `ItemSink<'c, T>` | Sends items: `send(&mut self, item).await`, which waits for HTTP/2 flow control. For a `! E` method it sends the success head before the first item. |
| `ItemStream<'c, T>` | Reads items: `next(&mut self).await -> Option<Result<T, Failure>>` |
| `ClientStream<'c, T, R>` | A client-streaming call: `items()` gives its `ItemSink`; `finish(self).await` ends the items and reads the reply, `Result<R, Failure>`. For a `! E` method, `R` is `Result<T, E>` and `finish_checked` gives `Result<T, CallError<E>>`. |
| `Service` | What `arch-rpc` routes to: `methods()`, the path, kind and `@command` flag of each method, `call(index, ctx, &mut dyn Call)`, and `call_json(index, ctx, body)` for the JSON debug mode, which gives a `JsonOutcome` (`Value`, `ContractError` or `Failed`). |

The generated dispatch does what the format requires of a server: exactly one request message for unary and server-streaming calls (otherwise status 13), `INVALID_ARGUMENT` for a request that doesn't decode or a command whose `idempotency-key` header is missing or differs from parameter 1, the reply record or the stream head, and `INTERNAL` for a reply the codec refuses to write or a `! E` error returned after items were sent. Deadlines and cancellation are `arch-rpc`'s: it fires `Cancel` and drops the handler's future.

### C# wire API

For `service Catalog` of package `sample`, `Sample.Wire.g.cs` (namespace `Crossdock.Sample.Contracts.Wire`) holds:

| Item | What it is |
| -- | -- |
| `<Record>Codec` | The cxw and JSON codec of a record, an `IRecordCodec<T>`. A plain record's codec is a singleton, `Instance`; a generic record's takes one `IArg<P>` per type parameter, for example `new PageCodec<Money>(...)`. |
| `<Enum>Codec` | A static class whose `Instance` is the enum's `EnumCodec` (its numbers and lower snake case names). |
| `Catalog<Method>Request` | The request record of each method (its parameters, by field number) and its codec. A client-streaming method has none. |
| `CatalogClient(IRpcChannel channel)` | Implements `ICatalog`: each method builds the request record, opens a call and reads the reply. |
| `CatalogDispatch` | `IRpcDispatch<ICatalog>`: the method table and the server side of each method, cxw and JSON. `CatalogDispatch.Instance`. |
| `CatalogEndpoints.MapCatalog()` | An `IEndpointRouteBuilder` extension: `POST /sample.Catalog/<method>` for each method. Each call resolves `ICatalog` from the request's services (decision 52). |

`src/Crossdock.Rpc` holds the shared code:
- `RpcChannel`, the HTTP/2 client: one `SocketsHttpHandler`, with HTTP/2 required, over a base address or a caller's `HttpMessageInvoker`.
- `RpcEndpoints`, the ASP.NET Core binding.
- `RpcScope`, an `AsyncLocal` deadline and `RpcMetadata` that a call sends and a handler runs in (decision 49).
- `RpcException`, a transport failure with its `Status` and `Detail`.

How failures surface (decision 51):
- A contract error is a `Result<T, E>`'s error.
- A transport failure is an `RpcException`.
- Cancelling the caller's `CancellationToken` throws `OperationCanceledException`.
- A handler that throws anything other than an `RpcException` ends the call with `INTERNAL`, "the handler threw an exception", and the exception is logged.

What differs from the Rust side:
- **Unknown paths.** Only a service's own paths are mapped, so a request for another path gets ASP.NET Core's 404, which a gRPC client reads as `UNIMPLEMENTED`. Rust's `arch-rpc` answers it Trailers-Only with status 12.
- **Identity.** The client sends `crossdock-identity` only as visible ASCII (0x21 to 0x7E): .NET's header values are strings, not bytes (`src/Crossdock.Rpc/RpcChannel.cs`). Any other identity is `INVALID_ARGUMENT` before the call is sent.
- **Unlistened streams.** A caller that never enumerates a server stream should dispose its enumerator; otherwise the call stays open until its deadline.
- **`-> T? ! E`** can't be generated: `Result<T, TError>` constrains `T` to `notnull`. The contract generator has this limit for every method of that form, not only on the wire.

### Location transparency (ARCH 8)

_Approved by the user in ARCH 8 (JAM-675, decisions 1, 2, 6, 7, 9, 11, 13 to 16, 20 to 22 and 34 to 37) and built there._

Calling code uses the contract and never knows whether the callee runs in the same process, in another process over HTTP/2, or (C# calling Rust) as a native library loaded into the .NET process. The wire package adds, for each service:

| | C# | Rust |
| -- | -- | -- |
| In-process adapter | `CatalogLocal(ICatalog implementation, RpcLocalOptions options)`, or `CatalogLocal(RpcLocalTarget<ICatalog> target, RpcLocalOptions options)`: implements `ICatalog` | `CatalogLocal<S: CatalogServer>`: the client's method signatures |
| One caller type | `ICatalog` itself: the client, `CatalogLocal` and the native client all implement it | `CatalogCaller<C: Channel, S: CatalogServer>`, an enum of `Remote(CatalogClient<C>)` and `Local(CatalogLocal<S>)` with the client's method signatures (decision 22) |
| Registration | `services.AddCatalog(RpcBindings bindings)`: registers `ICatalog`, scoped, as the binding says; `services.AddCatalogImplementation<TImplementation>()` registers the implementation a local binding calls (a keyed scoped service, key `RpcLocal.ImplementationKey`); `CatalogRegistration.ServiceName` is the service's name in the table | `Bindings::catalog(&self, ...)`: gives the `CatalogCaller` the binding says |

**The in-process adapter** (decision 2) calls the implementation directly, but runs what a remote call runs around it:
- the minimum budget and an expired deadline fail the call with `DEADLINE_EXCEEDED` before the implementation runs ([Deadlines](ARCH-RPC-Format#deadlines-and-cancellation));
- the callee runs in the caller's call context: the deadline, cancellation and metadata, with the actor and correlation ID set in a new DI scope in C# (decision 13);
- a command's `idempotency-key` is set from parameter 1, as the client sends it;
- a deadline that passes while the implementation runs cancels its token and fails the call with `DEADLINE_EXCEEDED`, as the server does (C#);
- a streaming method's items are cxw messages on every path, so its `Local` method runs the generated client over an in-process channel (`LocalChannel` in Rust) that drives the handler in the caller's task, one message at a time: the handler's next item waits until the caller has read the last one, so an endless stream is read lazily.

**Strict mode** (`StrictMode` in C#, `strict` in Rust; off by default, on in test hosts, decision 21) also writes the request and the reply through the cxw codec and reads them back, so a value that would not survive the wire fails in-process too, and counts calls per method within one call context (one inbound call: a handler's `CallContext` or `RpcScope`, or a scope a test opens; a nested handler on the callee side has its own count; decision 25): a method that is not `@batch`, called a second time in the same context, fails with `FAILED_PRECONDITION` and the message `chatty call: <path> called twice in one call context` (decision 9).

**Chatty-interface checks at build time** (decisions 7, 9, 14, 15 and 34 to 36). Strict mode catches a repeated call when a test runs it. Two static checks catch a call to a contract method inside a loop before anything runs. A `@batch` method is exempt from both.

- **C#: the analyzer `Crossdock.Rpc.Analyzers`** (decisions 7 and 14).
  - **CXRPC001** (error) is reported on a call to a contract method inside a loop. Its message is `chatty call: <Service>.<Method> is called inside a loop; use a @batch method`.
  - A contract method is a method of an interface that `arch-idlgen` generated (marked `[GeneratedCode("arch-idlgen", …)]`), or a class method that implements one, such as the generated client, `<Service>Local` and the native client. A method whose interface method carries `[BatchApi]` is exempt, and so is a call on the object itself (`GetAsync(…)`, `this.GetAsync(…)` or `base.GetAsync(…)`): an implementation calling its own method is never a remote call. A method group passed to a LINQ method (`skus.Select(catalog.GetBySkuAsync)`) counts as a call.
  - The loop is found by walking the call's syntax ancestors up to the enclosing member or local function. A lambda inside a loop counts. These count as a loop:
    - a `for` loop's body, condition and incrementors;
    - the body of `foreach` or `await foreach`, but not its collection expression;
    - the body and condition of `while` and `do`;
    - a lambda passed to a method of `System.Linq.Enumerable`, `System.Linq.Queryable` or `System.Linq.AsyncEnumerable`.
  - **CXRPC002** (error) is reported on two things: a `[SuppressMessage("Crossdock.Rpc", "CXRPC001")]` whose `Justification` is missing or blank, and a `#pragma warning disable CXRPC001`. An allowed call site gives its reason in the `Justification` (decision 36).
  - Every C# project gets the analyzer, except the analyzer and its tests (decision 34). A ProjectReference does not pass an analyzer on to the projects that use it, so the reference can't come from the wire packages. Instead, the root `Directory.Build.props` holds the analyzer reference (decision 37):

    ```xml
    <ProjectReference Include="$(MSBuildThisFileDirectory)src/Crossdock.Rpc.Analyzers/Crossdock.Rpc.Analyzers.csproj"
                      OutputItemType="Analyzer" ReferenceOutputAssembly="false" />
    ```

    `arch-msbuild` reads exactly that `$(MSBuildThisFileDirectory)` prefix, resolved against the folder of the file that declares it, and `arch-fitness` counts a reference with `OutputItemType="Analyzer"` and `ReferenceOutputAssembly="false"` as a build tool, not a dependency, so no `service.cxd` lists it. `src/Crossdock.Rpc.Analyzers` and `tests/Crossdock.Rpc.Analyzers.Tests` have their own `Directory.Build.props` without it: MSBuild imports only the nearest one ([Customize your build by folder](https://learn.microsoft.com/en-us/visualstudio/msbuild/customize-by-directory)), so no `Condition` is needed. NuGet restore and build order work as for any ProjectReference, in single-project builds too.
  - Tests: `tests/Crossdock.Rpc.Analyzers.Tests` drives the analyzer through `CSharpCompilation`.
- **Rust: `arch-chatty`** (`arch/tools/arch-chatty`; `cargo run -p arch-chatty -- check --root ..`, decisions 9, 15 and 35). It is a source checker with the standard library only, and has no type information, so it matches by name and await.
  - **Generated methods.** It reads the `pub async fn` methods of the `impl` blocks of every `<Service>Client`, `<Service>Local` and `<Service>Caller` in the crates under `arch/contracts/` whose package name ends in `-wire`. It leaves out the methods whose doc comment reads `Batch API (\`@batch\`): exempt from the chatty-interface check.`
  - **Checked crates.** It checks every `.rs` file of each `arch/` workspace member that lists one of those wire crates in `[dependencies]`, `[dev-dependencies]` or `[build-dependencies]`. The wire crates themselves are not checked.
  - **Loops.** These count as a loop:
    - the body of `for`;
    - the condition and body of `while` and `while let`;
    - the body of `loop`;
    - a closure passed to one of `Iterator`'s methods that take a closure: `all`, `any`, `filter`, `filter_map`, `find`, `find_map`, `flat_map`, `fold`, `for_each`, `inspect`, `map`, `map_while`, `max_by`, `max_by_key`, `min_by`, `min_by_key`, `partition`, `position`, `reduce`, `rposition`, `scan`, `skip_while`, `take_while`, `try_fold` and `try_for_each`.
  - **Findings.** A call `.name(…)` to one of the generated methods inside a loop is a finding when its future is awaited or collected:
    - it is followed by `.await`;
    - it is the argument of `push`, `push_back`, `insert` or `extend`;
    - it is the closure's final expression in an iterator closure.

    A method of the same name that is not awaited or collected, such as `HashMap::get`, is not flagged.
  - **Allowing a call.** The comment `// arch-chatty: allow <reason>` allows the call below it, in the same statement: there may be lines between the comment and the method name (rustfmt can split a call over several lines), but none holding a `;`, `{` or `}` (decision 36). An allow comment with no reason is itself a finding.
  - **Output and exit codes.** Each finding is printed as `FAIL [chatty] <file>:<line>: …`, and `--github` also prints GitHub annotations. Exit code 0 means no findings, 1 means findings, 2 means a usage or I/O error.

**Bindings** (decision 11): a table from service name (the `.cxi` package and service, for example `pim.ItemCatalog`) to one binding:
- `local`: the in-process adapter over the implementation registered in the same host;
- `remote <address>`: the generated client over HTTP/2 to that address (the loopback in monolith mode);
- `native <library path>` (C# only, decision 1): the generated client over a native channel to a Rust service loaded from that library ([ARCH RPC FFI Format](ARCH-RPC-FFI-Format)).

In C#, `RpcBindings` (in `Crossdock.Rpc`) has `Local(service)`, `Remote(service, address, options)` and `Native(service, libraryPath)`, and `LocalOptions` for every in-process adapter. `AddCatalog` reads the table when the host's services are registered: a service with no binding, or a native binding with no native transport registered, throws `RpcBindingException` there. A local binding resolves `CatalogLocal` over `RpcLocalTarget<ICatalog>.Scoped`: each call runs in a new DI scope, where the keyed implementation is resolved and the call's actor and correlation ID are set. A remote or native binding gives the generated client over one channel per host, disposed with the host's services.

**The actor link** (decisions 13 and 31). `Crossdock.Rpc` defines `IRpcActorLink` (`Read(services)` and `Apply(services, actor)`) and knows no change log. `Crossdock.Infrastructure` implements it over its scoped `ActorContext` (`ActorContextRpcLink`, registered by `AddChangeLog`). An outgoing call, from a client registered by `Add<Service>` or from the in-process adapter, sends the caller scope's actor and correlation ID where the `RpcScope` in force carries none; the server binding and the in-process adapter give an incoming call's actor and correlation ID to `Apply` on the call's own scope before the handler runs, so the callee's change-log rows name the caller's actor and correlation ID.

In Rust, `Bindings::catalog(local, options, connect)` (the generated `CatalogBinding` trait; `Bindings` is defined in `arch-wire` and re-exported by `arch-rpc`, because the generated wire packages that read it sit on the foundation layer) takes a function that gives the implementation for a local binding and one that connects a remote binding's address. A service with no binding, or a remote address that can't be connected, is a startup error. ARCH 9 will fill the table from the topology manifest, and ARCH 11 will replace fixed addresses with discovery.


## Packages and versions

- A file declares exactly one package, and its file name is `<package>.cxi`. Two files with the same package name are a `duplicate-name` error.
- The version is the package's semantic version (major.minor.patch, [semver.org 2.0.0](https://semver.org/spec/v2.0.0.html)). The package version is the only version in the format (approved by the user on 2026-12-10). `arch-idlgen check` grades each change against its version bump ([Snapshots and version bumps](#snapshots-and-version-bumps)).
- The package named `kernel` is the **Kernel**: the few types every context shares (ARCH 2). It is generated into `Crossdock.Kernel`, not `Crossdock.Kernel.Contracts` (see [Generated code](#generated-code)), and its types are fixed by a test ([Kernel](#the-kernel)).
- `use pkg.{A, B};` imports those names from another package. A name is used unqualified, so two imports of the same name, or an import that equals a local name, are `duplicate-name`. An imported name that the other package does not declare is `unknown-type`. Packages may not use each other in a cycle (`use-cycle`).
- `Result` is not declared in any package. It is how a method's `! E` is generated: `Crossdock.Kernel.Result<T, TError>` in C#, `std::result::Result` in Rust.

## Generated code

Names are converted for each language:

| IDL | C# | Rust |
| -- | -- | -- |
| package `pim` | namespace `Crossdock.Pim.Contracts`; project `src/Crossdock.Pim.Contracts/` | crate `contract-pim` in `arch/contracts/pim/` |
| package `kernel` | namespace `Crossdock.Kernel`; project `src/Crossdock.Kernel/` | crate `contract-kernel` in `arch/contracts/kernel/` |
| constant `max_page_size` | `MaxPageSize` | `MAX_PAGE_SIZE` (in a service: `ITEM_CATALOG_MAX_PAGE_SIZE`) |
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
- `@cache(max_age: …)` becomes `[CacheHint(maxAgeSeconds: …)]` on the method, `@command` becomes `[Command]`, and `@batch` (format 3) becomes `[BatchApi]`.
- Every generated record, enum, interface and constants class carries .NET's [`[GeneratedCode("arch-idlgen", "1")]`](https://learn.microsoft.com/en-us/dotnet/api/system.codedom.compiler.generatedcodeattribute), so a test can tell generated types from hand-written ones by reflection (approved by the user on 2026-12-11).
- `Result<T, TError>`, `ContractFieldAttribute`, `CacheHintAttribute` and `CommandAttribute` are hand-written in the Kernel project, namespace `Crossdock.Kernel` (ARCH 2, approved by the user on 2026-12-11).
- A project may hold hand-written `.cs` files beside its generated file, for C# that the IDL cannot express. They are part of the package's public surface and of its C# snapshot ([Snapshots and version bumps](#snapshots-and-version-bumps)).

**Rust** (approved by the user on 2026-12-10):

- A record becomes `pub struct` with `pub` fields and `#[derive(Debug, Clone, PartialEq)]`.
- An enum becomes `#[repr(u32)] pub enum` with `#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]`.
- A service becomes `pub trait`, with `fn name(&self, ...) -> Result<T, E>`. ARCH 7 and ARCH 8 decide how calls become remote.
- `@cache(max_age: …)` becomes a module-level `pub const <SERVICE>_<METHOD>_CACHE_MAX_AGE_SECONDS: u32`, for example `ITEM_CATALOG_GET_MANY_BY_SKU_CACHE_MAX_AGE_SECONDS`, and a doc line on the method that names it. It is not an associated const, because a trait with one cannot be a trait object ([dyn compatibility](https://doc.rust-lang.org/reference/items/traits.html#dyn-compatibility)). Approved by the user on 2026-12-10.
- `@command` becomes `pub const <SERVICE>_<METHOD>_IS_COMMAND: bool = true;` and a doc line on the method that names it (approved by the user on 2026-12-11).
- One crate per package. It depends on `crossdb-types` and on the crates of the packages it uses, and nothing else.

**Files.** `arch-idlgen generate` writes every file that follows from a package, so nothing kept by hand can drift from its `.cxi` (approved by the user on 2026-12-10). For package `pim`:

| File | Holds |
| -- | -- |
| `src/Crossdock.Pim.Contracts/Crossdock.Pim.Contracts.csproj` | A class library with a `ProjectReference` to `Crossdock.Kernel` and to the project of each other package it uses. The Kernel's own project has none. |
| `src/Crossdock.Pim.Contracts/service.cxd` | `kind: contracts`, `name: pim-contracts`, `context: pim`, the `@owner` team, and `libraries:` listing `kernel` and each other used package's name. The Kernel's is `kind: kernel`, `name: kernel`, with no `libraries` ([ARCH Service Descriptor Format](ARCH-Service-Descriptor-Format)). |
| `src/Crossdock.Pim.Contracts/Pim.g.cs` | The generated C#. |
| `arch/contracts/pim/Cargo.toml` | Crate `contract-pim`, layer `contract`, with path dependencies on `crossdb-types` and on each used package's crate. |
| `arch/contracts/pim/src/lib.rs` | The package's documentation, `#![forbid(unsafe_code)]`, `#[rustfmt::skip] mod contract;` and `pub use contract::*;`. |
| `arch/contracts/pim/src/contract.rs` | The generated Rust, in the generator's own layout. `#[rustfmt::skip]` keeps `cargo fmt --check` from reformatting it (approved by the user on 2026-12-10). |

A package name with an underscore is joined in Pascal case for C# (`sample_base` gives `Crossdock.SampleBase.Contracts`) and with hyphens for names (`sample-base-contracts`, `contract-sample-base`); its Rust directory keeps the package name (`arch/contracts/sample_base/`). The Kernel's files are `src/Crossdock.Kernel/Crossdock.Kernel.csproj`, `src/Crossdock.Kernel/Kernel.g.cs` and `src/Crossdock.Kernel/service.cxd`.

**Layers.** The contract crates are in a new lowest policy layer, `contract`, below `foundation`, so a contract crate may depend only on other contract crates and on `crossdb-types`, never on ARCH's tooling. `arch-idl` is in `catalog` and `arch-idlgen` in `checks`. Approved by the user on 2026-12-10.

**Every generated file** starts with a header naming the generator, the format version (the lowest one that reads the source: 2 if it has a streaming method, otherwise 1) and the source file, and saying not to edit it. `arch-idlgen check` regenerates in memory and fails if any committed file differs, is missing, or is a generated file whose source no longer exists.

## The Kernel

The Kernel is the package `kernel` (`contracts/kernel.cxi`): the small set of types that every context shares. A shared kernel couples everyone who uses it, so it is kept tiny and changes rarely (ARCH 2, approved by the user on 2026-12-11).

- **Types.** `Error<C>` (a code and a message), `Page<T>` (keyset paging with an opaque cursor), `Money` (an amount with scale 4 and an [ISO 4217](https://www.iso.org/iso-4217-currency-codes.html) alphabetic currency code), `Quantity` (a value with scale 6 and a [UN/ECE Recommendation 20](https://unece.org/trade/uncefact/cl-recommendations) unit code) and `IdempotencyKey` (a UUID), generated; and `Result<T, TError>`, `ContractFieldAttribute`, `CacheHintAttribute` and `CommandAttribute`, hand-written in `src/Crossdock.Kernel/`.
- **No business types.** Typed IDs (`ItemId`) and every other business type belong to their context's package. A .NET test holds the Kernel's exact list of public types and fails when a type is added or removed, so a new Kernel type is a reviewed change to that test.
- **Every change has a reason.** `contracts/kernel.changes` holds one block per Kernel version, newest first:

  ```
  ## 1.0.0 (2026-12-11)

  The first Kernel (ARCH 2, JAM-669): ...
  ```

  The heading is `## <major>.<minor>.<patch> (<YYYY-MM-DD>)`, and the paragraph after it, up to the next heading, is the reason, which may not be empty. `arch-idlgen check` fails unless there is a block for `kernel.cxi`'s version and the versions are in strictly descending order.

## Snapshots and version bumps

A package's **public surface** is its checked model plus the public C# of its hand-written files. Each package keeps a committed snapshot of it, and CI fails when the surface changes without the right version bump (ARCH 2, approved by the user on 2026-12-11).

**The IDL snapshot**, `contracts/<package>.api`, is the package as it was last released, printed as canonical `.cxi`. It is itself a `.cxi` file that `arch-idl` reads, of the lowest format that holds it (1, or 2 with streams, or 3 with `@batch`):

- the header comment `// Snapshot of contracts/<package>.cxi, written by arch-idlgen snapshot. Do not edit.`, then the package's doc comment, `@owner`, `package` line and `use` lines in source order;
- then the package constants, then the records, enums and services, each group in source order and each item preceded by its doc comment; in a service, its constants before its methods; fields, values, parameters and reserved numbers in source order; one constant or declaration per block, with a blank line between blocks;
- two-space indentation, one field, value, constant or method per line, a single space around `:`, `->`, `!` and `=`, and no comments other than doc comments.

`arch-idlgen snapshot` writes it. `arch-idlgen check` reads it, compares it with the live `.cxi` member by member (records by name, fields and parameters by number, enum values by number, methods and constants by name), and finds the smallest bump the difference needs:

| Bump | Changes |
| -- | -- |
| **major** | removing a record, enum, service, method, constant, field, parameter or enum value; renumbering; changing a type; renaming anything (the generated names are the C# and Rust API); adding a required (non-optional) field or parameter; adding or removing `@command`; changing a constant's value; removing a reserved number, which would let it be reused |
| **minor** | adding a record, enum, service, method, constant, optional field or parameter, or enum value; adding, changing or removing `@cache`; adding or removing `@batch` (format 3) |
| **patch** | doc comments; adding a reserved number (approved by the user on 2026-12-11) |

With no difference, the version must equal the snapshot's. With a difference, it must be exactly the next version of the needed size: from `1.2.3`, `2.0.0` (major), `1.3.0` (minor) or `1.2.4` (patch). `@owner` and `use` lines are not part of the surface. A package with no snapshot fails `check` until `arch-idlgen snapshot` writes one. Each failure names the package, the bump it needs and the first change that needs it.

**The C# snapshot**, `contracts/<package>.cs.api`, lists the public surface of the package's hand-written `.cs` files: every public type without `[GeneratedCode]` and each of its public members, one per line, sorted by ordinal comparison. The first line is `version <major>.<minor>.<patch>`, the package version when it was written. A .NET test builds the list by reflection and fails when it differs from the file, unless the file's version is older than the package's, which shows that the package was bumped. `CROSSDOCK_SNAPSHOT_WRITE=1` rewrites the file. The Chassis library `Crossdock.Wire`, which has no `.cxi`, has the same test with `src/Crossdock.Wire/wire.cs.api` and no version line: any change to it fails until the file is rewritten and reviewed.

## Checks after parsing

`arch-idlgen` reads every file under `contracts/` before it checks references, so a `use` can name any package, and checks that each file is named `<package>.cxi` (`duplicate-name` otherwise names the file and its package). It then checks:

- names are unique within their scope (`duplicate-name`);
- numbers are in range (`bad-number`), unique (`duplicate-number`) and not reserved (`reserved-number`);
- every type name resolves (`unknown-type`), and generic arities match (`generic-arity`);
- map keys (`bad-key-type`), recursion (`recursive-type`) and `use` cycles (`use-cycle`);
- `decimal(p, s)` ranges (`bad-decimal`), annotations (`bad-annotation`) and the version (`bad-version`);
- type parameters (`bad-generic`), empty enums (`empty-enum`), the names above (`reserved-name`) and result and error types (`bad-result`);
- `@command`'s idempotency key (`bad-command`) and constants' types and values (`bad-const`).

## Errors

The checker stops at the first error in a file and reports `path:line:column: code: message`. Lines and columns start at 1, and the column counts bytes. Codes are stable across versions: `encoding`, `too-large`, `line-ending`, `syntax`, `duplicate-name`, `bad-number`, `duplicate-number`, `reserved-number`, `unknown-type`, `generic-arity`, `bad-key-type`, `recursive-type`, `use-cycle`, `bad-decimal`, `bad-annotation`, `bad-version`, `bad-generic`, `empty-enum`, `reserved-name`, `bad-result`, `bad-command`, `bad-const`, `bad-stream`. `bad-command` and `bad-const` were added by ARCH 2 (approved by the user on 2026-12-11), and `bad-stream` by format 2 (ARCH 7).

When a file has more than one error after parsing, the one reported is the one with the smallest position. A number with a leading zero is reported by its context: `bad-version` in the version, `bad-number` for a field, parameter or enum number, `bad-decimal` in `decimal(p, s)`, `bad-annotation` in a duration, and `bad-const` in a constant's value.

## Golden files

`arch/crates/arch-idl/golden/idl/v1/`, registered in `arch/formats.txt` so `crossdb-policy formats --root arch` freezes them. Git treats them as binary (`.gitattributes`), so line endings are never converted.

- A golden file's `use` is resolved from `<package>.cxi` in the same directory (approved by the user on 2026-12-10). The file-name rule is checked only for `contracts/`, so a golden case may have any file name.
- Each valid `<name>.cxi` has `<name>.model` (the canonical checked model, one fact per line), and the files the generator writes for it: `<name>.cs`, `<name>.rs` (`contract.rs`), `<name>.lib.rs`, `<name>.csproj`, `<name>.service.cxd` and `<name>.Cargo.toml`. `sample.cxi` uses `sample_base.cxi`, and `wiki-example.cxi` (this page's example) uses `kernel.cxi`. The set includes `sample.cxi`, which uses every construct on this page (approved by the user on 2026-12-10), and `sample-crlf.cxi`, a copy of `sample.cxi` with CRLF line endings. It must read to the same model, and generate the same files as `sample.cxi`, except that its headers name `sample-crlf.cxi`.
- Each invalid `<name>.cxi` has `<name>.error`: the code and `line:column` every reader must report. Every error code on this page is pinned by at least one file.
- `tests/Crossdock.ContractIdl.Tests` compiles the golden `.cs` files against `Crossdock.Kernel` and checks their `[ContractField]` numbers by reflection. `arch/testing/arch-idl-compile` includes the golden `.rs` files as modules and uses them; the golden `sample_base.rs` and `kernel.rs` are compiled by `arch-idl-compile-base` and `arch-idl-compile-kernel`, which it depends on under the generated crates' names (`contract-sample-base`, `contract-kernel`). So the golden output is known to build (approved by the user on 2026-12-10).

## Fuzzing

Under rule 22 (2026-12-10), fuzzing waits until the MVP ships. The fuzz target `contract-idl` (rule 13) is planned for then. It will check that every input is either rejected with one of this page's error codes, or accepted, with the generated code unchanged when its model is written back and read again. Until then `arch/formats.txt` names its ticket, `pending:JAM-1032` (ARCH 7b), which the release gate refuses.

## Versioning

This is format 1. A later format must still read every format-1 golden file to the same model and generate the same code, and must reject every format-1 invalid golden file with the same error code.

**Amendment of 2026-12-11 (ARCH 2, JAM-669).** Format 1 was amended in place once, as an exception to rule 14's freeze that the user approved, because nothing outside this repository used it yet. The amendment added constants, `@command`, the `bad-command` and `bad-const` codes, the Kernel's naming, the `Crossdock.Kernel` references, the `[GeneratedCode]` and `[Command]` attributes, and the `kind: contracts` and `kind: kernel` descriptors. The golden files of `golden/idl/v1/` that it changed were rewritten in the same pull request, together with their `DIGESTS` lines. From this amendment on, the freeze applies as for every other format.
