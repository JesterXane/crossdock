# CrossDB Sort Key Format (`uca-sortkey/1`)

A **sort key** is the byte string CrossDB builds from a text value and a collation, so that comparing two keys
byte by byte (`memcmp`, shorter first on a tie) gives the same answer as comparing the two texts by the collation.
Collated `TEXT` index keys store it (CrossDB-Storage-Format, [`row-key/1`](CrossDB-Storage-Format#row-key1)).

This page is the format's specification (rule 14: formats are forever). It is written before the code
(`crossdb/crates/crossdb-unicode/src/collation/key.rs`), and the golden files in
`crossdb/crates/crossdb-unicode/golden/uca-sortkey/v1/` pin it. Any change to a byte this page defines is
`uca-sortkey/2`, with a new golden directory, and every collated index is rebuilt (the collation version changes,
see [Versions](CrossDB-CrossQL-Reference#versions-and-rebuilds)).

Decisions: DB 24 (JAM-751), approved by the user on 2026-12-10.

## Sources

- **[UTS 10](https://www.unicode.org/reports/tr10/)**, the Unicode Collation Algorithm, revision 55 (Unicode 18.0.0). It defines collation elements, the
  main algorithm (section 7), variable weighting (section 4), implicit weights (section 10.1.3) and the tertiary
  weight table (section 10.2, Table 17). Its section 9, "Implementation Notes", describes the techniques this format
  uses to shorten keys:
  - 9.1.2, single-byte L2 and L3 weights;
  - 9.1.4, run-length compression of the common weight;
  - 9.2, weights written as several bytes, where no weight's bytes start another's;
  - 9.4, keys with no zero bytes.
- **[UTS 35 Part 5](https://www.unicode.org/reports/tr35/tr35-collation.html)** (LDML: Collation), CLDR 49. It defines the root collation, the tailoring rules, the settings
  and the case parameters ("Case Parameters").
- **Data**, pinned in `crossdb/data/`: DUCET (`unicode/18.0.0/uca/allkeys.txt`) and CLDR 49's root
  (`cldr/49/common/uca/allkeys_CLDR.txt`).

The byte values on this page are CrossDB's own. They are not ICU's: ICU's documentation does not publish its sort
key bytes, only that levels are separated by `01` and keys end with `00`
([ICU Collation Service Architecture, "Sort Keys"](https://unicode-org.github.io/icu/userguide/collation/architecture.html)).

## Overview

```
key = L1 [01 L2] [01 L3] [01 L4] [01 LI] [01 LV]
```

- `01` separates levels. It is lower than every byte that can start a level's content, so a key whose level ends
  first sorts first (UTS 10, S3.2).
- The byte `00` never appears, so `row-key/1` can end a key with `00 01` and needs no escape (UTS 10, 9.4).
- Which levels are present depends on the settings (below). A level that is present but has no weights is empty:
  its separator is still written.

| Level | Content | Present when |
| -- | -- | -- |
| L1 | primary weights | always |
| L2 | secondary weights, compressed | strength secondary or higher; for SQL Server names, `_AS` |
| L3 | tertiary weights (with case, see [Case](#case)), compressed | strength tertiary or higher; for SQL Server names, `_KS` or `_WS` |
| L4 | quaternary weights, compressed | strength quaternary or higher **and** `ka-shifted` |
| LI | the identical level: the string's NFD code points | strength identical |
| LV | variation selectors | SQL Server names with `_VSS` |

With the case level (`kc-true`), the case weights form their own level between L2 and L3 (UTS 35 Part 5, "Case
Parameters"):

```
key = L1 [01 L2] 01 LC [01 L3] [01 L4] [01 LI]
```

LC is present at every strength when `kc-true` is set. At strength primary the key is `L1 01 LC`. SQL Server names use LC for `_CS` without `_KS` and `_WS` ([below](#sql-server-names)).

## Collation elements

Sort keys are built from collation elements (CEs), as UTS 10 section 7 says:
1. The text is converted to NFD (S1.1).
2. The longest matching mappings are found, including contractions and discontiguous matches (S2.1 to S2.1.3).
3. Each match gives one or more CEs. A code point with no mapping gets implicit weights (section 10.1.3).

Each CE has a primary weight `p`, a secondary weight `s` and a tertiary weight `t`. A weight of zero means "none at
this level": it writes nothing (S3.4).

CrossDB's tables store weights already in this format's bytes, as described below.

## L1: primary weights

A primary weight is a string of 1 to 4 bytes. No primary weight is a prefix of another (UTS 10, 9.2), so the
primary weights of a string can be concatenated with no separator between them, and they still compare in weight
order.

| First byte | Length | Weights |
| -- | -- | -- |
| `02` | 1 | `[.0200]`, the primary of U+FFFE, below every other primary (UTS 10, 10.1.5) |
| `03`–`E3` | 2 | the explicit root primaries below `FB00`, in order: the *n*-th (from 0) is `[03 + n / 127, 02 + 2 × (n mod 127)]` |
| `03`–`E3` | 3 | tailored primaries: `[lead, odd, k]`, in the gap after a root primary (below) |
| `E4` | 4 | implicit weights with AAAA in `FB00`–`FB3F`: `[E4, 02 + (AAAA − FB00), b1, b2]` |
| `E5` | 3 | implicit weights with AAAA = `FB40` (core Han): `[E5, b1, b2]` |
| `E6` | 3 | implicit weights with AAAA = `FB41` (core Han): `[E6, b1, b2]` |
| `E7` | 4 | implicit weights with AAAA in `FB42`–`FBBF`: `[E7, 02 + (AAAA − FB42), b1, b2]` |
| `E8` | 4 | implicit weights with AAAA in `FBC0`–`FBFF` (unassigned code points): `[E8, 02 + (AAAA − FBC0), b1, b2]` |
| `E9`–`FD` | | not used; reserved |
| `FE` | 1 | `[.FFFD]`, the primary of U+FFFD |
| `FF` | 1 | `[.FFFF]`, the primary of U+FFFF, above every other primary (UTS 10, 10.1.5) |

**Explicit root primaries.** The two roots, `ducet` (DUCET) and `und` (CLDR root), have the same 28,554 distinct
explicit primaries in the same order. Their only difference is which characters are variable (UTS 35 Part 5,
"Root Collation"). So the two roots share one primary table. The list is every distinct non-zero primary of the
pinned `allkeys.txt` below `FB00`, sorted. `0200`, `FFFD` and `FFFF` are left out, and so are the second CEs of
implicit pairs (below). The 28,554 weights take lead bytes `03` to `E3`.

**Gaps.** The second byte of a root primary is even. The odd value just after it (`[lead, odd]`) is a gap that no
root weight uses. A tailoring that places characters between two root primaries gives them 3-byte weights
`[lead, odd, k]`, where `k` = `02`, `03`, ... in order, up to `FF`: up to 254 characters per gap. Tailorings are
compiled when CrossDB is built (`crossdb-ucdgen`), and the build fails if a gap is too small. Every root primary
has its gap, including the last of each lead byte (second byte `FC`, gap `FD`), so a weight placed just before the
first primary of a lead byte goes in the previous lead byte's last gap. A weight placed before the first root primary,
`[03, 02]`, has no gap, and the build rejects it.

**Implicit weights.** UTS 10 section 10.1.3 gives a code point with no mapping two CEs, `[.AAAA.0020.0002]` and
`[.BBBB.0000.0000]`. Here `BBBB` has bit 15 set, and its low 15 bits are `x`. This format writes the pair as one
primary weight. The first bytes come from AAAA (the table above). Then `x` is written as `b1 = 02 + x / 254` and
`b2 = 02 + x mod 254`. The same encoding applies to explicit table entries that use implicit-style pairs, for
example U+2F00 KANGXI RADICAL ONE, `[.FB40.0020.0004][.CE00.0000.0000]` (UTS 10, 9.2). So such a character has the
same primary as the ideograph it stands for.

**Numeric ordering** (`kn-true`, UTS 35 Part 5, "Collation Settings"). A maximal run of decimal digits
(General_Category Nd) becomes one CE. Its primary sorts below the root primary of DIGIT ZERO, at the start of the
digit group, as UTS 35 Part 5 says. It lives in the gap just before digit zero's root primary (the gap a `[before
1]` reset of `0` would use): if that gap is `[G1, G2]`, the numeric primary is `[G1, G2, n, d…]`, where:
- the digits' values are taken without leading zeros, and a run of zeros is the number 0, written as one digit;
- `n` is `02` + the number of digits, at most 253 digits, so that longer numbers sort after shorter ones;
- `d…` are the digits in pairs, each pair one byte `02 + 10 × first + second`. An odd number of digits starts with
  a 0 pad digit.

A run longer than 253 significant digits is split after 253 digits, and the rest is a new run. The CE's secondary
and tertiary weights are common. That gap is reserved for numeric ordering, so no tailoring may use it.

## L2 and L3: secondary and tertiary weights

L2 and L3 use one layout, from UTS 10 9.1.4 ("Run-Length Compression"). The **common weight** is the most frequent
weight of the level: secondary `0020` and tertiary `0002` in both roots (with case, see [Case](#case)). It is never
written itself. Each maximal run of `m` common weights is replaced by synthetic bytes, and every other weight is
written as a 2- or 3-byte string.

| Bytes | Meaning |
| -- | -- |
| `01` | level separator |
| `02`–`05` | first byte of a weight below the common weight (only tailorings with `[before 2]` or `[before 3]` make these) |
| `06`–`45` | a run of common weights followed by a lower weight or by the end of the level: `05 + m`, for m = 1 to 64 |
| `46`–`85` | a run of common weights followed by a higher weight: `86 − m`, for m = 1 to 64 |
| `86`–`FF` | first byte of a weight above the common weight |

**Long runs.** A run longer than 64 is written as `q` full chunks and a remainder `r`, where m = 64q + r and
1 ≤ r ≤ 64:
- followed by a lower weight or the end: `q` times `45`, then `05 + r`;
- followed by a higher weight: `q` times `46`, then `86 − r`.

This is UTS 10 9.1.4's BOUND rule, with BOUND = `46`.

**Weights other than the common weight** are written by **slot**, in the same scheme as primaries:
- Slot 0 is the common weight. Slot *s* = *n* + 1 is the *n*-th root weight above common (from 0), in order.
- A slot *s* ≥ 1 is written `[86 + s / 127, 02 + 2 × (s mod 127)]`.
- Every slot, slot 0 included, has a gap after it, `[86 + s / 127, 03 + 2 × (s mod 127), k]`, for tailored
  weights, as for primaries. The gap after slot 0 holds tailored weights just above the common weight, for example
  Norwegian `&D << đ`. The bytes `[86, 02]` of slot 0 are never written.
- No root weight is below common. A tailoring that would place one there (`[before 2]` or `[before 3]` on a common
  weight) is rejected by the build. None of the shipped tailorings does. Bytes `02`–`05` are kept for such weights
  and for the case blocks below.

The root secondary weights above common are the distinct non-zero secondaries of the pinned DUCET other than
`0020`, sorted; the same holds for tertiary weights. Both roots have the same weights here:
263 secondary weights above `0020` and 27 tertiary weights above `0002`. The build checks that every tertiary
slot, tailored ones included, is below 127, so each tertiary weight has lead byte `86` (needed by [Case](#case)).

The order is kept for the reason UTS 10 9.1.4 gives: a run followed by a lower weight or by the end sorts below the
same run followed by a common weight, and a run followed by a higher weight sorts above it. The format's golden
files and the conformance tests check it (below).

## L4: quaternary weights

L4 is present only with `ka-shifted` at strength quaternary or higher. UTS 10 section 4, "Variable Weighting",
gives each CE a quaternary weight, Table 11:
- A **variable** CE has its primary moved to L4: its L1, L2 and L3 weights are zero, and its L4 weight is its old
  primary.
- An **ignorable** CE that follows a variable CE has every weight zero.
- **Any other CE** that is not completely ignorable has L4 weight `FFFF`.
- **U+FFFE** is not variable, and its L4 weight is the lowest of all, `0001` in the conformance files (UTS 10,
  section 10.1.5).

In this format:
- the moved primary is written with its L1 bytes;
- U+FFFE's L4 weight is written as its L1 byte, `02`, below every moved primary (lead `03` or more);
- `FFFF` is the common weight of L4. A run of `m` of them is written `BF + m` (`C0`–`FF`, m = 1 to 64), and a longer
  run is `q` times `FF`, then `BF + r`.

Variable primaries all have lead bytes below `C0`, because the variable range is the first range of the primary
order (UTS 10, WF4). So every compressed run sorts above every moved primary, as `FFFF` does. No run is followed by
a higher weight, because `FFFF` is the highest L4 weight.

The variable characters are those marked `*` in the root's table: DUCET's for `ducet`, and CLDR's for `und` and the
tailorings.

## Case

Each CE has a case value, UPPER or not. UTS 35 Part 5, "Case Parameters", defines it from the tertiary weight: UPPER
if `t` ∈ {`08`–`0C`, `0E`, `11`, `12`, `1D`}, otherwise uncased or lower. Tailored characters take their case from
their root CEs, by that section's "Tailored Strings" rules, which can also give MIXED.

The case weight `c` follows that section:
- with `kf-upper`: UPPER = 1, MIXED = 2, otherwise 3;
- otherwise: UPPER = 3, MIXED = 2, otherwise 1.
- A tertiary-ignorable CE has case weight 0.

How it is used:
- **`kf-upper` or `kf-lower` without `kc`.** The L3 weight is the pair (c, t), compared c first, as the section's
  table says (`p.s.ct`). A tertiary CE (`0.0.T`) always gets c = 3. Let c₀ be the case weight of lowercase and
  uncased CEs: 1 with `kf-lower`, 3 with `kf-upper`.
  - A pair (c₀, t) is written as t is without case: slot 0 is the common weight.
  - Any other pair (c, t) is written in its own block, `[B(c), 02 + 2 × slot(t)]`, with gaps
    `[B(c), 03 + 2 × slot(t), k]`. Slot 0 is written here too.
  - With `kf-lower`: B(2) = `87` and B(3) = `88`, above every lowercase weight (lead `86`).
  - With `kf-upper`: B(1) = `02` and B(2) = `03`, below the common weight. So the runs before them are runs
    followed by a lower weight.
- **`kc-true`.** The case weights form LC, between L2 and L3, one byte per CE whose case weight counts: `01 + c`
  (`02`, `03` or `04`).
  - Primary-ignorable CEs are left out at strength primary.
  - Secondary-ignorable CEs are left out at strength secondary or higher.
  - Tertiary-ignorable CEs are always left out.

  L3 then holds only `t`. LC is not compressed.
- **`kf-false` without `kc`.** L3 holds `t`, as UTS 10 does.

## SQL Server names

A SQL Server collation name sets its flags independently (CrossDB-CrossQL-Reference, "SQL Server names"). They map
to levels as follows:

| Flags | Levels |
| -- | -- |
| `_AI` | no L2 |
| `_AS` | L2 |
| `_KS` or `_WS`, or both | L3, after the steps below |
| `_CS` without `_KS` and `_WS` | LC, the case level, as with `kc-true` and `kf-false`; no L3 |
| none of `_CS`, `_KS`, `_WS` | no LC, no L3 |
| `_VSS` | LV |

**Removing distinctions.** When L3 is present, each distinction the name does *not* ask for is removed:
- **without `_CS`:** the text is case-folded before collation, by the pinned `CaseFolding.txt` with status C and S
  (simple case folding, [Unicode Standard, section 3.13](https://www.unicode.org/versions/latest/core-spec/)). This
  removes case in tailored strings too, for example Czech's `ch <<< cH <<< Ch <<< CH`.
- **without `_KS`:** the hiragana rows of UTS 10 Table 17 fold onto the katakana rows in each CE's tertiary weight:
  `0D`→`0F`, `0E`→`11`.
- **without `_WS`:** characters whose Decomposition_Type is Wide or Narrow are replaced by their decomposition
  before collation. Width is a property of the character, not of a single tertiary row: narrow Hangul and narrow
  katakana share row `12`.

The steps run in this order: case folding, width, NFD, then collation.

**LV** lists the variation selectors of the original string (U+FE00–U+FE0F and U+E0100–U+E01EF), in order, in the
identical level's code point encoding. DUCET makes them completely ignorable, so no other level sees them.

`_BIN` and `_BIN2` names have no sort key: they compare UTF-8 bytes.

## LI: the identical level

At strength identical, UTS 10 S3.10 appends the string's NFD form. Each code point is written in 1 to 3 bytes. The
code is prefix-free and keeps code point order:

| Code points | Bytes |
| -- | -- |
| U+FFFE | `[02]`: the lowest identical-level weight (UTS 10, section 10.1.5) |
| U+0000–U+00BE | `[03 + cp]` (`03`–`C1`) |
| U+00BF–U+1E82 | `v = cp − BF`: `[C2 + v / 254, 02 + v mod 254]` (lead `C2`–`DF`) |
| U+1E83–U+10FFFF, except U+FFFE | `v = cp − 1E83`: `[E0 + v / 64516, 02 + (v / 254) mod 254, 02 + v mod 254]` (lead `E0`–`F1`) |

## Comparison

Two texts compare as their keys compare: byte by byte, and a key that is a prefix of the other sorts first. Keys
are equal exactly when the texts are equal at the collation's strength.

## Golden files

`crossdb/crates/crossdb-unicode/golden/uca-sortkey/v1/` holds one file per collation tested (13 files: the roots,
settings, five tailorings and three SQL Server names). Each data line is a text, as its code points in hex
separated by spaces, then `;`, then its sort key in hex. Lines starting with `#` are comments. The test
(`crates/crossdb-unicode/tests/golden.rs`) rebuilds every key and fails on any difference. `DIGESTS` pins each
file's XXH64, and `crossdb-policy formats` checks the directory (rule 14). The format's fuzz target is pending on
JAM-948.

## Version history

| Version | Ticket | Change |
| -- | -- | -- |
| `uca-sortkey/1` | DB 24 (JAM-751) | First version |
