# FastLanes reference output

`crossdb/crates/crossdb-prims/golden/fastlanes-pack/v1/fastlanes-pack.bin` and `golden/fastlanes-transpose/v1/fastlanes-transpose.txt` are the output of
`driver.cpp`, which compiles in the FastLanes authors' generated scalar kernels unmodified (MIT licence, by Azim
Afroozeh and Peter Boncz, CWI), from commit `916286313e0c0a43ee6f990a098b1727b36e1a76` of the `dev` branch of
https://github.com/cwida/FastLanes, folder `src/primitives/fls_generated/fallback/scalar_aav_uf1/`:

| File | SHA-256 |
| -- | -- |
| `fallback_scalar_aav_1024_uf1_pack_src.cpp` | `d2bfa70ff373d180fdbbf74e5467663565dc86579204b23c17f5d658b713b4c7` |
| `fallback_scalar_aav_1024_uf1_unpack_src.cpp` | `dea413bd315b4c17d745bd28e945ee98663eb2403de19e557ccc3868761d0673` |
| `fallback_scalar_aav_1024_uf1_transpose_src.cpp` | `471ba5171b9995d5abafd0b58d8eb137581ac725ef158833cde7995832abcffc` |
| `fallback_scalar_aav_1024_uf1_untranspose_src.cpp` | `13d2b1565aa934ce5b07361341237f169c4abe17bd12f453ecb6e36d31f7a4d1` |

They were downloaded on 2026-12-07 from `https://raw.githubusercontent.com/cwida/FastLanes/<commit>/<folder>/<file>`
and are not committed. Their `#include` lines name the project's own headers (`fls_gen/macros.hpp`,
`fls_gen/{pack,unpack,transpose,untranspose}/*.hpp`, `fls/compiler.hpp`); those were not downloaded. Each was replaced
by a two-line stub that includes `<cstdint>` and defines `FLS_PRAGMA_VECTORIZE` as empty, the only macro the four
files use (a vectorization hint, with no effect on results).

`driver.cpp` was compiled once with the MSVC compiler installed with Visual Studio 2022, "Microsoft (R) C/C++
Optimizing Compiler Version 19.41.34123 for x64", from a Visual Studio x64 developer prompt (`vcvars64.bat`):

```
cl /nologo /O2 /std:c++20 /EHsc /bigobj /I <downloads> /I <stubs> driver.cpp /Fe:driver.exe
driver.exe <out-dir>
```

| Output | SHA-256 |
| -- | -- |
| `fastlanes-pack.bin` (355,840 bytes) | `67e9e0aecb3b050c818cedf5884cd72568750fd6a86a6224270069fdd9a8aeb0` |
| `fastlanes-transpose.txt` | `332a3517c0c09dcb20d57a974c7bcb5095598b34ad447c7477d23e0d5d45fd93` |

The file formats are described at the top of `driver.cpp` and on the wiki page CrossDB-Storage-Format. While
writing them the driver checked, and would have stopped otherwise, that the authors' `unpack` returns every packed
vector unchanged (4 types, every bit width from 0 to the type width: 236 vectors), that `transpose_i` is a
permutation, that `untranspose_i` undoes it, and that the `_o` variants (the same permutations written as scatters)
give the same results as the `_i` variants.

Two further checks were run once with a Python script (not committed) and both passed: every one of the 236 packed
vectors equals the index formula written on CrossDB-Storage-Format (value `r * (1024 / T) + L` occupies bits
`r * W .. r * W + W` of lane `L`, least significant bit first, and packed word `k` of lane `L` is word
`k * (1024 / T) + L`), and the permutation is the same for all four types and equals
`perm[k] = (k mod 16) * 64 + ORDER[(k / 16) mod 8] * 8 + k / 128` with `ORDER = 0 4 2 6 1 5 3 7` at all 1024
positions.

`crate::bitpack`'s tests (`crossdb/crates/crossdb-prims/src/bitpack/`) regenerate the same inputs with
`crate::rng::SplitMix64`, compare their packed output with every byte of `fastlanes-pack.bin`, unpack it back, and
compare their permutation with every line of `fastlanes-transpose.txt`.
