# Setup and Run

_Last updated: 2026-12-05, after JAM-11._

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

Expected: build succeeds with 0 warnings and 0 errors, and all tests pass: 22 app and global-rule tests (`Crossdock.Tests`), 91 PIM tests (`Crossdock.Pim.Tests`) and 34 post-merge tool tests. Warnings fail the build (`Directory.Build.props`).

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

On startup the app applies the database migrations. The database is a SQLite file, `crossdock.db`, next to the app's content root (`src/Crossdock.App` with `dotnet run`); set `ConnectionStrings:Crossdock` to use another file. The first start creates it with the reference data and the 20 demo items. `crossdock.db*` files are git-ignored.

`GET /` still answers `Hello World!`. The OpenAPI document is at `/openapi/v1.json`.

### PIM API (`/api/pim/v1`)

| Request | Returns |
| -- | -- |
| `GET /api/pim/v1/items?limit=100&cursor=…` | A page of items in Id order and `nextCursor` (null on the last page). `limit` defaults to 100, maximum 1000. Pass `nextCursor` back as `cursor` for the next page. |
| `GET /api/pim/v1/items/{id}` | One item with its descriptions and pack levels |
| `GET /api/pim/v1/items/by-sku/{sku}` | The same, by SKU |
| `GET /api/pim/v1/items/{id}/conversions?qty=3&from=CASE&to=EA` | The quantity converted between two of the item's levels |
| `GET /api/pim/v1/items/by-sku/{sku}/conversions?qty=3&from=CASE&to=EA` | The same, by SKU |

Every failure is a Problem Details response (RFC 9457) with a `code` and a `traceId`: `ItemNotFound` (404), `InvalidLimit`, `InvalidCursor`, `InvalidItemId`, `InvalidQuantity` and `UnknownUnit` (400), `UnitNotSupportedByItem` and `QuantityOutOfRange` (422). Anywhere in the app, an unmatched route is `RouteNotFound` (404) and an unhandled exception is `InternalError` (500), with no exception details.

Example:

```
curl "http://localhost:5000/api/pim/v1/items/by-sku/HK-1001/conversions?qty=3&from=CASE&to=EA"
```

The port depends on your launch profile; `dotnet run` prints it.

### Database migrations

Migrations live in each module (`src/Modules/Crossdock.Pim/Data/Migrations`). `dotnet-ef` is a local tool. To add a PIM migration:

```
dotnet tool restore
dotnet ef migrations add <Name> --project src/Modules/Crossdock.Pim --startup-project src/Modules/Crossdock.Pim --output-dir Data/Migrations
```

### Benchmarks

`benchmarks/Crossdock.Pim.Benchmarks` times the PIM catalog queries (get by id, get by SKU, a keyset page of 100, a conversion) against 1,000,000 items in a temporary SQLite file. CI builds it but never runs it. Run it by hand, in Release:

```
dotnet run -c Release --project benchmarks/Crossdock.Pim.Benchmarks -- --filter '*'
```

Seeding takes about 40 seconds and the short run about a minute. Set `CROSSDOCK_BENCH_ITEMS` to use another number of items. Results are written to `BenchmarkDotNet.Artifacts/` (git-ignored).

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
