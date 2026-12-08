#!/usr/bin/env bash
# Builds Intel ISA-L's static library with its own Unix makefile (needs NASM).
set -euo pipefail
cd "$(dirname "$0")/vendor/isa-l"
make -s -j"$(nproc)" -f Makefile.unx lib >/dev/null
ls -l bin/isa-l.a
