# CrossDB Storage Format

_Last updated: 2026-12-12, during JAM-768 (DB 41)._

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
- **Finalize** is an explicit, logged operator command (planned, DB 17b, JAM-1036). It raises a file's write epoch to `E_bin` (and is written to the WAL once DB 16 exists). After it, an older binary refuses the file cleanly, with an error that names the file's epoch and its own.
- A binary opens a file whose epoch is older than `E_bin − 1` read-only, until it is finalized. It refuses any file whose epoch is newer than `E_bin`.
- **Upgrade-on-write:** after finalize, every unit written is written in the new epoch's versions. Units that aren't written keep their old version and are read by that version's decoder.
- **Background rewriter** (planned, DB 17b, JAM-1036, after the MVP ships; split from DB 17 by the user on 2026-12-11, DB 17 decision 2): right after finalize, a throttled background task rewrites every unit still in an older version. An I/O budget protects foreground latency; it is a fixed default until the resource governor (DB 48) sets it. Every run is written to the decision log (rule 16) and can be paused or stopped. Rule 16 asks that automatic physical changes can be undone. For an upgrade, undo means pausing or stopping a run. The rewritten units are not converted back, because after finalize no older binary may read the file anyway.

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
- a format whose registered and skipped versions do not run from 1 without gaps, or a version that is both registered and skipped;
- a golden directory with no `DIGESTS`, a `DIGESTS` line that doesn't match its file, or a file the `DIGESTS` file doesn't list;
- a golden directory, `golden/<id>/v<N>/` anywhere in the workspace, that no registry line names;
- when run with `--base <commit>`: any change to or deletion of a committed golden file since that commit (a move that keeps the bytes is allowed);
- when run with `--base <commit>`: a change to a registered format's source files without a change to its wiki page and golden directory, unless a commit since the base carries the trailer `Format-unchanged: <id>/<version> <reason>` for that format, for example a speed-up that leaves the bytes the same.

The pull request template (`.github/pull_request_template.md`) carries the same checklist for review.

## Format registry

The registry's source is `crossdb/formats.txt`, one format version per line, and `crossdb-policy` checks it. Each line has seven fields: the format ID, the version, the owning crate, the wiki page (with an optional anchor), the golden directory, the source files that define its bytes, and the format's **fuzz target** in crossdb-fuzz's registry. The fuzz target is required for every format, with no opt-out (rule 13; approved by the user on 2026-12-08 in DB 6). DB 6 (JAM-733) added the check that each named target exists: `crossdb-policy formats` looks for the target's module file (`probe-journal` is `probe_journal.rs`) and its `TARGET` in `ALL` in the folder `[workspace.metadata.policy] fuzz-targets` names (default `testing/crossdb-fuzz/src/targets`).

The fuzz-target field may instead be `pending:JAM-<digits>`, naming the Linear machinery ticket that will add the target (decision AL in DB 6, approved by the user on 2026-12-09). The per-PR `crossdb-policy formats` accepts a pending target and prints each pending format with its ticket (`PENDING <id>/<version> fuzz target: JAM-N`; with `--github`, also a warning annotation on the run). It still fails on a named target whose file or `ALL` entry is missing. `crossdb-policy formats --release` fails while any format is pending: it runs every night in `crossdb-fuzz-nightly.yml` and before the MVP is declared done. Anything after `pending:` other than `JAM-` and digits is a syntax error. This table shows the same lines.

