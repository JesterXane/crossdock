#!/usr/bin/env bash
# Fetches the DB 79 (JAM-806) compression datasets from their pinned commits into vendor/ (git-ignored, never
# committed) and checks every file against SHA256SUMS. Licences and origins: README.md. Safe to re-run: a file that
# already matches its SHA-256 is left alone.
set -euo pipefail
cd "$(dirname "$0")"

fsst=https://raw.githubusercontent.com/cwida/fsst/e638d4cf8c26129d73c242a4127b42b975de5b63/paper/dbtext
alp=https://raw.githubusercontent.com/cwida/ALP/31ca0ed11c93c99d3f5b5c30e01a3e1c3832d3ce/data/1_rg_data_sample

dbtext=(c_name chinese city credentials email faust firstname genome hamlet hex japanese l_comment lastname location
  movies ps_comment street urls urls2 uuid wiki wikipedia yago)
alp_samples=(bitcoin_transactions_f_tw.bin city_temperature_f_tw.bin food_prices_tw.bin gov26_tw.bin nyc29_tw.bin)

fetch() { # <url> <path>
  if [ -f "$2" ] && grep " $2\$" SHA256SUMS | sha256sum -c --status; then
    echo "ok       $2"
    return
  fi
  mkdir -p "$(dirname "$2")"
  curl -sSfL -o "$2" "$1"
  echo "fetched  $2"
}

for f in "${dbtext[@]}"; do fetch "$fsst/$f" "vendor/dbtext/$f"; done
for f in "${alp_samples[@]}"; do fetch "$alp/$f" "vendor/alp/$f"; done
sha256sum -c --quiet SHA256SUMS && echo "every file matches SHA256SUMS"
