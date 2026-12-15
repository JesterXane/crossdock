# Allowed dependencies

This is the allowlist for CLAUDE.md rule 12 (build from scratch). Everything that ships (the app, its modules, demos and the CrossDB engine) uses no third-party open-source library or tool. Only the platform below may ship. Build, test and CI tools that never ship are allowed only if they are listed here. Data may be used as described under Data. **Adding anything to these lists needs the user's approval.**

## Platform (may ship)

- The .NET shared frameworks and EF Core. EF Core leaves this list when ORM 12 (JAM-969) lands: Crossdock's own ORM (epic JAM-956) replaces it, and SQLite stays only as a test-only oracle (DB 165). Until then EF Core and SQLite keep running the app.
- The Microsoft packages already in use: `Microsoft.AspNetCore.OpenApi`, `System.IO.Hashing`, the `Microsoft.EntityFrameworkCore.*` packages and `Microsoft.Extensions.TimeProvider.Testing`.
- For CrossDB, MSG (the broker), ARCH and the ORM's Rust core (`orm/`, JAM-958), the Rust standard library only, with no crates. Everything else in the app is C# on .NET. Each other epic gets its own language decision when it starts, and any frontend gets its own stack review when one is built (JAM-940, 2026-12-08).

- In a `dotnet-self-contained` artifact (ARCH 59, JAM-727 decisions 112, 113, 115 and 123, user-approved 2026-12-11), the shared libraries a self-contained .NET publish loads from the system, and their licence notices, from five pinned Ubuntu 24.04 packages per architecture (decision 118 added the fifth). `arch/tools/arch-run/dotnet-runtime-libs.sh --arch x86_64|aarch64` downloads them, checks each SHA-256 and copies only the libraries listed, with the program interpreter at the path the apphost names.

  x86_64 (amd64), from `http://archive.ubuntu.com/ubuntu/`; interpreter at `lib64/ld-linux-x86-64.so.2`:

  | Package (path in the archive) | SHA-256 | Libraries copied | Licence |
  | -- | -- | -- | -- |
  | `pool/main/g/glibc/libc6_2.39-0ubuntu8.13_amd64.deb` | `e6fe66bfd5bbb40043020611458689937464965f928832128bb952deb6c4e37f` | `ld-linux-x86-64.so.2`, `libc.so.6`, `libm.so.6`, `libdl.so.2`, `libpthread.so.0`, `librt.so.1` | GNU LGPL 2.1 or later (the package's `copyright` file) |
  | `pool/main/g/gcc-14/libgcc-s1_14.2.0-4ubuntu2~24.04.1_amd64.deb` | `aa7fadbe33b78bcf99885318040601c550c208929565b179891d9a3cc2aa68cd` | `libgcc_s.so.1` | GNU GPL 3 with the GCC Runtime Library Exception 3.1 (the `gcc-14-base` package's `copyright` file; https://www.gnu.org/licenses/gcc-exception-3.1.html) |
  | `pool/main/g/gcc-14/libstdc++6_14.2.0-4ubuntu2~24.04.1_amd64.deb` | `a51f8de7829211db961a31f02158058ad1a95f92ac6d0a5dff6350e2821c54c0` | `libstdc++.so.6` | GNU GPL 3 with the GCC Runtime Library Exception 3.1 |
  | `pool/main/i/icu/libicu74_74.2-1ubuntu3.3_amd64.deb` | `8f7ffb2b03dbad52edd6244b80ea17a08c6ac72852a0755c799cfa0ad29548d0` | `libicuuc.so.74`, `libicui18n.so.74`, `libicudata.so.74` | The ICU licence, MIT-style (the package's `copyright` file: `License: MIT`, Copyright Unicode, Inc.) |
  | `pool/main/g/gcc-14/gcc-14-base_14.2.0-4ubuntu2~24.04.1_amd64.deb` | `b95c172411a7fdae70307cf33a9f5320ba5e056b556454543dd5b679d5ce1c4f` | None: only its `copyright` file, the notice of `libgcc-s1` and `libstdc++6` | As above |

  aarch64 (arm64), the same versions from `http://ports.ubuntu.com/ubuntu-ports/` (decision 123); interpreter at `lib/ld-linux-aarch64.so.1`; same libraries and licences:

  | Package (path in the archive) | SHA-256 |
  | -- | -- |
  | `pool/main/g/glibc/libc6_2.39-0ubuntu8.13_arm64.deb` | `c8440b6380f1a4a541cab5f7b9beac779f8d60a783aa2f93e54e217da6d6f1b8` |
  | `pool/main/g/gcc-14/libgcc-s1_14.2.0-4ubuntu2~24.04.1_arm64.deb` | `5b191f79ad985a9a653dbba45214619f729f9178a9bdf92f7c68db06c50d070b` |
  | `pool/main/g/gcc-14/libstdc++6_14.2.0-4ubuntu2~24.04.1_arm64.deb` | `f84a05ac45a6884109b6527e911081a38263b89e042fc94a338cf975f61a330c` |
  | `pool/main/i/icu/libicu74_74.2-1ubuntu3.3_arm64.deb` | `a5abce487148a526b674ada9f9e01506055d5f66ff3dcc540cb0c507d8cd1b73` |
  | `pool/main/g/gcc-14/gcc-14-base_14.2.0-4ubuntu2~24.04.1_arm64.deb` | `bddbe21061fdc73a23e7de79ece91693bf61aa22d634d1c69c5048385c114968` |

  Each copy carries its licence notices (decision 118): the script copies the `copyright` files of `libc6`, `gcc-14-base` and `libicu74` to `usr/share/doc/<package>/copyright` in the artifact.

YARP, gRPC libraries and Polly are not allowed; we build their equivalents.

## Build, test and CI tools (never ship)

- BenchmarkDotNet
- xUnit, including its runner `xunit.runner.visualstudio`
- coverlet
- GitHubActionsTestLogger
- ReportGenerator
- Gitleaks
- `Microsoft.NET.Test.Sdk`
- `Microsoft.AspNetCore.Mvc.Testing`
- `Microsoft.CodeAnalysis.CSharp` (the Roslyn compiler API), referenced only by `src/Crossdock.Rpc.Analyzers`, ARCH 8's chatty-interface analyzer, and its tests. The analyzer runs inside the compiler at build time and never ships in the app (approved by the user on 2026-12-13, JAM-675 decision 7). Its tests drive it through the same package's `CSharpCompilation`, with no other testing package.
- `dotnet-ef`, the EF Core command-line tool that creates migrations (`.config/dotnet-tools.json`)
- GitHub Actions, pinned to commit SHAs with the version in a comment: `actions/checkout`, `actions/setup-dotnet`, `actions/cache`, `actions/upload-artifact` and `actions/download-artifact`
- `rustup-init`, which installs the pinned Rust toolchain. CI downloads a pinned copy and checks its SHA-256.
- Git LFS, for proof-of-done media (`docs/proof/media/**`, `.gitattributes`), spike datasets (`benchmarks/data/`, CLAUDE.md rule 18), the pinned Unicode and CLDR data files over 1 MB (`crossdb/data/`, DB 24, user-approved 2026-12-08) and SQLite's sqllogictest scripts (`crossdb/testing/crossdb-logic/data/sqllogictest/`, DB 6, JAM-733), and the JSON-Schema-Test-Suite and test262's RegExp tests (`crossdb/data/json-schema-test-suite/`, `crossdb/data/test262/`, DB 18, JAM-745)

## CrossDB only (never ship)

- Clippy and rustfmt, components of the pinned Rust toolchain.
- For its tests and benchmarks only:
  - SQLite, PostgreSQL and SQL Server, as reference oracles and for comparisons. In CI, PostgreSQL comes from apt.postgresql.org (PGDG), pinned to one exact package per Ubuntu release (the same upstream release on each), its repository key checked by fingerprint (DB 6, JAM-733, approved 2026-12-09)
  - TLC (the TLA+ model checker) and the Java runtime it needs
  - Miri
  - `fio`
  - the YCSB tool
  - Apache Arrow and DuckDB, as reference readers (DuckDB also as a speed competitor)
  - SQLite's public-domain sqllogictest scripts
  - the JSON-Schema-Test-Suite (json-schema-org, MIT licence), its `validation/tests` at a pinned commit in `crossdb/data/json-schema-test-suite/`, in Git LFS, for Draft 2020-12 validation (user-approved, DB 18 decision 52, JAM-745)
  - test262 (tc39, Ecma International's BSD licence), its `test/built-ins/RegExp` directory at a pinned commit in `crossdb/data/test262/`, in Git LFS, the conformance suite of the ECMA-262 regex engine (CLAUDE.md rule 19; user-approved 2026-12-13, DB 18 decision 215, JAM-745)
  - the platform C compiler, to build the `sqlite3` oracle from SQLite's official amalgamation (DB 6, JAM-733, approved 2026-12-09): the system `cc` (gcc) on Linux and MSVC `cl.exe` (Visual Studio Build Tools) on Windows. The DB 4 rival harness also builds its reference C with the system compiler. DB 27 (JAM-754, decision 15, approved by the user) builds the C ABI conformance driver and the header check with the same compilers: GCC with `-std=c11 -Wall -Wextra -Werror -pedantic` and `cl.exe` with `/std:c11 /W4 /WX`
  - the OpenSSL command line (`openssl dgst -sha3-256`), to check the SQLite download against the SHA3-256 that sqlite.org publishes (DB 6, JAM-733, approved 2026-12-09)
  - the reference and competitor code of the DB 4 primitives, built locally from pinned sources and never committed: the SipHash authors' reference C (veorq/SipHash); the FastLanes authors' C++ (cwida/FastLanes); corsix/fast-crc32; Intel ISA-L; the xxHash library (Cyan4973/xxHash), without the GPL `xxhsum` tool; Google Highway; MaskedVByte; SPIDER, sux and pasta (with its pasta-toolbox/utils and tlx dependencies) for rank and select; DuckDB's official prebuilt library; NASM, the assembler ISA-L needs; and, in a separate cargo project outside the std-only workspace, the Rust crates `varint-simd`, `bumpalo`, `crossbeam-epoch` and `seize`
  - the Linux NFS server (`nfs-kernel-server`), for loopback network-storage tests in CI
  - ICU4C (the Unicode Consortium's International Components for Unicode for C/C++), built locally from a pinned source and never committed: the differential fuzzing reference for `crossdb-unicode` (CLAUDE.md rule 19) and the rival in its spikes (user-approved 2026-12-08, DB 24, JAM-751)
  - ICU4X 2.4 (the Unicode Consortium's Rust internationalization library), pinned by version and lockfile in a separate cargo project outside the std-only workspace (`benchmarks/crossdb-unicode-rivals`): a rival in the `crossdb-unicode` spikes (user-approved 2026-12-09, JAM-942)
  - `protoc` (Google's Protocol Buffers compiler, from the CI runner's Ubuntu release) and the OpenTelemetry protocol definitions (open-telemetry/opentelemetry-proto, tag v1.12.0), fetched in CI only: `protoc --decode` checks the OTLP encoder's output against the specification's `.proto` files (user-approved 2026-12-09, DB 11, JAM-738)
  - the reference LZ4 command-line tool `lz4` (lz4/lz4, BSD-2-Clause), from the CI runner's Ubuntu release: `crossdb-compress`'s tests compress and decompress with it to check `lz4-block/1` in both directions; locally the tests skip when it is missing (user-approved 2026-12-12, decision 132, DB 18, JAM-745)

None of them ships or appears in the product's bill of materials.

## Messaging benchmarks only (never ship)

These are same-machine competitors:

- Wolverine: WolverineFx, WolverineFx.Sqlite and WolverineFx.EntityFrameworkCore
- MassTransit 8: MassTransit and MassTransit.EntityFrameworkCore
- Brighter: Paramore.Brighter with its SQLite outbox and inbox and its ServiceActivator packages

None of them ships.

## CrossDB transport spike only (never ship)

A same-machine rival in spike JAM-951 (the C ABI async transport, `benchmarks/Crossdock.CrossDb.Transport.Spike`), user-approved 2026-12-09:

- Disruptor-net: the `Disruptor` package, version 6.0.1

It never ships, and nothing in `src/` or `crossdb/` references it.

## Data

Published standards data and public benchmark datasets may be used as data, with their licences recorded.

- **Standards data:** NIST's CAVP SHA-512 response files (SHAVS; FIPS 180-4 conformance), RFC 8032's Ed25519 test vectors (section 7.1) and Project Wycheproof's Ed25519 vectors (Apache 2.0), for `crossdb-crypto` (ARCH 59, JAM-727, user-approved 2026-12-09); the Unicode Character Database; the Unicode Collation Algorithm data files (DUCET `allkeys.txt` and `CollationTest`, from unicode.org/Public/UCA); CLDR's collation tailoring data, and CLDR's exemplar-character data for benchmark workloads only (for spike JAM-942's corpus, the `common/main` files of every locale CLDR rates "modern"; user-approved 2026-12-09) (all under the Unicode License v3; user-approved 2026-12-08, DB 24, JAM-751); ICU's collation test file (`icu4c/source/test/testdata/collationtest.txt` at tag `release-79.1`, Unicode License v3), test-only, pinned in `crossdb/data/icu/` (user-approved 2026-12-10, DB 24, JAM-751); CLDR's locale metadata that resolves collation names: parent locales, BCP 47 collation keys, region validity, region aliases and likely subtags (`supplementalData.xml`, `bcp47/collation.xml`, `validity/region.xml`, `supplementalMetadata.xml`, `likelySubtags.xml`; Unicode License v3; region validation and aliases user-approved 2026-12-09, JAM-947); the JSON Schema 2020-12 meta-schemas (the dialect meta-schema and its eight vocabulary meta-schemas from json-schema.org, BSD 3-clause, chosen from BSD 3-clause or AFL 3.0), shipped: pinned in `crossdb/data/json-schema/2020-12/`, embedded in `crossdb-exec`, with the licence reproduced in `crossdb/NOTICE` (user-approved 2026-12-14, DB 18 decision 224, JAM-745); libc-test's double-precision math vectors for `sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `atan2`, `exp`, `log`, `log10` and `pow` (its `sanity/`, `special/` and `ucb/` sets, under libc-test's MIT licence and, for `ucb/`, Sun's ucbtest notice; not its GPL `crlibm/` set), test-only, pinned in `crossdb/data/libc-test/` for `crossdb-prims`' libm (user-approved 2026-12-12, DB 18, JAM-745); the IANA time zone database, NIST and Wycheproof test vectors, TPC and LDBC specs and data.
- **Linux system call tables:** the system call names and numbers of two Ubuntu 24.04 packages of the Linux 6.8 UAPI headers (GPL-2.0 WITH Linux-syscall-note), generated into `arch/tools/arch-run/seccomp/`; the packages themselves are not kept in the repo or shipped (ARCH 59, JAM-727, user-approved 2026-12-09):
  - x86_64 (`x86_64.tbl`, decision 81): `linux-libc-dev` 6.8.0-155.155, `<asm/unistd_64.h>`, from http://archive.ubuntu.com/ubuntu/pool/main/l/linux/linux-libc-dev_6.8.0-155.155_amd64.deb (SHA-256 `e262d0bc15e79084d4d2b4f56bb208716f2cc4d4361309d9a6ea7d6a01f00a40`, as listed in the archive's package index).
  - aarch64 (`aarch64.tbl`, decision 78): `linux-libc-dev-arm64-cross` 6.8.0-25.25cross1, `<asm/unistd.h>`, from http://archive.ubuntu.com/ubuntu/pool/main/c/cross-toolchain-base/linux-libc-dev-arm64-cross_6.8.0-25.25cross1_all.deb (SHA-256 `6a5a00b8ba8de66862e05493def87a5cbbb23b949601e45a5e3cbde56505cb6b`).
- **Benchmark datasets:** IMDB / Join Order Benchmark, ANN, TREC, FSST and ALP, UBL and cXML, OGC samples.
