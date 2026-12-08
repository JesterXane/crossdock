# Stack review: language and runtime for every epic (JAM-940)

This is the decision record of JAM-940, "ARCH: Language and runtime stack review (all epics)". It covers the 15 epics of the Crossdock project.

**How to read it**

- JAM-940 ended as a decision record. No benchmark was run for it. A kernel benchmark plan was drafted, then not run.
- Every prediction below is **preliminary**. It comes from cited sources, not from a JAM-940 measurement.
- Existing measurements from earlier tickets are quoted where they apply, with their proof file.
- Anything that is only an inference is marked **(inference)**. Anything that could not be checked is marked **(not verified)**.
- Product figures published by vendors are context only. They are the vendor's own figures, not proof, and none were reproduced here.
- The repo's own measurements were taken on one laptop (Core Ultra 9 185H, Windows 11 and WSL2), unless a CI run is named.
- Source tags: `S1`–`S39` and the language facts `F1`–`F13` come from the infrastructure research; `L`, `R`, `C`, `Z`, `B`, `E` and `M-` tags come from the business research. All are listed under [Sources](#sources).

## Decision

- **Date:** 2026-12-08.
- **Who:** the user (project owner).
- **The user's words:** "epics that need low level performance optimization like Arch, MSG, and CrossDB do rust. Revisit modules individually and any frontend that needs to be developed need to be stack reviewed independently when its time to play those epics."

The follow-up choices, also the user's, on the same day:

1. **CrossDB, MSG and ARCH are Rust**, with the Rust standard library only and no crates (rule 12).
2. **MSG's C# broker is rewritten in Rust.** The rewrite is part of the "MSG on CrossDB" restructure: JAM-910 and its sub-tickets JAM-911 to JAM-919. MSG 1–9's C# broker is what gets rewritten.
3. **C# modules keep a thin C# client** for MSG: Eventing's outbox and inbox, plus a client over the C ABI or the wire.
4. **Everything else stays C#** on .NET, until its epic decides otherwise.
5. **Rules 13–16 apply to all Rust code**: CrossDB, MSG and ARCH.
6. **Rule 1** states that MSG and ARCH sit outside the C# module graph.
7. **Layout:** top-level `msg/` and `arch/` Cargo workspaces next to `crossdb/`. Each has its own CI, reusing `crossdb-policy`.
8. **JAM-940 ends as a decision record.** The benchmark kernels were dropped, after an earlier trim to C# against Rust only. There is no visual demo.
9. **The work order stays.** The CrossDB-first order and its seven lanes are unchanged. The ARCH lane builds in Rust.
10. **The other 12 epics** decide their language at their own start. Every frontend gets its own stack review when one is built.

## Summary

"Research note" is the research's preliminary prediction for the epic's current or proposed language. It is not a measurement.

| Epic | Key | Language | Status | Research note (preliminary) |
| -- | -- | -- | -- | -- |
| CrossDB | JAM-725 | Rust, std only | Decided | Rust meets. DB 3 and DB 4 already measure at or above their gates. |
| MSG | JAM-20 | Rust, std only (C# broker rewritten in JAM-910); thin C# client | Decided | On C#: throughput meets; p99.9 with fsync at risk until GC tails are measured. |
| ARCH | JAM-667 | Rust, std only | Decided | On C#: control plane meets; gateway and RPC at risk; sidecar at risk; process runner can't, in pure C#. |
| OBS | JAM-580 | C# on .NET today | Decided at epic start | C# (JIT) meets; at risk only for ingest p99 and for NativeAOT nodes. |
| OMS | JAM-14 | C# on .NET today | Decided at epic start | C# meets; the sourcing solver is at risk. |
| WMS | JAM-84 | C# on .NET today | Decided at epic start | C# meets; computer-vision inference at risk. |
| IMS | JAM-12 | C# on .NET today | Decided at epic start | C# meets. |
| PLN | JAM-100 | C# on .NET today | Decided at epic start | C# meets; foundation-model inference and solvers at risk. |
| TMS | JAM-228 | C# on .NET today | Decided at epic start | C# meets; the VRP and 3D-fit solver at risk. |
| RMS | JAM-535 | C# on .NET today | Decided at epic start | C# meets; photo damage detection at risk. |
| VMS | JAM-418 | C# on .NET today | Decided at epic start | C# meets. |
| PRM | JAM-495 | C# on .NET today | Decided at epic start | C# (JIT, not NativeAOT) meets; the GC tail against 20 ms p99 is to be measured. |
| PIM | JAM-49 | C# on .NET (module exists) | Decided at epic start | C# meets; search at 10M+ SKUs at risk only if built outside CrossDB. |
| CRM | JAM-345 | C# on .NET today | Decided at epic start | C# meets. |
| Platform | JAM-151 | C# on .NET today | Decided at epic start | C# meets; EF Core ties JAM-344 to .NET. |

No epic was predicted "can't" as a whole. Only one component was: ARCH 59 in pure C#.

## What changes

### The rules

- **Rule 1.** MSG and ARCH are Rust, outside the C# module graph. C# modules reach them only through their client in Contracts and Eventing (`CLAUDE.md`, rule 1).
- **Rule 12.** The Rust standard library only, with no crates, for CrossDB, MSG and ARCH. Everything else in the app is C# on .NET (`docs/allowed-dependencies.md`, "Platform (may ship)").
- **Rules 13–16** now apply to all Rust code: `crossdb/`, `msg/` and `arch/` (`.claude/rules/crossdb.md`, "Rules").
- **Rule 19.** In Rust code, the standard library provides no cryptography, TLS, time zones or Unicode normalization. A feature that needs them does not ship until every rule 19 condition is met (`CLAUDE.md`, rule 19). This now covers MSG and ARCH too.

### The layout (planned)

- `msg/`: the Rust MSG broker, its own Cargo workspace. It depends on CrossDB crates by path.
- `arch/`: the Rust ARCH services, its own Cargo workspace.
- Both use the same pinned toolchain as `crossdb/`. Each gets its own CI job that reuses `crossdb-policy`'s std-only and `unsafe` checks.
- Until the rewrite (JAM-910) lands, the C# broker stays in `src/Modules/Crossdock.Messaging`.

Nothing in `msg/` or `arch/` exists yet.

### MSG's rewrite

- MSG 1–9 built the broker in C# (`src/Modules/Crossdock.Messaging`, about 44,400 lines).
- JAM-910 ("MSG on CrossDB") and JAM-911 to JAM-919 rewrite it in Rust, on CrossDB.
- The C# side keeps a thin client: Eventing's outbox and inbox (`src/Crossdock.Eventing`), plus a client over the C ABI or the wire.
- MSG 10 onwards is built on the Rust broker. The order is MSG 9, the stack review, the CrossDB-first set, JAM-910, then MSG 10 (`CLAUDE.md`, "Work tracking").

### The ARCH lane

- The CrossDB-first order keeps its seven lanes (Linear document "CrossDB-first work order (2026-12-08)").
- Its ARCH lane, "ARCH: the server-mode chain", has 16 tickets: ARCH 1, 2, 4, 5, 7, 8, 9, 11, 12, 13, 18, 19, 20, 22, 58 and 59.
- That lane now builds in Rust, in `arch/`.

---

## Per-epic review

### Shared language facts

Each epic section refers to these by tag instead of repeating them.

#### Infrastructure research (F1–F13)

**C# on .NET 10**

- **F1. GC modes.**
  - The default is workstation GC. Server GC is opt-in through `ServerGarbageCollection` [S1].
  - Background GC is on by default, but it applies only to gen2. "When foreground garbage collections occur, all managed threads are suspended" [S2]. Gen0 and gen1 collections therefore always stop the world.
  - `SustainedLowLatency` suppresses foreground gen2 collections but still runs gen0 and gen1 collections. It gives a larger, possibly fragmented heap [S3].
  - DATAS (dynamic heap count) has been on by default since .NET 9. It targets a 2% "throughput cost percentage", and starts with one heap, so threads can wait on allocation at start-up and when load rises [S1].
  - No document gives an upper bound on pause time. Only measurement settles it.
  - A pauseless GC (Satori) exists only as an experiment in dotnet/runtimelab. Its sub-ms pause figures come from third-party blogs **(not verified)** [S4].
- **F2. JIT and allocation.**
  - Dynamic PGO is on by default since .NET 8; Microsoft reports about 15% on average [S5].
  - .NET 10 adds stack allocation of small value-type and reference-type arrays, escape analysis for struct fields and delegates, and array-interface devirtualization [S6].
  - Closures are still heap-allocated [S6].
- **F3. SIMD.**
  - `System.Runtime.Intrinsics` provides Vector128, Vector256 and Vector512, plus ISA classes. AVX-512 and Vector512 arrived in .NET 8 [S5][S7].
  - .NET 10 adds `Avx10v2`, disabled by default until hardware ships [S6].
  - Under the JIT, the code is compiled for the CPU it runs on **(inference from JIT design)**.
  - NativeAOT "by default … targets the minimum instruction set supported by the target OS and architecture". `IlcInstructionSet` raises the baseline, but the binary then *requires* those instruction sets [S8].
- **F4. NativeAOT.** Its documented limits: no dynamic loading and no `Reflection.Emit`; trimming is required; `System.Linq.Expressions` is interpreted only; every generic instantiation is pre-generated [S9].
  - AOT diagnostics: EventPipe is supported, CPU profiling partially, managed heap analysis not at all [S10].
  - ASP.NET Core under AOT: Minimal APIs and SignalR are partial; gRPC, Kestrel features, WebSockets and RateLimiting are supported; MVC is not; `CreateSlimBuilder` drops HTTPS and HTTP/3 unless they are added back [S11].
  - `RegexOptions.Compiled` uses `Reflection.Emit`; on systems that forbid dynamic code "`Compiled` becomes a no-op". Only source-generated regexes get compiled speed under AOT [S12].
  - Dynamic PGO "works hand-in-hand with tiered compilation" [S5]. NativeAOT has no JIT [S9], so AOT code gets no dynamic PGO **(inference)**.
  - A fully static Linux executable (no libc dependency) is not documented for NativeAOT. Only static ICU and OpenSSL linking are documented [S13] **(not verified that it is impossible)**.
- **F5. Interop.**
  - P/Invoke switches the GC from cooperative to preemptive mode on every call.
  - `SuppressGCTransition` removes that switch. It is safe only for calls under 1 µs that do not block, call back, throw or lock. Misuse causes "GC starvation", termination or corruption [S14].
  - `LibraryImport` source-generates the marshalling [S15].
- **F6. Async I/O.**
  - Sockets on Linux use epoll today.
  - An io_uring socket engine was proposed as an opt-in PR in 2026 (Phoronix report). Whether it merged, and in which release, is **not verified** [S16].
  - No .NET API exposes io_uring for files **(not verified; none found)**.

**Rust**

- **F7. No GC.** Ownership frees memory deterministically. "No built-in runtime is provided by Rust"; async runtimes come from crates [S17]. Under rule 12, CrossDB built its own runtime (DB 3, JAM-730).
- **F8. SIMD.** `std::arch` intrinsics and `is_x86_feature_detected!` are usable on stable Rust [S18]. `std::simd` is still behind `#![feature(portable_simd)]`; its tracking issue #86656 is open [S19]. CrossDB already relies on `std::arch` with run-time dispatch (DB 4, JAM-731).
- **F9. Targets.** `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` are Tier 2 with host tools [S20].

**C++**

- **F10. Standard library.** C++26 is technically complete (March 2026) [S21]. `std::execution` (P2300) was adopted in June 2024 [S22]. `std::simd` (P1928R15) was adopted in November 2024 [S23]. Whether shipping compilers implement std::simd is **not verified**. No standard async file or socket I/O exists; io_uring needs raw syscalls or liburing, and under rule 12 that means our own bindings, as in Rust.
- **F11. Memory safety.** The NSA's CSI "Software Memory Safety" names C and C++ as memory-unsafe and recommends moving to memory-safe languages "when possible". It lists C# and Rust as memory-safe [S24].

**Zig**

- **F12. SIMD.** `@Vector` lowers to SIMD "if possible". Vectors have no defined memory layout. Very long vectors "may result in compiler crashes" [S25].
- **F13. Maturity.** Zig is pre-1.0; the 0.17.0 notes name 1.0 as a roadmap goal [S26]. 0.17.0 redefined `@bitCast`, which "has the potential to break existing code without triggering a compile error" [S26]. 0.16.0 made all I/O take an `Io` instance: `Io.Threaded` is "feature-complete and well-tested"; `Io.Evented` is "experimental" with no networking; `Io.Uring` is a "proof-of-concept" with no networking, error handling or test coverage [S27].

#### Business research (L, R, C, Z, B, E tags)

**C# on .NET 10 (JIT)**

- SIMD is explicit, not automatic.
  - `Vector128/256/512<T>` and the ISA classes are part of the shared framework, and Microsoft calls them the recommended starting point [L1].
  - AVX-512 has been supported since .NET 8 [L2]. .NET 10 adds AVX10.2, disabled by default until hardware exists [L3].
  - `Vector<T>` stays 256-bit even on AVX-512 machines unless `DOTNET_MaxVectorTBitWidth=512` is set [L1].
  - Arm SVE is still experimental in .NET 10 [L4, L5].
  - The JIT's documented auto-vectorization covers only fixed-size memory operations: compare, copy, zero [L2]. General loop auto-vectorization is treated as absent; that is **not verified** by an explicit statement.
- Codegen: tiered compilation is on by default [L6]. Dynamic PGO is on by default since .NET 8: about 15% on average, and 23% of about 4,600 benchmarks improved by 20% or more [L2]. .NET 10 adds stack allocation of small fixed arrays, wider escape analysis, array-interface devirtualization and a new block layout [L3]. Bounds-check elimination improved again [L4].
- Runtime codegen: Reflection.Emit and compiled `System.Linq.Expressions` work under the JIT. NativeAOT disallows Reflection.Emit and interprets expressions [L7].
- GC: Workstation and Server GC, both with background GC [L8]. Regions are the default since .NET 7 [L9]. DATAS is the default for Server GC in .NET 9+: Microsoft measured a 2–3% loss in max RPS for an 80%+ smaller working set, and one customer case lost 6.8% throughput [L10, L11]. Latency tools: `SustainedLowLatency` [L12], `GC.TryStartNoGCRegion` [L12b], the pinned object heap [L12c], and `stackalloc`/`Span<T>`, `NativeMemory` and `ArrayPool<T>` [L12d]. **Microsoft publishes no absolute pause-time figures**; only relative ones, for example 8% to over 20% lower pauses from the .NET 10 Arm64 write-barrier change [L3].
- Parallelism: TPL `Parallel.For/ForEach` partitions work and rebalances it [L14], on the work-stealing design of Microsoft Research's OOPSLA 2009 paper [L15]. `Parallel.ForAsync` exists in .NET 8+ [L16].
- Numerics: generic math [L17] and `System.Half` [L18] are present. Missing in .NET 10: `BFloat16`, listed only for .NET 11 [L19]; TensorPrimitives, a NuGet package [L13]; any BLAS or dense-matrix type [L1]. ML inference would be our own code on `Vector512<T>`.
- Interop: `LibraryImport` source-generated P/Invoke is AOT-compatible and inlinable [L20]; also `delegate* unmanaged` and `UnmanagedCallersOnly` [L21, L22]. `SuppressGCTransition` is only for calls under 1 µs that don't block [L23]. **The per-call transition cost is not published (not verified).**
- NativeAOT: faster startup and a smaller footprint; trimming required; no Reflection.Emit and no dynamic loading [L7]. No dynamic PGO, by inference from "no JIT" (**not stated explicitly** in the docs). It can export a C ABI through `UnmanagedCallersOnly(EntryPoint=…)` [L24].

**Rust**

- No GC; memory is managed by ownership [R0; the Rust Book page was **not fetched**].
- `std::arch` intrinsics are stable, with runtime detection plus `#[target_feature]` [R1]. Safe `#[target_feature]` functions since 1.86 [R2]. AVX-512 stable in 1.89 [R3]. Portable `std::simd` is **nightly-only** [R4].
- Parallelism in std is `std::thread::scope` and `available_parallelism` [R5, R6]. Rayon is a crate [R7], so under rule 12 we would build our own work-stealing pool.
- C ABI: `unsafe extern "C"`, `#[unsafe(no_mangle)]` (2024 edition) [R8, R9].

**C++**

- GCC 12+ auto-vectorizes at `-O2` [C1]. LLVM's loop and SLP vectorizers are on by default [C2]. MSVC's auto-vectorizer is on by default [C3].
- Parallel algorithms are C++17 [C4]. libstdc++'s parallel backend has historically needed TBB (**not verified** from the GCC manual) [C5].
- `std::simd` is C++26 [C6, C7]; compiler availability **not verified**. OpenMP needs a runtime that ships with the toolchain [C8].

**Zig**

- 0.17.1 (2026-11-02) is the latest stable release. It is pre-1.0 and still makes breaking changes [Z1, Z2].
- `@Vector` gives portable SIMD; allocators are explicit [Z3]. `std.Thread.Pool` was removed in 0.16.0 in favour of `std.Io` [Z4].

**Head-to-head context (not proof).** Benchmarks Game fastest elapsed seconds on a quad-core i5-3330 [B1–B4]. C# JIT is .NET 9.0.0; the .NET version of the NativeAOT entries is **not verified**. These are programs by different authors, so they bound nothing for our code. Zig has no entries.

| Kernel | C++ g++ | Rust | C# NativeAOT | C# JIT |
| -- | -- | -- | -- | -- |
| n-body (FP numeric) | 2.15 | 2.19 | 3.13 | 3.20 |
| spectral-norm (FP numeric) | 0.72 | 0.72 | 0.74 | 0.96 |
| mandelbrot (SIMD numeric) | 0.89 | 0.95 | 2.96 | 3.23 |
| binary-trees (allocation) | 1.01 | 1.07 | n/a | 6.40 |
| fannkuch-redux (integer) | 3.33 | 3.81 | n/a | 2.35 |

**ML and solver ecosystem languages** (GitHub language shares, 2026-12-08) [E1]: ONNX Runtime C++ 82.5%; OR-Tools C++ 81.2%; HiGHS C++ 83.3%; LightGBM C++ 48.2%; XGBoost C++ 46.1%; TensorFlow C++ 55.1%; PyTorch Python 66.4%, C++ 26.3%; Timefold Solver Java 99.4%; ML.NET C# 97.0%. TorchSharp binds native LibTorch [E2]. The primary APIs of Gurobi and CPLEX are C [E3, E4]; their internal language is **not verified**. Under rule 12 this says nothing about what C# can do, because we write our own.

**Cost of switching, common to every business epic.**

- A second language in the app needs the Rust toolchain, CI, rule 15's `unsafe` justification and rule 19's fuzzing.
- The boundary is a C ABI crossed with `LibraryImport` and blittable types [L20, L22], or a separate process. The transition cost is unpublished and must be measured [L23].
- In-box pieces must be rebuilt: Rust std has no work-stealing pool [R7]; C++ parallel algorithms may need TBB [C5], which rule 12 forbids; Zig's silent breaking changes are a cost on every upgrade [Z2].
- C# would lose EF Core and the module and Contracts model, runtime codegen for DSLs [L7], and one team language.
- The cheapest form of switching is **kernel-only**: keep the module in C#, and put one measured hot kernel behind a C ABI, in Rust.

---

### CrossDB (JAM-725)

**Goals**

- A from-scratch multi-model engine in Rust std, with no crates and its own syscalls. It covers relational, document, graph, hierarchy, time series, full text, vectors and geospatial data.
- One storage core, one transaction manager, one optimizer and one query language, CrossQL.
- Embedded in the .NET process (through a C ABI, DB 27) and as a server or cluster.
- It replaces SQLite. MSG, OBS and PLN storage moves onto it (DB 168–171).
- Work order 2026-12-08: "CrossDB must beat SQLite, and Messaging must run on it".
- Size: 171 sub-issues; DB 1–4 Done; about 34,700 lines of Rust in `crossdb/` (research count, 2026-12-08).

**Hardest targets**

1. Async I/O at the device limit (DB 3's gate: 4 KiB random reads at ≥ 80% of fio), then WAL group commit near the fsync floor (DB 16).
2. SIMD scan kernels at or above the best C/C++ libraries (DB 4 done; DB 41 and DB 81 next).
3. A vectorized, morsel-driven executor and query compilation to our own machine code (DB 41, DB 43), measured by TPC-H, TPC-DS and TPC-C (DB 155–157) and against SQL Server, PostgreSQL and SQLite (DB 161). The single-node analytics bar is DuckDB (C++) and compiled engines such as Umbra; no figures were collected.
4. No allocation or reclamation tails on the hot path: epoch reclamation and arenas (DB 4), MVCC version GC (DB 28) and optimistic latches (DB 15).
5. Embedded mode interop: the .NET-to-Rust C ABI per-call cost (DB 27, DB 54 ADO.NET, DB 55 EF Core).

**Kernel mapping**

| Target | Kernel class |
| -- | -- |
| 1 I/O at device limit, WAL group commit | I/O and syscalls |
| 2 SIMD kernels | memory and SIMD |
| 3 Executor and query compilation | memory and SIMD, plus code generation (our own backend; rule 12 rules out LLVM in any language) |
| 4 Reclamation, MVCC GC | allocation and GC tails |
| 5 C ABI from .NET | interop and startup |

**Measured results**

Not measured; JAM-940 ended as a decision record. Existing measurements from earlier tickets:

- **DB 3 (JAM-730).** The fio gate on the CI runners: 101.6% (x86_64 Linux), 101.1% (Arm Linux) and 106.6% (Windows, against `windowsaio`) (`docs/proof/JAM-730.md:19`). The proof notes the runners' disks likely cap both (`docs/proof/JAM-730.md:70`). On the development machine in WSL2: 0.917 of fio, 116,823 against 127,381 IOPS, in one run (`docs/proof/JAM-730.md:76`). The demo on the same machine gave 99.0% and 96.0% (`docs/proof/JAM-730.md:79`).
- **DB 4 (JAM-731),** on the shipped baseline build: CRC32C 1.16–1.22× faster than Intel ISA-L on 4 KiB and 1 MiB; bitmask-to-selection 2.14–2.30× faster than Google Highway (`docs/proof/JAM-731.md:435`). FastLanes unpack runs at 0.82× of the authors' C++ kernel (JAM-929). The arena runs at 0.33–0.34× of bumpalo (JAM-928).
- **fsync floor** (MSG 9): a 4 KiB write plus `Flush(true)` takes 1.470 ms at p50 and 1.777 ms at p99 (`docs/proof/JAM-164.md:918`).

**Prediction**

**Rust std-only: meets.** DB 3 reached ≥ 80% of fio, and DB 4 beats ISA-L and Highway on the shipped baseline build. The open risks are implementation gaps, not language ceilings: FastLanes unpack, the arena, and the query-compilation backend, which no language gets for free under rule 12.

**Alternatives and cost of switching**

- **C++:** the same ceiling as Rust for SIMD and I/O; most market engines are C++ (SQLite C, PostgreSQL C, DuckDB C++, ScyllaDB C++, FoundationDB C++, ClickHouse C++ [S30]). It loses memory safety (F11). Switching gains no measured kernel today.
- **Zig:** `@Vector` and explicit allocators suit a static-allocation engine; TigerBeetle allocates no memory after start-up [S28]. The risks are maturity (F13): silent `@bitCast` breakage conflicts with rule 14, and `Io.Uring` is a proof of concept.
- **C#:** embedded mode would need no C ABI. Against it: gen0 and gen1 collections stop the world (F1), so buffer-manager and MVCC objects would have to live off-heap **(inference)**; NativeAOT SIMD is limited to the build's baseline ISA (F3, F4); a fully static .NET binary is not documented (F4), while the server is a static musl binary (epic decision Q13). Counter-evidence: Garnet, a C# cache-store, reports p99.9 "often less than 300 microseconds" [S29] (vendor figure, context only).
- **Cost:** a rewrite of DB 1–4 (about 34,700 lines, 4 done tickets, their proofs, golden traces and `crossdb-policy`), and a re-plan of 167 open tickets. To C# or Zig or C++: the whole engine, with no measured gain.

**Recommendation**

Keep Rust std-only (research, preliminary).

**Decision**

Rust, standard library only (user, 2026-12-08). Unchanged.

---

### MSG (JAM-20)

**Goals**

- A from-scratch broker combining Kafka's log (partitions, consumer groups, replay, compaction, throughput) with RabbitMQ's routing, per-message acks, delayed, TTL and priority messages, DLX and request/reply.
- Embedded by default; a clustered mode with Raft and auto-scaling (MSG 12).
- Kafka-wire and AMQP 1.0 endpoints (MSG 19).
- Published benchmarks against Kafka and RabbitMQ (MSG 26).
- Size: 28 sub-issues, 9 Done (MSG 1–9), plus "MSG on CrossDB" (JAM-910 and JAM-911–919). Today's broker is C# (`Crossdock.Messaging`, about 44,400 lines).

**Hardest targets**

1. Throughput against Kafka and RabbitMQ on identical hardware and durability settings (MSG 26). Context: Confluent measured Kafka at 605 MB/s peak, and p99 5 ms at 200 MB/s, on 3× i3en.2xlarge with fsync left to the OS; RabbitMQ (mirrored, in-memory) reached 38 MB/s [S34] (vendor figures, context only).
2. Tail latency p99 and p99.9, end to end, with fsync per acknowledgement (MSG 26). Context: Redpanda (C++) reports p99.999 of 16.6 ms against Kafka's 1,801 ms at 75 MB/s with fsync after every batch [S35] (vendor figures, context only).
3. Durable append at the fsync floor. After DB 169, every append crosses into CrossDB.
4. Raft replication, leader failover and rebalancing while traffic runs (MSG 12). GC pauses would also delay heartbeats and elections **(inference)**.
5. Wire protocols (MSG 19): Kafka record batches with CRC32C, varints and AMQP 1.0 framing, parsed at line rate. Untrusted input, so rule 19 applies.

**Kernel mapping**

| Target | Kernel class |
| -- | -- |
| 1 Throughput | memory and SIMD (batch encode, CRC32C); I/O and syscalls |
| 2 p99 and p99.9 tails | allocation and GC tails |
| 3 Durable append on CrossDB | I/O and syscalls; interop |
| 4 Raft and rebalancing | I/O (network); allocation and GC tails (heartbeat jitter) |
| 5 Wire codecs | memory and SIMD |

**Measured results**

Not measured; JAM-940 ended as a decision record. Existing measurements of the C# broker:

- **MSG 1 (JAM-156):** append with fsync left to the OS is about 1 µs at p99 for single records; with fsync before acknowledgement it is about 1.4 to 2.5 ms at p50 (`docs/proof/JAM-156.md:109-110`).
- **MSG 2 (JAM-157):** keyed publish of 1.38–2.59 M records/s, in-process, 100-byte values (`docs/proof/JAM-157.md:80`).
- **MSG 9 (JAM-164),** on SQLite and interim: saturation write p99 of 942.11 ms in WAL mode, 8 writers, 1,000 events (`docs/proof/JAM-164.md:932`). The fsync floor is 1.470 ms p50 and 1.777 ms p99 (`docs/proof/JAM-164.md:918`).

**Prediction**

The research predicted for C#:

- **Throughput: meets** (measured MSG 1–4 rates; SIMD and spans available).
- **p99.9 with fsync under load: at risk** until GC tails are measured. MSG 26's comparison against Redpanda-class tails is where a GC pause would show.
- **Overall: at risk.**

For Rust: no GC, so no pauses from the runtime (F7); tails come only from our own code. The broker's storage was already moving into Rust (DB 168, DB 169).

**Alternatives and cost of switching**

- **C# (the current code):** Vector128/256/512, CRC32C intrinsics, spans and stack allocation (F2, F3). Gen0 and gen1 collections pause every thread (F1), and no document bounds them. Counter-evidence: Garnet reports p99.9 often under 300 µs [S29] (vendor figure). After DB 169 each log write is a P/Invoke into Rust; `SuppressGCTransition` is not allowed because the call does I/O (F5).
- **C++:** Redpanda shows the thread-per-core C++ design that leads the vendor tail charts [S35][S36]. Memory safety on untrusted wire parsers (F11, rule 19).
- **Zig:** no messaging product found; `Io` networking is immature (F13).
- **Market:** Kafka Java 90.4% and Scala 7.5%; Pulsar Java; Redpanda C++; RabbitMQ Erlang/OTP; NATS server Go [S37][S38].
- **Cost of the switch the user chose:** a rewrite of MSG 1–9 (about 44,400 lines, 9 done tickets and proofs); the 10 "MSG on CrossDB" tickets change scope; MSG 10–28 (19 tickets) are not started and are planned in Rust. The research's partial option (C# for routing, groups, the API and embedded mode, with only the data path in CrossDB) was not chosen.
- **New cost:** in embedded mode, a Rust broker crosses the C ABI for every produce and consume **(inference)**. See [Open questions](#open-questions).

**Recommendation**

The research did not recommend a whole-broker switch. It rated C# "at risk" on tails and named the GC-tail measurement as the deciding test.

**Decision**

Rust, standard library only (user, 2026-12-08). The C# broker is rewritten in Rust in JAM-910 and JAM-911–919. C# modules keep a thin C# client: Eventing's outbox and inbox, plus a client over the C ABI or the wire.

---

### ARCH (JAM-667)

**Goals**

- One build, two modes: a monolith, with in-process transport and the embedded broker; and distributed services over our own RPC and broker cluster.
- A from-scratch Netflix-style platform: registry, client load balancing, resilience, edge gateway, mesh control plane, mTLS and vault, config, delivery and canary analysis, chaos, cells, multi-region.
- Our own orchestrator (ARCH 58) and process runner (ARCH 59) on plain Linux.
- A sidecar proxy for non-.NET services such as the Rust CrossDB server (ARCH 56).
- Size: 59 sub-issues, none Done. 16 are in the CrossDB-first set.

**Hardest targets**

1. **Edge gateway (ARCH 23):** a from-scratch reverse proxy; "10,000 idle connections are held within a stated memory budget"; filters "dynamically loadable through config". Market bar: Cloudflare reports Pingora (Rust) uses "about 70% less CPU and 67% less memory" than its old NGINX-based service, with 5 ms lower median TTFB and 80 ms lower p95 [S31] (vendor figures, context only).
2. **Tail control (ARCH 16):** with one instance slow on 1% of calls at 1 s, p99 must drop by ≥ 5× while hedges stay within about 5% extra load. The runtime's own pauses add directly to p99.
3. **Internal RPC (ARCH 7):** binary framing over HTTP/2, a source-generated codec, deadline and cancel propagation; benchmarked against JSON over HTTP/1.1. The market reference is gRPC.
4. **Process runner (ARCH 59):** a static binary that starts each unit in mount, pid, net, user, ipc and uts namespaces, with cgroups v2 limits and seccomp, and no third-party container runtime.
5. **Mesh data plane (ARCH 18 proxyless; ARCH 56 sidecar),** with mTLS on every call (ARCH 19).
6. **Start-up of deployment units** for autoscaling, canaries and rolling deploys (ARCH 38, ARCH 41, ARCH 58).

**Kernel mapping**

| Target | Kernel class |
| -- | -- |
| 1 Gateway connection density and per-request CPU | I/O and syscalls; allocation and GC tails |
| 2 Hedging p99 | allocation and GC tails |
| 3 RPC codec | memory and SIMD; allocation |
| 4 Process runner | interop and startup, plus Linux process-creation semantics and static linking |
| 5 Mesh, mTLS | I/O and syscalls; interop |
| 6 Unit start-up | interop and startup |

**Measured results**

Not measured; JAM-940 ended as a decision record. No ARCH code exists, so there are no earlier measurements.

**Prediction**

The research predicted, for C# on .NET 10:

- **Control-plane and business services** (registry, config, resilience, delivery, chaos, workflow): **meets** with the JIT. They are not on a hot path measured against a hardware limit **(inference)**.
- **Edge gateway and RPC data path** (ARCH 7, 16, 23): **at risk** on p99 and memory per connection until GC tails are measured.
- **Process runner (ARCH 59): can't, as specified,** in pure C#. `unshare(2)`: "CLONE_NEWUSER requires that the calling process is not threaded", and CLONE_NEWPID implies CLONE_THREAD, which fails for a multithreaded caller [S32]. The .NET runtime is multithreaded **(inference)**, and a fully static .NET binary is not documented (F4).
- **Sidecar (ARCH 56): at risk.** Its job is to be cheap per hop, where a GC runtime pays most **(inference)**.

For Rust: no GC (F7), musl static targets (F9), and raw `clone3` and `unshare` from a single-threaded start-up path. Linkerd's data-plane proxy, Pingora and youki are Rust [S33].

**Alternatives and cost of switching**

- **C#:** Kestrel and `SocketsHttpHandler` are on rule 12's platform. NativeAOT gives faster start-up [S9][S11], but ARCH 23's dynamically loadable filters cannot load assemblies under AOT, and runtime-defined regexes lose compiled speed (F4). `SslStream` calls the OS TLS library **(not verified for the exact backend per OS)**.
- **C++:** Envoy is the reference sidecar and edge proxy [S33]. Memory-safety exposure on an internet-facing parser (F11) conflicts with rule 19.
- **Zig:** `Io.Evented` and `Io.Uring` lack networking (F13); no market proxy in Zig was found.
- **Market:** Envoy C++; NGINX C **(not verified; repo not checked)**; Pingora Rust; linkerd2-proxy Rust; Zuul and Eureka Java; YARP C# (excluded by rule 12); Kubernetes, Consul, Vault and runc Go; crun C; youki Rust [S33].
- **Cost:** no ARCH code exists (0 of 59 done), so nothing is rewritten. The research rated moving all of ARCH off C# as not viable, because monolith mode hosts the .NET modules in-process **(inference)**. See [Open questions](#open-questions).

**Recommendation**

The research recommended C# for the control plane, and Rust std-only for ARCH 59 and optionally ARCH 56 and the gateway (ARCH 23 with 24).

**Decision**

Rust, standard library only, for ARCH (user, 2026-12-08). The ARCH lane of the CrossDB-first order builds in Rust, in `arch/`.

---

### OBS (JAM-580)

**Goals**

- Supply chain observability that competes with Splunk: OTLP ingest and pipelines; metrics, trace and log stores, query, search and live tail; alerting, dashboards, SLOs, business transaction tracing and KPIs; AI investigation, APM, RUM, synthetics and profiling; enterprise features and a SIEM.
- Every module is observable by default (rule 8). OBS never builds its own storage engine; storage, scan and full text run on CrossDB through DB 170.
- Size: 85 sub-issues, none Done.

**Hardest targets**

1. High-cardinality metrics (OBS 5): one million active series; a query by one SKU returns "in the target time recorded in the proof". No number yet.
2. OTLP ingest (OBS 2): our own protobuf decoder, gzip, partial success and backpressure. References: the OpenTelemetry Collector (Go) and Vector (Rust); no figures collected.
3. Live tail (OBS 8): "A live tail shows a new matching event within two seconds of ingest".
4. Search-time field extraction (OBS 8): regex and delimiter extractors defined at run time.
5. Continuous profiling (OBS 55) through EventPipe, within a measured overhead budget. No number.
6. Pipelines, stream processing and tail-based sampling (OBS 16, OBS 57).

**Kernel mapping**

| Target | Kernel class |
| -- | -- |
| 1 Metrics ingest and query | I/O (CrossDB); interop |
| 2 OTLP decode, gzip | memory and SIMD |
| 3 Live tail | I/O and syscalls; allocation and GC tails |
| 4 Runtime-defined regex | run-time code generation (JIT against AOT) |
| 5 Profiling overhead | runtime diagnostics support |
| 6 Pipelines, tail sampling | allocation and GC tails |

**Measured results**

Not measured; JAM-940 ended as a decision record. No OBS code exists.

**Prediction**

**C# on .NET 10 (JIT): meets.** The heavy storage, scan and index work is on CrossDB. **At risk** only for ingest-path p99 under GC load (targets 2 and 6), and for any decision to ship OBS nodes as NativeAOT: runtime regexes fall back to the interpreter (F4, S12), and AOT CPU profiling is partial and heap analysis unsupported (S10). OBS query and ingest nodes should therefore stay on the JIT **(inference)**.

**Alternatives and cost of switching**

- **Rust:** the scan, compression and full-text kernels already sit in CrossDB. Vector, Quickwit and InfluxDB 3 are Rust [S39]. Rust std has no regex engine, so CrossDB's DB 73 or our own would be needed **(not verified that DB 73 covers regex)**.
- **C++:** ClickHouse is the C++ columnar reference [S39]; its scan path maps to CrossDB, not to OBS's C# layer.
- **Zig:** no observability product found; I/O immaturity applies (F13).
- **Market:** Splunk **(not verified)**; Elasticsearch Java; ClickHouse C++; Prometheus, VictoriaMetrics, Loki, Mimir, Tempo and the OpenTelemetry Collector Go; Vector, Quickwit and InfluxDB 3 Rust [S39].
- **Cost:** 0 of 85 done. Moving only the ingest hot path (OBS 2, 16, 57) to Rust re-scopes about 3 tickets; rule 8's OBS Contracts are C#, so the contract layer stays C#.

**Recommendation**

C# with the JIT (research, preliminary).

**Decision**

Decided at epic start (user, 2026-12-08). C# on .NET until then.

---

### OMS (JAM-14)

**Goals**

- One order model for B2B, B2C and agent orders (OMS 1/4: JAM-114, JAM-116).
- Network-wide promising on the IMS ledger. ATP/CTP moved to PLN 37 (JAM-320); OMS 8 keeps reservations and the delivery date at cart (JAM-120).
- Rule-plus-optimisation sourcing with re-sourcing (OMS 12, JAM-124), and replay of history (OMS 13, JAM-125; OMS 36, JAM-145).
- Peak scale with public benchmarks (OMS 34, JAM-143).

**Hardest targets**

No OMS ticket gives a latency or throughput number. JAM-143: "Target peak volumes (orders per minute, lines per order, concurrent promises) are set at design time."

1. Promise at cart: "Two carts cannot both reserve the last unit" (JAM-120).
2. Sourcing optimisation over cost, speed, margin, capacity and carbon (JAM-124).
3. Replay of "a year of simulated orders" (JAM-125) and "A month of orders replays in the sandbox" (JAM-145).
4. Peak concurrent promises and orders (JAM-143).
5. Price lookup with an explanation, shared with Billing and CPQ (OMS 14, JAM-126).

Market context: Fluent Commerce claims "See what's in stock in 10ms" [M-OMS1]; commercetools claims "400,000 orders per hour handled at peak" [M-OMS2]. Neither gives a method.

**Kernel mapping**

| Target | Kernel class |
| -- | -- |
| Promise / last-unit reservation | memory and atomics, plus I/O to the ledger (CrossDB) |
| Sourcing optimisation | solver |
| Year-long replay | allocation/GC plus memory |
| Peak promises | allocation/GC tails plus I/O |
| Price lookup | memory plus rule evaluation (shared with PRM) |

**Measured results**

Not measured; JAM-940 ended as a decision record.

**Prediction**

**C# (JIT): meets** for promise, peak, replay and pricing. **At risk** only for the sourcing solver, if it must match C++-class solve times. Context: C# beats C++ on fannkuch-redux (2.35 s against 3.33 s) but loses on binary-trees (6.40 against 1.01) [B4]; a solver that avoids per-node allocation should be competitive.

**Alternatives and cost of switching**

- Market: Manhattan Active Omni (Debian `openjdk` base image; "most microservices are written in Java" is a snippet only) [M-OMS3]; Salesforce "primarily written in Java" (2014) [M-OMS4]; Fluent Commerce's extension SDK is Java, core **not verified** [M-OMS5]; IBM Sterling deployed as a Java EE EAR, Java inferred [M-OMS6]; Kibo and NetSuite **not verified**.
- Whole epic: high cost, no evidence for it. Solver only: medium. The sourcing solver should be the same kernel as TMS 29's Crossdock.Optimization (JAM-257).

**Recommendation**

C# with the JIT; decide the solver's language once, with TMS (research, preliminary).

**Decision**

Decided at epic start (user, 2026-12-08).

---

### WMS (JAM-84)

**Goals**

- A WMS on the IMS ledger's locations: layout, tasks, devices, automation, labor, yard and 3PL (JAM-84).
- A new site live "in weeks without code forks" (JAM-84, JAM-227).
- Vendor-neutral robot control through VDA 5050 (WMS 22, JAM-201).
- Optimisation AI (JAM-215), computer vision (JAM-218), and a digital twin (JAM-219, JAM-204, JAM-21).

**Hardest targets**

1. Task engine with real-time re-planning (WMS 21, JAM-200). No number.
2. Robot control deciding "second by second" (JAM-201), with downtime-aware routing (JAM-203).
3. Combinatorial optimisers: waves (JAM-196), pick paths (JAM-16), cartonization (JAM-197), slotting (JAM-194), optimisation AI (JAM-215). No time budget.
4. Twin: "Replaying a seeded day at three times volume shows where the bottleneck forms" (JAM-219); "Two runs with the same seed give identical event logs" (JAM-204).
5. Edge mode: a site keeps working with the cloud cut for an hour; "an upgrade runs during a seeded load test with no failed requests" (JAM-225).
6. Computer vision: pick, pack and pallet verification (JAM-218). No latency figure.

**Kernel mapping**

| Target | Kernel class |
| -- | -- |
| Task engine re-planning | allocation/GC tails plus memory |
| Robot control (VDA 5050) | allocation/GC tails plus I/O |
| Batching, paths, cartonization, slotting | solver |
| Twin / discrete-event simulation | memory plus allocation/GC; determinism |
| Edge mode | interop/startup plus I/O |
| Computer vision | ML inference |

**Measured results**

Not measured; JAM-940 ended as a decision record.

**Prediction**

- **C# (JIT or NativeAOT): meets** for the task engine, waves, paths, slotting, cartonization, the twin and edge mode, if hot paths are allocation-free.
- **At risk** for robot control only if a sub-10 ms tail is ever required; no such number exists. At "second by second" cadence a millisecond-order GC pause would be inside budget, but that is **not verified**.
- **At risk** for computer-vision inference. C# has `Vector512` [L1, L2] but no general loop auto-vectorization [L2], no BFloat16 [L19], no TensorPrimitives in the shared framework [L13] and experimental SVE [L4]. On mandelbrot, C# JIT took 3.23 s against 0.89 s for C++ [B3] (context, not a bound).

**Alternatives and cost of switching**

- Market: Manhattan Active WM (Debian `openjdk` base image) [M-WMS1]; SAP EWM ABAP [M-WMS2]; Blue Yonder **not published** [M-WMS3]; Oracle WMS Cloud Python via a Django snippet, **not verified** [M-WMS4]; Körber/Infios and Infor **not verified**. Staples ships "2.5 million units per day from 36 fulfillment centers" on Manhattan [M-WMS5].
- Computer vision is a contained kernel across a C ABI: medium cost, in Rust. Robot control in Rust would be a separate edge process. Whole epic: high, and unjustified.

**Recommendation**

C#; decide the CV kernel's language once, shared with RMS (research, preliminary).

**Decision**

Decided at epic start (user, 2026-12-08).

---

### IMS (JAM-12)

**Goals**

- A "real-time, multi-owner stock ledger at bin, lot, serial and license-plate grain" (JAM-12).
- Immutable, double-entry ledger; balances are projections with as-of queries (IMS 1, JAM-85).
- Never promise a unit twice (JAM-89); allocation is idempotent (JAM-15). Channels see availability "within seconds" (JAM-90).

**Hardest targets**

1. Ledger write path and projections across eight dimensions (JAM-85). No number.
2. "Two concurrent reservations for the last unit: one succeeds, one gets a typed error" (JAM-89, JAM-15).
3. Channel sync "within seconds" (JAM-90).
4. "A 10,000-row import with seeded errors reports each bad row and field and applies nothing until approved" (JAM-108).
5. Genealogy and recall, plus "A 24-hour trace export for FSMA 204" (JAM-101), a regulatory limit.
6. Phantom and anomaly scans; the engine moved to OBS 34 (JAM-614).

**Kernel mapping**

| Target | Kernel class |
| -- | -- |
| Ledger append and projections | I/O (fsync, in CrossDB) plus memory |
| Last-unit reservation | memory and atomics plus I/O |
| Channel sync | I/O (outbox to MSG) |
| Bulk import | memory/SIMD (parsing) plus allocation |
| Genealogy traversal | memory (graph walk) |

**Measured results**

Not measured; JAM-940 ended as a decision record.

**Prediction**

**C# (JIT): meets.** The hard parts run in CrossDB (Rust). Parsing 10,000 rows is small for any language; the vectorized span API citations were **not fetched**. Graph walks are memory-latency bound, where layout matters more than language. "Within seconds" is three orders of magnitude above any GC pause concern.

**Alternatives and cost of switching**

- Market: Cin7 C#/.NET (maker's Lever posting; snippet) [M-IMS1]; Katana React, Node.js, TypeScript (about 4 years old) [M-IMS2]; NetSuite core not published, SuiteScript extensions [M-IMS3]; Fishbowl and Linnworks **not verified**.
- High cost for the whole epic, with no candidate kernel.

**Recommendation**

C# (research, preliminary).

**Decision**

Decided at epic start (user, 2026-12-08).

---

### PLN (JAM-100)

**Goals**

- Mid-market planning on an "enterprise-grade architecture … millions of series, hundreds of planners, multi-entity" (JAM-100).
- The epic already states: "Statistical, ML and tournament engines are built from scratch in .NET"; a foundation model trained in Python/PyTorch and run in .NET "through ONNX" (PLN 6, JAM-290); customer models are ONNX files in a sandbox (PLN 48).
- The planning store is on CrossDB (PLN 1, JAM-285; PLN 2, JAM-286), scaling out later (PLN 61, JAM-899).
- "forecasting and solving logic runs as C# in .NET workers" (PLN 3, JAM-287).

**Hardest targets**

1. "A seeded cube of at least one million series loads, and a scan over one measure returns within a set time budget" (JAM-285). Budget not set.
2. "A branch is created in constant time" (JAM-285); "A scenario branch opens in seconds" (JAM-322).
3. "A typical edit returns within a few seconds" on one million series (JAM-286, JAM-303).
4. "a run over millions of series finishes in a set window"; "Adding a worker shortens the run" (JAM-287).
5. Foundation-model and tournament inference (JAM-292, JAM-291).
6. Solvers: MRP/DRP (JAM-318), MEIO (JAM-332), constrained supply (JAM-333, reusing TMS 29).
7. "Live in a day" (JAM-305).

Market context: Anaplan Polaris "over 100 million data points in just over a second" [M-PLN1]; Lokad "Processing several terabytes in a few hours is a performance target", on .NET [M-PLN2]; Kinaxis "unlimited scenarios in seconds" [M-PLN3]. No method is given.

**Kernel mapping**

| Target | Kernel class |
| -- | -- |
| Column scan over 1M+ series | memory/SIMD; in CrossDB |
| Constant-time branch | memory (copy-on-write); CrossDB |
| Incremental recalculation | memory plus SIMD; CrossDB and C# |
| Forecast run | compute-bound numeric |
| Foundation model / tournament | ML inference |
| MRP / MEIO / constrained supply | solver |

**Measured results**

Not measured; JAM-940 ended as a decision record.

**Prediction**

- **C# (JIT): meets** for orchestration, statistical forecasting fan-out, the grid and recalculation logic. FP context: spectral-norm C# NativeAOT 0.74 s against C++/Rust 0.72 s; n-body C# 3.13–3.20 s against C++ 2.15 s [B1, B2], so roughly 1.0–1.5× on scalar FP (context only).
- **At risk** for foundation-model inference: hand-written `Vector512` [L1], no BFloat16 [L19], TensorPrimitives not in the shared framework [L13].
- **At risk** for the solvers (shared with TMS).

**Alternatives and cost of switching**

- Market: Kinaxis C++ (careers postings, now HTTP 410; snippets) [M-PLN4]; o9 "Major part of the code is written in C#" [M-PLN5]; Lokad "all of Envision runs on .NET 5" [M-PLN2]; Anaplan Hyperblock "in-memory, Java-based" **(not verified)** [M-PLN6]; RELEX engine language not published, careers ads say Java [M-PLN7]; SAP IBP, Blue Yonder, ToolsGroup **not verified**.
- Inference kernel to Rust: medium. Forecast workers to Rust: medium-high (JAM-287 says C#). Whole epic: high.

**Recommendation**

C#; inference and solver kernels to be decided as shared kernels (research, preliminary).

**Decision**

Decided at epic start (user, 2026-12-08).

---

### TMS (JAM-228)

**Goals**

- A shipper/3PL TMS plus Crossdock.Fleet; North America first (JAM-228).
- "Build, don't buy": our own tracking network, LTL tariff engine and "our own optimization solver", Crossdock.Optimization (TMS 29, JAM-257), shared with WMS, OMS and PLN.
- Continuous re-optimisation (TMS 31, JAM-259).

**Hardest targets**

1. "A benchmark shows rates return in under a second" (JAM-230); "A rate benchmark at production volume stays under a second" (JAM-281). The only hard number in TMS.
2. VRP with time windows: "returns a good answer within a set time limit", recorded against Solomon best-known solutions (JAM-257).
3. Load building with a 3D stacking check (JAM-258).
4. "A late order is added to an existing un-tendered load without rebuilding the whole plan" (JAM-259).
5. Tracking and ETA that "updates with each position" (JAM-241, JAM-242).
6. Replay of "three months of seeded history" (JAM-260).

**Kernel mapping**

| Target | Kernel class |
| -- | -- |
| Sub-second rating | memory plus rule evaluation |
| VRPTW solver | solver |
| 3D load fit | solver |
| Continuous re-optimisation | solver plus allocation/GC tails |
| Tracking/ETA | I/O plus ML inference |

**Measured results**

Not measured; JAM-940 ended as a decision record.

**Prediction**

- **C# (JIT): meets** for rating, tendering, tracking and ETA.
- **At risk** for the VRP and 3D-fit solver against C++-class solve times. Not "can't": no source shows a language cap. Context: fannkuch-redux C# 2.35 s against C++ 3.33 s; n-body C# 3.20 s against 2.15 s [B4, B1].
- This is the most important kernel decision among the business epics, because OMS, WMS and PLN reuse Crossdock.Optimization.

**Alternatives and cost of switching**

- Market: Oracle OTM on WebLogic 12c and Java 8, with FICO Xpress bundled [M-TMS3]; Manhattan Active TM "Java, Spring framework, Docker, and Kubernetes" [M-TMS4]; OR-Tools "We wrote OR-Tools in C++" [M-TMS5]; VROOM "written in C++20" [M-TMS1]; OSRM C++ [M-TMS2]; Timefold Java/Kotlin [M-TMS6]; Blue Yonder, MercuryGate, e2open, Descartes **not verified**. Descartes claims "millions of calculations per minute" with no method [M-TMS7].
- Solver library in Rust behind a C ABI: medium. Callers would cross once per solve, so interop is small relative to solve time; **not verified** until the boundary is measured.

**Recommendation**

C#; measure the solver kernel in C# and Rust on the Solomon instances (research, preliminary).

**Decision**

Decided at epic start (user, 2026-12-08).

---

### RMS (JAM-535)

**Goals**

- A `Crossdock.Returns` module for the whole reverse flow, B2B and B2C, standalone-capable (JAM-535).
- Disposition picks "the outcome with the highest net recovery value" (RMS 10, JAM-545).
- RMS 31–34 (AI) are blocked by Platform 3 (JAM-154).

**Hardest targets**

No RMS ticket gives a latency or throughput number.

1. Policy evaluation for "every request, from a CRM case, a portal or an API" (JAM-537).
2. Disposition over 8 outcomes, idempotent (JAM-545).
3. Fraud score: "a low-risk customer still gets an instant refund" (JAM-558).
4. Resale-price model must beat the price-table baseline (JAM-568).
5. Photo damage detection (JAM-567).
6. "300 units become 3 manifested lots" (JAM-552); multi-tenant 3PL use (JAM-575).

**Kernel mapping**

| Target | Kernel class |
| -- | -- |
| Policy and disposition rules | memory (rule evaluation) |
| Fraud score at refund | ML inference plus allocation/GC tails |
| Resale-price model | ML inference |
| Photo damage detection | ML inference |
| Liquidation lotting | solver |

**Measured results**

Not measured; JAM-940 ended as a decision record.

**Prediction**

**C# (JIT): meets** for everything except photo damage detection, which is **at risk** and is the same CV kernel as WMS (JAM-218) [L2, L13, L19]. Runtime codegen for rules works under the JIT [L7].

**Alternatives and cost of switching**

- Market: Loop Returns, Narvar, Happy Returns, Optoro, ReverseLogix **not published by the makers**; aggregator job ads only, **not verified**.
- No module-level switch is indicated. The CV kernel's cost is counted once, in WMS.

**Recommendation**

C# (research, preliminary).

**Decision**

Decided at epic start (user, 2026-12-08).

---

### VMS (JAM-418)

**Goals**

- The system of record for vendors. "Live in days, vendors onboarded in hours" (JAM-418).
- Owns the shared sanctions-screening engine (VMS 8, JAM-426) and the bank-change shield (VMS 9, JAM-427).

**Hardest targets**

1. Sanctions screening with "Fuzzy name matching with scores", re-screening on every vendor or list change (JAM-426). No number.
2. "A spreadsheet of 1,000 vendors with 10 bad rows loads 990 and lists the 10 errors" (JAM-420).
3. Same-day import and review of 2,000 vendors (JAM-433).
4. Bank-change and invoice anomaly scoring (JAM-427, JAM-464).
5. Event-driven scorecards and an early-warning score (JAM-441, JAM-437).

Market context: LSEG World-Check One "Screenings Per Hour = 2000", response times "from 2 seconds to 50 seconds", seen only in a search snippet. **Not verified** [M-VMS1].

**Kernel mapping**

| Target | Kernel class |
| -- | -- |
| Fuzzy name matching, full re-screen | memory/SIMD plus parallelism |
| Near-duplicate detection | memory/SIMD |
| Anomaly scoring | ML inference (small, tabular) |
| Scorecards | I/O |

**Measured results**

Not measured; JAM-940 ended as a decision record.

**Prediction**

**C# (JIT): meets.** Fuzzy matching is integer and byte work that C# vectorizes by hand [L1], the class where C# was close to or faster than C++ [B2, B4], and it suits TPL [L14]. Unicode name normalization falls under rule 19, which favours `string.Normalize` in the app.

**Alternatives and cost of switching**

- Market: Coupa "a Ruby and Rails shop" (2013 press) [M-VMS2]; SAP Fieldglass, Beeline, Dow Jones, LSEG **not verified**.
- Moving screening out of C# would lose `string.Normalize` under rule 19; Rust std has no Unicode normalization (`CLAUDE.md`, rule 19). High cost.

**Recommendation**

C# (research, preliminary).

**Decision**

Decided at epic start (user, 2026-12-08).

---

### PRM (JAM-495)

**Goals**

- One incentives engine for discounts, coupons, loyalty, gift cards, memberships and coalitions (JAM-495).
- Its own typed DSL, "compiled to cached in-memory delegates" (PRM 1, JAM-496).
- Real-time cart evaluation with explanations and exact rollback (PRM 2, JAM-497).
- A double-entry ledger (PRM 7, JAM-509); multi-region with no overspend (PRM 39, JAM-534).

**Hardest targets**

1. **"p99 is under 20 ms per cart evaluation at 5,000 evaluations per second on one node with 1,000 live campaigns, and throughput grows when a second node is added"** (JAM-497). The hardest explicit number in the business epics.
2. "A campaign with a 1,000 USD cap stops at 1,000 USD under a parallel load test, never over" (JAM-502), across regions too (JAM-534).
3. "Across a randomized test of 100,000 movements, the sum of all postings is zero per unit" (JAM-509).
4. DSL compiled "once per version" (JAM-496); stacking groups within the PRM 2 budget (JAM-501).
5. Peak load with scale-out (JAM-534); replay of "last month's carts" (JAM-518).

Market context: Voucherify claims "sub 50ms API responses" [M-PRM1]; Talon.One documents rate limits, not latency [M-PRM2]. The "40 ms" and "50 ms" Talon.One claims are already marked unverified in the epic.

**Kernel mapping**

| Target | Kernel class |
| -- | -- |
| 20 ms p99 at 5,000 eval/s | allocation/GC tails plus memory |
| DSL compilation to delegates | runtime codegen (JIT availability) |
| Budget caps under concurrency | memory and atomics (CrossDB DB 33, JAM-760) |
| Ledger | I/O (CrossDB) |

**Measured results**

Not measured; JAM-940 ended as a decision record.

**Prediction**

- **C# (JIT): meets,** and the JIT fits better than NativeAOT. Under the JIT, `System.Linq.Expressions` compiles to IL, optimised by Dynamic PGO and tiering [L2]; NativeAOT interprets expressions [L7].
- The 20 ms p99 is reachable if evaluation allocates almost nothing. No absolute pause figure is published [L3]; that a 20 ms tail is generous against commonly reported pauses is **not verified**.
- No alternative language offers runtime codegen without building it ourselves. Talon.One uses an interpreter in Go [M-PRM3].

**Alternatives and cost of switching**

- Market: Talon.One Go, "The Talon.One API is written in Golang including unit tests and an interpreter" [M-PRM3]; Voucherify **not verified**; commercetools **not verified**.
- High cost: we would lose the JIT-compiled delegates (JAM-496's design) and build an interpreter or our own code generator.

**Recommendation**

C# on the JIT (research, preliminary).

**Decision**

Decided at epic start (user, 2026-12-08).

---

### PIM (JAM-49)

**Goals**

- The golden product record with typed values per product, attribute, locale and channel; event sourcing and BCNF/4NF/5NF; on EF Core and SQLite today (JAM-49).
- Syndication through EDI 832, GDSN, marketplaces and agentic feeds, plus governed MCP writes.
- An API with keyset paging, "default 100, max 1000" (JAM-49).
- The module exists: `src/Modules/Crossdock.Pim`, with `benchmarks/Crossdock.Pim.Benchmarks`.

**Hardest targets**

1. PIM 24 (JAM-73): "the PIM stays fast at tens of millions of SKUs"; done when "a load test against a generated catalog of tens of millions of SKUs meets agreed search and delivery latency targets". Targets not set.
2. Completeness per channel, locale and retailer, and "A query that lists the products not ready for each channel" (JAM-54).
3. "exactly one valid 832 transaction for each subscribed partner" (JAM-56).
4. Matching: "GTIN first and fuzzy comparison second" (JAM-61).
5. Feeds and asset renditions on a schedule (JAM-66, JAM-57).

Market context: Akeneo defines a "large" catalog as 1,000,000 products, 1,000 attributes, 4 locales and 2 channels, with no timings [M-PIM1].

**Kernel mapping**

| Target | Kernel class |
| -- | -- |
| Search and faceting at 10M+ SKUs | memory/SIMD; likely CrossDB full text (DB 73, JAM-800) |
| Delivery API | allocation/GC tails plus I/O |
| Completeness aggregates | memory/SIMD (DB 83, JAM-810) |
| Ingestion and fuzzy matching | memory/SIMD; shares the VMS kernel |
| Image renditions | memory/SIMD |

**Measured results**

Not measured; JAM-940 ended as a decision record. The existing PIM benchmark covers 1,000,000 items (`benchmarks/Crossdock.Pim.Benchmarks`); the research cites no result from it.

**Prediction**

**C# (JIT): meets** for the module. Search and faceting at tens of millions of SKUs are **at risk only if built outside CrossDB**. Bitset AND and popcount over `Vector512<ulong>` are in-box [L1]. Image resampling is the mandelbrot class (C# 3.23 s against C++ 0.89 s [B3]), but renditions are scheduled.

**Alternatives and cost of switching**

- Market: Akeneo PHP, Symfony [M-PIM2]; Pimcore PHP [M-PIM3]; inRiver extension API "Requires C# programming", core not stated [M-PIM4]; Stibo STEP Java extensions, core not stated [M-PIM5]; Salsify Ruby (2015) [M-PIM6]; Syndigo **not verified**.
- High cost: EF Core, event sourcing and the existing code would be rewritten. No candidate kernel outside CrossDB.

**Recommendation**

C# (research, preliminary).

**Decision**

Decided at epic start (user, 2026-12-08).

---

### CRM (JAM-345)

**Goals**

- An AI-native CRM that scales past 20 reps (JAM-345).
- A single customer graph with a flexible object model (CRM 1, JAM-346).
- "Every interaction under 100 ms" (CRM 11, JAM-356).
- Identity resolution, time travel and real-time events (CRM 26, JAM-371). Forecasting as a range (CRM 29, JAM-374).

**Hardest targets**

1. "95th percentile under 100 ms on a seeded dataset"; "A change that breaks the budget fails CI" (JAM-356).
2. "one query walks those links"; custom objects "in under ten minutes, with no deploy" (JAM-346).
3. "A product-usage event appears on the timeline within seconds"; "A deal is viewed as it was 60 days ago" (JAM-371).
4. "A bulk edit of 500 records changes all of them and records each change in the audit log" (JAM-352).
5. "A CSV of 10,000 contacts imports" with duplicate detection (JAM-360).
6. Forecast as a P10–P90 range with a year-long backtest (JAM-374); scoring and routing (JAM-378).

**Kernel mapping**

| Target | Kernel class |
| -- | -- |
| 100 ms p95 interactions | I/O plus allocation/GC tails |
| Graph traversal, time travel | memory plus I/O; CrossDB (DB 66, DB 75) |
| Timeline within seconds | I/O |
| Import and dedup | memory/SIMD; shares the VMS kernel |
| Forecast range | compute-bound numeric (Monte Carlo) |

**Measured results**

Not measured; JAM-940 ended as a decision record.

**Prediction**

**C# (JIT): meets.** 100 ms p95 is dominated by database round trips and network. Monte Carlo is the n-body/spectral-norm class, about 1.0–1.5× C++ in context figures [B1, B2], with TPL fan-out [L14].

**Alternatives and cost of switching**

- Market: Salesforce "primarily written in Java" (2014) [M-OMS4]; HubSpot "Backend: Java" (careers page; snippet) [M-CRM1]; Dynamics 365 / Dataverse core not published, Azure SQL tier [M-CRM2, M-CRM3]; Zoho, Attio, Pipedrive, Freshworks not researched.
- High cost, nothing gained.

**Recommendation**

C# (research, preliminary).

**Decision**

Decided at epic start (user, 2026-12-08).

---

### Platform (JAM-151)

**Goals**

- Shared capabilities built once: EDI engine (JAM-152), supplier portal (JAM-153), agent framework (JAM-154), API/events/MCP layer (JAM-155) and enterprise relational databases (JAM-344).
- JAM-344 is in the CrossDB-first set, because DB 59 (JAM-786) is blocked by it.

**Hardest targets**

No Platform ticket gives a latency or throughput number.

1. X12 engine: parse and generate, envelopes, 997/999 acknowledgements. "The same interchange received twice is handled once" (JAM-152).
2. API and MCP layer: idempotency keys, RFC 9457 errors, MCP writes with dry run, approval and rollback (JAM-155).
3. Agent framework: "A past decision replays … with the same result" (JAM-154).
4. One EF Core model on SQLite, PostgreSQL and SQL Server (JAM-344).
5. "A supplier cannot see another supplier's data" (JAM-153).

Market context: Stedi's blog title "Process EDI files up to 500MB (and growing)" (title only) [M-PLT1].

**Kernel mapping**

| Target | Kernel class |
| -- | -- |
| X12 parsing | memory/SIMD plus allocation |
| API/MCP layer | I/O plus allocation/GC tails |
| Agent framework | I/O; determinism |
| Enterprise databases | I/O (EF Core providers) |
| Portal | I/O |

**Measured results**

Not measured; JAM-940 ended as a decision record.

**Prediction**

**C# (JIT): meets.** X12 parsing is byte scanning that C# supports in-box [L1]; the vectorized-search API citations were **not fetched**. It is a rule 19 parser. EF Core exists only in .NET and ties JAM-344 to it.

**Alternatives and cost of switching**

- Market: IBM Sterling B2B Integrator Java ("JDK version is now upgraded to version 17.0.19+10") [M-PLT2]; Cleo Harmony Java 8 OpenJDK (snippet; 403) [M-PLT3]; Stedi Rust only in aggregator ads, **not verified**; SPS Commerce **not verified**.
- Very high for JAM-344, high for the rest. An X12 parser in Rust adds a C ABI per document and its own rule 19 fuzzing, with no measured gain.

**Recommendation**

C# (research, preliminary).

**Decision**

Decided at epic start (user, 2026-12-08).

---

## Open questions

The research raised these. Each is for the epic's start, or for the ticket named.

1. **ARCH 59 can't be built in pure C#.** It needs a static binary and namespace set-up in a single-threaded process [S32] (F4). **Now moot:** ARCH is Rust.
2. **ARCH 23's dynamically loadable filters against AOT.** NativeAOT cannot load assemblies (F4). ARCH is now Rust, so the question becomes how filters load in a std-only Rust binary. Open for ARCH 23.
3. **ARCH's monolith mode.** The research inferred that the ARCH chassis must be .NET, because monolith mode hosts the .NET modules in-process **(inference)**. With ARCH in Rust, how monolith mode hosts the C# modules is open for ARCH 4 and ARCH 9.
4. **PLN's "through ONNX" conflicts with rule 12.** JAM-100 and JAM-290 say the foundation model runs in .NET "through ONNX". ONNX Runtime is a third-party C++ library [E1], which rule 12 forbids. Either we write our own ONNX-format executor, or the user approves an exception.
5. **TensorPrimitives isn't on the allowed list.** It is a NuGet package, not in the shared framework [L13].
6. **PRM 1's compiled delegates need the JIT.** NativeAOT interprets `System.Linq.Expressions` and forbids Reflection.Emit [L7]. PRM must stay on the JIT, or its DSL becomes an interpreter.
7. **The C#→Rust call cost is now on every MSG and CrossDB operation, and isn't measured yet.** The per-call transition cost is not published [L23]. With MSG in Rust, embedded mode crosses the boundary for every produce and consume **(inference)**. `SuppressGCTransition` does not apply to calls that do I/O (F5). Whether the C# client uses the C ABI or the wire is not decided in this record.
8. **The shared solver and ML-inference kernels.** Crossdock.Optimization (TMS 29, JAM-257) is reused by OMS, WMS and PLN. Inference (GEMM, convolution, attention) serves WMS CV, RMS photos and the PLN foundation model. Each is one decision, not one per epic.
9. **Few tickets have numeric targets.** The only hard numbers are PRM 2 (20 ms p99 at 5,000/s with 1,000 campaigns), CRM 11 (100 ms p95), TMS rating (under 1 s), PLN 2 ("a few seconds" per edit on 1M series), PIM 24 ("tens of millions of SKUs") and PLN 22 (under 24 h to first forecast). Predictions for the other epics are bounded by having no number to test.
10. **OBS deployment mode.** If ARCH or OBS ships NativeAOT units, runtime regexes and profiling lose capability (F4, S10, S12).
11. **Zig `std.Thread.Pool` was removed in 0.16.0** [Z4]. This matters only if Zig is ever reconsidered.

## Sources

### Infrastructure research (S1–S39)

- S1 Garbage collector config settings: https://learn.microsoft.com/en-us/dotnet/core/runtime-config/garbage-collector
- S2 Background GC: https://learn.microsoft.com/en-us/dotnet/standard/garbage-collection/background-gc
- S3 Latency modes: https://learn.microsoft.com/en-us/dotnet/standard/garbage-collection/latency
- S4 Satori discussion (experimental, third-party figures): https://github.com/dotnet/runtime/discussions/115627
- S5 What's new in .NET 8 runtime: https://learn.microsoft.com/en-us/dotnet/core/whats-new/dotnet-8/runtime
- S6 What's new in .NET 10 runtime: https://learn.microsoft.com/en-us/dotnet/core/whats-new/dotnet-10/runtime
- S7 Vector512 API: https://learn.microsoft.com/en-us/dotnet/api/system.runtime.intrinsics.vector512
- S8 NativeAOT optimizing (instruction sets): https://github.com/dotnet/runtime/blob/main/src/coreclr/nativeaot/docs/optimizing.md
- S9 Native AOT deployment overview and limitations: https://learn.microsoft.com/en-us/dotnet/core/deploying/native-aot/
- S10 Native AOT diagnostics: https://learn.microsoft.com/en-us/dotnet/core/deploying/native-aot/diagnostics
- S11 ASP.NET Core support for Native AOT: https://learn.microsoft.com/en-us/aspnet/core/fundamentals/native-aot
- S12 Regex source generators: https://learn.microsoft.com/en-us/dotnet/standard/base-types/regular-expression-source-generators
- S13 NativeAOT compiling (static ICU and OpenSSL only): https://github.com/dotnet/runtime/blob/main/src/coreclr/nativeaot/docs/compiling.md
- S14 SuppressGCTransitionAttribute: https://learn.microsoft.com/en-us/dotnet/api/system.runtime.interopservices.suppressgctransitionattribute
- S15 P/Invoke: https://learn.microsoft.com/en-us/dotnet/standard/native-interop/pinvoke
- S16 Phoronix on the .NET io_uring socket PR (secondary): https://phoronix.com/news/microsoft-dotnet-io-uring
- S17 Rust async book, "Why async": https://rust-lang.github.io/async-book/01_getting_started/02_why_async.html
- S18 `std::arch`: https://doc.rust-lang.org/std/arch/index.html
- S19 Portable SIMD tracking issue: https://github.com/rust-lang/rust/issues/86656
- S20 rustc platform support: https://doc.rust-lang.org/rustc/platform-support.html
- S21 Herb Sutter, March 2026 trip report ("C++26 is done"): https://herbsutter.com/2026/03/
- S22 Herb Sutter, June 2024 trip report (P2300 adopted): https://herbsutter.com/2024/07/02/trip-report-summer-iso-c-standards-meeting-st-louis-mo-usa/
- S23 Herb Sutter, November 2024 trip report (P1928 std::simd): https://herbsutter.com/2024/11/
- S24 NSA CSI "Software Memory Safety": https://media.defense.gov/2022/Nov/10/2003112742/-1/-1/0/CSI_SOFTWARE_MEMORY_SAFETY.PDF
- S25 Zig language reference, Vectors: https://ziglang.org/documentation/master/#Vectors
- S26 Zig 0.17.0 release notes: https://ziglang.org/download/0.17.0/release-notes.html
- S27 Zig 0.16.0 release notes: https://ziglang.org/download/0.16.0/release-notes.html
- S28 TigerBeetle, "A Database Without Dynamic Memory Allocation": https://tigerbeetle.com/blog/2022-10-12-a-database-without-dynamic-memory/
- S29 Garnet project overview (written in C#; p99.9 claim): https://www.microsoft.com/en-us/research/project/garnet/overview/
- S30 GitHub linguist language API (`https://api.github.com/repos/<owner>/<repo>/languages`), fetched 2026-12-08: sqlite/sqlite C 80.8%; postgres/postgres C 82.3%; duckdb/duckdb C++ 91.9%; scylladb/scylladb C++ 64.9%; apple/foundationdb C++ 65.0%; ClickHouse/ClickHouse C++ 67.7%; tigerbeetle/tigerbeetle Zig 66.8%; tikv/tikv Rust 97.5%; apache/datafusion Rust 99.2%; influxdata/influxdb Rust 96.4%; cockroachdb/cockroach Go 91.4%; microsoft/garnet C# 95.6%. SQL Server's language is **not verified**.
- S31 Cloudflare, "How we built Pingora": https://blog.cloudflare.com/how-we-built-pingora-the-proxy-that-connects-cloudflare-to-the-internet/
- S32 `unshare(2)` man page: https://man7.org/linux/man-pages/man2/unshare.2.html
- S33 GitHub linguist language API, fetched 2026-12-08: envoyproxy/envoy C++ 86.2%; cloudflare/pingora Rust 100%; linkerd/linkerd2-proxy Rust 99.5%; Netflix/zuul Java 100%; Netflix/eureka Java 99.9%; dotnet/yarp C# 87.5%; kubernetes/kubernetes Go 98.0%; hashicorp/consul Go 74.7%; hashicorp/vault Go 66.5%; opencontainers/runc Go 67.9%; containers/crun C 63.6%; youki-dev/youki Rust 97.9%.
- S34 Confluent, "Benchmarking Apache Kafka, Apache Pulsar, and RabbitMQ": https://www.confluent.io/blog/kafka-fastest-messaging-system/
- S35 Redpanda, "What makes Redpanda fast?": https://www.redpanda.com/blog/what-makes-redpanda-fast
- S36 Redpanda architecture docs (thread-per-core through Seastar): https://docs.redpanda.com/23.3/get-started/architecture
- S37 GitHub linguist language API, fetched 2026-12-08: apache/kafka Java 90.4%, Scala 7.5%; apache/pulsar Java 98.7%; redpanda-data/redpanda C++ 68.8%; nats-io/nats-server Go 99.8%. The rabbitmq/rabbitmq-server result (JavaScript 64%) looked wrong for the server, so the maker's Erlang page is cited instead.
- S38 RabbitMQ, Erlang version requirements: https://www.rabbitmq.com/docs/which-erlang
- S39 GitHub linguist language API, fetched 2026-12-08: elastic/elasticsearch Java 96.1%; ClickHouse/ClickHouse C++ 67.7%; prometheus/prometheus Go 88.2%; VictoriaMetrics/VictoriaMetrics Go 87.8%; grafana/loki Go 97.7%; grafana/mimir Go 92.8%; grafana/tempo Go 96.3%; open-telemetry/opentelemetry-collector Go 95.1%; vectordotdev/vector Rust 73.4%; quickwit-oss/quickwit Rust 89.4%; influxdata/influxdb Rust 96.4%.

### Business research (shared)

- L1 https://learn.microsoft.com/en-us/dotnet/standard/simd
- L2 https://learn.microsoft.com/en-us/dotnet/core/whats-new/dotnet-8/runtime
- L3 https://learn.microsoft.com/en-us/dotnet/core/whats-new/dotnet-10/runtime
- L4 https://devblogs.microsoft.com/dotnet/performance-improvements-in-net-10
- L5 https://learn.microsoft.com/en-us/dotnet/api/system.runtime.intrinsics.arm.sve2?view=net-10.0
- L6 https://learn.microsoft.com/en-us/dotnet/core/runtime-config/compilation
- L7 https://learn.microsoft.com/en-us/dotnet/core/deploying/native-aot/
- L8 https://learn.microsoft.com/en-us/dotnet/standard/garbage-collection/workstation-server-gc
- L9 https://devblogs.microsoft.com/dotnet/announcing-dotnet-7-preview-3/
- L10 https://learn.microsoft.com/en-us/dotnet/standard/garbage-collection/datas
- L11 https://devblogs.microsoft.com/dotnet/preparing-for-dotnet-10-gc/
- L12 https://learn.microsoft.com/en-us/dotnet/standard/garbage-collection/latency
- L12b https://learn.microsoft.com/en-us/dotnet/api/system.gc.trystartnogcregion?view=net-10.0
- L12c https://learn.microsoft.com/dotnet/api/system.gc.allocatearray
- L12d https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/unsafe-code ; https://learn.microsoft.com/en-us/dotnet/api/system.runtime.interopservices.nativememory?view=net-10.0
- L13 https://learn.microsoft.com/en-us/dotnet/api/system.numerics.tensors.tensorprimitives?view=net-10.0
- L14 https://learn.microsoft.com/dotnet/standard/parallel-programming/data-parallelism-task-parallel-library
- L15 https://www.microsoft.com/en-us/research/?p=155809
- L16 https://learn.microsoft.com/en-us/dotnet/api/system.threading.tasks.parallel.forasync?view=net-10.0
- L17 https://learn.microsoft.com/en-us/dotnet/standard/generics/math
- L18 https://learn.microsoft.com/en-us/dotnet/api/system.half
- L19 https://learn.microsoft.com/en-us/dotnet/api/system.numerics.bfloat16
- L20 https://learn.microsoft.com/en-us/dotnet/standard/native-interop/pinvoke-source-generation
- L21 https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/unsafe-code
- L22 https://learn.microsoft.com/en-us/dotnet/standard/native-interop/best-practices
- L23 https://learn.microsoft.com/en-us/dotnet/api/system.runtime.interopservices.suppressgctransitionattribute
- L24 https://learn.microsoft.com/en-us/dotnet/core/deploying/native-aot/interop
- R0 https://doc.rust-lang.org/book/ch04-01-what-is-ownership.html (not fetched)
- R1 https://doc.rust-lang.org/std/arch/index.html
- R2 https://blog.rust-lang.org/2025/04/03/Rust-1.86.0/
- R3 https://blog.rust-lang.org/2025/08/07/Rust-1.89.0/
- R4 https://doc.rust-lang.org/std/simd/index.html
- R5 https://doc.rust-lang.org/std/thread/fn.scope.html
- R6 https://doc.rust-lang.org/std/thread/fn.available_parallelism.html
- R7 https://github.com/rayon-rs/rayon
- R8 https://doc.rust-lang.org/reference/items/external-blocks.html
- R9 https://doc.rust-lang.org/reference/abi.html
- C1 https://gcc.gnu.org/gcc-12/changes.html
- C2 https://llvm.org/docs/Vectorizers.html
- C3 https://learn.microsoft.com/en-us/cpp/parallel/auto-parallelization-and-auto-vectorization
- C4 https://en.cppreference.com/w/cpp/algorithm/execution_policy_tag_t
- C5 https://gcc.gnu.org/pipermail/libstdc++/2026-December/068369.html
- C6 https://en.cppreference.com/w/cpp/numeric/simd.html
- C7 https://herbsutter.com/2024/11/ ; https://herbsutter.com/2026/03/
- C8 https://gcc.gnu.org/onlinedocs/libgomp/
- Z1 https://ziglang.org/download/
- Z2 https://ziglang.org/download/0.17.0/release-notes.html
- Z3 https://ziglang.org/documentation/0.17.1/
- Z4 https://codeberg.org/ziglang/zig/issues/30557
- B1 https://benchmarksgame-team.pages.debian.net/benchmarksgame/performance/nbody.html
- B2 https://benchmarksgame-team.pages.debian.net/benchmarksgame/performance/spectralnorm.html
- B3 https://benchmarksgame-team.pages.debian.net/benchmarksgame/performance/mandelbrot.html
- B4 https://benchmarksgame-team.pages.debian.net/benchmarksgame/fastest/gpp-rust.html ; https://benchmarksgame-team.pages.debian.net/benchmarksgame/fastest/csharpcore-go.html ; https://benchmarksgame-team.pages.debian.net/benchmarksgame/how-programs-are-measured.html
- E1 https://api.github.com/repos/{owner}/{repo}/languages (microsoft/onnxruntime, google/or-tools, ERGO-Code/HiGHS, microsoft/LightGBM, dmlc/xgboost, tensorflow/tensorflow, pytorch/pytorch, TimefoldAI/timefold-solver, dotnet/machinelearning), queried 2026-12-08
- E2 https://github.com/dotnet/TorchSharp
- E3 https://docs.gurobi.com/projects/optimizer/en/13.0/reference/c.html
- E4 https://www.ibm.com/docs/zh/SSSA5P_22.1.0/ilog.odms.cplex.help/refcallablelibrary/homepageCrefman.html

### Business research (per epic)

- M-OMS1 https://fluentcommerce.com/product/architecture/
- M-OMS2 https://commercetools.com/bfcm-commerce
- M-OMS3 https://developer.manh.com/docs/concept-guides/_print/ ; https://developer.manh.com/docs/overview/_print/
- M-OMS4 https://developer.salesforce.com/blogs/engineering/2014/07/open-source-at-salesforce-com
- M-OMS5 https://docs.fluentcommerce.com/building-blocks/rules-sdk
- M-OMS6 https://www.ibm.com/docs/SSYLSL_10.0.0/installation/t_Deploying_ISCCS_on_WAS_Liberty.html
- M-WMS1 https://developer.manh.com/docs/overview/technology-overview-manhattan-active-cloud/ ; https://developer.manh.com/docs/concept-guides/security/ ; https://www.manh.com/en-gb/products/technology
- M-WMS2 https://help.sap.com/saphelp_ewm93/helpdata/en/1c/cdcb53ad377114e10000000a174cb4/content.htm
- M-WMS3 https://info.blueyonder.com/warehouse-management/what-is-blue-yonder-warehouse-management-solution
- M-WMS4 https://blogs.oracle.com/database/?p=2946 (fetch returned 403; snippet only)
- M-WMS5 https://ir.manh.com/news-releases/news-release-details/staples-transforms-complex-fulfillment-operations-manhattan
- M-IMS1 https://jobs.lever.co/cin7/510ff0bd-2b01-4645-bf6f-89be209ad154
- M-IMS2 https://careers.katanamrp.com/jobs/1716964-full-stack-engineer-tallinn-or-remote
- M-IMS3 https://docs.oracle.com/en/cloud/saas/netsuite/ns-online-help/chapter_156042690639.html
- M-PLN1 https://www.anaplan.com/platform/anaplan-polaris/
- M-PLN2 https://www.lokad.com/blog/2021/11/15/envision-vm-environment-and-general-architecture/
- M-PLN3 https://www.kinaxis.com/en/node/2628
- M-PLN4 https://careers-kinaxis.icims.com/jobs/34754/software-developer%2c-operations-research/job ; https://careers-kinaxis.icims.com/jobs/32946/senior-algorithms-developer-c%2b%2b/job (HTTP 410 now)
- M-PLN5 https://builtin.com/job/senior-software-engineer-ii/7474717
- M-PLN6 https://community.anaplan.com/discussion/52445/hyperblock-performance-improvement-true-true-change/p1
- M-PLN7 https://gigaom.com/episode/voices-in-data-storage-episode-7-a-conversation-with-iikka-niinivaara-of-relex-solutions/ ; https://relexsolutions.com/careers/jobs/senior-java-developer-fr-engineering
- M-TMS1 https://github.com/VROOM-Project/vroom
- M-TMS2 https://github.com/Project-OSRM/osrm-backend
- M-TMS3 https://docs.oracle.com/cd/F45337_01/doc.121/otm/admin/F60676_01.pdf
- M-TMS4 https://developer.manh.com/docs/overview/_print/
- M-TMS5 https://github.com/google/or-tools
- M-TMS6 https://github.com/TimefoldAI/timefold-solver
- M-TMS7 https://routinguk.descartes.com/route-planning-and-scheduling/route-optimisation
- M-VMS1 https://developers.lseg.com/en/api-catalog/customer-and-third-party-screening/world-check-one-api (it gives no figures; the forum snippet was not verified)
- M-VMS2 https://www.eweek.com/development/coupa-software-scales-on-ruby-and-rails/
- M-PRM1 https://www.voucherify.io/enterprise
- M-PRM2 https://docs.talon.one/docs/dev/management-api/best-practices
- M-PRM3 https://www.talon.one/blog/learning-go-confessions-of-a-junior-developer ; https://talon-one.github.io/talang
- M-PIM1 https://docs.akeneo.com/6.0/maintain_pim/scalability_guide/representative_catalogs.html
- M-PIM2 https://api.github.com/repos/akeneo/pim-community-dev/languages ; https://github.com/akeneo/pim-community-dev
- M-PIM3 https://api.github.com/repos/pimcore/pimcore/languages ; https://github.com/pimcore/pimcore
- M-PIM4 https://community.inriver.com/hc/en-us/articles/360020466139-Integrating-inriver-An-overview ; https://www.nuget.org/profiles/inriverdev
- M-PIM5 https://www.stibosystems.com/mdm-academy/course/dev-253-extension-api
- M-PIM6 https://www.salsify.com/blog/engineering/ruby-scalable-offline-sort
- M-CRM1 https://www.hubspot.com/careers/product-engineering ; https://product.hubspot.com/blog/how-we-built-our-stack-for-shipping-at-scale
- M-CRM2 https://devblogs.microsoft.com/powerplatform/build-your-next-application-on-dataverse-now-with-hyperscale-support-for-any-enterprise-data
- M-CRM3 https://microsoft.com/en/customers/story/1636062794805219031-dynamics-365-application-modernization-on-microsoft-azure
- M-PLT1 https://www.stedi.com/blog/stedi-core-large-file-support (title only)
- M-PLT2 https://www.ibm.com/support/pages/node/7279974
- M-PLT3 https://support.cleo.com/hc/en-us/articles/30601185467159 (snippet; 403)

### Repo and Linear

- Linear: JAM-940; the 15 epics (JAM-14, JAM-84, JAM-12, JAM-100, JAM-228, JAM-535, JAM-418, JAM-495, JAM-49, JAM-345, JAM-151, JAM-725, JAM-667, JAM-20, JAM-580) and the tickets named in each section (at `https://linear.app/jgodowns/issue/JAM-N`); JAM-910 to JAM-919; the document "CrossDB-first work order (2026-12-08)".
- Proofs: `docs/proof/JAM-156.md`, `JAM-157.md`, `JAM-164.md`, `JAM-730.md`, `JAM-731.md`.
- Rules: `CLAUDE.md` (rules 1, 12, 13–16, 19), `.claude/rules/crossdb.md`, `docs/allowed-dependencies.md`.
