#!/usr/bin/env bash
# Fetches the pinned ICU4C source of the JAM-942 rivals into vendor/ (git-ignored, never committed). CLAUDE.md rules
# 12 and 17: a test-only competitor, built locally, never shipped. ICU 79.1 (tag release-79.1: Unicode 18, CLDR 49,
# the same data as crossdb-unicode), approved by the user on 2026-12-09. Only icu4c/ and the LICENSE its install
# step copies are checked out (sparse, blobs fetched on demand). ICU4X 2.4 comes from crates.io through Cargo.lock. Safe to re-run.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p vendor
url=https://github.com/unicode-org/icu.git
commit=ddc6b66926bfac6036144ca9902992a0d6d50af9 # release-79.1
dir=vendor/icu
paths=(/icu4c/ /LICENSE)
if [ -d "$dir/.git" ] && [ "$(git -C "$dir" rev-parse HEAD)" = "$commit" ]; then
  git -C "$dir" sparse-checkout set --no-cone "${paths[@]}"
  echo "ok       icu $commit"
  exit 0
fi
rm -rf "$dir"
git init -q "$dir"
git -C "$dir" remote add origin "$url"
git -C "$dir" sparse-checkout set --no-cone "${paths[@]}"
git -C "$dir" fetch -q --depth 1 --filter=blob:none origin "$commit"
git -C "$dir" checkout -q FETCH_HEAD
echo "fetched  icu $commit"
