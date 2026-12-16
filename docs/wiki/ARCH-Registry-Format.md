# ARCH Registry Format

_Last updated: 2026-12-15, during JAM-678 (ARCH 11). Drafted from the user's ARCH 11 design decisions 1–38 (2026-12-15), recorded as comments on JAM-678 and in `docs/proof/JAM-678.md`._

The **service registry** maps a service name to its live instances. Every instance registers itself, renews a lease, and is evicted when its lease expires. Clients keep a cached view of the registry and refresh it with delta fetches, so they keep routing when every registry node is down.

The design is Netflix Eureka's (decisions 6 and 7): available rather than consistent (AP), with peer replication between nodes, leases and self-preservation. Where this page follows a Eureka setting or behaviour, it cites the Eureka source or wiki.

This page specifies:
- what the registry does: its records, its nodes' rules, its clients' rules;
- its rpc/1 contract, `contracts/registry.cxi`;
- the registry digest;
- the shared vectors, format `registry-vectors/1`, which keep the Rust and C# clients identical (decision 8).

Rule 14 applies: this page is written before the code, the vectors format is versioned, and its golden files must be read the same way by every later version. The timings and node addresses come from the topology manifest's `registry:` block ([ARCH Topology Format, format 3](ARCH-Topology-Format#schema-format-3)).

## Where it runs

- **Nodes.** The registry is the Rust service `registry` (`arch/services/registry`), made by `arch-scaffold` (decision 3). Its nodes are the addresses in the topology's `registry:` block. `arch-topology up` starts one process per node, each with its own plan (`registry@<address>`, [Plan 2](ARCH-Topology-Format#plan-2)).
- **The core.** `arch/crates/arch-registry` holds the rules on this page as sans-IO state machines: a node's registry and a client's cache. They take the time and each message, and say what to send and what changed. The service and every Rust client drive them.
- **Clients** (decision 17):
  - every Rust service, through the chassis;
  - every C# module host, through `Crossdock.Registry`, the C# twin of the client core (decision 8), from `ModuleHost`;
  - `arch-router`, for public traffic (decision 28);
  - the CLI `arch-registry` (`arch/tools/arch-registry-cli`), for the admin view and overrides (decision 14).
- **Storage.** A node holds its registry in memory (decision 5): a restarted node syncs from a peer. JAM-1143 (ARCH 11b) adds a CrossDB store behind the same store interface.

## Instances

An **instance** is one process of a unit in the topology. Its record:

| Field | Meaning |
| -- | -- |
| `id` | `<service>@<address>`, for example `pim@127.0.0.1:8101` (decision 21) |
| `service` | the unit's service name; the contract's field `service_name`, because `service` is a keyword of the IDL |
| `address` | where it listens, for its HTTP API and its rpc/1 |
| `zone`, `cell` | from the topology, `default` when not set (decision 27) |
| `build` | the executable's package version: Cargo's `CARGO_PKG_VERSION`, or .NET's assembly informational version (decision 27) |
| `incarnation` | a UUIDv7 the process takes when it starts (decision 35) |
| `revision` | a counter the process starts at 1 and raises each time it changes its own record |
| `status` | what the instance reports: `STARTING`, `UP` or `DOWN` |
| `override` | `OUT_OF_SERVICE` set by an admin, or none, with its stamp (decision 36); the contract's field `admin_override`, because `override` is a reserved word in Rust |

**Effective status.** An instance's effective status is `OUT_OF_SERVICE` when its override is set, and otherwise its reported status. Clients route only to instances whose effective status is `UP`. These are four of Eureka's `InstanceStatus` values; Eureka's fifth, `UNKNOWN`, is not used ([InstanceInfo.java](https://github.com/Netflix/eureka/blob/master/eureka-client/src/main/java/com/netflix/appinfo/InstanceInfo.java)).

