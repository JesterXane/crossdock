---
ticket: JAM-45
title: Guard main behind approved PRs and link the wiki from the README
summary: Branch protection on main, squash-only merges, PR workflow in CLAUDE.md, wiki link in README
---

# Proof of done: JAM-45, Guard main behind approved PRs and link the wiki from the README

- **Issue:** https://linear.app/jgodowns/issue/JAM-45/guard-main-behind-approved-prs-and-link-the-wiki-from-the-readme
- **Milestone:** 0. Setup
- **Branch:** `jamesgodowns21/jam-45-guard-main-behind-approved-prs-and`
- **Status at time of writing:** PR open, waiting for the user to merge

## Summary

Nothing reaches `main` without a pull request that the user merges. GitHub branch protection enforces this for everyone, admins included. Merges are squash only. `CLAUDE.md` records the PR workflow, and the README now links to the wiki.

## Steps

| Step | Status |
| -- | -- |
| README: wiki sentence at the end of the paragraph | Done |
| CLAUDE.md: PR workflow, squash only, agent never merges | Done |
| Branch protection on `main` | Done: applied with the GitHub API |
| Repo merge settings: squash only | Done: applied with the GitHub API |
| Open the PR; the user reviews and merges it | PR opened; waiting for the user |

## Done-when evidence

**Done when:** A direct push to `main` is rejected, the PR is merged by you, and the README on `main` shows the wiki link.

Repo merge settings:

```
> gh api -X PATCH repos/JesterXane/crossdock -F allow_squash_merge=true -F allow_merge_commit=false -F allow_rebase_merge=false
{"merge":false,"rebase":false,"squash":true}
```

Branch protection on `main`:

```
> gh api -X PUT repos/JesterXane/crossdock/branches/main/protection --input protection.json
{"approvals":0,"deletions":false,"enforce_admins":true,"force_push":false}
```

A direct push to `main` was rejected. The test used a throwaway empty commit that never reached the remote:

```
> git push origin <empty-commit>:refs/heads/main
remote: error: GH006: Protected branch update failed for refs/heads/main.
remote: - Changes must be made through a pull request.
 ! [remote rejected] 749852c -> main (protected branch hook declined)
```

The merge by the user and the README check on `main` are recorded in the Linear proof document after the merge.

## Commits and branch

The commit on `jamesgodowns21/jam-45-guard-main-behind-approved-prs-and` will be squash-merged into `main` by the user.

## Files changed

| File | Change |
| -- | -- |
| `README.md` | Changed: wiki sentence added |
| `CLAUDE.md` | Changed: ticket-first rule for untracked work; new "Pull requests" section |
| `docs/proof/JAM-45.md` | Added |
| GitHub settings (not files) | `main` protected; merge commits and rebase merges turned off |

## Decisions

| Decision | Options weighed | Approved by |
| -- | -- | -- |
| Gate every merge to `main` behind a PR the user merges | — | User |
| Enforce with branch protection; the user's merge is the approval | Protection with 0 approvals; protection plus a second account that approves; a `CLAUDE.md` rule only | User |
| Merge method | Squash, merge commit, rebase | User: squash |
| Turn off the other merge methods in repo settings | — | Follows from the squash-only choice |
| `enforce_admins: true` | Needed: without it, the agent, which uses the user's admin token, could still push to `main` | Follows from the gate |
| No required status checks yet | No CI exists yet; JAM-7 adds one | Follows from the current state |
| README: wiki sentence at the end of the paragraph | End-of-paragraph sentence; a links line; a Documentation section | User |
| Track this work as its own ticket | Chore branch; Linear ticket | User: ticket |
| Ticket title without a step number | — | Claude. **Open for review.** |
| Workflow order in CLAUDE.md (proof, then PR, then In Review, then Done after merge) | — | Claude. **Open for review.** |

## Open items

- The user merges the PR.
- After the merge: check the README on `main`, update the wiki Progress Log, and move JAM-45 to Done.
- JAM-7: add CI as a required status check on `main`.
