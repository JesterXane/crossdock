# SQLite sqllogictest scripts (DB 6, JAM-733)

Test data for `crossdb-logic`'s sqllogictest reader. Test-only; never shipped (rule 12, CrossDB test-only list:
"SQLite's public-domain sqllogictest scripts").

- **Source:** the sqllogictest Fossil repository, <https://www.sqlite.org/sqllogictest/>, trunk check-in
  `ab599cbdd0976a63c5cfc7755588f716a7621f27` (2026-10-07 13:13:26 UTC, "Merge the 3.54.0 beta sources for testing").
- **Files:** `test/select1.test` to `test/select5.test`, the 12 scripts in `test/evidence/`, and the repository's
  `COPYRIGHT.md` and `about.wiki` (the format's documentation), unchanged. The other 603 files of the test tree
  (`test/index/` and `test/random/`, about 1.1 GB) are not included (user decision, 2026-12-09).
- **Integrity:** `SHA1SUMS` holds each file's SHA-1 as listed in the check-in's Fossil manifest (Fossil names
  artifacts by their SHA-1 here). Check with `sha1sum -c SHA1SUMS` in this folder. The `slt` tests check that all 17 scripts are
  present (not LFS pointers), read cleanly, and hold the 7,393 hashed results counted when they were chosen.
- **Licence:** `COPYRIGHT.md` (2008, D. Richard Hipp): free software, redistribute or modify as you see fit, no
  attribution required, under whichever of GPL, BSD, MIT or CC0 best applies.
- **How it was fetched (2026-12-09):** the Fossil server answers scripted requests with a browser check, and its
  tarballs need a login, so each file was fetched from its `/raw/<path>?ci=<check-in>` page in a browser, after the
  user passed the browser check by hand. The SHA-1s were then checked against the manifest
  (`/raw/<check-in>`).
- **Storage:** Git LFS (`.gitattributes`). Run `git lfs pull --include "crossdb/testing/crossdb-logic/data/sqllogictest/**"` to
  fetch them; without them the `slt` tests skip, unless `CROSSDB_ORACLES_REQUIRED=1`.
