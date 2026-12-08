# xoshiro256** and SplitMix64 reference output

`reference.txt` is the output of `driver.c`, which includes the authors' unmodified reference code
(public domain, by David Blackman and Sebastiano Vigna):

| File | URL | SHA-256 |
| -- | -- | -- |
| `xoshiro256starstar.c` | https://prng.di.unimi.it/xoshiro256starstar.c | `01d518abeb28cdfc86d2d019f0ae4678fff37f25bc306c7367ee5298a7f443a7` |
| `splitmix64.c` | https://prng.di.unimi.it/splitmix64.c | `920282fcf60da413d5d823b4049b4962db16816de59d5cc63507d816f2938742` |
| `f2x.c` (included by `xoshiro256starstar.c`) | https://prng.di.unimi.it/f2x.c | `62e9b22bd882c6dade29a57cabcd079abf83522218415e3e9a95a4e6086dac99` |

The three files were downloaded on 2026-12-07 and are not committed. `driver.c` was compiled once with the MSVC
compiler installed with Visual Studio 2022 (the toolchain Rust uses to link on Windows), "Microsoft (R) C/C++
Optimizing Compiler Version 19.41.34123 for x64" (MSVC tools 14.41.34120), from a Visual Studio x64 developer prompt
(`vcvars64.bat`):

```
cl /nologo /O2 /std:c11 driver.c /Fe:driver.exe
driver.exe > reference.txt
```

For each seed, the file gives eight SplitMix64 outputs from that seed, the xoshiro256** state filled with the first
four of them (the seeding the authors recommend), sixteen xoshiro256** outputs, and four outputs after `jump()`.
`crate::rng`'s tests (`crossdb/crates/crossdb-prims/src/rng.rs`) parse this file and compare every value.
