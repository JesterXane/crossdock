# ARCH Topology Format

_Last updated: 2026-12-15, during JAM-678 (ARCH 11). Format 1 (`topology/1`) was drafted from the user's ARCH 9 design decisions 2, 3, 5, 14, 22 and 24 (2026-12-14). Format 3 adds the service registry and units with several instances, from ARCH 11's decisions (2026-12-15). Its reader is `arch/crates/arch-topology`._

A **topology manifest** is a reviewed text file in `topology/` at the repository root, for example `topology/full-split.cxt`. It says where every service runs. Since ARCH 9 there is no monolith mode (CLAUDE.md rule 9): every module and every Rust service is its own process, and a manifest gives each one:
- its **unit**, which is exactly one service;
- the address it listens on;
- its data folder;
- the public HTTP routes that the front router, `arch-router`, sends to it.

Three programs read a manifest:

- `arch-topology check <manifest>` and `arch-topology up <manifest>` (`arch/tools/arch-topology`). They run the manifest checks and the descriptor checks ([Checks](#checks)). `up` then starts every unit and the router on this machine.
- every host, at startup. It reads its own unit's **plan** through `topology-ffi/1` ([ARCH Topology FFI Format](ARCH-Topology-FFI-Format)). The host runs the manifest checks only, because a deployed host has no descriptors.
- `arch-fitness check`, which runs both kinds of check on every `topology/*.cxt` on each CI run.

Rule 14 applies:
- this page is written before the code;
- the format is versioned;
- the golden files in `arch/crates/arch-topology/golden/topology/v1/` must be read the same way by every later version.

## Example

```
# Topology manifest (format 1): wiki ARCH-Topology-Format
format: 1
name: full-split

router:
  listen: 127.0.0.1:8080

units:
  - service: pim
    listen: 127.0.0.1:8101
    data: data/pim
    routes:
      - /api/pim
  - service: messaging
    listen: 127.0.0.1:8102
    data: data/messaging
  - service: orders
    listen: 127.0.0.1:8103
```

## Lexical rules and entry forms

These are the same as the service descriptor's, read by the same lexer (`arch/crates/decl-lex`): wiki [ARCH-Service-Descriptor-Format](ARCH-Service-Descriptor-Format), sections "Lexical rules", "Entry forms" and the `word` and `text` value types. In short:
- UTF-8 without a byte-order mark, at most 64 KiB;
- LF or CRLF line endings;
- `#` comments;
- two-space indentation, with tabs rejected outside quoted text;
- `key: value` fields, `key:` blocks and `- ` list items;
- unquoted or quoted text.

## Schema, format 1

Every file starts with `format: 1` as its first entry. Any other number is an error: "format N is not supported by this reader".

| Key | Required | Type |
| -- | -- | -- |
| `format` | yes, first | `1` |
| `name` | yes | word: the topology's name, for logs and the plan |
| `router` | yes | a block with one key, `listen: <address>`: where `arch-router` listens |
| `units` | yes | a list of 1 to 256 mappings, below |

**`units` items.** A mapping that starts with `- service: <name>`, then:

| Key | Required | Type |
| -- | -- | -- |
| `service` | yes, first | word: the `name` of a `kind: service` descriptor |
| `listen` | yes | address: where the unit's host listens, for its HTTP API and its RPC (rpc/1) |
| `data` | no | data path: the unit's own data folder. A service with no store has none |
| `routes` | no | a list of 1 to 64 routes: the public path prefixes `arch-router` sends to this unit |

Keys are a closed set at each place, and each key appears once.

**Value types.**

| Type | Grammar | Example |
| -- | -- | -- |
| address | a host, `:` and a port: a decimal integer from 1 to 65535 with no leading zero. The host is an IPv4 address in dotted-decimal form (four decimal integers from 0 to 255 with no leading zero), an IPv6 address in square brackets (the text form of [RFC 4291, section 2.2](https://www.rfc-editor.org/rfc/rfc4291#section-2.2)), or a DNS name of 1 to 253 bytes made of labels of 1 to 63 `a`–`z`, `0`–`9` and `-` characters, not starting or ending with `-`, joined by `.` | `127.0.0.1:8101` |
| data path | text, 1 to 4,096 bytes, with no `..` segment. It is **absolute** if it starts with `/` (or, on Windows, with a drive letter, `:` and `\` or `/`, or with `\\`). Otherwise it is **relative** and resolves against the folder that holds the manifest | `data/pim` |
| route | `/` followed by 1 to 16 segments joined by `/`. Each segment is 1 to 64 bytes of `a`–`z`, `0`–`9` and `-`. No trailing `/`, at most 256 bytes | `/api/pim` |

## Schema, format 3

_Added by ARCH 11 (JAM-678), decisions 2, 11, 24, 27, 31, 33 and 39, approved by the user on 2026-12-15._

Format 3 adds the service registry ([ARCH Registry Format](ARCH-Registry-Format)) and units with several instances. A reader of format 3 still reads every format 1 file exactly as before. A format 1 file has no registry, and its plans stay `plan 1`.

```
# Topology manifest (format 3): wiki ARCH-Topology-Format
format: 3
name: registry-demo

router:
  listen: 127.0.0.1:8080

registry:
  nodes:
    - 127.0.0.1:8761
    - 127.0.0.1:8762
    - 127.0.0.1:8763
  renew: 1s
  expire: 3s

units:
  - service: pim
    listen: 127.0.0.1:8101
    data: data/pim
    zone: east
    routes:
      - /api/pim
  - service: sample
    instances:
      - listen: 127.0.0.1:8201
        zone: east
      - listen: 127.0.0.1:8202
        zone: west
        cell: c2
```

Every file starts with `format: 3`. The top-level keys are those of format 1, plus:

| Key | Required | Type |
| -- | -- | -- |
| `registry` | yes | a block, below |

**`registry` block.**

| Key | Required | Type | Default |
| -- | -- | -- | -- |
| `nodes` | yes | a list of 1 to 16 addresses: where the registry's nodes listen. One node suits a laptop; three or more survive the loss of one | – |
| `renew` | no | duration from 1 ms: how often an instance renews its lease | `30s` |
| `expire` | no | duration, more than `renew`: how long a lease lasts without a renewal | `90s` |
| `eviction-interval` | no | duration from 1 ms: how often a node evicts expired leases | `60s` |
| `renewal-threshold` | no | percent from 1 to 100: below this share of the expected renewals, self-preservation stops eviction | `85%` |
| `threshold-update-interval` | no | duration from 1 ms: how often a node recomputes the expected renewals | `900s` |
| `fetch-interval` | no | duration from 1 ms: how often a client fetches a delta | `30s` |
| `delta-retention` | no | duration, at least `fetch-interval`: how long a node keeps a change for delta fetches | `180s` |
| `sync-empty-wait` | no | duration: how long a starting node that synced nothing from a peer refuses fetches, so clients have time to register | `300s` |
| `stale-after` | no | duration from 1 ms: how long a client may go without a successful fetch before it reports its cache as stale | `180s` |

The value types are the resilience catalog's ([ARCH Resilience Policy Format, value types](ARCH-Resilience-Policy-Format#value-types)): a duration is a decimal integer then `ms` or `s`, at most one hour, and a percent is an integer then `%`. The defaults are Netflix Eureka's (decision 7), except `stale-after` (decision 32), which Eureka does not have:

| Key | Eureka setting and default |
| -- | -- |
| `renew` | `leaseRenewalIntervalInSeconds`, 30 ([AbstractInstanceConfig.java](https://github.com/Netflix/eureka/blob/master/eureka-client/src/main/java/com/netflix/appinfo/AbstractInstanceConfig.java)) |
| `expire` | `leaseExpirationDurationInSeconds`, 90 (ibid.) |
| `eviction-interval` | `evictionIntervalTimerInMs`, 60,000 ([DefaultEurekaServerConfig.java](https://github.com/Netflix/eureka/blob/master/eureka-core/src/main/java/com/netflix/eureka/DefaultEurekaServerConfig.java)) |
| `renewal-threshold` | `renewalPercentThreshold`, 0.85 (ibid.) |
| `threshold-update-interval` | `renewalThresholdUpdateIntervalMs`, 15 × 60 × 1,000 (ibid.) |
| `fetch-interval` | `registryFetchIntervalSeconds`, 30 ([DefaultEurekaClientConfig.java](https://github.com/Netflix/eureka/blob/master/eureka-client/src/main/java/com/netflix/discovery/DefaultEurekaClientConfig.java)) |
| `delta-retention` | `retentionTimeInMSInDeltaQueue`, 3 × 60 × 1,000 ([DefaultEurekaServerConfig.java](https://github.com/Netflix/eureka/blob/master/eureka-core/src/main/java/com/netflix/eureka/DefaultEurekaServerConfig.java)) |
| `sync-empty-wait` | `waitTimeInMsWhenSyncEmpty`, 1,000 × 60 × 5 (ibid.) |

**`units` items, format 3.** A unit has either one instance or a list of them:

- **One instance:** the format 1 keys `service`, `listen`, `data` and `routes`, plus `zone` and `cell`.
- **Several instances:** `service`, `routes` and `instances`, a list of 1 to 64 mappings. Each item starts with `- listen: <address>`, then optional `data`, `zone` and `cell`. A unit with `instances` has no `listen`, `data`, `zone` or `cell` of its own.

| Key | Required | Type |
| -- | -- | -- |
| `zone` | no, default `default` | word: the instance's zone |
| `cell` | no, default `default` | word: the instance's cell |
| `instances` | instead of `listen` | the list above |

A word is `[a-z][a-z0-9]*(-[a-z0-9]+)*`, 1 to 64 characters, the resilience catalog's name form.

**Instances and instance ids.** Every instance of a unit is its own process. Its **instance id** is `<service>@<address>`, for example `pim@127.0.0.1:8101` (decision 21). Addresses are unique, so instance ids are too.

## Checks

**Manifest checks** need only the file. Every reader runs them, the hosts included (decision 22):

- each service is in at most one unit (`duplicate-service`);
- the router's address, every registry node's address and every instance's address are distinct (`duplicate-address`). Addresses are compared as written, and lowercase is required, so `localhost:1` and `127.0.0.1:1` count as different;
- `expire` is more than `renew`, and `delta-retention` is at least `fetch-interval` (`bad-value`, at the second key, or at the first when the second is left at its default);
- every route is distinct across the whole manifest (`duplicate-route`);
- the plan asked for names a unit in the manifest, or, in format 3, an instance id of one (`unknown-unit`, reported by `topology-ffi/1` and `arch-topology up --unit`). A unit with several instances, the registry's nodes included, must be asked for by instance id, because its service name alone does not say which process is starting (`ambiguous-unit`, reported the same way).

**Descriptor checks** need the repository's `service.cxd` files ([ARCH Service Descriptor Format](ARCH-Service-Descriptor-Format)). `arch-topology check`, `arch-topology up` and `arch-fitness check` run them:

- each unit's `service` names a `kind: service` descriptor (`unknown-service`);
- exactly one `kind: host` descriptor lists that service in its `services` (`no-host`, or `many-hosts`). Since ARCH 9 every host lists exactly one service;
- every service a unit's descriptor consumes (`consumes`, `- from: <service>`) has a unit in the same manifest (`missing-provider`). The message names both services, for example: `orders consumes pim, which has no unit in this topology`.
- in format 3, `registry` is a `kind: service` descriptor, and the registry block counts as its unit: a unit that consumes `registry` needs no unit of that name. `arch-topology up` starts each node from the registry service's own program, its descriptor's `run` entry, because the registry is a Rust service with no host (ARCH 11). A registry error is reported at the first node's address (`unknown-service`).

A manifest need not place every service in the repository. A topology may run a subset, as long as every unit's providers are in it.

## Routing

`arch-router` matches a request's path, without its query, against every route. A route matches when the path equals it, or when the path starts with it followed by `/`. The longest matching route wins. A request that matches no route is answered `404` with problem details. The router never rewrites the path: `/api/pim/v1/items` reaches PIM's host as `/api/pim/v1/items`.

**Format 3.** The router is a registry client (decision 28). It sends each request to the next UP instance of the matched unit, in round robin over its cached view ([ARCH Registry Format, picking an instance](ARCH-Registry-Format#picking-an-instance)), so an instance marked OUT_OF_SERVICE stops getting public traffic. Until its first successful fetch it uses the instances the manifest lists. A unit with no UP instance is answered `503` with problem details.

## The plan

A **plan** is what one unit needs to start: its own address and data folder, the router's address, and the address of every other unit. Until ARCH 11's registry, that address table is how a host fills `RpcBindings` with remote peers (ARCH 8). `topology-ffi/1` returns it as text, called `plan/1`. Lines end in LF, and there is no trailing blank line:

```
plan 1
topology full-split
unit pim
listen 127.0.0.1:8101
data /srv/crossdock/topology/data/pim
router 127.0.0.1:8080
peer messaging 127.0.0.1:8102
peer orders 127.0.0.1:8103
```

- `plan 1` comes first, then `topology <name>`, `unit <service>` and `listen <address>`, in that order.
- `data <absolute path>` is present only if the unit has `data`.
  - An absolute path is written exactly as given.
  - A relative path is joined to the manifest's folder with the platform's separator, and its empty and `.` segments are removed.
  - The path is not checked against the disk.
- `router <address>` comes next.
- Then one `peer <service> <address>` line per other unit, sorted by service name in byte order.

### Plan 2

A format 3 manifest gives `plan 2` (decision 29). `topology-ffi/1`'s unit argument may then be a unit's service name, for a unit with one instance, or an instance id. The registry's nodes are the instances of a unit named `registry`, with the zone and cell `default`, so a node's plan is asked for as `registry@<address>`. No unit in `units` may be named `registry` (`duplicate-service`).

```
plan 2
topology registry-demo
unit sample
instance sample@127.0.0.1:8202
listen 127.0.0.1:8202
zone west
cell c2
router 127.0.0.1:8080
registry 127.0.0.1:8761
registry 127.0.0.1:8762
registry 127.0.0.1:8763
renew 1000
expire 3000
eviction-interval 60000
renewal-threshold 85
threshold-update-interval 900000
fetch-interval 30000
delta-retention 180000
sync-empty-wait 300000
stale-after 180000
peer pim 127.0.0.1:8101
```

- The lines come in this order: `plan 2`, `topology <name>`, `unit <service>`, `instance <instance id>`, `listen <address>`, `zone <word>`, `cell <word>`, then `data <absolute path>` if the instance has data (resolved as in plan 1), then `router <address>`.
- One `registry <address>` line per node, in the manifest's order.
- One line per timing key, in the order of the `registry` block's table, with its value in whole milliseconds (`renewal-threshold` in whole percent). Every key is present, with its default when the manifest leaves it out, so a host needs no defaults of its own.
- Then one `peer <service> <address>` line per instance of every other unit, the registry's nodes excluded, sorted by service name and then address, in byte order. A host uses them as its seed until its first registry fetch (decision 1).

## Errors

The reader stops at the first error and reports `path:line:column: code: message`, with lines and columns counted as in the service descriptor. Codes are stable across versions:
- the lexer's `encoding`, `too-large`, `line-ending`, `tab`, `indent`, `syntax` and `duplicate-key`;
- the schema's `unknown-key`, `missing-key`, `bad-value` and `format-version`;
- the manifest checks' `duplicate-service`, `duplicate-address` and `duplicate-route`, and `unknown-unit` and `ambiguous-unit` (reported at `1:1`);
- the descriptor checks' `unknown-service`, `no-host`, `many-hosts` and `missing-provider`, reported at the unit's `service` entry.

## Golden files

The golden files are in `arch/crates/arch-topology/golden/topology/v1/`. `arch/crates/arch-topology/tests/golden.rs` checks them, and they are registered in `arch/formats.txt`, so `crossdb-policy formats --root arch` freezes them. Each `<name>.cxt` has exactly one of:

- `<name>.plans`: the plan of every unit, in the order of `units`, separated by one blank line, with the manifest's folder taken to be `/topology`. Every later reader must produce the same plans from the same file. The set covers:
  - this page's example and its CRLF copy;
  - absolute and relative data paths;
  - IPv6 and DNS-name addresses;
  - nested routes;
  - the largest port.
- `<name>.error`: the error code and `line:column` that every reader must report. Every parse error code on this page is pinned by at least one file.

`unknown-unit` cannot come from parsing. The same test pins it by asking `example.cxt` for a unit that file lacks. The descriptor checks are tested against fixture descriptors in `tests/descriptors.rs`.

Format 3's golden files are in `arch/crates/arch-topology/golden/topology/v3/`, in the same form. A format 3 file's `.plans` holds the plan of every instance, the registry's nodes first, then the units' instances in the manifest's order. The set covers this page's format 3 example, the defaults of every timing key, a unit with one instance and zone and cell set, and a unit with several instances. `ambiguous-unit` is pinned like `unknown-unit`, by asking the format 3 example for `sample`.

## Fuzzing

Rule 13's fuzz target for this format is deferred until the CrossDB MVP ships (CLAUDE.md rule 22). `arch/formats.txt` names the ticket that adds it.

## Versioning

The version is the `format` entry. A later format must read every format-1 golden file to the same plans and reject every invalid one with the same error code. The plan's own version is its first line: `plan 1` for a format 1 manifest, `plan 2` for format 3. The format 3 reader reads every format 1 golden file to its plan 1 unchanged.

There is no format 2 (ARCH 11 decision 39). Format 1's golden file `bad-format-2.cxt` pins `format: 2` as `format-version`, so every reader rejects it, and `arch/formats.txt` records `topology 2` as skipped. The plan keeps its own numbering, so a format 3 manifest gives `plan 2`.
