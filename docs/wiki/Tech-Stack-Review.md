# Tech Stack Review

_Last updated: 2026-12-09, in ORM 1 (JAM-958): the ORM epic's stack prediction. First written after JAM-940 (the stack review)._

This page says which language each part of Crossdock is built in, and why. The full record, with every source, is [`docs/stack-review.md`](https://github.com/JesterXane/crossdock/blob/main/docs/stack-review.md).

## The decision

On 2026-12-08 the project owner reviewed the language and runtime of all 15 epics. In the owner's words:

> "epics that need low level performance optimization like Arch, MSG, and CrossDB do rust. Revisit modules individually and any frontend that needs to be developed need to be stack reviewed independently when its time to play those epics."

So:

- **CrossDB, MSG and ARCH are Rust**, with the Rust standard library only and no crates.
- **Everything else stays C#** on .NET 10 for now.
- **Each other epic decides its language when it starts.** There are 12 of them.
- **Every frontend gets its own stack review** when one is built.

JAM-940 ended as a decision record. No benchmark was run for it. Every prediction in the table is preliminary and comes from cited research, not from a measurement.

## Summary

| Epic | Language | Status | Research note (preliminary) |
| -- | -- | -- | -- |
| CrossDB (JAM-725) | Rust, std only | Decided | Rust meets. DB 3 and DB 4 already measure at or above their gates. |
| MSG (JAM-20) | Rust, std only; thin C# client | Decided | On C#: throughput meets; p99.9 with fsync at risk until GC tails are measured. |
| ARCH (JAM-667) | Rust, std only | Decided | On C#: control plane meets; gateway, RPC and sidecar at risk; process runner can't, in pure C#. |
| OBS (JAM-580) | C# today | Decided at epic start | C# (JIT) meets. |
| OMS (JAM-14) | C# today | Decided at epic start | C# meets; the sourcing solver is at risk. |
| WMS (JAM-84) | C# today | Decided at epic start | C# meets; computer-vision inference at risk. |
| IMS (JAM-12) | C# today | Decided at epic start | C# meets. |
| PLN (JAM-100) | C# today | Decided at epic start | C# meets; model inference and solvers at risk. |
| TMS (JAM-228) | C# today | Decided at epic start | C# meets; the routing and load-fit solver at risk. |
| RMS (JAM-535) | C# today | Decided at epic start | C# meets; photo damage detection at risk. |
| VMS (JAM-418) | C# today | Decided at epic start | C# meets. |
| PRM (JAM-495) | C# today | Decided at epic start | C# on the JIT meets; the GC tail against 20 ms p99 is to be measured. |
| PIM (JAM-49) | C# (module exists) | Decided at epic start | C# meets. |
| CRM (JAM-345) | C# today | Decided at epic start | C# meets. |
| Platform (JAM-151) | C# today | Decided at epic start | C# meets; EF Core ties it to .NET. |
| ORM (JAM-956) | Rust core, std only; C# wrapper | Decided (2026-12-09) | See [The ORM epic](#the-orm-epic). |

## What it means for contributors

**Rules.**

- Rule 12: Rust code in CrossDB, MSG and ARCH uses the standard library only. No crates. The allowlist is `docs/allowed-dependencies.md`.
- Rules 13 to 16 now apply to all Rust code, not only CrossDB: correctness gates, formats that never change once shipped, a reason for every `unsafe` block, and logged, reversible self-tuning.
- Rule 1: MSG and ARCH are outside the C# module graph. A C# module reaches them only through its client in `Crossdock.Wire` and `Crossdock.Eventing` (in `Crossdock.Contracts` until ARCH 2 split it).
- Rule 19: the Rust standard library has no cryptography, TLS, time zones or Unicode normalization. In Rust, a feature that needs them doesn't ship until every rule 19 condition is met.

**Layout (planned).**

- `msg/` will hold the Rust broker, and `arch/` the Rust ARCH services. Each is its own Cargo workspace next to `crossdb/`, on the same pinned toolchain.
- Each will get its own CI job, reusing `crossdb-policy`'s std-only and `unsafe` checks.
- Neither folder exists yet.

**Messaging.**

- The broker you see today, `src/Modules/Crossdock.Messaging`, is C#. It was built in MSG 1 to MSG 9.
- It will be rewritten in Rust, on CrossDB, in "MSG on CrossDB" (JAM-910, with JAM-911 to JAM-919). Until then, the C# broker stays.
- C# modules keep a thin C# side: the outbox and inbox in `Crossdock.Eventing`, plus a client over the C ABI or the wire.

**Work order.** It doesn't change. MSG 9, this review, the CrossDB-first set, JAM-910, then MSG 10. The CrossDB-first set keeps its seven lanes. Its ARCH lane now builds in Rust.

**Starting another epic.** Its first step is its own language decision. The research's notes and open questions for it are in [`docs/stack-review.md`](https://github.com/JesterXane/crossdock/blob/main/docs/stack-review.md#open-questions).

## The ORM epic

Created 2026-12-09 (JAM-956): Crossdock's own object-relational mapper replaces EF Core. It runs on CrossDB only, embedded or as a server. Its language was decided by the epic's design: **a Rust core** in the `orm/` workspace (standard library only, since ORM 1, JAM-958) and **a C# wrapper**, planned as `src/Crossdock.Orm` (ORM 9). The C# modules use the wrapper; MSG and ARCH, which are Rust, link the core.

**Stack prediction** (rule 17, approved 2026-12-09 in ORM 1's design round; not verified, measured in rule 20's final phase):

- **Hardest targets:** the cost of one C# to Rust call through the ORM's C ABI, and rows per second turned into read-only views or tracked entities.
- **The core.** Rust with the standard library only puts no garbage collector or managed runtime in the data path and gives full control of memory layout, so the core is not expected to be capped by its language.
- **The C# boundary** is the cost to watch. The planned mitigations are blittable P/Invoke through unmanaged function pointers and `[SuppressGCTransition]` for short calls, both documented by Microsoft ([function pointers](https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/unsafe-code#function-pointers), [SuppressGCTransitionAttribute](https://learn.microsoft.com/en-us/dotnet/api/system.runtime.interopservices.suppressgctransitionattribute)); batching per unit of work rather than per value; and zero-copy reads of CrossDB's engine-owned columnar batches.
- **Alternatives weighed.** An all-C# core would cross no ABI, but MSG and ARCH could not use it without hosting .NET. An all-Rust surface with no C# wrapper would leave the C# modules unable to call it.

## Open questions

These were raised by the research and are settled when each epic starts. The full list is in the record.

- The cost of each C#-to-Rust call is now on every MSG and CrossDB operation. It isn't measured yet.
- PLN's plan to run a model "through ONNX" conflicts with rule 12, because ONNX Runtime is a third-party library.
- PRM's rule language compiles to delegates at run time, which needs the .NET JIT, not NativeAOT.
- The solver and the ML-inference kernels are shared by several epics, so each is one decision.
- Few tickets have numeric targets yet.

See also: [Architecture](Architecture), [CrossDB Architecture](CrossDB-Architecture), [Messaging Code Guide](Messaging-Code-Guide).
