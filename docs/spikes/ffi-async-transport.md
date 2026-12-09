# Spike: C ABI async transport (JAM-951)

This spike decides how DB 27's C ABI (`crossdb-ffi`, JAM-754) moves requests from a caller (the ORM's C# wrapper, JAM-956, and any C program) to a CrossDB engine core in the same process, and completions back (CLAUDE.md rule 18).

> **Status: results pending.** The decision run on native Windows is running. The results tables, the WSL2 second report and the recommendation come after it. The user decides the recommendation.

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

Pending: the native Windows decision run, then the WSL2 second report.

## Rule 19

Rule 19 does not apply. The transport is an in-process interface between the engine and a trusted caller in the same address space. It is not cryptography, authentication, TLS, a parser of untrusted input, time handling or Unicode. DB 27's wire-facing parts (`crossdb-wire`) are separate tickets and do fall under rule 19.

## Recommendation

Pending the results and the user's decision.
