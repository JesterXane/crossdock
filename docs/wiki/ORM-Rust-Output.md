# ORM Rust Output

ORM 5 (JAM-962) generates Rust from a schema file. The crate `orm/crates/orm-codegen` (layer `codegen`) reads a file that ORM 2 to ORM 4 accept (see [ORM Schema Format](ORM-Schema-Format)) and writes one Rust source file. Generated code depends only on `orm/crates/orm-runtime` (layer `runtime`, the lowest), so a crate using the ORM depends on `orm-runtime` and builds with `orm-codegen` (decision 2).

The generated file is source code, not an on-disk or wire format. It is not registered in `orm/formats.txt`; snapshot tests freeze its shape instead (see "Snapshots").

## Using it

A crate generates its code in `build.rs`, into `OUT_DIR` (decision 3):

```
// build.rs, with orm-codegen as a build-dependency
fn main() {
    orm_codegen::build("pim.cxs");   // relative to the crate's directory
}

// src/lib.rs, with orm-runtime as a dependency
pub mod pim {
    include!(concat!(env!("OUT_DIR"), "/pim.rs"));
}
```

- `build` prints `cargo:rerun-if-changed` for the schema file, so the code is generated again only when the file changes.
- It writes `$OUT_DIR/<file stem>.rs`.
- A file ORM 2 to ORM 4 refuse, or one the generator refuses, fails the build with the located error, for example `pim.cxs:10:7: error[rust-name]: result column 1 of query shout has no name: give it one with AS`.
- The checker needs CrossDB's parser, which needs a 4 MiB stack, so `build` runs it on its own thread (`orm_codegen::STACK`).

Other entry points: `generate_source(bytes)` returns the Rust or a `Refusal` (call it on a thread with `STACK` bytes of stack); `generate_file(path)` does that on its own thread. `orm-codegen-demo generate <file.cxs>` prints the Rust for any file.

## What one schema file becomes

Generated code names the runtime `_rt` (`use ::orm_runtime as _rt;` at the top of each generated module). Schema identifiers start with a lower-case letter, so `_rt` and the entities' `_state`, `_dirty` and `_originals` fields can't collide with a generated name.

For each **table** `item`:

| Item | What it is |
| -- | -- |
| `pub struct Item` | The entity: one private field per column, in schema order, plus its state, its dirty bits and its originals. Derives `Debug` and `Clone`. Its doc comment is the table's `///` text. |
| `pub struct ItemOriginals` | The loaded values of a loaded entity's changed columns, one `Option` per non-key column. Allocated, boxed, only on the first change and dropped when every change is reverted (decision 7). |
| `pub enum ItemColumn` | One variant per column, in schema order (`DiscontinuedOn`), with `ALL`, `index()` and `name()`. |
| `impl Item` | `new(all columns)` (state `New`); `from_view(ItemView)` (state `Loaded`); `state()`; `is_changed(ItemColumn)`; `changed()`, the changed columns in schema order; a getter per column; and for each column outside the primary key, `set_x(value)` and `original_x()`. |
| `pub struct ItemView<'b>` | A read-only row borrowed from a batch, with a getter per column (decision 9). |
| `pub mod item` | Typed handles: `TABLE: Table<Item>`, one `Column<Item, T>` per column (`NAME`, `DISCONTINUED_ON`) and one `ForeignKey<Item, Brand>` per foreign key (`FK_ITEM_BRAND_ID`) (decision 11). |

For each **view query** (a query without `returns`) `names`: `pub struct NamesRow<'b>`, with one getter per result column, named after the column. A result column with no name, or two with the same name, is a `rust-name` error; name it with `AS` (decision 21).

One `pub mod queries` holds, for each declared query `items_by_brand`:

- `pub const ITEMS_BY_BRAND: &str`, its run text (the schema-qualified text from its `orm-query/1` signature);
- `pub fn items_by_brand<E: _rt::Execute>(exec: &mut E, params…)`, returning:
  - with `returns item`: `Result<Vec<super::Item>, _rt::QueryError<E::Error>>`, every row materialized as a loaded entity; plus `items_by_brand_views`, which returns the rows as `ItemView`s without materializing them;
  - for a view query: `Result<_rt::Rows<super::NamesRow<'static>, E::Result>, …>`;
  - for `INSERT`, `UPDATE`, `DELETE` and `MERGE`: `Result<u64, …>`, the rows affected.

Functions with more than seven parameters carry `#[allow(clippy::too_many_arguments)]`.

### Naming

Names keep the schema's words, with no renaming (decision 4):

