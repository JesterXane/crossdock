---
ticket: JAM-47
title: Make the repo view-only (all rights reserved)
summary: MIT license replaced with all rights reserved; issues, projects and outside PRs turned off so the public repo is view-only
---

# Proof of done: JAM-47, Make the repo view-only (all rights reserved)

- **Issue:** https://linear.app/jgodowns/issue/JAM-47/make-the-repo-view-only-all-rights-reserved
- **Branch:** `jamesgodowns21/jam-47-make-the-repo-view-only-all-rights`, created from `origin/main` at `a8c29ca`

## Summary

The user asked that viewers of the repo can only view the content, not check it out or modify it. The repo stays public, because it's featured on LinkedIn. A public GitHub repo can always be cloned, and GitHub doesn't let a personal public repo turn off forking. Within that limit, this ticket did two things. It took away the legal right to reuse the code, by replacing the MIT license with an all-rights-reserved notice. And it removed every way outsiders could change or post to the repo, through GitHub settings applied on 2026-12-05.

## Steps

| Step | Status |
| -- | -- |
| Replace the MIT `LICENSE` with the all-rights-reserved notice | Done |
| Add the README sentence | Done |
| Record the GitHub settings already applied | Done: below |

## Done-when evidence

**Done when:** GitHub shows the new license in the sidebar, the README shows the sentence, and the settings above are confirmed.

Settings, checked through the GitHub API on this branch before merge:

```
> gh api repos/JesterXane/crossdock --jq '{visibility, has_issues, has_projects, has_wiki, license: .license.spdx_id}'
{"has_issues":false,"has_projects":false,"has_wiki":true,"license":"MIT","visibility":"public"}

> gh api repos/JesterXane/crossdock/interaction-limits
{"limit":"collaborators_only","origin":"repository","expires_at":"2027-06-05T21:35:17Z"}
```

`license` still reads `MIT` here because `main` still has the old file. After the merge, GitHub no longer recognises a standard license and the sidebar changes. That post-merge state goes in the Merged section.

Settings applied through the GitHub web UI, each confirmed on screen:

- **Pull request permissions:** "Creation allowed by: Collaborators only". GitHub showed a saved check mark.
- **Wikis:** "Restrict editing to collaborators only" was already checked.

What viewers can and can't do now:

| Action by a non-collaborator | Result |
| -- | -- |
| View code, README, wiki, PRs | Allowed |
| Push, or merge to `main` | Blocked: not a collaborator; `main` is protected |
| Edit the wiki | Blocked: restricted to collaborators |
| Open an issue | Blocked: Issues is off |
| Open a PR | Blocked: PR creation is collaborators only |
| Comment | Blocked until 2027-06-05: interaction limits |
| Clone, download, fork | Still technically possible; can't be blocked on a public repo |
| Reuse or modify the code legally | Not permitted: all rights reserved |

## Commits and branch

| Commit | Message |
| -- | -- |
| (this commit) | JAM-47: Replace the MIT license with all rights reserved |

## Files changed

| File | Change |
| -- | -- |
| `LICENSE` | Replaced: MIT → all rights reserved |
| `README.md` | Changed: "The code is public for viewing only; all rights reserved." |
| `docs/wiki/Home.md` | Changed: License link |
| `docs/proof/JAM-47.md` | Added |
| GitHub settings (not files) | Issues off; Projects off; interaction limits collaborators only to 2027-06-05; PR creation collaborators only |

## Decisions

| Decision | Options weighed | Approved by |
| -- | -- | -- |
| Keep the repo public | Stay public; make it private | User |
| Restrict wiki editing; all-rights-reserved license; Issues and Projects off; interaction limits | Each option separately | User (all four) |
| PR creation: collaborators only, permanently | Collaborators only; all users | User |
| License text (as in `LICENSE`) | All rights reserved; PolyForm Strict 1.0.0 | User |
| README sentence | Add a sentence; LICENSE file only | User |
| Do it after JAM-9, in its own ticket | Now; after JAM-9 | User |
| Wiki Home gets a License link | — | Claude (keeps the wiki matching the repo). **Open for review.** |
| Interaction limit length: 6 months, the longest GitHub allows | — | Claude, within the user's "Interaction limits" choice. **Open for review.** |

## Open items

- **Interaction limits expire on 2027-06-05T21:35:17Z.** Renew them before then, with `gh api -X PUT repos/JesterXane/crossdock/interaction-limits -f limit=collaborators_only -f expiry=six_months`.
- Copies taken while the repo was MIT-licensed (2026-12-05 until this merge) keep their MIT rights.
- The JAM-5 proof still says "MIT license". That is history and is left as it was.
