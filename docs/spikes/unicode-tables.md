# Spike: code-point lookup tables (JAM-942)

Rule 18 spike for DB 24 ([JAM-751](https://linear.app/jgodowns/issue/JAM-751)): how `crossdb-unicode` stores per-code-point properties. Lane 3. Proof: [`docs/proof/JAM-942.md`](../proof/JAM-942.md).

> **Status:** complete. Run [48354803789](https://github.com/JesterXane/crossdock/actions/runs/48354803789) of `.github/workflows/unicode-rivals.yml`, 2026-12-09. **Decision (the user, 2026-12-09): adopt the combined record.**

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

- **Harness:** `benchmarks/crossdb-unicode-rivals` (outside the std-only workspace; test-only). One process holds every design and both rivals, and times every case on DB 9's runner (`crossdb_bench::harness::runner::run`), pinned to one CPU: each case is warmed up until its last 5 round means lie within 2% of their median (at least 200 ms, at most 5 s; a result that hits the cap is marked not steady), then the rounds run every case once each, in an order shuffled with a seed recorded in the raw data, and the clock's own read cost is subtracted. The spike's protocol is kept: 7 rounds per process, each targeting 4 ms (a 64 MiB pass is longer, so one pass per round). **The numbers in this report were not measured this way.** They come from run 48354803789 at commit `ba304e6`, when the harness timed with DB 4's interleaved loop (`crossdb_bench::prims::run` at that commit: a calibration pass, then 7 rounds of every case in a rotating fixed order, no warm-up to steady state and no clock-overhead subtraction). DB 9 (JAM-736) then replaced that loop, and the user chose to move the harness to DB 9's runner (commit `8773336`). The rerun on it (run 48388899215) was cancelled by the user on 2026-12-09, after rule 20 deferred optimization work to the end of the project, so the results have not been reproduced with DB 9's runner.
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

Run [48354803789](https://github.com/JesterXane/crossdock/actions/runs/48354803789), 2026-12-09: 20 jobs, every one successful. The raw lines and the summaries are in `docs/proof/media/JAM-942/` (`raw-*.txt`, `summary-*.md`, `chart-*.png`).

The summaries in the run's own artifact were made by the `summarize` of the commit the run used. That version cut design names at the first space, so it merged the two variants of each design into one row. The summaries in the proof media were regenerated from the same raw lines with the fixed `summarize` (`benchmarks/crossdb-unicode-rivals/src/summarize.rs`, function `field`). No measurement was repeated or changed.

**Machines.** Each job recorded its CPU model:

| Arch | Runs | CPU models |
| -- | -- | -- |
| x86-64 | 10 | AMD EPYC 7763 (runs 1, 7, 8), EPYC 9V74 (2, 5, 6, 10), EPYC 9V45 (4), Intel Xeon 6975P-C (3), Xeon Platinum 8370C (9) |
| Arm | 10 | Neoverse-V3 (runs 1, 3), Neoverse-N2 (the other 8) |

The x86 runs span five CPU models, which widens every x86 interval (see Limitations).

### Primary metric: UTF-8 text, mixed corpus, all ten properties

Million code points per second, mean of the 10 process medians, with the 99% interval of the time per pass converted to a rate.

| Design | x86-64 | Arm |
| -- | --: | --: |
| limit: read | 451.7 | 506.2 |
| **combined record** | **194.5** | **244.7** |
| UTF-8-driven | 188.7 | 173.5 |
| flat (limit) | 202.3 | 221.9 |
| ICU4X fast (rival) | 164.9 | 184.4 |
| ICU4C fast (rival) | 124.9 | 129.1 |
| block cache (conjecture A) | 122.3 | 120.3 |
| CodePointTrie fast (proven) | 117.6 | 126.9 |
| ICU4X small (rival) | 114.0 | 126.1 |
| CodePointTrie small (proven) | 104.9 | 112.1 |
| ICU4C small (rival) | 103.1 | 107.3 |
| multi-stage tuned | 93.0 | 79.9 |
| SIMD batches (conjecture B) | 71.3 | 82.7 |

**Rule 18's test** (each design's own 99% interval of time per pass, summary column `rule 18`):

| Candidate | vs proven (CodePointTrie fast), x86-64 | Arm | vs ICU4X fast, x86-64 | Arm |
| -- | -- | -- | -- | -- |
| combined record | 1.65×, intervals apart: **yes** | 1.93×: **yes** | 1.18×, intervals overlap: no | 1.33×, apart: **yes** |
| UTF-8-driven | 1.60×: **yes** | 1.37×: **yes** | 1.14×, overlap: no | 0.94×: no |
| block cache (A) | 1.04×: no | 0.95×: no | 0.74×: no | 0.65×: no |
| multi-stage tuned | 0.79×: no | 0.63×: no | | |
| SIMD batches (B) | 0.61×: no | 0.65×: no | | |

**Paired speed-ups** (supplementary; `summarize`, section "Paired speed-ups"). Each candidate and baseline ran interleaved in the same process on the same CPU, so the per-process ratio cancels the differences between runner CPUs:

| Candidate | Baseline | x86-64: mean [99% CI] (min to max) | Arm: mean [99% CI] (min to max) |
| -- | -- | -- | -- |
| combined record | CodePointTrie fast | 1.640 [1.489, 1.791] (1.334 to 1.930) | 1.934 [1.860, 2.008] (1.896 to 2.074) |
| combined record | ICU4X fast | 1.172 [1.092, 1.252] (1.031 to 1.291) | 1.329 [1.296, 1.363] (1.308 to 1.396) |
| UTF-8-driven | CodePointTrie fast | 1.596 [1.519, 1.672] (1.478 to 1.781) | 1.370 [1.322, 1.419] (1.339 to 1.460) |
| UTF-8-driven | ICU4X fast | 1.142 [1.111, 1.172] (1.111 to 1.191) | 0.942 [0.921, 0.963] (0.927 to 0.983) |

### Secondary workloads (combined lookup, Mcp/s)

| Workload, mode | combined record x86 / Arm | UTF-8-driven x86 / Arm | CodePointTrie fast x86 / Arm | ICU4X fast x86 / Arm |
| -- | -- | -- | -- | -- |
| mixed, decoded code points | 197.2 / 290.7 | 175.3 / 179.6 | 133.8 / 163.5 | 192.9 / 243.2 |
| ASCII-heavy, UTF-8 | 313.6 / 389.5 | 428.7 / 355.5 | 140.4 / 151.5 | 211.9 / 234.4 |
| uniform over assigned, UTF-8 | 106.7 / 139.1 | 74.7 / 74.6 | 66.2 / 75.4 | 39.3 / 47.8 |

Single-script runs, UTF-8 text: the combined record is the fastest design on every script whose letters are 3-byte UTF-8 (Bengali, Devanagari, Ethiopic, Georgian, Han, Hangul, Japanese, Khmer, Tamil, Thai) on both architectures. The UTF-8-driven design is the fastest on the scripts in U+0080 to U+07FF (Arabic, Armenian, Cyrillic, Greek, Hebrew) and on Latin, where its direct 2-byte table and ASCII array apply; on Arm, Latin's fastest is the block cache at 434.1, with the combined record at 418.7 and the UTF-8-driven design at 416.6, and their intervals overlap. Every per-script and per-property row is in the summaries.

### Table size (bytes, all ten properties)

| Design | Bytes |
| -- | --: |
| ICU4C small | 245,488 |
| ICU4C fast | 270,640 |
| CodePointTrie small (proven) | 298,995 |
| multi-stage tuned | 300,324 |
| CodePointTrie fast (proven) | 324,186 |
| block cache | 422,567 |
| SIMD batches | 565,481 |
| UTF-8-driven | 576,701 |
| combined record | 608,972 |
| flat (limit) | 16,711,680 |

ICU4X reads ICU4C's arrays, so its sizes are ICU4C's.

### Conjectures

- **A, block cache: falsified.** Its hit rate on the mixed corpus is 0.7897, under the 80% set in advance, and it is at most 1.04× faster than the same table without the cache (paired, x86), slower on Arm.
- **B, SIMD batches: falsified.** 0.61× (x86) and 0.65× (Arm) of the proven design. With 8 of 10 properties stored in 8- or 16-bit elements, prims loads those lane by lane (see Limitations); the gathers did not make up for the extra passes over each batch.

### Gaps to the limits (primary metric)

| Arch | combined record | limit: read | Gap |
| -- | --: | --: | -- |
| x86-64 | 194.5 | 451.7 | 2.32× slower than decoding and summing alone |
| Arm | 244.7 | 506.2 | 2.07× |

`flat (limit)` is not a ceiling here: its 16.7 MB of tables do not fit in cache, and the combined record beats it on Arm (244.7 against 221.9) and on the uniform corpus on both architectures.

### What else the run shows

- **Our CodePointTrie is slower than ICU's own lookups of the same layout.** ICU4X's fast lookup reads the very arrays ICU4C built, and beats our from-scratch CodePointTrie by 1.40× (x86) and 1.45× (Arm). Our version has 32-bit index entries and no index-block overlap (see Baseline), and its lookup code was not tuned. The margins over the proven design above are therefore larger than a tuned version would give; the margins over ICU4X are the conservative figures.
- The candidates' advantage is largest on the uniform corpus, where every lookup misses the fast paths: 1.61× (x86) and 1.84× (Arm) over the proven design for the combined record.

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
- Our CodePointTrie prototype is larger than ICU's (32-bit index, no index-block overlap) and its lookup slower than ICU4X's on the same arrays (Results); a production version would close both.
- The x86 runners span five CPU models. Every x86 interval is wider than the Arm intervals for that reason; the paired ratios, computed within each process, are not affected by it.

## Recommendation and decision

By rule 18's decision rule, the **combined record** is recommended: with every differential test passing, it beats the proven design (our CodePointTrie fast) on the primary metric by 1.65× on x86-64 and 1.93× on Arm, and the 99% intervals do not overlap on either architecture. It is also the fastest design measured against both rivals: 1.33× ICU4X's fast lookup on Arm with intervals apart, and 1.18× on x86 where the intervals overlap (paired 1.17×, 99% CI 1.09 to 1.25). It costs 1.88× the proven design's table size (609 KB against 324 KB).

**Decision (the user, 2026-12-09): adopt the combined record.** DB 24 (JAM-751) builds `crossdb-unicode`'s tables on it. The tech-debt tickets from this spike are listed in the proof's Open items.
