# ARCH RPC FFI Format

_Last updated: 2026-12-14, during JAM-675 (ARCH 8). Approved by the user in ARCH 8 (decisions 1, 8, 27 to 30, 32 and 33) and built there, in Rust (`arch/crates/arch-rpc-ffi`) and C# (`src/Crossdock.Rpc.Native`)._

This page specifies `rpc-ffi`, version 1: the C ABI through which a .NET process calls a Rust service loaded into it as a native library. It is ARCH 8's **native** binding ([ARCH Contract IDL Format](ARCH-Contract-IDL-Format#location-transparency-arch-8)). The other two bindings are in-process (`Local`) and remote over HTTP/2 ([ARCH RPC Format](ARCH-RPC-Format)).

The ABI carries the RPC format's calls unchanged: the same paths, the same cxw messages, the same metadata, deadlines and status codes. Only the transport differs: function calls and a completion queue instead of HTTP/2 streams. So one generated C# client, `ItemCatalogClient`, works over either transport. It sees an `IRpcChannel`: `RpcChannel` for HTTP/2, `NativeRpcChannel` for this ABI.

Rule 14 applies: this page comes before the code, and the declaration snapshots in `arch/crates/arch-rpc-ffi/golden/rpc-ffi/v1/` must be kept by every later minor version. Rule 15 applies to every `unsafe` block on both sides.

## Contents

