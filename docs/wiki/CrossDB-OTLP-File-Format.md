# CrossDB OTLP File Format

_Last updated: 2026-12-09, in DB 11 (JAM-738). The format was approved by the user on 2026-12-09._

Until the OBS epic provides a collector, CrossDB writes its telemetry to local files (DB 11 design decision 7): the OTLP file exporter in `crossdb-diag-store` (`crossdb/crates/crossdb-diag-store/src/otlp_file.rs`) frames each export request in a checksummed record, and `crossdb-diag dump` reads the files back. A record's payload is exactly the protobuf bytes an OTLP/gRPC or OTLP/HTTP exporter would send (`ExportLogsServiceRequest`, `ExportTraceServiceRequest` or `ExportMetricsServiceRequest`, opentelemetry-proto v1.12.0), so a later tool can forward the files to any OTLP collector unchanged.

Rule 14 applies: this page specifies the format before it is written; it is versioned (`otlp-file/1`), registered in `crossdb/formats.txt`, and golden files in `crossdb/crates/crossdb-diag-store/golden/otlp-file/v1/` must be read by every later version.

## Conventions

- All integers are little-endian.
- The file starts with a 64-byte header: the 32-byte [file prefix](CrossDB-Storage-Format#file-prefix) (magic ASCII `CDBOTLP_`, version 1, `header_len` 64, checksum `crc32c/1`) and 32 more bytes below, all covered by the prefix's checksum.
- Every record is a multiple of 8 bytes and carries a `crc32c/1` checksum in an 8-byte slot at offset 8, computed over the whole record with the slot left out.
- Reserved and padding bytes are zero, and the reader checks them.

## Header

| Bytes | Field | Value |
| -- | -- | -- |
| 0..32 | file prefix | magic `CDBOTLP_`, version 1, header_len 64 |
| 32..40 | created_unix_nano | `u64`: when the file was created |
| 40..48 | sequence | `u64`: the file's number in its directory, from 1 |
| 48..64 | reserved | zero |

## Record

| Bytes | Field | Value |
| -- | -- | -- |
| 0..4 | payload_len | `u32`: bytes of payload, from 1 to 16 777 216 (16 MiB) |
| 4 | signal | `u8`: 1 logs (`ExportLogsServiceRequest`), 2 traces (`ExportTraceServiceRequest`), 3 metrics (`ExportMetricsServiceRequest`) |
| 5..8 | reserved | zero |
| 8..16 | checksum | `crc32c/1` of the record with these 8 bytes left out |
| 16..16+payload_len | payload | the export request's protobuf bytes |
| | padding | zeros up to a multiple of 8 |

## Directory and rotation

- Files are named `otlp-<sequence>.cdbotlp`, the sequence in 20 decimal digits with leading zeros, so names sort in order.
- The exporter appends to the file with the highest sequence. When appending a record would take the file past `max_file_bytes` (default 64 MiB), it starts the next file instead. A record larger than `max_file_bytes` gets a file of its own.
- After starting a new file, it deletes the oldest files until at most `max_files` (default 8) remain.
- Records are written in batches, one per flush of the telemetry hub, and each batch is flushed to storage (`fdatasync`, `FlushFileBuffers`) before the export returns.

## Reading

The reader (`otlp_file::read`) reads the header, then records from offset 64. The first invalid record (length out of range or past the end of the file, a checksum mismatch, an unknown signal, non-zero reserved or padding bytes) ends the file: the reader returns the records before it and the number of bytes after it. Only the last file of a directory can have a torn tail, from a crash during an append; the exporter never appends to a file it did not create in the current process, so a torn file is left as it is.

## Why it is shaped this way

- **Protobuf payloads unchanged.** The files hold what the wire would carry, so forwarding them needs no conversion and `protoc --decode` reads any record.
- **Checksummed frames.** A torn write or storage damage is detected per record, not by a failed protobuf parse, which could silently accept damaged bytes.
- **Rotation by size and count.** The files never grow without bound, and the oldest telemetry goes first.

## Golden files

`crossdb/crates/crossdb-diag-store/golden/otlp-file/v1/`, checked by `crossdb-diag-store`'s golden test.

| File | Holds |
| -- | -- |
| `three-signals.cdbotlp` | sequence 1: one logs record, one traces record and one metrics record (the samples of the golden test) |
| `torn-tail.cdbotlp` | `three-signals.cdbotlp` plus the first 12 bytes of another record: reads as the same three records, 12 bytes after them |

## Versioning

The version is the file prefix's version field. A version 2 must still read every version-1 golden file as above.
