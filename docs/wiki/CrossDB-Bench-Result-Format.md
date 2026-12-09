# CrossDB Bench Result Format

_Last updated: 2026-12-09, during JAM-736 (DB 9)._

The benchmark harness (`crossdb-bench`, `crossdb/testing/crossdb-bench`) writes one **run file** per run, and keeps one **accepts ledger** per machine class. The nightly regression gate reads both from the `bench-results` branch ([CrossDB Architecture, "Benchmarking"](CrossDB-Architecture#benchmarking-db-9)). The format's records, parser and writer are their own crate, `crossdb-bench-format` (`crossdb/testing/crossdb-bench-format`, std only), so the harness and crossdb-fuzz's targets can both use it (proof decision 25). Both crates are in the `test` layer and never ship.

Rule 14 still applies: this page was written before the code, each file kind is versioned, and golden files in `crossdb/testing/crossdb-bench-format/golden/` must be read by every later version. Rule 19 is applied too, by the user's decision (proof decision 23 of `docs/proof/JAM-736.md`): the parser rejects bad input with the line, field and reason, never panics, and has a fuzz target. The format was approved by the user on 2026-12-09 (proof decision 13).

| Format | Version | File | Header line |
| -- | -- | -- | -- |
| `bench-result` | 1 | one run: `<machine-class>/<run-id>.txt` | `crossdb-bench-result 1` |
| `bench-accepts` | 1 | a class's accepted regressions: `<machine-class>/accepts.txt` | `crossdb-bench-accepts 1` |

## Syntax (both kinds)

- The file is **UTF-8** text. Every line ends with a line feed (`\n`, 0x0A), the last one included. A carriage return anywhere is an error, so a checkout that converts line endings is caught; the `bench-results` branch has a `.gitattributes` of `* -text`.
- Line 1 is the header line of the table above, exactly.
- Every other line is a **record**: a record type, then fields, separated by one space each.
- A field is `key=value`. A key is one or more of `a`–`z`, `0`–`9` and `_`.
- A value is either **bare** (one or more characters, none of them a space, `"`, `\` or a control character) or **quoted**: `"`, then any characters except control characters, with `\"` for a quote and `\\` for a backslash, then `"`.
- Every record type has a fixed list of keys, in a fixed order, each exactly once. A missing, extra, repeated or reordered key is an error.
- Value types:
  - **text**: any value; quoted when it holds a space or is empty;
  - **integer**: an unsigned decimal integer that fits in 64 bits, with no sign and no leading zeros (except `0` itself);
  - **number**: a finite decimal number in the syntax Rust's `f64::from_str` accepts, written by the harness with Rust's `Display` for `f64`, which the golden test checks reads back to the same bits;
  - **bool**: `true` or `false`;
  - **optional**: the value, or the bare word `none` when it is absent. A quoted `"none"` is the text none, not an absent value, so the writer quotes an optional text whose value is the word `none`.

## Run file: `bench-result/1`

Records, in this order:

1. one `run`;
2. one `machine`;
3. two `state`: `when=before`, then `when=after`;
4. two `clock`: `kind=instant`, then `kind=counter`;
5. for each benchmark, in run order: one `bench` and the `samples` line with the same `name`;
6. zero or more `verdict` (only in files written by the comparison, one per benchmark compared);
7. zero or more `gate` (only in runs with a paired gate: `crossdb-bench run --fio`);
8. one `end`, the last line.

### `run`

| Key | Type | Meaning |
| -- | -- | -- |
| `id` | text | The run's ID, unique within its class: `<date>-<commit, first 12 hex digits>` from the nightly, or `local-<unix_s>`. Also the file name without `.txt`. |
| `commit` | optional text | The full commit hash measured, as passed by the caller. |
| `date` | optional text | The date and time as passed by the caller (the nightly passes `date -u +%Y-%m-%dT%H:%M:%SZ`). The harness has no calendar code (decision 23) and never interprets it. |
| `unix_s` | integer | Seconds since the Unix epoch when the run started (`SystemTime::UNIX_EPOCH`). |
| `seed` | integer | The round-order shuffle's seed. |
| `rounds` | integer | Rounds per benchmark. |
| `round_us` | integer | Target round length, microseconds. |
| `clock` | text | The clock that timed the samples: `instant` or `counter`. |
| `overhead_ns` | number | The timing overhead subtracted from every timed batch or operation. |
| `cpu` | integer | The logical CPU the benchmark thread was pinned to. |
| `priority` | text | `raised`, or why raising the priority failed. |
| `noisy` | optional text | Why the run is noisy (a busy machine, a changed setting), or `none`. |
| `plant` | optional text | The planted slowdowns, `suite/name=percent` separated by `,`, or `none`. |
| `suites` | text | The suites run, separated by `,`. |

### `machine`

| Key | Type | Meaning |
| -- | -- | -- |
| `class` | text | The machine class: `<os>-<arch>-<cores>c<threads>t-<memory>g-<hash>`, the hash being the first 8 hex digits of the XXH64 (seed 0) of the class fields below in the order `cpu=..|cores=..|threads=..|memory_gib=..|disk=..|os=..|arch=..`. |
| `cpu_model` | text | Class field. The CPU brand string (x86_64 CPUID), or `arm implementer <i> part <p>` (aarch64 Linux). |
| `cores` | integer | Class field. Physical cores. |
| `threads` | integer | Class field. Logical processors. |
| `memory_gib` | integer | Class field. Physical memory, GiB, rounded to the nearest. |
| `disk` | text | Class field. The model of the disk holding the system temporary directory, where benchmarks keep their files (`std::env::temp_dir`), `virtual` for a file system with no block device, or `unknown`. |
| `os` | text | Class field. `linux` or `windows` (Rust's `std::env::consts::OS`). |
| `arch` | text | Class field. `x86_64` or `aarch64` (`std::env::consts::ARCH`). |
| `os_build` | text | Recorded, not in the class. The kernel release, or `Windows <major>.<minor>.<build>`. |
| `rustc` | text | Recorded, not in the class. `rustc -V` of the compiler that built the harness. |
| `microcode` | text | Recorded, not in the class. The CPU microcode revision, or `unknown`. |

Any fact that can't be read is the text `unknown` (integers: `0`).

### `state`

| Key | Type | Meaning |
| -- | -- | -- |
| `when` | text | `before` or `after`. |
| `governor` | text | Linux: the pinned CPU's `scaling_governor`. Windows: `n/a`. |
| `turbo` | text | Linux: `intel_pstate no_turbo=<0/1>` or `cpufreq boost=<0/1>`. Windows: `n/a`. |
| `power_plan` | text | Windows: the active power plan's name. Linux: `n/a`. |
| `busy` | optional number | Fraction of all CPU time busy over a 200 ms window while the harness was idle, 0 to 1. |
| `load1` | optional number | Linux: the 1-minute load average. |
| `temperature_c` | optional number | Linux: the hottest thermal zone, °C. |

### `clock`

| Key | Type | Meaning |
| -- | -- | -- |
| `kind` | text | `instant` or `counter`. |
| `usable` | bool | Whether the clock passed its checks. |
| `read_ns` | optional number | Median cost of one read. |
| `resolution_ns` | optional number | Median of the smallest non-zero step between consecutive reads. |
| `ticks_per_ns` | optional number | Counter only: the calibrated rate. |
| `calibration_spread` | optional number | Counter only: the relative spread of 5 calibrations. |
| `reason` | optional text | Why the clock is not usable. |

### `bench`

All times are nanoseconds per operation.

| Key | Type | Meaning |
| -- | -- | -- |
| `name` | text | `suite/name`. |
| `kind` | text | `throughput` (samples are round means) or `latency` (samples are single operations). |
| `role` | text | `measure` or `limit`. |
| `bounded_by` | optional text | The limit benchmark of the same suite that bounds it. |
| `elements` | integer | Elements one operation processes. |
| `bytes` | integer | Bytes one operation processes. |
| `median_ns` | optional number | The median of the samples. |
| `median_low`, `median_high` | optional number | The exact 99% order-statistic interval of the median. |
| `median_coverage` | optional number | That interval's exact coverage. |
| `p99_ns` | optional number | The 99th percentile. |
| `p99_low`, `p99_high`, `p99_coverage` | optional number | Its 99% interval and coverage (`none` below 528 samples). |
| `p999_ns` | optional number | Latency benchmarks: the 99.9th percentile. |
| `ops_per_round` | integer | Operations per round. |
| `warmup_ms` | integer | Warm-up length. |
| `steady` | bool | Whether warm-up reached steady state before its cap. |
| `planted` | number | The planted slowdown, as a fraction (0 when none). |
| `refused` | optional text | Why the benchmark was not measured. When present, every optional number above is `none`. |

### `samples`

| Key | Type | Meaning |
| -- | -- | -- |
| `name` | text | The `name` of the `bench` record just before. |
| `values` | optional text | Every sample in the order taken, as numbers separated by `,` with no spaces; `none` for a refused benchmark. |

### `verdict`

| Key | Type | Meaning |
| -- | -- | -- |
| `name` | text | A benchmark of this run. |
| `result` | text | `pass`, `watch` (slower but not significant), `regression`, `faster` (significantly faster by more than the threshold), `no-baseline` (fewer than 3 accepted runs), or `noisy` (this run or its state was noisy, so not judged). |
| `baseline_runs` | integer | Accepted runs in the baseline window. |
| `baseline_median_ns` | optional number | The median of the baseline runs' samples, pooled. |
| `change` | optional number | `median_ns / baseline_median_ns - 1`. |
| `p_value` | optional number | The one-sided permutation test's p-value. |
| `threshold` | number | The slowdown threshold applied, as a fraction. |

### `gate`

A gate's pass or fail, as `crossdb-bench run` decided it (DB 9 decisions 32, 33 and 37). The random-read gate: CrossDB's
median IOPS must reach `threshold` of fio's, unless the shortfall is not significant.

| Key | Type | Meaning |
| -- | -- | -- |
| `name` | text | The measured benchmark of this run, for example `randread/4KiB direct random read paired with fio`. |
| `limit` | text | The reference it is held to, a `limit` benchmark of this run, for example `randread/fio 4KiB direct random read`. |
| `ratio` | number | The median rate of `name` over that of `limit`: the limit's median time per operation over the benchmark's. |
| `threshold` | number | The ratio required, as a fraction (0.8). |
| `p_value` | optional number | When `ratio` is below `threshold`: the exact one-sided Wilcoxon-Mann-Whitney rank-sum p-value of "`name`'s time per operation is larger than `limit`'s divided by `threshold`"; otherwise `none`. |
| `result` | text | `pass`, or `fail` (`ratio` below `threshold` and `p_value` at most 0.01). |

### `end`

| Key | Type | Meaning |
| -- | -- | -- |
| `benches` | integer | The number of `bench` records. A file whose last line isn't `end` with the right count is truncated. |

## Accepts ledger: `bench-accepts/1`

After the header, zero or more `accept` records, appended in the order they were decided:

| Key | Type | Meaning |
| -- | -- | -- |
| `run` | text | The `id` of the run whose flagged benchmark is accepted. |
| `name` | text | The benchmark. |
| `ticket` | text | The Linear ticket that decided it, for example `JAM-950`. |
| `decision` | text | `accepted` (the slowdown is intended: the run joins the baseline and the window restarts there) or `not-a-regression` (noise: the run joins the baseline). |

## Versions

A new key, record type or value form is a new version, specified here first, with its own golden directory. Version 1's golden files are in `crossdb/testing/crossdb-bench-format/golden/bench-result/v1/` and `golden/bench-accepts/v1/`.
