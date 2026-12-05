# Setup and Run

_Last updated: 2026-12-05, after JAM-10._

## Prerequisites

- .NET SDK 10.0.100 or later in the 10.0 band. `global.json` pins it with `rollForward: latestFeature`.
- Git

On Windows:

```
winget install --id Microsoft.DotNet.SDK.10 -e --source winget
```

## Build and test

```
git clone https://github.com/JesterXane/crossdock.git
cd crossdock
dotnet build
dotnet test
```

Expected: build succeeds with 0 warnings and 0 errors, and all tests pass: 1 app test and 34 post-merge tool tests. Warnings fail the build (`Directory.Build.props`).

Run the same steps CI runs, including the test summary and coverage:

```
dotnet tool restore
dotnet build -c Release
dotnet test --no-build -c Release --logger "trx;LogFilePrefix=results" --collect "XPlat Code Coverage" --results-directory TestResults
dotnet reportgenerator -reports:"TestResults/**/coverage.cobertura.xml" -targetdir:CoverageReport -reporttypes:"MarkdownSummaryGithub;Cobertura"
```

## Continuous integration

[![CI](https://github.com/JesterXane/crossdock/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/JesterXane/crossdock/actions/workflows/ci.yml)

`.github/workflows/ci.yml` runs on every push to any branch and on every PR into `main`, on Ubuntu:

1. Scan every commit for secrets with [Gitleaks](https://github.com/gitleaks/gitleaks), pinned to a version and checked against its SHA-256. A finding fails the check.
1. Restore, with NuGet packages cached between runs.
2. Build in Release. Warnings are errors.
3. Test. Results appear in the run summary through `GitHubActionsTestLogger`, and coverage is collected with coverlet.
4. Add a coverage summary (ReportGenerator) to the run summary.
5. Upload the TRX results and the coverage report as the `test-results` artifact.

**Build and test** is a required check on `main`. A PR can merge only when it is green and the branch is up to date with `main`.

## Secrets

The Claude API key lives in .NET user secrets on your machine, never in the repo. `Crossdock.App` has a `UserSecretsId`, and the app reads the key as `Anthropic:ApiKey`. Set it from a terminal outside any AI chat, so the key doesn't end up in a transcript:

```
dotnet user-secrets set "Anthropic:ApiKey" "<your key>" --project src/Crossdock.App
```

The key is not used yet. Model calls arrive with the agent work (planned).

Two guards keep keys out of the repo. GitHub secret scanning with push protection rejects a push that contains a known key format, and the CI secret scan fails the build if one ever reaches a commit.

## Run

```
dotnet run --project src/Crossdock.App
```

The app is still the ASP.NET Core template. It answers `GET /` with `Hello World!`.

## Repository automation

On a merged PR, `.github/workflows/post-merge.yml` publishes this wiki from `docs/wiki/` and wraps up the Linear ticket. It needs one repo secret:

| Secret | What it is |
| -- | -- |
| `LINEAR_API_KEY` | A Linear personal API key (Linear → Settings → Security & access → Personal API keys) |

Preview the wiki output locally:

```
REPO_URL=https://github.com/JesterXane/crossdock LINEAR_ISSUE_BASE_URL=https://linear.app/jgodowns/issue \
  dotnet run --project tools/Crossdock.PostMerge -- publish-wiki --repo-root . --wiki-dir <path to a wiki clone>
```

## Deploy

_Planned: Azure Container Apps, scaling to zero (JAM-40)._
