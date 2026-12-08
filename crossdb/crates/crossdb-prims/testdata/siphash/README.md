# SipHash reference output

`siphash-2-4.txt` and `siphash-1-3.txt` are the output of `driver.c`, which includes the authors' unmodified
reference code (CC0 1.0, by Jean-Philippe Aumasson and Daniel J. Bernstein):

| File | URL | SHA-256 |
| -- | -- | -- |
| `siphash.c` | https://raw.githubusercontent.com/veorq/SipHash/master/siphash.c | `94b6c1f3a24072a8a5afc4fea7fb9e95c5fc2e99657b6b712d991029ffdaa88c` |
| `siphash.h` | https://raw.githubusercontent.com/veorq/SipHash/master/siphash.h | `30d4269093e5886cb9e7ea826899ef02daddac682e73c335c53dd748b9e20bfb` |
| `vectors.h` (used only to check the driver) | https://raw.githubusercontent.com/veorq/SipHash/master/vectors.h | `212c44114a63c6d84710b8627f3bc5ce155698accf2ea7bbff1c4b69c9f48d31` |

The files were downloaded on 2026-12-07 and are not committed. `siphash.c` takes its round counts from the
`cROUNDS` and `dROUNDS` macros, which default to 2 and 4 and may be set on the compiler command line (the
repository's README says so). The authors publish vectors for SipHash-2-4 only (`vectors.h`); they publish none for
SipHash-1-3, which is why these files exist.

`driver.c` was compiled twice with the MSVC compiler installed with Visual Studio 2022, "Microsoft (R) C/C++
Optimizing Compiler Version 19.41.34123 for x64", from a Visual Studio x64 developer prompt (`vcvars64.bat`):

```
cl /nologo /O2 /std:c11 /DcROUNDS=2 /DdROUNDS=4 driver.c /Fe:sip24.exe
cl /nologo /O2 /std:c11 /DcROUNDS=1 /DdROUNDS=3 driver.c /Fe:sip13.exe
sip24.exe > siphash-2-4.txt
sip13.exe > siphash-1-3.txt
```

(Line endings were then converted from CRLF to LF.) Every one of the 128 SipHash-2-4 lines for lengths 0 to 63
equals the matching row of the authors' `vectors_sip64` and `vectors_sip128` tables in `vectors.h`, which shows the
driver calls the reference code correctly; the SipHash-1-3 build differs only in the two macros.

Format: a header line `siphash-c-d`, then one line per hash: `out64 <length> <hex>` or `out128 <length> <hex>`, the
output bytes in the order the reference writes them (little-endian words). Key: bytes `00 01 .. 0f`. Message of
length n: bytes `00 01 .. (n-1) mod 256`, as in the authors' `test.c`. Lengths 0 to 63 and 1000.
`crate::siphash`'s tests (`crossdb/crates/crossdb-prims/src/siphash.rs`) parse both files and compare every line.
