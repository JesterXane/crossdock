---
ticket: JAM-7
title: 03. Add CI that builds and tests on every push
summary: GitHub Actions CI on every push and PR (required on main, up to date), warnings as errors, test and coverage summaries, README badge, actions pinned to SHAs
---

# Proof of done: JAM-7, 03. Add CI that builds and tests on every push

- **Issue:** https://linear.app/jgodowns/issue/JAM-7/03-add-ci-that-builds-and-tests-on-every-push
- **Milestone:** 0. Setup
- **Branch:** `jamesgodowns21/jam-7-03-add-ci-that-builds-and-tests-on`, created from `origin/main` at `acc8a84`

## Summary

Every push to any branch, and every PR into `main`, now builds and tests the solution on Ubuntu in GitHub Actions. `main` requires the **Build and test** check to pass, with the branch up to date, before a PR can merge. Warnings fail the build everywhere through `Directory.Build.props`. Each run shows a per-test summary and a coverage summary, and uploads the TRX and coverage files. The README shows the CI badge. All actions, including those in `post-merge.yml`, are pinned to commit SHAs on their current major versions, which moves them off the deprecated Node 20.

CI found a real cross-platform bug on its first run: `ModuleBoundaryTests` only passed on Windows. It is fixed in this branch.

## Steps

| Step | Status |
| -- | -- |
| GitHub Actions workflow that runs `dotnet build` and `dotnet test` | Done: `.github/workflows/ci.yml` |
| Build status badge in the README | Done: under the title |
| Push a deliberately failing test and confirm the run turns red | Done: run 47562119682 failed |
| Remove the failing test and confirm the run turns green | Done: run 47562196838 succeeded |

## Done-when evidence

**Done when:** The README badge is green, and you have seen it go red once.

CI runs on this branch, in order:

