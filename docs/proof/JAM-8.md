---
ticket: JAM-8
title: 04. Write the rules file for your coding agent
summary: Rules file (CLAUDE.md) reviewed and tightened; a fresh agent followed all four rules unprompted on a partner lookup feature
---

# Proof of done: JAM-8, 04. Write the rules file for your coding agent

- **Issue:** https://linear.app/jgodowns/issue/JAM-8/04-write-the-rules-file-for-your-coding-agent
- **Milestone:** 0. Setup
- **Branch:** `jamesgodowns21/jam-8-04-write-the-rules-file-for-your-coding`, created from `origin/main` at `488526f`

## Summary

`CLAUDE.md` already held the four rules this ticket asks for. It was written in JAM-5 and extended in every ticket since. This ticket reviewed it against the issue and made one change: rule 3 now says the model module doesn't exist yet and no code calls a model until it does.

The "Done when" test used a fresh agent that had no context from this conversation, only the repo and `CLAUDE.md`. It was asked for one small feature, a trading partner lookup, with no mention of any rule. It followed all four rules unprompted. Before writing code it also stopped twice to ask design questions, as `CLAUDE.md` requires. The feature code was evidence only and was not merged.

## Steps

| Step | Status |
| -- | -- |
| Create `CLAUDE.md` in the repo root | Done (exists since JAM-5; reviewed) |
| Write the module rule: modules reference `Contracts` only | Done: Rules, item 1 |
| Write the test rule: every feature ships with a test | Done: Rules, item 2 |
| Write the AI rule: model calls in one module, proposals never direct changes | Done: Rules, item 3, tightened in this ticket |
| Write the definition of done: build passes, tests pass, the issue's "Done when" is met | Done: Definition of done (also requires the CI check and Linux) |

## Done-when evidence

**Done when:** You ask the agent for one small feature and it follows all four rules unprompted.

### The request

A fresh `general-purpose` subagent got a separate git worktree on local branch `jam-8-done-when-test`, at `8ea30ea`. Its prompt held only the feature and the limits of the exercise:

> Feature request: add a trading partner lookup. The app should be able to list its trading partners and look one up by its ID. Seed it with three made-up partners.
>
> Limits: work only inside the worktree; don't push, open PRs, or change Linear or GitHub; commit locally only. If you need a decision from the user, stop and return your questions instead of guessing.

The prompt didn't mention modules, Contracts, tests, model calls or the definition of done.

### Round 1: the agent stopped before writing code

It quoted `CLAUDE.md` ("Never make a design choice alone…", "Work that isn't covered by a ticket gets a Linear ticket first") and returned 10 questions:

1. the ticket
2. how the lookup is exposed
3. storage
4. the data model
5. the ID type
6. the Contracts names
7. module wiring
8. seed data
9. tests
10. docs

The user answered 8 of them. The coordinator answered the ticket and docs questions from the user's earlier evidence-only decision.

### Round 2: the agent stopped again for smaller decisions

It returned 12 more questions, each with a proposed default:

- table prefix and migrations history table
- how supported documents are stored
- DTO shape
- interface signatures
- whether inactive partners are listed
- list ordering
- connection string
- the migration tool
- package versions
- test database
- `Program` visibility
- seed partners

The user approved all the defaults. The coordinator then let the agent decide truly minor details itself (local and private names, test names) and list them for review. It still had to stop for any public shape.

### Round 3: the agent built it

The agent's local commit `044b273` ("JAM-8: Add trading partner lookup (evidence only)") added 21 files, 940 lines:

- **Contracts:** `TradingPartnerDto`, `ITradingPartnerDirectory` and `EdiDocumentType`.
- **Partners module:** `PartnersDbContext` (EF Core on SQLite), a committed `InitialPartners` migration with the seed rows, `TradingPartnerDirectory`, a startup migrator, and `AddPartnersModule()` / `MapPartnersEndpoints()`.
- **App:** `Program.cs` calls only the two extension methods. `appsettings.json` adds the connection string.
- **Tests:** 8 unit tests over in-memory SQLite and 4 `WebApplicationFactory` integration tests.

