#!/usr/bin/env bash
# Finds corsix/fast-crc32's fastest CRC32C variant on this machine with the project's own sweep (its Makefile's
# `sweep` target, restricted to `-i sse` because this CPU has no AVX-512). The ten best are in ab_top10.csv; a longer
# run of those picks the rival `build.sh` compiles (crc32-variant.txt).
set -euo pipefail
cd "$(dirname "$0")/vendor/fast-crc32"
make -s autobench generate
./autobench -r=1 -d=100ms -f=csv -i sse -p crc32c -a 'v0:12x2?s0:3x2:4?k4096?e?' --assume-correct > ab_sweep.csv
grep -v '!' ab_sweep.csv | sort -n -k 2 -t ',' | tail -10 | tee ab_top10.csv
# A longer run (5 rounds of 1 s) of the ten best; the fastest goes to crc32-variant.txt.
./bench -r=5 -d=1s -f=csv --assume-correct -- $(cut -d, -f1 ab_top10.csv | sed 's|^|./|') | grep -v '^\./bench' \
  | sort -n -k 2 -t ',' | tee ab_final.csv
tail -1 ab_final.csv | sed -E 's/^ab_sse_crc32c_(.*)\.so,.*/\1/' > ../../crc32-variant.txt
echo "chosen: $(cat ../../crc32-variant.txt)"
