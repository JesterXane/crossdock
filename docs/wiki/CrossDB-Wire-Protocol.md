# CrossDB Wire Protocol

_Last updated: 2026-12-08, during JAM-737 (DB 10)._

**Status: planned (DB 51).** No protocol code exists yet. This page holds the rules the protocol must follow, set by DB 10 (JAM-737) and approved by the user on 2026-12-08 (decision 13 in `docs/proof/JAM-737.md`). The frames and messages are specified here by DB 51, before any code writes them (rule 14).

## Rules it follows

The wire protocol is a format like any other. It follows the [format policy](CrossDB-Storage-Format#format-policy) on the CrossDB Storage Format page:

- **IDs and versions.** Each frame and message type has a format ID and a version, `<id>/<version>`, and is registered in `crossdb/formats.txt` with its golden files ([Format IDs and versions](CrossDB-Storage-Format#format-ids-and-versions), [Golden files](CrossDB-Storage-Format#golden-files)).
- **Byte conventions.** Little-endian integers, naturally aligned fields, structures padded to 8 bytes, and reserved bytes written as zero and rejected if non-zero ([Byte conventions](CrossDB-Storage-Format#byte-conventions)).
- **Checksums.** Where a frame carries a checksum, it uses the policy's algorithms (`crc32c/1` by default, `xxh3-64/1` with a written reason) ([Checksums](CrossDB-Storage-Format#checksums)).
- **Decoders (rule 19).** The protocol parser reads untrusted input. It rejects bad input with an error naming the offset and field, never panics, uses bounded memory, and has a fuzz target and golden files ([Decoders](CrossDB-Storage-Format#decoders-rule-19)).

## Versions on the wire

The version rules of the format policy, applied to a connection:

- **Version handshake.** A connection starts with a handshake in which client and server agree on the protocol version both understand. Its bytes are specified by DB 51.
- **One release back.** As for files ([Compatibility](CrossDB-Storage-Format#compatibility-write-epochs-and-finalize)), a server talks to clients of its own release and of the previous one. An unsupported version is refused cleanly, with an error that names both versions.

## Frames

_Planned (DB 51)._

## Messages

_Planned (DB 51)._