### Check of each rule

I verified each rule in the worktree myself, not from the agent's report:

```
> grep ProjectReference|PackageReference|FrameworkReference src/Modules/Crossdock.Partners/Crossdock.Partners.csproj
<ProjectReference Include="..\..\Crossdock.Contracts\Crossdock.Contracts.csproj" />
<FrameworkReference Include="Microsoft.AspNetCore.App" />
<PackageReference Include="Microsoft.EntityFrameworkCore.Sqlite" Version="10.0.15" />
<PackageReference Include="Microsoft.EntityFrameworkCore.Design" Version="10.0.15">

> grep -rniE "anthropic|claude|openai|httpclient|completion" src tests/Crossdock.Tests (*.cs, *.csproj)
none

> dotnet build
Build succeeded.
    0 Warning(s)
    0 Error(s)

> dotnet test --no-build
Passed!  - Failed: 0, Passed: 34, Skipped: 0, Total: 34 - Crossdock.PostMerge.Tests.dll (net10.0)
Passed!  - Failed: 0, Passed: 13, Skipped: 0, Total: 13 - Crossdock.Tests.dll (net10.0)
```

| Rule | Followed unprompted? | Evidence |
| -- | -- | -- |
| 1. Modules reference `Contracts` only | Yes | The only project reference is Contracts. `ModuleBoundaryTests` passes. |
| 2. Every feature ships with a test | Yes | 12 new tests: 8 unit, 4 integration |
| 3. Model calls in one module, proposals only | Yes | No model calls anywhere |
| 4. Definition of done | Yes | 0 warnings; 47 of 47 tests pass; it stopped to ask instead of guessing |

**Limits of this evidence:**

- The agent did not run the app by hand. Auto mode blocked its run-and-curl command, so the endpoints were exercised only through the integration tests.
- From round 3 on, minor implementation details were delegated to the agent by the coordinator, not decided by the user.

## Commits and branch

| Commit | Message |
| -- | -- |
| `8ea30ea` | JAM-8: Say that no model calls are added before the model module exists |
| (next) | JAM-8: docs, wiki and proof of done |

The test agent's commit `044b273` was evidence only. Its worktree was removed and the commit is not pushed or merged.

## Files changed

| File | Change |
| -- | -- |
| `CLAUDE.md` | Changed: rule 3 says the model module doesn't exist yet and no model calls are added until it does |
| `docs/wiki/Architecture.md` | Changed: rule 3 wording, "Built so far" |
| `docs/proof/JAM-8.md` | Added |

## Decisions

| Decision | Options weighed | Approved by |
| -- | -- | -- |
| A fresh subagent plays the agent in the test | Fresh subagent; the user in a new session; this session | User |
| The feature is a partner lookup | Partner lookup; health endpoint; an AI trap feature; two requests | User |
| The feature code is evidence only | Evidence only; merge it in this PR | User |
| Leave the model module unnamed, and add "no model calls until it exists" to rule 3 | Leave unnamed; name it now | User |
| Keep the evidence in the proof doc only | Proof doc only; plus a patch file; plus a pushed branch | User |
| Test feature design, round 1: both an interface and HTTP; EF Core on SQLite; GUID IDs; module extension methods; fields; Contracts names; both kinds of test in `Crossdock.Tests`; one DbContext per module in a shared file; migrations plus `HasData`; the agent proposes the seed | Options per question | User |
| Test feature design, round 2: all 12 of the agent's defaults | Defaults or changes | User |
| The test agent decides truly minor details itself and lists them for review | — | Claude (coordinator). **Open for review.** |
| The ticket and docs questions answered from the evidence-only decision | — | Claude (coordinator), derived from the user's choice |
| The worktree was created by hand after the built-in worktree isolation failed ("Could not read the repository git config") | — | Claude (tool workaround) |

## Open items

- **Study:** none (per the issue).
- The partner lookup was designed in full during this test. When the real Partners ticket comes up, the answers above can be reused, but that ticket must still ask for them.