**Versions and rule 4** (decision 22). A record's **version** is the pair (`incarnation`, `revision`), compared in that order. UUIDs compare by their 16 bytes, unsigned, so a UUIDv7 from a later start is greater ([RFC 9562, section 5.7](https://www.rfc-editor.org/rfc/rfc9562#section-5.7)). A node applies an instance's write only when the write's version is at least the version it holds. So a write applied twice, or replayed by replication, has no further effect. This version is the registry's idempotency key, in place of the IDL's `@command` and its `IdempotencyKey` (rule 4). A registry write sets a state, and is repeated on every renewal, so a stored key per write would add nothing.

**Override stamps** (decision 23). An override carries a stamp (`revision`, `node`), compared in that order:
- `revision` is one more than the greatest override revision the receiving node has seen for that instance id;
- `node` is the receiving node's position in the `registry:` block, from 0.

An override, or the clearing of one, replaces the stored one only if its stamp is greater. An override belongs to the instance id, not to an incarnation, so it survives a restart of the process. Only an admin clears it.

## A node

### Writes from instances

The `replicated` flag of each call is false when a client sends it and true when a node forwards it.

- **`register(instance)`.** If the record's version is less than the one held, the node answers `superseded` and stores nothing: the caller is an older process. Otherwise it stores the record, keeping any override, and starts the lease at `now + expire`. A new id adds one to the expected renewals ([Self-preservation](#self-preservation)).
- **`renew(id, incarnation, revision)`**:
  - the node holds no record of `id`, or one with a smaller version: it answers `not_found`. The instance then registers again with its full record, as in Eureka ([AbstractInstanceRegistry.renew](https://github.com/Netflix/eureka/blob/master/eureka-core/src/main/java/com/netflix/eureka/registry/AbstractInstanceRegistry.java));
  - the version held is greater: it answers `superseded`, and the caller is an older process;
  - otherwise the lease restarts at `now + expire`.
- **`cancel(id, incarnation)`.** If the stored incarnation is not greater, the node removes the record. The removal is recorded for deltas, and the expected renewals drop by one. An instance cancels when it shuts down cleanly.

A lease is the node's own: each node restarts it from its own clock when a write reaches it, directly or by replication. Leases are never sent between nodes, so node clocks need not agree.

### Overrides from admins

- **`set_override(id, out_of_service)`.** The node stamps the change ([Override stamps](#instances)) and stores it, even for an id it holds no record of, so an override set before an instance starts still applies.

### Replication

This is Eureka's peer replication (decision 6; [Understanding Eureka Peer to Peer Communication](https://github.com/Netflix/eureka/wiki/Understanding-Eureka-Peer-to-Peer-Communication)).

- A node that accepts a client's `register`, `renew`, `cancel` or `set_override` forwards the same call to every other node, with `replicated` true and, for an override, with the stamp it assigned. A node never forwards a call it received with `replicated` true.
- Forwarding is asynchronous and best effort: the client's answer does not wait for it. A forward that fails is not retried.
- When a forwarded `renew` is answered `not_found`, the forwarding node sends that peer its full record of the instance as a forwarded `register`. So a peer that missed a registration catches up on the next renewal.
- A node applies a forwarded call by the same rules as a client's, and restarts the lease from its own clock.

### Startup

A starting node asks each other node in turn for `fetch_full`, in the manifest's order, and stores every record from the first that answers. Each record gets a fresh lease at `now + expire`. A record that a write stored while the sync ran is kept when its version is greater. Until the sync ends, the node answers every fetch with `syncing`. If no node answers, it accepts writes at once but answers every fetch with `syncing` for `sync-empty-wait`, so clients don't take an empty view for the truth. Eureka does the same with `waitTimeInMsWhenSyncEmpty` ([DefaultEurekaServerConfig.java](https://github.com/Netflix/eureka/blob/master/eureka-core/src/main/java/com/netflix/eureka/DefaultEurekaServerConfig.java)).

### Eviction

Every `eviction-interval`, unless self-preservation is on, a node evicts expired leases. A lease is expired when `now` is past its end.

- The node collects every expired lease.
- It may evict at most `size − floor(size × renewal-threshold / 100)` of them, where `size` is the number of records it holds. Eureka caps each run the same way, at 15% of the registry by default ([AbstractInstanceRegistry.evict](https://github.com/Netflix/eureka/blob/master/eureka-core/src/main/java/com/netflix/eureka/registry/AbstractInstanceRegistry.java)).
- When it may evict fewer than have expired, it picks them in a random order, as Eureka does, so no one service loses all its instances first. The order is a Fisher–Yates shuffle of the expired ids, sorted in byte order first, drawing with Xoshiro256** (`crossdb-prims`): for i from the last index down to 1, swap i with `below(i + 1)`. The generator is seeded from the OS in a node, and from the vector file's seed in the vectors.
- An eviction is recorded for deltas like a cancel, and lowers the expected renewals. It is never forwarded: every node evicts on its own.

### Self-preservation

Self-preservation stops eviction when renewals fall sharply, which more likely means a network partition than mass death (decisions 7 and 34; [Server Self Preservation Mode](https://github.com/Netflix/eureka/wiki/Server-Self-Preservation-Mode)).

- **Expected renewals.** The node keeps `expected`, the number of instances it expects to renew. It sets `expected` to the number of records it holds at startup and every `threshold-update-interval`. A new id's `register` raises it by one, and a `cancel` or an eviction lowers it by one.
- **Threshold.** `threshold = floor(expected × 2 × renewal-threshold / 100)`: the renewals expected in a window of two renewal intervals, at the threshold's share. At the defaults this is Eureka's `numberOfRenewsPerMinThreshold`, `expected × (60 / 30) × 0.85` ([AbstractInstanceRegistry.updateRenewsPerMinThreshold](https://github.com/Netflix/eureka/blob/master/eureka-core/src/main/java/com/netflix/eureka/registry/AbstractInstanceRegistry.java)).
- **Measured renewals.** The node counts the renewals it accepted in the last full window of `2 × renew`, client and forwarded alike. Windows are aligned to multiples of `2 × renew` from the node's start, like Eureka's per-minute `MeasuredRate`.
- **Self-preservation is on** while the last full window's count is below `threshold` and `threshold` is above 0. Each change between on and off is recorded, and reported to the admin view and telemetry.

### Deltas

A node records each change for `delta-retention`: a register or renewal that changed a record's version, status or override, an override change, a cancel and an eviction. Each entry holds only the instance id and the time. A renewal that changes nothing is not a change.

- **`fetch_full()`** returns every record and the [digest](#the-digest).
- **`fetch_delta()`** returns, for each id with a change in the retention window:
  - its current record, if the node still holds one;
  - otherwise its id, as removed.

  It also returns the digest of the whole registry. This is Eureka's recently changed queue, with Eureka's apps hash replaced by the digest (decisions 9 and 26).

## A client

### The cache

- At start, a client fetches the full registry. Until that succeeds it uses its plan's `peer` lines as its view: one `UP` instance per line ([Plan 2](ARCH-Topology-Format#plan-2)).
- Every `fetch-interval` it fetches a delta, applies it to its cache, and computes the digest of the result:
  - a changed record replaces the cached one if its version is at least the cached one's, or its override stamp is greater;
  - a removed id is dropped.
- If the digest differs from the one the node sent, the client fetches the full registry and replaces its cache, as a Eureka client does when its reconcile hash differs ([DiscoveryClient.java](https://github.com/Netflix/eureka/blob/master/eureka-client/src/main/java/com/netflix/discovery/DiscoveryClient.java)). So does a client whose last successful fetch is older than `delta-retention`: its delta would miss changes.
- A fetch answered `syncing` counts as failed, and the client tries the next node.

### When every node is down

The client keeps its last view for as long as no node answers, and keeps routing with it (decision 25). Once its last successful fetch is older than `stale-after`, it reports its cache as stale: a log line, once, and the gauge `registry.client.stale` set to 1. When a fetch succeeds again, the gauge returns to 0.

### Choosing a node

A client starts with node `xxh3_64(instance id) mod n`, where n is the number of nodes in its plan (decision 37). A client with no instance id, such as `arch-router` or the CLI, uses its listen address, or `0`. It stays with that node while it answers. When a call to it fails, the client tries the next node, wrapping around, and stays with the first that answers. Every call (`register`, `renew`, `cancel`, the fetches) goes to the current node.

### Its own registration

A host's client registers its own instance:
- `STARTING` once it starts;
- `UP` when its HTTP API is ready (a new revision);
- then it renews every `renew`.

On a clean shutdown it cancels. When a renewal is answered `not_found`, it registers again. When anything is answered `superseded`, it stops renewing and logs an error, because a newer process with its id is running.

### Picking an instance

`pick(service)` returns the cached instances of `service` whose effective status is `UP`, in round robin (decision 12). The client keeps one counter per service. It sorts the `UP` instances by id in byte order, and takes the one at `counter mod count`, then adds one to the counter. With no `UP` instance it returns none, and the caller fails the call with `UNAVAILABLE`. ARCH 12 replaces this with zone-aware load balancing.

### Calls and rule 10

Every call to a node runs through ARCH 13's resilience pipeline with the policy `registry` from `contracts/policies.cxr`, with a 1 s deadline (decision 38). The policy has a breaker and an attempt timeout as `standard` has, and no retry or budget, because failing over to the next node is the retry. Its fallback is the cached view. Every host's and service's `service.cxd` declares this as a sync consume of `registry`.

## The contract

`contracts/registry.cxi` (decision 10), package `registry` 1.0.0. `arch-idlgen` generates its Rust crate and its C# package with the rest.

```
/// The service registry's contract (ARCH 11): wiki ARCH-Registry-Format.
@owner(team: "crossdock-core")
package registry 1.0.0;

use kernel.{Error};

/// An instance's status as it reports it, or as an override sets it.
enum InstanceStatus {
  1: starting;
  2: up;
  3: down;
  4: out_of_service;
}

/// An admin's override and its stamp. `out_of_service` false is a cleared override.
record Override {
  1: out_of_service: boolean;
  2: revision: uint64;
  3: node: uint32;
}

/// One process of a unit, as it registers itself.
record Instance {
  1: id: text;
  2: service_name: text;
  3: address: text;
  4: zone: text;
  5: cell: text;
  6: build: text;
  7: incarnation: uuid;
  8: revision: uint64;
  9: status: InstanceStatus;
  10: admin_override: Override?;
}

/// The whole registry.
record Snapshot {
  1: instances: list<Instance>;
  2: digest: uint64;
}

/// The changes in a node's retention window, and the digest of the whole registry.
record Delta {
  1: changed: list<Instance>;
  2: removed: list<text>;
  3: digest: uint64;
}

/// A node's own state, for the admin view.
record NodeStatus {
  1: node: uint32;
  2: self_preservation: boolean;
  3: expected: uint32;
  4: threshold: uint32;
  5: last_window_renewals: uint32;
  6: syncing: boolean;
}

/// Why a registry call failed.
enum RegistryErrorCode {
  /// The node holds no record of the instance, or an older one: register again.
  1: not_found;
  /// The node holds a newer version of the instance: the caller is an older process.
  2: superseded;
  /// The node started with an empty registry and waits `sync-empty-wait` before it answers fetches.
  3: syncing;
  /// The record breaks a rule of ARCH-Registry-Format, such as an id that is not `service@address`.
  4: invalid_instance;
}

/// The service registry.
service Registry {
  register(1: instance: Instance, 2: replicated: boolean) -> boolean ! Error<RegistryErrorCode>;
  renew(1: id: text, 2: incarnation: uuid, 3: revision: uint64, 4: replicated: boolean)
    -> boolean ! Error<RegistryErrorCode>;
  cancel(1: id: text, 2: incarnation: uuid, 3: replicated: boolean) -> boolean ! Error<RegistryErrorCode>;
  /// `stamp` is empty from an admin; a forwarding node sends the stamp it assigned.
  set_override(1: id: text, 2: out_of_service: boolean, 3: stamp: Override?, 4: replicated: boolean)
    -> boolean ! Error<RegistryErrorCode>;
  fetch_full() -> Snapshot ! Error<RegistryErrorCode>;
  fetch_delta() -> Delta ! Error<RegistryErrorCode>;
  node_status() -> NodeStatus;
}
```

A write answers `true` when it changed the node's registry and `false` when it changed nothing.

**Valid records.** `id` is exactly `service_name`, `@` and `address`. `service_name` is a word (`[a-z][a-z0-9]*(-[a-z0-9]+)*`, 1 to 64 characters). `address` is an address as the topology defines it. `zone` and `cell` are words. `build` is 1 to 64 printable ASCII characters. `revision` is at least 1. `status` is not `out_of_service`. Anything else is `invalid_instance`.

## The digest

The registry digest is XXH3-64, seed 0, over the canonical text of every record, in id byte order (decisions 9 and 13). Rust uses `crossdb_prims::xxhash::xxh3_64`; C# uses `System.IO.Hashing.XxHash3.HashToUInt64` with seed 0. Both follow the xxHash specification ([xxhash_spec.md](https://github.com/Cyan4973/xxHash/blob/dev/doc/xxhash_spec.md)). A record's canonical text is one line, ended by LF:

```
<id> <incarnation> <revision> <effective status>
```

- `incarnation` is the UUID's lower-case hyphenated text.
- `revision` is decimal.
- The effective status is upper case.

An empty registry is the digest of the empty input.

The digest covers what routing depends on, the effective status, and the version that stands for the rest of the record. Two caches with the same digest route the same way, up to XXH3-64 collisions.

## The admin view

- **JSON.** Each node serves `GET /registry/v1/view` on its chassis. It returns `{"node": …, "selfPreservation": …, "expected": …, "threshold": …, "lastWindowRenewals": …, "syncing": …, "instances": [...]}`. Each instance has `id`, `service`, `address`, `zone`, `cell`, `build`, `incarnation`, `revision`, `status`, `override` and `effectiveStatus`, in id order (decision 14).
- **CLI.** `arch-registry status <manifest>` fetches it from the first node that answers, and prints one table grouped by service, zone, build and effective status. `arch-registry override <manifest> <instance id> on|off` sets or clears an override through `set_override`.

## Telemetry

Through the chassis's telemetry in Rust, and `System.Diagnostics.Metrics` (meter `Crossdock.Registry`) in C#, with the same names (decision 15). Names use `-`, not `_`, as the chassis requires (decision 45).

**A node's**, each tagged `node` (its position):

| Name | Kind | Extra tag | Counts |
| -- | -- | -- | -- |
| `registry.registrations` | counter | – | applied `register` calls |
| `registry.renewals` | counter | – | accepted renewals |
| `registry.cancels` | counter | – | applied cancels |
| `registry.evictions` | counter | – | evicted leases |
| `registry.replications` | counter | `result`: `sent`, `failed` | forwarded calls |
| `registry.self-preservation` | gauge | – | 1 while on, else 0 |
| `registry.instances` | gauge | `status`: each effective status | records held |

**A client's**:

| Name | Kind | Extra tag | Counts |
| -- | -- | -- | -- |
| `registry.client.fetches` | counter | `kind`: `full`, `delta`; `result`: `ok`, `failed` | fetches |
| `registry.client.digest-mismatches` | counter | – | deltas whose digest differed |
| `registry.client.stale` | gauge | – | 1 while the cache is stale, else 0 |

## Shared vectors, format 1

The vectors drive the core with no I/O: a simulated clock, nodes that receive calls, and clients that apply what they fetch. The Rust tests (`arch/crates/arch-registry/tests/vectors.rs`) replay every file in `arch/crates/arch-registry/golden/registry-vectors/v1/` and must produce every expected line, in order. The C# twin has no node, so each fetch's expected lines also hold the node's answer (decision 40). The C# tests (`tests/Crossdock.Registry.Tests`) feed those answer lines to their client cache, and must produce every client line (`c<k> …`) in order; they skip every other line.

### Example

```
# One node, three instances. b stops renewing after 1 s; n1 evicts it once its lease is past.
registry-vectors: 1
nodes: 1
seed: 1
set renew 1000
set expire 3000
set eviction-interval 1000
set renewal-threshold 50

0 n1 register a 1 1 UP
  n1 ok true
0 n1 register b 1 1 UP
  n1 ok true
0 n1 register c 1 1 UP
  n1 ok true
# expected is 3, so the threshold is floor(3 × 2 × 50 / 100) = 3. No full window has ended yet: 0 renewals.
1000 n1 renew a 1 1
  n1 self-preservation on
  n1 ok false
1000 n1 renew b 1 1
  n1 ok false
1000 n1 renew c 1 1
  n1 ok false
# The window [0, 2000) counted 3 renewals.
2000 n1 renew a 1 1
  n1 self-preservation off
  n1 ok false
2000 n1 renew c 1 1
  n1 ok false
3000 n1 renew a 1 1
  n1 ok false
3000 n1 renew c 1 1
  n1 ok false
4000 n1 renew a 1 1
  n1 ok false
4000 n1 renew c 1 1
  n1 ok false
# b's lease ended at 4000; the run at 5000 is past it.
5000 c1 fetch-full n1
  n1 evict b
  n1 record a 1 1 UP
  n1 record c 1 1 UP
  n1 digest 0x3429a8f70cca5879
  c1 view a UP
  c1 view c UP
  c1 digest 0x3429a8f70cca5879
5000 c1 pick a
  c1 picked a
```

The digest is XXH3-64 of these two lines, each ended by LF:

```
a@127.0.0.1:1 00000000-0000-7000-8000-000000000001 1 UP
c@127.0.0.1:1 00000000-0000-7000-8000-000000000001 1 UP
```

An empty registry's digest is `0x2d06800538d394c2`, XXH3-64 of the empty input with seed 0.

### Grammar

UTF-8, LF line endings, at most 64 KiB. Blank lines and lines starting with `#` are ignored.

**Header.** In order:
- `registry-vectors: 1`;
- `nodes: <n>`, 1 to 16, naming nodes `n1` to `n<n>` (position 0 is `n1`);
- `seed: <u64 decimal>`, which seeds node k's eviction shuffle with `seed + k − 1`.

Then any number of `set <key> <value>` lines, a key from the topology's `registry:` block with its value as a decimal integer: whole milliseconds, or whole percent for `renewal-threshold`, as in a plan. Every key not set has its default.

**Steps.** Each step is a line with no indentation, `<t> <actor> <event>` or `<t> <event>`. The lines indented by two spaces after it are what must be emitted for it, in order. t is milliseconds on the simulated clock, never less than the previous step's. Every node starts at 0.

**Due work.** A node's timers fall due at fixed times from its start: an eviction run at every k × `eviction-interval`, and a threshold update at every k × `threshold-update-interval`, for k ≥ 1. Before a step at time t, every node runs the work that fell due after the previous step's time and at or before t: in time order, a threshold update before an eviction run at the same time, nodes in order. Its lines come first under the step.

An eviction run first decides self-preservation from the last full window, then evicts unless it is on. Before the first window ends, the last full window counts 0 renewals, so self-preservation is on until then whenever the threshold is above 0, as Eureka's lease expiration is off until its first measured minute ([MeasuredRate.java](https://github.com/Netflix/eureka/blob/master/eureka-core/src/main/java/com/netflix/eureka/util/MeasuredRate.java)). A node starts with self-preservation off, so the first run that turns it on emits a line.

**Ids.** Every step and emitted line names an instance by its **short id**. A **short id** `a` stands for the instance `a@127.0.0.1:1` of service `a`, and `a:2` for `a@127.0.0.1:2`, so a service can have several instances; a test may use any `[a-z][a-z0-9]*` as a service, with a port from 1 to 65535 (`:1` is left out). `pick` takes a service name. An incarnation `k` stands for the UUID `00000000-0000-7000-8000-` followed by k as 12 hex digits, so incarnations compare as their numbers do. Records have zone and cell `default` and build `1`.

| Step | Meaning |
| -- | -- |
| `<t> <node> register <id> <inc> <rev> <status>` | a client's `register` |
| `<t> <node> renew <id> <inc> <rev>` | a client's `renew` |
| `<t> <node> cancel <id> <inc>` | a client's `cancel` |
| `<t> <node> override <id> on\|off` | an admin's `set_override` |
| `<t> deliver` | every forward emitted so far and not yet delivered is delivered, in the order emitted |
| `<t> drop <node> <node>` | forwards from the first node to the second are lost from now on |
| `<t> heal <node> <node>` | they are delivered again |
| `<t> <client> fetch-full <node>` | client `c1`, `c2`, … fetches the full registry from the node and replaces its cache |
| `<t> <client> fetch-delta <node>` | it fetches a delta and applies it, with a full fetch on a mismatch |
| `<t> <client> pick <service>` | it picks an instance |
| `<t> tick` | nothing happens, apart from what falls due |

Emitted lines:

| Line | Meaning |
| -- | -- |
| `<node> ok true\|false` | the call succeeded, and changed the registry or not |
| `<node> error <code>` | the call failed with a `RegistryErrorCode` |
| `<node> forward <node> <call>` | the node forwards a call, written like its step (an override as `override <id> on\|off <revision> <node>`) |
| `<node> evict <id>` | an eviction |
| `<node> self-preservation on\|off` | a change of self-preservation |
| `<node> record <id> <inc> <rev> <status> [override on\|off <revision> <node>]` | a fetch's answer: one line per record, in id order, with its reported status and its override, if it has one |
| `<node> removed <id>` | a delta's answer: one line per removed id, in id order, after its records |
| `<node> digest <hex>` | the end of a fetch's answer: the digest it carries |
| `<client> view <id> <effective status>` | after a fetch, one line per cached record, in id order |
| `<client> digest <hex>` | after a fetch, the digest of the cache |
| `<client> mismatch` | a delta's digest differed from the cache's, so the client fetches the full registry: the node's answer and the client's lines follow |
| `<client> picked <id>\|none` | the result of `pick` |

A digest is written `0x` and 16 lower-case hex digits. In a `record` line, `<node>` of an override is the stamp's node position from 0. A fetch answered with an error emits `<node> error <code>` and leaves the cache as it was.

A file that breaks the grammar is an error in both test suites, with its line number; such a file is never committed to `v1/`.

## Golden files

`arch/crates/arch-registry/golden/registry-vectors/v1/` holds the `*.vectors` files, among them `example.vectors`, which must equal this page's example. The folder is append-only and registered in `arch/formats.txt`, so `crossdb-policy formats --root arch` freezes it. Git treats it as binary (`.gitattributes`), so line endings are never converted. The contract's own wire form is ARCH 7's ([ARCH RPC Format](ARCH-RPC-Format)), pinned by `contracts/registry.api`.

## Fuzzing

Pending: JAM-1144 (Machinery, deferred until the MVP ships by rule 22) adds the fuzz target for the vector reader and the rule 19 review of the registry's request handling. `arch/formats.txt` records the format as `pending:JAM-1144`.

## Versioning

This is format 1 of `registry-vectors`. A later format must read every golden file of `v1` the same way. The contract follows the IDL's versioning ([ARCH Contract IDL Format, Packages and versions](ARCH-Contract-IDL-Format#packages-and-versions)).