A version number that will never exist is declared on a **skip line** instead (user-approved 2026-12-09, JAM-727): `<id> <version> skipped <reason>`, where the reason is one or more words saying why. A format's registered and skipped versions together must run from 1 without gaps, so a number can only be left out on purpose. A skipped version has no golden directory. The only skip line today is `service-descriptor 2` in `arch/formats.txt`: a frozen format 1 golden file pins `format: 2` as unsupported, so the descriptor's `run:` format is 3 (wiki ARCH-Service-Descriptor-Format).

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
| `row-record/1` | crossdb-types | [row-record/1](#row-record1) | `crates/crossdb-types/golden/row-record/v1/` | `pending:JAM-1013` |
| `row-key/1` | crossdb-types | [row-key/1](#row-key1) | `crates/crossdb-types/golden/row-key/v1/` | `pending:JAM-1013` |
| `row-key/2` | crossdb-types | [row-key/2](#row-key2) | `crates/crossdb-types/golden/row-key/v2/` | `pending:JAM-1053` |
| `quarantine-log/1` | crossdb-diag-store | [CrossDB Quarantine Log Format](CrossDB-Quarantine-Log-Format) | `crates/crossdb-diag-store/golden/quarantine-log/v1/` | `pending:JAM-1008` |
| `otlp-file/1` | crossdb-diag-store | [CrossDB OTLP File Format](CrossDB-OTLP-File-Format) | `crates/crossdb-diag-store/golden/otlp-file/v1/` | `pending:JAM-1008` |
| `page-row/1` | crossdb-page | [ROW pages](#row-pages-page-row1) | `crates/crossdb-page/golden/page-row/v1/` | `pending:JAM-1022` (DB 13 decision 10: the targets land in JAM-1022) |
| `page-btree/1` | crossdb-page | [BTREE pages](#btree-pages-page-btree1) | `crates/crossdb-page/golden/page-btree/v1/` | `pending:JAM-1053` (DB 18 decision 2: the machinery lands in DB 18a) |
| `page-alloc/1` | crossdb-page | [ALLOC pages](#alloc-pages-page-alloc1) | `crates/crossdb-page/golden/page-alloc/v1/` | `pending:JAM-1053` (DB 18 decision 2: the machinery lands in DB 18a) |
| `page-locator/1` | crossdb-page | [LOCATOR pages](#locator-pages-page-locator1) | `crates/crossdb-page/golden/page-locator/v1/` | `pending:JAM-1053` (DB 18 decision 2: the machinery lands in DB 18a) |
| `page-anchor/1` | crossdb-page | [ANCHOR pages](#anchor-pages-page-anchor1) | `crates/crossdb-page/golden/page-anchor/v1/` | `pending:JAM-1053` (DB 18 decision 2: the machinery lands in DB 18a) |
| `page-doc/1` | crossdb-page | [DOC pages](#doc-pages-page-doc1) | `crates/crossdb-page/golden/page-doc/v1/` | `pending:JAM-1053` (DB 18 decision 2: the machinery lands in DB 18a) |
| `data-file/1` | crossdb-page | [Data files](#data-files-data-file1) | `crates/crossdb-page/golden/data-file/v1/` | `pending:JAM-1022` (DB 13 decision 10: the targets land in JAM-1022) |
| `doublewrite/1` | crossdb-page | [The doublewrite file](#the-doublewrite-file-doublewrite1) | `crates/crossdb-page/golden/doublewrite/v1/` | `pending:JAM-1022` (DB 13 decision 10: the targets land in JAM-1022) |
| `uca-sortkey/1` | crossdb-unicode | [CrossDB Sort Key Format](CrossDB-Sort-Key-Format) | `crates/crossdb-unicode/golden/uca-sortkey/v1/` | `pending:JAM-948` |
| `wal-segment/1` | crossdb-wal | [Write-ahead log](#write-ahead-log-db-16) | `crates/crossdb-wal/golden/wal-segment/v1/` | `pending:JAM-1034` (DB 16 decision 1: the targets land in JAM-1034) |
| `wal-control/1` | crossdb-wal | [The control file](#the-control-file-wal-control1) | `crates/crossdb-wal/golden/wal-control/v1/` | `pending:JAM-1034` (DB 16 decision 1: the targets land in JAM-1034) |
| `wal-segment/2` | crossdb-wal | [Checkpoint records](#checkpoint-records-db-17) | `crates/crossdb-wal/golden/wal-segment/v2/` | `pending:JAM-1035` (DB 17: the targets land in JAM-1035) |
| `wal-segment/3` | crossdb-wal | [BTREE operations](#btree-operations-db-18) | `crates/crossdb-wal/golden/wal-segment/v3/` | `pending:JAM-1053` (DB 18 decision 2: the machinery lands in DB 18a) |
| `wal-control/2` | crossdb-wal | [The control file](#the-control-file-wal-control2) | `crates/crossdb-wal/golden/wal-control/v2/` | `pending:JAM-1035` (DB 17: the targets land in JAM-1035) |
| `spill/1` | crossdb-buffer | [Spill file](#spill-file-spill1) | `crates/crossdb-buffer/golden/spill/v1/` | `pending:JAM-1043` (DB 14 decision 18: the target lands in DB 14a, JAM-1043) |
| `crossdb-ir-text/1` | crossdb-ir | [CrossDB IR Text Format](CrossDB-IR-Text-Format) | `crates/crossdb-ir/golden/crossdb-ir-text/v1/` | `pending:JAM-1039` (DB 37 decision 24: the target lands in JAM-1039) |
| `crossdb-ir-text/2` | crossdb-ir | [CrossDB IR Text Format](CrossDB-IR-Text-Format) | `crates/crossdb-ir/golden/crossdb-ir-text/v2/` | `pending:JAM-1039` (the same target as version 1) |
| `version-record/1` | crossdb-mvcc | [Version records](#version-records-db-28) | `crates/crossdb-mvcc/golden/version-record/v1/` | `pending:JAM-1054` (DB 28: the target lands in DB 28m, JAM-1054) |
| `lz4-block/1` | crossdb-compress | [LZ4 blocks](#lz4-blocks-lz4-block1) | `crates/crossdb-compress/golden/lz4-block/v1/` | `pending:JAM-1053` (DB 18 decision 2: the machinery lands in DB 18a) |
| `version-record/2` | crossdb-mvcc | [Version record (`version-record/2`)](#version-record-version-record2) | `crates/crossdb-mvcc/golden/version-record/v2/` | `pending:JAM-1053` (DB 18 decision 2: the machinery lands in DB 18a) |
| `crossdb-plan/1` | crossdb-opt | [CrossDB Plan Format](CrossDB-Plan-Format) | `crates/crossdb-opt/golden/crossdb-plan/v1/` | `pending:JAM-1058` (DB 46: the target lands in DB 46c, JAM-1058) |
| `crossdb-plan/2` | crossdb-opt | [CrossDB Plan Format, "Version 2"](CrossDB-Plan-Format#version-2) | `crates/crossdb-opt/golden/crossdb-plan/v2/` | `pending:JAM-1058` (the same target as version 1) |
| `crossql-corpus/2` | crossdb-crossql-corpus | [CrossDB CrossQL Corpus Format, "Version 2"](CrossDB-CrossQL-Corpus-Format#version-2) | `testing/crossdb-crossql-corpus/golden/crossql-corpus/v2/` | `pending:JAM-1011` (DB 27: the target lands in DB 27m, JAM-1011) |
| `c-abi/1` | crossdb-ffi | [CrossDB C ABI](CrossDB-C-ABI#golden-files-and-the-format-gate) | `crates/crossdb-ffi/golden/c-abi/v1/` | `pending:JAM-1011` (DB 27: the target lands in DB 27m, JAM-1011) |
| `doc-binary/1` | crossdb-types | [doc-binary/1](#doc-binary1) | `crates/crossdb-types/golden/doc-binary/v1/` | `pending:JAM-1053` (DB 18 decision 2: the machinery lands in DB 18a) |
| `row-record/2` | crossdb-types | [row-record/2](#row-record2) | `crates/crossdb-types/golden/row-record/v2/` | `pending:JAM-1053` (DB 18 decision 2: the machinery lands in DB 18a) |
| `exec-spill/1` | crossdb-exec | [Executor spill file](#executor-spill-file-exec-spill1) | `crates/crossdb-exec/golden/exec-spill/v1/` | `pending:JAM-1069` (DB 41: the target lands in DB 41a, JAM-1069) |

The golden directories of `fastlanes-pack/1`, `fastlanes-transpose/1`, `seq-pack/1`, `runtime-trace/1` and `probe-journal/1` were moved into this layout by DB 10, with their bytes unchanged. `zigzag/1`'s golden file is new in DB 10.

**Magics and page type IDs.** Nine file-prefix magics so far: `CDBLOCK1`, the [holder record](CrossDB-Lock-Holder-Format) in each data directory's `crossdb.lock` (DB 17a), the first format framed by the file prefix; `CDBQUAR_` (`quarantine-log/1`) and `CDBOTLP_` (`otlp-file/1`) (both DB 11); `CDBDATA1`, the [data files](#data-files-data-file1), and `CDBDWB01`, the [doublewrite file](#the-doublewrite-file-doublewrite1) (both DB 13); `CDBWAL01`, the [WAL segments](#segment-files), and `CDBWCTL1`, the [WAL control file](#the-control-file-wal-control1) (both DB 16; their version 2, from DB 17, keeps the magics and raises the file version); `CDBSPIL1`, the [spill files](#spill-file-spill1) (DB 14); and `CDBXSPL1`, the [executor spill files](#executor-spill-file-exec-spill1) (DB 41). The page type IDs are in [Pages](#pages-db-13); only `ROW` (1) is readable so far. The runtime trace and the probe journal have their own magics (on their pages) and predate the file prefix.

### Epochs

| Epoch | Writable versions | Since |
| -- | -- | -- |
| 1 | every format above at version 1, except `wal-segment` at version 3, and `wal-control`, `version-record`, `crossql-corpus`, `row-record`, `crossdb-ir-text` and `crossdb-plan` at version 2 | DB 10 (JAM-737); the WAL versions from DB 17 (JAM-744) and DB 18 (JAM-745); `version-record/2` and `row-record/2` from DB 18; `crossql-corpus/2` from DB 27 (JAM-754); the IR text version from DB 41 (JAM-768, decision 55); the plan version from DB 42 (JAM-769, decision 16) |

The benchmark harness's two test-only formats, `bench-result/1` and `bench-accepts/1`, joined epoch 1 in DB 9 (JAM-736): until CrossDB's first release, a new format joins the current epoch (approved by the user on 2026-12-09, DB 9 proof decision 24). The CrossQL conformance corpus, `crossql-corpus/1`, joined it the same way in DB 167 (JAM-894). `lock-holder/1` joined it the same way in DB 17a (JAM-953), and `row-record/1` and `row-key/1` in DB 23 (JAM-750). DB 11's `quarantine-log/1` and `otlp-file/1` (JAM-738) joined it the same way. `page-row/1`, `data-file/1` and `doublewrite/1` joined it the same way in DB 13 (JAM-740). DB 11's fuzz targets are pending (`pending:JAM-1008`, DB 6 decision AL): the per-PR gate lists them, and `crossdb-policy formats --release` fails until the targets exist. DB 24's `uca-sortkey/1` (JAM-751) joined it the same way; its fuzz target is pending on JAM-948, the nightly Unicode fuzzing ticket. `wal-segment/1` and `wal-control/1` joined it the same way in DB 16 (JAM-743); their fuzz targets are pending on JAM-1034. DB 17 (JAM-744) added `wal-segment/2` and `wal-control/2`, and epoch 1 now writes them instead of version 1 (DB 17 decision 19, approved by the user on 2026-12-11): before CrossDB's first release no binary of epoch 1 has shipped, so no older binary must still read what epoch 1 writes. Version 1 files are still read (backward compatibility); their fuzz targets are pending on JAM-1035. DB 14's `spill/1` (JAM-741) joined it the same way; its fuzz target is pending on JAM-1043. DB 37's test-only `crossdb-ir-text/1` (JAM-764) joined it the same way; its fuzz target is pending on JAM-1039. DB 28's `version-record/1` (JAM-755) joined it the same way; its fuzz target is pending on JAM-1054. DB 46's test-only `crossdb-plan/1` (JAM-773), the rows `EXPLAIN` returns, joined it the same way; its fuzz target is pending on JAM-1058. DB 27 (JAM-754) added `crossql-corpus/2`, the C ABI conformance cases, and epoch 1 now writes it instead of version 1, for the same reason as the WAL (DB 27 decision 47, approved by the user on 2026-12-12); version 1's directory keeps its version 1 files, which are still read. DB 27's `c-abi/1`, the C ABI's declaration snapshots, joined epoch 1 the same way. Both fuzz targets are pending on JAM-1011. DB 41's `exec-spill/1` (JAM-768), the executor's spill files, joined it the same way; its fuzz target is pending on JAM-1069. DB 42 (JAM-769) added `crossdb-plan/2`, with the merge join, the sorted aggregation and the index scan, and epoch 1 now writes it instead of version 1, for the same reason as the WAL (DB 42 decision 16); version 1's files are still read, and its fuzz target is pending on JAM-1058 like version 1's. DB 18's `page-btree/1`, `page-alloc/1`, `page-locator/1`, `page-anchor/1` and `page-doc/1` (JAM-745) joined it the same way; their fuzz targets are pending on JAM-1053. DB 18 also added `wal-segment/3`, and epoch 1 now writes it instead of version 2, for the same reason as DB 17's change (it follows from DB 18 decision 66 and DB 17 decision 19's precedent); its fuzz target is pending on JAM-1053. DB 18 also added `version-record/2` (DB 18 decision 95), and epoch 1 now writes it instead of version 1, for the same reason; every version 1 record is a valid version 2 record. Its fuzz target is pending on JAM-1053. DB 18's `lz4-block/1` (decisions 130 to 133), the codec of compressed leaves, joined epoch 1 the same way; its fuzz target is pending on JAM-1053. DB 18's `doc-binary/1` (decision 190) joined it the same way. DB 18 also added `row-record/2` (decisions 188 and 191), and epoch 1 now writes it instead of version 1, for the same reason as DB 17's change; version 1 records are still read. Both fuzz targets are pending on JAM-1053. DB 18 also added `row-key/2` (decision 209), and epoch 1 now writes it instead of version 1, for the same reason; version 1 keys are still read. Its fuzz target is pending on JAM-1053. DB 18 also added `crossdb-plan/3`, the `seeks` column (decision 282), and epoch 1 now writes it instead of version 2, for the same reason; version 1 and 2 files are still read, and its fuzz target is pending on JAM-1058 like theirs.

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

## Values and types (DB 23)

DB 23 (JAM-750) defines CrossDB's type system in `crates/crossdb-types` and the two formats that store its values: [`row-record/1`](#row-record1), a row as it is stored, and [`row-key/1`](#row-key1), an index key whose bytes compare in the values' order. The type names, aliases and meanings are on [CrossDB CrossQL Reference, "Types and conversions"](CrossDB-CrossQL-Reference#types-and-conversions). This section gives each type's code, its value range and its encodings. The decisions were approved by the user on 2026-12-09 and are recorded on JAM-750.

### Type codes

Every type has a one-byte **type code**. A **type descriptor** is the type code followed by the type's parameters. It is used inside [`ANY`](#any-and-record) values and keys, inside `RECORD` values and in the catalog (DB 22).

| Code | Type | Parameters in the descriptor | Record width | Key-able |
| -- | -- | -- | --: | -- |
| `0x01` | `BOOLEAN` | none | 1 | yes |
| `0x02` to `0x07` | `INT8`, `INT16`, `INT32`, `INT64`, `INT128`, `INT256` | none | 1, 2, 4, 8, 16, 32 | yes |
| `0x08` to `0x0D` | `UINT8`, `UINT16`, `UINT32`, `UINT64`, `UINT128`, `UINT256` | none | 1, 2, 4, 8, 16, 32 | yes |
| `0x0E` | `DECIMAL(p, s)` | `u8` p (1 to 38), `u8` s (0 to p) | 16 | yes |
| `0x0F` to `0x13` | `FLOAT16`, `FLOAT32`, `FLOAT64`, `FLOAT128`, `FLOAT256` | none | 2, 4, 8, 16, 32 | yes |
| `0x14` | `TEXT` | none | variable | yes |
| `0x15` | `BINARY` | none | variable | yes |
| `0x16` | `DATE` | none | 4 | yes |
| `0x17` | `TIME` | none | 8 | yes |
| `0x18` | `TIME WITH TIME ZONE` | none | 16 | yes |
| `0x19` | `TIMESTAMP` | none | 8 | yes |
| `0x1A` | `TIMESTAMP WITH TIME ZONE` | none | 16 | yes |
| `0x1B` | `INTERVAL YEAR TO MONTH` | none | 4 | yes |
| `0x1C` | `INTERVAL DAY TO SECOND` | none | 8 | yes |
| `0x1D` | `UUID` | none | 16 | yes |
| `0x1E` | `JSON` | none | variable | no |
| `0x1F` | `DOCUMENT` | none | variable | no |
| `0x20` | `HIERARCHY` | none | variable | yes |
| `0x21` | `NODE` | none | variable | yes |
| `0x22` | `EDGE` | none | variable | yes |
| `0x23` | `PATH` | none | variable | yes |
| `0x24` | `ARRAY` (and `LIST`) | the element's descriptor | variable | if the element is |
| `0x25` | `MULTISET` | the element's descriptor | variable | if the element is |
| `0x26` | `ROW` | `leb128/1` field count, then per field: `leb128/1` name length, the name's UTF-8 bytes, the field's descriptor | variable | if every field is |
| `0x27` | `RECORD` | none | variable | yes, if every value is |
| `0x28` | `ANY` | none | variable | yes, if the value is |

Code `0x00` and codes `0x29` to `0xFF` are reserved; a decoder rejects them. A descriptor is self-delimiting. Two types are the same type exactly when their descriptors are equal bytes.

Length limits (`VARCHAR(n)`, `BINARY(n)`), fractional-second precision (`TIME(p)`, `TIMESTAMP(p)`) and an array's maximum cardinality (`ARRAY[n]`) are column constraints, checked on assignment. They are not part of the descriptor and do not change the encoding.

**Rule 5.** `ARRAY`, `MULTISET`, `LIST`, `ROW`, `RECORD`, `ANY`, `PATH` and `DOCUMENT` are value types: they appear in results, parameters, expressions and documents, never as a table column. The one exception is a `DOCUMENT` column that keeps a payload verbatim as received, with a written reason, like a nullable column (CLAUDE.md rule 5). `JSON` is a column type only under the same exception.

### Values

All times are on the proleptic Gregorian calendar, in **ticks** of 100 nanoseconds, the unit of .NET's `DateTime.Ticks` and `TimeSpan.Ticks` ([DateTime.Ticks](https://learn.microsoft.com/en-us/dotnet/api/system.datetime.ticks)). Years run from 0001 to 9999.

| Type | Value | Valid range |
| -- | -- | -- |
| `BOOLEAN` | false or true | |
| `INTn`, `UINTn` | an n-bit two's-complement or unsigned integer | the width's full range |
| `DECIMAL(p, s)` | coefficient c × 10^−s, c a signed 128-bit integer | \|c\| < 10^p |
| `FLOATn` | an IEEE 754-2019 binaryn value: binary16, binary32, binary64, binary128, binary256 (IEEE 754-2019, Table 3.5) | every bit pattern |
| `TEXT` | a sequence of Unicode scalar values, stored as UTF-8 | valid UTF-8 (RFC 3629) |
| `BINARY` | a sequence of bytes | |
| `DATE` | days since 0001-01-01 (.NET `DateOnly.DayNumber`) | 0 to 3,652,058 (9999-12-31) |
| `TIME` | ticks since midnight (.NET `TimeOnly.Ticks`) | 0 to 863,999,999,999 |
| `TIME WITH TIME ZONE` | local ticks since midnight and an offset in minutes | ticks as `TIME`; offset −840 to 840 |
| `TIMESTAMP` | ticks since 0001-01-01T00:00:00 (.NET `DateTime.Ticks`) | 0 to 3,155,378,975,999,999,999 |
| `TIMESTAMP WITH TIME ZONE` | the UTC instant in ticks, as `TIMESTAMP`, and the original offset in minutes | instant as `TIMESTAMP`; offset −840 to 840, as .NET `DateTimeOffset` allows (±14 hours); the local time (instant + offset) must also be in range |
| `INTERVAL YEAR TO MONTH` | a signed number of months | i32 |
| `INTERVAL DAY TO SECOND` | a signed number of ticks (.NET `TimeSpan.Ticks`) | i64 |
| `UUID` | 16 bytes in RFC 9562's byte order | any |
| `JSON` | the JSON text as received | a JSON text (RFC 8259, section 2), UTF-8 |
| `DOCUMENT` | a parsed JSON value | see [Document values](#document-values) |
| `HIERARCHY` | an ORDPATH label: a sequence of signed 64-bit components | see [Hierarchy values](#hierarchy-values) |
| `NODE`, `EDGE` | a graph element's identity: graph ID (`u64`), element table ID (`u32`) and the element's key. The graph ID is the graph's catalog ID; the element table ID is the element table's position in the graph, vertex tables first, then edge tables, in declared order (DB 18 decision 243). Until DB 18 it was called the label ID; its bytes are unchanged | |
| `PATH` | a graph path: an `ARRAY` of `ANY` holding `NODE`, `EDGE`, `NODE`, … , `NODE` | at least one node, alternating, starting and ending with a node |
| `ARRAY`, `LIST` | an ordered sequence of elements of one type; an element may be NULL | up to 2^32 − 1 elements |
| `MULTISET` | an unordered collection of elements of one type, kept sorted by their `row-key/1` bytes (NULLs first) | up to 2^32 − 1 elements |
| `ROW` | one value per field of the row type; a field may be NULL | |
| `RECORD` | named fields, each holding an `ANY`, sorted by name (UTF-8 bytes), names unique | |
| `ANY` | a type descriptor and a value of that type | the value is never NULL; a NULL `ANY` is a NULL |

**Equality.** Two values are equal when their `row-key/1` bytes are equal, for every key-able type. So `DECIMAL` 1.0 equals 1.00, float −0 equals +0 and every NaN equals every NaN, and two `TIMESTAMP WITH TIME ZONE` (or `TIME WITH TIME ZONE`) values are equal when they are the same instant, whatever their offsets. `JSON` values are compared as text bytes; `DOCUMENT` equality is on [CrossDB CrossQL Reference](CrossDB-CrossQL-Reference#types-and-conversions).

**Time zones.** Converting between a zone name and an offset uses the IANA time zone database release compiled into `crossdb-types` by `crossdb-tzgen` from `crossdb/data/tz/<release>/` (2026f in DB 23). `crossdb_types::tz::release()` returns it. A stored `TIMESTAMP WITH TIME ZONE` holds an instant and an offset, never a zone name, so a new tzdata release never changes a stored value. Converting a local time in a zone that falls in a gap or an overlap follows TC39 Temporal's `disambiguation` option ([Temporal.ZonedDateTime](https://tc39.es/proposal-temporal/docs/zoneddatetime.html)): `Compatible` (the later instant in a gap, the earlier in an overlap), `Earlier`, `Later` or `Reject`. An instant whose offset in the zone is not a whole number of minutes, or is beyond ±14:00 (local mean time before about 1900), cannot be stored and is an error. Approved by the user on 2026-12-09.

### Canonical text

Every value has one **canonical text**, used by the vector files, the demo and `CAST` to `TEXT`. Formatting writes the canonical form; parsing also accepts the other spellings listed here.

- `BOOLEAN`: `true`, `false`. Integers: decimal, `-` for negatives, no leading zeros; parsing accepts only this form.
- `DECIMAL(p, s)`: decimal with exactly s fraction digits (`12.50` for `DECIMAL(10, 2)`).
- `FLOATn`: `NaN`, `Infinity`, `-Infinity`, or the shortest decimal that reads back to the same value, in scientific notation `d.ddde±x` when the exponent is below −5 or above 20 and plain otherwise; `-0` keeps its sign. When two shortest decimals are equally close, the one whose last digit is even is written, as ECMAScript's `Number::toString` does. Parsing rounds to nearest, ties to even, and accepts every CrossQL numeric literal spelling (`.5`, `5.`, `007`, `1e5`, a leading `+` or `-`) and the hexadecimal form `0x1.8p+1` (IEEE 754-2019, 5.12.3). Every bit pattern also has an exact hexadecimal text: finite values as `0x1.8p+1` (subnormals normalized, `0x1p-1074`), the default NaN (positive, quiet, payload 0) as `NaN`, any other quiet NaN as `[-]NaN(0x<payload>)` and a signaling NaN as `[-]sNaN(0x<payload>)`, the payload being the trailing significand without the quiet bit, in lowercase hex with no leading zeros. Parsing accepts these too. Approved by the user on 2026-12-09.
- `TEXT`: the string. `BINARY`: `\x` and lowercase hex, as PostgreSQL's `bytea` hex format.
- `DATE`: `YYYY-MM-DD`. `TIME`: `hh:mm:ss[.fffffff]`, trailing fraction zeros removed. `TIMESTAMP`: `YYYY-MM-DD hh:mm:ss[.fffffff]`. With time zone: the local time followed by `±hh:mm` (`2026-12-09 10:00:00+01:00`). Parsing also accepts `T` or `t` for the space and `Z` or `z` for `+00:00` (RFC 3339, section 5.6), and rejects `-00:00`, which RFC 3339 (section 4.3) reserves for an unknown offset that cannot be stored. Offsets are whole minutes within ±14:00; there is no leap second.
- `INTERVAL YEAR TO MONTH`: `[-]Y-M`. `INTERVAL DAY TO SECOND`: `[-]D hh:mm:ss[.fffffff]` (the SQL standard's interval literal forms). Parsing accepts only these forms: no zero padding (`1-02`), no `+`, no negative zero.
- `UUID`: 36 lowercase characters, `8-4-4-4-12` (RFC 9562, section 4).
- `JSON`: the text. `DOCUMENT`: compact JSON with members in stored order and numbers in their canonical form.
- `HIERARCHY`: `/` for the root, otherwise `/` + levels + `/`, levels separated by `/`, components within a level by `.` (`/1/4.1/`, the node between siblings `/1/3/` and `/1/5/`).
- `NODE`, `EDGE`: `NODE(<graph ID>, <element table ID>, <key as BINARY text>)`, for example `NODE(1, 7, \x01800004)`. `PATH`: `PATH[NODE(...), EDGE(...), NODE(...)]`.
- Composites: `ARRAY[1, 2, NULL]`, `MULTISET[...]` (elements in key order), `ROW(1, 'a')`, `RECORD{a: INT32 1, b: TEXT 'x'}` (fields in name order; a name that is not a simple identifier is in double quotes), `ANY` as `<type> <value>`. Inside a composite, booleans, integers, `DECIMAL` and floats are written bare; every other scalar is a SQL string literal with `'` doubled (`'2026-12-09'`, `'\x00ff'`); `NULL` and nested composites are bare.

### Document values

A `DOCUMENT` is a tree of nodes. JSON text is parsed by RFC 8259; inside an object, a repeated member name keeps its last value, as PostgreSQL's `jsonb` does ([JSON Types](https://www.postgresql.org/docs/current/datatype-json.html)). Numbers keep their exact decimal value, with no limit on digits.

A node is one tag byte and its body. Lengths and counts are `leb128/1`. The document format is a byte stream with no alignment, like `leb128/1` itself.

| Tag | Node | Body |
| -- | -- | -- |
| `0x00` | null | none |
| `0x01` | false | none |
| `0x02` | true | none |
| `0x03` | number | a sign byte (`0x00` positive, `0x01` negative), `leb128/1` digit count n (n ≥ 1), `zigzag/1`-then-`leb128/1` exponent E, then n ASCII digits `d1 … dn`. The value is 0.d1…dn × 10^E. d1 and dn are not `0`. Zero is tag `0x04`. |
| `0x04` | number zero | none (JSON's `0`, `-0`, `0.0` and `0e5` are all this node) |
| `0x05` | string | `leb128/1` byte length, UTF-8 bytes |
| `0x06` | array | `leb128/1` element count, the element nodes in order |
| `0x07` | object | `leb128/1` member count, then per member: `leb128/1` name length, the name's UTF-8 bytes, the value node. Members are sorted by name bytes, names unique. |

Every encoding is canonical: a decoder rejects any other tag, a number with a leading or trailing zero digit, unsorted or repeated member names, invalid UTF-8, and a length past the end. Two equal documents have equal bytes.

### Hierarchy values

A `HIERARCHY` is an ORDPATH label (P. O'Neil, E. O'Neil, S. Pal, I. Cseri, G. Schaller and N. Westbury, "ORDPATHs: Insert-Friendly XML Node Labels", SIGMOD 2004): a sequence of signed integer components. Each level of the tree is one or more components: zero or more even components (a "caret", which makes room between two siblings) and one odd component, last. The root is the empty sequence. A node's children get odd components 1, 3, 5, …; a new node between siblings 3 and 5 is 4.1. The label's components in order give depth-first order, and a node's label is a prefix of each of its descendants' labels.

CrossDB stores each component with its own order-preserving code, `ord-int`, not the paper's bit-level code:

- **v ≥ 0:** a tag byte `0x80 + n`, then v in n big-endian bytes, where n (0 to 8) is the fewest bytes that hold v. 0 is `80`; 1 is `81 01`; 256 is `82 01 00`.
- **v < 0:** let u = −v − 1 (that is, `!v`). A tag byte `0x7F − n`, then the low n bytes of v, big-endian, where n is the fewest bytes that hold u. −1 is `7F`; −2 is `7E FE`; −256 is `7E 00`; −257 is `7D FE FF`.

A shorter positive or a longer negative code has the smaller tag, so `ord-int` bytes compare in the integers' order, and no code starts with `0x00`. The decoder rejects a code that is not the shortest for its value.

### ANY and RECORD

An `ANY` value is its type's descriptor and the value. A `RECORD` value is its fields, sorted by name, each name with an `ANY`. Their record and key bytes follow.

## doc-binary/1

Approved by the user on 2026-12-13 (DB 18, JAM-745, decisions 43, 44, 188, 189 and 190; rule 14).

How a `DOCUMENT` is stored (decisions 43 and 188). It has the same nodes and tags as [Document values](#document-values), which stays the value and key form. Each array and object adds an offset table, so a member is found by binary search on its name and an element by its index, without decoding the nodes before it. The idea follows PostgreSQL's binary `jsonb` storage ([JSON Types](https://www.postgresql.org/docs/current/datatype-json.html)); the byte layout is CrossDB's own. Owner: `crossdb-types`. Integers are little-endian `u32`; the image has no alignment.

An image is a version byte, 1, then the root node.

| Tag | Node | Body |
| -- | -- | -- |
| `0x00`, `0x01`, `0x02`, `0x04` | null, false, true, number zero | none |
| `0x03` | number | as in [Document values](#document-values): the sign byte, the `leb128/1` digit count, the `zigzag/1`-then-`leb128/1` exponent and the ASCII digits |
| `0x05` | string | `u32` byte length L, then L UTF-8 bytes |
| `0x06` | array | `u32` element count n, `u32` body length B, n `u32` element offsets, then the n element nodes in order |
| `0x07` | object | `u32` member count n, `u32` body length B, n 12-byte member entries, then per member in entry order its name (`u32` byte length, UTF-8 bytes) and its value node |

**Offsets.** Every offset counts from the container's tag byte. The body length B counts the bytes after the B field to the container's end, so a reader skips a whole container in one step. A member entry is the name head (`u32`), the name's offset and the value's offset. The name head is the name's first 4 bytes read as a big-endian integer, padded with zero bytes, so comparing heads as integers orders names by their first 4 bytes; equal heads fall back to comparing the whole names.

**Finding a value.** Element i is at the array's offset i. A member is found by binary search over the entries, on the head and then the name.

**Canonical form.** Each document has exactly one image. Elements and members follow their table back to back, in order, so each offset equals the previous node's end. Member names are sorted by bytes and unique. A decoder rejects, naming the offset:
- a version other than 1 or an unknown tag;
- a number that is not canonical;
- invalid UTF-8;
- an offset or B that does not match the layout;
- a head that does not match its name;
- unsorted or repeated names;
- a length past the input or bytes after the root;
- nesting deeper than DB 23's limit.

Converting to [Document values](#document-values) and back gives the same bytes, so two equal documents have equal images. An image is under 2^32 bytes.

## row-record/1

How a row is stored: a version-1 **FixedVar** record, after SQL Server's row layout (fixed-length columns at fixed offsets, then an offset array for the variable-length columns; [Pages and extents architecture guide](https://learn.microsoft.com/en-us/sql/relational-databases/pages-and-extents-architecture-guide), "Rows"). Owner: `crossdb-types`. The table's schema (DB 22) gives each column's type, so a record does not repeat the types. Integers are little-endian except where stated.

| Bytes | Field | Value |
| -- | -- | -- |
| 0 | record version | `u8`, 1 |
| 1 | reserved | 0 |
| 2..4 | column count | `u16`, n, equal to the schema's |
| 4..8 | schema version | `u32`: the table's schema version the record was written under; 0 inside a value (a `ROW` field) |
| 8.. | null bitmap | ⌈n/8⌉ bytes; bit i (byte i/8, bit i mod 8, least significant first) is 1 when column i is NULL; bits past n are 0; padded with zeros to a multiple of 8 |
| | fixed part | each fixed-width column, in column order, at the next offset that is a multiple of min(width, 8), zero-padded between; a NULL column's slot is all zeros; the part is padded with zeros to a multiple of 8 |
| | offset array | one `u64` per variable-width column, in column order: the end of its bytes, counted from the start of the variable part; a NULL column's end equals the previous end |
| | variable part | each variable-width column's bytes, in column order, back to back |
| | padding | zeros to a multiple of 8 |

The record's length is therefore fixed by its schema and its last offset. A decoder needs the schema; it rejects a version other than 1, a column count other than the schema's, a non-zero reserved or padding byte, a set bit past n, a non-zero slot of a NULL column, decreasing offsets, a NULL column with a non-zero length, an offset past the input, and any value that is not valid for its type, naming the offset and the field.

### Fixed-width values

| Type | Bytes |
| -- | -- |
| `BOOLEAN` | `00` false, `01` true; anything else is rejected |
| `INTn`, `UINTn` | n/8 bytes, little-endian two's complement or unsigned |
| `DECIMAL(p, s)` | the coefficient, an `i128`, little-endian; the scale is the column's |
| `FLOATn` | the IEEE 754 bit pattern, little-endian, every bit kept (NaN payloads, −0) |
| `DATE` | `i32` day number |
| `TIME`, `TIMESTAMP`, `INTERVAL DAY TO SECOND` | `i64` ticks |
| `TIME WITH TIME ZONE` | `i64` local ticks, `i16` offset in minutes, 6 reserved zero bytes |
| `TIMESTAMP WITH TIME ZONE` | `i64` UTC ticks, `i16` offset in minutes, 6 reserved zero bytes |
| `INTERVAL YEAR TO MONTH` | `i32` months |
| `UUID` | the 16 bytes in RFC 9562 order (big-endian fields), not little-endian |

### Variable-width values

| Type | Bytes |
| -- | -- |
| `TEXT` | the UTF-8 bytes; invalid UTF-8 is rejected |
| `BINARY` | the bytes |
| `JSON` | the UTF-8 text, as received; text that is not a JSON text is rejected |
| `DOCUMENT` | the root node ([Document values](#document-values)) |
| `HIERARCHY` | the components' `ord-int` codes, back to back; the root is empty |
| `NODE`, `EDGE` | `u64` graph ID, `u32` element table ID, 4 reserved zero bytes, then the element's key as `row-key/1` bytes of its key columns |
| `ARRAY`, `LIST`, `MULTISET` | an element block (below); a `MULTISET`'s elements are in `row-key/1` order and a decoder rejects any other order |
| `PATH` | an element block of `ANY` elements, each a `NODE` or an `EDGE`, alternating, starting and ending with a `NODE`; NULL elements are rejected |
| `ROW` | a nested `row-record/1` with schema version 0, whose columns are the row type's fields |
| `RECORD` | `u32` field count m, 4 reserved zero bytes, an element block of m `TEXT` names, then an element block of m `ANY` values; names sorted by bytes and unique |
| `ANY` | `u32` descriptor length d, the descriptor, zeros to a multiple of 8, then the value's bytes as above (fixed or variable) |

An **element block** holds m elements of one type: `u32` m, 4 reserved zero bytes, a null bitmap of ⌈m/8⌉ bytes padded to 8, then for a fixed-width element type m slots of its width (each aligned as in the fixed part, NULL slots zero, padded to 8), or for a variable-width type m `u64` end offsets followed by the bytes, padded to 8. It is a row record's body with m columns of one type, so the same decoder checks it.

## row-record/2

Approved by the user on 2026-12-13 (DB 18, JAM-745, decisions 43, 44, 188, 189, 191 and 194; rule 14).

`row-record/2` is [`row-record/1`](#row-record1) with record version 2, and with new bytes for `DOCUMENT` and `JSON` columns only (decision 188). Every other type, the header, the null bitmap, the fixed part, the offset array and the padding are as in version 1, and a nested `ROW` value is a version 2 record. Version 1 records stay readable; new records are version 2.

A non-NULL `DOCUMENT` or `JSON` column's bytes start with a form byte:

| Form | Bytes after the form byte |
| -- | -- |
| 1, inline | for `DOCUMENT`, a [`doc-binary/1`](#doc-binary1) image; for `JSON`, the UTF-8 text as received (rule 5 keeps it verbatim) |
| 2, overflow | the raw page ID of the first [`DOC` page](#doc-pages-page-doc1) (`u64`), the stored bytes' length (`u64`), and their `crc32c/1` (`u32`): 20 bytes |

**Which values overflow** (decision 194, approved by the user on 2026-12-13, replacing decision 188's quarter-of-a-node limit). The writer knows the longest record it can store: what is left of the tree's [largest entry](#btree-pages-page-btree1) after the entry's key and fixed bytes. Every value is stored inline when the record then fits. Otherwise the writer moves values to overflow one at a time, each time the top-level `DOCUMENT` or `JSON` column with the most form-1 bytes still inline (on a tie, the first such column), until the record fits or no inline value is longer than an overflow body (21 bytes with its form byte). A record that still does not fit is refused, as in version 1. A value nested in a `ROW` value is always inline. The stored bytes of an overflowed value are the bytes form 1 would have held after the form byte (decision 44).

A decoder rejects any other form byte, an overflow body that is not exactly 20 bytes, a page ID that is not of the table's node class, and an overflowed value of at most 20 stored bytes (inline it would take no more than its pointer). Reading the chain checks the length and the CRC against the pages' chunks.

## row-key/1

An index key: the key columns' values, encoded so that comparing two keys byte by byte (`memcmp`, shorter-is-smaller on a common prefix) gives the index's order. The approach is CockroachDB's: each column's bytes are self-delimiting and order-preserving, and a key is their concatenation ([CockroachDB `encoding.go`](https://github.com/cockroachdb/cockroach/blob/master/pkg/util/encoding/encoding.go)). Owner: `crossdb-types`. Unlike every other format, multi-byte integers here are **big-endian**, because byte order must be numeric order.

A key is, for each key column in index order:

1. a **marker byte**: `0x00` for NULL when the column sorts NULLs first (the default), `0x02` for NULL when it sorts NULLs last, and `0x01` for a value;
2. for a value, the value's key bytes (below);
3. for a `DESC` column, every byte of 1 and 2 inverted (`b ^ 0xFF`).

Every value's key bytes are prefix-free (no value's bytes are a proper prefix of another's of the same type), so the inversion keeps the order exactly reversed and the next column always starts where this one ends.

| Type | Key bytes |
| -- | -- |
| `BOOLEAN` | `00` false, `01` true |
| `UINTn` | n/8 bytes, big-endian |
| `INTn`, `DATE`, `TIME`, `TIMESTAMP`, both `INTERVAL`s | n/8 bytes big-endian, with the sign bit flipped (`DATE` and `INTERVAL YEAR TO MONTH` 4 bytes; the others 8) |
| `TIME WITH TIME ZONE` | the UTC time of day, (local ticks − offset × 600,000,000) taken modulo one day, as `TIME`; the offset is not in the key |
| `TIMESTAMP WITH TIME ZONE` | the UTC ticks as `TIMESTAMP`; the offset is not in the key |
| `FLOATn` | the bits, after −0 becomes +0 and every NaN becomes the positive quiet NaN with an all-zero payload except its top bit; then a negative value has every bit inverted and any other value has its sign bit flipped; big-endian. NaN sorts after +∞, as in PostgreSQL ([Floating-Point Types](https://www.postgresql.org/docs/current/datatype-numeric.html#DATATYPE-FLOAT)) |
| `DECIMAL` | zero is `15`. Otherwise the value is 0.d1…dn × 10^E with d1 ≠ 0 and dn ≠ 0: a positive value is `16`, then E as `ord-int`, then the digits two at a time as bytes `0x01 + 10·a + b` (the last pair `0x01 + 10·dn + 0` if n is odd), then `00`; a negative value is `14` followed by the same bytes after E, inverted. The scale is not in the key, so 1.0 and 1.00 have one key |
| `TEXT`, `BINARY` | the bytes, with each `00` written `00 FF`, then `00 01`. `TEXT` uses the binary collation (code point order, which is UTF-8 byte order). A column with another collation stores the collation's sort key ([`uca-sortkey/1`](CrossDB-Sort-Key-Format)) in the same way (DB 24); the text is then read from the record, not the key |
| `UUID` | the 16 bytes as stored (RFC 9562 order), so UUIDv7 keys sort by their timestamp |
| `HIERARCHY` | the components' `ord-int` codes, then `00`, so a node sorts before its descendants and siblings in component order |
| `NODE`, `EDGE` | graph ID (8 bytes, big-endian), element table ID (4 bytes, big-endian), then the element's key bytes escaped as `TEXT` is (`00` → `00 FF`, end `00 01`) |
| `ARRAY`, `LIST`, `PATH` | for each element, `01` for NULL or `02` followed by the element's key bytes; all of that escaped as `TEXT` is, then `00 01`. Arrays compare element by element, and a shorter array that is a prefix of a longer one sorts first |
| `MULTISET` | as `ARRAY`, with the elements in sorted order |
| `ROW` | each field as a key column (marker and bytes), in field order, ascending, NULLs first |
| `RECORD` | for each field in name order, the name as `TEXT` then the value as `ANY`; all of that escaped as `TEXT` is, then `00 01` |
| `ANY` | the descriptor, escaped as `TEXT` is and ended with `00 01`, then the value's key bytes, so values group by type first |

`JSON` and `DOCUMENT` have no key encoding: they cannot be key columns, and `ORDER BY` on them is `CQ-TYPE-0001`.

**Decoding a key.** A decoder needs the key columns' types and directions. It rejects a marker other than `00`, `01` or `02`, a key that ends early, an escape other than `00 FF` or `00 01`, a non-canonical `ord-int` or decimal, a value out of its type's range, and bytes left over after the last column. Decoding gives a value equal to the one encoded; a `DECIMAL` gets the column's scale, a float's −0 and NaN payload come back as +0 and the canonical NaN, and a value with a time zone comes back with offset +00:00. The record keeps the exact value. A collated `TEXT` column (one whose key column names a collation other than a code point collation; DB 24, `KeyColumn::collation` in `crossdb/crates/crossdb-types/src/key.rs`) holds the `uca-sortkey/1` sort key, not the text, so it decodes to the sort key's bytes as a `BINARY` value; the text is read from the record. Its comparisons in SQL (`sql_eq_collated`, `sql_cmp_collated`) compare the same sort keys.

## row-key/2

DB 18 (JAM-745, decision 209) changes one row of [`row-key/1`](#row-key1): an `ANY` value of type `DECIMAL`. Everything else is as in version 1.

| Type | Key bytes |
| -- | -- |
| `ANY` holding a `DECIMAL` | the `DECIMAL` type code `0E` alone (no precision or scale), escaped as `TEXT` is and ended with `00 01`, then the value's `DECIMAL` key bytes |

So in an `ANY` column every `DECIMAL` sorts by value, whatever its precision and scale, and 1.0 and 1 have one key, as they do in a `DECIMAL` column. DB 18's inverted index needs this: it keys JSON numbers as `ANY` values, and a range over them must be one range of keys. A JSON number too long for `DECIMAL` is a `FLOAT64` (as SQL/JSON converts it), which still sorts in the `FLOAT64` group.

**Decoding.** A decoder reads both versions. An `ANY` descriptor of `0E` alone is version 2's: the value decodes as `DECIMAL(38, s)`, with `s` the fewest decimal places that hold it (from 0 to 38); the decoder rejects a value with more than 38 decimal places or more than 38 digits. A longer `DECIMAL` descriptor (`0E`, precision, scale) is version 1's and decodes as in version 1. The record keeps the exact value and type.

Version 2's golden file is `crossdb/crates/crossdb-types/golden/row-key/v2/keys.txt`, written by `crossdb/crates/crossdb-types/tests/row_key_v2_golden.rs`. That test also proves the order and that a version 1 key still decodes.

## Pages (DB 13)

DB 13 (JAM-740) defines the page every table and index is stored in, the files the pages live in, and the doublewrite file that repairs a torn page. Three format versions, each in `crossdb/formats.txt` and owned by `crossdb-page`:

| Format | What it is |
| -- | -- |
| `page-row/1` | the [common page header](#common-page-header) followed by the [`ROW` page body](#row-pages-page-row1) |
| `page-btree/1` | DB 18 (JAM-745): the common page header followed by the [`BTREE` node body](#btree-pages-page-btree1) |
| `page-alloc/1` | DB 18 (JAM-745): the common page header followed by the [`ALLOC` bitmap body](#alloc-pages-page-alloc1) |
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

**Page type IDs.** 0 is invalid. DB 13 defined `ROW` and reserved the numbers of the others, so they never change; DB 18 (JAM-745) adds `BTREE`, `ALLOC`, `LOCATOR` `ANCHOR`, `DOC` and `CSR`.

| ID | Page type | Status |
| -- | -- | -- |
| 1 | `ROW`: slotted rows | `page-row/1`, DB 13 |
| 2 | `PAX` | reserved |
| 3 | `COLUMN` | reserved |
| 4 | `TILE` | reserved |
| 5 | `DOC`: the overflow pages of large documents | `page-doc/1`, DB 18 |
| 6 | `LOG` | reserved |
| 7 | `BTREE`: B+tree nodes | `page-btree/1`, DB 18 |
| 8 | `LOCATOR`: UID to coordinate | `page-locator/1`, DB 18 |
| 9 | `CSR`: a property graph's adjacency index | `page-csr/1`, DB 18 |
| 10 | `ALLOC`: page allocation bitmaps | `page-alloc/1`, DB 18 |
| 11 | `ANCHOR`: the database's fixed starting point | `page-anchor/1`, DB 18 |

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

### BTREE pages (`page-btree/1`)

> DB 18 (JAM-745). It follows the user's DB 18 decisions 19 to 21, 26, 28, 35, 41 and 42. The user approved the byte layout on 2026-12-11 (decision 65).

One page is one node of a B+tree: an **inner node** (level 1 and up), whose entries route to child nodes, or a **leaf** (level 0), whose entries hold the index's data. Every node of one tree has the tree's size class, chosen when the index is created: 4 KiB to 64 KiB (classes 12 to 16), 16 KiB by default (decision 20). The format itself accepts every class from 12 to 31.

A node is slotted like a `ROW` page: the **slot array** grows up from byte 136, and the fence keys and **entries** grow down from the page's end. Unlike a `ROW` page, slots are kept in key order, and a slot number is a position, not a name: an insert shifts the slots after it.

**Body header.**

| Bytes | Field | Value |
| -- | -- | -- |
| 72 | level | `u8`: 0 for a leaf, the height above the leaves for an inner node |
| 73 | leaf kind | `u8`: 0 for an inner node; for a leaf, from the [leaf kind table](#leaf-kinds) |
| 74 | codec | `u8`: 0 for an uncompressed node; 1 for a [compressed leaf](#compressed-leaves) (`lz4-block/1`). An inner node is never compressed |
| 75 | node flags | `u8`. Bit 0: the low fence is −∞. Bit 1: the high fence is +∞. Bits 2 to 7 are zero |
| 76..80 | entry count | `u32`, `c` |
| 80..88 | left sibling | `u64`: the page ID of the node before this one on its level, or `0xFFFF_FFFF_FFFF_FFFF` for none |
| 88..96 | right sibling | `u64`: the page ID of the node after this one on its level, or `0xFFFF_FFFF_FFFF_FFFF` for none |
| 96..104 | first child | `u64`: in an inner node, the page ID of the child that holds keys from the low fence up to the first entry's key; zero in a leaf |
| 104..108 | low fence length | `u32`, `l`; zero when the low fence is −∞ |
| 108..112 | high fence length | `u32`, `h`; zero when the high fence is +∞ |
| 112..116 | prefix length | `u32`, `p` |
| 116..120 | heap start | `u32`, `t`: the lowest byte used by an entry or a fence key; `page_len` when there are none |
| 120..124 | compressed length | `u32`: zero for codec 0; see [Compressed leaves](#compressed-leaves) |
| 124..128 | delta count | `u32`: zero for codec 0; see [Compressed leaves](#compressed-leaves) |
| 128..132 | image length | `u32`: zero for codec 0; see [Compressed leaves](#compressed-leaves) |
| 132..136 | reserved | zero |
| 136..136 + 8c | slots | `c` slots of 8 bytes, in key order |
| 136 + 8c..t | free space | zero |
| t..page_len | heap | the entries, then the low fence, then the high fence at the very end; each 8-byte aligned; gaps between entries are zero |

**Fence keys** (Graefe, "Modern B-Tree Techniques", Foundations and Trends in Databases 3(4), 2011): every node stores the bounds of the keys it may hold. Every key `k` in a leaf has `low ≤ k < high`; every entry key `k` in an inner node has `low < k < high`. A node's low fence equals the separator in its parent that routes to it, and its high fence equals the next separator (or the parent's high fence). The high fence takes the last `align8(h)` bytes of the page and the low fence the `align8(l)` bytes below it, each zero-padded to a multiple of 8. A fence that is ±∞ (node flags) takes no bytes.

**Prefix truncation** (decision 21; Graefe 2011): `p` is the length of the longest common prefix of the two fences, and 0 when either fence is infinite. Every key in the node starts with those `p` bytes (it lies between the fences), so each entry stores only its key's **suffix**, the bytes after the first `p`. The prefix itself is the low fence's first `p` bytes.

**Keys** are [`row-key/1`](#row-key1) bytes, compared with `memcmp`, shorter-is-smaller on a common prefix. In a non-unique index each key ends with the entry's UID, 8 bytes big-endian, so every key is distinct (decision 28). A unique index stores the key alone.

A **slot** is two `u32`s:

| Bytes | Field | Value |
| -- | -- | -- |
| 0..4 | offset | the entry's first byte, a multiple of 8, at least `t` |
| 4..8 | key head | the first 4 bytes of the key's suffix as a big-endian number, with missing bytes taken as zero (a suffix of 2 bytes `AB CD` gives `0xABCD0000`), stored little-endian like every other `u32` |

A search compares key heads as integers first and reads the entry's bytes only when two heads are equal (decision 21).

An **entry**:

| Bytes | Field | Value |
| -- | -- | -- |
| 0..4 | suffix length | `u32`, `k`: the key's length minus `p` |
| 4..8 | value length | `u32`, `v` |
| 8..8 + k | suffix | the key's bytes after the prefix |
| .. | padding | zero, to a multiple of 8 |
| .. | value | `v` bytes |
| .. | padding | zero, to a multiple of 8 |

In an inner node, the value is 8 bytes: the page ID of the child that holds keys from this entry's key up to the next entry's key (or the high fence). Separator keys may be truncated to the shortest bytes that still route correctly (suffix truncation, decision 28); they need not be keys present in a leaf.

#### Leaf kinds

| Kind | Leaf | Key | Value |
| -- | -- | -- | -- |
| 1 | secondary index (decision 22) | the index key (with the UID appended when non-unique) | the record's UID (`u64`), then, when the index has `INCLUDE` columns, their [`row-record/1`](#row-record1) body (decision 26) |
| 2 | primary tree clustered by key (decision 55) | the primary key | the record's UID (`u64`), then the row's `row-record/1` body |
| 3 | co-access tree (decision 35) | the 8-byte coordinate, big-endian | the table ID (`u32`), 4 reserved zero bytes, the UID (`u64`), then the row's `row-record/1` body |
| 4 | object directory (decisions 77, 79 and 80) | the object ID, 8 bytes big-endian | exactly 16 bytes: the object's root page ID (`u64`), its object kind (`u8`: 1 primary tree, 2 secondary index, 3 co-access tree, 4 secondary index being built online, whose pages are freed when the database opens (decision 124); 5 adjacency delta and 6 adjacency directory (decision 232); 7 key-value table (decision 251); others reserved), then 7 reserved zero bytes |
| 5 | adjacency delta (decisions 49 and 233) | the source UID, the target UID and the edge's UID, each 8 bytes big-endian | exactly 8 bytes: the change (`u8`: 1 inserted, 2 deleted), then 7 reserved zero bytes |
| 6 | adjacency directory (decisions 57 and 232) | the source UID and the first neighbour index, each 8 bytes big-endian | exactly 8 bytes: the [`CSR` page](#csr-pages-page-csr1)'s page ID (`u64`), of size class 12 to 16 |
| 7 | key-value or wide-column table (decisions 53, 251, 252 and 260) | the primary key, its columns in the order and direction the key declares (a wide-column table's version column descending) | the whole row's [`row-record/2`](#row-record2) body, key columns included, with no UID: a key-value table's rows have no UID and no Locator entry |

A page check verifies the value's fixed part (its length, and for kind 3 the key's length and the reserved bytes; for kind 4 the key's and value's exact lengths, the object kind and the reserved bytes; for kinds 5 and 6 the key's and value's exact lengths, and the change and reserved bytes or the page ID's size class; kind 7 has no fixed part); the `row-record/1` or `row-record/2` body is checked against its table's schema by the access layer, which knows it.

#### Compressed leaves

A cold leaf may be compressed (decision 41). Only a leaf (level 0) has codec 1. A compressed leaf stands for a **virtual node**: an uncompressed leaf of `V` bytes, where `V` is the body header's image length, a multiple of 8 with `page_len ≤ V ≤ 4 · page_len` and `V ≤ 2^32 − 8` (decision 134). The virtual node may therefore hold up to four pages' worth of entries. Its **image** is its bytes `136..V`: the slots, free space, entries and fences, laid out exactly as in an uncompressed node of `V` bytes, with slot offsets and the heap start counted from the virtual node's byte 0 and the fences at its end. The compressed page's body header holds the virtual node's level, leaf kind, flags, siblings, entry count, fence lengths, prefix length and heap start; its codec is 1 and its first child is zero.

| Bytes | Field | Value |
| -- | -- | -- |
| 136..136 + z | compressed image | the image as one [`lz4-block/1`](#lz4-blocks-lz4-block1) block of `z` bytes (the body header's compressed length, at least 1); it decodes to exactly `V − 136` bytes |
| .. | padding | zero, to a multiple of 8 |
| .. | delta area | `delta count` deltas, one after another, each 8-byte aligned |
| .. | free space | zero, to `page_len` |

A **delta** (decision 42; per-page deltas as in the Bw-tree, Levandoski et al., ICDE 2013) is a change made to the leaf after it was compressed:

| Bytes | Field | Value |
| -- | -- | -- |
| 0 | operation | `u8`: 1 put (insert the entry, or replace the entry with the same key), 2 delete (remove the entry with this key; it must exist) |
| 1..4 | reserved | zero |
| 4..8 | key length | `u32`, `k`: the whole key, prefix included |
| 8..12 | value length | `u32`, `v`; zero for a delete |
| 12..16 | reserved | zero |
| 16..16 + k | key | |
| .. | padding | zero, to a multiple of 8 |
| .. | value | `v` bytes |
| .. | padding | zero, to a multiple of 8 |

A delta's length is exactly `16 + align8(k) + align8(v)`. Every delta's key lies between the leaf's fences, and a put's value passes its leaf kind's check ([Leaf kinds](#leaf-kinds)).

**Reading.** The leaf's entries are the virtual node's entries with the deltas applied in order. A compressed leaf's entries need not fit one virtual node of `V` bytes once the deltas are applied.

**Checks.** A reader checks the body header as for an uncompressed leaf, then: the codec is 1 only at level 0; `V` is in range; `136 + align8(z)` plus the delta area fits the page; padding and free space are zero; the block decodes under `lz4-block/1`'s strict rules to exactly `V − 136` bytes; the virtual node, with the page's body header and codec 0, passes every check of an uncompressed node of `V` bytes; each delta is well formed and in the fences; and a delete names a key present when it is applied.

**Writing** (decisions 136 to 139; wiki CrossDB-Architecture has the algorithm). A compression keeps 1/8 of the page free for deltas, packs entries greedily into compressed leaves of at most four pages' image, and is done only when it uses fewer pages than the leaves it replaces. A write to a compressed leaf appends a delta when it fits; otherwise, or when the leaf would split or be freed, the writer first expands it back into uncompressed leaves.

#### LZ4 blocks (`lz4-block/1`)

A compressed leaf's image is one block in the **LZ4 block format**, as specified by its author in [`doc/lz4_Block_format.md`](https://github.com/lz4/lz4/blob/dev/doc/lz4_Block_format.md) (lz4/lz4). `crossdb-compress` implements it from that document (DB 18 decisions 41, 62 and 130 to 133). It holds no header: the reader always knows the decoded size (for a leaf, `page_len − 136`).

A block is a run of **sequences**. Each one copies some literal bytes, then repeats earlier output (a match):

| Field | Size | Value |
| -- | -- | -- |
| token | 1 byte | high 4 bits: the literal count, or 15 when the count is 15 or more; low 4 bits: the match length minus 4, or 15 when the length is 19 or more |
| literal count extension | 0 or more bytes | only when the high nibble is 15: each byte adds 0 to 255 to the count, and a byte of 255 means another byte follows (15 is written `0F 00`, 280 `0F FF 0A`) |
| literals | the literal count | copied to the output |
| offset | 2 bytes, little-endian | how far back the match starts in the output: 1 to 65535 |
| match length extension | 0 or more bytes | only when the low nibble is 15, read as the literal extension is |

A match of length `m` at offset `o` copies `m` bytes, one at a time in increasing order, from `o` bytes back in the output. So `m` may exceed `o`, which repeats a short pattern. The shortest match is 4 bytes.

The **last sequence** holds literals only: the block ends right after its literals, with no offset. Its token's low 4 bits are not read, and the encoder writes them as 0. An empty output is the one byte `00`.

**Encoder** (decision 131). This is the greedy design of the reference `LZ4_compress_default` (lz4/lz4 `lib/lz4.c`). A table of 4,096 recent positions is indexed by a hash of the 4 bytes at each position. At each position, the encoder looks up one candidate. If the candidate is under 65,536 bytes back and its first 4 bytes match, the match is extended backward over pending literals and forward as far as the end rule allows. Otherwise the encoder steps ahead, one byte further each time 64 positions in a row have failed. It keeps the spec's end-of-block conditions:

- the last 5 bytes of the input are literals;
- the last match starts at least 12 bytes before the end, so an input under 13 bytes is all literals.

It is deterministic: the same input always gives the same block. The format does not depend on the encoder. Any encoder's valid blocks decode.

**Decoder** (decision 133). It produces exactly the expected number of bytes, or refuses the block with an error naming the byte offset and the problem. The spec says a decoder "is allowed to reject" a block that breaks its end-of-block conditions, and this one does. It refuses:

- input that ends inside a sequence;
- an offset of 0, or one past the start of the output;
- a literal run or match that would pass the expected size;
- bytes after the last sequence;
- a decoded size other than the expected one;
- a block with a match whose last sequence has fewer than 5 literals, or whose last match starts fewer than 12 bytes before the end.

Its memory is the expected output and nothing else.

**Golden files** (`crossdb/crates/crossdb-compress/golden/lz4-block/v1/`). Each case is an input `<name>.raw` and our encoder's block `<name>.lz4`. The tests decode every block to its input, and re-encode every input to the same block byte for byte. The cases:

- `empty`;
- `short` (under 13 bytes, all literals);
- `run` (one byte repeated, an overlapping match);
- `text` (repeated English text, long length extensions);
- `leaf` (a 16 KiB image shaped like a leaf: 8-byte slots, then 400 entries of a 9-byte integer key and an 8-byte UID, then zero free space);
- `random` (1 KiB from a fixed xorshift seed, incompressible).

**Reference check** (decision 132). With the reference `lz4` command-line tool, the tests check both directions. Our blocks, wrapped in an LZ4 frame ([`doc/lz4_Frame_format.md`](https://github.com/lz4/lz4/blob/dev/doc/lz4_Frame_format.md)), must decode with `lz4 -d`. The blocks inside `lz4`'s own frames must decode with ours. The frame code is test-only. CI installs the tool on Linux, and elsewhere these tests skip.

#### Checks

A `BTREE` page passes the common header's checks, then:

- the level and leaf kind agree (kind 0 for level 1 and up, kind 1 to 4 for level 0); the codec is 0, or 1 in a leaf; the node flags' bits 2 to 7 are zero; the reserved bytes are zero;
- each sibling is `0xFFFF_FFFF_FFFF_FFFF` or a page ID of the node's size class other than the node's own; the first child is zero in a leaf and a page ID of the node's size class in an inner node;
- a fence flagged infinite has length zero; when both fences are finite, low < high; `p` is their longest common prefix (0 when either is infinite);
- for codec 0: `136 + 8c ≤ t ≤ page_len − align8(l) − align8(h)`; every entry lies within `t` and the fences, is 8-byte aligned, and no two entries overlap; each slot's key head matches its suffix; keys (prefix plus suffix) strictly increase by slot and lie within the fences (`low ≤ k < high` in a leaf, `low < k < high` in an inner node); an inner node's values are 8 bytes, each a page ID of the node's size class; each leaf value has its kind's fixed part; the free space, the gaps and all padding are zero;
- for codec 1: the compressed image decodes to exactly `page_len − 136` bytes and the decoded node passes the codec 0 checks; the deltas lie before `page_len`, their operations are 1 or 2, their reserved bytes and padding are zero, and their keys lie within the fences; the free space is zero.

### ALLOC pages (`page-alloc/1`)

Approved by the user on 2026-12-11 (DB 18, JAM-745, decisions 69 and 70; rule 14). An `ALLOC` page records which pages of its size class are in use, one bit per page. SQL Server keeps allocation the same way, in bitmap pages of its own: each GAM page has one bit per 64 KiB extent and covers about 4 GiB ([Page and Extent Architecture Guide](https://learn.microsoft.com/en-us/sql/relational-databases/pages-and-extents-architecture-guide)). Unlike a GAM bit, which is 1 for a free extent, an `ALLOC` bit is 1 for a page in use, and it covers one page, not an extent. Allocating or freeing a page is a logged change to its `ALLOC` page in the transaction that needs it, so it commits and rolls back with that transaction.

**Placement.** Each `ALLOC` page of size class `n` covers `B = 8 × (2^n − 88)` pages: 130,368 for 16 KiB pages, 523,584 for 64 KiB pages. `ALLOC` page `k` is page index `k × B` of its class and covers indexes `k × B` up to `(k + 1) × B − 1`, its own index included. Those indexes are reserved for `ALLOC` pages: no other page is written there.

| Bytes | Field | Value |
| -- | -- | -- |
| 72..80 | first index | `u64`: `k × B`, the page's own index |
| 80..84 | allocated count | `u32`: how many bits are set |
| 84..88 | reserved | zero |
| 88..page_len | bitmap | bit `i` (byte `88 + i / 8`, bit `i mod 8`, least significant first) is set when page index `first + i` is in use |

Bit 0 is the `ALLOC` page itself and is always set. An `ALLOC` page that was never written (an all-zero page) means no page in its range is in use; the allocator formats it before it hands out its first page.

**Allocating and freeing.** A page is allocated by setting its bit and freed by clearing it, each a logged change ([ALLOC operations](#alloc-operations-db-18)). The allocator hands out the lowest free index of the class, starting from `ALLOC` page 0 and formatting the next `ALLOC` page when every earlier range is full. A freed page's bytes are left as they are; the page cache keeps the versions pinned readers still need, so a page freed and reused at once never changes what an older snapshot reads. Callers that choose page IDs themselves (the `ROW` page API) do not use the allocator and must not use indexes it reserves or owns.

**Checks.** An `ALLOC` page passes the common header's checks, then: its first index equals its own page index and is a multiple of `B`; bit 0 is set; the allocated count equals the number of set bits; the reserved bytes are zero.

### LOCATOR pages (`page-locator/1`)

Approved by the user on 2026-12-12 (DB 18, JAM-745, decisions 33, 34 and 75; rule 14). The Locator maps each record's UID (a database-wide `u64` ID, decision 31) to where the record is: its coordinate, the key of its place in a co-access tree (decision 32), or, in a table clustered by key, its leaf page (decision 84). A record that moves changes only its Locator entry. The Locator is a paged array reached through a two-level radix directory, all of `LOCATOR` pages of size class 16 (64 KiB).

| Bytes | Field | Value |
| -- | -- | -- |
| 72 | level | `u8`: 0 for an array page of coordinates, 1 or 2 for a directory page (2 is the root) |
| 73..80 | reserved | zero |
| 80..88 | first UID | `u64`: the lowest UID the page covers |
| 88..92 | live count | `u32`: how many entries are not empty |
| 92..96 | reserved | zero |
| 96..65536 | entries | `K = 8,180` `u64` values; entry `i` is at byte `96 + 8i` |

**Entries.** In an array page (level 0), entry `i` locates UID `first + i`: for a record in a co-access tree it is the record's coordinate; for a record in a table clustered by its primary key it is the raw page ID of the leaf that holds the row (decision 84), which every split, merge or redistribution that moves the row resets in the same transaction. `u64::MAX` (`0xFFFF_FFFF_FFFF_FFFF`) is a hole, a UID with no live record. The table the UID belongs to tells which of the two an entry is; the bytes are the same. In a directory page, entry `i` is the raw page ID of the child that covers the `K^level` UIDs from `first + i × K^level`; 0 is an absent child, whose UIDs are all holes. An array page covers `K` UIDs, a level-1 page `K²` and the root `K³ ≈ 5.47 × 10^11`. UID 0 is never handed out.

**Finding UID `u`.** Read the root (named by the [anchor](#anchor-pages-page-anchor1)), take entry `⌊u / K²⌋`, then in that level-1 page entry `⌊u / K⌋ mod K`, then in that array page entry `u mod K`. An absent child or a hole means the UID has no live record. A UID at or past `K³` cannot be stored.

**Pages.** Locator pages are allocated and freed through the [allocator](#alloc-pages-page-alloc1) like any other page. An array page whose live count drops to 0 is freed and its directory entry cleared (decision 33); so is a level-1 page left with no children.

**Checks.** A `LOCATOR` page passes the common header's checks, then: its size class is 16; the level is 0, 1 or 2; the reserved bytes are zero; the first UID is a multiple of `K^(level+1)` and below `K³`, and 0 at level 2; the live count equals the number of entries that are not empty (not `u64::MAX` at level 0, not 0 above it); every non-zero directory entry is a valid page ID of size class 16.

### ANCHOR pages (`page-anchor/1`)

Approved by the user on 2026-12-12 (DB 18, JAM-745, decision 76; rule 14). The anchor is the one page at a fixed place, page `12:1`, from which the engine finds everything else after a restart, as SQL Server finds a database from its boot page. The engine creates it with the database, as the first page the allocator hands out in size class 12, so its `ALLOC` bit is set like any other page's.

| Bytes | Field | Value |
| -- | -- | -- |
| 72..80 | field 0: UID high-water mark | `u64`: no UID at or above it has been handed out. UIDs are handed out in blocks of 4,096; taking a block raises the mark first, in the same transaction (decision 31). After a crash, the next block starts at the mark, so a UID is never reused, though some may be skipped. 1 when formatted |
| 80..88 | field 1: Locator root | `u64`: the raw page ID of the Locator's root, or 0 before the first UID is stored |
| 88..96 | field 2: object directory root | `u64`: the raw page ID of the object directory's root (decision 77), or 0 before the first object |
| 96..104 | field 3: next object ID | `u64`: the next object ID to hand out. 1 when formatted |
| 104..4096 | reserved | zero |

**Checks.** An `ANCHOR` page passes the common header's checks, then: its page ID is `12:1`; the UID high-water mark and the next object ID are at least 1; fields 1 and 2 are 0 or valid page IDs; the reserved bytes are zero.

**The object directory.** Approved by the user on 2026-12-12 (DB 18, JAM-745, decisions 77, 79, 80 and 81). Every tree the engine keeps (a table's primary tree, a secondary index, a co-access tree) is an **object** with an object ID. The object directory is a B+tree of [leaf kind 4](#leaf-kinds) whose root is the anchor's field 2; it maps each object ID to the object's root page and kind. It holds only these physical facts: which table an index belongs to is in the catalog. Object IDs are handed out from the anchor's field 3, starting at 1, and stay below `2^32`, so a table's object ID is the `u32` table ID that a co-access entry names; handing out `2^32` fails.

### DOC pages (`page-doc/1`)

Approved by the user on 2026-12-13 (DB 18, JAM-745, decisions 43, 44, 188, 189 and 192; rule 14).

A document or `JSON` value too large to store inline is stored as a chain of `DOC` pages (page type 5), in the size class of its table's nodes (decisions 44 and 189). Each page holds the next chunk of the value's stored bytes.

| Bytes | Field | Value |
| -- | -- | -- |
| 72..80 | next | `u64`: the raw page ID of the next page in the chain; 0 on the last page |
| 80..88 | first | `u64`: the raw page ID of the chain's first page; the page's own ID on the first page |
| 88..92 | sequence | `u32`: the page's position in the chain, from 0 |
| 92..96 | chunk length | `u32`: the stored bytes on this page, from 1 to `page_len − 96` |
| 96.. | chunk | the bytes, then zeros to the page's end |

Every page except the last is full (chunk length `page_len − 96`). A chain is written once: an update writes a new chain and frees the old one in the same transaction, through the [allocator](#alloc-pages-page-alloc1).

**Checks.** A `DOC` page passes the common header's checks, then: its size class is 12 to 16; next is 0 or a page ID of the same class; first is a page ID of the same class, equal to the page's own ID when the sequence is 0; the chunk length is within its range; the bytes after the chunk are zero.

### CSR pages (`page-csr/1`)

Approved by the user on 2026-12-14 (DB 18, JAM-745, decisions 49, 56, 57, 232, 233 and 234; rule 14).

The **adjacency index** of a property graph's edge table, in one direction, stores each source node's neighbours in compressed sparse row (CSR) form: an offsets array over a run of source nodes, and one neighbour array. There is one adjacency index per (edge table, direction): direction 1 (out) lists each edge under its source node, direction 2 (in) under its target node. Here "source" is the node an entry is listed under and "target" the node at the edge's other end, in either direction.

An adjacency index has three parts (decisions 49 and 56):

- its **CSR pages** (page type 9), in the size class of its edge table's nodes (12 to 16), each holding a run of consecutive source UIDs;
- a **directory**, a B+tree of [leaf kind 6](#leaf-kinds), that maps a source UID to the CSR page that holds it;
- a **delta**, a B+tree of [leaf kind 5](#leaf-kinds), holding the edges inserted and deleted since the CSR pages were last rebuilt. An expand merges a source's CSR neighbours with its delta entries, so a change is visible at once, within its own transaction too.

**Body.**

| Bytes | Field | Value |
| -- | -- | -- |
| 72..80 | first source | `u64`: the UID of the page's first source node |
| 80..88 | first neighbour index | `u64`: the position, in the first source's whole neighbour list, of this page's first neighbour; 0 unless the page continues a source from the page before it |
| 88..92 | source count | `u32`, `n`, at least 1: the page covers sources `first source` to `first source + n − 1` |
| 92..96 | neighbour count | `u32`, `m` |
| 96..100 | edge table | `u32`: the table ID of the edge table |
| 100 | direction | `u8`: 1 out, 2 in |
| 101 | flags | `u8`. Bit 0: the last source's list continues on another page. Bits 1 to 7 are zero |
| 102..104 | reserved | zero |
| 104..104 + 4(n + 1) | offsets | `n + 1` `u32`s: source `first source + i`'s neighbours on this page are entries `offsets[i]` to `offsets[i + 1] − 1`. `offsets[0]` is 0, `offsets[n]` is `m`, and they never decrease |
| .. | padding | zero, to a multiple of 8 |
| .. | neighbours | `m` entries of 16 bytes |
| .. | free space | zero, to `page_len` |

A **neighbour**:

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | target | `u64`: the UID of the node at the edge's other end |
| 8..16 | edge | `u64`: the UID of the edge's row in its edge table |

Within one source, neighbours are sorted by (target, edge) with no pair twice, so an expand merges them with the delta in one pass. A source with no edges takes an empty range. The body's length is `32 + align8(4(n + 1)) + 16m`, at most `page_len − 72`.

**Long lists.** A source whose neighbours don't fit on one page continues on the next: the page sets flag bit 0, the last source has at least one neighbour on it, and the next page's first source is the same UID with its first neighbour index raised by that count.

**The directory** maps each CSR page's (first source, first neighbour index) to its page ID. To expand source `s`, a reader seeks the directory's greatest key at or below `(s, 0)`: that page holds the start of `s`'s list, if any page covers `s`. While the page's flag bit 0 is set and its last source is `s`, the reader goes on to the next directory entry. A UID that no page covers has no CSR neighbours.

**The delta** holds one entry per edge change since the last rebuild, keyed by (source, target, edge). The merged list is the CSR list with the delta's deleted edges removed and its inserted edges added. Inserting an edge that the CSR pages hold and the delta deletes removes the deletion; inserting any other edge adds an insertion. Deleting an edge that only the delta inserted removes the insertion; deleting an edge the CSR pages hold adds a deletion. So no edge has more than one delta entry, and an inserted edge is never also in the CSR pages.

**Rebuild** (decision 49). A **region** is the sources of one CSR page, or the sources between two pages. When a region's delta entries pass a threshold, the scheduler writes new CSR pages for that run of sources with the delta merged in, swaps them into the directory, removes the merged delta entries and frees the old pages, all in one system transaction (decision 68). A region is widened to whole lists, so a list that continues across pages is rebuilt whole. New pages are packed in source order: a page covers a run of sources with at most 64 absent UIDs between two listed ones (each absent UID costs a 4-byte empty range), and a list too long for the page continues on the next.

**Checks.** A `CSR` page passes the common header's checks, then: its size class is 12 to 16; the source count is at least 1 and `first source + n − 1` does not overflow; the direction is 1 or 2; the flag bits other than bit 0 and the reserved bytes are zero; the offsets start at 0, end at `m` and never decrease; when flag bit 0 is set, the last source has at least one neighbour; within each source, the neighbours are strictly increasing by (target, edge); the body fits, and every byte after it is zero.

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
3. For each kept image, read the page in place. If the in-place page fails its checks (checksum, page ID, page prefix) or was never written, write the image in place and flush. A failed check emits `page.checksum_failed`; each repair emits `page.torn_detected` before the write and `page.torn_repaired` after the flush.

An in-place page that passes its checks is never replaced, whether it is the old or the new version: the WAL (DB 16) decides which changes it still needs.

### Creating files

A data file or the doublewrite file is never created in place, so a crash never leaves a file with a torn header. Its header (and, for the doublewrite file, its full length) is written to `<name>.new`, flushed, then renamed over `<name>`, and the directory is flushed: PostgreSQL's `durable_rename` pattern (`src/backend/storage/file/fd.c`). A `<name>.new` left by a crash is ignored and replaced by the next creation. An existing `<name>` whose header fails its checks is corruption, and the directory does not open.

### Reading a page

Every page read checks, in this order, and rejects the page with its page ID, the byte offset and the field:

- the page prefix: the page type ID is known (`ROW`, `BTREE` or `ALLOC`), the page version is 1, `page_len` is `2^n` for the size class requested;
- the checksum;
- the page ID equals the ID the page was read for: a page written to the wrong place still has a valid checksum, and only this check catches it;
- the size class matches the page ID's top 5 bits plus 12;
- reserved bytes, the flags, the nonce and the tag are zero;
- for `ROW`: `88 + 8s ≤ t ≤ page_len`; every live slot lies within `t..page_len`, is 8-byte aligned and at least 8 bytes long, and no two live tuples overlap; every dead slot is exactly offset 0 and length `0x8000_0000`; each tuple's record version is 1, its reserved bits are zero and its body length is its slot's length minus 8; the free space and the gaps between tuples are zero;
- for `BTREE`: the rules in [BTREE pages, Checks](#checks);
- for `ALLOC`: the rules in [ALLOC pages](#alloc-pages-page-alloc1).

**Repair and quarantine.** A page that fails its checksum or page ID check (or another field of the page prefix) on a read emits `page.checksum_failed`, with the data file, the page ID, its offset, the problem (`checksum`, `misdirected` with the page ID found, or the field's name) and, for a misdirected page, the ID its bytes name. The read error itself carries both checksums. Then, holding the ring's lock so no write of the page is half done:

1. If the ring holds an image of the page (the newest one, as recovery picks it), the image is written in place and flushed, and the read returns it (`page.torn_detected`, then `page.torn_repaired`). Every write goes through the ring, so its newest image of a page is the page's last write.
2. Otherwise the page is recorded in the [quarantine log](CrossDB-Quarantine-Log-Format) (`quarantine.cdbq`): the file is `crossdb.data.<n>`, the unit is the page index, the code is the failure's (`PageChecksumMismatch`, `PageMisdirected`, or the field's format code). The read returns that error and `page.quarantined` is emitted. Later reads return `PageQuarantined` without reading the disk, and a write that names the page is refused with `PageQuarantined` before anything is written, until the page is released (`PageStore::release`, or `crossdb-diag quarantine release` while no engine has the directory open), which emits `page.released`.

The events go through the data directory's event sink, and so to DB 11's telemetry. The page decoders never panic: every input is a page or an error. Their fuzz targets, `page-row` and `doublewrite`, are machinery, in JAM-1022 (rule 22).

### Golden files

Under `crossdb/crates/crossdb-page/golden/`:

| Directory | Files |
| -- | -- |
| `page-row/v1/` | an empty 64 KiB `ROW` page; a 64 KiB page with live tuples, a dead slot and an MVCC-flagged tuple; a 4 KiB page; a 1 MiB page with a page LSN set |
| `page-btree/v1/` | DB 18: an empty 16 KiB root leaf; a 16 KiB secondary leaf with siblings, prefix-sharing fences, a non-unique key under two UIDs and `INCLUDE` bytes; a 4 KiB primary leaf with an infinite low fence; a 16 KiB co-access leaf; a 64 KiB inner node at level 2 with a truncated separator |
| `page-alloc/v1/` | DB 18: a freshly formatted 16 KiB `ALLOC` page 0; a 64 KiB `ALLOC` page 1 (first index 523,584) with scattered bits set |
| `data-file/v1/` | a class-16 data file holding two pages |
| `doublewrite/v1/` | a doublewrite file whose ring holds two batches, the second one wrapped to the ring's start |

`crossdb-golden` decodes each one and compares it with the examples in `crossdb-page`, and the writer's tests check it still writes the same bytes.

## Write-ahead log (DB 16)

DB 16 (JAM-743) defines the write-ahead log (WAL): every change to a page is written here, and made durable, before the page itself may be written. Five format versions, each in `crossdb/formats.txt` and owned by `crossdb-wal` (`wal-segment/2` and `wal-control/2` from DB 17, JAM-744; `wal-segment/3` from DB 18, JAM-745):

| Format | What it is |
| -- | -- |
| `wal-segment/1` | a [segment file](#segment-files): `wal/crossdb.wal.<LSN>`, holding 64 MiB of the log's [batches](#batches) and [records](#records) |
| `wal-control/1` | the [control file](#the-control-file-wal-control1): `wal/crossdb.walctl`, where reading starts and the [retention holds](#retention-holds) |
| `wal-segment/2` | DB 17 (JAM-744, decision 15): the same layout as version 1, with file version 2 in the segment header; its records may also be [checkpoint records](#checkpoint-records-db-17) (kind 5). Written from DB 17 on; version 1 segments are still read, and a kind-5 record in one is rejected |
| `wal-segment/3` | DB 18 (JAM-745, decision 66): the same layout as version 2, with file version 3 in the segment header; its change bodies may also name the page types after `ROW` (from DB 18, [`BTREE` operations](#btree-operations-db-18)). Written from DB 18 on; version 1 and 2 segments are still read, and a change body in one that names another page type than `ROW` is rejected |
| `wal-control/2` | DB 17 (decision 10): the [control file](#the-control-file-wal-control2) with the latest checkpoint's LSN. Written from DB 17 on; version 1 is still read |

All five join write epoch 1. All integers are little-endian and every field is naturally aligned ([Byte conventions](#byte-conventions)). The files live in the `wal/` folder of the data directory.

### Log sequence numbers

- The log is one endless stream of bytes. A **log sequence number (LSN)** is a byte position in that stream, from 0. A record's LSN is the position of its first byte (DB 16 decision 3).
- The stream is cut into **segments** of `S` bytes, where `S` is a power of two of at least 64 KiB, fixed when the log is created and stored in every segment header and in the control file. CrossDB creates `S` = 64 MiB (decision 7). Byte `L` of the stream is in the segment that starts at `L − (L mod S)`, at offset `4096 + (L mod S)` in that segment's file.
- The **flushed LSN** is the position just past the last durable batch, including its padding: everything before it survives a crash. A page whose page LSN (bytes 16..24 of its [header](#common-page-header)) is at or past the flushed LSN may not be written in place (the **WAL rule**, decision 11). Page LSN 0 means "never logged": no record has LSN 0, because the first batch's header is there.

### Segment files

`wal/crossdb.wal.<start>` holds the stream's bytes from `start` to `start + S`, where `<start>` is the segment's start LSN as 16 lowercase hex digits (`crossdb.wal.0000000004000000` is the second 64 MiB segment).

| Bytes | Field | Value |
| -- | -- | -- |
| 0..32 | file prefix | magic `CDBWAL01`, checksum `crc32c/1`, file version 1 (`wal-segment/1`), 2 (`wal-segment/2`) or 3 (`wal-segment/3`), header length 56 ([File prefix](#file-prefix)) |
| 32..40 | start LSN | `u64`, a multiple of `S`; the same as in the file's name |
| 40..48 | segment size | `u64`, `S` |
| 48..56 | log ID | `u64`: the same in every segment and the control file of one log |
| 56..4096 | padding | zero |
| 4096..4096 + S | log bytes | stream bytes `start..start + S` |

The log ID is chosen when the log is created, from `std::collections::hash_map::RandomState` (seeded by the operating system's random source), so a segment copied from another log is refused.

**Creating, preallocating and recycling.** A segment is created like a data file ([Creating files](#creating-files)): written as `<name>.new` at its full length, flushed, renamed into place, and the `wal/` folder flushed. The next segment is always created before the current one fills, so a commit never waits for a file to be created (decision 8). A segment no longer needed ([Retention](#retention-holds)) is **recycled** instead of deleted: it is renamed to the next future segment's name, and its header is rewritten with the new start LSN and flushed. The old batches left inside it can never be read as new ones (their LSNs and the [checksum chain](#batches) do not match). A segment whose header's start LSN differs from its name (a crash during recycling) is a spare: its header is rewritten before it is used. A segment past the end of the log whose header does not decode, or whose length is wrong, holds nothing the log needs: it is resized and its header rewritten the same way (decision 34). A damaged segment at or before the end of the log is an error.

### Batches

Each group-commit flush writes one **batch** (decision 6). A batch starts at an LSN that is a multiple of 4096, and is followed by zero padding to the next multiple of 4096, where the next batch starts (decision 21). A flushed byte is therefore never written again: a torn write can only damage the batch being written, which was not yet acknowledged. A batch may run past the end of its segment into the next one, so a record of any size fits (decision 22); its checksum covers the stream's bytes, wherever they are stored.

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | checksum | [`xxh3-64/1`](#xxh3-641-and-xxh3-1281), seed 0, of the batch's bytes `8..batch length`, stored as a `u64` |
| 8..16 | LSN | `u64`: the batch's own position in the stream |
| 16..24 | batch length | `u64`: the header and records, without the padding; at least 72 |
| 24..32 | previous checksum | `u64`: the checksum of the batch before this one; 0 for the log's first batch |
| 32..36 | record count | `u32`, `c`, at least 1 |
| 36..40 | reserved | zero |
| 40..batch length | records | `c` [records](#records), one after another, each 8-byte aligned |
| batch length.. | padding | zero, to the next multiple of 4096 |

Why `xxh3-64/1`: a batch can be as large as the records in it, up to gigabytes for a large tuple, where a 64-bit checksum's lower odds of missing a random corruption are wanted; it matches the pages' checksum ([Checksums](#checksums); DB 16 decision 6).

**The checksum chain.** Each batch names the checksum of the batch before it (decision 23). A crash during one write can leave a complete later batch behind a torn one, because the operating system may persist a write's blocks in any order. When the log is reopened and new batches are written from the cut, such a leftover batch fails the chain, wherever it lies.

### Records

Every record starts with a 32-byte header:

| Bytes | Field | Value |
| -- | -- | -- |
| 0 | kind | `u8`, from the table below |
| 1 | record version | `u8`, `1` |
| 2..8 | reserved | zero |
| 8..16 | record length | `u64`: the whole record, header included; a multiple of 8, at least 32 |
| 16..24 | transaction ID | `u64`, at least 1: the transaction that wrote it |
| 24..32 | previous LSN | `u64`: the LSN of the same transaction's previous record; 0 for its first record (ARIES's undo chain) |
| 32..record length | body | by kind |

A transaction's first record begins it; there is no begin record (decision 14).

| Kind | Record | Body |
| -- | -- | -- |
| 0 | invalid | |
| 1 | page change | a [change body](#change-bodies) |
| 2 | commit | none: the transaction committed |
| 3 | abort | none: the transaction's rollback is complete (every change undone by a CLR) |
| 4 | compensation (CLR) | `u64` undo-next LSN (the next record of the transaction still to undo; 0 when none is left), then a change body: the change that undid one earlier change. A CLR is redone, never undone |
| 5 | checkpoint | a [checkpoint body](#checkpoint-records-db-17) (DB 17), only in a batch that starts in a `wal-segment/2` or later segment (decision 17). Its transaction ID and previous LSN are 0 |

**Change bodies.** A change is logical within its page (decision 13): it names the page and an operation of the page's type, carrying the bytes both to redo it and to undo it (decision 4). There are no full-page images: torn pages are the [doublewrite file](#the-doublewrite-file-doublewrite1)'s job (decision 5).

| Bytes (from the body's start) | Field | Value |
| -- | -- | -- |
| 0..8 | page ID | `u64` ([page IDs](#size-classes-and-page-ids)) |
| 8..10 | page type ID | `u16`: `1` (`ROW`); in a batch that starts in a `wal-segment/3` segment, also `7` (`BTREE`), `8` (`LOCATOR`), `10` (`ALLOC`) and `11` (`ANCHOR`) |
| 10 | operation | `u8`, from the page type's table |
| 11 | reserved | zero |
| 12..16 | slot | `u32` |
| 16..20 | old length | `u32` |
| 20..24 | new length | `u32` |
| 24..32 | reserved | zero |
| 32.. | old bytes | `old length` bytes, zero-padded to a multiple of 8 |
| .. | new bytes | `new length` bytes, zero-padded to a multiple of 8 |

The fixed part is 32 bytes, so every tuple starts 8-byte aligned and a record's length is a multiple of 8 (decision 30: the draft's 28-byte fixed part could not give one). The record's length must equal its header, body and padding exactly.

**`ROW` operations.** A tuple's bytes are the whole [tuple](#row-pages-page-row1), its 8-byte header included, so the MVCC flag is logged with it.

| Operation | Name | Old bytes | New bytes | Redo | Undo |
| -- | -- | -- | -- | -- | -- |
| 1 | format | none | none | make the page an empty `ROW` page of its size class; slot must be 0 | none: the page held no data, and no CLR is logged (DB 17) |
| 2 | insert | none | the tuple | put the tuple in `slot`, which is a dead slot or the next new one | mark `slot` dead |
| 3 | delete | the tuple | none | mark `slot` dead | put the old tuple back in `slot` |
| 4 | replace | the old tuple | the new tuple | put the new tuple in `slot` | put the old tuple in `slot` |

Redoing any change also sets the page's LSN to the record's LSN. Compaction inside a page moves tuples without changing their slots, so it is never logged.

### BTREE operations (DB 18)

Approved by the user on 2026-12-11 (DB 18, JAM-745, decisions 66 and 67; rule 14); operations 6 and 7 on 2026-12-12 (decision 135). Valid only in a batch that starts in a [`wal-segment/3`](#segment-files) segment. A change to a [`BTREE` page](#btree-pages-page-btree1) names its slot, a position in key order, and carries whole keys: a redo strips the node's prefix itself, so a record does not depend on the node's fences.

| Operation | Name | Old bytes | New bytes | Redo | Undo |
| -- | -- | -- | -- | -- | -- |
| 1 | format | none | a node header | make the page an empty node with that header; slot must be 0 | none: the page held no data, and no CLR is logged (as for `ROW`) |
| 2 | insert | none | an entry | insert the entry at `slot`, shifting the slots from `slot` up | remove the entry at `slot` |
| 3 | delete | an entry | none | remove the entry at `slot` | insert the old entry at `slot` |
| 4 | replace | the old entry | the new entry, with the same key | put the new value in `slot` | put the old value in `slot` |
| 5 | rewrite | the old body | the new body | make bytes `72..page_len` the new body | make them the old body |
| 6 | append delta | none | a [delta](#compressed-leaves) | append the delta to the compressed leaf's delta area and raise its delta count by 1; the page must be a compressed leaf with room for it, and slot must be 0 | operation 7 with the same delta |
| 7 | remove delta | a delta | none | remove the compressed leaf's last delta, which must equal the record's delta, and lower its delta count by 1; slot must be 0 | operation 6 with the same delta |

Operations 2 to 4 apply only to an uncompressed node, and operations 6 and 7 only to a compressed leaf (decision 135; operation 7 is how a rollback undoes operation 6, logged in its CLR). Before a rewrite is applied, the page must hold the same node as the record's old body (for an undo, its new body): the same level, kind, codec, flags, siblings, first child, fences and entries in the same order (for a compressed leaf, the same image length and the same entries after its deltas are applied). The bytes may differ: undoing in-page inserts and deletes one by one gives back a node's entries, but not always its byte layout, because an insert may have compacted the page. A newly allocated page is formatted whatever it held before (decision 193, following decision 78): the allocator never hands a transaction a page it freed itself, so the format, which has no undo, loses nothing a rollback needs.

A split, a merge, a fence or sibling change and compaction are each one rewrite per page changed. One caused by a user's write is logged in that writer's transaction and commits or rolls back with it; structure work done between user transactions (bulk load, the online build, scheduler jobs) runs in a system transaction of its own (decision 68, amending decision 23). A rewrite's slot is 0, and both its lengths are `page_len − 72`, where `page_len` follows from the page ID.

A logged **entry**:

| Bytes | Field | Value |
| -- | -- | -- |
| 0..4 | key length | `u32`, `k`: the whole key, prefix included |
| 4..8 | value length | `u32`, `v` |
| 8..8 + k | key | |
| .. | padding | zero, to a multiple of 8 |
| .. | value | `v` bytes |
| .. | padding | zero, to a multiple of 8 |

Its length is exactly `8 + align8(k) + align8(v)`. A reader also checks the value's fixed part: 8 bytes for an inner node, its leaf kind's otherwise ([Leaf kinds](#leaf-kinds)); the node's kind is not in the record, so this check is made when the change is applied.

A logged **node header** (the format operation):

| Bytes | Field | Value |
| -- | -- | -- |
| 0 | level | `u8` |
| 1 | leaf kind | `u8`: 0 when the level is 1 or more, 1 to 4 when it is 0 |
| 2 | node flags | `u8`, as in the page: bit 0 low fence −∞, bit 1 high fence +∞, others zero |
| 3..8 | reserved | zero |
| 8..16 | left sibling | `u64` page ID, or `0xFFFF_FFFF_FFFF_FFFF` |
| 16..24 | right sibling | `u64` page ID, or `0xFFFF_FFFF_FFFF_FFFF` |
| 24..32 | first child | `u64` page ID in an inner node; zero in a leaf |
| 32..36 | low fence length | `u32`, `l`; zero when −∞ |
| 36..40 | high fence length | `u32`, `h`; zero when +∞ |
| 40..40 + l | low fence | |
| .. | padding | zero, to a multiple of 8 |
| .. | high fence | `h` bytes |
| .. | padding | zero, to a multiple of 8 |

Its length is exactly `40 + align8(l) + align8(h)`; when both fences are finite, the low fence sorts before the high fence. The codec of a formatted node is 0.

### ALLOC operations (DB 18)

Approved by the user on 2026-12-11 (DB 18, JAM-745, decisions 69 and 70; rule 14). Valid only in a batch that starts in a [`wal-segment/3`](#segment-files) segment. A change to an [`ALLOC` page](#alloc-pages-page-alloc1) carries no bytes: its slot is the bit number, and both its lengths are 0.

| Operation | Name | Redo | Undo |
| -- | -- | -- | -- |
| 1 | format | make the page an empty `ALLOC` page of its size class: first index its own index, bit 0 set, count 1; slot must be 0, and the page's index a multiple of `B` | none: the page held no data, and no CLR is logged (as for `ROW`) |
| 2 | set | set bit `slot`, which must be clear; `slot` is from 1 to `B − 1` | clear bit `slot` |
| 3 | clear | clear bit `slot`, which must be set; `slot` is from 1 to `B − 1` | set bit `slot` |

The slot is a `u32`, so in size classes 30 and 31 (1 and 2 GiB pages), where `B` passes `2^32`, a record can name only bits below `2^32`; the allocator does not hand out a page whose bit is above that.

### LOCATOR operations (DB 18)

Approved by the user on 2026-12-12 (DB 18, JAM-745, decision 75; rule 14). Valid only in a batch that starts in a [`wal-segment/3`](#segment-files) segment. A change to a [`LOCATOR` page](#locator-pages-page-locator1) names an entry by its slot.

| Operation | Name | Old bytes | New bytes | Redo | Undo |
| -- | -- | -- | -- | -- | -- |
| 1 | format | none | 16 bytes: level `u8`, 7 zero bytes, first UID `u64` | make the page an empty `LOCATOR` page with that level and first UID, every entry empty; slot must be 0 | none: the page held no data, and no CLR is logged (as for `ROW`) |
| 2 | set | the entry's old value, `u64` | the new value, `u64`, not empty | set entry `slot`, which must hold the old value; the live count rises by 1 when the old value was empty | set it back to the old value |
| 3 | clear | the entry's old value, `u64`, not empty | none | make entry `slot` empty; it must hold the old value; the live count falls by 1 | set it back to the old value |

The slot is below `K = 8,180`. "Empty" is `u64::MAX` in an array page and 0 in a directory page.

### ANCHOR operations (DB 18)

Approved by the user on 2026-12-12 (DB 18, JAM-745, decision 76; rule 14). Valid only in a batch that starts in a [`wal-segment/3`](#segment-files) segment.

| Operation | Name | Old bytes | New bytes | Redo | Undo |
| -- | -- | -- | -- | -- | -- |
| 1 | format | none | none | make page `12:1` an `ANCHOR` page with fields 0 and 3 set to 1 and the rest zero; slot must be 0 | none: no CLR is logged (as for `ROW`) |
| 2 | set field | the field's old value, `u64` | its new value, `u64` | set field `slot` (0 to 3), which must hold the old value | set it back to the old value |

### DOC operations (DB 18)

Approved by the user on 2026-12-13 (DB 18, JAM-745, decisions 43, 44, 188, 189 and 192; rule 14). Valid only in a batch that starts in a [`wal-segment/3`](#segment-files) segment.

| Operation | Name | Old bytes | New bytes | Redo | Undo |
| -- | -- | -- | -- | -- | -- |
| 1 | format | none | a body: next, first, sequence, chunk length and chunk | make the page a `DOC` page with that body; slot must be 0 | none: no CLR is logged (as for `ROW`) |
| 2 | rewrite | the old body | the new body | make bytes `72..page_len` the new body; the page must hold the old body | make them the old body |

The change's slot is 0 for both operations. Each body is checked as a `DOC` page's fields for the change's page: the page's class is 12 to 16, the body's length is 24 plus its chunk length, and the fields pass the [DOC page checks](#doc-pages-page-doc1).

As for `BTREE` pages, a newly allocated page is formatted whatever it held before (decision 193, following decision 78): the allocator never hands a transaction a page it freed itself, so the format loses nothing a rollback needs. A rewrite changes a `DOC` page the transaction already holds.

### CSR operations (DB 18)

Approved by the user on 2026-12-14 (DB 18, JAM-745, decisions 57, 66 and 232; rule 14). Valid only in a batch that starts in a [`wal-segment/3`](#segment-files) segment.

| Operation | Name | Old bytes | New bytes | Redo | Undo |
| -- | -- | -- | -- | -- | -- |
| 1 | format | none | a body | make the page a `CSR` page with that body; slot must be 0 | none: no CLR is logged (as for `ROW`) |
| 2 | replace body | the old body | the new body | make bytes `72..page_len` the new body followed by zeros; the page must hold the old body | make them the old body followed by zeros |

The change's slot is 0 for both operations. Each body is checked as a `CSR` page's body for the change's page: the page's class is 12 to 16, the body's length is `32 + align8(4(n + 1)) + 16m` for its own counts, and its fields pass the [CSR page checks](#csr-pages-page-csr1).

As for `BTREE` and `DOC` pages, a newly allocated page is formatted whatever it held before (decision 193, following decision 78). A rebuild formats new pages rather than replacing old ones, so readers of the old pages under MVCC are not disturbed; a replace changes a page the transaction already holds.

### Checkpoint records (DB 17)

Approved by the user on 2026-12-11 (DB 17, JAM-744, decision 16; rule 14). Checkpoint records are written in [`wal-segment/2`](#segment-files) segments (decision 15). A **fuzzy checkpoint** (DB 17 decisions 3 and 4) is taken while transactions keep running. It notes the log's current end as its **begin LSN** (no record is written for the start), captures the active transactions and the dirty page table, writes one kind-5 record with them, flushes it, and then stores that record's LSN in the [control file](#the-control-file-wal-control2) as the latest checkpoint.

The record's header has transaction ID 0 and previous LSN 0: a checkpoint belongs to no transaction. It is valid only in a batch that starts in a `wal-segment/2` or later segment (decision 17, approved by the user on 2026-12-11). Every segment created or recycled from DB 17 on is version 2 or later (version 3 from DB 18); when a log written before DB 17 is opened, its last, partly written segment is still version 1, and the writer takes no checkpoint until the log's end is in a version 2 segment. Until then, recovery reads from the scan start. Its body:

| Bytes (from the body's start) | Field | Value |
| -- | -- | -- |
| 0..8 | begin LSN | `u64`: the LSN of the batch that was open (holding the log's end) when the checkpoint began: a multiple of 4096, less than the record's own LSN (decision 18) |
| 8..12 | transaction count | `u32`, `t` |
| 12..16 | page count | `u32`, `p` |
| 16..16 + 32t | transactions | `t` entries of 32 bytes, sorted by transaction ID, no ID twice |
| .. | dirty pages | `p` entries of 16 bytes, sorted by page ID, no page twice |

A **transaction entry** is one transaction that had written a record and had not yet written its commit or abort record when the tables were captured:

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | transaction ID | `u64`, at least 1 |
| 8..16 | first LSN | `u64`: its first record (decision 6) |
| 16..24 | last LSN | `u64`: its latest record; at least the first LSN |
| 24..32 | undo-next LSN | `u64`: the next of its records still to undo; equal to the last LSN unless it is rolling back, then the undo-next LSN of its latest CLR (0 when nothing is left to undo) |

A **dirty page entry** is one page whose in-memory copy is newer than the copy on disk:

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | page ID | `u64` ([page IDs](#size-classes-and-page-ids)) |
| 8..16 | recovery LSN | `u64`: the LSN of the batch that holds the first change since the page was last written: a multiple of 4096 (decision 18) |

The record's length is exactly `32 + 16 + 32t + 16p`, a multiple of 8. **Reading a checkpoint record** checks, besides the header: transaction ID and previous LSN 0; the begin LSN is a multiple of 4096 and below the record's LSN; the entries are sorted with no duplicates; every transaction ID is at least 1; first LSN ≤ last LSN, and the undo-next LSN is at most the last LSN; every page ID's size class is 12 to 31 and every recovery LSN is a multiple of 4096; the length is exact.

Why batch LSNs (decision 18, approved by the user on 2026-12-11): the log can only be read, checked, from a batch's LSN; a record's own LSN is usually inside a batch, and the start of that batch cannot be found from it. Starting at the batch's LSN reads a few records before the change, which redo skips by the page-LSN check.

**Where recovery starts** (DB 17 decision 7). Analysis reads from the checkpoint's begin LSN. Redo starts at the lowest recovery LSN in the dirty page table after analysis, or at the begin LSN if that is lower. Undo reads back as far as the oldest losing transaction's first LSN. The log therefore keeps every segment from the oldest of the begin LSN, the lowest recovery LSN and the oldest active transaction's first LSN (decision 6), as well as whatever the holds keep. With no checkpoint, recovery reads from the scan start, and a log written before DB 17 has no active transaction older than it.

### The control file (`wal-control/1`)

`wal/crossdb.walctl` says where reading the log starts, and holds the retention holds. It is never changed in place: each change writes a new file as `crossdb.walctl.new`, flushes it and renames it into place ([Creating files](#creating-files)).

| Bytes | Field | Value |
| -- | -- | -- |
| 0..32 | file prefix | magic `CDBWCTL1`, checksum `crc32c/1`, file version 1, header length `64 + 80h` |
| 32..40 | log ID | `u64`, the same as in every segment |
| 40..48 | segment size | `u64`, `S` |
| 48..56 | scan start | `u64`: the LSN of a batch from which the log can be read to its end; 0 for a new log |
| 56..60 | hold count | `u32`, `h`, at most 64 |
| 60..64 | reserved | zero |
| 64..64 + 80h | holds | `h` holds of 80 bytes, sorted by name |

A **hold** is:

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | LSN | `u64`: the oldest LSN its holder still needs |
| 8 | name length | `u8`, from 1 to 64 |
| 9..16 | reserved | zero |
| 16..80 | name | the name's bytes (ASCII letters, digits, `.`, `_` and `-`), zero-padded |

The scan start is moved forward when a batch is first flushed in a new segment, to that batch's LSN, so opening the log reads at most about one segment. DB 17 adds the checkpoint in version 2 of this file.

### The control file (`wal-control/2`)

Approved by the user on 2026-12-11 (DB 17 decisions 10 and 16; rule 14). Version 2 adds the latest checkpoint's LSN. CrossDB writes version 2 from DB 17 on. A version 1 file still opens, read as "no checkpoint", and is rewritten as version 2 by the next change to the control file. The version 1 golden files stay and are still read.

| Bytes | Field | Value |
| -- | -- | -- |
| 0..32 | file prefix | magic `CDBWCTL1`, checksum `crc32c/1`, file version 2, header length `80 + 80h` |
| 32..40 | log ID | `u64`, as in version 1 |
| 40..48 | segment size | `u64`, `S` |
| 48..56 | scan start | `u64`, as in version 1 |
| 56..60 | hold count | `u32`, `h`, at most 64 |
| 60..64 | reserved | zero |
| 64..72 | checkpoint LSN | `u64`: the LSN of the latest complete [checkpoint record](#checkpoint-records-db-17); 0 when there is none |
| 72..80 | reserved | zero |
| 80..80 + 80h | holds | `h` holds of 80 bytes, as in version 1, sorted by name |

A non-zero checkpoint LSN must name a valid kind-5 record at or after the start of the oldest kept segment; otherwise opening fails with `CheckpointMissing` (decision 11). The control file is written only after the checkpoint record is flushed, so a crash between the two leaves the previous checkpoint in place.

### Retention holds

A **retention hold** keeps the log from a given LSN onward for a named holder: a CDC consumer, a backup, a replica (decision 10). Setting and releasing a hold rewrite the control file before they return. Moving a hold forward is kept in memory and written with the next control-file change: a hold on disk that is older than in memory only keeps more log.

A segment may be recycled once its whole range is before the scan start and before every hold, and, from DB 17, before what the latest checkpoint keeps: the oldest of its begin LSN, its lowest recovery LSN and its oldest active transaction's first LSN ([Where recovery starts](#checkpoint-records-db-17)). A recycled segment's header is rewritten in the newest version (`wal-segment/3` from DB 18). At most 2 segments are kept ahead of the one being written (the next one and one spare); a segment no longer needed beyond that is deleted, and the `wal/` folder flushed (decision 31).

A hold **keeps** the whole segments from its own LSN up to the oldest of the scan start and every other hold. When that count first exceeds the WAL option `hold_blocking_segments` (default 16, decision 27), the `wal.hold_blocking` event is emitted (WARN); it is emitted again only after the count has fallen back under the limit (decision 32). The **archive hook** is told when a segment is complete (the flushed LSN has passed its end), with its file name; a holder that copies segments (backups, DB 112) keeps a hold until its copy is done.

### Opening and reading the log

**Opening** (decision 19):

1. Read the control file, and check every segment's header against it (log ID, segment size, start LSN against the name).
2. Read batches from the scan start, in order. A batch is accepted if its LSN is its position, its length fits, its checksum matches, its previous checksum is the checksum of the batch accepted before it, its padding is zero, and every record in it is valid ([Reading a record](#opening-and-reading-the-log), below).
3. The first batch that is not accepted is the **end of the log** (the torn tail, if a crash cut a write short). Zero the rest of its segment and flush it. The next batch is written there, naming the last accepted batch's checksum.

**Reading a record** checks: the kind is 1 to 4, or 5 in a batch that starts in a `wal-segment/2` or later segment ([Reading a checkpoint record](#checkpoint-records-db-17)); the record version is 1; reserved bytes are zero; the transaction ID is at least 1; the record length is a multiple of 8, at least 32, and fits in its batch; for a change or CLR, the page ID's size class is 12 to 31, the page type is `ROW` (or `BTREE`, `LOCATOR`, `ALLOC` or `ANCHOR` in a batch that starts in a `wal-segment/3` segment), and the record's length is exact. For `ROW`: the operation is 1 to 4, the lengths match the operation (format: slot 0 and both lengths 0; insert: old 0, new at least 8; delete: new 0, old at least 8; replace: both at least 8), and each tuple's own header is valid ([ROW pages](#row-pages-page-row1)). For `BTREE`: the operation is 1 to 5; format has slot 0, no old bytes and a valid node header; insert has only an entry in the new bytes, delete only in the old; replace has two entries with the same key; rewrite has slot 0 and both lengths `page_len − 72`. For `ALLOC`: the operation is 1 to 3, both lengths are 0, and format has slot 0. For `LOCATOR`: the size class is 16; the operation is 1 to 3; format has slot 0, no old bytes and 16 new bytes whose level is 0 to 2 and whose reserved bytes are zero; set has 8 old and 8 new bytes; clear has 8 old bytes and none new; set and clear name a slot below 8,180. For `ANCHOR`: the page is `12:1`; the operation is 1 or 2; format has slot 0 and both lengths 0; set field has a slot from 0 to 3 and 8 old and 8 new bytes. A reader rejects a record with the field and its byte offset, and never panics.

A **log reader** starts at any batch's LSN (the scan start, a hold's batch, or later a checkpoint) and returns the records in order, checking each batch as above. Undo follows a transaction's previous-LSN chain backward and reads each record directly by its LSN; those bytes are before the flushed LSN and were checked when they were read forward or written. The decoders' fuzz targets are machinery, in JAM-1034 (rule 22).

### Golden files

Under `crossdb/crates/crossdb-wal/golden/`:

| Directory | Files |
| -- | -- |
| `wal-segment/v1/` | two segments of a log with `S` = 64 KiB (the smallest size, so the files stay small): batches with every record kind and `ROW` operation, a batch that spans from the first segment into the second, and padding |
| `wal-control/v1/` | a control file with no holds; a control file with two holds |
| `wal-segment/v2/` | DB 17: two segments of a log with `S` = 64 KiB, with the records of version 1 and checkpoint records: one with no transactions or pages, and one with active transactions (one rolling back) and dirty pages |
| `wal-control/v2/` | DB 17: a control file with no checkpoint and no holds; one with a checkpoint LSN and two holds |
| `wal-segment/v3/` | DB 18: two segments of a log with `S` = 64 KiB, with the records of version 2 and changes to `BTREE` pages: every operation, in records and CLRs |

`crossdb-golden` decodes each one and compares it with the examples in `crossdb-wal`, and the writer's tests check it still writes the same bytes.

## Spill files (DB 14)

The buffer manager (DB 14) keeps pages in memory under a byte budget. Two kinds of page may not be written to the data files when the budget is full, so they go to **spill files** instead:

- **private pages**: the pages that the one write transaction changed and has not committed. Under no-steal (DB 28a) they never reach the data files before the commit. The WAL already holds their changes, so a spill file is not needed for recovery;
- **old versions**: committed versions of a page that are older than its current version and still needed by a reader's snapshot (DB 28a). The data file holds only the current version.

A spill file is scratch space for one open engine. It is never read after the engine closes or crashes: the whole `spill/` directory is emptied when the data directory is opened and when it is closed. Because it is still an on-disk format, it is specified, versioned and has golden files (rule 14; DB 14 decision 10, approved by the user on 2026-12-11).

### Spill file (`spill/1`)

Spill files are in the `spill/` subdirectory of the data directory, which DB 17a's directory lock covers. There is one file per owner and size class:

| File | Kind | Owner | Holds |
| -- | -- | -- | -- |
| `spill/txn-<t>.<n>` | 1 | `t`, the write transaction's ID | that transaction's private pages of size class `n` |
| `spill/versions.<n>` | 2 | 0 | old versions of pages of size class `n` |

`<t>` and `<n>` are written in decimal, for example `spill/txn-4097.16`. A transaction's file is deleted when it commits or rolls back.

| Bytes | Field | Value |
| -- | -- | -- |
| 0..32 | file prefix | magic `CDBSPIL1`, checksum `crc32c/1`, file version 1, header length 48 ([File prefix](#file-prefix)) |
| 32 | size class | `u8`, `n`, the same as in the file's name |
| 33 | kind | `u8`: 1 for private pages, 2 for old versions |
| 34..40 | reserved | zero |
| 40..48 | owner | `u64`: the transaction ID for kind 1; 0 for kind 2 |
| 48..4096 | padding | zero |
| 4096 + i × 2^n.. | slot `i` | `2^n` bytes |

As in a [data file](#data-files-data-file1), the header is padded to 4 KiB, so every slot starts on a 4 KiB boundary.

**Slots.** Each slot holds one page exactly as it would be written in place: a sealed page of its page type (for version 1, [`page-row/1`](#row-pages-page-row1)), with its page ID and page LSN. A page that does not exist (a version from before the page was formatted) is never spilled. Which slot holds which page and version is kept in memory only; the file has no index. A freed slot is reused by the next spill to that file. A slot that was never written reads as zeros.

**Reading a slot back** runs the checks in [Reading a page](#reading-a-page) for the page ID the slot was written for: the page prefix, the checksum, the page ID and the size class. A failed check fails the operation that read it with the page's error. A spill file has no doublewrite copy and no quarantine: it is not kept, so there is nothing to repair.

**Creating a file.** A spill file is created directly, not through `<name>.new`: a file torn by a crash is deleted with the rest of `spill/` at the next open. The header is written when the file is created; the file is not flushed, because it is never read after a crash.

### Golden files

Under `crossdb/crates/crossdb-buffer/golden/spill/v1/`: a kind-1 file of class 16 (owner 4097) holding two private pages, and a kind-2 file of class 16 holding two versions of the same page. `crossdb-golden` decodes each one and compares it with the examples in `crossdb-buffer`, and the writer's tests check it still writes the same bytes.

## Version records (DB 28)

DB 28 (MVCC) keeps the row versions that older snapshots read. A commit that changes a page while a snapshot still needs the page's old version keeps either **row undo** (one record per changed slot) or a **page copy** of the whole old page: a page copy when the page did not exist before the commit, or when the commit's records for the page would pass half the page's size (DB 28 decision 11). Page copies are pages and use the page formats above, spilled in [`spill/1`](#spill-file-spill1) kind 2 like any old version.

In DB 28 a version record lives in memory only and is never logged or written to a file (DB 28 decision 8). Its layout is fixed now because DB 32 persists exactly these bytes (DB 28 decision 17), so it is specified, versioned and has golden files (rule 14).

### Version record (`version-record/1`)

One record is one row version: the tuple a slot held just before commit `seq` replaced it. All integers are little-endian.

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | seq | `u64`: the commit sequence number of the commit that replaced this version |
| 8..16 | page | `u64`: the page ID, as stored in a [page header](#common-page-header); its class bits must name a class |
| 16..20 | slot | `u32`: the slot number |
| 20 | kind | `u8`: 1 = before-image (the slot held `tuple`), 2 = absent (the slot held no live tuple) |
| 21..25 | len | `u32`: the tuple's length; 0 for kind 2 |
| 25..25 + len | tuple | kind 1: the whole tuple, header included, as in [`ROW` pages](#row-pages-page-row1), with its has-older-versions flag (bit 0) clear |
| 25 + len..29 + len | checksum | `crc32c/1` of bytes `0..25 + len` |

A record is 29 bytes plus its tuple. The link to the next older version of the same slot is not part of the record; it is kept in memory.

**Reading a record** fails, naming the field and its offset, when: the bytes are shorter than 29, or than 29 + `len`; there are bytes after the checksum; the checksum does not match; the page ID's class bits name no class; `kind` is neither 1 nor 2; a kind-1 tuple is not a valid `ROW` tuple or has its has-older-versions flag set; or a kind-2 record has `len` other than 0.

**Which version a snapshot reads.** A snapshot pinned at commit `n` sees commits up to `n`. For a slot, it reads the record with the smallest `seq` above `n` among those the page's newer versions do not already cover; with none, it reads the slot from the page. Records with `seq` at or below the oldest pinned snapshot are freed at once (inline GC), and a background pruner frees the records no pinned snapshot reads, including those between two snapshots (DB 28 decision 12).

**The has-older-versions flag** (bit 0 of a tuple's flags) marks a live tuple whose slot has row versions. It is a hint for readers of the current page: a clear flag means the slot has no older version. It is never logged: the engine clears it in every tuple it logs or returns, the WAL's old-image checks ignore it, and it is cleared on every tuple when a page is read from its data file, because the row versions do not survive a restart.

### Version record (`version-record/2`)

DB 18 keeps row undo for `BTREE` nodes too (DB 18 decisions 91, 93 and 94). Version 2 adds two record kinds for a node's entries; kinds 1 and 2 keep version 1's layout exactly, so every version 1 record is a valid version 2 record. A node's entries are named by their whole key, because a node's slots shift on every insert and delete. All integers are little-endian.

| Bytes | Field | Value |
| -- | -- | -- |
| 0..8 | seq | `u64`: the commit sequence number of the commit that replaced this version |
| 8..16 | page | `u64`: the page ID, as stored in a [page header](#common-page-header); its class bits must name a class |
| 16..20 | slot or key length | kinds 1 and 2: `u32`, the slot number; kinds 3 and 4: `u32`, the key's length k |
| 20 | kind | `u8`: 1 = before-image of a `ROW` slot, 2 = the slot held no live tuple, 3 = before-image of a `BTREE` entry (the node held `key` with `value`), 4 = the node held no entry with `key` |
| 21..25 | len | `u32`: kind 1: the tuple's length; kind 3: the value's length; 0 for kinds 2 and 4 |
| 25.. | body | kind 1: the tuple, as in version 1; kind 2: nothing; kind 3: the key's k bytes, then the value's `len` bytes; kind 4: the key's k bytes |
| end − 4..end | checksum | `crc32c/1` of every byte before it |

A record is 29 bytes plus its tuple (kind 1), or 29 bytes plus its key and value (kinds 3 and 4).

**Reading a record** fails, naming the field and its offset, for every reason version 1 gives, and also when: `kind` is not 1 to 4; the bytes are not exactly 29 + k + `len` long for kinds 3 and 4; or a kind-4 record has `len` other than 0. A kind-3 or kind-4 key and a kind-3 value are bytes the reader does not check further: the node they came from checked them.

**Which entries get records.** A commit that changes a `BTREE` node while a snapshot still needs the node's old version compares the node's old and new versions. It keeps row undo only when their shape is the same: the node kind and level, the leaf kind, both fences, both sibling links, the first child and the codec (0, uncompressed), for leaves and inner nodes alike. Then each key the commit added gets a kind-4 record, and each key it removed or whose value it changed gets a kind-3 record of the old value. A node whose shape changed (a format, split, merge, redistribution or root change) keeps a page copy, as does a node whose records would pass half the page (DB 28 decision 11).

**Which version a snapshot reads** follows version 1's rule, per key instead of per slot. A snapshot rebuilds a node from its base version: it removes the key of each record it reads and, for a kind-3 record, puts the key back with the value. The rebuilt node has the base version's shape and page LSN. Its entries are in key order and compacted, so its layout may differ from the node it replaces.

### Golden files

Under `crossdb/crates/crossdb-mvcc/golden/version-record/v1/`: `before-image.vr` (commit 42, page 7 of class 12, slot 3, a 15-byte body), `absent.vr` (commit 43, the same page, slot 4) and `empty-body.vr` (commit 2^64 − 2, the last page of class 31, slot 2^32 − 1, an empty body). `crossdb-golden` decodes each one, compares it with the examples in `crossdb-mvcc`, and checks that the encoder still writes the same bytes.

Under `crossdb/crates/crossdb-mvcc/golden/version-record/v2/`: version 1's three files, byte for byte (each is a valid version 2 record); `entry-before-image.vr` (commit 44, page 9 of class 14, a 10-byte key and a 20-byte value) and `entry-absent.vr` (commit 45, the same page, a 10-byte key). `crossdb-golden` decodes every file of both directories with the version 2 reader.

## Executor spill files (DB 41)

The executor (DB 41) runs each query's memory-hungry operators (hash join, hash aggregation, sort, window and MATCH_RECOGNIZE partitions) under a memory grant. When an operator's grant runs out, it writes batches of rows to **executor spill files** and reads them back later: the hash join and aggregation by radix partition, the sort as sorted runs (DB 41 decisions 18 and 19). Like the buffer manager's [spill files](#spill-files-db-14), they are scratch space: never read after the query ends, deleted when it ends however it ends (finished, failed or cancelled), and deleted with the rest of `spill/` when the data directory is opened or closed. Because they are on disk, they are specified, versioned and have golden files (rule 14; DB 41 decisions 7 and 27, approved by the user on 2026-12-11).

### Executor spill file (`exec-spill/1`)

A query's files are `spill/query-<q>.<n>`, where `<q>` is the query's ID and `<n>` numbers the query's files from 0, both in decimal, for example `spill/query-17.3`. A file holds batches of one fixed list of column types, which the operator that wrote it knows; the file does not record the types, only their count. All integers are little-endian.

**Header** (48 bytes):

| Bytes | Field | Value |
| -- | -- | -- |
| 0..32 | file prefix | magic `CDBXSPL1`, checksum `crc32c/1`, file version 1, header length 48 ([File prefix](#file-prefix)) |
| 32..40 | query | `u64`, `q`, the same as in the file's name |
| 40..44 | file | `u32`, `n`, the same as in the file's name |
| 44..48 | columns | `u32`: the number of columns of every block |

Then zero or more **blocks**, one batch each, until the end of the file. A block holds only the batch's live rows, in order.

**Block header** (24 bytes):

| Bytes | Field | Value |
| -- | -- | -- |
| 0..4 | rows | `u32`: from 1 to 2048 (the executor's vector size) |
| 4..8 | columns | `u32`: the same as the file header's |
| 8..16 | body length | `u64`: the body's length in bytes |
| 16..20 | checksum | `u32`: `crc32c/1` of the body |
| 20..24 | reserved | zero |

**Block body.** For each column in order:

1. its **kind** (`u8`), the physical layout of the column's type (table below);
2. its **validity bitmask**: `⌈rows / 64⌉` `u64` words; bit `i % 64` of word `i / 64` is 1 when row `i` is not NULL. Bits past the last row are zero;
3. its **values**, one per row, NULL rows included (a NULL row holds the type's zero value), in the layout of its kind.

| Kind | Types | Values |
| -- | -- | -- |
| 1 | `BOOLEAN` | one byte per row, 0 or 1 |
| 2, 3, 4, 5 | `INT8`, `INT16`, `INT32`, `INT64` | `i8`, `i16`, `i32`, `i64` per row |
| 6, 7, 8, 9 | `UINT8`, `UINT16`, `UINT32`, `UINT64` | `u8`, `u16`, `u32`, `u64` per row |
| 10, 11, 12 | `FLOAT16`, `FLOAT32`, `FLOAT64` | the IEEE 754 binary16, binary32, binary64 bits per row |
| 13 | `DATE` | `i32` days per row, as in [Values](#values) |
| 14 | `TIME` | `i64` ticks per row, as in [Values](#values) |
| 15 | `TIMETZ` | all rows' `i64` ticks, then all rows' `i16` offsets in minutes |
| 16 | `TIMESTAMP` | `i64` ticks per row, as in [Values](#values) |
| 17 | `TIMESTAMPTZ` | all rows' `i64` UTC ticks, then all rows' `i16` offsets in minutes |
| 18 | `INTERVAL YEAR TO MONTH` | `i32` months per row |
| 19 | `INTERVAL DAY TO SECOND` | `i64` ticks per row |
| 20 | `UUID` | 16 bytes per row |
| 21 | every other type | 16-byte **views**, one per row, then the data length (`u64`) and the data |
| 22 | `NODE`, `EDGE` | `u32` per row: an index into the block's element table |

A **view** (kind 21) is the value's length `len` (`u32`), then:

- when `len` ≤ 12, the value's bytes, then zeros up to 16 bytes;
- otherwise the value's first 4 bytes, 4 zero bytes, and the value's offset (`u32`) into the column's data.

A column's data is the bytes of its values longer than 12 bytes, each once, in row order. The bytes of a value are: UTF-8 for `TEXT`; the bytes themselves for `BINARY`; for `PATH`, one `u32` element-table index per element; for every other type, the value's [`row-key/1`](#row-key1) encoding as a one-column ascending key.

**Element table.** After the last column: the number of graph elements (`u32`), then each element as its graph (`u64`), label (`u32`), key length (`u32`) and key bytes. Each element appears once. A `NODE`, `EDGE` or `PATH` value refers to elements by their index in this table, from 0.

**Reading a block** fails with CQ-EXEC-0004 (the spill file is damaged) when: the header's prefix, version or length is wrong, or its column count differs from the operator's; a block header ends early or its reserved bytes are not zero; its column count differs from the file's; its row count is 0 or above 2048; its body length is above 2^31 or runs past the end of the file; the checksum does not match; a column's kind is not the kind of the operator's column type; a validity bitmask has bits past its rows; a `BOOLEAN` byte is not 0 or 1; an inline view has nonzero bytes past its length; a long view's offset and length run past its column's data, or its prefix differs from the data's first 4 bytes, or its middle 4 bytes are not zero; an element is repeated; a non-NULL element index is past the element table; or the body has bytes after its element table. No other version and no other magic is read (DB 41 decision 7).

**Writing.** A file is created directly with its header (not through `<name>.new`), and blocks are appended. It is not flushed to stable storage: it is never read after a crash. An empty batch writes no block. A file being written when its query ends, and every finished file, is deleted when its query ends.

### Golden files

Under `crossdb/crates/crossdb-exec/golden/exec-spill/v1/`:

- `header-only.xspl`: query 1, file 0, three columns, no blocks;
- `mixed.xspl`: query 9, file 3, one block of 80 live rows (100 written, every fifth row filtered out) of `INT32`, `TEXT` (some NULL, all longer than 12 bytes), `DECIMAL(10,2)`, `TIMESTAMPTZ`, `NODE` (three elements) and `BOOLEAN`;
- `all-kinds.xspl`: query 2^64 − 1, file 2^32 − 1, one column of each of the 22 kinds, two blocks: one of three rows (the middle one NULL in every column), one of one row.

`crossdb-golden` decodes each one, compares its rows with the examples in `crossdb-exec`, and checks that the encoder still writes the same bytes.
