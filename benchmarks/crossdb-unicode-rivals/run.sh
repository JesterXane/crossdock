#!/usr/bin/env bash
# Builds ICU4C and the shim (build.sh, once) and the harness, then runs the head-to-head. Arguments go to the harness
# (--cpu, --quick, --seed, --out). ICU4C is compiled with -O3 -march=native, its strongest build. The Rust harness,
# and with it CrossDB's designs and ICU4X, is compiled for the baseline x86-64 CPU, the build that ships.
# CROSSDB_RIVALS_NATIVE=1 compiles it with -C target-cpu=native instead (kept for the record only).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
[ -f "$here/build/librvicu.a" ] || bash "$here/build.sh"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/crossdb-unicode-rivals-target}"
if [ "${CROSSDB_RIVALS_NATIVE:-0}" = 1 ]; then
  export CARGO_TARGET_DIR="$CARGO_TARGET_DIR-native"
  export RUSTFLAGS="-C target-cpu=native"
fi
cargo build -q --release --locked --manifest-path "$here/Cargo.toml"
"$CARGO_TARGET_DIR/release/crossdb-unicode-rivals" "$@"
