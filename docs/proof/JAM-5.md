---
ticket: JAM-5
title: 01. Create the public GitHub repo
summary: Public repo, MIT license, .NET .gitignore, README, CLAUDE.md
---

# Proof of done: JAM-5, 01. Create the public GitHub repo

- **Issue:** https://linear.app/jgodowns/issue/JAM-5/01-create-the-public-github-repo
- **Milestone:** 0. Setup
- **Completed:** 2026-12-05
- **Repo:** https://github.com/JesterXane/crossdock

## Summary

The project now has a public home on GitHub. The repo has an MIT license, the standard .NET `.gitignore`, and a one-paragraph README with the project description, the "in progress" status and a LinkedIn link. A starter `CLAUDE.md` was added at the user's request so coding agents follow the project rules.

## Steps

| Step | Status |
| -- | -- |
| Create a public repo named `crossdock` under your GitHub account | Done: `JesterXane/crossdock`, public |
| Add an MIT license and the .NET `.gitignore` | Done |
| Write a README with one paragraph: what the project is, the status "in progress", and your LinkedIn link | Done |
| Push the first commit | Done: `5e10540` on `main` |

## Done-when evidence

**Done when:** The repo URL opens in a private browser window and shows the README.

A request with no GitHub login, the same as a private window, was made from PowerShell:

```
> $r = Invoke-WebRequest https://github.com/JesterXane/crossdock -UseBasicParsing
> $r.StatusCode
200
> $r.Content -match 'simulated distributor'
True
> (Invoke-WebRequest https://raw.githubusercontent.com/JesterXane/crossdock/main/README.md -UseBasicParsing).Content
# Crossdock

Crossdock is a small simulated distributor that runs order to cash: ...
**Status: in progress.** Built by [James Godowns](https://www.linkedin.com/in/james-godowns-3121602b/).
```

Repo creation output:

```
> gh repo create crossdock --public --description "..." --source . --remote origin --push
https://github.com/JesterXane/crossdock
 * [new branch]      HEAD -> main
```

## Commits and branch

| Commit | Message | Branch |
| -- | -- | -- |
| `5e10540` | Initial commit: README, MIT license, .NET .gitignore | `main` |
| `f03d836` | JAM-5: Add CLAUDE.md with project rules and workflow | `main` |

Committed directly to `main` because the repo had no commits yet.

## Files changed

| File | Change |
| -- | -- |
| `.gitignore` | Added: GitHub's `VisualStudio.gitignore`, 426 lines |
| `LICENSE` | Added: MIT, copyright 2026 James Godowns |
| `README.md` | Added |
| `CLAUDE.md` | Added: 53 lines |

## Decisions

| Decision | Options weighed | Approved by |
| -- | -- | -- |
| Repo name `crossdock`, public | Set by the issue | The issue |
| GitHub account `JesterXane` | Taken from the global git config | Not asked; inferred by Claude |
| LinkedIn URL | — | User supplied it |
| Create the repo with the GitHub CLI, installed with winget | Install `gh`, or the user creates the repo on github.com | User |
| `.gitignore` source: GitHub's `VisualStudio.gitignore` (the same template `dotnet new gitignore` writes) | Not weighed: the .NET SDK was not installed | Claude, made before the ask-first rule. **Open for review.** |
| README wording | Not weighed | Claude drafted it, before the ask-first rule. **Open for review.** |
| Add `CLAUDE.md` | — | User asked for it |
| `CLAUDE.md` contents (rules from JAM-8 and the project description, plus the Linear workflow) | Not weighed | Claude drafted it, before the ask-first rule. **Open for review** under JAM-8. |
| Copyright holder "James Godowns", year 2026 | Not weighed | Claude, from the Linear profile name. **Open for review.** |

## Open items

- JAM-8 still has to review the `CLAUDE.md` wording and run its "Done when" test.
- The decisions marked "Open for review" above were made before the ask-first rule existed.
