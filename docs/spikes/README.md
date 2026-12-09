# Spikes

A spike decides how one component is built: our own from-scratch implementation of the best proven design, or a new design of our own (CLAUDE.md rule 18). The procedure is in the `design-round` skill (`.claude/skills/design-round/SKILL.md`). Each spike writes its report as `docs/spikes/<name>.md`.

## Spike list

For a component on this list, no design is adopted until its spike has run. The user approves every addition.

| Component | Added by | Spike ticket | Report | Decision |
| -- | -- | -- | -- | -- |
| Code-point lookup tables (`crossdb-unicode`) | DB 24 (JAM-751) design round, 2026-12-08 | JAM-942 | [`unicode-tables.md`](unicode-tables.md) | the combined record (the user, 2026-12-09) |
| Unicode normalization (`crossdb-unicode`) | DB 24 (JAM-751) design round, 2026-12-08 | JAM-943 | `unicode-normalization.md` (planned) | pending |
| Collation sort-key generation (`crossdb-unicode`) | DB 24 (JAM-751) design round, 2026-12-08 | JAM-944 | `collation-sort-keys.md` (planned) | pending |
| CrossQL lexer and parser | DB 167 (JAM-894) design round, 2026-12-09 | JAM-972 | `crossql-parser.md` (planned) | deferred to the final phase by rule 20 (user, 2026-12-09); runs in JAM-998. DB 35 builds the proven design. |
| C ABI async transport (`crossdb-ffi`) | DB 27 (JAM-754) design round, 2026-12-09 | JAM-951 | `ffi-async-transport.md` (planned) | pending |
| C ABI async transport (`crossdb-ffi`) | DB 27 (JAM-754) design round, 2026-12-09 | JAM-951 | `ffi-async-transport.md` | Candidate 2 (SQ/CQ rings, adaptive spin-then-park); sibling-thread placement opt-in (user, 2026-12-09) |
| C ABI async transport (`crossdb-ffi`) | DB 27 (JAM-754) design round, 2026-12-09 | JAM-951 | `ffi-async-transport.md` | Provisional: candidate 2 (SQ/CQ rings, adaptive spin-then-park); sibling-thread placement opt-in (user, 2026-12-09). Local numbers not verified; final choice in JAM-997 (rule 20) |
| C ABI async transport (`crossdb-ffi`) | DB 27 (JAM-754) design round, 2026-12-09 | JAM-951 | `ffi-async-transport.md` | DB 27 builds the proven design (completion queue drained through poll/wait exports), rule 22 (user, 2026-12-09). Candidate 2 (SQ/CQ rings, adaptive spin-then-park) won the local run, which is not verified; it is a possible post-MVP switch decided in JAM-997 (rule 20) |

Components are added during an epic's stack prediction or a ticket's design round.
