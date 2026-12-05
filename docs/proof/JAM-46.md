---
ticket: JAM-46
title: Automate post-merge wrap-up and Linear status flow
summary: Post-merge GitHub Actions workflow (wiki publish, Linear proof finalization, Done last), wiki source in docs/wiki, branch-from-main rule
---

# Proof of done: JAM-46, Automate post-merge wrap-up and Linear status flow

- **Issue:** https://linear.app/jgodowns/issue/JAM-46/automate-post-merge-wrap-up-and-linear-status-flow
- **Milestone:** 0. Setup
- **Branch:** `jamesgodowns21/jam-46-automate-post-merge-wrap-up-and-linear`, created from `origin/main` at `6beecb4`

## Summary

Merging a PR now runs the whole ticket wrap-up automatically. The ticket moves to Done only after the wrap-up succeeds. A GitHub Actions workflow (`post-merge.yml`) runs a tested C# tool (`tools/Crossdock.PostMerge`), which does the following:

1. Checks Linear access, read-only.
2. Publishes `docs/wiki/` and a generated Progress Log to the GitHub wiki.
3. Adds a Merged section to the ticket's Linear proof document.
4. Re-uploads the proof file from `main`.
5. Posts a wrap-up comment.
6. Moves the ticket to Done.

Every step is idempotent, and Done is always last. The wiki source now lives in the repo, so wiki changes are reviewed in the PR. `CLAUDE.md` now requires every changeset to have its own ticket branch, created from the latest `origin/main`, and it documents the status flow.

## Steps

