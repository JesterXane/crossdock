#!/usr/bin/env bash
# The JAM-942 visual demo's steps (recorded with TermRecord; see docs/proof/JAM-942.md, Visual demo). Test-only.
#   demo.sh quick           a 1 MiB run on this machine, showing only the primary case's lines as M code points/s
#   demo.sh summary <arch>  the primary case and its paired speed-ups from the GitHub run's raw lines
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
target="${CARGO_TARGET_DIR:-$HOME/crossdb-unicode-rivals-target}"
case "${1:-}" in
  quick)
    echo "1 MiB corpora, 3 rounds, CPU 1: UTF-8 text, mixed corpus, all ten properties (not the spike's numbers)"
    bash "$here/run.sh" --quick --cpu 1 \
      | grep 'group=utf8 name="combined" .* size=mixed ' \
      | sed -E 's/.*tier=(.*) size=mixed elements=([0-9]+) .*median_ns=([0-9.]+).*/\2 \3 \1/' \
      | awk '{ rate = $1 / $2 * 1000; $1 = ""; $2 = ""; sub(/^  /, ""); printf "%10.1f  %s\n", rate, $0 }' \
      | sort -rn
    ;;
  summary)
    arch="${2:?summary <x86-64|arm64>}"
    raw="$here/../../docs/proof/media/JAM-942/raw-$arch.txt"
    "$target/release/summarize" "$raw" > "/tmp/jam942-summary-$arch.md"
    echo "GitHub run 48354803789, $arch, 10 processes: UTF-8 text, mixed corpus, all ten properties"
    awk -F' *[|] *' '
      /^### utf8 \/ mixed \/ combined$/ { on = 1; next }
      on && /^### / { on = 0 }
      on && /^[|] [^-]/ && $2 != "design" { printf "  %-30s %7s Mcp/s   vs proven %6s   rule 18: %s\n", $2, $6, $7, $8 }
    ' "/tmp/jam942-summary-$arch.md"
    echo
    echo "Paired speed-ups, our two fastest designs (baseline time / design time, within each process):"
    awk -F' *[|] *' '$2 == "utf8 / mixed" && ($3 == "combined record" || $3 == "UTF-8-driven") {
      printf "  %-16s vs %-28s %s  99%% CI %s\n", $3, $4, $6, $7 }' "/tmp/jam942-summary-$arch.md"
    ;;
  *)
    echo "usage: demo.sh quick | summary <x86-64|arm64>" >&2
    exit 2
    ;;
esac