- types are the name in upper camel case: `units_of_measure` becomes `UnitsOfMeasure`, `UnitsOfMeasureView`, `UnitsOfMeasureColumn`; a query `names` gets `NamesRow`;
- functions, fields, getters and modules keep the name; a Rust keyword becomes a raw identifier (`r#type`), and `self`, `super` and `crate`, which can't be raw, become `self_`, `super_` and `crate_`;
- constants are the name in upper case: `ITEMS_BY_BRAND`, `DISCONTINUED_ON`.

Any collision in the output is a `rust-name` error located at the table or query (decision 19). Examples: a table named `queries`, whose handle module would be the queries module; a column `x` beside a column `set_x`, whose getter would be the setter of `x`.

## Type mapping

Decision 5: standard Rust types, and `crossdb-types`' types where std has none, re-exported as `orm_runtime::types`.

| Schema type | Field and parameter type | Entity getter | View getter |
| -- | -- | -- | -- |
| `boolean` | `bool` | `bool` | `bool` |
| `int8` … `int64`, `uint8` … `uint64` | `i8` … `i64`, `u8` … `u64` | by value | by value |
| `int128`, `uint128` | `i128`, `u128` | by value | decoded, by value |
| `int256`, `uint256` | `types::I256`, `types::U256` | by value | decoded, by value |
| `decimal(p, s)` | `types::Decimal` | by value | decoded, by value |
| `float16` | `types::F16` | by value | by value |
| `float32`, `float64` | `f32`, `f64` | by value | by value |
| `float128`, `float256` | `types::F128`, `types::F256` | by value | decoded, by value |
| `text` | `String` (parameter `&str`) | `&str` | `&'b str` |
| `binary` | `Vec<u8>` (parameter `&[u8]`) | `&[u8]` | `&'b [u8]` |
| `date`, `time`, `time with time zone`, `timestamp`, `timestamp with time zone` | `types::Date`, `Time`, `TimeTz`, `Timestamp`, `TimestampTz` | by value | by value |
| `interval year to month`, `interval day to second` | `types::IntervalYm`, `IntervalDs` | by value | by value |
| `uuid` | `types::Uuid` | by value | by value |
| `json` | `String` (parameter `&str`) | `&str` | decoded, `String` |
| `document`, `hierarchy` | `types::Document`, `Hierarchy` (parameter `&T`) | `&T` | decoded, by value |
| `node`, `edge` | `types::GraphElement` (parameter `&GraphElement`) | `&GraphElement` | `&'b GraphElement` |

A nullable column or parameter (`type?`) wraps the type in `Option`. A NULL parameter is passed as `None` and reaches the executor as `Param::Null`.

Kinds DB 41 holds as `row-key/1` bytes (`int256`, `uint256`, `int128`, `uint128`, `decimal`, `float128`, `float256`, `json`, `document`, `hierarchy`) are decoded on each access (decision 15). Their view also has `x_bytes()`, the borrowed bytes, not decoded. `json` and `document` have no `row-key/1` encoding in `crossdb-types` yet (`key.rs:648`), so a batch holding one fails `BatchRef::check`; the ORM waits for DB 41 (JAM-768) to settle how it holds them (decision 22).

## Entities and dirty bits

Decisions 7, 8 and 10.

- An entity made with `new` has state `New`. Its setters record nothing: the whole row is inserted.
- An entity made with `from_view` (every `returns` query) has state `Loaded`. Each setter swaps in the new value, then calls `orm_runtime::track`:
  - on a column's first change, the loaded value moves into `ItemOriginals` and the column's bit is set in `_dirty` (`Bits<N>`, `N` 64-bit words, one bit per column);
  - setting the column back to its loaded value clears the bit and the original; when no bit is left, the originals box is dropped;
  - setting a column to the value it already has records nothing.
- Equality is exact (the `Same` trait): bit patterns for floats, coefficient and scale for decimals, instant and offset for times with time zone. So `1.0` and `1.00`, or `+00:00` and `+01:00` for the same instant, count as changes.
- Primary-key columns have no setters. A new key is a new row.
- `original_x()` is `None` when `x` hasn't changed, else `Some` of the loaded value (`Some(None)` for a nullable column that was NULL).

ORM 8 (planned) reads the dirty bits and originals to write `UPDATE` statements.

## Views and batches

Decisions 1, 17, 18 and 20.

