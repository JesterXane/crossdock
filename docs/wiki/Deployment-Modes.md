# Deployment Modes

CLAUDE.md rule 9 (location transparency, added in ARCH 5, JAM-672) says that cross-context calls use generated clients only, and that every feature works in two deployment modes: **monolith** and **distributed**. This page describes each mode: what is built today and what is planned. Work that isn't built yet is marked as planned.

## Summary

| Mode | Status | What runs |
| -- | -- | -- |
| Monolith | Built | One `Crossdock.App` process hosts every C# module. Each Rust service on the ARCH chassis runs as its own process. |
| Distributed | Planned (ARCH 9, ARCH 10) | The same build, started as several processes chosen by a topology manifest. Test-only until ARCH 57. |

ARCH 8 (generated clients) is built. Until ARCH 10 (two-mode CI) ships, only monolith mode exists, and no CI check runs the acceptance suite in both modes.

## Monolith mode (built)

- **The C# app.** `Crossdock.App` (`src/Crossdock.App`) is one ASP.NET Core process. It hosts every C# module (Orders, Warehouse, Billing, Partners, Simulation, PIM and Messaging) as a class library. See [Architecture](Architecture#shape-a-modular-monolith). Modules reach each other only through contract packages (CLAUDE.md rule 1, checked by `arch-fitness`), so the boundaries a distributed mode would need already hold at build time.
- **Rust services.** A Rust service is one `ServiceModule` hosted by the ARCH chassis. Each one is a process of its own, started by `arch_chassis::run` (`arch/crates/arch-chassis/src/lib.rs`), and it serves `chassis-http/1` on its port ([ARCH Chassis HTTP Format](ARCH-Chassis-HTTP-Format)). `arch-scaffold new <name>` creates such a service in `arch/services/<name>` (ARCH 5). No host yet loads several Rust services into one process, and no topology yet decides which services run together.
- **Calls between contexts.** A contract is generated as a Rust trait and a C# interface ([ARCH Contract IDL Format](ARCH-Contract-IDL-Format)). Since ARCH 8 (JAM-675) callers get it from a binding table: in-process through the generated `Local` adapter, remotely through the generated client, or (C# only) through a Rust service's native library. See [Architecture](Architecture#location-transparent-clients-arch-8). No module calls another context this way yet.

## Distributed mode (planned)

The ARCH tickets below plan distributed mode:

- **ARCH 8 (JAM-675), built:** location-transparent generated clients. Each contract trait gets a remote client, a server dispatcher and an in-process adapter. The call context (deadline, trace context, actor and correlation ID, idempotency key) flows across hops.
- **ARCH 9 (JAM-676):** the deployment-mode switch. A reviewed topology manifest lists the mode and the deployment units, and a generic service host loads the services of its unit. A "distributed on one machine" profile runs several processes on localhost for development, CI and demos. What monolith mode means when one unit holds both C# modules and Rust services is a design question of ARCH 9.
- **ARCH 10 (JAM-677):** mode equivalence. CI runs the acceptance suite in monolith, full-split distributed and one hybrid topology, and compares the business outcome of a seeded order-to-cash run across them. This ticket makes rule 9's "CI runs the acceptance suite in both" and the Definition of done's "both deployment modes are green" into enforced checks.
- **ARCH 57 (JAM-724):** distributed production on CrossDB server mode.

**Distributed mode is test-only until ARCH 57** (approved by the user on 2026-12-07). Until then it runs only in CI and in demos, and production stays a single process.

## What rule 9 asks of new code now

- Call another context only through its contract package: its generated C# interface or Rust trait. Never call its implementation. `arch-fitness` enforces this (rule 1).
- A Rust service made by `arch-scaffold` declares the contracts it publishes and consumes in its `service.cxd` ([ARCH Service Descriptor Format](ARCH-Service-Descriptor-Format)). The topology checks of ARCH 9 will read those declarations.
