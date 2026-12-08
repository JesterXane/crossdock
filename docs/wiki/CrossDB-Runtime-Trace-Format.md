# CrossDB Runtime Trace Format

_Last updated: 2026-12-07, during JAM-730 (DB 3)._

The runtime trace is the record of one run of CrossDB's **deterministic runtime** (`SimRuntime`, in `crossdb/crates/crossdb-rt`). Every scheduling decision, timer and simulated I/O operation of the run is written as one fixed-size record. Two runs with the same seed and the same workload must produce the same trace, byte for byte, on every operating system and CPU. The trace is how that is checked: a test compares a fresh trace with a committed golden one, and a CI job compares the traces made on Linux and on Windows.

The trace is a CrossDB format, so rule 14 applies: it is specified here before it was written, it is versioned, and golden files in `crossdb/crates/crossdb-rt/golden/runtime-trace/v1/` must be read by every later version. The trace has two forms. The **binary trace** (`.cdbtrace`, below) is the stored form. The **text rendering** (`.cdbtrace.txt`, see [Text rendering](#text-rendering)) is generated from it, one line per record, so the same facts can be read and compared with any text tool. The user's 2026-12-07 decision was a text trace versioned by a header line; when the binary layout built in JAM-730 was put to the user, the user chose on 2026-12-07 to keep both: the binary trace as the stored golden form and the text rendering committed beside it, both covered by rule 14.

The real runtime (`RealRuntime`) does not write traces. Its order of events depends on the OS and is not reproducible.

## Conventions

- All integers are **little-endian**.
- Every structure ends with the **CRC32C** (Castagnoli, the iSCSI checksum of [RFC 3720](https://www.rfc-editor.org/rfc/rfc3720) appendix B.4) of its preceding bytes, little-endian, computed by `crossdb_prims::crc32c`.
- Reserved bytes are written as zeros, and a version-1 reader rejects a structure whose reserved bytes are not zero.
- Times are **virtual nanoseconds** since the simulation started. They come from the simulated clock, never from the machine's clock.
- A **task number** is the order in which the task was spawned in the run: the first task (the run's main task) is 0. `0xFFFF_FFFF` means "no task".

## File layout

```
offset        size      content
0             64        header
64            32 × n    records 0 .. n-1; the last one is an end record
```

### Header (offset 0)

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | magic | ASCII `CDBTRACE` |
| 8..12 | version | `u32` = 1 |
| 12..16 | record size | `u32` = 32 |
| 16..24 | seed | `u64`: the seed the run's generator was created from |
| 24..28 | cores | `u32`: the number of simulated cores |
| 28..60 | reserved | zeros |
| 60..64 | checksum | CRC32C of bytes 0..60 |

### Record (offset 64 + 32 × i)

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | time | `u64`: virtual nanoseconds |
| 8 | kind | `u8`, from the table below |
| 9 | reserved | zero |
| 10..12 | core | `u16`: the simulated core the record is about |
| 12..16 | task | `u32`: task number |
| 16..24 | a | `u64`, meaning set by the kind |
| 24..28 | b | `u32`, meaning set by the kind |
| 28..32 | checksum | CRC32C of bytes 0..28 |

### Record kinds

| Kind | Name | task | a | b |
| -- | -- | -- | -- | -- |
| 1 | spawn | the new task | the spawning task, or `u64::MAX` for the main task and for tasks started by a cross-core message | 0 |
| 2 | poll | the task polled | how many tasks were ready when it was picked | the index the generator picked among them |
| 3 | finish | the task that returned its output | 0 | 0 |
| 4 | drop | a task dropped before it finished | 0 | 1 = aborted through its join handle, 2 = dropped at shutdown |
| 5 | timer set | the task that armed the timer | the deadline (virtual ns) | 0 |
| 6 | timer fired | the task whose timer fired | the deadline | 0 |
| 7 | I/O submit | the task that started the operation | the operation number | the operation kind |
| 8 | I/O complete | the task that started the operation | the operation number | the result code |
| 9 | I/O cancel | the task that dropped the operation's future | the operation number | 0 |
| 10 | message | the task spawned on the target core by the message | the source core | 0 |
| 11 | end | `0xFFFF_FFFF` | the number of poll records in the run | the number of tasks still alive at the end |

The core of a **message** record is the target core. The core of every other record is the core the task runs on. Operation numbers count from 0 in submit order over the whole run.

**Operation kinds:** 1 read, 2 write, 3 sync data (`fdatasync` semantics), 4 sync all (`fsync`), 5 write then sync data (linked), 6 accept, 7 connect, 8 send, 9 receive.

**Result codes:** a value of 0 or more is the number of bytes transferred (0 for operations that transfer nothing, such as a sync or a connect). A negative value, stored as the `u32` bit pattern of an `i32`, is a portable error:

| Code | Error |
| -- | -- |
| −1 | not found |
| −2 | already exists |
| −3 | connection refused |
| −4 | connection reset |
| −5 | broken pipe |
| −6 | invalid input |
| −7 | address in use |
| −99 | any other error |

The simulator makes its own errors, so these codes never depend on the OS's `errno` or Win32 error values.

## Digest

The **digest** of a trace is its length in bytes and a CRC32C, printed as `trace v1 len=<bytes> crc32c=<8 lowercase hex digits>`. The CRC32C runs over the header's bytes 0..60 and every record's bytes 0..28, in file order: every byte **except the structures' own checksum fields**. Two traces with the same digest are treated as equal by the cross-OS CI job; the golden-file tests compare whole files byte for byte.

The checksum fields are left out because a CRC over a block followed by that block's own CRC always leaves the CRC register in the same state, whatever the block held. A CRC32C over the whole file would then depend only on its length: two different traces of the same length would get the same value. (This is the CRC residue property described in [Computation of cyclic redundancy checks](https://en.wikipedia.org/wiki/Computation_of_cyclic_redundancy_checks); no more authoritative published statement was found, so the repository's own test is the proof.) The test `a_whole_file_crc_would_only_see_the_length` (`crossdb/crates/crossdb-rt/src/trace.rs`) shows this on two different one-record traces. It was found while building JAM-730, when 20 different seeds gave only 3 distinct whole-file values.

## Text rendering

The text rendering of a version-1 trace (`crossdb_rt::trace::render_text`, `Trace::text`) is UTF-8 (in practice ASCII) with LF line endings:

1. A header line: `CDBTRACE text v1 seed=<seed> cores=<cores> records=<count>`, the numbers in decimal. The `v1` is the version of the binary trace it renders.
2. One line per record, in file order: `t=<time>ns core=<core> task=<task or -> <kind name>` followed by the kind's fields, for example `t=4348499ns core=0 task=0 io-complete op=0 result=4096`. The kind names and fields are those of [Record kinds](#record-kinds).
3. Every line, the last included, ends with one LF.

Its **digest** is its length in bytes and the CRC32C of all its bytes (the text has no checksum fields), printed as `text v1 len=<bytes> crc32c=<8 lowercase hex digits>`.

## Reading a trace

A version-1 reader (`crossdb_rt::trace::read`):

1. Checks that the file is at least 64 + 32 bytes long and that its length minus 64 is a multiple of 32.
2. Reads the header: magic, version 1, record size 32, zero reserved bytes, checksum. Any mismatch is an error.
3. Reads every record: checksum, zero reserved byte, a known kind. Any mismatch is an error naming the record's index.
4. Checks that the last record, and only the last record, is an end record.

## Why it is shaped this way

- **Fixed 32-byte records with their own checksum.** A reader never needs a length field it cannot trust, a damaged record is found by index, and a fuzzer can mutate any byte and expect a clean error. Variable-length records would be shorter but need lengths that can be damaged.
- **Numbers, not names.** Task numbers, operation numbers and portable error codes keep pointers, paths, OS error values and machine-specific clocks out of the trace. Those differ between machines, and the trace must be byte-identical everywhere.
- **The picked index is recorded.** The poll record's `a` and `b` let a reader see every scheduling choice the generator made, so two diverging traces show the first step where the scheduler chose differently.

## Golden files

`crossdb/crates/crossdb-rt/golden/runtime-trace/v1/`, checked by the tests in `crossdb/crates/crossdb-rt/tests/trace_golden.rs`. Git treats them as binary (`.gitattributes`: `crossdb/**/golden/** binary`), so line endings are never converted. Each golden workload (a named workload in `crossdb_rt::sim::workloads`, run with a fixed seed) has two files: `<name>-seed<seed>-cores<cores>.cdbtrace` and its text rendering `<name>-seed<seed>-cores<cores>.cdbtrace.txt`. The tests check that:

- every binary golden file is read without error by the version-1 reader;
- running its workload again with its seed produces both files byte for byte;
- the text file is exactly the rendering of the binary file;
- both digests match the ones recorded in `crossdb/crates/crossdb-rt/golden/runtime-trace/v1/DIGESTS`, one `<file> <digest>` line per file.

A missing golden file is written only when `CROSSDB_WRITE_GOLDEN=1` is set, and an existing one is never overwritten. CI also runs `crossdb-runtime-demo digests` on every leg (x86_64 Linux, Arm Linux, Windows) and a final job checks that the three outputs are identical to each other and to `DIGESTS`.

## Versioning

The version is the header's `u32` at offset 8. A future version 2 must still read every version-1 golden file, decode the same records from it, and render the same text.
