---
ticket: JAM-10
title: 06. Claim the API credits that come with your Max plan
summary: Max-plan API credits claimed ($200); key stored in user secrets as Anthropic:ApiKey; push protection and a CI secret scan keep keys out of the repo
---

# Proof of done: JAM-10, 06. Claim the API credits that come with your Max plan

- **Issue:** https://linear.app/jgodowns/issue/JAM-10/06-claim-the-api-credits-that-come-with-your-max-plan
- **Milestone:** 0. Setup
- **Branch:** `jamesgodowns21/jam-10-06-claim-the-api-credits-that-come`, created from `origin/main` at `4f373f6`

## Summary

The project's model calls will be paid for with the monthly API credits included in the user's Max plan. The user set up the Claude Console, linked it to the plan, created an API key, and stored the key in .NET user secrets for `Crossdock.App` under `Anthropic:ApiKey`. The key never went through the agent or this conversation. Two guards keep keys out of the repo: GitHub secret scanning with push protection, and a Gitleaks scan of the full history in the required CI check.

## Steps

| Step | Status |
| -- | -- |
| Sign in to the Claude Console and create an organization | Done by the user |
| Link the organization to the Max plan to claim the monthly credits | Done by the user |
| Confirm the credits appear under Settings > Billing | Done: the user reports $200 of credit |
| Create an API key | Done by the user |
| Store the key with `dotnet user-secrets`; never commit it | Done: `Anthropic:ApiKey` in `Crossdock.App` user secrets; verified as not in the repo |

## Done-when evidence

**Done when:** The credits show in Billing, and the key is in user secrets and not in the repo.

**Credits:** the user reported on 2026-12-05 that the Console shows $200 of credit. According to the billing article linked on the issue, Max-plan monthly credits "expire at the end of each billing cycle", are spent before purchased credits, and can't be used in Claude Code or the Claude apps.

**The key is in user secrets.** This check reads the secrets file and prints only facts about the value, never the value itself:

```
> (PowerShell) read %APPDATA%\Microsoft\UserSecrets\4dee5d31-09f6-4bbb-af87-5deda48ed1f9\secrets.json
secrets.json present; Anthropic:ApiKey set: True; looks like an Anthropic key (sk-ant- prefix): True; length > 40: True
```

**The key is not in the repo:**

```
> git grep -I -c "sk-ant-"                      → working tree hits: 0
> git log --all -p -G "sk-ant-"                 → history hits: 0
> gitleaks git --redact --exit-code 1 <repo>    (v8.30.1, Windows build, SHA-256 verified)
INF 22 commits scanned.
INF no leaks found
exit=0
```

**The scanner catches a real-format key.** A throwaway repo held one commit with a randomly generated fake key (`sk-ant-api03-` + 93 characters + `AA`) in `appsettings.json`. The repo was deleted afterwards.

```
WRN leaks found: 1
Secret:      REDACTED
RuleID:      anthropic-api-key
File:        appsettings.json
exit=1
```

The first attempt used a fake that was too short (about 48 characters instead of 93), and Gitleaks rightly ignored it. That was a fault in the test, not in the scanner.

**Push protection on GitHub:**

```
> gh api -X PATCH repos/JesterXane/crossdock (security_and_analysis)
"secret_scanning":{"status":"enabled"}, "secret_scanning_push_protection":{"status":"enabled"}
```

**Gitleaks download pinned:** the published checksum for `gitleaks_8.30.1_linux_x64.tar.gz` (`551f6fc8…70eb`) matches a local `sha256sum` of the same download. CI fails if the hash ever differs.

**Local build:** `dotnet build` passed with 0 warnings and 0 errors. `dotnet test` passed 1 + 34 tests.

## Commits and branch

| Commit | Message |
| -- | -- |
| (this commit) | JAM-10: User secrets for the Claude API key, CI secret scan |

## Files changed

| File | Change |
| -- | -- |
| `src/Crossdock.App/Crossdock.App.csproj` | Changed: `UserSecretsId` (an identifier, not a secret) |
| `.github/workflows/ci.yml` | Changed: full-history checkout; "Secret scan (full history)" step with Gitleaks 8.30.1, SHA-256 checked |
| `CLAUDE.md` | Changed: the Layout line for `ci.yml` |
| `docs/wiki/Setup-and-Run.md` | Changed: new Secrets section; secret scan in the CI step list |
| `docs/proof/JAM-10.md` | Added |
| GitHub settings (not files) | Secret scanning and push protection on |
| Local machine (not in the repo) | User secret `Anthropic:ApiKey` |

## Decisions

| Decision | Options weighed | Approved by |
| -- | -- | -- |
| The user does the Console steps | User; Claude in Chrome | User |
| The key is set by the user in a terminal outside the chat, not given to Claude | — | Claude declined to handle the key (it is not entered by the agent, and pasting it into chat would leave it in the transcript) |
| Configuration name `Anthropic:ApiKey` | `Anthropic:ApiKey`; `Claude:ApiKey`; `ANTHROPIC_API_KEY` | User |
| `UserSecretsId` on `Crossdock.App` | `Crossdock.App`; wait for the model module | User |
| Guards: GitHub push protection and a CI secret scan | Push protection; CI scan; `.gitignore` only | User (both) |
| Scanner: Gitleaks CLI, pinned, with checksum | Gitleaks CLI; gitleaks-action; TruffleHog action | User |
| Scan scope: full history on every run | Full history; new commits only | User |
| Placement: a step in the required **Build and test** job | Step in Build and test; separate required job | User |
| Billing evidence: the user reports the balance | Claude checks in Chrome; the user reports | User |
| Gitleaks 8.30.1 (latest release, 2026-03-21); scan runs before the build; `--redact` so findings never print the secret | — | Claude. **Open for review.** |
| CLAUDE.md Layout line updated to mention the scan | — | Claude (keeps the docs accurate) |

## Open items

- **Study:** read the support article and note the credit amount and expiry. From the article: the credits expire at the end of each billing cycle. The user reports the amount: $200.
- When a new Gitleaks version comes out, update `GITLEAKS_VERSION` and `GITLEAKS_SHA256` together.
- Nothing reads `Anthropic:ApiKey` yet. Model calls come with the agent work.