| Step | Status |
| -- | -- |
| CLAUDE.md: branch per ticket, created from the latest `origin/main` | Done |
| CLAUDE.md: status flow (push → In Progress, PR → In Review, merge → wrap-up → Done) | Done |
| Wiki source moved into `docs/wiki/` | Done: Home, Architecture, Domain-Guide, Setup-and-Run. Progress-Log is generated. |
| Front matter on every `docs/proof/*.md` | Done: JAM-5, JAM-6, JAM-45, JAM-46 |
| `tools/Crossdock.PostMerge` with xUnit tests | Done: 34 tests (29 in PR #2, 5 `LinearApiTests` in the fix) |
| `.github/workflows/post-merge.yml` | Done |
| User: `LINEAR_API_KEY` secret and Linear GitHub automations | Done: secret set 2026-12-05 18:52 UTC; merge automation is No action (JAM-46 stayed In Review after merge) |

## Done-when evidence

**Done when:** Merging this ticket's own PR runs the workflow. The wiki shows this ticket in the Progress Log. The Linear proof document has a Merged section. The proof file is re-uploaded. A wrap-up comment is posted. The ticket moves to Done, and only after all of that.

The live check happens when this PR is merged; its results are recorded in the Merged section of the Linear proof document. Evidence from before the merge:

Build and tests:

```
> dotnet build
    0 Warning(s)
    0 Error(s)
> dotnet test --no-build
Passed!  - Failed:     0, Passed:     1, Skipped:     0, Total:     1 - Crossdock.Tests.dll (net10.0)
Passed!  - Failed:     0, Passed:    29, Skipped:     0, Total:    29 - Crossdock.PostMerge.Tests.dll (net10.0)
```

What the tests cover:

- **Ticket key parsing:** from the branch name and from the PR title.
- **Front matter parsing:** rejects missing front matter or missing fields. Every proof document in the repo parses.
- **Progress Log:** newest first, with commit and PR links, pipes escaped, no false match between `JAM-4` and `JAM-45`, and the same output whatever the input order.
- **Merged section:** the insert is idempotent and replaces an old section without touching the others.
- **Wiki publisher:** adds and updates pages, never deletes a page that exists only on the wiki, and rejects a hand-written Progress Log.
- **WrapUp:** runs the steps in order with Done last, creates the document when it's missing, doesn't post a second comment on a re-run, leaves the ticket out of Done when a step fails, and changes nothing when the team has no Done state.
- **Preflight check:** makes no changes.

`publish-wiki` run locally against a copy of the wiki produced this Progress Log:

```
| 2026-12-05 | [JAM-45](…) Guard main behind approved PRs … | … | [`6beecb4`](…) ([#1](…)) | [docs/proof/JAM-45.md](…) |
| 2026-12-05 | [JAM-6](…) 02. Create the .NET 10 solution … | … | [`183d27c`](…) | [docs/proof/JAM-6.md](…) |
| 2026-12-05 | [JAM-5](…) 01. Create the public GitHub repo | … | [`f03d836`](…) | [docs/proof/JAM-5.md](…) |
```

The other pages differed from the live wiki only in line endings (`git diff --ignore-cr-at-eol` showed no changes).

### First live run (PR #2) and fix

Merging PR #2 (squash `f89ea28`, 2026-12-05 19:02 UTC) ran the workflow (run `47557269876`):

```
✓ Check Linear access        JAM-46: found in Linear; 'Done' state available.
✓ Publish the wiki           46f0964..c429cfa  master -> master   (GITHUB_TOKEN can push to the wiki)
✓ Linear proof document      JAM-46: updated the Merged section of 'Proof of done: JAM-46'.
✗ Re-upload proof file       ##[error]The node must be of type 'JsonObject'.
- Comment, Done              skipped; JAM-46 stayed in In Review
```

Linear's merge automation was set to "No action": JAM-46 was still In Review after the merge, and the failure left it there as designed.

**Cause:** `LinearApi.Nodes` indexed `["nodes"]` before checking for a plain array. `fileUpload` returns `headers` as a plain array, and indexing a `JsonArray` by name throws. The unit tests replaced the whole Linear API with a fake, so this code path never ran in tests.

**Fix** (branch `jamesgodowns21/jam-46-fix-upload-headers`): `Nodes` now switches on the node type. New `LinearApiTests` (5 tests) run the real `LinearApi` through a fake `HttpMessageHandler` that returns Linear's response shapes. Run against the old helper, the upload test fails with the same production error:

```
Failed LinearApiTests.UploadAttachment_puts_bytes_with_the_signed_headers_then_creates_the_attachment
  System.InvalidOperationException : The node must be of type 'JsonObject'.
Failed!  - Failed:     1, Passed:    33, Skipped:     0, Total:    34
```

With the fix, all 34 tool tests pass. Merging the fix PR re-runs JAM-46's wrap-up. Every step is idempotent: the Merged section is replaced, not duplicated.

## Commits and branch

| PR | Squash commit | Content |
| -- | -- | -- |
| #2 | `f89ea28` | The automation, rules, wiki move and front matter |
| Fix PR | Recorded in the Linear Merged section | Upload-header fix, `LinearApiTests`, status-flow correction |

## Files changed

| File | Change |
| -- | -- |
| `.github/workflows/post-merge.yml` | Added |
| `tools/Crossdock.PostMerge/*` | Added: `Program`, `TicketKey`, `ProofDocument`, `GitHistory`, `ProgressLog`, `MergeContext`, `MergedSection`, `WikiPublisher`, `WrapUp`, `Linear/ILinearApi`, `Linear/LinearApi` |
| `tests/Crossdock.PostMerge.Tests/*` | Added: 29 tests |
| `Crossdock.slnx` | Changed: added the tool and its tests |
| `docs/wiki/Home.md`, `Domain-Guide.md` | Added: moved from the wiki, unchanged |
| `docs/wiki/Architecture.md` | Added: moved from the wiki, plus the delivery workflow section |
| `docs/wiki/Setup-and-Run.md` | Added: moved from the wiki, plus the repository automation section and the new test count |
| `docs/proof/JAM-5.md`, `JAM-6.md`, `JAM-45.md` | Changed: front matter added |
| `docs/proof/JAM-46.md` | Added |
| `CLAUDE.md` | Changed: branch-from-main rule, status flow, PR title prefix, end-of-ticket order, proof front matter, wiki source and automation sections, layout |

## Decisions

| Decision | Options weighed | Approved by |
| -- | -- | -- |
| Post-merge wrap-up runs in GitHub Actions | Actions; a webhook to a hosted function | User |
| Wiki source in `docs/wiki/`, synced on merge | Synced from the repo; the workflow edits the wiki directly | User |
| Wiki sync adds and updates only | Exact mirror; add or update only | User |
| Progress Log generated from the proof docs | Generated; appended by the workflow | User |
| Wrap-up steps: publish the wiki and Progress Log, finalize the Linear proof document, re-upload the proof file, comment on the ticket | — | User |
| The tool is a C# console project with tests | C# project; C# file-based app; Bash | User |
| Status flow: PR open → In Review (Linear), merge → No action in Linear | — | User |
| In Progress set by the agent at branch creation (Linear has no branch-push trigger) | Agent sets it; draft PR right after branching; a workflow job on first push | User |
| Rebase from main at branch creation only | At creation; before the PR; before each push; when main moves | User |
| One ticket for the rules and the automation | One; two | User |
| Merge PR #1 before branching | — | User (merged PR #1) |
| Test project in `tests/` rather than `tools/` | Matches the existing `tests/` layout | Claude. **Open for review.** |
| Squash commit found by the `JAM-N:` subject prefix; PR titles must start with `JAM-N:` | Prefix match; GitHub API lookup per PR | Claude. **Open for review.** |
| Proof front matter is a minimal `key: value` block (no YAML library) | A YAML library such as YamlDotNet; a small parser with no dependency | Claude. **Open for review.** |
| Linear access through raw GraphQL with `HttpClient` (no SDK) | Linear has no official .NET SDK | Claude. **Open for review.** |
| Re-upload order: upload the new file, then delete the old copies | Avoids a window with no file attached | Claude. **Open for review.** |
| Read-only `check` preflight before the wiki is published | Fails fast on a bad key or ticket | Claude. **Open for review.** |
| Wiki pushed with the workflow's `GITHUB_TOKEN` | `GITHUB_TOKEN`; a separate PAT secret | Claude. **Open for review.** The token's access to the wiki is confirmed only on the first live run. |
| Linear document content omits the front matter; the uploaded file keeps it | — | Claude. **Open for review.** |
| Concurrency group `post-merge`, so runs are queued rather than cancelled | — | Claude. **Open for review.** |
| `actions/checkout@v4`, `actions/setup-dotnet@v4` with `global.json` | — | Claude. **Open for review.** |

## Open items

- **User:** rotate the Linear API key. The first one was pasted into the chat transcript. Run `gh secret set LINEAR_API_KEY --repo JesterXane/crossdock` with the new key.
- Workflow annotation: `actions/checkout@v4` and `actions/setup-dotnet@v4` target Node 20, which GitHub is deprecating. Upgrading them is a separate decision.
- JAM-7: make CI a required status check on `main`.
