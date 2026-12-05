# Setup and Run

_Last updated: 2026-12-05, after JAM-46._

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

Expected: build succeeds with 0 warnings and 0 errors, and all tests pass: 1 app test and 34 post-merge tool tests.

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
