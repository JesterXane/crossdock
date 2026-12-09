# ARCH Run Log Format

_Last updated: 2026-12-09, during JAM-727 (ARCH 59). Format 1 was approved by the user on 2026-12-09, as drafted; the same day decision 80 moved the writing of records from the runner to the instance's init stage, with no change to the bytes. Its writer and reader are `arch/tools/arch-run`._

Everything an instance prints goes to a **run log**: a file on the node's disk, one per start of an instance (decision 16). Each line the instance writes to its standard output or standard error becomes one record, kept byte for byte.

**Who writes it (decision 80).** The process runner `arch-run` creates the file, writes the header and passes the open file to the instance's **init stage** (PID 1 of its namespaces) as a close-on-exec descriptor, so the entry never holds it. Init reads the entry's standard output and standard error from its own pipes and appends every record, then the `exit` record, and syncs the file before it exits, so the last lines before a crash survive. The runner only watches: it learns the exit from the log's last record once init has ended. Init also outlives its entry when the instance is killed: the runner sets init's `oom_score_adj` to -1000 before it starts the entry, and the kernel never kills such a task in a group OOM kill ("Tasks with the OOM protection (oom_score_adj set to -1000) are treated as an exception and are never killed", [Control Group v2](https://docs.kernel.org/admin-guide/cgroup-v2.html), `memory.oom.group`); a `stop` whose grace runs out kills every process but init (decision 82). So the log ends with the entry's exit, `signal 9` when it was killed. Because nothing the runner holds carries the instance's output, the instance keeps running and logging while the runner itself restarts (decision 70). Until OBS exists the run log is where an instance's output lives; a follow-up ticket, blocked by OBS 2 (JAM-582), ships run logs to OBS, resuming from a record's sequence number.

Rule 14 applies: this page is written before the code, the format is versioned, and golden files (`arch/tools/arch-run/golden/run-log/v1/`) must be read the same way by every later version. A run log holds bytes written by the workload, so rule 19 applies to its reader: it is fuzzed nightly for robustness (no crash or hang, bounded memory, every input refused or read).

## Design rules

- **Bytes as written.** A record holds exactly the bytes the instance wrote, without the line's ending newline: invalid UTF-8, escape codes and NUL bytes included. Nothing is escaped or changed.
- **Append only.** Init only appends. A file is never rewritten, and a new start of the instance gets a new file.
- **Each record checks itself.** Every record carries a CRC-32C ([`crc32c/1`](CrossDB-Storage-Format#crc32c1)) over its own bytes, so a reader can tell where valid data ends.
- **A torn tail is normal, not an error.** A crash or power loss can leave a partial record at the end. A reader stops at the first record that is incomplete or fails its check, and reports how many bytes it skipped.
- **No clocks.** Records are ordered by sequence number. A record carries no wall-clock time, so the format needs no date or time handling (rule 19).

## Where the files are

`<state>/logs/<instance>/<start>.cxl`, where `<state>` is the runner's state directory (`arch-run serve --state`), `<instance>` is the instance ID as 32 lower-case hex digits, and `<start>` is the start number in decimal: `1` for the first start, one more for each restart. The files of an instance are deleted when the instance is removed (API request `remove`, wiki [ARCH-Run-API-Format](ARCH-Run-API-Format)), and not before.

## File layout

```
+----------+----------+----------+-----
| header   | record 1 | record 2 | ...
+----------+----------+----------+-----
```

Integers are little-endian. **Text** is a u16 byte length followed by that many bytes, in a character set of [ARCH-Artifact-Format](ARCH-Artifact-Format#manifest).

### Header

| # | Field | Encoding | Rules |
| --: | -- | -- | -- |
| 1 | magic | 4 bytes | ASCII `CXRL` |
| 2 | format | u16 | `1` |
| 3 | reserved | u16 | `0` |
| 4 | instance ID | 16 bytes | Not all zero |
| 5 | start | u32 | 1 or more: which start of the instance this file records |
| 6 | unit | text | Name characters, 1 to 63 bytes |
| 7 | release | text | Release characters, 1 to 64 bytes |
| 8 | node | text | Identity characters, 1 to 253 bytes: the node's host name, as the runner read it from `/proc/sys/kernel/hostname` at start |
| 9 | checksum | u32 | CRC-32C of fields 1 to 8 |

### Record

| # | Field | Encoding | Rules |
| --: | -- | -- | -- |
| 1 | length | u32 | The payload's length, 0 to 65,536 |
| 2 | kind | u8 | `1` standard output line, `2` standard error line, `3` exit, `4` dropped |
| 3 | flags | u8 | Bit 0 `open`: the line has not ended (see below). Other bits `0`. Only kinds 1 and 2 may set it |
| 4 | reserved | u16 | `0` |
| 5 | sequence | u64 | 1 for the file's first record, one more for each record after it |
| 6 | payload | `length` bytes | By kind (below) |
| 7 | checksum | u32 | CRC-32C of fields 1 to 6 |

**Payloads by kind:**

- `1` and `2`, a **line**: the bytes the instance wrote to that stream up to, not including, a newline (0x0A). A line longer than 65,536 bytes is split: every part but the last has the `open` flag set. When a stream closes in the middle of a line, its last record also has `open` set. Lines of the two streams are interleaved in the order init read them.
- `3`, **exit**: 5 bytes, the instance's exit as in the run API (exit kind u8: `1` code, value 0 to 255; `2` signal, value 1 to 64; then the value as i32). Written once by init, as the file's last record, before it syncs the file and exits; the runner reports the exit from it.
- `4`, **dropped**: 8 bytes, a u64 count of lines not written because the file reached its size cap (below), at least 1. Written once, when the stream ends or the instance exits, just before the exit record.

### Size cap

A file holds at most `arch-run serve --log-max-bytes` bytes (default 1 GiB, at least 1 MiB). Once a line record would take the file past the cap, init stops writing line records, counts the lines it drops, and writes one `dropped` record and the `exit` record at the end. Those last two records may take the file a little over the cap. Reading the pipes never stops, so a chatty instance never blocks on its own output.

## Reading

1. Read and check the header. Any problem in the header is an error (below); no record is read.
2. Read records in order. Stop at the first record that runs past the end of the file, has a bad checksum, breaks a field rule, or has the wrong sequence number. Everything from that record to the end of the file is the **torn tail**. The reader returns the records before it and the torn tail's length in bytes (often 0).
3. A file with no exit record belongs to a start whose init did not finish writing it (the instance is still running, or init was killed, or the machine stopped).

## Errors

Errors are about the header only. Record problems end the file as a torn tail.

| Code | Meaning |
| -- | -- |
| `truncated` | The file ends inside the header |
| `bad-magic` | The file does not start with `CXRL` |
| `unsupported-format` | The format is not `1` |
| `reserved-not-zero` | The header's reserved field is not `0` |
| `bad-value` | The instance ID is all zero, or the start is 0 |
| `bad-text` | A text field has a character outside its set, or a length outside its range |
| `bad-checksum` | The header's checksum does not match |

## Golden files

`arch/tools/arch-run/golden/run-log/v1/` (planned), registered in `arch/formats.txt`, so `crossdb-policy formats --root arch` freezes them. Each `<name>.cxl` has exactly one of:

- `<name>.model`: what it reads to, one fact per line: the header, each record, and the torn tail's length; or
- `<name>.error`: the code every reader must report.

The valid files cover every record kind, the `open` flag, an empty line, a 65,536-byte line, invalid UTF-8, a file with only a header, and torn tails (a cut record, a bad checksum, a wrong sequence number, a zero-filled tail). Every error code is pinned by at least one file.

## Fuzzing

A `run-log` target in `arch-fuzz` mutates the golden files. Every input must be refused with a code from the table, or read to records and a torn tail whose re-encoding is exactly the input.

## Versioning

Format 1 readers refuse any other `format` value. A later format adds a new number and keeps reading format 1's golden files.
