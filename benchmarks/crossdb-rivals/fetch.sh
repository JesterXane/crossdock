#!/usr/bin/env bash
# Fetches the pinned sources of the DB 4 (JAM-731) rivals into vendor/ (git-ignored, never committed). CLAUDE.md
# rules 12 and 17: test-only competitors, built locally, never shipped. Each was approved by the user on 2026-12-07.
# Safe to re-run: a repo already at its pin is left alone.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p vendor

# name                     repository                                        commit
pins=(
  "fast-crc32              https://github.com/corsix/fast-crc32.git          13f5289ceb6065d014f9e1e64f161ea7a926c3b7"
  "isa-l                   https://github.com/intel/isa-l.git                5f6e81769311885a227c13ebebd9e3844663201e"
  "xxHash                  https://github.com/Cyan4973/xxHash.git            2ec67caeb18ec15ae60c0853174331089acddfc0"
  "SipHash                 https://github.com/veorq/SipHash.git              32d067603b93b47828700880649198e0bfbbcffa"
  "FastLanes               https://github.com/cwida/FastLanes.git            916286313e0c0a43ee6f990a098b1727b36e1a76"
  "highway                 https://github.com/google/highway.git             e357fd6225b354bc496f2ace95a93d393559ef4a"
  "MaskedVByte             https://github.com/lemire/MaskedVByte.git         e2298b7a28002e08f3f74755353b7229bfe6475b"
  "sux                     https://github.com/vigna/sux.git                  568903f1b7957ef03620ebad65d6ef68e031fef9"
  "bit_vector              https://github.com/pasta-toolbox/bit_vector.git   3ffb6e5a2e58c76425de8197bfe554eb1bf9fd94"
  "pasta-toolbox-utils     https://github.com/pasta-toolbox/utils.git        32ee848255ee05448220155ab545cc5ef240f78a"
  "tlx-tlx                 https://github.com/tlx/tlx.git                    154b427a6f9fd84448e6fd27b134fb84240523cf"
)

for line in "${pins[@]}"; do
  read -r name url commit <<<"$line"
  dir="vendor/$name"
  if [ -d "$dir/.git" ] && [ "$(git -C "$dir" rev-parse HEAD)" = "$commit" ]; then
    echo "ok       $name $commit"
    continue
  fi
  rm -rf "$dir"
  git init -q "$dir"
  git -C "$dir" remote add origin "$url"
  git -C "$dir" fetch -q --depth 1 origin "$commit"
  git -C "$dir" checkout -q FETCH_HEAD
  echo "fetched  $name $commit"
done

# DuckDB v2.0.1's official prebuilt shared library (the release has no source amalgamation).
duck=vendor/duckdb/duckdb-shared-libs-linux-amd64.tar.gz
sha=e25502612fed533a243b61f23a2a574daad030e7e88906222a5f0ab30d06769e
if [ ! -f "$duck" ] || ! echo "$sha  $duck" | sha256sum -c --status; then
  mkdir -p vendor/duckdb
  curl -sSL -o "$duck" https://github.com/duckdb/duckdb/releases/download/v2.0.1/duckdb-shared-libs-linux-amd64.tar.gz
fi
echo "$sha  $duck" | sha256sum -c
tar -xzf "$duck" -C vendor/duckdb
