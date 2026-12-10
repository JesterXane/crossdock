# CrossDB Probe Journal Format

_Last updated: 2026-12-07, after JAM-729 (DB 2)._

The probe journal is CrossDB's first on-disk format. It is **test-only**: the crate that writes it, `crossdb-probe` (`crossdb/testing/crossdb-probe`), is in the `test` layer and never ships. Its job is to prove that when a flush fails, the platform layer loses no acknowledged record and keeps no torn one ([CrossDB Architecture](CrossDB-Architecture#the-durability-self-test-and-flush-failures)). The engine's real write-ahead log is planned (`crossdb-wal`, in the storage layer).

Rule 14 still applies: the format was specified here before it was written, it is versioned, and golden files in `crossdb/testing/crossdb-probe/golden/probe-journal/v1/` must be read by every later version. The format was approved by the user on 2026-12-07.

## Conventions

- All integers are **little-endian**.
- Every structure is one **64-byte block**. Its last 4 bytes are the **CRC32C** (Castagnoli, the iSCSI checksum of [RFC 3720](https://www.rfc-editor.org/rfc/rfc3720) appendix B.4) of its first 60 bytes, little-endian. CRC32C is computed by `crossdb_prims::crc32c` (`crossdb/crates/crossdb-prims/src/crc32c.rs`).
- Reserved bytes are written as zeros. The version-1 reader does not check them; like every other byte, they are covered by the checksum.

## File layout

```
offset   size     content
0        64       header
64       64       marker slot A   (even generations: 0, 2, 4, ...)
128      64       marker slot B   (odd generations: 1, 3, 5, ...)
192      64 × n   records 0 .. n-1
```

A new journal (generation 0, no records) is 128 bytes long: the header and slot A. Slot B is written by the first append.

### Header (offset 0)

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | magic | ASCII `CDBPROBE` |
| 8..12 | version | `u32` = 1 |
| 12..16 | record size | `u32` = 64 |
| 16..60 | reserved | zeros |
| 60..64 | checksum | CRC32C of bytes 0..60 |

### Marker (offsets 64 and 128)

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | magic | ASCII `CDBMARK1` |
| 8..16 | generation | `u64`; generation `g` lives in slot A if `g` is even, slot B if it is odd |
| 16..24 | committed | `u64`: the number of acknowledged records |
| 24..60 | reserved | zeros |
| 60..64 | checksum | CRC32C of bytes 0..60 |

A marker found in the wrong slot for its generation is ignored.

### Record (offset 192 + 64 × seq)

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | seq | `u64`: the record's index, from 0 |
| 8..56 | payload | 48 bytes |
| 56..60 | reserved | zeros |
| 60..64 | checksum | CRC32C of bytes 0..60 |

## Protocol

**Create.** Truncate the file to 0, write the header and marker generation 0 (committed 0) in slot A, flush (`fdatasync` on Linux, `FlushFileBuffers` on Windows).

**Append** (`Journal::append`, `crossdb/testing/crossdb-probe/src/lib.rs`):

1. Write the new records after the committed ones.
2. Flush. The records are durable but not yet acknowledged.
3. Write marker generation `g + 1` with the new committed count into slot `(g + 1) % 2`, the slot that does **not** hold the current marker.
4. Flush. Only now does `append` return `Ok`: the records are **acknowledged**.

If the current generation `g` is 2^64−1, there is no next generation: `append` returns an error (`InvalidData`, "generation exhausted") before step 1 and writes nothing. Appending can never reach that generation; only a damaged or crafted marker claims it, and such a file still recovers (DB 6, JAM-733, approved by the user 2026-12-09; found by the probe-journal fuzz target).

If any step fails, `append` returns the error and no record of the batch is acknowledged. A flush error is never retried: on the real platform it poisons the instance or aborts the process ([CrossDB Architecture](CrossDB-Architecture#the-durability-self-test-and-flush-failures)).

**Recover** (`Journal::recover`):

1. Read the header. A short file, a wrong magic or checksum, or a version or record size other than 1 and 64 is an error (`BadHeader`).
2. Read both marker slots. Keep the valid ones (magic, checksum, and generation parity matching the slot) and take the one with the highest generation. If neither is valid: error (`NoMarker`).
3. Read records `0 .. committed`. Each must exist, pass its checksum and carry `seq` equal to its index. Otherwise: error (`CommittedRecordDamaged`). The storage lost data it had confirmed, and recovery says so rather than hiding it.
4. If the file is longer than `192 + 64 × committed`, cut it back to that length and flush. This drops records that were written but never acknowledged, and any torn write.

## Why it is shaped this way

- **Two marker slots.** A crash while writing a marker can leave it torn. The previous marker is in the other slot and untouched, so recovery falls back to it. Those records had not been acknowledged, so nothing confirmed is lost. With a single slot, a torn marker would leave no valid marker at all. This option was weighed with the user against a single slot and against having no marker (keep the longest valid prefix of records), which cannot tell an acknowledged record from an unflushed one that happened to reach the disk.
- **Records flushed before the marker.** The marker never points at records that are not yet durable.
- **Fixed 64-byte blocks with their own checksum.** A torn or partly written block fails its checksum. Recovery never needs a length field it cannot trust.

## Golden files

`crossdb/testing/crossdb-probe/golden/probe-journal/v1/`, checked by `version_1_golden_files_recover_exactly` (`crossdb/testing/crossdb-probe/tests/golden.rs`). Git treats them as binary (`.gitattributes`: `crossdb/**/golden/** binary`), so line endings are never converted.

| File | Bytes | Recovers to |
| -- | -- | -- |
| `empty.journal` | 128 | 0 records, generation 0, nothing cut |
| `three-records.journal` | 384 | records 0, 1, 2 (payload `payload(n)`), generation 2, nothing cut |
| `torn-tail.journal` | 468 | records 0, 1, 2, generation 2, 84 bytes cut: an unacknowledged valid record 3 (64 bytes) and 20 bytes of `0xEE` |

`payload(n)` (`crossdb_probe::payload`) is 48 bytes: `n` as a little-endian `u64`, then bytes `(31n + 7i) mod 256` for `i` from 8 to 47.

## Versioning

The version is the header's `u32` at offset 8. A future version 2 must still recover every version-1 golden file exactly as above. The marker magic `CDBMARK1` carries the marker layout's own version.
