<!--
Title: `JAM-N: <step> <title>` (CLAUDE.md, Pull requests). The squash commit takes this title.
-->

## Ticket

- Linear: https://linear.app/jgodowns/issue/JAM-N
- Proof of done: `docs/proof/JAM-N.md`

## Checklist

- [ ] `dotnet build` and `dotnet test` pass (and, when `crossdb/` changes, the cargo commands in `.claude/rules/crossdb.md`).
- [ ] The wiki is updated in this PR (`docs/wiki/`).
- [ ] The proof of done is complete (`ticket-wrap-up` skill).

## CrossDB format change (rule 14)

Fill this in when the PR adds or changes a byte that CrossDB writes to disk or the wire. Otherwise delete it. The policy is on the wiki page CrossDB-Storage-Format, section "Format policy". `crossdb-policy formats` checks what a machine can check.

- [ ] The format's section or `<Name>-Format` page was written **before** the code, and a new version has its own section.
- [ ] `crossdb/formats.txt` has the format's line, with its fuzz target; a new version is in a new write epoch in `crossdb-prims::format::EPOCHS`.
- [ ] The new version's golden directory (`<crate>/golden/<id>/v<N>/`) has its files and `DIGESTS`; no existing golden file was changed or deleted.
- [ ] The decoder rejects bad input with the offset and field, never panics, and has a fuzz target and rejection tests.
- [ ] A source change that leaves the bytes unchanged carries the commit trailer `Format-unchanged: <id>/<version> <reason>`.