- [Conventions](#conventions)
- [Versions](#versions)
- [Packaging](#packaging)
- [Handles and threads](#handles-and-threads)
- [Status codes](#status-codes)
- [Errors](#errors)
- [Panics and poisoning](#panics-and-poisoning)
- [Opening a host](#opening-a-host)
- [Calls](#calls)
- [The completion queue](#the-completion-queue)
- [Exports](#exports)
- [Declarations](#declarations)
- [Golden files](#golden-files)
- [Version history](#version-history)

## Conventions

These are the conventions of DB 27's C ABI ([CrossDB C ABI](CrossDB-C-ABI#conventions)), with this ABI's own prefix:

- **Names.** Every exported symbol and type starts with `archrpc_`, every constant with `ARCHRPC_` (decision 30).
- **Calling convention.** The platform's C convention (`extern "C"` in Rust), on x86_64 Linux, aarch64 Linux and x86_64 Windows.
- **Integers.** Fixed-width types only. `size_t` is never used; a length is a `uint64_t`.
- **Bytes and strings in.** A pointer and a `uint64_t` length. The caller owns them; the library copies what it keeps before the call returns. Text is UTF-8, not NUL-terminated; invalid UTF-8 is `ARCHRPC_INVALID_ARGUMENT`.
- **Bytes out.** A pointer and a length into memory the library owns, valid for as long as the section says.
- **Structs.** Each starts with `uint32_t size`, set by the caller to the size it was compiled with. Fields are naturally aligned, structs are padded to a multiple of 8 bytes, and a reader accepts any size at least the version-1.0 size. Reserved fields are zero; a non-zero reserved field is `ARCHRPC_INVALID_ARGUMENT`.
- **Out parameters** are written only when the status says so. A null out pointer is `ARCHRPC_INVALID_ARGUMENT`.

## Versions

`rpc-ffi/1` is major version 1; its minor version starts at 0.

- `archrpc_abi_version()` returns `(major << 16) | minor`.
- `archrpc_open` refuses a caller built for another major version, or for a newer minor version of the same major, with `ARCHRPC_VERSION_MISMATCH`, and the message names both: `this library is RPC FFI 1.0; the caller was built for 1.1`. An older minor is accepted.
- A new minor version only adds exports, struct fields at the end and constants. Anything else is a new major version and a new section here.

## Packaging

`arch-rpc-ffi` is a Rust library crate that holds the whole ABI, generic over `arch_wire::Service` (decision 27). A service becomes a native library through a small `cdylib` crate whose source is one macro call:

```rust
arch_rpc_ffi::export!(contract_pim_wire::ItemCatalogService(arch_rpc_demo::pim::Catalog));
```

The macro defines every export of this page for that one service's dispatch. Such a crate has no `unsafe` of its own and declares `#![forbid(unsafe_code)]`: the exports' `unsafe` code is in `arch-rpc-ffi`. The library's file name is the crate's (`libarch_rpc_demo_native.so` on Linux, `arch_rpc_demo_native.dll` on Windows). Two such crates exist: `arch/demos/arch-rpc-demo-native` (PIM's `ItemCatalog`, above) and `arch/demos/arch-rpc-demo-sample-native` (the golden sample `Catalog` 1.0 server), which the C# tests in `tests/Crossdock.Rpc.Native.Tests` load side by side. The C# binding names the file ([Bindings](ARCH-Contract-IDL-Format#location-transparency-arch-8)) and loads it with .NET's `NativeLibrary`.

## Handles and threads

| Handle | Created by | Freed by | Threads |
| -- | -- | -- | -- |
| `archrpc_host` | `archrpc_open` | `archrpc_close` | Shared. Any thread may start calls on it. One thread at a time may drain its queue. |
| `archrpc_call` | `archrpc_call_start` | `archrpc_call_release` | One thread at a time. A call may move between threads between calls. |

- **Misuse.** Each call handle, and each host's queue, holds one atomic "in use" flag, set on entry and cleared on return. A second thread that finds it set gets `ARCHRPC_MISUSE`, and the export does nothing.
- **The service's threads.** The host runs the service on its own crossdb-rt runtime, started by `archrpc_open`. The caller's threads never run handler code.
- **Close order.** `archrpc_close` returns `ARCHRPC_MISUSE` while any call of the host is unreleased. `archrpc_call_release` on a call that has not ended cancels it first; its remaining completions are still delivered, and the end completion is the last one that names it.

## Status codes

Every export except `archrpc_abi_version` returns an `archrpc_status`, an `int32_t`. These are the ABI's outcomes. A call's own outcome is a gRPC status code, carried in its end completion ([Calls](#calls)).

| Value | Constant | Meaning |
| --: | -- | -- |
| 0 | `ARCHRPC_OK` | The export did what it was asked. |
| 2 | `ARCHRPC_TIMEOUT` | `archrpc_wait`: the timeout passed and the queue is still empty. |
| −1 | `ARCHRPC_ERROR` | `archrpc_open`: the operating system refused a resource the host needs (its runtime thread, its wait handle, its timers), or the service's constructor panicked. The message names the cause (decision 32). |
| −2 | `ARCHRPC_MISUSE` | Two threads on one handle, a call in the wrong state, a close with calls still unreleased. |
| −3 | `ARCHRPC_INVALID_ARGUMENT` | A null pointer, a bad struct size, a non-zero reserved field, invalid UTF-8, an unknown constant, a message over the 4 MiB limit. |
| −4 | `ARCHRPC_PANIC` | Library code panicked during this export. The host is now poisoned. |
| −5 | `ARCHRPC_POISONED` | The host was poisoned by an earlier panic. Only draining, releasing and closing work. |
| −7 | `ARCHRPC_VERSION_MISMATCH` | `archrpc_open`: the caller was built for an ABI version this library cannot serve. |
| −8 | `ARCHRPC_QUEUE_FULL` | `archrpc_call_start`: the host already has `ARCHRPC_MAX_IN_FLIGHT` (1024) calls unreleased. |

The values match DB 27's codes of the same name (`ARCHRPC_ERROR` matches `CROSSDB_ERROR`); −6 is not used.

## Errors

A host keeps an error record with the failure of the last export called on it from the current thread:

```c
typedef struct archrpc_error_info {
    uint32_t size;
    int32_t status;              /* the status the failed export returned */
    const uint8_t *message;
    uint64_t message_len;
} archrpc_error_info;

archrpc_status archrpc_host_error(archrpc_host *host, archrpc_error_info *out_info);
```

The message stays valid until the next export the same thread calls on the host. Every export but `archrpc_host_error` clears the thread's record when it starts, so after a success the record reads status 0 with an empty message. `archrpc_host_error` works on a poisoned host: it is how the caller reads why.

**Open failures.** A failed `archrpc_open` has no host to keep its record in. `archrpc_host_error` with a null `host` reads the calling thread's last `archrpc_open` outcome instead, valid until that thread's next `archrpc_open`. This is the one export where a null handle is not `ARCHRPC_INVALID_ARGUMENT`.

## Panics and poisoning

Unwinding out of an `extern "C"` function aborts the process ([The Rust Reference, "Behavior considered undefined"](https://doc.rust-lang.org/reference/behavior-considered-undefined.html)), so every export runs its body under `std::panic::catch_unwind`, as DB 27's do ([CrossDB C ABI](CrossDB-C-ABI#panics-and-poisoning)).

- **A handler that panics** ends its own call with status 13, `INTERNAL`, and the message `the handler panicked`, as the HTTP/2 server does. The host is not poisoned: handler code is the service's, not the ABI's.
- **A panic in the ABI's own code** returns `ARCHRPC_PANIC` and poisons the host. Every later export returns `ARCHRPC_POISONED`, except `archrpc_host_error`, draining the queue, `archrpc_call_release` and `archrpc_close`. Draining still delivers the completions already queued, and every unended call gets an end completion with status 13 and the message `the host is poisoned`, so every call is answered.

## Opening a host

```c
typedef struct archrpc_open_options {
    uint32_t size;
    uint16_t abi_major;          /* the version the caller was built for */
    uint16_t abi_minor;
    uint32_t threads;            /* the runtime's worker threads; 0 lets the library choose */
    uint32_t reserved;
} archrpc_open_options;

archrpc_status archrpc_open(const archrpc_open_options *options, archrpc_host **out_host);
archrpc_status archrpc_close(archrpc_host *host);
archrpc_status archrpc_methods(archrpc_host *host, archrpc_method_info *methods, uint32_t capacity, uint32_t *out_count);

typedef struct archrpc_method_info {
    uint32_t size;
    uint32_t kind;               /* ARCHRPC_UNARY (1), ARCHRPC_SERVER_STREAMING (2), ARCHRPC_CLIENT_STREAMING (3) */
    const uint8_t *path;         /* /<package>.<Service>/<method>, UTF-8 */
    uint64_t path_len;
    uint32_t command;            /* 1 for an @command method, else 0 */
    uint32_t reserved;
} archrpc_method_info;
```

- **Threads.** The host runs its service on one runtime thread: `threads` must be 0 or 1, and anything larger is `ARCHRPC_INVALID_ARGUMENT`. A later minor version may serve more.

`archrpc_methods` lists the service's methods (`path`, `kind`: unary 1, server-streaming 2, client-streaming 3, and `command`, 1 for an `@command` method), so the C# side can check that the library serves the contract it expects before the first call. It writes up to `capacity` entries, at a stride of the library's `sizeof(archrpc_method_info)`, and sets `*out_count` to the number of methods, which may be more than `capacity`: a caller passes capacity 0 to learn the count. The paths stay valid until the host is closed.

## Calls

```c
typedef struct archrpc_call_options {
    uint32_t size;
    uint32_t flags;              /* ARCHRPC_HAS_DEADLINE (1), ARCHRPC_HAS_IDEMPOTENCY_KEY (2) */
    uint64_t tag;                /* the caller's value, returned in every completion of this call */
    uint64_t deadline_ns;        /* with ARCHRPC_HAS_DEADLINE: the nanoseconds left, measured when this export is called */
    uint8_t idempotency_key[16]; /* with ARCHRPC_HAS_IDEMPOTENCY_KEY: the UUID's 16 bytes, RFC 9562 order */
    uint8_t priority_urgency;    /* 0 to 7 */
    uint8_t priority_incremental;/* 0 or 1 */
    uint8_t reserved[6];
    const uint8_t *traceparent;  /* each of these: the header field's value as rpc/1 writes it, or null with length 0 when absent */
    uint64_t traceparent_len;
    const uint8_t *identity;
    uint64_t identity_len;
    const uint8_t *baggage;
    uint64_t baggage_len;
    const uint8_t *actor;        /* the bare value, not the RFC 9651 String around it */
    uint64_t actor_len;
    const uint8_t *correlation_id;
    uint64_t correlation_id_len;
    const uint8_t *tenant;
    uint64_t tenant_len;
    const uint8_t *cell;
    uint64_t cell_len;
} archrpc_call_options;

archrpc_status archrpc_call_start(archrpc_host *host, const uint8_t *path, uint64_t path_len,
                                  const archrpc_call_options *options, archrpc_call **out_call);
archrpc_status archrpc_call_send(archrpc_call *call, const uint8_t *message, uint64_t message_len);
archrpc_status archrpc_call_close(archrpc_call *call);
archrpc_status archrpc_call_cancel(archrpc_call *call);
archrpc_status archrpc_call_release(archrpc_call *call);
```

- **Names.** The options struct is `archrpc_call_options`, not `archrpc_call_start`: C gives a typedef and a function one namespace, so the two can't share a name.
- **One call** is one RPC, as one HTTP/2 stream is ([ARCH RPC Format](ARCH-RPC-Format#request)). The caller sends its messages with `archrpc_call_send`, each one cxw record with no length prefix, and ends them with `archrpc_call_close`. Unary and server-streaming calls send exactly one message.
- **Metadata** is checked as the HTTP/2 server checks its header fields: a field that would be dropped there is dropped here, with the same rules ([Metadata](ARCH-RPC-Format#metadata)). The handler gets the same `CallContext`.
- **The deadline** is the time `archrpc_call_start` was called plus `deadline_ns`, on the library's monotonic clock. The client applies its minimum budget before it calls `archrpc_call_start`, so a refused call never crosses the ABI.
- **An unknown path** ends the call with status 12, `UNIMPLEMENTED`, as `arch-rpc` does.
- **Cancellation.** `archrpc_call_cancel` cancels the handler, as RST_STREAM `CANCEL` does; the call ends with status 1, `CANCELLED`. At the deadline the call ends with status 4, `DEADLINE_EXCEEDED`.
- **Commands.** With `ARCHRPC_HAS_IDEMPOTENCY_KEY`, the key is checked against parameter 1 as the HTTP/2 server checks `idempotency-key`.
- **Sending after the end.** `archrpc_call_send` or `archrpc_call_close` after `archrpc_call_close`, or after the call's end completion, is `ARCHRPC_MISUSE`.

## The completion queue

Each host has one completion queue, as each DB 27 connection does ([CrossDB C ABI](CrossDB-C-ABI#the-completion-queue)).

```c
typedef struct archrpc_completion {
    uint32_t size;
    uint32_t kind;               /* ARCHRPC_MESSAGE (1) or ARCHRPC_END (2) */
    uint64_t tag;
    archrpc_call *call;
    const uint8_t *message;      /* ARCHRPC_MESSAGE: one cxw record from the service */
    uint64_t message_len;
    int32_t grpc_status;         /* ARCHRPC_END: the call's gRPC status code, 0 for OK */
    uint32_t reserved;
    const uint8_t *detail;       /* ARCHRPC_END: the status message, UTF-8; empty for OK */
    uint64_t detail_len;
} archrpc_completion;

archrpc_status archrpc_poll(archrpc_host *host, archrpc_completion *completions, uint32_t capacity, uint32_t *out_count);
archrpc_status archrpc_wait(archrpc_host *host, uint32_t timeout_ms);
archrpc_status archrpc_wait_handle(archrpc_host *host, uint64_t *out_handle);
```

- **What arrives.** Each message the service sends is one `ARCHRPC_MESSAGE` completion, in order. Then exactly one `ARCHRPC_END` completion ends the call: status 0 after a reply or a stream's last item, or the failure. A unary call that succeeds gives one message then the end. Completions of different calls interleave; the `tag` and `call` say which call each belongs to.
- `archrpc_poll` copies up to `capacity` completions and returns at once, with `*out_count` set (0 when there are none). The `message` and `detail` bytes stay valid until the next `archrpc_poll` on the host, or until the host is closed; the caller copies what it keeps.
- `archrpc_wait` blocks until the queue is non-empty (`ARCHRPC_OK`) or `timeout_ms` passes (`ARCHRPC_TIMEOUT`); `0xFFFFFFFF` waits without a timeout.
- `archrpc_wait_handle` returns an operating-system object signalled while the queue is non-empty: an **eventfd** descriptor on Linux ([eventfd(2)](https://man7.org/linux/man-pages/man2/eventfd.2.html)), a manual-reset **event `HANDLE`** on Windows ([CreateEventW](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-createeventw)). The library owns it; the caller only waits on it. It is valid until the host is closed.
- **Back-pressure.** Messages from the service wait in the queue until polled, up to 64 MiB per host in total; beyond that, a handler's next send waits until the caller polls, as HTTP/2 flow control makes it wait.

## Exports

| Export | Purpose |
| -- | -- |
| `archrpc_abi_version` | The library's ABI version. |
| `archrpc_open`, `archrpc_close` | Open and close a host. |
| `archrpc_host_error` | The host's error record. |
| `archrpc_methods` | The service's methods. |
| `archrpc_call_start`, `archrpc_call_send`, `archrpc_call_close`, `archrpc_call_cancel`, `archrpc_call_release` | One call. |
| `archrpc_poll`, `archrpc_wait`, `archrpc_wait_handle` | The completion queue. |

## Declarations

`arch/crates/arch-rpc-ffi/abi/archrpc.abi` declares the whole ABI in DB 27's declaration syntax ([CrossDB C ABI](CrossDB-C-ABI#abi-declaration-file)) (decision 29). `crossdb-abigen`, given that file and the output paths, writes:

- `arch/crates/arch-rpc-ffi/include/archrpc.h`, the C header;
- `arch/crates/arch-rpc-ffi/src/abi.rs`, the Rust structs and constants, and the compile-time checks of each export's signature;
- `src/Crossdock.Rpc.Native/ArchRpcNative.g.cs`, the C# structs and constants (`ArchRpcNative`), and the function-pointer table `ArchRpcLibrary` (decision 33), all `internal`, with the C names kept. `ArchRpcLibrary` has one `delegate* unmanaged<…>` field per export; its constructor takes a handle from `NativeLibrary.Load` and fills every field with `NativeLibrary.GetExport`, which throws `EntryPointNotFoundException` for a missing export, so a library that lacks one fails when it is loaded. Each loaded library gets its own table, so several service libraries can be loaded in one process. `NativeRpcChannel` wraps the table. (DB 27's `crossdb` profile keeps its `LibraryImport` declarations: the app loads one CrossDB library.)

`crossdb-abigen check` with the same paths fails if any generated file is stale. CI runs it.

## Golden files

`arch/crates/arch-rpc-ffi/golden/rpc-ffi/v1/` holds one declaration snapshot per released minor version (`archrpc-1.0.abi`), with `DIGESTS`. The current `archrpc.abi` must contain every declaration of every snapshot unchanged, as DB 27's `c-abi/1` snapshots require ([CrossDB C ABI](CrossDB-C-ABI#golden-files-and-the-format-gate)). `arch/formats.txt` registers `rpc-ffi 1`.

## Version history

| Version | Ticket | Change |
| -- | -- | -- |
| 1.0 | ARCH 8 (JAM-675) | The ABI |
