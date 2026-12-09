# Spike: code-point lookup tables (JAM-942)

Rule 18 spike for DB 24 ([JAM-751](https://linear.app/jgodowns/issue/JAM-751)): how `crossdb-unicode` stores per-code-point properties. Lane 3. Proof: [`docs/proof/JAM-942.md`](../proof/JAM-942.md).

> **Status:** the measured results and the recommendation are pending the GitHub run of `.github/workflows/unicode-rivals.yml`. Every section below that does not depend on them is complete.

## Question and decision rule

`crossdb-unicode` looks up properties of every code point it touches: segmentation classes, case mappings, normalization data and collation elements. The spike decides how those per-code-point tables are laid out: our own from-scratch implementation of the best proven design, or a new design of our own.

- **Primary metric** (user-approved 2026-12-08, mode chosen 2026-12-09): property lookups per second over the 64 MiB mixed-script corpus, single thread, over UTF-8 text with decoding included.
- **Secondary metrics:** the same over decoded code points; each property on its own; the ASCII-heavy, uniform-assigned and single-script workloads; table size in bytes.
- **Decision rule** (CLAUDE.md rule 18): a new design is recommended only if, with all correctness tests passing, it beats the proven design by at least 10% on the primary metric and the 99% confidence intervals across the 10 runs do not overlap. The user decides either way.

## Baseline (rule 18 step 1)

The proven design is ICU's **CodePointTrie** (`UCPTrie`), and the rivals are its two maintained implementations:

- **ICU4C 79.1** (tag `release-79.1`, commit `ddc6b66926bfac6036144ca9902992a0d6d50af9`: Unicode 18, CLDR 49, the data `crossdb-unicode` pins). ICU is the Unicode Consortium's own library. CodePointTrie is the structure ICU uses for its character properties; ICU's design notes describe it as the successor of UTrie2 with a "fast" type that reads every BMP code point with one index and one data load, and a "small" type that does so only below U+1000 ([ICU Code Point Tries](https://icu.unicode.org/design/struct/utrie); `icu4c/source/common/unicode/ucptrie.h:127-135`, `:361`, `:373`, `:558-567` at the pinned commit).
- **ICU4X 2.4** (`icu_collections` 2.4.0): the Consortium's Rust implementation of the same format (`CodePointTrieHeader` "based on a stable serialized form", `icu_collections-2.4.0/src/codepointtrie/cptrie.rs:181-216`).

The baseline is the faster of the two on each row. Both read tries that **ICU4C's own builder** (`umutablecptrie_buildImmutable`) built from **our property values**, so every design answers exactly the same question; ICU4X reads the very arrays ICU4C built, so the two rivals differ only in their lookup code. ICU4C's public property API (`u_getIntPropertyValue`) on ICU's own data is measured as context only.

Our from-scratch implementation of the same layout is `crossdb/testing/crossdb-unicode-tables/src/designs/cptrie.rs`, in both types. Differences from ICU's, by design of the prototype: 32-bit index entries (ICU's are 16-bit) and no overlap of index blocks, so our tries are larger; the rivals' sizes come from `ucptrie_toBinary`.

## Workload

- **Properties** (rule 18 step 1; user-approved 2026-12-09), built from the pinned Unicode 18.0.0 data by `crossdb-unicode-tables/src/props.rs`: Grapheme_Cluster_Break, Word_Break, Sentence_Break, Indic_Conjunct_Break, Extended_Pictographic (8-bit); a case-mapping record index (16-bit); Canonical_Combining_Class (8-bit); a decomposition index (16-bit); NFC/NFD/NFKC/NFKD quick-check flags (8-bit); the DUCET primary or expansion index (32-bit). Each is reported on its own and all ten together ("combined").
- **Corpora** (`crossdb-unicode-tables/src/corpus.rs`, generator version 1, seed `0x4A414D393432`): sentences built from CLDR 49 exemplar characters.
  - **mixed** (primary): every sentence from one of the 100 locales CLDR 49 rates "modern" (`common/properties/coverageLevels.txt`), chosen with equal probability; 64 MiB.
  - **ascii-heavy**: 9 sentences in 10 from `en`; 64 MiB.
  - **uniform-assigned**: code points drawn uniformly from every assigned code point; 64 MiB.
  - **single-script**: one locale's sentences, for 16 scripts (Latin, Cyrillic, Greek, Arabic, Hebrew, Devanagari, Bengali, Tamil, Thai, Han, Japanese, Hangul, Ethiopic, Georgian, Armenian, Khmer); 64 MiB each.
- The Simulation module has no text generator yet, so the Simulation-data workload was dropped (user-approved 2026-12-09).

## Method

- **Harness:** `benchmarks/crossdb-unicode-rivals` (outside the std-only workspace; test-only). One process holds every design and both rivals, and runs every case interleaved round by round with `crossdb_bench::prims::run` (`crossdb/testing/crossdb-bench/src/prims.rs:126`), pinned to one CPU.
- **Correctness before timing:** every ICU4C trie is checked against the values for all 1,114,112 code points (`src/main.rs`, `icu_tries`); every fold of every corpus, in both modes, is checked equal to the flat array's before it is timed. CrossDB's designs are checked for every code point by `crossdb-unicode-tables/tests/differential.rs`.
- **Builds:** ICU4C and the shim with clang -O3 -march=native (its strongest build for the machine); the harness, CrossDB's designs and ICU4X for the baseline CPU of their target, as CrossDB ships.
- **Repeats:** 10 processes per architecture. Each case's value in a process is the median of 7 rounds; the result is the mean of the 10 process medians with a Student-t 99% confidence interval (`src/summarize.rs`).
- **Where:** GitHub-hosted runners (user-approved 2026-12-09), the 10 processes as 10 parallel jobs per architecture: `ubuntu-latest` (x86-64) and `ubuntu-24.04-arm` (Arm). Each job builds ICU4C on its own VM and records its CPU model in the raw data.

## Assumptions of the baseline (rule 18 step 2)

| ICU's CodePointTrie assumes | For `crossdb-unicode` |
| -- | -- |
| One trie per property, looked up independently | False for us: segmentation, normalization and collation read several properties of the same code point in one pass. Exploited by the combined record. |
| A general input form: code points, UTF-16 or UTF-8 | Unneeded: CrossDB stores text as UTF-8 only. Exploited by the UTF-8-driven design. |
| Any input, including ill-formed sequences, which map to the error value | Unneeded on the hot path: text reaching the tables was validated as UTF-8 when it entered the engine (`&str`). |
| Size matters as much as speed (ICU ships in phones and browsers; the small type exists for that) | Partly false: one copy per process, a few hundred KB either way; speed is the primary metric, size secondary. |
| Lookups arrive one at a time, at random | False for bulk text: lookups of a run of text are independent and in order. Exploited by the SIMD batches (conjecture B) and the block cache (conjecture A). |
| BMP-heavy text: the fast type's single-level path covers U+0000 to U+FFFF | True for the corpora (only the uniform workload is supplementary-heavy). |

## Candidates (rule 18 step 3)

Behind one interface (`Table`, `Design` in `crossdb-unicode-tables/src/designs/mod.rs`):

1. **Tuned multi-stage** (`multistage.rs`): the classic two- or three-stage table, with the block sizes the builder finds smallest per property, an ASCII array and a high cutoff.
2. **Combined record** (`record.rs`): one tuned table maps each code point to a deduplicated 12-byte record holding all ten properties.
3. **UTF-8-driven** (`utf8.rs`): the table's shape follows UTF-8's; the bytes index the table directly and a code point is never assembled; 2-byte sequences get a direct table. *Prior art exists* (see below): ICU's UTrie2 and Go's `x/text` tries also look up from UTF-8 bytes.
4. **Conjecture A, block cache** (`multistage.rs`, `BlockCached`). **Not verified.** Confidence: low. Text comes in runs of one script, so consecutive code points often share a block; caching the last stage-1 result skips that load. Falsified if its hit rate on the mixed corpus is under about 80%, or if it is not faster than the same table without the cache.
5. **Conjecture B, SIMD batches** (`simd.rs`, `SimdBatched`). **Not verified.** Confidence: low. A batch of code points goes through each stage together with the CPU's gather instruction (`crossdb_prims::simd::gather`, DB 4's checked API). Falsified if it is slower than scalar loads.

The limits (rule 17):

- **limit: read**: decoding the UTF-8 (or reading the decoded code points) and summing them, with no table.
- **flat (limit)**: one array of 1,114,112 entries per property, indexed by code point: one dependent load per lookup, no index.

## Bounds (rule 18 step 4)

- **Gather throughput.** uops.info measures `VPGATHERDD ymm` (8 lanes) on Meteor Lake-P at a reciprocal throughput of 3.03 cycles, 8 load-port µops (`8*p23A`), latency up to 30 cycles; on Alder Lake-P 3.04 cycles; on Meteor Lake-E 20.96 cycles ([uops.info](https://uops.info/html-instr/VPGATHERDD_YMM_VSIB_YMM_YMM.html); measured by uops.info's tool on its machines; the page does not state the unit, cycles assumed). One load per lane means a gather does not reduce the number of loads, only how they are issued; this is why conjecture B's confidence is low. The CPU models of GitHub's runners are recorded with the results.
- **flat (limit) is a bound only when its loads hit the cache.** Its ten tables are 7 × 1,114,112 B + 2 × 2,228,224 B + 4,456,448 B = 16,711,680 B (about 16.7 MB), far larger than one core's L2 (2 MiB per core on the development machine as `lscpu` reports it under WSL; the runners' are recorded with the results). A quick 1 MiB run on the development machine (not part of the results) had it slowest of all designs. The report gives each design's gap to it as approved, and states that it is not a ceiling on this workload.
- **limit: read** is a true lower bound on time for the same decoding: every design does at least that work.

## Results

Pending the GitHub run (`unicode-rivals` workflow). The summary (`summary-x86-64.md`, `summary-arm64.md`) will be copied into `docs/proof/media/JAM-942/`.

Already measured on the full 64 MiB mixed corpus (development machine, deterministic: a property of the corpus, not a timing): **the block cache's hit rate is 0.7897**, under conjecture A's 80% threshold, so conjecture A fails its first falsification test.

## Prior-art search

| Query | Sources | Finding |
| -- | -- | -- |
| Unicode property lookup from UTF-8 bytes without decoding, trie | [ICU Code Point Tries](https://icu.unicode.org/design/struct/utrie); Go [`x/text` tries](https://go.googlesource.com/text/+/refs/tags/v0.3.1/unicode/bidi/prop.go); [foliojs/unicode-trie](https://www.github.com/foliojs/unicode-trie) | ICU's UTrie2 (2008) was designed for UTF-8 lookup without assembling code points, with a special 2-byte index; CodePointTrie keeps `UCPTRIE_FAST_U8_NEXT`. Go's generated tries look up from UTF-8 bytes and return the width. Candidate 3 is not new; what it changes is fusing that with the fold and a direct 2-byte table. |
| ICU `UCPTRIE_FAST_U8_NEXT` | `ucptrie.h` at the pinned commit (line 454) | ICU4C's own UTF-8 macro for fast tries; the shim uses it for ICU4C's fast rows. |
| SIMD gather for Unicode property tables | [Keiser and Lemire, UTF-8 validation](https://arxiv.org/pdf/2010.03090); [Langdale and Lemire, simdjson](https://arxiv.org/pdf/1902.08318) | Byte classification with in-register shuffles (`vpshufb`) is the established SIMD technique; no published use of hardware gathers for full Unicode property tables was found. Conjecture B stays a conjecture. |
| `VPGATHERDD` cost on recent Intel cores | [uops.info](https://uops.info/html-instr/VPGATHERDD_YMM_VSIB_YMM_YMM.html) | See Bounds. |
| Caching the last block of a multi-stage table | (no source found) | No published precedent found for conjecture A. |

## Rule 19

`crossdb-unicode` is Unicode code, so rule 19 applies to what DB 24 ships. This spike changes how the tables are stored, never what they answer: every design is checked against the values built from the UCD for all 1,114,112 code points, and the rivals against the same values. The official conformance suites (`NormalizationTest.txt`, the break tests, `CollationTest`), the nightly fuzzing and the independent review apply to DB 24's code built on the chosen design, not to the prototypes, which never ship.

## Limitations

- GitHub's runners are shared VMs; the 10 processes of an architecture may run on different CPU models. Each process records its model; differences widen the confidence intervals. The comparisons between designs come from inside each process (interleaved), so they are less affected than the absolute times.
- The development machine runs Linux under WSL2: pinning fixes a virtual CPU, not which physical core (P or E) Windows runs it on. Only the deterministic hit rate above comes from it.
- Conjecture B tests the hardware gather only where `crossdb_prims::simd::gather` uses it: 4- and 8-byte elements on AVX2 and AVX-512 (`crossdb/crates/crossdb-prims/src/simd/gather.rs:1-3`). Its stage-1 index gathers and its 32-bit DUCET table use `vpgatherdd`; its eight 8- and 16-bit data tables, and every gather on Arm (NEON has no gather instruction in prims), load one value at a time. A wider data element (32-bit for every property) would put every load through the instruction at four times the data size; that variant was not built.
- Our CodePointTrie prototype is larger than ICU's (32-bit index, no index-block overlap); a production version would close that.

## Recommendation

Pending the results.
