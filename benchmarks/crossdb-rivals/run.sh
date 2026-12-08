#!/usr/bin/env bash
# Builds the rivals (build.sh) and the harness, then runs the head-to-head. Arguments go to the harness
# (--cpu, --quick, --only, --summary). The C and C++ rivals are compiled with -O3 -march=native, their strongest
# build. The Rust harness, and with it CrossDB, is compiled for the baseline x86-64 CPU, the build that ships:
# CrossDB's kernels choose their tier at run time. CROSSDB_RIVALS_NATIVE=1 compiles the harness with
# -C target-cpu=native instead; the varint-simd crate only uses SIMD when its target features are enabled at
# compile time, so its rows are only meaningful then.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
[ -f "$here/build/librivals.a" ] || bash "$here/build.sh"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/crossdb-rivals-target}"
if [ "${CROSSDB_RIVALS_NATIVE:-0}" = 1 ]; then
  export CARGO_TARGET_DIR="$CARGO_TARGET_DIR-native"
  export RUSTFLAGS="-C target-cpu=native"
fi
cargo build -q --release --locked --manifest-path "$here/Cargo.toml"
"$CARGO_TARGET_DIR/release/crossdb-rivals" "$@"
