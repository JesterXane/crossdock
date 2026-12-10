# CrossDB Lock Holder Format

_Last updated: 2026-12-09, during JAM-953 (DB 17a)._

Only one open file at a time holds a CrossDB data directory. `crossdb_io::Storage::open` takes an OS lock on the file `crossdb.lock` in the directory's root ([CrossDB Architecture](CrossDB-Architecture#the-data-directory-lock-db-17a)). The process that gets the lock writes a **holder record** into that file, so a refused process can say who holds the directory: `in use by PID 4120 on db1 (embedded, crossdb 0.1.0, since 2026-12-09T14:02:11Z)`.

The record **names, it never decides**. Only the OS lock decides whether a directory is held. A record left behind by a killed holder is never trusted, and a record that does not decode only means the refusal names no holder.

Rule 14 applies: this page specifies the format before the code, the format is versioned, and golden files in `crossdb/crates/crossdb-io/golden/lock-holder/v1/` must be read by every later version. It is registered in `crossdb/formats.txt` as `lock-holder 1`, owned by `crossdb-io`, and joins write epoch 1 ([CrossDB Storage Format, "Epochs"](CrossDB-Storage-Format#epochs)). The format was approved by the user on 2026-12-09 (proof decisions 3 and 10 of `docs/proof/JAM-953.md`).

## Layout

All integers are **little-endian**. The whole record is one header in DB 10's framing ([CrossDB Storage Format, "File prefix"](CrossDB-Storage-Format#file-prefix)), sealed with the `crc32c/1` checksum over every byte except the checksum slot.

| Offset | Size | Field | Value |
| -- | -- | -- | -- |
| 0 | 8 | magic | `CDBLOCK1` (ASCII) |
| 8 | 8 | checksum | `crc32c/1` in the low 4 bytes; the high 4 are zero |
| 16 | 2 | file version | `1` |
| 18 | 2 | header length | `56 + h + v` rounded up to a multiple of 8: the whole record |
| 20 | 4 | write epoch | the writer's epoch, from 1 |
| 24 | 8 | reserved | zero |
| 32 | 4 | PID | the holder's process ID (`u32`) |
| 36 | 1 | mode | `1` server, `2` embedded |
| 37 | 3 | reserved | zero |
| 40 | 8 | start time | when the holder took the lock: nanoseconds since 1970-01-01T00:00:00Z (`i64`, Unix time, so no leap seconds) |
| 48 | 2 | `h` | host name length in bytes, at most 255 |
| 50 | 2 | `v` | version length in bytes, at most 255 |
| 52 | 4 | reserved | zero |
| 56 | `h` | host name | UTF-8 |
| 56 + `h` | `v` | version | the holder's CrossDB version, UTF-8 |
| 56 + `h` + `v` | 0 to 7 | padding | zero, to the header length |

The shortest record is 56 bytes and the longest 568 (`56 + 255 + 255`, rounded up).

## Writing

The holder writes the record from offset 0 once it holds the lock, then sets the file's length to the record's length. A host name or version longer than 255 bytes is cut at the last whole UTF-8 character that fits. The host name is `gethostname(2)` on Linux and `GetComputerNameExW(ComputerNameDnsHostname)` on Windows; when it cannot be read, the host name is empty.

A reader can race the write and see a partial record. It then fails to decode, and the refusal names no holder; who holds the directory does not change.

## Reading

A refused process reads at most 569 bytes from offset 0 and decodes them. The input is rejected, with the byte offset and the field, when:

- the file prefix fails DB 10's checks (magic, file version not 0, header length at least 32 and a multiple of 8, write epoch not 0, reserved bytes, checksum);
- the file version is not 1;
- the header length is below 56, differs from the input's length, or differs from `56 + h + v` rounded up;
- the mode is not 1 or 2;
- `h` or `v` is above 255;
- a reserved or padding byte is not zero;
- the host name or the version is not UTF-8.

The decoder reads untrusted bytes, so rule 19 applies. It never panics: every input is a record or an error. Its rejection tests are in `crossdb/crates/crossdb-io/src/holder.rs`. The fuzz target `lock-holder` and the independent review are machinery, in JAM-1012 (rule 22); until the target lands, `crossdb/formats.txt` names its fuzz target `pending:JAM-1012` (decision AM in DB 6).

## Showing the start time

The start time is shown as UTC civil time to the second, `YYYY-MM-DDTHH:MM:SSZ` (the `Z` form of [RFC 3339](https://www.rfc-editor.org/rfc/rfc3339) section 5.6), rounding toward the past. The date comes from Howard Hinnant's published `civil_from_days` algorithm ([chrono-Compatible Low-Level Date Algorithms](https://howardhinnant.github.io/date_algorithms.html#civil_from_days)). Every `i64` of nanoseconds lies between 1677-09-21T00:12:43Z and 2262-04-11T23:47:16Z, so the year always has four digits.

## Golden files

| File | Record |
| -- | -- |
| `embedded.lock` | PID 4120, embedded, 2026-12-09T14:02:11Z, host `db1`, version `0.1.0` (64 bytes, no padding) |
| `server-padded.lock` | PID 4294967295, server, one nanosecond before 1970, host `h`, empty version (64 bytes, 7 bytes of padding) |
| `longest.lock` | PID 1, embedded, the largest `i64` start time, a 255-byte host name of two-byte characters and one ASCII letter, a 255-byte version (568 bytes) |

`crossdb-golden` decodes each one and compares it with `crossdb_io::holder::golden_examples()`. `crates/crossdb-io/tests/golden.rs` also checks that the writer still writes the same bytes.
