#!/usr/bin/env bash
# Builds ICU4C (fetched by fetch.sh) as static libraries and the shim into build/, for the Rust harness in src/.
# ICU4C and the shim are compiled with clang -O3 -march=native, ICU's strongest build for the machine running the
# benchmark. ICU is configured and compiled out of tree in $ICU_BUILD_DIR (default: under $HOME, off the Windows
# file system under WSL), then installed into build/icu. Test-only, never shipped (CLAUDE.md rules 12 and 17).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
src="$here/vendor/icu/icu4c/source"
b="$here/build"
obj="${ICU_BUILD_DIR:-$HOME/crossdb-unicode-rivals-icu}"
[ -d "$src" ] || { echo "run fetch.sh first" >&2; exit 1; }
rm -rf "$b" "$obj" && mkdir -p "$b/obj" "$obj"
# ICU's configure scripts do not quote paths, so the source and the install prefix are reached through symlinks whose
# paths have no spaces.
ln -s "$src" "$obj/src"
ln -s "$b" "$obj/out"
export CC=clang CXX=clang++
export CFLAGS="-O3 -march=native -DNDEBUG" CXXFLAGS="-O3 -march=native -DNDEBUG"
(
  cd "$obj"
  mkdir build && cd build
  ../src/runConfigureICU Linux --prefix="$obj/out/icu" --enable-static --disable-shared --disable-tests \
    --disable-samples --disable-extras --disable-icuio --disable-layoutex >/dev/null
  make -s -j"$(nproc)" >/dev/null
  make -s install >/dev/null
)
$CC $CFLAGS -I"$b/icu/include" -c "$here/shim/icu.c" -o "$b/obj/icu.o"
ar rcs "$b/librvicu.a" "$b/obj/icu.o"
echo "built ICU $(grep -o 'U_ICU_VERSION "[^"]*"' "$b/icu/include/unicode/uvernum.h") into $b with $($CC --version | head -1)"
