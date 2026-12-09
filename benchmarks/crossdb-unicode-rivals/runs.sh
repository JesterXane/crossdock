#!/usr/bin/env bash
# The JAM-942 protocol: 10 separate processes, one after another, each pinned to the same CPU and each running every
# case interleaved (run.sh); then the summary (summarize) of the 10 process medians per case, with Student-t 99%
# confidence intervals. Usage: runs.sh <out dir> [cpu] [runs]. Test-only, never shipped.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
out="$1"
cpu="${2:-2}"
runs="${3:-10}"
mkdir -p "$out"
raw="$out/raw.txt"
: > "$raw"
for k in $(seq 1 "$runs"); do
  echo "run $k of $runs: $(date -u +%FT%TZ)"
  bash "$here/run.sh" --cpu "$cpu" --run "$k" --out "$raw" > "$out/run$k.log"
done
"${CARGO_TARGET_DIR:-$HOME/crossdb-unicode-rivals-target}/release/summarize" "$raw" > "$out/summary.md"
echo "summary: $out/summary.md"
