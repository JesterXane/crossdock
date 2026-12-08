# CrossDB Storage Format

_Last updated: 2026-12-07, during JAM-731 (DB 4)._

This page defines the **primitive formats** that CrossDB's on-disk and wire formats are built from: checksums, hashes, variable-length integers and bit-packed integer layouts. A file or message format names the primitives it uses by their format IDs below. The primitives are implemented in `crossdb/crates/crossdb-prims` (DB 4, JAM-731).

Rule 14 applies: every primitive is specified here before it is written, is versioned, and is covered by golden or reference files that every later version must read. A primitive is never changed in place. A change makes a new version with a new ID, and the old version stays readable.

Larger structures (pages, logs, files) get their own sections or pages as later tickets build them. Two CrossDB formats already exist: [CrossDB-Runtime-Trace-Format](CrossDB-Runtime-Trace-Format) and [CrossDB-Probe-Journal-Format](CrossDB-Probe-Journal-Format). Both use `crc32c/1`.

## Format IDs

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

Golden file: `crossdb/crates/crossdb-prims/golden/fastlanes/fastlanes-pack.bin`, the authors' kernels' output for one vector per (T, W) pair, 236 vectors. The layout of the file and how it was made are in `crossdb/crates/crossdb-prims/testdata/fastlanes/README.md` and `driver.cpp`.

## fastlanes-transpose/1

The **Unified Transposed Layout** of FastLanes (paper, §2.3 and §2.4, Figures 4 and 6) is a reordering of the 1024 values of a vector. Encodings with dependencies between neighbouring values (DELTA, RLE) apply it so that each SIMD lane works on its own run of values. It is a separate primitive from `fastlanes-pack/1`: an encoding that wants transposed and packed data transposes first, then packs.

- `ORDER = [0, 4, 2, 6, 1, 5, 3, 7]`, the paper's "04261537" order of eight 8×16 tiles. It is its own inverse.
- Position `k` of the transposed vector (0 ≤ k < 1024) holds value `perm(k)` of the original vector, where `perm(k) = (k mod 16) · 64 + ORDER[(k div 16) mod 8] · 8 + k div 128`.
- The order is the same for every value width T. That is the "unified" property the paper describes; the golden file checks it for all four widths.
- Untransposing is the inverse permutation: original value `perm(k)` is transposed value `k`.

Golden file: `crossdb/crates/crossdb-prims/golden/fastlanes/fastlanes-transpose.txt`, the permutation computed by the authors' `transpose_i` kernels for T = 8, 16, 32 and 64.

## seq-pack/1

Values packed one after another in a byte stream, the bit order of the bit-packed runs of Parquet's RLE/bit-packing hybrid encoding ([Parquet encodings](https://parquet.apache.org/docs/file-format/data-pages/encodings/)). The spec says the values are packed "from the least significant bit of each byte to the most significant bit". It is not the order of Parquet's deprecated `BIT_PACKED` encoding, which packs from the most significant bit.

- `n` unsigned values of width W bits, 0 ≤ W ≤ 64, any `n`.
- Value `j` occupies stream bits `j·W` to `j·W + W − 1`, least significant bit first. Stream bit `b` is bit `b mod 8` of byte `b div 8`.
- The run takes `⌈n·W / 8⌉` bytes. The unused high bits of the last byte are zero, and a reader rejects a run where they are not.
- Values must fit in W bits, as for `fastlanes-pack/1`.
- Example (Parquet's own): the values 0 to 7 at W = 3 are the bytes `0x88 0xC6 0xFA`.

Golden file: `crossdb/crates/crossdb-prims/golden/seq-pack/seq-pack.bin`, written by CrossDB's own code from this definition (the format is CrossDB's; the Parquet example is the external check). The file holds one run of 1000 values for each W from 0 to 64. Value `j` of run W is output `j` of SplitMix64 seeded with `W`, masked to W bits. The runs follow one another with no separators.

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
