---
ticket: JAM-48
title: Document the Linear-only process for tickets with no repo changes
summary: CLAUDE.md and the wiki describe the Linear-only path (no branch or PR; the user sets Done) for tickets with no repo changes
---

# Proof of done: JAM-48, Document the Linear-only process for tickets with no repo changes

- **Issue:** https://linear.app/jgodowns/issue/JAM-48/document-the-linear-only-process-for-tickets-with-no-repo-changes
- **Branch:** `jamesgodowns21/jam-48-document-the-linear-only-process-for`, created from `origin/main` at `772ce08`

## Summary

JAM-9 (LinkedIn) changed nothing in the repo. During that ticket the user chose to keep the proof of such tickets in Linear only and to move them to Done themselves, rather than opening an empty branch and PR. CLAUDE.md required a branch, a PR and a committed proof for every ticket, so this ticket writes down the exception.

## Steps

| Step | Status |
| -- | -- |
| Add the exception to CLAUDE.md: no branch or PR; proof document and file in Linear only; the user moves the ticket to Done | Done: new section "Tickets with no repo changes" |
| Update the status flow and proof-of-done sections to match | Done |
| Update the wiki's delivery workflow | Done: `docs/wiki/Architecture.md` |

## Done-when evidence

**Done when:** CLAUDE.md and the wiki describe both paths, and the PR is merged.

- `CLAUDE.md` has a new section, "Tickets with no repo changes". The Status flow and Proof of done sections point to it, and the Wiki heading notes that tickets with no PR leave the wiki unchanged.
- `docs/wiki/Architecture.md` describes the Linear-only path in "Delivery workflow".
- The PR merge and the wiki publish are recorded in the Merged section that the post-merge workflow adds.

The change is docs only, so the CI check **Build and test** covers it.

## Commits and branch

| Commit | Message |
| -- | -- |
| (this commit) | JAM-48: Document the Linear-only process for tickets with no repo changes |

## Files changed

| File | Change |
| -- | -- |
| `CLAUDE.md` | Changed: new section "Tickets with no repo changes"; Status flow, Proof of done and Wiki headings point to it |
| `docs/wiki/Architecture.md` | Changed: Delivery workflow paragraph |
| `docs/proof/JAM-48.md` | Added |

## Decisions

| Decision | Options weighed | Approved by |
| -- | -- | -- |
| Tickets with no code changes: proof in Linear only; the user moves them to Done | Full process (branch, proof, PR); Linear only | User (during JAM-9) |
| Make the change now, in its own ticket | — | User ("Make Claude change") |
| Exact wording, and that a ticket needing any repo change takes the normal path | — | Claude. **Open for review in the PR.** |
| "Files changed" in a Linear-only proof lists the changes made outside the repo | — | Claude, following the JAM-9 proof. **Open for review.** |

## Open items

- **Study:** none.
