# CrossDB Quarantine Log Format

_Last updated: 2026-12-09, in DB 11 (JAM-738). The format was approved by the user on 2026-12-09._

The quarantine log is the registry of data units CrossDB has found damaged and set aside (DB 11 design decision 2). When a read finds a page whose checksum fails, the engine reports it (an `error` event and a `PageChecksumMismatch` error to the caller) and appends a **quarantine** record here, so later reads refuse that page at once and an operator can list what is quarantined. When an operator has repaired or rebuilt the unit, a **release** record clears it.

It is written by `crossdb-diag-store` (`crossdb/crates/crossdb-diag-store/src/quarantine.rs`), in the storage layer. The file is `quarantine.cdbq` in the database directory.

Rule 14 applies: this page specifies the format before it is written; it is versioned (`quarantine-log/1`), registered in `crossdb/formats.txt`, and golden files in `crossdb/crates/crossdb-diag-store/golden/quarantine-log/v1/` must be read by every later version.

## Conventions

- All integers are little-endian.
- The file starts with the 32-byte [file prefix](CrossDB-Storage-Format#file-prefix), magic ASCII `CDBQUAR_`, version 1, `header_len` 32, checksum `crc32c/1`.
- Every record is a multiple of 8 bytes and carries its own `crc32c/1` checksum in an 8-byte slot at offset 8 (the low 4 bytes hold the CRC; the high 4 bytes are zero), computed over the whole record with the slot left out, as [`Checksum::seal`](CrossDB-Storage-Format#checksums) does.
- Strings are UTF-8, not terminated.
- Reserved and padding bytes are zero, and the reader checks them.

## File layout

```
offset   size        content
0        32          file prefix (magic CDBQUAR_, version 1)
32       record_len  record 0
...                  records 1 .. n-1, back to back
```

## Record

| Bytes | Field | Value |
| -- | -- | -- |
| 0..4 | record_len | `u32`: the whole record, padding included; a multiple of 8, from 48 to 65 536 |
| 4..6 | kind | `u16`: 1 quarantine, 2 release |
| 6..8 | reserved | zero |
| 8..16 | checksum | `crc32c/1` of the record with these 8 bytes left out |
| 16..24 | time_unix_nano | `u64`: when the record was written (nanoseconds since the Unix epoch) |
| 24..32 | unit | `u64`: the unit's number in its file (a page number) |
| 32..34 | file_len | `u16`: bytes of `file` |
| 34..36 | code_len | `u16`: bytes of `code` |
| 36..40 | reason_len | `u32`: bytes of `reason` |
| 40..48 | reserved | zero |
| 48.. | file | the data file's path relative to the database directory |
| | code | the error code's name from `crossdb/errors.txt`, for example `PageChecksumMismatch` |
| | reason | one line saying what was found |
| | padding | zeros up to `record_len` |

`48 + file_len + code_len + reason_len` rounded up to a multiple of 8 must equal `record_len`. A release record has the same fields: `file` and `unit` name the unit released, `code` is the code it was quarantined for, and `reason` says what was done.

A unit is quarantined when its last record is a quarantine record.

## Protocol

**Create.** Write the file prefix to a new file and flush (`fdatasync` on Linux, `FlushFileBuffers` on Windows).

**Append.** Write the record at the end of the file and flush. `append` returns only after the flush.

**Open** (`QuarantineLog::open`):

1. Read the file prefix. A wrong magic, a bad checksum or an unknown version is an error (`FileBadMagic`, `FormatChecksumMismatch`, `FormatVersionUnknown`).
2. Read records from offset 32. A record is valid if its `record_len` is in range and fits in the file, its checksum matches, its kind is 1 or 2, its lengths add up, its reserved and padding bytes are zero and its strings are UTF-8.
3. The first invalid record ends the log. The bytes from it to the end of the file are cut and flushed before the log accepts appends, and the open reports how many bytes were cut (a `quarantine.log_cut` event at `WARN`).

## Why it is shaped this way

- **Append-only, one flush per record.** Quarantining is rare, and a record is acknowledged only once it is durable. A crash can tear only the last, unacknowledged record.
- **Cut at the first invalid record.** Every append is flushed before the next starts, so only the tail can be torn. If storage damaged an earlier record, cutting loses later entries, but the registry is a cache of what checksums already prove: a lost entry's page fails its checksum again on the next read and is quarantined again. Nothing acknowledged as healthy is ever trusted because of a lost entry.
- **The code as its name, not a number.** Names in `crossdb/errors.txt` never change or get reused, so the log stays readable by every later version and by people.

## Golden files

`crossdb/crates/crossdb-diag-store/golden/quarantine-log/v1/`, checked by `crossdb-diag-store`'s golden test.

| File | Holds | Opens to |
| -- | -- | -- |
| `empty.cdbq` | the file prefix only | no records |
| `two-pages.cdbq` | quarantine of pages 7 and 9 of `data/orders.cdb`, then a release of page 7 | page 9 quarantined |
| `torn-tail.cdbq` | `two-pages.cdbq` plus the first 20 bytes of another record | page 9 quarantined, 20 bytes cut |

## Versioning

The version is the file prefix's version field. A version 2 must still open every version-1 golden file as above.
