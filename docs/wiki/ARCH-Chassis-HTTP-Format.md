# ARCH Chassis HTTP Format

_Last updated: 2026-12-13, during JAM-674 (ARCH 7): RPC methods, trailers, resets and the RPC content limit, all within format 1. Format 1 (`chassis-http/1`) was drafted from the user's ARCH 4 design decisions 5, 12, 14, 15, 17, 19, 20 and 23, and approved by the user on 2026-12-12, as drafted (decision 25). Its writer is `arch/crates/arch-chassis`; its reader, for clients and tests, is `arch_chassis::wire`._

Every Rust service built on the ARCH service chassis (`arch-chassis`) answers the same HTTP endpoints with the same response bodies: liveness, readiness, its service descriptor, and errors as problem details. This page specifies what those endpoints and bodies are, which HTTP versions a chassis service speaks, the limits it enforces and how it stops. Module endpoints (a service's own routes) are not part of this format; only their error bodies are.

Rule 14 applies: this page is written before the code, the format is versioned, and the golden files in `arch/crates/arch-chassis/golden/chassis-http/v1/` must be read the same way by every later version. Every request a chassis service receives is untrusted input, so rule 19 applies to the HTTP/1.1 and HTTP/2 parsers, HPACK and the JSON parser. Their fuzz target and independent review are on ARCH 4m (JAM-1067), deferred until the MVP ships (CLAUDE.md rule 22).

## Transport

- **One TCP port, two protocols.** A chassis service listens on one TCP port, on all IPv4 addresses (`0.0.0.0`) (decision 23). The port is the single `tcp` port in its descriptor's `run:` `ports` (wiki [ARCH-Service-Descriptor-Format](ARCH-Service-Descriptor-Format), format 3). The environment variable `CROSSDOCK_LISTEN` (`host:port`, for example `127.0.0.1:8080`) overrides it. Without the override, a service whose descriptor has no `tcp` port, or more than one, refuses to start.
- **Protocol choice (decision 5).** The service reads each new connection's first bytes. If they are the HTTP/2 connection preface, `PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n` (24 octets, [RFC 9113 §3.4](https://www.rfc-editor.org/rfc/rfc9113#section-3.4)), the connection is HTTP/2 with prior knowledge ([RFC 9113 §3.3](https://www.rfc-editor.org/rfc/rfc9113#section-3.3)). As soon as the bytes differ from the preface, the connection is HTTP/1.1 ([RFC 9112](https://www.rfc-editor.org/rfc/rfc9112)), and the bytes already read are the start of its first request. There is no `Upgrade: h2c` and no TLS yet; ALPN `h2` comes with TLS (planned).
- **HTTP/1.0.** A request line with `HTTP/1.0` is served, and the connection closes after the response. A request line with major version 2 or more is answered with 505.

## Endpoints

The paths under `/health/` and `/service/` belong to the chassis. A module that registers a route under either refuses to start. `HEAD` is answered for every `GET` route, with the same status and header fields and no content ([RFC 9110 §9.3.2](https://www.rfc-editor.org/rfc/rfc9110#section-9.3.2)).

| Method and path | Status | Content-Type | Body |
| -- | -- | -- | -- |
| `GET /health/live` | 200 | `application/json` | [Liveness](#liveness) |
| `GET /health/ready` | 200 or 503 | `application/json` | [Readiness](#readiness) |
| `GET /service/descriptor` | 200 | `text/plain; charset=utf-8` | The service's `service.cxd`, byte for byte as built into the binary (decision 15) |

Any other method on these paths gets 405 with an `Allow` header field ([RFC 9110 §15.5.6](https://www.rfc-editor.org/rfc/rfc9110#section-15.5.6)) and a problem details body.

**RPC methods** (JAM-674, ARCH 7). A module may also serve RPC services (`Setup::rpc`). Their calls are answered on the same port, before the module's routes are matched: every request whose `content-type` is `application/grpc` with any subtype, and every request to the path of a method served. Their protocol is [ARCH-RPC-Format](ARCH-RPC-Format). A method path served twice, or one that a module's route also matches, refuses to start.

## Bodies

Every JSON body in this format is written canonically: UTF-8, no byte order mark, no whitespace outside strings, members in the order this page lists them, strings escaped as [RFC 8259 §7](https://www.rfc-editor.org/rfc/rfc8259#section-7) allows with only `"`, `\` and the control characters U+0000 to U+001F escaped (as `\"`, `\\`, `\b`, `\f`, `\n`, `\r`, `\t`, or `\u00XX` with lowercase hex for the rest). Numbers are integers without sign, leading zeros, fraction or exponent.

A reader (`arch_chassis::wire`) parses with `arch-json`'s strict parser ([RFC 8259](https://www.rfc-editor.org/rfc/rfc8259); duplicate member names refused), checks the members this page defines, and ignores members it does not know, so later versions can add members (see [Versioning](#versioning)).

### Liveness

```
{"status":"live"}
```

The process is running and serving HTTP. It says nothing about whether the service can do its work; that is readiness.

### Readiness

```
{"status":"ready","checks":[{"name":"startup","ready":true}]}
{"status":"not-ready","checks":[{"name":"startup","ready":true},{"name":"warm-up","ready":false,"detail":"cache is loading"}]}
```

| Member | Type | Meaning |
| -- | -- | -- |
| `status` | string | `ready` with status 200, or `not-ready` with status 503 |
| `checks` | array | Every readiness check, in the order the chassis and the module registered them |
| `checks[].name` | string | The check's name: 1 to 64 characters, lowercase ASCII letters, digits and `-`, unique within the service |
| `checks[].ready` | boolean | Whether the check passes |
| `checks[].detail` | string | Present only when `ready` is false, and only when the check gave a reason |

The service is ready when every check passes. Modules register their checks (decision 12). The chassis registers two of its own, first: `startup` passes once the service is listening; `shutdown` fails once the service starts stopping, with detail `the service is stopping` (see [Shutdown](#shutdown)).

### Problem details

Every error a chassis service returns, from the chassis or from a module, is a problem details object ([RFC 9457](https://www.rfc-editor.org/rfc/rfc9457)) with Content-Type `application/problem+json`:

```
{"type":"https://github.com/JesterXane/crossdock/wiki/Problem-Types#chassis-not-found","title":"No route matches the request path","status":404,"detail":"no route for /items/42/parts","code":"chassis-not-found"}
```

| Member | Type | Meaning |
| -- | -- | -- |
| `type` | string | `https://github.com/JesterXane/crossdock/wiki/Problem-Types#<code>` (decision 14): an anchor on the generated wiki page [Problem-Types](Problem-Types) |
| `title` | string | The problem type's fixed, human-readable summary ([RFC 9457 §3.1.3](https://www.rfc-editor.org/rfc/rfc9457#section-3.1.3)) |
| `status` | number | The HTTP status code, repeated ([RFC 9457 §3.1.2](https://www.rfc-editor.org/rfc/rfc9457#section-3.1.2)) |
| `detail` | string | Optional: this occurrence's explanation ([RFC 9457 §3.1.4](https://www.rfc-editor.org/rfc/rfc9457#section-3.1.4)) |
| `code` | string | An extension member ([RFC 9457 §3.2](https://www.rfc-editor.org/rfc/rfc9457#section-3.2)): the problem code, for programs to match on |

A **problem code** is 3 to 64 characters: lowercase ASCII letters, digits and `-`, starting with the owning module's name and a `-` (for example `chassis-not-found`). It is also the anchor of its section on the Problem-Types page, which GitHub derives from the heading unchanged because the code has no other characters. Each module declares its problem types in one table (code, status, title, description); `arch-fitness pages` generates the Problem-Types page from the tables (decision 14). `instance` is not used.

## Protocol errors

The chassis answers requests it cannot route or read with these problem codes. They are listed with their meaning on [Problem-Types](Problem-Types).

| Code | Status | When |
| -- | -- | -- |
| `chassis-bad-request` | 400 | A malformed request: request line, header field, framing ([RFC 9112 §6.3](https://www.rfc-editor.org/rfc/rfc9112#section-6.3)), missing or repeated `Host` ([RFC 9112 §3.2](https://www.rfc-editor.org/rfc/rfc9112#section-3.2)), or a path that is not valid percent-encoded UTF-8 |
| `chassis-not-found` | 404 | No route matches the path |
| `chassis-method-not-allowed` | 405 | A route matches the path, but not the method |
| `chassis-request-timeout` | 408 | The request's header section did not arrive within the header read limit |
| `chassis-payload-too-large` | 413 | The request content is larger than the body limit |
| `chassis-uri-too-long` | 414 | The request target is longer than 8 KiB |
| `chassis-unsupported-media-type` | 415 | A handler that reads JSON received another Content-Type |
| `chassis-invalid-json` | 400 | A handler that reads JSON received content that is not valid JSON under the parser's limits |
| `chassis-header-fields-too-large` | 431 | The header section is larger than its limit, or has too many fields |
| `chassis-internal` | 500 | A handler failed in a way it did not describe: it panicked. The detail names the route, for example `the handler of GET /items/{id} panicked`. The connection stays open. |
| `chassis-not-implemented` | 501 | A transfer coding other than `chunked` ([RFC 9112 §6.1](https://www.rfc-editor.org/rfc/rfc9112#section-6.1)) |
| `chassis-version-not-supported` | 505 | An HTTP major version other than 1 in an HTTP/1.x request line |

On HTTP/1.1, after every error in this table that the chassis itself detects in the request line, header section or framing (400, 408, a 413 for a declared `Content-Length` over the limit, 414, 431, 501 and 505), the service closes the connection after the response, because it can no longer be sure where the next request starts. A 413 that a handler returns while reading content keeps the connection only if the unread rest fits the drain rule under "Streaming". On HTTP/2, errors in a stream's header fields are the stream errors of [RFC 9113 §8.1.1](https://www.rfc-editor.org/rfc/rfc9113#section-8.1.1) (RST_STREAM with PROTOCOL_ERROR), and errors in framing or HPACK are connection errors (GOAWAY), as RFC 9113 §5.4 specifies.

## Bodies are streamed

Request and response content is streamed in both directions (decision 18). A handler reads the request content in pieces as it arrives and may write its response content in pieces.

- **HTTP/1.1.** Request content is read from the connection only as the handler asks for it. A request with `Expect: 100-continue` gets `HTTP/1.1 100 Continue` when the handler first asks ([RFC 9110 §10.1.1](https://www.rfc-editor.org/rfc/rfc9110#section-10.1.1)). Response content of known length is sent with `Content-Length`; streamed response content uses the chunked transfer coding ([RFC 9112 §7.1](https://www.rfc-editor.org/rfc/rfc9112#section-7.1)), or, for an HTTP/1.0 request, ends when the connection closes. Unread request content is read and discarded after the response, up to the body limit; beyond it, the connection closes.
- **HTTP/2.** Each stream's receive window is reopened with WINDOW_UPDATE only as the handler consumes content, so a slow handler slows its sender ([RFC 9113 §5.2](https://www.rfc-editor.org/rfc/rfc9113#section-5.2)). Response DATA frames are sent within the peer's stream and connection windows.
- **Trailers** (JAM-674). Response content can end with trailer fields, sent on HTTP/2 as a final HEADERS frame with END_STREAM ([RFC 9113 §8.1](https://www.rfc-editor.org/rfc/rfc9113#section-8.1)); RPC calls use them for `grpc-status`. Pseudo-header fields, the connection-specific fields of RFC 9113 §8.2.2 (`connection`, `keep-alive`, `proxy-connection`, `transfer-encoding`, `upgrade`), `date` and `content-length` are not sent in trailers; the handler is responsible for the rest of RFC 9110 §6.5.1's rules. On HTTP/1.1 they are dropped. Request trailers are read and discarded.
- **A reset ends the handler** (JAM-674). On HTTP/2, when the client resets a stream (RST_STREAM) or the connection fails before the response has ended, the handler's future is dropped at once and nothing more is sent on the stream.

## Header fields

Every response carries `Date` in the IMF-fixdate form ([RFC 9110 §5.6.7](https://www.rfc-editor.org/rfc/rfc9110#section-5.6.7)), for example `Sun, 06 Nov 1994 08:49:37 GMT`, from the chassis clock ([RFC 9110 §6.6.1](https://www.rfc-editor.org/rfc/rfc9110#section-6.6.1)). The chassis clock's wall time is its start time plus the runtime's monotonic time since then (decision 13); under the simulated runtime the start time is seeded. Responses with content carry `Content-Type`. HTTP/1.1 responses carry `Content-Length` or `Transfer-Encoding: chunked`, and `Connection: close` when the service will close the connection after them.

## Limits

Decision 17. Each is a setting with this default.

| Limit | Default | When exceeded |
| -- | -- | -- |
| HTTP/1.1 header section (request line included) | 16 KiB | 431 |
| HTTP/1.1 request target | 8 KiB | 414 |
| HTTP/1.1 header fields | 100 | 431 |
| Request content (both versions) | 1 MiB, except RPC calls, which have no total limit: each RPC message is limited to 4 MiB instead ([ARCH-RPC-Format](ARCH-RPC-Format), "Framing") | 413 before the handler runs if the length is declared; otherwise the handler's read fails with `chassis-payload-too-large` |
| HTTP/1.1 header read | 10 s from the first byte of a request | 408, then close |
| Idle connection | 60 s without a request in progress | HTTP/1.1: close. HTTP/2: GOAWAY with NO_ERROR, then close |
| HTTP/2 `SETTINGS_MAX_CONCURRENT_STREAMS` | 100 | RST_STREAM with REFUSED_STREAM ([RFC 9113 §5.1.2](https://www.rfc-editor.org/rfc/rfc9113#section-5.1.2)) |
| HTTP/2 `SETTINGS_INITIAL_WINDOW_SIZE` | 65,536 octets | FLOW_CONTROL_ERROR for a peer that sends past the window |
| HTTP/2 `SETTINGS_MAX_FRAME_SIZE` | 16,384 octets | FRAME_SIZE_ERROR |
| HTTP/2 `SETTINGS_HEADER_TABLE_SIZE` (HPACK) | 4,096 octets | COMPRESSION_ERROR for a larger table size update ([RFC 7541 §4.2](https://www.rfc-editor.org/rfc/rfc7541#section-4.2)) |
| HTTP/2 `SETTINGS_MAX_HEADER_LIST_SIZE` | 16,384 octets ([RFC 9113 §6.5.2](https://www.rfc-editor.org/rfc/rfc9113#section-6.5.2) size rule) | 431 on that stream |
| HTTP/2 `SETTINGS_ENABLE_PUSH` | 0 (the server never pushes) | |

The server's first SETTINGS frame states the six HTTP/2 values above. The connection-level receive window starts at the protocol's 65,535 octets and is reopened as content is consumed.

## Shutdown

Decision 20. On SIGTERM or SIGINT (Linux) or Ctrl+C (Windows), or when the program asks it to stop:

1. The `shutdown` readiness check fails, so `/health/ready` answers 503.
2. The service stops accepting connections.
3. HTTP/2 connections get GOAWAY with NO_ERROR and the highest stream ID the service will process ([RFC 9113 §6.8](https://www.rfc-editor.org/rfc/rfc9113#section-6.8)); streams already open finish.
4. HTTP/1.1 connections finish the request in progress, send its response with `Connection: close`, and close. Idle connections close at once.
5. When every connection has closed, or after the drain limit (30 s, a setting), the process exits.

## Golden files

`arch/crates/arch-chassis/golden/chassis-http/v1/`, with their `DIGESTS`:

| File | Content |
| -- | -- |
| `live.json` | The liveness body |
| `ready.json` | A readiness body with status `ready` |
| `not-ready.json` | A readiness body with status `not-ready`, with and without a detail |
| `problem-detail.json` | A problem details body with `detail` |
| `problem-plain.json` | A problem details body without `detail` |
| `problem-escapes.json` | A problem details body whose detail needs every kind of escape |

The tests check that the writer produces each file byte for byte and that the reader reads each one back to the same value.

## Fuzzing

Pending: ARCH 4m (JAM-1067) adds the `chassis-http` fuzz target and the HTTP/1.1, HTTP/2, HPACK and JSON targets. `arch/formats.txt` records it as `pending:JAM-1067`.

## Versioning

This is format 1. A later version may add endpoints, members and problem codes. It may not remove or change the meaning of anything here. Readers ignore members they do not know, as RFC 9457 §3.2 requires of problem details consumers ("Clients consuming problem details MUST ignore any such extensions that they don't recognize"), and the same rule applies to the liveness and readiness bodies.
