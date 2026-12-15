# Deployment Modes

CLAUDE.md rule 9 says every service runs as its own process. ARCH 9 (JAM-676) dropped monolith mode on 2026-12-14: there is one way to run Crossdock, the **topology**. This page describes it, what is built and what is planned. Work that isn't built yet is marked as planned.

## Summary

| What | Status | Where |
| -- | -- | -- |
| One executable per module | Built (ARCH 9) | `src/Hosts/Crossdock.<Module>.Host`, seven hosts |
| Topology manifest | Built (ARCH 9) | `topology/*.cxt`, format `topology/1` ([ARCH Topology Format](ARCH-Topology-Format)) |
| Local launcher | Built (ARCH 9) | `arch-topology up` (`arch/tools/arch-topology`) |
| Front router | Built (ARCH 9) | `arch-router` (`arch/tools/arch-router`) |
| Acceptance suite on the topology | Planned (ARCH 10, JAM-677) | |
| Registry instead of the plan's peer table | Planned (ARCH 11) | |
| Per-service databases on CrossDB server mode | Planned (ARCH 57, JAM-724) | |

There is no monolith mode and no single `Crossdock.App` process any more (decisions 1, 6 and 7).

## The topology

A topology manifest lists the **units**: one per service, each with its address, its data folder and the path prefixes the router sends to it. `topology/full-split.cxt` is the one in the repo: seven units on `127.0.0.1:8101` to `8107`, and the router on `127.0.0.1:8080` with one route, `/api/pim` to PIM.

- **Hosts.** Each module is a class library, hosted by its own ASP.NET Core executable in `src/Hosts/Crossdock.<Module>.Host` (decisions 5, 6 and 10). Its `service.cxd` is `kind: host` and lists its one service. A host reads its unit's **plan** (its address, data folder, the router's address and every peer's address) through `Crossdock.Topology`, which calls the manifest's one parser, in Rust, through `topology-ffi/1` ([ARCH Topology FFI Format](ARCH-Topology-FFI-Format)). The shared startup is `Crossdock.Infrastructure`'s `ModuleHost` (`src/Crossdock.Infrastructure/Hosting/ModuleHost.cs`).
- **Protocols.** Each host listens on its plan's address only, with HTTP/2 prior knowledge (h2c) only (decision 26). It serves `/health/live` and `/health/ready` in the chassis's JSON ([ARCH Chassis HTTP Format](ARCH-Chassis-HTTP-Format)), its HTTP API, its OpenAPI document under its own route (PIM: `/api/pim/openapi/v1.json`), and its contracts over `rpc/1` ([ARCH RPC Format](ARCH-RPC-Format)).
- **Data.** A unit's data folder holds its own files: PIM's database is `<data>/pim.db`, and Messaging's database and segment logs are `<data>/messaging.db` and `<data>/segments`. A relative data path resolves against the manifest's folder, so `full-split.cxt` keeps them in `topology/data/` (git-ignored).
- **Router.** `arch-router` accepts HTTP/1.1 and h2c from clients and forwards each request over h2c to the unit whose route is the longest prefix of the path. It adds a `Forwarded` field (RFC 7239), streams bodies, answers 404 `router-no-route` when no route matches and 502 `router-unit-unavailable` when the unit does not answer. It has no TLS, no load balancing and no retries (decision 19).
- **Calls between contexts.** A caller uses the generated client of the other context's contract, over `rpc/1`, at the address its plan gives for the peer. The in-process adapters of ARCH 8 are for tests only (rule 9). No module calls another context yet. `tests/Crossdock.Topology.Tests/CrossProcessCallTests.cs` proves a call across processes: it takes the orders unit's plan and calls the PIM host's `ItemCatalog`.
- **Rust services.** A Rust service on the ARCH chassis is its own process already (`arch_chassis::run`). None is committed yet; a topology unit for one runs its binary from `arch/target` (decision 25).

## Running it

```
cd arch && cargo build -p arch-topology-cli -p arch-router
dotnet build ..
target/debug/arch-topology up ../topology/full-split.cxt --root ..
```

`up` checks the manifest and the descriptors, starts each host from `bin/Debug/net10.0` (`--configuration Release` for Release builds) and then the router, waits until each answers, prints a table and runs until Ctrl+C. It builds nothing (decision 25). With `-- <command>`, it runs the command once everything is ready, with `CROSSDOCK_ROUTER` and `CROSSDOCK_TOPOLOGY` set, and stops the topology when the command exits, passing on the command's exit code. Ctrl+C or SIGTERM at any point (while the units start, while they run, or while the command runs) stops every process `up` started: each is sent SIGTERM (on Windows, killed), and whatever is still running after 10 s is killed. Each process's output goes to `topology/logs/<unit>.log`. `arch-topology check <manifest>` runs the checks alone, and `arch-fitness check` runs them on every `topology/*.cxt`.

## What rule 9 asks of new code now

- Call another context only through its contract package: its generated C# interface or Rust trait, never its implementation. `arch-fitness` enforces this (rule 1).
- A new module gets its own host in `src/Hosts` and its own unit in every `topology/*.cxt`. A consumer's provider must have a unit in the same topology, or the manifest is refused (`missing-provider`).
- Public HTTP routes belong under the module's own prefix, so the router can send them to its unit.
