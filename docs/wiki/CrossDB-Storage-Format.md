# CrossDB Storage Format

_Last updated: 2026-12-10, during JAM-740 (DB 13)._

This page has three parts:

1. The **[format policy](#format-policy)** (DB 10, JAM-737): the rules every byte CrossDB writes, to disk or to the wire, follows. These include versioning, compatibility, byte conventions, checksums, golden files and the checks that enforce them.
2. The **[format registry](#format-registry)**: every CrossDB format in use, with its version, owner, specification and golden files.
3. The **primitive formats** (DB 4, JAM-731), from [Primitive format IDs](#primitive-format-ids) on. These are the checksums, hashes, variable-length integers and bit-packed integer layouts that other formats are built from. A file or message format names the primitives it uses by their format IDs.

Rule 14 (CLAUDE.md) applies to all of them. Every format is specified on the wiki before it is written, is versioned, and is covered by golden files that every later version must read. The wire protocol has its own page, [CrossDB Wire Protocol](CrossDB-Wire-Protocol) (planned, DB 51), and follows the same policy.

## Format policy

Approved by the user on 2026-12-08 (JAM-737; the decisions are in `docs/proof/JAM-737.md`).

### Format IDs and versions

- A format is named by an **ID and a version**, written `<id>/<version>`, for example `crc32c/1` or `probe-journal/1`. A format is never changed in place. A change makes a new version, and every earlier version stays readable forever.
- Versions are kept at three levels:
  - **File:** every CrossDB file starts with the [file prefix](#file-prefix). It holds an 8-byte magic that names the file type and a `u16` file-format version.
  - **Page:** every page starts with the [page prefix](#page-prefix). It holds a `u16` page type ID and a `u16` page version, so each page type evolves on its own.
  - **Record:** every record header carries a `u8` record-type version, at a fixed offset that its page type's format page states. A record type that needs more than 255 versions gets a new record type ID.
- Each version of each structure has its own section or `<Name>-Format` page, written and approved before the code that writes it.

### File prefix

The first 32 bytes of every CrossDB file:

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | magic | 8 ASCII bytes, one value per file type, listed in the [registry](#format-registry) |
| 8..16 | checksum | of header bytes `0..header_len` with this field excluded (see [Checksums](#checksums)) |
| 16..18 | file version | `u16`, from 1 |
| 18..20 | header_len | `u16`: the length of the whole header, a multiple of 8, at least 32 |
| 20..24 | write epoch | `u32`, from 1 (see [Compatibility](#compatibility-write-epochs-and-finalize)) |
| 24..32 | reserved | zero |
| 32..header_len | | fields of the file type, defined on its format page |

### Page prefix

The first 16 bytes of every page:

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | checksum | of page bytes `0..page_len` with this field excluded |
| 8..10 | page type ID | `u16`, listed in the [registry](#format-registry) |
| 10..12 | page version | `u16`, from 1 |
| 12..16 | page_len | `u32`: the length of the page in bytes |
| 16..page_len | | fields of the page type, defined on its format page (DB 13 onward) |

Log batches (DB 16) follow the same rule: a checksum at a fixed offset in their header, covering the whole batch except the checksum field.

### Byte conventions

These apply to every format, unless a primitive's own definition says otherwise (for example the canonical big-endian bytes of `xxh64/1`).

- Integers are **little-endian**.
- Every field is **naturally aligned** within its structure: an `n`-byte integer starts at a multiple of `n`. Structures are padded to a multiple of 8 bytes.
- **Reserved bytes** are written as zero. A reader of that version rejects a non-zero reserved byte. A later version that uses them is a new version.
- Each file type has an **8-byte ASCII magic**. Each page type has a `u16` page type ID.

### Checksums

- Every file header, page and log batch carries a checksum in an 8-byte slot at a fixed offset in its header. The checksum covers every byte of the unit except the slot itself, and is computed with the slot's bytes left out (not zeroed).
- The default algorithm is [`crc32c/1`](#crc32c1), stored as a little-endian `u32` in the slot's low 4 bytes, with the high 4 bytes zero. A reader rejects a non-zero high half.
- A format may use [`xxh3-64/1`](#xxh3-641-and-xxh3-1281) instead, stored as a little-endian `u64` in all 8 bytes, with the reason written on its format page (for example a unit large enough that a 64-bit checksum's lower collision odds are wanted). The algorithm is part of the format version: it never changes within a version.
- Formats written before this policy keep their own layouts (the runtime trace and the probe journal: a 32-bit CRC32C in their own positions). They are registered and frozen as they are.

### Compatibility: write epochs and finalize

- **Backward compatibility is mandatory.** Every binary reads every version of every format that was ever registered.
- A **write epoch** is a numbered set of writable versions, one per format. The table of epochs is a constant in `crossdb-prims::format` (`EPOCHS`), shown in the [registry](#epochs). A binary knows the epochs up to its own, `E_bin`.
- **Forward compatibility is one release back.** A binary of epoch `E_bin` writes every unit of a file in the versions of that file's write epoch, not its own newest versions, as long as the file's epoch is `E_bin` or `E_bin − 1`. A file that the new binary has written can therefore still be opened by the previous release, until the operator **finalizes** the upgrade.
- **Finalize** is an explicit, logged operator command. It raises a file's write epoch to `E_bin` (and is written to the WAL once DB 16 exists). After it, an older binary refuses the file cleanly, with an error that names the file's epoch and its own.
- A binary opens a file whose epoch is older than `E_bin − 1` read-only, until it is finalized. It refuses any file whose epoch is newer than `E_bin`.
- **Upgrade-on-write:** after finalize, every unit written is written in the new epoch's versions. Units that aren't written keep their old version and are read by that version's decoder.
- **Background rewriter** (planned, DB 17): right after finalize, a throttled background task rewrites every unit still in an older version. An I/O budget protects foreground latency; it is a fixed default until the resource governor (DB 48) sets it. Every run is written to the decision log (rule 16) and can be paused or stopped. Rule 16 asks that automatic physical changes can be undone. For an upgrade, undo means pausing or stopping a run. The rewritten units are not converted back, because after finalize no older binary may read the file anyway.

### Golden files

- Every registered format has a **golden directory**: `<crate>/golden/<id>/v<version>/` in the crate that owns the format. Formats checked against third-party **reference files** (see [Conventions](#conventions)) point at those files' directory instead.
- A golden set is **frozen when its version first merges to `main`**. From then on it is append-only: files may be added, but none may be changed or deleted. Every later commit must read it.
- Every golden directory has a `DIGESTS` file, with exactly one line per other file in the directory: `<file> [<note> ...] len=<bytes> xxh64=<16 lowercase hex digits>`, the [`xxh64/1`](#xxh641) digest (seed 0) of the whole file. The notes are free text and are not checked. `crossdb-policy formats` and `crossdb-golden` check every line against the file's bytes. Lines are only ever appended.
  - The digest is XXH64, not CRC32C. A CRC has the residue property: a block that ends with its own CRC always gives the same CRC register value, whatever its contents. A whole-file CRC32C over a file of self-checksummed blocks therefore depends only on the blocks' lengths, and misses a changed block: the test `a_whole_file_crc32c_cannot_see_changes_to_self_checksummed_blocks` in `crossdb/testing/crossdb-golden/tests/golden.rs` shows two different files with the same whole-file CRC32C and different XXH64 digests.
  - A format may keep its own digest lines in the same file, as `runtime-trace/1` does (`<file> crc32c=...`, wiki page CrossDB-Runtime-Trace-Format). The policy ignores lines without `xxh64=`, except to check that the file they name exists.
- Golden files are written only by a test run with `CROSSDB_WRITE_GOLDEN=1`, and only when they are missing. No test overwrites one.
- The format's tests decode every golden file of every version. Where the writer is deterministic, they also reproduce the current version's files byte for byte. The shared harness `crossdb-golden` (`crossdb/testing/crossdb-golden`) walks the registry and checks every directory.

### Decoders (rule 19)

Bytes read from disk or the wire may be corrupt or hostile, so every decoder:

- rejects bad input with an error that names the byte offset and the field, and never panics;
- uses memory bounded by the input it was given;
- has a robustness fuzz target (no crash or hang, bounded memory, every input either rejected or round-tripped) plus its golden files. Every registered format has its target in DB 6's fuzzer (JAM-733), run nightly; each later format adds its own in its ticket ([Testing](CrossDB-Architecture#testing-fuzzing-property-tests-and-logic-oracles-db-6)).

### Observability

`crossdb-prims::format` counts, in process, the units read and written per format ID and version, and every upgrade-on-write. `format::count(format, version, event)` adds one. Each thread has its own block of counters and is its only writer, so a count is a plain load and store, with no locked instruction. A block outlives its thread, so no count is lost. `format::stats()` sums every block into a snapshot, and `FormatStats::kv_line` prints it as `key=value` pairs, like the runtime's metrics. Versions 1 to 14 are counted on their own; version 15 and later share one slot, shown as `15+`. A store that holds several versions at once shows up in these counts. Exporting them to OBS comes with DB 11 (JAM-738).

### The format-change checklist

Every engine PR that adds or changes a format:

1. Writes or updates the format's section or `<Name>-Format` page **before** the code. A new version gets a new section; old versions stay documented.
2. Adds or updates its line in [`crossdb/formats.txt`](#format-registry) and, for a new version of a registered format, adds it to a new write epoch in `crossdb-prims::format::EPOCHS`. A new format's version 1 joins the current epoch until CrossDB's first release (DB 9 proof decision 24); after it, a new format starts a new epoch too.
3. Adds the new version's golden directory, with `DIGESTS`, and changes no existing golden file.
4. Adds or updates the decoder's fuzz target (rule 13) in crossdb-fuzz, names it in the registry line, and adds rejection tests.

`crossdb-policy formats` enforces what a machine can check (`.github/workflows/crossdb.yml`). It fails:

- a registry line that doesn't parse, or that names a crate, wiki page, golden directory or source file that doesn't exist;
- a golden directory with no `DIGESTS`, a `DIGESTS` line that doesn't match its file, or a file the `DIGESTS` file doesn't list;
- a golden directory, `golden/<id>/v<N>/` anywhere in the workspace, that no registry line names;
- when run with `--base <commit>`: any change to or deletion of a committed golden file since that commit (a move that keeps the bytes is allowed);
- when run with `--base <commit>`: a change to a registered format's source files without a change to its wiki page and golden directory, unless a commit since the base carries the trailer `Format-unchanged: <id>/<version> <reason>` for that format, for example a speed-up that leaves the bytes the same.

The pull request template (`.github/pull_request_template.md`) carries the same checklist for review.

## Format registry

The registry's source is `crossdb/formats.txt`, one format version per line, and `crossdb-policy` checks it. Each line has seven fields: the format ID, the version, the owning crate, the wiki page (with an optional anchor), the golden directory, the source files that define its bytes, and the format's **fuzz target** in crossdb-fuzz's registry. The fuzz target is required for every format, with no opt-out (rule 13; approved by the user on 2026-12-08 in DB 6). DB 6 (JAM-733) added the check that each named target exists: `crossdb-policy formats` looks for the target's module file (`probe-journal` is `probe_journal.rs`) and its `TARGET` in `ALL` in the folder `[workspace.metadata.policy] fuzz-targets` names (default `testing/crossdb-fuzz/src/targets`).

The fuzz-target field may instead be `pending:JAM-<digits>`, naming the Linear machinery ticket that will add the target (decision AL in DB 6, approved by the user on 2026-12-09). The per-PR `crossdb-policy formats` accepts a pending target and prints each pending format with its ticket (`PENDING <id>/<version> fuzz target: JAM-N`; with `--github`, also a warning annotation on the run). It still fails on a named target whose file or `ALL` entry is missing. `crossdb-policy formats --release` fails while any format is pending: it runs every night in `crossdb-fuzz-nightly.yml` and before the MVP is declared done. Anything after `pending:` other than `JAM-` and digits is a syntax error. This table shows the same lines.

| Format | Crate | Specification | Golden or reference files (under `crossdb/`) | Fuzz target |
| -- | -- | -- | -- | -- |
| `crc32c/1` | crossdb-prims | [CRC32C](#crc32c1) | `vectors/` (shared vector file) | `hashes` |
| `xxh64/1` | crossdb-prims | [xxHash64](#xxh641) | `vectors/` | `hashes` |
| `xxh3-64/1` | crossdb-prims | [XXH3](#xxh3-641-and-xxh3-1281) | `vectors/` | `hashes` |
| `xxh3-128/1` | crossdb-prims | [XXH3](#xxh3-641-and-xxh3-1281) | `vectors/` | `hashes` |
| `siphash-c-d/1` | crossdb-prims | [SipHash](#siphash-c-d1) | `crates/crossdb-prims/testdata/siphash/` (reference files) | `hashes` |
| `leb128/1` | crossdb-prims | [LEB128](#leb1281) | `vectors/` | `varint` |
| `zigzag/1` | crossdb-prims | [Zigzag](#zigzag1) | `crates/crossdb-prims/golden/zigzag/v1/` | `varint` |
| `fastlanes-pack/1` | crossdb-prims | [FastLanes bit-packing](#fastlanes-pack1) | `crates/crossdb-prims/golden/fastlanes-pack/v1/` | `bitpack` |
| `fastlanes-transpose/1` | crossdb-prims | [FastLanes transposition](#fastlanes-transpose1) | `crates/crossdb-prims/golden/fastlanes-transpose/v1/` | `bitpack` |
| `seq-pack/1` | crossdb-prims | [Sequential bit-packing](#seq-pack1) | `crates/crossdb-prims/golden/seq-pack/v1/` | `bitpack` |
| `runtime-trace/1` | crossdb-rt | [CrossDB Runtime Trace Format](CrossDB-Runtime-Trace-Format) | `crates/crossdb-rt/golden/runtime-trace/v1/` | `runtime-trace` |
| `probe-journal/1` | crossdb-probe | [CrossDB Probe Journal Format](CrossDB-Probe-Journal-Format) | `testing/crossdb-probe/golden/probe-journal/v1/` | `probe-journal` |
| `bench-result/1` | crossdb-bench-format | [CrossDB Bench Result Format](CrossDB-Bench-Result-Format#run-file-bench-result1) | `testing/crossdb-bench-format/golden/bench-result/v1/` | `bench-result` |
| `bench-accepts/1` | crossdb-bench-format | [CrossDB Bench Result Format](CrossDB-Bench-Result-Format#accepts-ledger-bench-accepts1) | `testing/crossdb-bench-format/golden/bench-accepts/v1/` | `bench-accepts` |
| `lock-holder/1` | crossdb-io | [CrossDB Lock Holder Format](CrossDB-Lock-Holder-Format) | `crates/crossdb-io/golden/lock-holder/v1/` | `pending:JAM-1012` (decision AM: the target lands in JAM-1012) |
| `crossql-corpus/1` | crossdb-crossql-corpus | [CrossDB CrossQL Corpus Format](CrossDB-CrossQL-Corpus-Format) | `testing/crossdb-crossql-corpus/golden/crossql-corpus/v1/` | `pending:JAM-1003` (decision AL: the target lands in JAM-1003) |
| `page-row/1` | crossdb-page | [ROW pages](#row-pages-page-row1) | `crates/crossdb-page/golden/page-row/v1/` | `pending:JAM-1022` (DB 13 decision 10: the targets land in JAM-1022) |
| `data-file/1` | crossdb-page | [Data files](#data-files-data-file1) | `crates/crossdb-page/golden/data-file/v1/` | `pending:JAM-1022` (DB 13 decision 10: the targets land in JAM-1022) |
| `doublewrite/1` | crossdb-page | [The doublewrite file](#the-doublewrite-file-doublewrite1) | `crates/crossdb-page/golden/doublewrite/v1/` | `pending:JAM-1022` (DB 13 decision 10: the targets land in JAM-1022) |

The golden directories of `fastlanes-pack/1`, `fastlanes-transpose/1`, `seq-pack/1`, `runtime-trace/1` and `probe-journal/1` were moved into this layout by DB 10, with their bytes unchanged. `zigzag/1`'s golden file is new in DB 10.

**Magics and page type IDs.** Three magics so far: `CDBLOCK1`, the [holder record](CrossDB-Lock-Holder-Format) in each data directory's `crossdb.lock` (DB 17a), the first format framed by the file prefix; `CDBDATA1`, the [data files](#data-files-data-file1); and `CDBDWB01`, the [doublewrite file](#the-doublewrite-file-doublewrite1) (both DB 13). The page type IDs are in [Pages](#pages-db-13); only `ROW` (1) is readable so far. The runtime trace and the probe journal have their own magics (on their pages) and predate the file prefix.

### Epochs

| Epoch | Writable versions | Since |
| -- | -- | -- |
| 1 | every format above at version 1 | DB 10 (JAM-737) |

The benchmark harness's two test-only formats, `bench-result/1` and `bench-accepts/1`, joined epoch 1 in DB 9 (JAM-736): until CrossDB's first release, a new format joins the current epoch (approved by the user on 2026-12-09, DB 9 proof decision 24). The CrossQL conformance corpus, `crossql-corpus/1`, joined it the same way in DB 167 (JAM-894). `lock-holder/1` joined it the same way in DB 17a (JAM-953). `page-row/1`, `data-file/1` and `doublewrite/1` joined it the same way in DB 13 (JAM-740).

## Primitive format IDs

| ID | What it is | Defined in | Checked against |
| -- | -- | -- | -- |
| `crc32c/1` | 32-bit checksum (CRC-32C, Castagnoli) | [CRC32C](#crc32c1) | RFC 3720 appendix B.4 vectors; .NET `BitOperations.Crc32C` through Crossdock.Messaging (shared vector file) |
| `xxh64/1` | 64-bit hash | [xxHash64](#xxh641) | .NET `System.IO.Hashing.XxHash64` (shared vector file) |
| `xxh3-64/1` | 64-bit hash | [XXH3](#xxh3-641-and-xxh3-1281) | .NET `System.IO.Hashing.XxHash3` (shared vector file) |
| `xxh3-128/1` | 128-bit hash | [XXH3](#xxh3-641-and-xxh3-1281) | .NET `System.IO.Hashing.XxHash128` (shared vector file) |
| `siphash-c-d/1` | keyed 64- or 128-bit hash; CrossDB uses c = 1, d = 3 | [SipHash](#siphash-c-d1) | the authors' SipHash-2-4 vectors; the authors' reference code built with 1 and 3 rounds |
| `leb128/1` | unsigned variable-length integer | [LEB128](#leb1281) | .NET `BinaryWriter.Write7BitEncodedInt64` (shared vector file) |
| `zigzag/1` | signed-to-unsigned integer mapping | [Zigzag](#zigzag1) | its definition (tests) |
| `fastlanes-pack/1` | bit-packed vector of 1024 integers | [FastLanes bit-packing](#fastlanes-pack1) | the FastLanes authors' generated kernels (golden file) |
| `fastlanes-transpose/1` | tuple order of a 1024-value vector | [FastLanes transposition](#fastlanes-transpose1) | the FastLanes authors' generated kernels (golden file) |
| `seq-pack/1` | bit-packed run of any length | [Sequential bit-packing](#seq-pack1) | Parquet's worked example; golden file |

## Conventions

- "Little-endian word" means the value's least significant byte comes first.
- All arithmetic in the hash definitions is modulo 2^64 (or 2^32 where stated): additions, subtractions and multiplications wrap.
- `x <<< s` is a left rotation of `x` by `s` bits. `x >> s` and `x << s` are logical shifts.
- A **reference file** was produced by a third party's own code and committed together with the URLs and SHA-256s of its sources. A **golden file** is a committed byte sequence that every later version must reproduce or read.

## crc32c/1

CRC-32C, the checksum of iSCSI ([RFC 3720](https://www.rfc-editor.org/rfc/rfc3720), §12.1 and appendix B.4). Crossdock.Messaging computes the same function for its segment logs (`src/Modules/Crossdock.Messaging/Storage/Crc32C.cs`): it complements the register, accumulates with .NET's `System.Numerics.BitOperations.Crc32C` (which only "accumulates the CRC", per [its documentation](https://learn.microsoft.com/en-us/dotnet/api/system.numerics.bitoperations.crc32c)), and complements the result.

RFC 3720 §12.1 defines it as a process on bits: the generator polynomial is `0x11EDC6F41`, "the most significant 32 bits are complemented" before the division, and the 32-bit remainder "is complemented" to give the CRC. Expressed as the parameters most implementations use (the form `crate::crc32c` implements, and under which the RFC's appendix B.4 vectors reproduce in its tests):

| Parameter | Value |
| -- | -- |
| Width | 32 bits |
| Polynomial | `0x1EDC6F41` (the RFC's generator without its x^32 term); `0x82F63B78` in reflected form |
| Input and output | reflected (bit 0 of each byte is processed first) |
| Initial register | `0xFFFFFFFF` (the complemented first 32 bits) |
| Final XOR | `0xFFFFFFFF` (the complemented remainder) |
| Check value | CRC-32C of the ASCII bytes `123456789` is `0xE3069283` |

The value is a 32-bit integer. A containing format states how it stores it. The runtime trace and the probe journal store it as a little-endian word.

Tests: `crossdb/crates/crossdb-prims/src/crc32c.rs` checks the hardware and software paths against the RFC 3720 appendix B.4 vectors, the check value and each other. The shared vector file checks it against Crossdock.Messaging's `Crc32C` (see [Shared vector file](#shared-vector-file)).

## xxh64/1

XXH64 as specified in the xxHash specification, version 0.2.0 (29/06/23), section "XXH64 Algorithm Description": [doc/xxhash_spec.md](https://github.com/Cyan4973/xxHash/blob/dev/doc/xxhash_spec.md). Copyright Yann Collet. The specification may be copied and distributed with its notice.

- Input: a byte string of any length and a 64-bit seed. .NET's `XxHash64` takes the seed as a signed `long`; CrossDB uses the same 64 bits as an unsigned value.
- Output: a 64-bit integer. Its **canonical form** is the 8 bytes most significant first (big-endian), as the specification defines. .NET writes the same bytes: its documentation says "the value is written in the Big Endian byte order" for methods that persist the hash as bytes ([XxHash64](https://learn.microsoft.com/en-us/dotnet/api/system.io.hashing.xxhash64)).
- Crossdock.Messaging's shard routing uses `XxHash64` with seed 0 (`src/Modules/Crossdock.Messaging/Topics/HashRange.cs:122`). CrossDB produces the same value for the same key bytes.

## xxh3-64/1 and xxh3-128/1

XXH3-64 and XXH3-128 as specified in the same specification, version 0.2.0, sections "XXH3 Algorithm Overview" through "XXH3 Algorithm Description (for large inputs)". That covers small inputs (0 to 16 bytes), medium inputs (17 to 240 bytes) and large inputs (241 bytes and more).

- **Secret:** the specification's 192-byte default secret. CrossDB does not use custom secrets in version 1.
- **Seed:** a 64-bit value, 0 by default. Inputs of 240 bytes or fewer use the seed directly. Larger inputs use the secret derived from it by the specification's `deriveSecret(seed)`, which adds the seed to the even-numbered 64-bit words of the default secret and subtracts it from the odd-numbered ones. .NET's `XxHash3` and `XxHash128` take the seed as a signed `long`; CrossDB uses the same 64 bits as an unsigned value.
- **Streaming:** hashing an input in pieces gives the same value as hashing it in one call, for every split.
- **Output of xxh3-128/1:** two 64-bit halves, `low64` and `high64`. As a 128-bit integer the value is `high64 × 2^64 + low64`. This is the value .NET's `XxHash128.HashToUInt128` returns (checked in the shared vector file). The canonical form is the 16 bytes of that integer most significant first. The specification notes that xxh3-64/1 equals the low half of xxh3-128/1 for 1 to 3 bytes and for large inputs; for other lengths they differ. The two are separate formats.

## siphash-c-d/1

SipHash-c-d as defined by Aumasson and Bernstein, "SipHash: a fast short-input PRF" (INDOCRYPT 2012), §2 "Specification of SipHash" ([paper](https://www.aumasson.jp/siphash/siphash.pdf)). c is the number of compression rounds and d the number of finalization rounds. CrossDB uses **SipHash-1-3** for hash tables keyed by user data. SipHash-2-4, the paper's default, is implemented by the same code and checked against the authors' vectors.

- **Key:** 16 bytes, read as two little-endian words `k0` (bytes 0 to 7) and `k1` (bytes 8 to 15).
- **Initialization** (paper, §2): `v0 = k0 ^ 0x736f6d6570736575`, `v1 = k1 ^ 0x646f72616e646f6d`, `v2 = k0 ^ 0x6c7967656e657261`, `v3 = k1 ^ 0x7465646279746573`.
- **Compression** (paper, §2): the message is read as little-endian 64-bit words. The last word holds the remaining 0 to 7 bytes, then zero bytes, and its top byte is the message length mod 256. For each word `m`: `v3 ^= m`, then c SipRounds, then `v0 ^= m`.
- **SipRound** (paper, §2): `v0 += v1; v1 <<<= 13; v1 ^= v0; v0 <<<= 32; v2 += v3; v3 <<<= 16; v3 ^= v2; v0 += v3; v3 <<<= 21; v3 ^= v0; v2 += v1; v1 <<<= 17; v1 ^= v2; v2 <<<= 32`.
- **64-bit output** (paper, §2): `v2 ^= 0xff`, then d SipRounds. The result is `v0 ^ v1 ^ v2 ^ v3`.
- **128-bit output:** this follows the authors' reference code (`siphash.c` in [veorq/SipHash](https://github.com/veorq/SipHash), CC0 1.0); the README says this variant is not described in the paper. `v1 ^= 0xee` right after initialization, and `v2 ^= 0xee` (instead of `0xff`) before the first d SipRounds. The first output word is `v0 ^ v1 ^ v2 ^ v3`. Then `v1 ^= 0xdd`, d more SipRounds, and the second output word is `v0 ^ v1 ^ v2 ^ v3`.
- **Byte form:** a 64-bit output is one little-endian word. A 128-bit output is the first word then the second, each little-endian, as the reference code writes them.

Reference files: `crossdb/crates/crossdb-prims/testdata/siphash/` (SipHash-2-4 and SipHash-1-3, 64- and 128-bit, lengths 0 to 63 and 1000). Its README records how they were made.

## leb128/1

An unsigned 64-bit integer in 1 to 10 bytes.

- **Encoding:** while the value is above `0x7F`, write the low 7 bits with the high bit set (`value | 0x80`, truncated to a byte) and shift the value right by 7. Then write the last 7 or fewer bits with the high bit clear. These are the bytes .NET's `BinaryWriter.Write7BitEncodedInt64(long)` writes for the same 64 bits. Its documentation says the value is written "seven bits at a time, starting with the seven least-significant bits" with "the high bit of a byte" marking more bytes ([Write7BitEncodedInt](https://learn.microsoft.com/en-us/dotnet/api/system.io.binarywriter.write7bitencodedint)). Its source casts the `long` to `ulong` first ([BinaryWriter.cs](https://github.com/dotnet/runtime/blob/main/src/libraries/System.Private.CoreLib/src/System/IO/BinaryWriter.cs)), so a negative `long` takes 10 bytes.
- **Decoding** accepts exactly the canonical encodings. It rejects:
  - input that ends before a byte with the high bit clear;
  - more than 10 bytes;
  - a 10th byte above `0x01` (bits beyond 64);
  - a last byte of `0x00` in an encoding longer than one byte (a redundant zero group, so the value has a shorter encoding).

  The error names the offset of the byte that was rejected. As a result, one value has exactly one encoding: equal bytes mean equal values and the reverse.
- Examples: 0 → `00`; 127 → `7F`; 128 → `80 01`; 300 → `AC 02`; 2^64 − 1 → `FF FF FF FF FF FF FF FF FF 01`.

## zigzag/1

Maps a signed 64-bit integer to an unsigned one so that values near zero, positive or negative, become small: 0 → 0, −1 → 1, 1 → 2, −2 → 3, 2 → 4, and so on.

- Encode: `(n << 1) ^ (n >> 63)`, where `>> 63` is an arithmetic shift (it copies the sign bit), and the result is read as unsigned.
- Decode: `(u >> 1) ^ (0 − (u & 1))`, read as signed.
- Golden file (added by DB 10): `crossdb/crates/crossdb-prims/golden/zigzag/v1/zigzag.txt`, UTF-8 text with LF line endings, one line per value: `<n> <u>`, where `n` is the signed value in decimal and `u` its encoding as 16 lowercase hexadecimal digits. The values are every `n` from −64 to 64, then for k = 1 to 62 the values `2^k − 1`, `2^k`, `−2^k` and `−2^k − 1`, then `i64::MAX` and `i64::MIN`, in that order. Encoding each `n` must give `u`, and decoding each `u` must give `n`.
- A signed integer stored as a varint is `leb128/1` of `zigzag/1`. .NET's `Write7BitEncodedInt64` does **not** apply zigzag; Crossdock code that must match CrossDB's signed varints applies it first.

## fastlanes-pack/1

The 1024-bit interleaved bit-packing of FastLanes: Afroozeh and Boncz, "The FastLanes Compression Layout: Decoding >100 Billion Integers per Second with Scalar Code", PVLDB 16(9): 2132–2144, 2023 ([paper](https://www.vldb.org/pvldb/vol16/p2132-afroozeh.pdf)), §2.1 and Figure 1. CrossDB's bytes are the same as those of the authors' own generated kernels ([cwida/FastLanes](https://github.com/cwida/FastLanes), MIT); the golden file below proves it. The fused variant of the spiraldb Rust port is a different format: its README says it is not binary compatible with the original.

A **vector** is 1024 unsigned integers of width T bits, T ∈ {8, 16, 32, 64}, each fitting in W bits, 0 ≤ W ≤ T. The layout treats a 1024-bit register as `L = 1024 / T` lanes of T bits.

- Value `i` belongs to lane `i mod L` and row `i div L`. Row `r` runs from 0 to T − 1.
- Each lane holds a bit stream made of the values of its rows in order: row `r` occupies bits `r·W` to `r·W + W − 1` of the stream, least significant bit first.
- The stream of a lane is `W` words of T bits. Bit `b` of the stream is bit `b mod T` of the lane's word `b div T`.
- The packed vector is `W · L` words of T bits. Word `k` of lane `ℓ` is packed word number `k · L + ℓ`. Each word is stored as a little-endian word, so the packed vector takes `W · 128` bytes.
- W = 0 gives an empty packed vector (every value is 0). W = T stores every value unchanged.
- **Values must fit:** a value with a bit set at position W or above is rejected when packing.
- **Partial vectors:** a vector is always full. The last vector of a column with fewer than 1024 values left is filled up to 1024 with zeros before packing. The containing format stores the real number of values, and a reader rejects a vector whose padding values are not zero. This keeps every vector on the same decode path and costs at most `W · 128` bytes per column chunk.

Example (the paper's Listing 2, T = 8, W = 3): there are 128 lanes, and lane `ℓ` holds values `ℓ, ℓ+128, …, ℓ+896` in 24 bits. Packed word 0 of the lane holds rows 0 and 1 and the low 2 bits of row 2. Word 1 holds the high bit of row 2, rows 3 and 4 and the low bit of row 5. Word 2 holds the remaining 2 bits of row 5 and rows 6 and 7.

Golden file: `crossdb/crates/crossdb-prims/golden/fastlanes-pack/v1/fastlanes-pack.bin`, the authors' kernels' output for one vector per (T, W) pair, 236 vectors. The layout of the file and how it was made are in `crossdb/crates/crossdb-prims/testdata/fastlanes/README.md` and `driver.cpp`.

## fastlanes-transpose/1

The **Unified Transposed Layout** of FastLanes (paper, §2.3 and §2.4, Figures 4 and 6) is a reordering of the 1024 values of a vector. Encodings with dependencies between neighbouring values (DELTA, RLE) apply it so that each SIMD lane works on its own run of values. It is a separate primitive from `fastlanes-pack/1`: an encoding that wants transposed and packed data transposes first, then packs.

- `ORDER = [0, 4, 2, 6, 1, 5, 3, 7]`, the paper's "04261537" order of eight 8×16 tiles. It is its own inverse.
- Position `k` of the transposed vector (0 ≤ k < 1024) holds value `perm(k)` of the original vector, where `perm(k) = (k mod 16) · 64 + ORDER[(k div 16) mod 8] · 8 + k div 128`.
- The order is the same for every value width T. That is the "unified" property the paper describes; the golden file checks it for all four widths.
- Untransposing is the inverse permutation: original value `perm(k)` is transposed value `k`.

Golden file: `crossdb/crates/crossdb-prims/golden/fastlanes-transpose/v1/fastlanes-transpose.txt`, the permutation computed by the authors' `transpose_i` kernels for T = 8, 16, 32 and 64.

## seq-pack/1

Values packed one after another in a byte stream, the bit order of the bit-packed runs of Parquet's RLE/bit-packing hybrid encoding ([Parquet encodings](https://parquet.apache.org/docs/file-format/data-pages/encodings/)). The spec says the values are packed "from the least significant bit of each byte to the most significant bit". It is not the order of Parquet's deprecated `BIT_PACKED` encoding, which packs from the most significant bit.

- `n` unsigned values of width W bits, 0 ≤ W ≤ 64, any `n`.
- Value `j` occupies stream bits `j·W` to `j·W + W − 1`, least significant bit first. Stream bit `b` is bit `b mod 8` of byte `b div 8`.
- The run takes `⌈n·W / 8⌉` bytes. The unused high bits of the last byte are zero, and a reader rejects a run where they are not.
- Values must fit in W bits, as for `fastlanes-pack/1`.
- Example (Parquet's own): the values 0 to 7 at W = 3 are the bytes `0x88 0xC6 0xFA`.

Golden file: `crossdb/crates/crossdb-prims/golden/seq-pack/v1/seq-pack.bin`, written by CrossDB's own code from this definition (the format is CrossDB's; the Parquet example is the external check). The file holds one run of 1000 values for each W from 0 to 64. Value `j` of run W is output `j` of SplitMix64 seeded with `W`, masked to W bits. The runs follow one another with no separators.

## Shared vector file

`crossdb/vectors/hashes-v1.txt` is generated by a .NET test from .NET's own implementations (`System.IO.Hashing.XxHash64`, `XxHash3`, `XxHash128`, Crossdock.Messaging's `Crc32C`, `BinaryWriter.Write7BitEncodedInt64`). The test writes it only when the environment variable `CROSSDOCK_WRITE_VECTORS` is set and the file does not exist yet; it never overwrites. In every normal run, both the .NET tests and the Rust tests read the file and must reproduce every line.

Format: UTF-8 text with LF line endings.

- Lines starting with `#` are comments, and so are empty lines.
- Every other line is `<algorithm> <seed> <input> <output>`, separated by single spaces.
  - `algorithm` is one of `crc32c`, `xxh64`, `xxh3-64`, `xxh3-128`, `leb128`.
  - `seed` is a 16-digit lowercase hexadecimal 64-bit value (always 0 for `crc32c` and `leb128`).
  - `input` names the bytes hashed: `sm:N` is the first N bytes of the little-endian byte stream of SplitMix64 seeded with N (output k gives bytes 8k to 8k+7). For `leb128` the input is the value as 16 lowercase hexadecimal digits.
  - `output` is lowercase hexadecimal: the integer value with leading zeros (8 digits for `crc32c`, 16 for `xxh64` and `xxh3-64`, 32 for `xxh3-128`, which is `high64` then `low64`), or for `leb128` the encoded bytes.
- Inputs cover every length from 0 to 256 bytes and the lengths 511, 512, 513, 1023, 1024, 1025, 2047, 2048, 2049, 4096 and 10000. That exercises every branch of XXH3 (0, 1–3, 4–8, 9–16, 17–128, 129–240 bytes, one block and several blocks of 1024 bytes) and of XXH64 (under and over 32 bytes). The hashes use the seeds 0, 1, `0x9e3779b97f4a7c15` and `0xffffffffffffffff` (−1 as a .NET `long`); `crc32c` has no seed.
- `leb128` lines cover 0, every `2^(7k) − 1` and `2^(7k)` for k = 1 to 9, `2^63 − 1`, `2^63`, `2^64 − 1`, and the 64-bit patterns of the .NET `long` values −2 and `long.MinValue + 1` (the patterns of −1 and `long.MinValue` are `2^64 − 1` and `2^63`, already listed).

## Pages (DB 13)

DB 13 (JAM-740) defines the page every table and index is stored in, the files the pages live in, and the doublewrite file that repairs a torn page. Three format versions, each in `crossdb/formats.txt` and owned by `crossdb-page`:

| Format | What it is |
| -- | -- |
| `page-row/1` | the [common page header](#common-page-header) followed by the [`ROW` page body](#row-pages-page-row1) |
| `data-file/1` | a [data file](#data-files-data-file1): `crossdb.data.<n>`, holding the pages of one size class |
| `doublewrite/1` | the [doublewrite file](#the-doublewrite-file-doublewrite1): `crossdb.dwb`, one per data directory |

All three join write epoch 1. All integers are little-endian and every field is naturally aligned ([Byte conventions](#byte-conventions)).

### Size classes and page IDs

- A page is `2^n` bytes. Its **size class** is `n`. Version 1 accepts `n` from 12 to 31: 4 KiB to 2 GiB. The cap is 2 GiB because the [page prefix](#page-prefix) stores `page_len` as a `u32`.
- The MVP creates pages of 64 KiB (`n = 16`) and larger. Smaller classes are valid in the format, so a later benchmark (JAM-1022) can use them for B+tree leaves without a new version.
- A **page ID** is a `u64`. Its top 5 bits are `n − 12` and its low 59 bits are the page's **index** in its class. A page's size and location follow from its ID alone: page `i` of class `n` is in `crossdb.data.<n>` at byte offset `4096 + i × 2^n`.

### Common page header

The first 72 bytes of every page, whatever its type. Bytes 0 to 16 are DB 10's [page prefix](#page-prefix).

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | checksum | [`xxh3-64/1`](#xxh3-641-and-xxh3-1281), seed 0, of bytes `8..page_len`, stored as a `u64` |
| 8..10 | page type ID | `u16`, from the table below |
| 10..12 | page version | `u16`, `1` |
| 12..16 | page_len | `u32`, `2^n` |
| 16..24 | page LSN | `u64`: the log position of the last change to the page; 0 until the WAL (DB 16) sets it |
| 24..32 | page ID | `u64`: the ID of the place this page was written for |
| 32 | size class | `u8`, `n`, from 12 to 31 |
| 33 | flags | `u8`; version 1 defines none, so it is zero |
| 34..40 | reserved | zero |
| 40..52 | nonce | 12 bytes, zero: reserved for encryption at rest |
| 52..68 | tag | 16 bytes, zero: reserved for encryption at rest |
| 68..72 | reserved | zero |
| 72..page_len | | the page type's body |

Why `xxh3-64/1` rather than the default `crc32c/1`: pages run up to 2 GiB, where a 64-bit checksum's lower odds of missing a random corruption (about 2^−64 against 2^−32) are wanted ([Checksums](#checksums); the user, DB 13 decision 3).

The nonce and tag are sized for AES-GCM: a 96-bit IV and a tag of up to 128 bits ([NIST SP 800-38D](https://csrc.nist.gov/pubs/sp/800/38/d/final)). Until encryption arrives, they are zero and checked to be zero.

**Page type IDs.** 0 is invalid. Only `ROW` exists in version 1; the others are reserved, so their numbers never change.

| ID | Page type | Status |
| -- | -- | -- |
| 1 | `ROW`: slotted rows | `page-row/1`, DB 13 |
| 2 | `PAX` | reserved |
| 3 | `COLUMN` | reserved |
| 4 | `TILE` | reserved |
| 5 | `DOC` | reserved |
| 6 | `LOG` | reserved |

### ROW pages (`page-row/1`)

A slotted page. The **slot array** grows up from byte 88; the **tuples** grow down from the page's end. A row is named by its page ID and slot number, and it can move inside the page without its name changing.

| Bytes | Field | Value |
| -- | -- | -- |
| 72..76 | slot count | `u32`, `s`: the number of slots, live and dead |
| 76..80 | tuple start | `u32`, `t`: the lowest byte used by a tuple; `page_len` when there are none |
| 80..88 | reserved | zero |
| 88..88 + 8s | slots | `s` slots of 8 bytes each |
| 88 + 8s..t | free space | zero |
| t..page_len | tuples | each one 8-byte aligned; gaps between them are zero |

A **slot** is two `u32`s:

| Bytes | Field | Value |
| -- | -- | -- |
| 0..4 | offset | the tuple's first byte, a multiple of 8, at least `t` |
| 4..8 | length | the tuple's length in bytes, at least 8; its top bit set marks a **dead** slot |

A dead slot is written as offset 0 and length `0x8000_0000` exactly, and can be reused by a later insert. Its slot number is not reused until then.

A **tuple** is an 8-byte header followed by its body:

| Bytes | Field | Value |
| -- | -- | -- |
| 0..2 | flags | `u16`. Bit 0: **has older versions** (MVCC, DB 28). Bits 1 to 15 are zero |
| 2 | record version | `u8`, `1`: the body is opaque bytes |
| 3 | reserved | zero |
| 4..8 | body length | `u32`: the slot's length minus 8 |
| 8.. | body | `body length` bytes |

Record version 1 leaves the body's encoding to the caller. A later record version defines column values, together with the type system (Lane 3). The single MVCC bit follows the user's DB 13 decision 6: the requirements came from Lane 4, and DB 28's version-chain pointer and timestamps live in memory, so a pointer that survives a restart would come in page version 2.

### Data files (`data-file/1`)

`crossdb.data.<n>` holds the pages of size class `n`, where `<n>` is written in decimal (`crossdb.data.16` for 64 KiB pages).

| Bytes | Field | Value |
| -- | -- | -- |
| 0..32 | file prefix | magic `CDBDATA1`, checksum `crc32c/1`, file version 1, header length 40 ([File prefix](#file-prefix)) |
| 32 | size class | `u8`, `n`, the same as in the file's name |
| 33..40 | reserved | zero |
| 40..4096 | padding | zero |
| 4096 + i × 2^n.. | page `i` | `2^n` bytes |

The header is padded to 4 KiB so that every page starts on a 4 KiB boundary, which direct I/O needs. A region of the file that was never written reads as zeros, and an all-zero page is a page that was never written, not a corrupt one.

### The doublewrite file (`doublewrite/1`)

`crossdb.dwb` in the data directory's root holds the most recent page images, so a page torn by a crash during its in-place write can be restored.

**The write order.** To write a set of pages:

1. Append one **batch** holding their images to the ring, and flush `crossdb.dwb`.
2. Write each page in place in its data file, and flush the data files.

Only after step 2 is the batch no longer needed. A crash during step 1 leaves the in-place pages untouched. A crash during step 2 leaves every page either intact, old or new, or torn, and a torn page has an intact copy in the batch.

**Header.**

| Bytes | Field | Value |
| -- | -- | -- |
| 0..32 | file prefix | magic `CDBDWB01`, checksum `crc32c/1`, file version 1, header length 48 |
| 32..40 | ring size | `u64`: the ring's length in bytes, a multiple of 4096; 64 MiB when the file is created |
| 40..48 | reserved | zero |
| 48..4096 | padding | zero |
| 4096..4096 + ring size | ring | batches |

**Batches.** Every batch starts at a multiple of 4096 within the ring. The next batch starts where the last one ended, unless it does not fit before the ring's end; then it starts at the ring's start. A batch that is larger than the whole ring first grows the ring: a new, empty file with the larger ring size replaces `crossdb.dwb` (see [Creating files](#creating-files)) before the batch is written. Nothing in the old ring is lost that recovery needs: one write at a time runs, from its batch to its last flush, so every earlier batch's pages are already flushed in place. For the same reason, a batch that wraps to the ring's start only overwrites batches whose pages are flushed.

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | checksum | `xxh3-64/1`, seed 0, of the batch's bytes `8..batch length` |
| 8..16 | sequence | `u64`, from 1; each batch's is one more than the previous batch's |
| 16..24 | batch length | `u64`: the whole batch, a multiple of 4096 |
| 24..28 | page count | `u32`, `c`, at least 1 |
| 28..32 | reserved | zero |
| 32..32 + 8c | page IDs | `c` page IDs, in the order of the images |
| .. | padding | zero, to a multiple of 4096 |
| .. | images | the `c` pages, one after another, each exactly as it is written in place |

**Recovery.** On open, before any page is read:

1. Scan the ring from its start, in steps of 4096 bytes. At each position, a batch is accepted if its length fits in the ring and its checksum matches; the scan then continues after it.
2. For each page ID, keep the image from the accepted batch with the highest sequence number. Ignore an image that fails its own page checks.
3. For each kept image, read the page in place. If the in-place page fails its checks (checksum, page ID, page prefix), write the image in place and flush. Each repair emits `page.torn_repaired`.

An in-place page that passes its checks is never replaced, whether it is the old or the new version: the WAL (DB 16) decides which changes it still needs.

### Creating files

A data file or the doublewrite file is never created in place, so a crash never leaves a file with a torn header. Its header (and, for the doublewrite file, its full length) is written to `<name>.new`, flushed, then renamed over `<name>`, and the directory is flushed: PostgreSQL's `durable_rename` pattern (`src/backend/storage/file/fd.c`). A `<name>.new` left by a crash is ignored and replaced by the next creation. An existing `<name>` whose header fails its checks is corruption, and the directory does not open.

### Reading a page

Every page read checks, in this order, and rejects the page with its page ID, the byte offset and the field:

- the page prefix: the page type ID is known, the page version is 1, `page_len` is `2^n` for the size class requested;
- the checksum;
- the page ID equals the ID the page was read for: a page written to the wrong place still has a valid checksum, and only this check catches it;
- the size class matches the page ID's top 5 bits plus 12;
- reserved bytes, the flags, the nonce and the tag are zero;
- for `ROW`: `88 + 8s ≤ t ≤ page_len`; every live slot lies within `t..page_len`, is 8-byte aligned and at least 8 bytes long, and no two live tuples overlap; every dead slot is exactly offset 0 and length `0x8000_0000`; each tuple's record version is 1, its reserved bits are zero and its body length is its slot's length minus 8; the free space and the gaps between tuples are zero.

A checksum failure emits `page.checksum_failed` with the page ID and both checksums, through DB 11's telemetry. The page decoders never panic: every input is a page or an error. Their fuzz targets, `page-row` and `doublewrite`, are machinery, in JAM-1022 (rule 22).

### Golden files

Under `crossdb/crates/crossdb-page/golden/`:

| Directory | Files |
| -- | -- |
| `page-row/v1/` | an empty 64 KiB `ROW` page; a 64 KiB page with live tuples, a dead slot and an MVCC-flagged tuple; a 4 KiB page; a 1 MiB page with a page LSN set |
| `data-file/v1/` | a class-16 data file holding two pages |
| `doublewrite/v1/` | a doublewrite file whose ring holds two batches, the second one wrapped to the ring's start |

`crossdb-golden` decodes each one and compares it with the examples in `crossdb-page`, and the writer's tests check it still writes the same bytes.
