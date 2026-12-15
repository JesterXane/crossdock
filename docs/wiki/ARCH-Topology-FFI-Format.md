# ARCH Topology FFI Format

_Last updated: 2026-12-15, during JAM-678 (ARCH 11): the unit argument may name an instance, and a format 2 manifest yields `plan/2` (ARCH 11 decision 29). Approved by the user in ARCH 9 (decisions 3, 18 and 23). Built in Rust (`arch/crates/arch-topology-ffi`) and C# (`src/Crossdock.Topology`)._

This page specifies `topology-ffi`, version 1. It is the C ABI through which a .NET host reads its **plan** from a topology manifest ([ARCH Topology Format](ARCH-Topology-Format#the-plan)). The manifest has one parser, in Rust (decision 3). The C# hosts call it through this ABI instead of keeping a second parser in step.

The ABI is small. One export takes a manifest path and a unit name or instance id and returns its plan as `plan/1` text (a format 1 manifest) or `plan/2` text (a format 2 manifest, ARCH 11), or an error. The C# side parses the plan's few lines.

Rule 14 applies: this page comes before the code, and every later minor version must keep the declaration snapshots in `arch/crates/arch-topology-ffi/golden/topology-ffi/v1/`. Rule 15 applies to every `unsafe` block on both sides.

## Conventions

These are the conventions of [ARCH RPC FFI](ARCH-RPC-FFI-Format#conventions) and DB 27's C ABI ([CrossDB C ABI](CrossDB-C-ABI#conventions)), with this ABI's own prefix:

- **Names.** Every exported symbol and type starts with `archtopo_`, and every constant with `ARCHTOPO_`.
- **Calling convention.** The platform's C convention (`extern "C"` in Rust), on x86_64 Linux, aarch64 Linux and x86_64 Windows.
- **Integers.** Fixed-width types only. A length is a `uint64_t`.
- **Strings in.** A pointer and a `uint64_t` length, in UTF-8 and not NUL-terminated. The caller owns them. Invalid UTF-8 returns `ARCHTOPO_INVALID_ARGUMENT`.
- **Strings out.** An `archtopo_text`, which the library owns until `archtopo_free` releases it.
- **Structs.** Each starts with `uint32_t size`, set by the caller. Reserved fields are zero, and a non-zero reserved field returns `ARCHTOPO_INVALID_ARGUMENT`.
- **Out parameters.** A null out pointer returns `ARCHTOPO_INVALID_ARGUMENT`.

## Versions

`topology-ffi/1` is major version 1, and its minor version starts at 0. `archtopo_abi_version()` returns `(major << 16) | minor`. The C reader refuses a library whose major version differs, or whose minor version is older than the one the reader was built for. The refusal names both: `the topology library is FFI 1.0; this reader needs 1.1`. A new minor version only adds exports, struct fields at the end and constants.

## Packaging

`arch-topology-ffi` is a `cdylib` crate over `arch-topology` (the manifest reader). Its file name follows the platform: `libarch_topology_ffi.so` on Linux, `arch_topology_ffi.dll` on Windows. `src/Crossdock.Topology` looks for it in this order:

1. the file named by `CROSSDOCK_TOPOLOGY_NATIVE`;
2. the host's own folder (`AppContext.BaseDirectory`), where the build copies it.

Each C# host loads it with .NET's `NativeLibrary`.

## Status codes

| Value | Constant | Meaning |
| --: | -- | -- |
| 0 | `ARCHTOPO_OK` | `text` holds the plan. |
| −1 | `ARCHTOPO_ERROR` | `text` holds the error: the manifest could not be read, a manifest check failed, or the unit is not in it. |
| −3 | `ARCHTOPO_INVALID_ARGUMENT` | A null pointer, invalid UTF-8, a wrong `size` or a non-zero reserved field. `text` is not written. |
| −4 | `ARCHTOPO_PANIC` | The library panicked. The panic is caught at the boundary and never unwinds into the caller, and `text` is not written. |

## Exports

```c
typedef struct archtopo_text {
    uint32_t size;          /* set by the caller: sizeof(archtopo_text) */
    uint32_t reserved;
    const uint8_t *text;    /* UTF-8, owned by the library */
    uint64_t text_len;
} archtopo_text;

uint32_t archtopo_abi_version(void);
archtopo_status archtopo_plan(const uint8_t *manifest, uint64_t manifest_len,
                              const uint8_t *unit, uint64_t unit_len,
                              archtopo_text *out_text);
archtopo_status archtopo_free(archtopo_text *text);
```

- `archtopo_plan` reads the file at `manifest`, a path in the platform's form. It runs the manifest checks ([Checks](ARCH-Topology-Format#checks)) and returns the plan of the unit named `unit`. Since ARCH 11, `unit` may also be an instance id (`<service>@<address>`) of a format 2 manifest; a service name with several instances is the error `ambiguous-unit` ([Plan 2](ARCH-Topology-Format#plan-2)). The ABI's declarations and version are unchanged.
  - **On `ARCHTOPO_OK`,** `text` is the `plan/1` text, or the `plan/2` text for a format 2 manifest.
  - **On `ARCHTOPO_ERROR`,** `text` is one line: `<path>:<line>:<column>: <code>: <message>`, as the manifest's errors print. Reading the file can fail before parsing; that error has the code `io` at `1:1` and the operating system's message.
- `archtopo_free` releases a text that `archtopo_plan` returned, and sets its pointer to null and its length to 0. Freeing a text whose pointer is already null is `ARCHTOPO_OK`.
- The library holds no state between calls, so every export is safe to call from any thread.

## Declarations

`arch/crates/arch-topology-ffi/abi/archtopo.abi` declares the ABI in DB 27's declaration syntax ([CrossDB C ABI](CrossDB-C-ABI#abi-declaration-file)). `crossdb-abigen`'s profile `archtopo` writes three files from it:

- `arch/crates/arch-topology-ffi/include/archtopo.h`, the C header;
- `arch/crates/arch-topology-ffi/src/abi.rs`, the Rust structs and constants and the signature checks;
- `src/Crossdock.Topology/ArchTopoNative.g.cs`, the C# structs and constants and the function-pointer table `ArchTopoLibrary`, as in the `archrpc` profile.

`crossdb-abigen check archtopo` fails if any generated file is stale. CI runs it.

## Golden files

`arch/crates/arch-topology-ffi/golden/topology-ffi/v1/` holds one declaration snapshot per released minor version (`archtopo-1.0.abi`), with `DIGESTS`. The current `archtopo.abi` must contain every declaration of every snapshot unchanged. `arch/formats.txt` registers `topology-ffi 1`. The plan text itself is pinned by the topology format's golden files.

## Version history

| Version | Ticket | Change |
| -- | -- | -- |
| 1.0 | ARCH 9 (JAM-676) | The ABI |
