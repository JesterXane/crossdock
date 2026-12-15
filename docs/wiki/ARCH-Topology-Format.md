# ARCH Topology Format

_Last updated: 2026-12-14, during JAM-676 (ARCH 9). Format 1 (`topology/1`) was drafted from the user's ARCH 9 design decisions 2, 3, 5, 14, 22 and 24 (2026-12-14). Its reader is `arch/crates/arch-topology`._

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

## Checks

**Manifest checks** need only the file. Every reader runs them, the hosts included (decision 22):

- each service is in at most one unit (`duplicate-service`);
- the router's address and every unit's address are distinct (`duplicate-address`). Addresses are compared as written, and lowercase is required, so `localhost:1` and `127.0.0.1:1` count as different;
- every route is distinct across the whole manifest (`duplicate-route`);
- the plan asked for names a unit in the manifest (`unknown-unit`, reported by `topology-ffi/1` and `arch-topology up --unit`).

**Descriptor checks** need the repository's `service.cxd` files ([ARCH Service Descriptor Format](ARCH-Service-Descriptor-Format)). `arch-topology check`, `arch-topology up` and `arch-fitness check` run them:

- each unit's `service` names a `kind: service` descriptor (`unknown-service`);
- exactly one `kind: host` descriptor lists that service in its `services` (`no-host`, or `many-hosts`). Since ARCH 9 every host lists exactly one service;
- every service a unit's descriptor consumes (`consumes`, `- from: <service>`) has a unit in the same manifest (`missing-provider`). The message names both services, for example: `orders consumes pim, which has no unit in this topology`.

A manifest need not place every service in the repository. A topology may run a subset, as long as every unit's providers are in it.

## Routing

`arch-router` matches a request's path, without its query, against every route. A route matches when the path equals it, or when the path starts with it followed by `/`. The longest matching route wins. A request that matches no route is answered `404` with problem details. The router never rewrites the path: `/api/pim/v1/items` reaches PIM's host as `/api/pim/v1/items`.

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

## Errors

The reader stops at the first error and reports `path:line:column: code: message`, with lines and columns counted as in the service descriptor. Codes are stable across versions:
- the lexer's `encoding`, `too-large`, `line-ending`, `tab`, `indent`, `syntax` and `duplicate-key`;
- the schema's `unknown-key`, `missing-key`, `bad-value` and `format-version`;
- the manifest checks' `duplicate-service`, `duplicate-address`, `duplicate-route` and `unknown-unit` (reported at `1:1`);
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

## Fuzzing

Rule 13's fuzz target for this format is deferred until the CrossDB MVP ships (CLAUDE.md rule 22). `arch/formats.txt` names the ticket that adds it.

## Versioning

The version is the `format` entry. A later format must read every format-1 golden file to the same plans and reject every invalid one with the same error code. The plan's own version is its first line, `plan 1`.