| Run | Commit | Result | What it shows |
| -- | -- | -- | -- |
| [47561963191](https://github.com/JesterXane/crossdock/actions/runs/47561963191) | `6cd1856` CI added | ❌ failure | CI found a real bug: `ModuleBoundaryTests` failed on Linux |
| [47562045556](https://github.com/JesterXane/crossdock/actions/runs/47562045556) | `71d0c8b` path fix | ✅ success | Fix works on Linux |
| [47562119682](https://github.com/JesterXane/crossdock/actions/runs/47562119682) | `e7850b1` deliberate failing test | ❌ failure | **Red on purpose** |
| [47562196838](https://github.com/JesterXane/crossdock/actions/runs/47562196838) | `f161fab` revert | ✅ success | **Green again** |

The red run annotated the exact failing line:

```
X Deliberate failure for JAM-7.
Build and test: tests/Crossdock.Tests/DeliberateFailureTests.cs#8
```

The first run's failure, which turned out to be a real bug:

```
X Assert.All() Failure: 1 out of 1 items in the collection did not pass.
[0]: Item:  "..\\..\\Crossdock.Contracts\\Crossdock.Contracts"
     Expected: "Crossdock.Contracts"
Build and test: tests/Crossdock.Tests/ModuleBoundaryTests.cs#22
```

The cause: `.csproj` files write `ProjectReference` paths with `\`, and on Linux `Path.GetFileNameWithoutExtension` doesn't treat `\` as a separator. The fix normalizes `\` to `/` first.

Required check on `main`:

```
> gh api -X PUT repos/JesterXane/crossdock/branches/main/protection ...
{"approvals":0,"checks":["Build and test"],"deletions":false,"enforce_admins":true,"force_push":false,"strict":true}
```

The whole CI sequence was also run locally: build 0 warnings, 0 errors. Tests: 1 + 34 passed. Coverage summary: 78.7% line coverage (592 of 752) for `Crossdock.PostMerge`.

The badge on `main` turns green with the first CI run on `main` after the merge. That run is recorded in the Linear Merged section and the wrap-up comment.

## Commits and branch

| Commit | Message |
| -- | -- |
| `6cd1856` | JAM-7: Add CI workflow, warnings as errors, README badge, pin actions to SHAs |
| `71d0c8b` | JAM-7: Make ModuleBoundaryTests path handling work on Linux |
| `e7850b1` | JAM-7: Add a deliberately failing test (to be reverted) |
| `f161fab` | JAM-7: Revert the deliberately failing test |
| (next) | JAM-7: docs, wiki and proof of done |

The squash merge into `main` keeps the red commit out of `main`'s history.

## Files changed

| File | Change |
| -- | -- |
| `.github/workflows/ci.yml` | Added |
| `.github/workflows/post-merge.yml` | Changed: actions pinned to SHAs (checkout v7.0.1, setup-dotnet v6.1.0) |
| `Directory.Build.props` | Added: `TreatWarningsAsErrors` |
| `.config/dotnet-tools.json` | Added: `dotnet-reportgenerator-globaltool` 5.6.3 |
| `tests/Crossdock.Tests/Crossdock.Tests.csproj`, `tests/Crossdock.PostMerge.Tests/Crossdock.PostMerge.Tests.csproj` | Changed: `GitHubActionsTestLogger` 3.0.6 |
| `tests/Crossdock.Tests/ModuleBoundaryTests.cs` | Changed: Linux path fix |
| `tests/Crossdock.Tests/DeliberateFailureTests.cs` | Added, then reverted (not in the final diff) |
| `README.md` | Changed: CI badge |
| `.gitignore` | Changed: `CoverageReport/` |
| `CLAUDE.md` | Changed: definition of done (CI green, Linux), PR gate, layout |
| `docs/wiki/Setup-and-Run.md`, `docs/wiki/Architecture.md` | Changed: CI section and delivery flow |
| `docs/proof/JAM-7.md` | Added |
| GitHub settings (not files) | `main` requires **Build and test**, with the branch up to date |

## Decisions

| Decision | Options weighed | Approved by |
| -- | -- | -- |
| Triggers: push to any branch plus PRs into `main` | Push + PR; PR + push to main; push only | User |
| Warnings as errors, repo-wide | Repo-wide; CI only; allowed | User |
| CI is a required check, and the branch must be up to date | Required + up to date; required only; not required | User |
| Latest major versions of actions, pinned to commit SHA, here and in `post-merge.yml` | SHA-pinned; tag; keep `@v4` | User |
| Ubuntu only | Ubuntu; + Windows; + macOS | User |
| Reporting: test summary, code coverage, NuGet cache | — | User |
| Badge under the title | Under the title; on the title line | User |
| Red proof on this ticket's branch | This branch; a throwaway PR | User |
| Test summary through the `GitHubActionsTestLogger` NuGet package, not a third-party action | A logger package; a marketplace reporter action (needs `checks: write`) | Claude. **Open for review.** |
| Coverage summary through ReportGenerator as a pinned local tool | A local tool; a marketplace action; a shell parse of the Cobertura file | Claude. **Open for review.** |
| NuGet cache through `actions/cache`, keyed on the project files, `Directory.Build.props`, `global.json` and the tools manifest | `actions/cache`; `setup-dotnet` cache, which needs lock files | Claude. **Open for review.** |
| Concurrency: cancel an older run on the same ref and event | — | Claude. **Open for review.** |
| Workflow permissions: `contents: read` | — | Claude (least privilege) |
| Job display name "Build and test" (the required check's name) | — | Claude. **Open for review.** Renaming it requires updating branch protection. |
| Fix `ModuleBoundaryTests` with `\` → `/` normalization | — | Claude (bug fix) |

## Open items

- **Study (15 min):** read the GitHub Actions page on building and testing .NET, and write five sentences in the issue.
- The machine running the agent has run out of outgoing ports (Autodesk CER Service is holding about 8,700 stuck connections). Restarting that service, or rebooting, ends the network timeouts.
