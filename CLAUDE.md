# CLAUDE.md

Guidance for coding agents working in this repo.

## Project

Crossdock is a simulated distributor that runs order to cash. Orders come in from trading partners, the warehouse picks and ships them, invoices go out and payments come back. AI agents investigate exceptions and propose fixes. A human approves each fix. A scorecard shows how often the agent is right.

It is a public portfolio project. Use no client code, data or names.

## Stack

- C# and .NET 10, one deployable app (`Crossdock.App`, ASP.NET Core) with separate modules
- EF Core on SQLite
- TypeScript canvas front end
- Official MCP C# SDK and the Claude API
- Hosting: Azure Container Apps

## Layout

Solution: `Crossdock.slnx`. SDK pinned in `global.json`.

- `src/Crossdock.App`: the host. It wires the modules together.
- `src/Modules/Crossdock.{Orders,Warehouse,Billing,Partners,Simulation}`: one class library per module
- `src/Crossdock.Contracts`: shared commands, events and DTOs
- `tests/Crossdock.Tests`: one xUnit project. `ModuleBoundaryTests` fails the build if a module references anything but `Contracts`.

## Rules

1. **Modules reference `Contracts` only.** A module never references another module. Modules talk through contracts and the outbox event bus.
2. **Every feature ships with a test.**
3. **Model calls live in one module.** The model never changes data directly. It creates a proposal. The proposal goes through the same validation as a human command, and a human approves it.
4. **Event handlers are idempotent.** Handling the same event twice has no extra effect.

## Design decisions

- **Never make a design choice alone.** Ask follow-up questions before every design decision. Make no assumptions and do not guess in any area: naming, layout, libraries, patterns, data model, formats, wording or process. If something is unclear, ask.
- **Ignore effort when designing.** Choose for quality, scalability and modularity, however complex the solution is. Never pick an option because it is less work.
- Record each decision, and who approved it, in the ticket's proof-of-done document.

## Definition of done

- `dotnet build` passes.
- `dotnet test` passes.
- The Linear issue's "Done when" is met.

## Work tracking

Work is tracked in Linear, in the Crossdock project (team key `JAM`). Issue titles start with a step number. Work them in order.

- Move the issue to In Progress when work starts.
- Tick each step in the issue description as it is done.
- When "Done when" is verified, leave a short comment saying what was done and how it was checked, then move the issue to Done.
- Branch names use the issue's git branch name, for example `jamesgodowns21/jam-6-...`. Commit messages reference the issue key.
- Work that isn't covered by a ticket gets a Linear ticket first.

### Pull requests (required for every merge to `main`)

- Never commit or push to `main` directly. Branch protection rejects it, admins included.
- Every ticket reaches `main` through a pull request. Its title starts with the issue key, and its body links the Linear issue and the proof-of-done document.
- **The agent never merges a PR.** The user reviews it and merges it on GitHub. That merge is the approval. GitHub does not let you approve your own PR, so required approvals are 0.
- Merge method: **squash merge only**.
- Order at the end of a ticket:
  1. Commit the proof-of-done document on the branch.
  2. Push and open the PR.
  3. Move the issue to In Review.
  4. After the user merges, update the wiki, add the squash commit to the Linear proof document, and move the issue to Done.

### Proof of done (required at the end of every ticket)

Write `docs/proof/JAM-N.md` and deliver it in all three places:

1. Commit it to the repo and attach its GitHub link to the issue.
2. Upload the same file as an attachment on the issue.
3. Create a Linear document on the issue with the same content.

Every proof-of-done document contains:

- **Summary:** what was built and why.
- **Steps:** each step from the issue and its status.
- **Done-when evidence:** the exact commands run and their output.
- **Commits and branch:** hashes, messages, branch and merge status.
- **Files changed:** every file added, changed or removed.
- **Decisions:** each design decision, the options weighed and who approved it.
- **Open items:** anything left, such as the Study notes.

### Wiki (update at the end of every ticket)

The GitHub wiki (https://github.com/JesterXane/crossdock/wiki) must match the latest state of the code. It is a separate git repo: `https://github.com/JesterXane/crossdock.wiki.git`. At the end of every ticket, update these pages:

- **Home:** what the project is and links to the other pages.
- **Architecture:** modules, the Contracts rule, the event bus and data flow, as built.
- **Domain-Guide:** order to cash, warehouse and EDI terms (850, 856, 810, 820), as the simulator implements them.
- **Progress-Log:** one entry per finished ticket, linking to its proof-of-done document.
- **Setup-and-Run:** prerequisites, build, test, run and deploy.

Describe only what exists. Mark planned work as planned.

## Commands

```
dotnet build
dotnet test
```
