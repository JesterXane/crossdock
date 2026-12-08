#!/usr/bin/env bash
# Builds the rivals (build.sh) and the harness, then runs the head-to-head. Arguments go to the harness
# (--cpu, --quick, --only, --summary). The harness is built with -C target-cpu=native: varint-simd only uses SIMD
# when the target features are enabled at compile time, so every rival gets its strongest build; CrossDB's
# kernels choose their tier at run time either way.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
[ -f "$here/build/librivals.a" ] || bash "$here/build.sh"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/crossdb-rivals-target}"
RUSTFLAGS="-C target-cpu=native" cargo build -q --release --locked --manifest-path "$here/Cargo.toml"
"$CARGO_TARGET_DIR/release/crossdb-rivals" "$@"