A query's result reaches generated code as batches. `orm_runtime::BatchRef<'b>` borrows one batch in DB 41's layout (JAM-768; up to 2048 rows): per column a slice of values and a validity bitmap (bit `r % 64` of word `r / 64`; 1 is not NULL), the element table for `node` and `edge` columns, and an optional selection vector of live physical rows, ascending. `text`, `binary` and the encoded kinds are 16-byte views: a little-endian `u32` length, then the bytes inline if there are at most 12, else a 4-byte prefix, a buffer index and an offset into that buffer.

`Rows::new` calls `BatchRef::check` on every batch before any getter runs. It refuses, as `QueryError::Shape`, a batch whose column count, column kinds, value counts, validity lengths or selection vector don't fit the row type, and any live non-NULL cell that is out of range: a date or time outside its type's range, a view outside its buffers or with a wrong prefix, `text` that isn't UTF-8, encoded bytes that don't decode, or an element index past the table. Getters then read without checks that can fail, and with no `unsafe`: `text` uses `std::str::from_utf8` again (decision 20).

A view query's rows are lent two levels deep, because a row borrows its batch:

```
let rows = queries::names(&mut exec, "SKU-1", None)?;
for batch in rows.batches() {
    for row in batch.rows() {
        println!("{} {}", row.name(), row.brand());   // &str into the batch's buffers
    }
}
rows.try_for_each(|row| { … ControlFlow::Continue(()) });
```

`Rows` owns the executor's result. `len()` counts live rows in every batch. `into_result()` gives the result back.

## The runtime traits

| Item | What it is |
| -- | -- |
| `Execute` | What runs a prepared run text: `query(text, params) -> Result<Self::Result, Self::Error>` and `change(text, params) -> Result<u64, Self::Error>`. ORM 8 (planned) implements it on CrossDB (decision 6). |
| `ResultSet` | A query's result: `batch_count()` and `batch(i) -> BatchRef`. |
| `RowKind` | A generated row type: its `KINDS` and `row(batch, physical)`. Implemented on the `'static` view type; `Row<'b>` gives it at any lifetime. |
| `Param<'a>` | One parameter: `Null` or a value of each kind, text and bytes borrowed. |
| `QueryError<E>` | `Execute(E)` from the executor, or `Shape(ShapeError)`. |
| `Kind` | One variant per schema type (`Kind::decimal(p, s)` for decimals), with `of(&Type)`, `ty()`, `is_encoded()` and `fits(&ColumnData)`. |
| `Table`, `Column`, `ForeignKey` | The typed handles. `Column::qualified()` is `table.column`. |
| `mem::MemExecutor`, `mem::MemBatch` | An in-memory executor and batch builder for tests and the demo. `MemExecutor` answers registered run texts and records each call. |

## Dynamic queries

ORM 4's builder (see [Dynamic queries](ORM-Schema-Format#dynamic-queries)) takes the handles wherever it takes a name (decisions 11 and 23): each step takes any `orm_query::DynamicName`, which strings and the three handle types implement.

```
let q = Dynamic::from(&checked, pim::item::TABLE)?
    .join(pim::item::FK_ITEM_BRAND_ID)?
    .filter(pim::item::SKU, Cmp::Eq)?
    .select(&[&pim::item::NAME, &pim::brand::NAME])?
    .prepare()?;
```

A handle names the same thing as its string (`item::NAME` is `"item.name"`), so a handle from another schema file is refused like a wrong string. Running a dynamic query joins ORM 8 (planned).

## Layout and snapshots

The generator writes rustfmt's default layout itself, so a build needs no rustfmt (decision 12). It applies rustfmt's default width rules (`max_width` 100, `fn_call_width` 60, `array_width` 60, `struct_lit_width` 18; see rustfmt's [configuration](https://rust-lang.github.io/rustfmt/)), and writes only constructs these rules cover.

`orm/crates/orm-codegen/snapshots/` holds the generated Rust of six schema files: `types.cxs` (one column of every type), orm-query's golden `queries.cxs`, `policies.cxs` and `query-returns-join.cxs`, and `pim.cxs` and `messaging.cxs`. `tests/snapshots.rs` compares each byte for byte and runs `rustfmt --check` on it. `ORM_SNAPSHOT_WRITE=1 cargo test -p orm-codegen` rewrites them for review. The test crate `orm/testing/orm-codegen-compile` generates the same six in its `build.rs` and includes them, so `cargo clippy --workspace -- -D warnings` covers generated code, and its tests run it on `MemExecutor`.

## Errors

| Code | Meaning |
| -- | -- |
| `rust-name` | A name the generated Rust can't hold: any collision in the output (decision 19), a view query's result column with no name or a duplicate name (decision 21), or a column type generated Rust can't hold. |

A file ORM 2 to ORM 4 refuse keeps their codes (see [ORM Schema Format](ORM-Schema-Format#errors)).
