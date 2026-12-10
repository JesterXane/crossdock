# Spike: C ABI async transport (JAM-951)

This spike decides how DB 27's C ABI (`crossdb-ffi`, JAM-754) moves requests from a caller (the ORM's C# wrapper, JAM-956, and any C program) to a CrossDB engine core in the same process, and completions back (CLAUDE.md rule 18).

> **Decision (2026-12-09, user-approved): DB 27 builds the proven design.** Under rule 22 (MVP first), DB 27 (JAM-754) builds a completion queue drained through poll and wait exports, like libpq. Candidate 2 (shared-memory SQ/CQ rings with adaptive spin-then-park) was the provisional rule 18 winner on the local run; it is now a possible post-MVP switch, decided in the final-phase ticket [JAM-997](https://linear.app/jgodowns/issue/JAM-997). The caller on the engine core's sibling hardware thread (candidate 4) would be an opt-in placement hint in that switch, not the default.
>
> **The numbers in this report are not verified.** They come from the dev machine, where other agent sessions were building during the run (the user, 2026-12-09). Under rule 20 (optimize at the end of the project), the re-measurement on GitHub-hosted runners (`.github/workflows/crossdb-transport-spike.yml`, JAM-996) and the final choice are deferred to the final-phase ticket [JAM-997](https://linear.app/jgodowns/issue/JAM-997). If JAM-997 chooses the rings, DB 27's transport changes then.

## Question and primary metric

- **Question:** which transport should DB 27 freeze in its v1 ABI for asynchronous statements?
- **Primary metric (user-approved, 2026-12-09):** the p99 latency of a no-op round trip, one entry in flight, one statement per entry, measured from .NET.
- **Decision rule (CLAUDE.md rule 18):** a new design is recommended only if all correctness tests pass, it beats the proven design's p99 by at least 10%, and the two designs' 99% confidence intervals do not overlap. The user decides either way.

## The designs

Each design sits behind the same C interface (`crossdb/testing/crossdb-ffi-spike/src/ffi.rs`) in front of the same simulated engine core (`src/engine.rs:201`, `run`). The core is a pinned thread that takes entries, executes them, and either spins or sleeps when idle, like DB 3's thread-per-core loop.

| Key | Design | Role | Code |
| -- | -- | -- | -- |
| `proven` | Queue drained through poll and wait exports: one call per submit, completions copied out by `spike_q_poll` or `spike_q_wait` | proven design | `src/queue.rs`; .NET `Transports.cs:42` |
| `callbacks` | The engine calls an `[UnmanagedCallersOnly]` .NET method for each completion | platform option | `src/queue.rs`; .NET `Transports.cs:111` |
| `rings-event` | A submission ring and a completion ring in shared memory; both sides sleep when idle | candidate 1 | `src/rings.rs`; .NET `Transports.cs:223` |
| `rings-spin` | The same rings; both sides spin with an adaptive budget, then sleep | candidate 2 | as above |
| `inplace-event` | One array of 64-byte slots; the engine writes the result into the request's own slot | candidate 3 | `src/inplace.rs`; .NET `Transports.cs:328` |
| `rings-spin-sibling` | `rings-spin` with the caller pinned to the engine core's other hardware thread | candidate 4 (conjecture) | `src/topology.rs` + `Bench.cs:23` |
| `callbacks-spin`, `proven-spin`, `inplace-spin` | The wait policy of candidate 2 applied to the other transports | extra | as above |
| `proven-sibling`, `inplace-spin-sibling` | Candidate 4's placement applied to other transports | extra | as above |
| `channels` | `System.Threading.Channels`, a bounded channel each way to a pinned .NET engine thread | rival (platform) | `ManagedRivals.cs:27` |
| `disruptor-busy`, `disruptor-yield` | Disruptor-net 6.0.1: a ring buffer to an event handler and a second ring back, read with an `EventPoller` | rival | `ManagedRivals.cs:125` |
| `kernel-roundtrip` | One thread: an IOCP post and dequeue (Windows), or an io_uring `IORING_OP_NOP` (Linux) | rival (OS) | `src/rivals.rs` |
| `kernel-handoff` | A no-op to an engine thread waiting in the kernel and back: two IOCP ports (Windows), or io_uring plus two `eventfd`s (Linux) | rival (OS) | `src/rivals.rs` |

The extras separate two things that the candidates combine: the transport (how bytes move) and the wait policy (spin or sleep). They are reported but are not candidates under the decision rule.

### What every design shares

- **Sleeping and waking** use `std::thread::park` and `Thread::unpark` (`src/wake.rs`). An `unpark` before `park` is not lost: the thread's token makes the next `park` return at once. `unpark` performs a Release operation and `park` the matching Acquire ([`std::thread::park`](https://doc.rust-lang.org/std/thread/fn.park.html)). The standard library builds them on a futex on Linux and on `WaitOnAddress` on Windows ([`WaitOnAddress`](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitonaddress)). The platform option and the managed rivals use .NET's own primitives instead (`ManualResetEventSlim`, `Channel` waits, Disruptor wait strategies).
- **Doorbells are skipped when the other side is awake.** Each side sets a "sleeping" flag, then issues a sequentially consistent fence, then checks for work once more before it parks. The other side publishes, fences, then reads the flag, and wakes the sleeper only if the flag is set. This is the same idea as io_uring's `IORING_SQ_NEED_WAKEUP` flag in SQ-poll mode (Axboe, ["Efficient IO with io_uring"](https://kernel.dk/io_uring.pdf), 2019, section 8.3).
- **The adaptive spin budget** (`src/engine.rs:103`, `SpinBudget`) spins for twice an exponentially weighted mean of recent idle gaps, with weight 1/8 and a cap (50 µs in the decision run). glibc's adaptive mutex uses the same rule for lock spinning: `max_cnt = MIN (max_adaptive_count (), __spins * 2 + 10)` and `__spins += (cnt - __spins) / 8` ([`nptl/pthread_mutex_lock.c`](https://raw.githubusercontent.com/bminor/glibc/master/nptl/pthread_mutex_lock.c)). Candidate 2 applies it to transport idle gaps.
- **Work:** every statement carries a 0 to 64-byte payload from a seeded generator. The engine "executes" it by computing its XXH3-64 (seed 0) and returns that as the result. The .NET side checks every result against `System.IO.Hashing.XxHash3`. Before each run, the two implementations are checked to agree on every payload (`Bench.cs:132`, `Workload.CheckAgainstEngine`).

### Shared-memory layouts (spike-only)

The layouts of the rings (`src/rings.rs`, module docs) and the in-place slots (`src/inplace.rs`, module docs) are versioned with a magic number and a version field. They are spike-only and never ship. If DB 27 adopts one, it is specified on the wiki as a format before it is built (rule 14).

**Static shared memory at 64 entries,** from the layouts in code:
- rings: 896 + 64 × (32 + 32 + 256) = 21,376 bytes;
- in-place: 512 + 64 × (64 + 256) = 20,992 bytes;
- queue: 64 × 272 (statement) + 64 × 32 (completion) = 19,456 bytes, plus each queue's two counter lines.

The 256 bytes per entry are the spike's maximum payload slot.

## Baseline and rivals (rule 18 step 1)

- **Proven design.** It has the shape of a conventional C client API with an asynchronous mode, where every request and every result crosses the boundary through a call. PostgreSQL's libpq is one example: `PQsendQuery`, `PQconsumeInput`, `PQgetResult` ([PostgreSQL documentation, "Asynchronous Command Processing"](https://www.postgresql.org/docs/current/libpq-async.html)). Its submit and completion queues are `crossdb_prims::spsc`, the single-producer single-consumer ring DB 3's runtime uses between cores.
- **Platform option.** .NET lets native code call a managed method directly through an `[UnmanagedCallersOnly]` function pointer. The method must be static, must not be called from managed code, and takes blittable arguments only ([`UnmanagedCallersOnlyAttribute`](https://learn.microsoft.com/en-us/dotnet/api/system.runtime.interopservices.unmanagedcallersonlyattribute)).
- **OS completion rings (user-approved rival).** io_uring is Linux's shared-memory submission and completion ring pair, "a single producer and single consumer ring buffer … getting away with some clever use of memory ordering and barriers" (Axboe 2019). Windows' I/O completion ports are its kernel completion queue. The spike measures both a same-thread round trip and a cross-thread hand-off.
- **Disruptor-net (user-approved rival, test-only, `docs/allowed-dependencies.md`).** The .NET port of the LMAX Disruptor. Its paper reports "latencies lower than 50 nanoseconds … very close to the theoretical limit of a modern processor to exchange data between cores" (Thompson, Farley, Barker, Gee, Stewart, ["Disruptor"](https://lmax-exchange.github.io/disruptor/files/Disruptor-1.0.pdf), LMAX, 2011). That figure is Java on the paper's hardware, not this machine.
- **`System.Threading.Channels` (user-approved rival).** The platform's own bounded queue between threads.

**What the rivals measure.** Channels and Disruptor-net run the engine work in .NET, so they measure a transport with no foreign-function crossing at all. They are the bar a C ABI transport has to meet to be "as good as staying in .NET".

## Assumptions (rule 18 step 2)

What the proven design assumes, and whether our workload needs it:

| Assumption of the proven design | True for us? |
| -- | -- |
| Every request and every result needs a function call across the boundary | No. Caller and engine share an address space, so both sides can read the same memory. Only sleeping and waking need the OS. |
| Results are copied out into the caller's buffer | No. DB 27's batches are already engine-owned and zero-copy (DB 27 decision 6), so a completion only needs to carry a handle. |
| The caller and the engine are independent: either may sleep at any time | Partly. Under load, both sides are hot and a sleep is rare. When idle, both should sleep. |
| Where the threads run is the OS's business | No. CrossDB pins its cores (DB 3), and the caller can be pinned too. |
| One request at a time is the common case | No. The ORM pipelines statements, and statement batches are part of the v1 ABI (DB 27 decision 14). |

## Candidates (rule 18 step 3) and prior art

1. **SQ/CQ rings with an event wait.** io_uring's ring pair, in user space only (Axboe 2019).
2. **The rings with adaptive spin-then-park.** The ring pair plus glibc's adaptive spin rule (above).
3. **In-place completion.** This has precedent. FlexSC's syscall pages are arrays of 64-byte entries; "each entry contains space for the request status, system call number, arguments, and return value". The status moves from free to submitted to busy to done, and the user thread sets it back to free after reading the result (Soares and Stumm, ["FlexSC: Flexible System Call Scheduling with Exception-Less System Calls"](https://www.usenix.org/conference/osdi10/flexsc-flexible-system-call-scheduling-exception-less-system-calls), OSDI 2010, section 3.2). virtio 1.1's packed virtqueue likewise lets the device write used descriptors "back into the ring" over the available ones ([virtio 1.1](https://docs.oasis-open.org/virtio/virtio/v1.1/csprd01/virtio-v1.1-csprd01.html)). Our version adds two states (`FOLLOWER`, `TAKEN`) for multi-statement entries and engine-side reordering. The claim we test is that, with no separate counters, a round trip moves fewer cache lines than the rings do. **Not verified** until measured.
4. **The caller on the engine core's sibling hardware thread (conjecture).**
   - **Confidence:** medium.
   - **Basis:** Intel's optimization manual states that "the L1D cache may be shared by two logical processors if the processor support Intel HyperThreading Technology" ([Intel 64 and IA-32 Architectures Optimization Reference Manual](https://www.cs.princeton.edu/courses/archive/spr16/cos217/reading/x86-64-opt.pdf), order no. 248966-030, 2014). A simulation study argues that "consolidating threads that synchronize frequently in the same SMT core has potential to accelerate performance" (Feliu, Ros, Acacio, Kaxiras, ["Speculative Inter-Thread Store-to-Load Forwarding in SMT Architectures"](https://webs.um.es/aros/papers/pdfs/jfeliu-jpdc23.pdf)). Its venue is **not verified**.
   - **Prior measurement:** none found for this kind of request and completion hand-off on real hardware. **Not verified.**
   - **Cheapest falsifying test:** the cache-line ping-pong between sibling threads against between cores (`spike_ping_pong`). If the sibling pair is no faster, the candidate cannot win.
   - **Known cost:** the two threads share one core's execution resources, so the engine loses throughput while the caller runs. The run's throughput column measures this.

**Prior-art search.** Queries run (web search, 2026-12-09):
- FlexSC exception-less system calls syscall pages;
- the Disruptor paper;
- producer and consumer threads on SMT siblings with shared L1;
- Karlin et al., competitive spinning;
- glibc `PTHREAD_MUTEX_ADAPTIVE_NP`;
- P/Invoke `SuppressGCTransition` overhead;
- Intel's optimization manual on Hyper-Threading and producer-consumer;
- FastForward, MCRingBuffer and B-Queue.

Findings:
- **Candidates 2 and 3** are covered above.
- **Lamport-style queues** (FastForward: Giacomoni, Moseley, Vachharajani, PPoPP 2008; MCRingBuffer; B-Queue) are one-way queues, not request-and-response slots. Only the FastForward citation was confirmed; the designs of MCRingBuffer and B-Queue were **not verified**.
- **P/Invoke overhead:** no Microsoft-published nanosecond figure was found.

## Bounds (rule 18 step 4)

- **Hardware limit.** A round trip must move the request to the engine core and the completion back. That is at least two one-way cache-line transfers. The spike measures the one-way transfer with `crossdb_bench::prims::ping_pong` (two pinned threads bouncing a counter, `crossdb/testing/crossdb-bench/src/prims.rs:610`). It reports twice that figure as the round-trip limit, both between two cores and between the sibling threads of one core. This bound assumes both threads are already running. A design that lets either side sleep also pays an OS wake-up, which this bound does not include.
- **Disruptor's "lower than 50 nanoseconds"** (Thompson et al. 2011) was measured in Java between cores on the paper's hardware. Our rivals run Disruptor-net in .NET, so the figure is context, not a bound for this machine.
- **`SuppressGCTransition`** removes the GC-mode switch of a P/Invoke. Microsoft limits it to functions that run for under 1 microsecond, make no blocking system call, never call back into the runtime, never throw, and do not "manipulate locks or other concurrency primitives" ([`SuppressGCTransitionAttribute`](https://learn.microsoft.com/en-us/dotnet/api/system.runtime.interopservices.suppressgctransitionattribute)). The harness puts it only on pure memory and counter reads: version, payload size, the counter, checksum, and `spike_q_poll`. Submit can wake the engine, so it does not carry it (commit `0ca1b37`).

## Method

- **Machine and placement.**
  - The engine and the caller are pinned (`spike_pin_current_thread`).
  - The engine runs on a core of the fastest efficiency class that has two hardware threads. CPU 0 is left to the OS.
  - The separate-cores caller runs on another such core. Candidate 4 uses the engine core's sibling thread, found with `GetLogicalProcessorInformationEx` on Windows or `thread_siblings_list` on Linux (`src/topology.rs`).
- **Stamps (user decision, 2026-12-09).** .NET's `Stopwatch` ticks at 10 MHz on Windows, which is 100 ns per tick and too coarse for the differences measured. Each entry is instead stamped with the CPU's counter through `spike_ticks`: RDTSC on x86_64, `CNTVCT_EL0` on aarch64 (`src/clock.rs`). The counter is checked to be invariant (CPUID leaf 0x8000_0007, EDX bit 8). Its rate is calibrated against `Stopwatch` over 500 ms. The cost of one stamp is measured and reported.
- **Latency.** Each entry is timed from just before its submit to the reap that delivered its last statement (`Bench.cs:200`). Every result is checked against its expected checksum. A wrong result, a duplicate or an unknown tag stops the run.
- **Shapes.** 1 or 64 entries in flight, × 1, 8 or 64 statements per entry. The OS rivals carry no payload, so they run only the 1 × 1 shape.
- **Runs (user decision).** 30 rounds. Each round runs every (shape, design) pair once, in a seeded shuffled order, with 50,000 warm-up entries, then 1,000,000 measured entries. Interleaving spreads drift in the machine (temperature, background load) across all designs.
- **Statistics.** Each figure is the median of the 30 per-run values. Its 99% interval is a percentile bootstrap with 10,000 resamples (Efron and Tibshirani, *An Introduction to the Bootstrap*, 1993, chapter 13; `Stats.cs:48`). The decision rule is `Stats.cs:68`.
- **Seeds.** Workload seed 951 (`System.Random`, .NET 10.0.15). Bootstrap seed 951.
- **Reproduce.** `dotnet run -c Release --project benchmarks/Crossdock.CrossDb.Transport.Spike -- run`. `-- check` runs the .NET correctness checks; `-- info` prints the machine, the counter and the hardware limit.

## Correctness (rule 18 step 5)

- **Rust** (`cargo test -p crossdb-ffi-spike`, `tests/exactly_once.rs`):
  - every design runs 20,000 statements under three engine settings: plain; holding 8 entries and completing them in a seeded random order with up to 2 µs of seeded delay; and holding 4 with spinning;
  - this covers two seeds, entries of 1 and of up to 8 statements, and event and spin callers;
  - every statement must complete exactly once with the right result and the right "more" flag.
- **Miri** (`cargo +nightly-2026-12-06 miri test -p crossdb-ffi-spike`) runs the same tests with smaller counts. It checks the shared-memory protocols for data races and undefined behaviour. Result: 6 of 6 passed.
- **.NET** (`-- check`): every .NET transport, including the rivals, under the same engine settings, with 50,000 statements each. The .NET side of every protocol is its own implementation, so it is checked separately.
- **Bug caught.** The tests found a bug in the first in-place version. The engine's cursor could lap the array and take a still-held entry again. The fix gives taken entries and follower slots their own states (`src/inplace.rs`, `TAKEN` and `FOLLOWER`).

## Results

### Native Windows, dev machine (not verified)

Other agent sessions may have been building on this machine during the run, so these figures are not verified. They are kept because they are the evidence behind the provisional decision; JAM-997 replaces them with GitHub results.


- **Machine:** Intel Core Ultra 9 185H (as Windows reports it: 6 cores of efficiency class 1 with two hardware threads each, and 10 single-threaded cores of class 0; 22 logical processors), Windows 11 build 26300, .NET 10.0.15, Rust 1.100.1. Run on 2026-12-09.
- **Placement:** engine on CPU 10, separate-core caller on CPU 12, sibling caller on CPU 11.
- **Counter:** 3.072 ticks/ns, invariant. One stamp costs 6.5 ns; each latency includes two stamps.
- **Hardware limit:** a 71.0 ns round trip between cores, 40.0 ns between sibling threads.
- **Raw data:** [`ffi-async-transport/windows-summary.md`](ffi-async-transport/windows-summary.md), the harness's output unchanged, and [`ffi-async-transport/windows-runs.csv`](ffi-async-transport/windows-runs.csv), one line per design, shape and run.

"vs proven" is the change in the median p99 against the proven design (positive is faster). "Meets rule 18" means at least 10% faster with non-overlapping 99% intervals. Only the candidates are under the decision rule. The other rows are context.

#### 1 in flight, 1 statement(s) per entry

| Design | Role | p50 ns | p99 ns [99% CI] | p99.9 ns | statements/s | vs proven (p99) |
| -- | -- | --: | --: | --: | --: | -- |
| Queue drained through poll/wait exports | proven design | 592 | 817 [701, 929] | 2564 | 1,491,116 |  |
| [UnmanagedCallersOnly] completion callbacks | platform option | 2494 | 13378 [11436, 15154] | 63638 | 185,613 | -1538.0% |
| SQ/CQ rings, event wait | candidate 1 | 431 | 727 [689, 777] | 1987 | 1,992,241 | +11.0% |
| SQ/CQ rings, adaptive spin-then-park | candidate 2 | 300 | 400 [380, 427] | 604 | 2,815,360 | +51.1%, meets rule 18 |
| In-place completion, event wait | candidate 3 | 498 | 811 [726, 859] | 1997 | 1,839,222 | +0.8% |
| SQ/CQ rings, spin-then-park, caller on the sibling thread | candidate 4 | 167 | 263 [257, 281] | 403 | 4,920,900 | +67.8%, meets rule 18 |
| Completion callbacks, spin-then-park | extra | 365 | 507 [489, 576] | 1409 | 2,172,643 | +37.9%, meets rule 18 |
| Queue exports, spin-then-park | extra | 334 | 476 [456, 518] | 775 | 2,736,741 | +41.8%, meets rule 18 |
| In-place completion, spin-then-park | extra | 281 | 372 [358, 409] | 585 | 2,942,119 | +54.5%, meets rule 18 |
| In-place, spin-then-park, caller on the sibling thread | extra | 168 | 269 [266, 289] | 446 | 5,156,069 | +67.1%, meets rule 18 |
| Queue exports, caller on the sibling thread | extra | 255 | 317 [298, 365] | 498 | 3,667,792 | +61.2%, meets rule 18 |
| System.Threading.Channels (managed engine) | rival | 1752 | 2308 [2170, 2635] | 8130 | 565,055 | -182.6% |
| Disruptor-net, busy spin (managed engine) | rival | 358 | 537 [503, 555] | 689 | 2,373,641 | +34.3%, meets rule 18 |
| Disruptor-net, yielding (managed engine) | rival | 350 | 637 [547, 702] | 832 | 2,349,482 | +22.0% |
| IOCP post and dequeue, one thread | rival | 424 | 2023 [1750, 2145] | 2562 | 2,051,584 | -147.7% |
| IOCP hand-off to a waiting engine thread | rival | 8618 | 16637 [13246, 20564] | 267939 | 98,196 | -1937.0% |

#### 64 in flight, 1 statement(s) per entry

| Design | Role | p50 ns | p99 ns [99% CI] | p99.9 ns | statements/s | vs proven (p99) |
| -- | -- | --: | --: | --: | --: | -- |
| Queue drained through poll/wait exports | proven design | 4927 | 10258 [9830, 11135] | 29448 | 6,571,136 |  |
| [UnmanagedCallersOnly] completion callbacks | platform option | 4989 | 10640 [9916, 11923] | 36464 | 6,548,080 | -3.7% |
| SQ/CQ rings, event wait | candidate 1 | 3145 | 6482 [6310, 6763] | 17007 | 10,234,124 | +36.8%, meets rule 18 |
| SQ/CQ rings, adaptive spin-then-park | candidate 2 | 3063 | 6081 [5968, 6372] | 10831 | 10,712,143 | +40.7%, meets rule 18 |
| In-place completion, event wait | candidate 3 | 3584 | 7613 [7439, 8151] | 24820 | 9,592,369 | +25.8%, meets rule 18 |
| SQ/CQ rings, spin-then-park, caller on the sibling thread | candidate 4 | 1247 | 2721 [2684, 2984] | 5394 | 24,239,964 | +73.5%, meets rule 18 |
| Completion callbacks, spin-then-park | extra | 4814 | 9495 [9206, 9768] | 26061 | 7,036,514 | +7.4% |
| Queue exports, spin-then-park | extra | 4565 | 9401 [8828, 9710] | 24044 | 7,152,878 | +8.3% |
| In-place completion, spin-then-park | extra | 3567 | 6922 [6516, 7916] | 12948 | 10,041,347 | +32.5%, meets rule 18 |
| In-place, spin-then-park, caller on the sibling thread | extra | 1542 | 3321 [3208, 3515] | 5815 | 20,669,065 | +67.6%, meets rule 18 |
| Queue exports, caller on the sibling thread | extra | 2873 | 6000 [5606, 6333] | 10865 | 10,831,897 | +41.5%, meets rule 18 |
| System.Threading.Channels (managed engine) | rival | 12857 | 28771 [24474, 42088] | 82652 | 3,456,041 | -180.5% |
| Disruptor-net, busy spin (managed engine) | rival | 2413 | 4931 [4725, 5192] | 7931 | 14,769,650 | +51.9%, meets rule 18 |
| Disruptor-net, yielding (managed engine) | rival | 2393 | 4859 [4663, 5151] | 7977 | 14,933,772 | +52.6%, meets rule 18 |

#### 1 in flight, 8 statement(s) per entry

| Design | Role | p50 ns | p99 ns [99% CI] | p99.9 ns | statements/s | vs proven (p99) |
| -- | -- | --: | --: | --: | --: | -- |
| Queue drained through poll/wait exports | proven design | 1056 | 1428 [1328, 1645] | 6190 | 6,878,073 |  |
| [UnmanagedCallersOnly] completion callbacks | platform option | 3346 | 12648 [11699, 16111] | 59100 | 1,306,580 | -785.4% |
| SQ/CQ rings, event wait | candidate 1 | 681 | 910 [835, 1029] | 3203 | 10,644,558 | +36.3%, meets rule 18 |
| SQ/CQ rings, adaptive spin-then-park | candidate 2 | 504 | 697 [651, 782] | 2199 | 13,404,184 | +51.2%, meets rule 18 |
| In-place completion, event wait | candidate 3 | 730 | 949 [928, 1128] | 4036 | 9,807,894 | +33.6%, meets rule 18 |
| SQ/CQ rings, spin-then-park, caller on the sibling thread | candidate 4 | 321 | 424 [396, 451] | 806 | 22,149,905 | +70.3%, meets rule 18 |
| Completion callbacks, spin-then-park | extra | 1078 | 1629 [1553, 1850] | 9632 | 6,616,041 | -14.0% |
| Queue exports, spin-then-park | extra | 846 | 1315 [1240, 1426] | 3219 | 8,916,407 | +8.0% |
| In-place completion, spin-then-park | extra | 482 | 697 [645, 785] | 2350 | 13,078,583 | +51.2%, meets rule 18 |
| In-place, spin-then-park, caller on the sibling thread | extra | 330 | 471 [452, 486] | 925 | 20,974,428 | +67.0%, meets rule 18 |
| Queue exports, caller on the sibling thread | extra | 532 | 736 [673, 783] | 2401 | 13,602,122 | +48.5%, meets rule 18 |
| System.Threading.Channels (managed engine) | rival | 2000 | 3684 [3437, 3859] | 8920 | 3,769,309 | -157.9% |
| Disruptor-net, busy spin (managed engine) | rival | 876 | 1139 [1108, 1159] | 2887 | 8,567,201 | +20.3%, meets rule 18 |
| Disruptor-net, yielding (managed engine) | rival | 855 | 1113 [1084, 1193] | 3028 | 8,650,415 | +22.1%, meets rule 18 |

#### 1 in flight, 64 statement(s) per entry

| Design | Role | p50 ns | p99 ns [99% CI] | p99.9 ns | statements/s | vs proven (p99) |
| -- | -- | --: | --: | --: | --: | -- |
| Queue drained through poll/wait exports | proven design | 9910 | 17871 [15660, 22181] | 92690 | 6,497,712 |  |
| [UnmanagedCallersOnly] completion callbacks | platform option | 9786 | 18936 [17625, 25285] | 140225 | 5,663,932 | -6.0% |
| SQ/CQ rings, event wait | candidate 1 | 2349 | 12104 [10710, 13720] | 26031 | 17,267,490 | +32.3%, meets rule 18 |
| SQ/CQ rings, adaptive spin-then-park | candidate 2 | 2120 | 3209 [2870, 3503] | 8060 | 26,733,232 | +82.0%, meets rule 18 |
| In-place completion, event wait | candidate 3 | 2508 | 12208 [11673, 13059] | 31650 | 16,401,233 | +31.7%, meets rule 18 |
| SQ/CQ rings, spin-then-park, caller on the sibling thread | candidate 4 | 1570 | 2200 [2112, 2337] | 5886 | 35,253,949 | +87.7%, meets rule 18 |
| Completion callbacks, spin-then-park | extra | 8840 | 14052 [12731, 15654] | 42204 | 6,657,382 | +21.4%, meets rule 18 |
| Queue exports, spin-then-park | extra | 6196 | 9041 [8578, 9561] | 28794 | 9,867,822 | +49.4%, meets rule 18 |
| In-place completion, spin-then-park | extra | 2192 | 3232 [2959, 3574] | 8263 | 26,209,995 | +81.9%, meets rule 18 |
| In-place, spin-then-park, caller on the sibling thread | extra | 1662 | 2327 [2209, 2464] | 6351 | 33,332,625 | +87.0%, meets rule 18 |
| Queue exports, caller on the sibling thread | extra | 3714 | 15501 [14648, 17919] | 59798 | 7,714,847 | +13.3% |
| System.Threading.Channels (managed engine) | rival | 16249 | 34560 [31309, 46355] | 104585 | 3,499,825 | -93.4% |
| Disruptor-net, busy spin (managed engine) | rival | 5187 | 6340 [6082, 7022] | 14700 | 12,180,082 | +64.5%, meets rule 18 |
| Disruptor-net, yielding (managed engine) | rival | 4999 | 6274 [5891, 6882] | 14332 | 12,300,372 | +64.9%, meets rule 18 |

#### 64 in flight, 8 statement(s) per entry

| Design | Role | p50 ns | p99 ns [99% CI] | p99.9 ns | statements/s | vs proven (p99) |
| -- | -- | --: | --: | --: | --: | -- |
| Queue drained through poll/wait exports | proven design | 17196 | 36739 [33520, 49256] | 148383 | 16,783,452 |  |
| [UnmanagedCallersOnly] completion callbacks | platform option | 20344 | 32733 [28842, 39440] | 107795 | 20,399,793 | +10.9% |
| SQ/CQ rings, event wait | candidate 1 | 7009 | 10478 [9730, 12690] | 33986 | 55,846,615 | +71.5%, meets rule 18 |
| SQ/CQ rings, adaptive spin-then-park | candidate 2 | 6827 | 10105 [9615, 11882] | 31226 | 57,150,983 | +72.5%, meets rule 18 |
| In-place completion, event wait | candidate 3 | 12851 | 30477 [21401, 54215] | 161791 | 26,412,546 | +17.0% |
| SQ/CQ rings, spin-then-park, caller on the sibling thread | candidate 4 | 5180 | 10340 [9748, 11454] | 16488 | 52,461,208 | +71.9%, meets rule 18 |
| Completion callbacks, spin-then-park | extra | 18641 | 27257 [26280, 29527] | 59214 | 22,591,838 | +25.8%, meets rule 18 |
| Queue exports, spin-then-park | extra | 15042 | 33567 [31670, 36496] | 54289 | 17,672,428 | +8.6% |
| In-place completion, spin-then-park | extra | 7996 | 14021 [12953, 17032] | 36504 | 39,289,871 | +61.8%, meets rule 18 |
| In-place, spin-then-park, caller on the sibling thread | extra | 5772 | 12241 [11710, 13033] | 26206 | 45,800,760 | +66.7%, meets rule 18 |
| Queue exports, caller on the sibling thread | extra | 11585 | 25280 [24276, 26254] | 54269 | 25,630,452 | +31.2%, meets rule 18 |
| System.Threading.Channels (managed engine) | rival | 109861 | 176295 [148218, 206308] | 361006 | 3,979,074 | -379.9% |
| Disruptor-net, busy spin (managed engine) | rival | 20870 | 44235 [43093, 46655] | 55817 | 12,537,373 | -20.4% |
| Disruptor-net, yielding (managed engine) | rival | 19865 | 41967 [41371, 44314] | 64670 | 13,141,778 | -14.2% |

#### 64 in flight, 64 statement(s) per entry

| Design | Role | p50 ns | p99 ns [99% CI] | p99.9 ns | statements/s | vs proven (p99) |
| -- | -- | --: | --: | --: | --: | -- |
| Queue drained through poll/wait exports | proven design | 81376 | 193001 [154133, 281079] | 1085289 | 29,143,841 |  |
| [UnmanagedCallersOnly] completion callbacks | platform option | 126938 | 203779 [181375, 287641] | 973162 | 27,481,299 | -5.6% |
| SQ/CQ rings, event wait | candidate 1 | 47028 | 88004 [76096, 122001] | 397262 | 64,233,189 | +54.4%, meets rule 18 |
| SQ/CQ rings, adaptive spin-then-park | candidate 2 | 45867 | 69651 [62493, 77158] | 131603 | 68,094,166 | +63.9%, meets rule 18 |
| In-place completion, event wait | candidate 3 | 58741 | 161795 [118784, 298542] | 1274445 | 42,499,349 | +16.2% |
| SQ/CQ rings, spin-then-park, caller on the sibling thread | candidate 4 | 54144 | 83805 [76820, 98779] | 154231 | 55,296,747 | +56.6%, meets rule 18 |
| Completion callbacks, spin-then-park | extra | 125523 | 193303 [167127, 276347] | 561535 | 28,933,081 | -0.2% |
| Queue exports, spin-then-park | extra | 83298 | 146956 [127875, 173787] | 336290 | 36,294,027 | +23.9% |
| In-place completion, spin-then-park | extra | 50598 | 89397 [80475, 95016] | 216595 | 50,419,672 | +53.7%, meets rule 18 |
| In-place, spin-then-park, caller on the sibling thread | extra | 49145 | 83767 [79576, 90135] | 155669 | 48,605,783 | +56.6%, meets rule 18 |
| Queue exports, caller on the sibling thread | extra | 94610 | 164048 [153844, 199601] | 408684 | 25,545,022 | +15.0% |
| System.Threading.Channels (managed engine) | rival | 906610 | 1210841 [1127912, 1389947] | 3081627 | 4,306,507 | -527.4% |
| Disruptor-net, busy spin (managed engine) | rival | 143698 | 349212 [343882, 372726] | 498403 | 13,269,466 | -80.9% |
| Disruptor-net, yielding (managed engine) | rival | 140200 | 346148 [334629, 363113] | 524590 | 13,986,401 | -79.4% |


### What won, what failed, and why

- **Candidate 2 (rings, spin-then-park) wins.**
  - On the primary metric: 400 ns [380, 427] against the proven design's 817 ns [701, 929], 51% faster.
  - It meets the bar in all six shapes. At 64 entries × 64 statements in flight it moves 68.1M statements/s against 29.1M.
  - While both sides are awake, a round trip is loads and stores on shared memory with no call into the engine. The flag check skips the doorbell, and the spin budget keeps the caller from sleeping through a reply that is about to arrive.
- **Candidate 4 (the same rings, caller on the sibling hardware thread) has the lowest latency.**
  - It reaches 263 ns [257, 281] at the primary metric and meets the bar in every shape.
  - Its cost shows under load. At 64 × 64 it moves 55.3M statements/s against candidate 2's 68.1M, because the caller's thread shares the engine core's execution units.
  - The conjecture held for latency on this machine. The sibling ping-pong (40 ns) is close to half the cross-core one (71 ns), and the round trip fell by about a third.
  - It is a placement of the caller, not a transport. The decision makes it an opt-in hint.
- **Candidate 1 (rings, event wait) does not meet the bar.** It is 11% faster at the primary metric, but its interval [689, 777] overlaps the proven design's. Once both sides sleep on every round trip, the OS wake-up dominates, whatever the transport. With more work in flight it does meet the bar (for example, +36.8% at 64 × 1), because the rings batch many completions per wake-up.
- **Candidate 3 (in-place completion) does not meet the bar.**
  - At the primary metric it equals the proven design (811 ns). With spin-then-park (an extra row) it is level with candidate 2: 372 ns [358, 409] against 400 ns [380, 427], with intervals overlapping.
  - At 64 × 8 it is clearly worse than the rings: p99 30,477 ns against 10,105 ns. A likely cause, from the code and not measured separately: the caller scans its outstanding entries for finished ones, and it allocates slots in order, so a new entry waits for the oldest unfinished one to free its slots.
  - The predicted saving in cache-line traffic did not show up as a measurable gain.
- **The wait policy matters as much as the transport.**
  - The extras apply spin-then-park to the proven design: 476 ns against 817 ns at 1 × 1. Spinning alone recovers much of the gap at one entry in flight.
  - With work in flight the transport takes over. At 64 × 1, the proven design with spinning has a p99 of 9,401 ns against 6,081 ns for candidate 2.
- **The platform option (callbacks) is the slowest native design at one entry in flight.** It reaches 13,378 ns p99, because the caller sleeps on a `ManualResetEventSlim` and every completion signals it. With spinning (an extra) it reaches 507 ns. That is still slower than the rings, and it runs managed code on the engine thread, which DB 27 rules out.
- **Rivals.**
  - Disruptor-net, with no FFI at all, reaches 537 ns [503, 555] busy-spinning. Candidate 2 is faster across the C ABI than this managed .NET transport.
  - `System.Threading.Channels` reaches 2,308 ns.
  - The IOCP round trip on one thread reaches 2,023 ns. The IOCP hand-off to a waiting thread reaches 16,637 ns, which is the cost of a kernel wake-up on Windows.
- **Gap to the limit.** Candidate 2's p99 is 5.6× the round-trip limit between cores (400 ns against 71 ns), and its p50 (300 ns) is 4.2×. Each figure includes two stamps (13 ns), the payload copy and the XXH3 of up to 64 bytes. Where the remaining time goes is a tech-debt item for DB 27.

### GitHub Actions, demo-sized (not a decision)

JAM-996's workflow ran once for JAM-951's visual demo: [run 48433160016](https://github.com/JesterXane/crossdock/actions/runs/48433160016) at commit `47b4e1b`, `windows-latest` only, shape 1 × 1, 5 runs × 100,000 entries (warm-up 10,000), seed 951. That is 5 runs of a tenth of the entries of the 30 × 1,000,000 protocol, so these figures are demo-sized. They decide nothing; JAM-997 runs the full protocol on all three legs.

- **Runner** (measure job): AMD EPYC 7763, 4 logical processors, Windows 10.0.26100, .NET 10.0.16. Hardware limit 63.5 ns between cores. The "sibling" CPU is the one Windows reports as sharing a core with the engine's; on a cloud VM that is the hypervisor's topology, not verified to be a physical SMT sibling.
- **Primary metric (p99, 1 × 1):** proven design 591 ns [581, 782]; candidate 2 381 ns [370, 531] (+35.6%, meets rule 18); candidate 4 321 ns [321, 491] (+45.7%, meets rule 18); candidate 1 791 ns (−33.9%); candidate 3 802 ns (−35.6%); Disruptor-net busy spin 451 ns [371, 1543].
- **Not stable across VMs.** The demo job ran on another VM (AMD EPYC 9V74) and printed candidate 2 at +30.6% with overlapping intervals, so not meeting the bar there. The first dispatch ([run 48431126754](https://github.com/JesterXane/crossdock/actions/runs/48431126754), whose merge job failed) measured candidate 2 at +33.4% with overlapping intervals. Five runs give wide intervals; this is one more reason the choice waits for JAM-997.
- **Files:** the merged report, the raw `runs.csv` and `meta.txt`, and both recordings are in [`docs/proof/media/JAM-951/`](../proof/media/JAM-951/).

### Linux (not measured)

A second report under WSL2 was started on the dev machine and stopped on 2026-12-09, when the user moved every benchmark to GitHub Actions. None of its numbers are reported. Linux x86_64 and aarch64 (with the io_uring rivals) are measured by the workflow in the final-phase ticket JAM-997, and bare-metal Linux with real SMT siblings in JAM-994.

## Rule 19

Rule 19 does not apply. The transport is an in-process interface between the engine and a trusted caller in the same address space. It is not cryptography, authentication, TLS, a parser of untrusted input, time handling or Unicode. DB 27's wire-facing parts (`crossdb-wire`) are separate tickets and do fall under rule 19.

## Recommendation and decision

Under rule 18's decision rule, candidates 2 and 4 both qualify; candidates 1 and 3 do not.

**Recommended and approved by the user (2026-12-09), provisional:** candidate 2, shared-memory SQ/CQ rings with adaptive spin-then-park, with candidate 4's sibling-thread placement as an opt-in hint.

**Superseded the same day by rule 22 (MVP first, user-approved, 2026-12-09):** DB 27 builds the proven design, a completion queue drained through poll and wait exports, like libpq. This spike is machinery and runs separately from the MVP.
- The local numbers are not verified: the run was on the dev machine while other sessions were building. Under rule 20, the re-measurement on GitHub-hosted runners and the final choice are deferred to the final-phase ticket JAM-997.
- Candidate 2 is a possible post-MVP switch, decided in JAM-997 on the GitHub numbers. If JAM-997 adopts it, candidate 4's sibling-thread placement would be an opt-in placement hint through the target-core field DB 27 reserves, not the default, because it trades engine throughput for latency.
- If the rings are adopted, their layout is specified on the wiki as a CrossDB format before they are built (rule 14).
