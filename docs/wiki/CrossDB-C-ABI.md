# CrossDB C ABI

_Last updated: 2026-12-14, during JAM-1057 (DB 46b and DB 167a): minor version 1, and CrossQL queries, data changes and `EXPLAIN ANALYZE` through the ABI. Before that 2026-12-12, during JAM-754 (DB 27)._

**Status: minor 0 built (DB 27, JAM-754); minor 1 being built (JAM-1057).** This page is the specification of `c-abi/1`, CrossDB's embedded-mode C interface. It was written before the code (rule 14). The decisions behind minor 0 are numbers 1 to 49 on JAM-754, approved by the user from 2026-12-09 to 2026-12-12, and listed in [`docs/proof/JAM-754.md`](https://github.com/JesterXane/crossdock/blob/main/docs/proof/JAM-754.md). Minor 1's are JAM-1057's decisions 10, 19 to 22 and 25cd to 25cf, approved by the user on 2026-12-13 and 2026-12-14, and listed in `docs/proof/JAM-1057.md`.

CrossDB runs inside the calling process through one shared library, `crossdb.dll` on Windows and `libcrossdb.so` on Linux, built from the crate `crossdb/crates/crossdb-ffi`. Every language that can call C can use it: the C header is `crossdb.h`, and .NET calls it through `LibraryImport` declarations in `src/Crossdock.CrossDb.Native`. All three are generated from one declaration file, `crossdb/crates/crossdb-ffi/abi/crossdb.abi`, by `crossdb-abigen` ([ABI declaration file](#abi-declaration-file)).

The model is SQLite's: one library, linked into the application, with a lock on the data directory, so that two processes never open the same database ([SQLite, "Appropriate Uses"](https://www.sqlite.org/whentouse.html)). What it offers is more than SQLite's: an asynchronous completion queue, zero-copy columnar result batches and the CrossQL result model.

## Contents

- [Conventions](#conventions)
- [Versions](#versions)
- [Handles and threads](#handles-and-threads)
- [Status codes](#status-codes)
- [Errors](#errors)
- [Panics and poisoning](#panics-and-poisoning)
- [Opening a database](#opening-a-database)
- [Statements](#statements)
- [Values and parameters](#values-and-parameters)
- [The completion queue](#the-completion-queue)
- [Result batches](#result-batches)
- [Explain](#explain)
- [Built-in commands](#built-in-commands)
- [Metrics](#metrics)
- [Exports](#exports)
- [ABI declaration file](#abi-declaration-file)
- [Conformance](#conformance)
- [Golden files and the format gate](#golden-files-and-the-format-gate)
- [Version history](#version-history)

## Conventions

- **Names.** Every exported symbol starts with `crossdb_`, every type with `crossdb_` and every constant with `CROSSDB_` (decision 17).
- **Calling convention.** Every export uses the platform's C calling convention: `extern "C"` in Rust, the System V AMD64 or AAPCS64 ABI on Linux, and the Microsoft x64 convention on Windows. The library is built for x86_64 Linux, aarch64 Linux and x86_64 Windows, the platforms `crossdb-sys` supports.
- **Integers.** Fixed-width types only: `uint8_t` to `uint64_t`, `int32_t` and `int64_t` in C, the matching Rust and C# types. `size_t` is never used, so a length is the same width on every platform. Pointers are the platform's width (64 bits on all three).
- **Strings in.** A string argument is a pointer and a `uint64_t` byte length, UTF-8, not NUL-terminated. Invalid UTF-8 is refused with `CROSSDB_INVALID_ARGUMENT`. Inputs are owned by the caller and read only during the call (decision 5).
- **Strings out.** A string the library returns is a pointer and a length into memory the library owns. Each section says how long it stays valid.
- **Structs.** Every struct starts with a `uint32_t size` field, which the caller sets to the size of the struct it was compiled with (decision 9). Fields are naturally aligned and each struct is padded to a multiple of 8 bytes. A reader accepts any size at least as large as the struct's version-1.0 size: it ignores fields past the size it knows, and treats fields past the caller's size as zero. Reserved fields are written as zero; the library refuses a non-zero reserved field with `CROSSDB_INVALID_ARGUMENT`.
- **Out parameters** are written only when the call returns a status that says so. A null out pointer is `CROSSDB_INVALID_ARGUMENT`.

## Versions

`c-abi/1` is the ABI's major version 1. Its minor version started at 0; JAM-1057 adds minor 1 (`CROSSDB_ABI_MINOR` is 1). Minor 1 adds, at the ends of their structs: `crossdb_error_info`'s `pipe_step`, `pipe_step_keyword` and `model` ([Errors](#errors)), and `crossdb_open_options`'s `statement_memory` and `workers` ([Opening a database](#opening-a-database)); and one export, `crossdb_changes` ([Statements](#statements)). A caller built for 1.0 keeps working unchanged: it passes the 1.0 sizes, and the library reads and writes only that many bytes.

- `crossdb_abi_version()` returns `(major << 16) | minor`.
- A caller passes the major and minor version it was compiled against in `crossdb_open_options`. `crossdb_open` refuses a different major version with `CROSSDB_VERSION_MISMATCH`, and the error message names both versions: `this library is C ABI 1.1; the caller was built for 2.0`. A caller built for a newer minor version of the same major is also refused with `CROSSDB_VERSION_MISMATCH`, because it may call exports this library does not have. An older minor is accepted.
- A new minor version only adds: new exports, new struct fields at the end of a struct, new constants, new built-in commands. Nothing in an existing minor version changes or goes away (decision 9). A change that would break that is a new major version, and a new `c-abi` format version with its own section on this page.
- The [golden files](#golden-files-and-the-format-gate) enforce this: each released minor version's declarations are kept, and the current `crossdb.abi` must contain every one of them unchanged.

## Handles and threads

Five opaque handle types (decision 10):

| Handle | Created by | Freed by | Threads |
| -- | -- | -- | -- |
| `crossdb_db` | `crossdb_open` | `crossdb_close` | Shared. Any number of threads may use one database handle at once. |
| `crossdb_conn` | `crossdb_connect` | `crossdb_disconnect` | One thread at a time. A connection may move between threads between calls. |
| `crossdb_stmt` | `crossdb_prepare` | `crossdb_finalize` | Follows its connection: used only by the thread using the connection. |
| `crossdb_reply` | a completion from `crossdb_poll` | `crossdb_reply_release` | Follows its connection. |
| `crossdb_batch` | `crossdb_fetch`, `crossdb_reply_batch`, `crossdb_explain` | `crossdb_batch_release` | Its memory may be read from any thread until it is released. Release is called once, from any thread. |

- **Misuse.** Each connection holds one atomic "in use" flag. Every export that takes a connection, or a statement or reply of that connection, sets the flag on entry and clears it on return. A second thread that finds the flag set gets `CROSSDB_MISUSE`, and the call does nothing (decision 10). Using a handle after freeing it is undefined behaviour, as in every C library; the library does not detect it.
- **One submitter.** Each connection's completion queue has one submitter, the thread using the connection. `crossdb_poll` and `crossdb_wait` are connection calls too.
- **Close order.** `crossdb_close` returns `CROSSDB_MISUSE` while any connection of the database is open. `crossdb_disconnect` returns `CROSSDB_MISUSE` while a submission of the connection is still running or its completion has not been polled. Statements and replies still open are freed by `crossdb_disconnect`. Batches are not: a batch stays readable until it is released, even after its connection and its database are gone, because it owns its memory.
- **The directory lock** (DB 17a) is held until the database handle is closed and every engine file opened through it is dropped. `crossdb_close` drops them all before it returns, so a second process can open the directory as soon as `crossdb_close` returns.

## Status codes

Every export except `crossdb_abi_version` returns a `crossdb_status`, an `int32_t`. The set is small and fixed (decision 4). Zero and positive values are outcomes; negative values are failures.

| Value | Constant | Meaning |
| --: | -- | -- |
| 0 | `CROSSDB_OK` | The call did what it was asked. |
| 1 | `CROSSDB_DONE` | `crossdb_fetch`: the statement has no more batches. |
| 2 | `CROSSDB_TIMEOUT` | `crossdb_wait`: the timeout passed and the queue is still empty. |
| −1 | `CROSSDB_ERROR` | The engine reported an error. Its details are in the [error record](#errors). |
| −2 | `CROSSDB_MISUSE` | The call broke the ABI's rules: two threads on one connection, a call in the wrong state, a close with handles still open. |
| −3 | `CROSSDB_INVALID_ARGUMENT` | An argument is outside what the export accepts: a null pointer, a bad struct size, a non-zero reserved field, invalid UTF-8, an unknown constant. |
| −4 | `CROSSDB_PANIC` | Engine code panicked during this call. The connection, or the database, is now poisoned ([Panics and poisoning](#panics-and-poisoning)). |
| −5 | `CROSSDB_POISONED` | The connection or database was poisoned by an earlier panic. Only freeing it works. |
| −6 | `CROSSDB_IN_USE` | `crossdb_open`: another process holds the data directory. |
| −7 | `CROSSDB_VERSION_MISMATCH` | `crossdb_open`: the caller was built for an ABI version this library cannot serve. |
| −8 | `CROSSDB_QUEUE_FULL` | `crossdb_submit`: the connection already has the maximum number of submissions in flight (`CROSSDB_MAX_IN_FLIGHT`, 1024). |

Every failure also fills the error record, so the caller can always read a code and a message.

## Errors

Details come from an **error record** (decision 4). A database handle and each connection keep one, holding the failure of the last call made through them. A reply keeps one per statement.

```c
typedef struct crossdb_error_info {
    uint32_t size;               /* sizeof(crossdb_error_info) */
    int32_t status;              /* the status the failed call returned */
    uint8_t sqlstate[8];         /* five ASCII characters, then three zero bytes */
    const uint8_t *code;         /* DB 11's stable code name, for example "DirectoryInUse" */
    uint64_t code_len;
    const uint8_t *message;
    uint64_t message_len;
    const uint8_t *crossql_code; /* "CQ-SYN-0001", or null when the error is not a CrossQL one */
    uint64_t crossql_code_len;
    uint32_t span_start_line;    /* CrossQL span; all four are 0 when there is none */
    uint32_t span_start_column;
    uint32_t span_end_line;
    uint32_t span_end_column;
    const crossdb_error_field *fields;  /* key=value details, for example the lock holder's pid */
    uint32_t field_count;
    uint32_t transient;          /* 1 when retrying may succeed (DB 11's transient flag) */
    /* Since 1.1. */
    uint32_t pipe_step;          /* the pipe step the CrossQL error is in: 1 is the first |> step; 0 for none */
    uint32_t reserved2;
    const uint8_t *pipe_step_keyword;   /* that step's name, for example "WHERE"; empty when pipe_step is 0 */
    uint64_t pipe_step_keyword_len;
    const uint8_t *model;        /* "relational", "graph", "document" or "hierarchy"; empty for none */
    uint64_t model_len;
} crossdb_error_info;

typedef struct crossdb_error_field {
    const uint8_t *key;
    uint64_t key_len;
    const uint8_t *value;        /* the value's text */
    uint64_t value_len;
} crossdb_error_field;
```

- `crossdb_db_error(db, &info)`, `crossdb_conn_error(conn, &info)` and `crossdb_reply_error(reply, i, &info)` fill `info`. The pointers in it stay valid until the next call on the same handle, or until the handle is freed.
- **Sizes.** The caller sets `info.size` to the size of the struct it was compiled with: 96 bytes for 1.0, 136 for 1.1. A size smaller than 96 is `CROSSDB_INVALID_ARGUMENT`. The library writes the first `min(info.size, 136)` bytes and sets `size` to the number it wrote, so a 1.0 caller's memory past 96 bytes is never touched, and a 1.1 caller can tell a 1.0 library's record (size 96) from a 1.1 one (decision 10).
- **The pipe step** (JAM-1057 decisions 10 and 25cd). For a CrossQL error with a span, `pipe_step` and `pipe_step_keyword` name the pipe step that holds the span's start, so a caller can say "step 3, FOLLOW" without parsing the text. Steps are counted in the **innermost** pipe that holds the error: the `|>` tokens inside the same parentheses, brackets or braces, before the error, counted from 1. A pipe's source (`FROM`, `VALUES`, `MATCH ON g`, `ADD NODE`) is not a step. When the innermost brackets hold no `|>` before the error (an error in a subquery's source, or in the first hop of a `REACH` repeat unit), the step of the next pipe out is given. An error outside every step, or with no span, has `pipe_step` 0 and an empty keyword. A run-time error carries the span of the part of the text it is about (decision 25dc, [where a run-time error points](CrossDB-CrossQL-Reference#error-model)), so it has a step when that part lies in one. The engine maps each run-time error to a span through the span map that lowering keeps in memory. An error the map can't place carries the whole statement's span.
- **The step's name** (decision 25cd) is one of a closed list, in upper case, with modifiers such as `LEFT`, `OPTIONAL`, `OUTER` and `ALL` left out: `SELECT`, `EXTEND`, `SET`, `DROP`, `RENAME`, `AS`, `WHERE`, `AGGREGATE`, `DISTINCT`, `JOIN`, `UNION`, `INTERSECT`, `EXCEPT`, `RECURSIVE UNION`, `ORDER BY`, `LIMIT`, `TABLESAMPLE`, `WITH`, `PIVOT`, `UNPIVOT`, `MATCH_RECOGNIZE`, `UNNEST`, `ANCESTORS`, `DESCENDANTS`, `ASSERT`, `DESCRIBE`, `IF`, `TEE`, `FORK`, `FINISH`, `CREATE TABLE`, `EXPORT DATA`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `UPSERT`, `MATCH`, `FOLLOW`, `REACH`, `USE`, `ADD NODE`, `CONNECT`, `CHANGE`, `DISCONNECT` and `REMOVE NODE` (the steps of [CrossDB-CrossQL-Reference, "Pipe syntax"](CrossDB-CrossQL-Reference#pipe-syntax) and its graph steps). When the words after `|>` are no step (a syntax error), the keyword is empty and `pipe_step` still counts the step.
- **The model** (decisions 10 and 25ce). `model` is the model the error's CrossQL code belongs to in the [error catalogue](CrossDB-CrossQL-Reference#error-catalogue): `relational`, `graph`, `document` or `hierarchy`, the same words as the bind metrics' `model` attribute. It is empty for a code the catalogue gives no model (`-`) and for an error that is not a CrossQL one.
- After a successful call the record holds `status = CROSSDB_OK` and empty strings.
- `crossdb_db_error` and `crossdb_conn_error` work on a poisoned or failed handle: they are how the caller reads why it was poisoned.
- Batches keep no error record. A failed `crossdb_batch_info`, `crossdb_value_fetch` or `crossdb_value_text` is told by its status alone: `CROSSDB_INVALID_ARGUMENT` for a null pointer, an index past the end or a buffer too small.
- **Codes.** DB 11's registry (`crossdb/errors.txt`, wiki [CrossDB-Error-Codes](CrossDB-Error-Codes)) is the only source of `code`, and `sqlstate` is that code's SQLSTATE (decision 4), except for CrossQL errors, below. DB 27 adds five codes there: `AbiMisuse`, `AbiVersionMismatch`, `ConnectionPoisoned`, `DatabasePoisoned` and `CrossQlError`. `CROSSDB_INVALID_ARGUMENT` uses DB 11's `InvalidArgument`, and `CROSSDB_IN_USE` uses `DirectoryInUse`. A CrossQL error (lex, parse, bind, lower, plan or run) has the DB 11 code `CrossQlError`, also added by DB 27, in the new class `42` (decision 41); its `sqlstate` is the CrossQL code's own (`42601` for a syntax error, `42Z01` for a refused full scan), and `crossql_code` and the span say which rule refused it.
- **The lock holder.** For `CROSSDB_IN_USE`, the fields are the holder record (DB 17a, [CrossDB-Lock-Holder-Format](CrossDB-Lock-Holder-Format)): `pid`, `host`, `mode`, `version` and `started` (RFC 3339 UTC). The message reads `the data directory is in use by PID 4120 on db1 (embedded, crossdb 0.1.0, since 2026-12-09T14:02:11Z)`. When the holder record is missing or unreadable, the fields are absent and the message says so; only the operating system's lock decides.
- **Trace.** An error raised during a call that carried a [trace block](#trace-context) carries that trace context, so DB 11's telemetry links it to the caller's trace.

## Panics and poisoning

A Rust panic must never unwind into the caller: unwinding out of an `extern "C"` function aborts the process ([The Rust Reference, "Behavior considered undefined"](https://doc.rust-lang.org/reference/behavior-considered-undefined.html); [`extern "C-unwind"`](https://doc.rust-lang.org/reference/items/external-blocks.html#abi)). So every export runs its body under `std::panic::catch_unwind` and returns `CROSSDB_PANIC` instead (decision 12).

- **A panic in a connection's own code** poisons that connection: every later call on it returns `CROSSDB_POISONED` with code `ConnectionPoisoned`, except `crossdb_disconnect`, `crossdb_conn_error` and draining the queue (below). Other connections keep working.
- **A panic in shared engine code** poisons the database handle: the in-memory catalog, the storage engine, or anything else every connection shares. Every connection of the database, and the database handle itself, then returns `CROSSDB_POISONED` with code `DatabasePoisoned`, except the free calls. Reopening the directory runs recovery (DB 17), which restores the last committed state.
- Shared code runs inside a guard. A panic while the guard is held poisons the database; any other panic poisons only the connection.
- The panic's message goes into the error record. The panic is also counted ([Metrics](#metrics)) and logged through DB 11's telemetry as `ffi.panic`.
- A worker thread that runs a [submission](#the-completion-queue) catches panics the same way and completes the submission with `CROSSDB_PANIC`.
- **Draining still works** (decision 45). On a poisoned connection or database, `crossdb_poll`, `crossdb_wait` and `crossdb_wait_handle` still deliver the completions already queued, including the one that carries `CROSSDB_PANIC` and the panic's message, and the `crossdb_reply_*` calls, `crossdb_reply_release` included, work on their replies. Every other call refuses as above, `crossdb_submit` included. So every submission's tag is answered.

## Opening a database

```c
typedef struct crossdb_open_options {
    uint32_t size;           /* sizeof(crossdb_open_options) */
    uint16_t abi_major;      /* CROSSDB_ABI_MAJOR, from the header the caller compiled */
    uint16_t abi_minor;      /* CROSSDB_ABI_MINOR */
    uint32_t flags;          /* 0; no flags in 1.0 */
    uint32_t reserved;
    /* Since 1.1. */
    uint64_t statement_memory;  /* bytes one statement may use; 0: a quarter of the buffer pool */
    uint32_t workers;           /* threads a statement runs on; 0: one per available CPU */
    uint32_t reserved2;
} crossdb_open_options;

crossdb_status crossdb_open(const uint8_t *path, uint64_t path_len,
                            const crossdb_open_options *options, crossdb_db **out_db);
```

- `options` is required: a null `options`, or a `size` smaller than the 1.0 struct (16 bytes), is `CROSSDB_INVALID_ARGUMENT`. With a 1.0 size, `statement_memory` and `workers` are 0. The 1.1 struct is 32 bytes.
- **Memory and workers** (JAM-1057 decisions 21 and 25cf). A CrossQL statement's memory comes from the engine's buffer-pool budget (DB 41 decision 8). `statement_memory` caps one statement's grant, in bytes; 0 means a quarter of the buffer pool's budget. `workers` is the number of threads a statement's operators run on; 0 means one per available CPU (Rust's `std::thread::available_parallelism`, or 1 when it is unknown). An operator over its grant spills.
- **The spill directory** (decision 20) is `<path>/spill`, under the data directory's lock. `crossdb_open` empties it of whatever an earlier process left there (the lock means no other process uses it), and creates it if it is missing.
- `crossdb_open` creates the directory if it does not exist, opens its storage in embedded mode (DB 17a's lock, DB 13's self-test) and opens the engine, which runs recovery (DB 17).
- Like `sqlite3_open_v2`, it writes a handle to `*out_db` even when it fails, except for `CROSSDB_INVALID_ARGUMENT` on a null `out_db` ([SQLite, "Opening A New Database Connection"](https://www.sqlite.org/c3ref/open.html)). That handle holds the error record: read it with `crossdb_db_error`, then free it with `crossdb_close`. Every other call on a failed handle returns `CROSSDB_MISUSE`.
- `crossdb_close(db)` takes the engine's shutdown checkpoint, drops every file and releases the directory lock. If the checkpoint fails, `crossdb_close` returns the error and leaves the handle open, with the engine already dropped and the lock released, so the error record can be read; the next `crossdb_close` frees it. Recovery (DB 17) restores the last committed state at the next open.
- The database handle also keeps the **in-memory catalog** (decision 30): a `MemoryCatalog` (DB 46) that CrossQL DDL sent through any of its connections builds. It is not stored, and is gone when the handle is closed. A stored catalog replaces it later without an ABI change.

## Statements

```c
crossdb_status crossdb_prepare(crossdb_conn *conn, uint32_t language,
                               const uint8_t *text, uint64_t text_len, crossdb_stmt **out_stmt);
crossdb_status crossdb_execute(crossdb_stmt *stmt, const crossdb_exec_options *options);
crossdb_status crossdb_fetch(crossdb_stmt *stmt, crossdb_batch **out_batch);
crossdb_status crossdb_finalize(crossdb_stmt *stmt);
```

Statements are generic and frozen in 1.0: prepare, bind, execute and fetch (decision 1).

- **Language** (decision 31): `CROSSDB_LANG_CROSSQL` (1) or `CROSSDB_LANG_COMMAND` (2). Any other value is `CROSSDB_INVALID_ARGUMENT`.
  - **CrossQL** text is parsed and bound against the database's in-memory catalog (DB 35, DB 36), with the connection's session settings. A DDL statement changes the catalog when it executes, and returns no batch. An `EXPLAIN` statement returns its plan ([Explain](#explain)). Prepare reports lex, parse and bind errors with their CrossQL code and span.
  - Since JAM-1057, queries and data changes run: each is lowered to the IR (DB 37), planned under the session's scan policy (DB 46) and run by DB 41's executor, in its own transaction. Their rows live in the database's **row store**. Until DB 18 (JAM-745) provides durable table storage, a database has no row store, and a query or data change is refused at execute with `FeatureNotSupported` (`0A000`); the `mem-rows` Cargo feature, for tests and demos only, gives each database DB 42's in-memory tables instead, lost on close. Transaction control (`START TRANSACTION`, `COMMIT`, …) is refused at execute until DB 25's durable transactions. The refusal has code `CrossQlError`, `crossql_code` `CQ-EXEC-0006`, SQLSTATE `0A000`, the message "not yet supported: transaction control (planned in DB 25)" and the statement's span (decision 25cx). A run-time CrossQL error, such as a division by zero or a key violation, has code `CrossQlError` too, with its own CrossQL code, SQLSTATE and span.
  - A query returns its rows as batches. A data change returns batches only when read steps follow its change step (`… |> UPDATE SET … |> SELECT id`, CrossQL decision 25s); either way, `crossdb_changes` gives the rows it changed.
  - **Named parameters** (decision 22). The ABI binds by number only, so a statement that uses `$name` is refused at execute with `InvalidArgument`, naming the parameter and telling the caller to use `$1`, `$2` or `?`.
  - **Command** text is one of the [built-in commands](#built-in-commands).
- One statement per prepare. CrossQL text with several statements is refused with `InvalidArgument`.
- `crossdb_execute` runs the statement on the calling thread, with the parameters bound at that moment. `crossdb_fetch` then returns its result batches in order: `CROSSDB_OK` and a batch, until `CROSSDB_DONE`. A statement with no result returns `CROSSDB_DONE` at once. Executing again discards the batches not yet fetched. `crossdb_fetch` before the first `crossdb_execute` is `CROSSDB_MISUSE`.
- **Changed rows** (since 1.1; JAM-1057 decision 19). `crossdb_changes(stmt, &n)` writes the number of rows the last `crossdb_execute` of `stmt` inserted, updated or deleted: 0 for a statement that changes nothing, and for a statement not yet executed. Like SQLite's `sqlite3_changes` ([SQLite, "Count The Number Of Rows Modified"](https://www.sqlite.org/c3ref/changes.html)), it counts only the rows the statement itself changed. A null `stmt` or out pointer is `CROSSDB_INVALID_ARGUMENT`.

```c
crossdb_status crossdb_changes(crossdb_stmt *stmt, uint64_t *out_changes);   /* since 1.1 */
```

- `options` may be null, which means no trace context and no flags:

```c
typedef struct crossdb_exec_options {
    uint32_t size;
    uint32_t flags;            /* 0; no flags in 1.0 */
    crossdb_trace trace;       /* the caller's trace context; all zero for none */
} crossdb_exec_options;
```

### Trace context

A call carries the caller's W3C trace context ([Trace Context, Level 1](https://www.w3.org/TR/trace-context/)) as binary fields (decision 29). DB 11 passes `crossdb_diag::trace::TraceContext` explicitly into each entry point, so there is no thread-local state.

```c
typedef struct crossdb_trace {
    uint8_t trace_id[16];      /* all zero: no trace context */
    uint8_t span_id[8];        /* the caller's span, the engine span's parent */
    uint8_t flags;             /* trace-flags; bit 0 is "sampled" */
    uint8_t reserved[7];
} crossdb_trace;
```

The block is 32 bytes. An all-zero `trace_id` means none, and then `span_id` and `flags` must be zero too. A non-zero `trace_id` with an all-zero `span_id` is invalid, as in the W3C format, and is refused with `CROSSDB_INVALID_ARGUMENT`. .NET's `ActivityTraceId.CopyTo` and `ActivitySpanId.CopyTo` write these bytes directly ([ActivityTraceId](https://learn.microsoft.com/en-us/dotnet/api/system.diagnostics.activitytraceid)).

## Values and parameters

Parameters and result values use DB 23's types and encodings ([Values and types](CrossDB-Storage-Format#values-and-types-db-23)): a type is given by its **type descriptor**, and a value by its **`row-record/1` value bytes**.

```c
typedef struct crossdb_value {
    uint32_t size;
    uint32_t is_null;              /* 1: SQL NULL; the bytes are ignored */
    const uint8_t *descriptor;     /* DB 23 type descriptor: the type code and its parameters */
    uint64_t descriptor_len;
    const uint8_t *bytes;          /* the value's row-record/1 value bytes */
    uint64_t bytes_len;
} crossdb_value;

crossdb_status crossdb_bind(crossdb_stmt *stmt, uint32_t index, const crossdb_value *value);
crossdb_status crossdb_bind_text(crossdb_stmt *stmt, uint32_t index,
                                 const uint8_t *descriptor, uint64_t descriptor_len,
                                 const uint8_t *text, uint64_t text_len);
crossdb_status crossdb_clear_bindings(crossdb_stmt *stmt);
```

- `index` counts from 1: `$1` is index 1. A CrossQL `?` parameter takes the next index in text order.
- The value bytes are the fixed-width bytes of [Fixed-width values](CrossDB-Storage-Format#fixed-width-values) (for example 4 little-endian bytes for `INT32`) or the variable-width bytes of [Variable-width values](CrossDB-Storage-Format#variable-width-values) (the UTF-8 bytes of a `TEXT`). The library checks them as the `row-record/1` decoder does, and refuses bad bytes with `InvalidArgument`, naming the parameter and the offset.
- `crossdb_bind_text` binds a value given as its [canonical text](CrossDB-Storage-Format#canonical-text). It is how a C caller binds types C has no native form for: `INT128`, `INT256`, the unsigned 128- and 256-bit integers, `FLOAT16`, `FLOAT128`, `FLOAT256` and `DECIMAL` (decision 35).
- Binding copies the value. The caller's buffers are not read after the call returns.
- A parameter the statement uses but that is not bound fails at execute (or at submit), not at prepare, with `InvalidArgument` naming the parameter: binding happens between the two.

## The completion queue

Each connection has a **completion queue**: rule 18's proven design, as libpq's asynchronous API does it with `PQsocket` (decisions 2 and 3, as amended on 2026-12-09 under rule 22). The caller submits work, the engine runs it on its own threads, and the caller collects completions without blocking, with a blocking wait, or by waiting on an operating-system object from its own event loop.

```c
typedef struct crossdb_submission {
    uint32_t size;
    uint32_t kind;                    /* CROSSDB_SUBMIT_STATEMENT (1) or CROSSDB_SUBMIT_BATCH (2) */
    uint64_t tag;                     /* the caller's value, returned in the completion */
    crossdb_stmt *const *statements;  /* 1 statement for STATEMENT; 1 to 4096 for BATCH */
    uint32_t statement_count;
    uint32_t flags;                   /* BATCH: CROSSDB_SUBMIT_COMMIT (1) commits after the last statement */
    uint32_t target_core;             /* reserved for the ORM's routing (JAM-957): 0 lets the engine decide */
    uint32_t reserved;
    crossdb_trace trace;
} crossdb_submission;

typedef struct crossdb_completion {
    uint32_t size;
    int32_t status;                   /* CROSSDB_OK when every statement succeeded */
    uint64_t tag;
    crossdb_reply *reply;             /* the statements' results; free with crossdb_reply_release */
} crossdb_completion;

crossdb_status crossdb_submit(crossdb_conn *conn, const crossdb_submission *submission);
crossdb_status crossdb_poll(crossdb_conn *conn, crossdb_completion *completions,
                            uint32_t capacity, uint32_t *out_count);
crossdb_status crossdb_wait(crossdb_conn *conn, uint32_t timeout_ms);
crossdb_status crossdb_wait_handle(crossdb_conn *conn, uint64_t *out_handle);
```

- **Two kinds of submission** (decision 11): a single statement, and a statement batch of N statements with an optional commit. Each statement's parameters are copied when it is submitted, so the caller may rebind it at once. A statement may not be in two submissions in flight at once (`CROSSDB_MISUSE`).
- `CROSSDB_SUBMIT_COMMIT` is accepted and has no effect in 1.0: no statement the library runs yet writes inside a transaction, so there is nothing to commit. It takes effect when CrossQL runs writes (DB 167a, JAM-970), with no ABI change.
- `target_core` is reserved and ignored (decision 14). Values other than 0 are accepted and have no effect in 1.0.
- **One completion per submission**, carrying a `crossdb_reply` with one result per statement. Completions arrive in the order their submissions finish, which may differ from the submission order; the `tag` matches them.
- `crossdb_poll` copies up to `capacity` completions into the caller's array and returns at once: `CROSSDB_OK` with `*out_count` set, 0 when there are none.
- `crossdb_wait` blocks until the queue holds at least one completion (`CROSSDB_OK`) or `timeout_ms` passes (`CROSSDB_TIMEOUT`). `0xFFFFFFFF` waits without a timeout.
- `crossdb_wait_handle` returns an operating-system object that is signalled while the queue is non-empty, so a caller can wait in its own event loop without a thread blocked in `crossdb_wait`: an **eventfd** descriptor on Linux, readable while the queue is non-empty ([eventfd(2)](https://man7.org/linux/man-pages/man2/eventfd.2.html)); a manual-reset **event `HANDLE`** on Windows, set while the queue is non-empty ([CreateEventW](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-createeventw)). The library owns the object; the caller only waits on it, never reads, writes, resets or closes it. It is valid until the connection is disconnected.
- **Replies.**

```c
crossdb_status crossdb_reply_count(crossdb_reply *reply, uint32_t *out_count);
crossdb_status crossdb_reply_status(crossdb_reply *reply, uint32_t index, int32_t *out_status);
crossdb_status crossdb_reply_error(crossdb_reply *reply, uint32_t index, crossdb_error_info *out_info);
crossdb_status crossdb_reply_batch(crossdb_reply *reply, uint32_t index, uint32_t batch_index, crossdb_batch **out_batch);
crossdb_status crossdb_reply_release(crossdb_reply *reply);
```

  A reply holds, for each statement, its status, its error record and its result batches. `crossdb_reply_batch` returns batch `batch_index` of statement `index`, or `CROSSDB_DONE` past the last. Each batch it returns is the caller's, to release on its own. In a batch submission, the statements after a failed one are not run and get `CROSSDB_ERROR` with code `InvalidArgument` and the message `not run: statement <n> failed`, and the commit is not done.

## Result batches

A result is a sequence of **batches**: our own columnar format, read in place (decisions 5, 6 and 28). The library owns a batch's memory. The caller reads it directly, with no copy, until it calls `crossdb_batch_release`. Released memory goes back to a per-connection pool, which later batches of that connection reuse.

```c
crossdb_status crossdb_batch_info(crossdb_batch *batch, const crossdb_batch_header **out_header);
crossdb_status crossdb_batch_release(crossdb_batch *batch);
```

The header and everything it points to are valid until the batch is released.

```c
typedef struct crossdb_batch_header {
    uint32_t size;
    uint32_t column_count;
    uint64_t row_count;
    const crossdb_column *columns;      /* column_count entries */
    const crossdb_element *nodes;       /* the batch's NODE table */
    uint64_t node_count;
    const crossdb_element *edges;       /* the batch's EDGE table */
    uint64_t edge_count;
} crossdb_batch_header;

typedef struct crossdb_column {
    uint32_t size;
    uint8_t type_code;                  /* DB 23's type code */
    uint8_t layout;                     /* CROSSDB_LAYOUT_FIXED, _VARIABLE, _ELEMENT or _HANDLE */
    uint8_t reserved8[2];
    uint32_t width;                     /* bytes per value for FIXED (4 for ELEMENT, 8 for HANDLE); 0 for VARIABLE */
    uint32_t reserved;
    const uint8_t *name;                /* UTF-8 */
    uint64_t name_len;
    const uint8_t *descriptor;          /* DB 23 type descriptor, with its parameters (DECIMAL's p and s) */
    uint64_t descriptor_len;
    const uint64_t *validity;           /* ceil(row_count / 64) words; bit r is 1 when row r is NOT NULL */
    const uint8_t *data;                /* the values, 64-byte aligned */
    uint64_t data_len;
    const uint64_t *offsets;            /* VARIABLE: row_count end offsets into data; null otherwise */
    const uint8_t *graph;               /* model metadata (R1): NODE, EDGE, PATH: the graph's name */
    uint64_t graph_len;
    const crossdb_str *labels;          /* NODE, EDGE, PATH: the pattern's labels */
    uint32_t label_count;
    uint32_t reserved2;
    const uint8_t *shape;               /* DOCUMENT: the declared or inferred shape (DB 62); null in 1.0 */
    uint64_t shape_len;
} crossdb_column;

typedef struct crossdb_str { const uint8_t *ptr; uint64_t len; } crossdb_str;

typedef struct crossdb_element {
    uint64_t graph;                     /* graph ID */
    uint32_t label;                     /* element table ID */
    uint32_t reserved;
    const uint8_t *key;                 /* the element's key, as row-key/1 bytes of its key columns */
    uint64_t key_len;
} crossdb_element;
```

- **Validity** is a bitmask in `uint64_t` words, DB 4's bitset layout: bit `r % 64` of word `r / 64`, least significant bit first, is 1 when row `r` has a value. Bits past `row_count` are 0. A NULL row's slot is zero-filled.
- **Layouts:**
  - `CROSSDB_LAYOUT_FIXED` (1): every fixed-width type. `data` holds `row_count` slots of `width` bytes, back to back, each in its [fixed-width bytes](CrossDB-Storage-Format#fixed-width-values): little-endian integers, IEEE bit patterns, `DECIMAL`'s `i128` coefficient (the scale is in the descriptor), the time types in ticks, `UUID` in RFC 9562 order.
  - `CROSSDB_LAYOUT_VARIABLE` (2): every variable-width type except `NODE` and `EDGE`. `offsets[r]` is the end of row `r`'s bytes in `data`, and a row starts where the previous one ended (row 0 at 0). The bytes are the [variable-width bytes](CrossDB-Storage-Format#variable-width-values): UTF-8 for `TEXT`, the document node tree for `DOCUMENT`, `ord-int` codes for `HIERARCHY`, element blocks for `PATH` and the composites.
  - `CROSSDB_LAYOUT_ELEMENT` (3): `NODE` and `EDGE`. Each slot is a `uint32_t` index into the batch's node or edge table, so each element appears once per batch however many rows hold it (R4, R6).
  - `CROSSDB_LAYOUT_HANDLE` (4): a variable-width column whose values are large. Each slot is a `uint64_t` **value handle**, fetched on demand ([Value handles](#value-handles)). In 1.0 a column uses it when any of its values is larger than `CROSSDB_INLINE_LIMIT`, 1 MiB.
- **Model metadata** (R1): a `NODE`, `EDGE` or `PATH` column names its graph and the labels of the pattern that produced it; a `DOCUMENT` column carries its shape, null in 1.0 until DB 62 defines shapes. Columns of other types have them empty.
- **Batch size.** A batch holds at most `CROSSDB_BATCH_ROWS` rows, 4096 in 1.0. A larger result comes as several batches with the same columns.

### Value handles

```c
crossdb_status crossdb_value_fetch(crossdb_batch *batch, uint64_t handle,
                                   const uint8_t **out_bytes, uint64_t *out_len);
```

`crossdb_value_fetch` returns the value's bytes, in the column type's variable-width bytes. They stay valid until the batch is released.

### Canonical text

```c
crossdb_status crossdb_value_text(crossdb_batch *batch, uint32_t column, uint64_t row,
                                  uint8_t *buffer, uint64_t capacity, uint64_t *out_len);
```

`crossdb_value_text` writes a value's [canonical text](CrossDB-Storage-Format#canonical-text) into the caller's buffer and sets `*out_len` to its length. When `capacity` is too small, it writes nothing, sets `*out_len` to the length needed, and returns `CROSSDB_INVALID_ARGUMENT`. A NULL value has length 0 and status `CROSSDB_OK`; the validity bitmask tells NULL from the empty string. This is how a C caller reads the types C holds no native form for (decision 35).

## Explain

```c
crossdb_status crossdb_explain(crossdb_conn *conn, const uint8_t *text, uint64_t text_len,
                               const crossdb_exec_options *options, crossdb_batch **out_batch);
```

Specified by DB 46 (JAM-773, decision 10) and built here (decision 30). `crossdb_explain` binds one CrossQL statement against the database's in-memory catalog, plans it with DB 46's planner, and returns the plan as one ordinary batch of [`crossdb-plan`](CrossDB-Plan-Format) rows of its current version, 3: one column per plan column, in that page's order and types, so 13 columns with `seeks` last. A new plan column is added at the end of the batch within C ABI 1.0, because the ABI's versions cover its declarations, and a reader of the earlier columns reads them unchanged (DB 18, JAM-745, decision 289). It does not run the statement, and the session's scan policy does not refuse it. Preparing `EXPLAIN <statement>` with `CROSSDB_LANG_CROSSQL` returns the same batch through `crossdb_fetch`.

Executing a CrossQL statement whose plan needs a full scan of a permanent table, under the session's default `SCAN POLICY FORBID`, fails with `CQ-PLAN-0001` (SQLSTATE `42Z01`) through the normal error path, before the statement would run.

Since JAM-1057, preparing and executing `EXPLAIN ANALYZE <statement>` runs the statement and returns the same plan rows, with `actual_rows` filled for each node: the total over every run of the node, and NULL for a node that never ran (decisions 4 and 7; [CrossDB-Plan-Format](CrossDB-Plan-Format)). A data change under `EXPLAIN ANALYZE` is applied, as in PostgreSQL, and `crossdb_changes` counts it (decision 2). It is refused with `CQ-PLAN-0001` exactly when the statement alone would be (decision 3). `crossdb_explain` never runs the statement: given `EXPLAIN ANALYZE` text, it returns the plain plan.

## Built-in commands

The statements of `CROSSDB_LANG_COMMAND` (decisions 1 and 31). They exist so that every part of the ABI can be tested before CrossQL runs; they stay afterwards as the ABI's test surface. A command is one line: a name, then arguments separated by single spaces. Names and keywords are lowercase. Parameters are `$1`, `$2`, ….

| Command | Result |
| -- | -- |
| `roundtrip $1 [$2 …]` | One row, one column per parameter: column `p<n>` has the parameter's type and value. Every DB 23 type round-trips through it. |
| `generate <rows> [<batch rows>]` | `<rows>` rows (0 to 10,000,000) of two columns, `id INT64` (1, 2, …) and `label TEXT` (`row-1`, `row-2`, …), in batches of `<batch rows>` (1 to 4096; default 4096). |
| `kinds` | One row with one column of each result-model kind: `doc DOCUMENT`, `place HIERARCHY`, `who NODE`, `link EDGE`, `route PATH`, with the graph name `demo` and labels as model metadata, and a `NODE` value repeated in a second row to show the node table. |
| `large <bytes>` | One row with one `BINARY` column holding `<bytes>` bytes (0 to 268,435,456), so that a value above `CROSSDB_INLINE_LIMIT` comes back by handle. |
| `panic` | Test hook: panics in the connection's own code. |
| `panic shared` | Test hook: panics while holding the shared-code guard, which poisons the database. |
| `sleep <ms>` | Test hook: sleeps on the engine thread for `<ms>` milliseconds (0 to 60,000), then returns no batch. |

The test hooks are built only with the `test-hooks` Cargo feature, which is not a product feature: the library CI tests and the demo use it, and a release build leaves it off. Without it the three hooks fail with `FeatureNotSupported`. An unknown command, a bad argument or a missing parameter fails with `InvalidArgument` at prepare.

## Metrics

DB 27 reports through DB 11's telemetry facade (rule 8, decision 25). In 1.0 the counters are process-wide relaxed atomics, shared by every database in the process. Per-thread counters with plain loads and stores are deferred to the optimization phase (rule 20).

| Metric | Kind | Meaning |
| -- | -- | -- |
| `ffi.handles.open` | gauge, by `kind` | Open handles: database, connection, statement, reply, batch. |
| `ffi.abi.version` | gauge | `crossdb_abi_version()`. |
| `ffi.panics` | counter | Panics caught at an export or on a worker. |
| `ffi.lock.conflicts` | counter | `crossdb_open` calls refused as `CROSSDB_IN_USE`. DB 17a's `storage.in_use` event is counted, not duplicated. |
| `ffi.batches.outstanding` | gauge | Batches not yet released. |
| `ffi.batches.outstanding_bytes` | gauge | Their bytes. |
| `ffi.queue.depth` | gauge | Completions waiting to be polled, over all connections. |
| `ffi.queue.waits` | counter | `crossdb_wait` calls that blocked. |
| `ffi.misuse` | counter | Calls refused as `CROSSDB_MISUSE`. |
| `ffi.poisoned` | counter, by `reason` | Handles poisoned: `connection` or `database`. |
| `ffi.version.refusals` | counter | `crossdb_open` calls refused as `CROSSDB_VERSION_MISMATCH`. |

**CrossQL metrics** (JAM-1057 decision 25cs). Each database also records CrossQL's parse, bind, lowering and planning metrics in its own telemetry ([CrossDB CrossQL Reference, "Plan metrics"](CrossDB-CrossQL-Reference#plan-metrics) and the parse and bind metrics there), each duration by its [`construct`](CrossDB-CrossQL-Reference#construct-attribute). Every stage the ABI runs is recorded: `crossdb_prepare` parses and binds, each execute parses, binds (twice: the first bind finds the statement's parameters), lowers and plans, and `crossdb_explain` does all four. The counts can therefore be higher than the number of statements run. `crossdb_metrics` doesn't list these metrics; DB 11's exporters do (`crates/crossdb-ffi/src/crossql.rs`, test `every_stage_run_is_recorded_by_construct`).

```c
crossdb_status crossdb_metrics(crossdb_db *db, uint8_t *buffer, uint64_t capacity, uint64_t *out_len);
```

`crossdb_metrics` writes the current values as one line of `key=value` pairs separated by single spaces, like the runtime's metrics. It follows `crossdb_value_text`'s buffer rule. The line is:

```
metric=ffi abi.version=<n> handles.open.database=<n> handles.open.connection=<n> handles.open.statement=<n> handles.open.reply=<n> handles.open.batch=<n> panics=<n> lock.conflicts=<n> batches.outstanding=<n> batches.outstanding_bytes=<n> queue.depth=<n> queue.waits=<n> misuse=<n> poisoned.connection=<n> poisoned.database=<n> version.refusals=<n>
```

## Exports

Every export of `c-abi/1`: minor 0's, and `crossdb_changes`, added in minor 1. `crossdb.abi` is the authoritative list; this table gives each one's purpose.

| Export | Purpose |
| -- | -- |
| `crossdb_abi_version` | The library's ABI version. |
| `crossdb_open`, `crossdb_close` | Open and close a database ([Opening a database](#opening-a-database)). |
| `crossdb_db_error` | The database handle's error record. |
| `crossdb_metrics` | The metrics line. |
| `crossdb_connect`, `crossdb_disconnect` | Open and close a connection. |
| `crossdb_conn_error` | The connection's error record. |
| `crossdb_prepare`, `crossdb_finalize` | Create and free a statement. |
| `crossdb_bind`, `crossdb_bind_text`, `crossdb_clear_bindings` | Parameters. |
| `crossdb_execute`, `crossdb_fetch` | Run a statement on the calling thread and read its batches. |
| `crossdb_changes` | The rows the last execute changed (since 1.1). |
| `crossdb_explain` | A statement's plan. |
| `crossdb_submit`, `crossdb_poll`, `crossdb_wait`, `crossdb_wait_handle` | The completion queue. |
| `crossdb_reply_count`, `crossdb_reply_status`, `crossdb_reply_error`, `crossdb_reply_batch`, `crossdb_reply_release` | A completion's results. |
| `crossdb_batch_info`, `crossdb_batch_release`, `crossdb_value_fetch`, `crossdb_value_text` | Result batches. |

## ABI declaration file

`crossdb/crates/crossdb-ffi/abi/crossdb.abi` declares the whole ABI in one place (decisions 13 and 32). `crossdb-abigen` (`crossdb/testing/crossdb-abigen`) reads it and writes:

- `crossdb/crates/crossdb-ffi/include/crossdb.h`, the C header;
- `crossdb/crates/crossdb-ffi/src/abi.rs`, the Rust structs and constants, and compile-time checks that each export's Rust signature matches its declaration;
- `src/Crossdock.CrossDb.Native/CrossDbNative.g.cs`, the C# `LibraryImport` declarations and structs. They keep the C names exactly (`crossdb_open`, `crossdb_trace`, `CROSSDB_OK`), so the C and C# read the same (decision 40); they are `internal`, and the C# driver wraps them. `CrossDbNative.Layout()` returns each struct's size and field offsets in the running .NET, which a test compares with the declared ones.

`crossdb-abigen check` fails if any generated file differs from what `generate` would write. CI runs it.

The syntax is our own, a UTF-8 text format in the style of `service.cxd`, and test-only like the generator (the file is read only at build time; the library never reads it):

```
abi 1.0

const CROSSDB_OK: i32 = 0
const CROSSDB_DONE: i32 = 1

handle crossdb_db

struct crossdb_trace size 32 since 1.0
  trace_id: u8[16]
  span_id: u8[8]
  flags: u8
  reserved: u8[7]

export crossdb_open since 1.0
  in path: utf8
  in options: *const crossdb_open_options
  out out_db: *mut *mut crossdb_db
  returns crossdb_status
```

- The first line is `abi <major>.<minor>`, the version the file declares.
- Then items, each starting at the beginning of a line: `const`, `handle`, `struct` and `export`. Their members are indented by exactly two spaces. `#` starts a comment line. Blank lines separate items.
- `const <NAME>: <type> = <integer>`, where the type is `u8`, `u16`, `u32`, `u64`, `i32` or `i64`.
- `handle <name>` declares an opaque handle type.
- `struct <name> size <bytes> since <major>.<minor>` and one `<field>: <type>` line per field, in order. The types are the integer types, `<integer type>[<n>]`, `*const <T>` and `*mut <T>` (which nest, as in `*const *mut crossdb_stmt`, and point at an integer type, a struct or a handle), `str` (a pointer and a `u64` length as two fields, `<name>` and `<name>_len`), and other structs. The generator computes each field's offset with natural alignment and fails if the total differs from the declared size. A field added in a later minor version carries `since <major>.<minor>` after its type.
- `export <name> since <major>.<minor>`, then one `in`, `inout` or `out` line per parameter, in order, and `returns <type>`. A parameter's type is an integer type, a pointer, `utf8` or `bytes`; structs and handles are passed behind a pointer. `utf8` and `bytes` parameters are a pointer and a `u64` length, two C parameters, and are always `in`. An `out` or `inout` parameter is a `*mut` pointer. The return type is an integer type or `crossdb_status` (an `int32_t`).
- Every name is unique. A `since` later than the file's `abi` line is an error.

## Conformance

The conformance suite is **language-neutral**: one set of cases, run by a C driver and by a C# driver against the same library (decision 16). The cases are written in the CrossQL corpus format, version 2 (decisions 33 and 34, [CrossDB-CrossQL-Corpus-Format](CrossDB-CrossQL-Corpus-Format)), in the `abi` family, in `crossdb/testing/crossdb-crossql-corpus/golden/crossql-corpus/v2/abi-<nn>.cqc`.

- **Each case runs twice:** once through `crossdb_execute` and `crossdb_fetch`, and once through `crossdb_submit`, `crossdb_wait` and `crossdb_poll`. Both must give the expected result.
- **`language`** chooses `CROSSDB_LANG_CROSSQL` or `CROSSDB_LANG_COMMAND`. **`connection <name>`** runs the case on a named connection of the run's one database, opened the first time a case names it, so a case can poison connection `c1` while a later case shows `c2` still working. Cases with no `connection` line use `main`.
- **Values** C has no native form for are written as typed literals of their canonical text, and compared through `crossdb_value_text` (decision 35). Every other value is read from the batch buffers natively.
- **The C driver** is `crossdb/testing/crossdb-abi-conformance`: a Rust test crate that compiles `driver/conformance.c` against the generated `crossdb.h`, with GCC on Linux (`-std=c11 -Wall -Wextra -Werror -pedantic`) and MSVC `cl.exe` on Windows (`/W4 /WX`), links it to the library and runs it on every case. A second C file, `driver/header_check.c`, includes the header alone under the same flags (decision 15).
- **The C# driver** is `ConformanceDriver` in `src/Crossdock.CrossDb.Native`, run in-process by `tests/Crossdock.CrossDb.Native.Tests`. The test builds the library with `cargo build -p crossdb-ffi --features test-hooks` and loads it from the cargo target directory through `NativeLibrary.SetDllImportResolver`, so `dotnet build` never runs cargo (decision 49). These tests carry the xUnit trait `Toolchain=Rust`: CI runs them in the CrossDB job on all three runners, and the .NET job, which has no Rust, leaves them out (decision 48).
- Lifecycle checks that a case can't express run as ordinary tests beside the drivers: the refused major version, `CROSSDB_IN_USE` from a second process, the misuse flag, the wait handle and `panic shared` (which poisons the whole database).

### Conformance protocol

The drivers don't read `.cqc` files (decision 42). The Rust crate `crossdb-abi-conformance` reads them with the corpus reader, turns them into a **step script** that it writes to the driver's standard input, reads the driver's **transcript** from its standard output, and compares it with each case's expected result. So there is one corpus reader and one comparer, and a driver only exercises the ABI.

The step script and the transcript are a test protocol, not a format (decision 43): they are never stored, and the Rust crate and both drivers change together in one commit. Both are UTF-8 lines ending in LF, with fields separated by one space. Bytes are written as lowercase hex, and `-` stands for no bytes.

**A run** is one driver process, one database directory and one mode. The crate makes two runs over every case, mode `execute` (`crossdb_execute` and `crossdb_fetch`) and mode `queue` (`crossdb_submit`, `crossdb_wait`, then `crossdb_poll`, and the reply's batches). Each run opens a fresh directory, so a case that poisons a connection affects only later cases of its own run.

**Step script:**

| Line | Meaning |
| -- | -- |
| `open <path>` | First line. `crossdb_open` with this ABI's version. |
| `mode <execute\|queue>` | Second line. |
| `case <id> <connection>` | Starts a case on the named connection; `crossdb_connect` the first time a name is used. |
| `setup <language> <text>` | A setup statement, run before the case's statement; it must succeed. The crate sends each setup once per run, the first time a case names it in `given`, because the in-memory catalog is shared by the run's database. |
| `prepare <language> <text>` | `crossdb_prepare`; `<language>` is 1 (CrossQL) or 2 (command). |
| `bind <index> <descriptor> <bytes>` | `crossdb_bind` with the value's `row-record/1` bytes. |
| `bindtext <index> <descriptor> <text>` | `crossdb_bind_text` with canonical text: for the decision 35 types. |
| `run` | Runs the statement in the run's mode, prints its transcript, then finalizes it. |
| `close` | Last line. Disconnects every connection, then `crossdb_close`. |

**Transcript:** for each case, `case <id>`, then either one `error` line or the result's batches, then `end`.

| Line | Meaning |
| -- | -- |
| `error <status> <sqlstate> <code> <crossql-code> <span>` | The first failing call's status and its error record (`crossdb_conn_error`, or `crossdb_reply_error` in mode `queue`). `<crossql-code>` and `<span>` (`<line>:<col>-<line>:<col>`) are `-` when the record has none. |
| `batch` | A batch. Then one `column` line per column, then its rows. |
| `row` | Starts a row; one value line per column follows. |
| `column <name> <type-code> <layout> <descriptor> <graph> <labels>` | The column's header fields; `<labels>` is the labels' hex joined by `,`, or `-`. |
| `null` | A NULL value (its validity bit is 0). |
| `value <bytes>` | A value read natively: a `FIXED` slot, a `VARIABLE` range, or a `HANDLE` value through `crossdb_value_fetch`. |
| `element <graph> <label> <key>` | An `ELEMENT` value: its node or edge table entry, the IDs in decimal. |
| `text <text>` | Follows the `value` line of a decision 35 type (`INT128`, `INT256`, `UINT128`, `UINT256`, `FLOAT16`, `FLOAT128`, `FLOAT256`, `DECIMAL`): `crossdb_value_text`. |

**Comparison.** An `expect error` case matches when the transcript's error has the expected SQLSTATE, the expected code (a `CQ-` code against `<crossql-code>`, a DB 11 name against `<code>`) and the expected span (`-` against `-`). An `expect valid` case matches when there is no error and, with a result, the columns' names and types (and graph and labels) are the expected ones in every batch, and the rows, joined across batches, equal the expected rows, in order for `order exact` and as a multiset for `order any`. Values are compared as DB 23 values: the expected value is read as the column type's canonical text, and the transcript's bytes are decoded as `row-record/1` value bytes, except that decision 35 types compare by their `text`. A graph value matches by name through the column's metadata (decision 44): its graph must be the column's graph and its label one of the column's labels, since no catalog maps names to IDs yet; its key must equal the element's key bytes exactly, the expected key encoded as `row-key/1` with one ascending column (a bare integer is `INT64`). A `PATH` compares each element the same way.

## Golden files and the format gate

`c-abi 1` is registered in `crossdb/formats.txt`, owned by `crossdb-ffi`. Its golden directory, `crossdb/crates/crossdb-ffi/golden/c-abi/v1/`, holds one snapshot of `crossdb.abi` per released minor version (`crossdb-1.0.abi`, and `crossdb-1.1.abi` from JAM-1057), listed in `DIGESTS`. The golden check, in `crossdb-golden`, parses each snapshot and the current `crossdb.abi`, and fails if any constant, handle, struct or export of a snapshot is missing from the current file or declared differently. So a minor version can only add. Two things may grow: `CROSSDB_ABI_MINOR`, which is the file's minor version, and the alignment of a struct that no other struct holds by value, so no other layout moves (JAM-1057 decision 25cg). Minor 1 needs the second: `crossdb_open_options` gains a `uint64_t` and so goes from 4-byte to 8-byte alignment, and the library reads it by byte copy whatever its alignment.

The robustness fuzz target of the declaration reader and of the corpus version 2 reader are machinery, deferred under rule 22 to DB 27m (JAM-1011): the registry names them `pending:JAM-1011`.

## Version history

| Version | Since | Change |
| -- | -- | -- |
| `c-abi/1` minor 0 | DB 27 (JAM-754) | First version. |
| `c-abi/1` minor 1 | DB 46b and DB 167a (JAM-1057) | `crossdb_error_info` gains `pipe_step`, `pipe_step_keyword` and `model` (96 to 136 bytes); `crossdb_open_options` gains `statement_memory` and `workers` (16 to 32 bytes); the export `crossdb_changes`. |
