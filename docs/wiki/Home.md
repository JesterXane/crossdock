# Crossdock

Crossdock is a small simulated distributor that runs order to cash. Orders come in from trading partners, the warehouse picks and ships them, invoices go out and payments come back. AI agents investigate exceptions and propose fixes. A human approves each fix. A scorecard shows how often the agent is right.

**Status:** in progress. Milestone 0 (Setup) is under way.

## Pages

- [Architecture](Architecture): how the code is laid out and the rules it follows
- [Tech Stack Review](Tech-Stack-Review): which language each epic is built in (Rust for CrossDB, MSG and ARCH; C# for the rest until each epic decides), and why
- [Domain Guide](Domain-Guide): the supply chain concepts the simulator models
- [Data Model](Data-Model): every database table, its keys and why it is normalized
- [Messaging Storage Format](Messaging-Storage-Format): how the message broker stores its logs on disk, byte by byte
- [Messaging Code Guide](Messaging-Code-Guide): how the message broker's code is organized, and a chapter per ticket that teaches it
- [CrossDB Architecture](CrossDB-Architecture): CrossDB, Crossdock's own database engine in Rust: its workspace, layers, build gates, CI, the platform layer with its durability self-test, the async runtime, the Unicode layer, and errors, diagnostics and telemetry (most of the engine is planned)
- [CrossDB Storage Format](CrossDB-Storage-Format): the format policy every CrossDB format follows (versions, prefixes, checksums, write epochs, golden files), the format registry, and the primitives' formats, byte by byte
- [CrossDB Wire Protocol](CrossDB-Wire-Protocol): the client protocol's byte conventions and version rules (the protocol itself is planned, DB 51)
- [CrossDB Probe Journal Format](CrossDB-Probe-Journal-Format): the test-only probe journal that proves flush-failure recovery, byte by byte
- [CrossDB Runtime Trace Format](CrossDB-Runtime-Trace-Format): the trace of a deterministic runtime run, binary and text, byte by byte
- [CrossDB CrossQL Reference](CrossDB-CrossQL-Reference): the specification of CrossQL 1, CrossDB's query language (grammar, meaning, result model, error catalogue; the parser and executor are planned), and the collation names (BCP 47 and SQL Server), their settings and versions
- [CrossDB CrossQL Corpus Format](CrossDB-CrossQL-Corpus-Format): the file format of the CrossQL conformance corpus
- [CrossDB Error Codes](CrossDB-Error-Codes): every error code CrossDB returns, with its SQLSTATE (generated from `crossdb/errors.txt`)
- [CrossDB Quarantine Log Format](CrossDB-Quarantine-Log-Format): the log of quarantined pages and other units, byte by byte
- [CrossDB OTLP File Format](CrossDB-OTLP-File-Format): the files the OTLP file exporter writes, byte by byte
- [CrossDB Sort Key Format](CrossDB-Sort-Key-Format): `uca-sortkey/1`, the collation sort keys stored in collated indexes, byte by byte
- [CrossDB Code Guide](CrossDB-Code-Guide): how the CrossDB workspace's code is organized, and a chapter per DB ticket that teaches it
- [Context Map](Context-Map): the bounded contexts by tier and how they consume each other, generated from the service descriptors
- [Services](Services): the service catalog: every service, library and host, with its owner, tier, data and contracts, generated from the descriptors
- [ARCH Service Descriptor Format](ARCH-Service-Descriptor-Format): the `service.cxd` format every project declares itself in, and the checks `arch-fitness` runs on it
- [ARCH Artifact Format](ARCH-Artifact-Format): the signed `.cxa` file the process runner starts (manifest, files by SHA-512, Ed25519 signature), the signing key file and the node's content-addressed store
- [ARCH Run API Format](ARCH-Run-API-Format): the messages the node agent and the `arch-run` command send the process runner over its local socket, and the events it streams back
- [ARCH Run Log Format](ARCH-Run-Log-Format): the file the process runner writes each instance's output to, line by line, byte for byte, synced before an exit is reported
- [ARCH Run State Format](ARCH-Run-State-Format): the file the process runner keeps per instance so its instances survive a restart of the runner, and how it reattaches to them
- [ARCH Contract IDL Format](ARCH-Contract-IDL-Format): the `.cxi` format contract packages are written in, and the C# and Rust `arch-idlgen` generates from it
- [ARCH Chassis HTTP Format](ARCH-Chassis-HTTP-Format): `chassis-http/1`, what every Rust service on the chassis serves: HTTP/1.1 and HTTP/2 on one port, the health and descriptor endpoints, problem details, limits and shutdown
- [ARCH Problem Catalog Format](ARCH-Problem-Catalog-Format): `problem-catalog/1`, the `problems.cxp` file in which a Rust service declares its problem types, and the Rust constants generated from it
- [Problem Types](Problem-Types): every problem code a chassis service returns, generated from the chassis's problem tables and the services' problem catalogs
- [Deployment Modes](Deployment-Modes): the topology, every module in its own process behind arch-router (ARCH 9), and what CLAUDE.md rule 9 asks of new code
- [ARCH Topology Format](ARCH-Topology-Format) and [ARCH Topology FFI Format](ARCH-Topology-FFI-Format): the topology manifest and the plan a host reads
- [ARCH Code Guide](ARCH-Code-Guide): how the `arch/` workspace's code is organized, and a chapter per ARCH ticket that teaches it
- [ORM Schema Format](ORM-Schema-Format): the schema language every module's `.cxs` file is written in (format 1): its grammar, types, policies, errors and canonical form
- [ORM Rust Output](ORM-Rust-Output): the Rust that ORM 5 generates from a schema file: entities with dirty bits, views over batches, typed query functions and handles, and the runtime they use
- [ORM C# Output](ORM-CSharp-Output): the C# that ORM 6 generates from a schema file, the `Crossdock.Orm` runtime it uses, and the MSBuild target that generates it on every `dotnet build`
- [ORM Code Guide](ORM-Code-Guide): how the `orm/` workspace's code is organized, and a chapter per ORM ticket that teaches it
- [Setup and Run](Setup-and-Run): how to build, test and run it
- [Progress Log](Progress-Log): every finished ticket, with its proof of done

## Links

- Repo: https://github.com/JesterXane/crossdock
- Author: [James Godowns](https://www.linkedin.com/in/james-godowns-3121602b/)
- License: [all rights reserved](https://github.com/JesterXane/crossdock/blob/main/LICENSE). The code is public for viewing only.
