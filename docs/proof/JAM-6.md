---
ticket: JAM-6
title: 02. Create the .NET 10 solution with five modules
summary: Modular monolith layout: App host, Contracts, 5 modules, boundary test
---

# Proof of done: JAM-6, 02. Create the .NET 10 solution with five modules

- **Issue:** https://linear.app/jgodowns/issue/JAM-6/02-create-the-net-10-solution-with-five-modules
- **Milestone:** 0. Setup
- **Completed:** 2026-12-05
- **Branch:** `jamesgodowns21/jam-6-02-create-the-net-10-solution-with-five`, merged into `main` by fast-forward

## Summary

The code is laid out as a modular monolith. One ASP.NET Core host (`Crossdock.App`) references five module class libraries (`Orders`, `Warehouse`, `Billing`, `Partners`, `Simulation`) and a shared `Contracts` library. Each module references only `Contracts`. An xUnit test (`ModuleBoundaryTests`) enforces that rule, so the build fails if one module starts referencing another.

## Steps

| Step | Status |
| -- | -- |
| Create the solution and one ASP.NET Core project, `Crossdock.App` | Done: `Crossdock.slnx`, `src/Crossdock.App` (from the `web` template) |
| Add one class library per module: Orders, Warehouse, Billing, Partners, Simulation | Done: `src/Modules/Crossdock.*` |
| Add a `Contracts` library. Modules may reference Contracts and not each other | Done, and enforced by a test |
| Add one xUnit test project with a single passing test | Done: `tests/Crossdock.Tests`, 1 test |
| Run `dotnet build` and `dotnet test` | Done: both pass |

Prerequisite: the .NET SDK 10.0.404 was installed with `winget install Microsoft.DotNet.SDK.10`.

## Done-when evidence

**Done when:** Build and test pass from a clean clone.

A fresh clone of the branch was made into an empty folder. `--no-local` copies the repo the same way a network clone does. Cloning from GitHub timed out on this network after 300 s, so the clone came from the local repo, and a separate check confirmed that GitHub has the same commit:

```
> git clone -q --no-local -b jamesgodowns21/jam-6-02-create-the-net-10-solution-with-five <repo> <empty dir>
> git log --oneline -1
183d27c JAM-6: Create .NET 10 solution with five modules
> dotnet build
Build succeeded.
    0 Warning(s)
    0 Error(s)
> dotnet test
Passed!  - Failed:     0, Passed:     1, Skipped:     0, Total:     1, Duration: 140 ms - Crossdock.Tests.dll (net10.0)

local HEAD:  183d27ca522e9028815853a0fcd8e17becdfd75c
remote HEAD: 183d27ca522e9028815853a0fcd8e17becdfd75c  refs/heads/jamesgodowns21/jam-6-02-create-the-net-10-solution-with-five
```

To check that the boundary test can fail, a reference from Orders to Billing was added for one run and then removed:

```
Error: Assert.Equal() Failure: Strings differ
       Expected: "Crossdock.Contracts"
       Actual:   "Crossdock.Billing"
Failed!  - Failed:     1, Passed:     0, Skipped:     0, Total:     1
```

## Commits and branch

| Commit | Message |
| -- | -- |
| `183d27c` | JAM-6: Create .NET 10 solution with five modules |

`main` was fast-forwarded to `183d27c` and pushed, at the user's request.

## Files changed

| File | Change |
| -- | -- |
| `Crossdock.slnx` | Added |
| `global.json` | Added: SDK `10.0.100`, `rollForward: latestFeature` |
| `src/Crossdock.App/Crossdock.App.csproj` | Added: references the 5 modules and Contracts |
| `src/Crossdock.App/Program.cs` | Added: template, unchanged |
| `src/Crossdock.App/Properties/launchSettings.json` | Added: template |
| `src/Crossdock.App/appsettings.json`, `appsettings.Development.json` | Added: template |
| `src/Crossdock.Contracts/Crossdock.Contracts.csproj` | Added |
| `src/Modules/Crossdock.{Orders,Warehouse,Billing,Partners,Simulation}/*.csproj` | Added: each references Contracts only |
| `tests/Crossdock.Tests/Crossdock.Tests.csproj` | Added: xUnit 2.9.3 |
| `tests/Crossdock.Tests/ModuleBoundaryTests.cs` | Added |
| `CLAUDE.md` | Changed: Layout section |
| Template `Class1.cs` (x6) and `UnitTest1.cs` | Removed before commit |

## Decisions

| Decision | Options weighed | Approved by |
| -- | -- | -- |
| Install the .NET 10 SDK system-wide with winget | System-wide with winget, or per-user with `dotnet-install.ps1` | User |
| Project names prefixed `Crossdock.` (for example `Crossdock.Orders`) | Not weighed | Claude, before the ask-first rule. **Open for review.** |
| Folders `src/`, `src/Modules/`, `tests/` | Not weighed | Claude, before the ask-first rule. **Open for review.** |
| `.slnx` solution format (the .NET 10 default) rather than `.sln` | Not weighed | Claude, before the ask-first rule. **Open for review.** |
| Pin the SDK in `global.json` (10.0.100, latestFeature) | Not weighed | Claude, before the ask-first rule. **Open for review.** |
| The single test enforces the module rule by reading project files | A trivial test, a project-file check, or a compiled-assembly check (for example NetArchTest) | Claude, before the ask-first rule. **Open for review.** The project-file check catches the rule where it is declared. It does not catch reflection or other runtime coupling. |
| `Crossdock.App` also references `Contracts` directly | Not weighed | Claude, before the ask-first rule. **Open for review.** |
| Remove template placeholder files | — | Claude |
| Merge into `main` by fast-forward | Merge to main, or open a PR | User |

## Open items

- **Study (20 min):** read the README of Kamil Grzybek's "Modular Monolith with DDD" repo and write five sentences in the issue on why modules talk through contracts.
- The decisions marked "Open for review" above were made before the ask-first rule existed.
