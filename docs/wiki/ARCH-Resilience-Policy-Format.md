# ARCH Resilience Policy Format

_Last updated: 2026-12-15, during JAM-678 (ARCH 11): the `registry` policy. Written during JAM-680 (ARCH 13). Formats `resilience-policy/1` and `resilience-vectors/1` were drafted from the user's ARCH 13 design decisions 1–34 (2026-12-14, recorded on JAM-680). The catalog's reader is `arch/crates/arch-policy`, its generator `arch/tools/arch-policygen`; the pipeline is `arch/crates/arch-resilience` (Rust) and `src/Crossdock.Resilience` (C#)._

ARCH 13 gives every remote call one **resilience pipeline**: a deadline, a bulkhead, a circuit breaker, retries under a retry budget, and a per-attempt timeout (CLAUDE.md rule 10). This page specifies three things:

- the **policy catalog**, `contracts/policies.cxr`: one repo-wide file that names every policy and its values (decision 5);
- the **pipeline's semantics**, which the Rust pipeline and its C# twin implement identically (decision 1);
- the **shared vectors**, text files that both implementations replay to prove they make the same decision at every step (decision 19).

Rule 14 applies to both formats: this page is written before the code, the formats are versioned, and their golden files must be read the same way by every later version.

## Where the pipeline runs

| Caller | Pipeline | Policy |
| -- | -- | -- |
| A Rust generated RPC client | `arch_resilience::ResilientChannel`, which wraps any `arch_wire::Channel` | the one its consumer names |
| A C# generated RPC client | `Crossdock.Rpc.ResilientRpcChannel`, which wraps any `Crossdock.Rpc.IRpcChannel` (decision 30) | the one its consumer names |
| The Eventing outbox's publish (`OutboxDispatcher` → `IEventPublisher.PublishAsync`) | `ResilienceDependency.ExecuteAsync` around each publish, dependency `messaging` | `outbox-publish` |

A pipeline is per **dependency**: one bulkhead, one breaker and one budget for each dependency a process calls, named by the dependency's service name. Two dependencies never share state, so a slow one fills only its own bulkhead (decision 10). Caches and databases adopt the pipeline in later tickets.

MSG 5's retry backoff (`src/Modules/Crossdock.Messaging/Groups/Retries/RetryPolicy.cs`) uses the pipeline's backoff and jitter primitives ([Backoff and jitter](#backoff-and-jitter)) but not the pipeline, since a broker redelivery is not a remote call (decision 3). Its multiplier is stored in integer hundredths, like the catalog's (`backoff_multiplier`, 100 to 1,000; decision 31).

### The layers

The pipeline itself is sans-IO: it takes the time and each attempt's outcome, and says what to do next. Each language has a driver that runs it on real time:

| | Rust | C# |
| -- | -- | -- |
| Sans-IO pipeline | `arch_resilience::Pipeline` | `Crossdock.Resilience.ResiliencePipeline` |
| Driver, one per dependency | `arch_resilience::ResilientChannel` | `Crossdock.Resilience.ResilienceDependency` (decision 32): `ExecuteAsync` for one-shot calls, `BeginCall` for streaming ones |
| RPC channel | `arch_resilience::ResilientChannel` | `Crossdock.Rpc.ResilientRpcChannel` |

`Crossdock.Resilience` is transport-neutral: statuses are gRPC code numbers, and it references no other project. `Crossdock.Rpc`, `Crossdock.Eventing` and `Crossdock.Messaging` reference it (decision 30).

### The outbox publish's statuses

A publish returns a result, not a gRPC status, so the outbox maps each outcome to the status the breaker records (decision 33). Only an outage is a failure:

| Publish outcome | Status | Breaker |
| -- | -- | -- |
| published | `OK` | success |
| `EventPublishErrorCode.Unavailable` | `UNAVAILABLE` | failure |
| the publisher threw | `UNKNOWN` | failure |
| `EventPublishErrorCode.Invalid` | `INVALID_ARGUMENT` | success |
| `EventPublishErrorCode.NoRoute`, `Refused` | `FAILED_PRECONDITION` | success |

Every failed outcome holds the aggregate, as before ARCH 13. A publish the pipeline ends itself (breaker open, bulkhead full, attempt timeout) holds it as `Unavailable`, and its event stays in the outbox. Every outbox of a process shares the one `messaging` pipeline.

## The policy catalog, format 1

### Example

```
# Resilience policies (resilience-policy/1): wiki ARCH-Resilience-Policy-Format.
format: 1

policies:
  - name: standard
    attempt-timeout: 1s
    bulkhead:
      max-concurrent: 25
      max-wait: 0ms
    breaker:
      window: count 100
      minimum-calls: 100
      failure-rate: 50%
      slow-call-rate: 100%
      slow-call-duration: 60s
      open-wait: 60s
      half-open-calls: 10
    retry:
      max-attempts: 3
      initial-backoff: 100ms
      max-backoff: 1s
      multiplier: 2
      jitter: full
    budget:
      percent: 10%
      min-per-second: 10
      window: 10s
  - name: outbox-publish
    attempt-timeout: 1s
    bulkhead:
      max-concurrent: 25
      max-wait: 0ms
    breaker:
      window: count 100
      minimum-calls: 100
      failure-rate: 50%
      slow-call-rate: 100%
      slow-call-duration: 60s
      open-wait: 60s
      half-open-calls: 10
```

### The repo's catalog

The Example above is the golden file `example.cxr`, frozen by rule 14. The repo's own catalog, `contracts/policies.cxr`, has grown since: ARCH 11 (JAM-678, decision 38) added `registry`. Its current text, which a test keeps equal to the file:

```
# The repo's resilience policies (resilience-policy/1): wiki ARCH-Resilience-Policy-Format. Every sync consume in a
# service.cxd names one of them (arch-fitness). arch-policygen generates src/Crossdock.Resilience/Policies.g.cs and
# arch/crates/arch-resilience/src/policies.rs from this file (decision 13).
format: 1

policies:
  - name: standard
    attempt-timeout: 1s
    bulkhead:
      max-concurrent: 25
      max-wait: 0ms
    breaker:
      window: count 100
      minimum-calls: 100
      failure-rate: 50%
      slow-call-rate: 100%
      slow-call-duration: 60s
      open-wait: 60s
      half-open-calls: 10
    retry:
      max-attempts: 3
      initial-backoff: 100ms
      max-backoff: 1s
      multiplier: 2
      jitter: full
    budget:
      percent: 10%
      min-per-second: 10
      window: 10s
  - name: outbox-publish
    attempt-timeout: 1s
    bulkhead:
      max-concurrent: 25
      max-wait: 0ms
    breaker:
      window: count 100
      minimum-calls: 100
      failure-rate: 50%
      slow-call-rate: 100%
      slow-call-duration: 60s
      open-wait: 60s
      half-open-calls: 10
  - name: registry
    attempt-timeout: 1s
    bulkhead:
      max-concurrent: 25
      max-wait: 0ms
    breaker:
      window: count 100
      minimum-calls: 100
      failure-rate: 50%
      slow-call-rate: 100%
      slow-call-duration: 60s
      open-wait: 60s
      half-open-calls: 10
```

### Lexical rules and entry forms

The same as the service descriptor's, read by the same lexer (`arch/crates/decl-lex`): wiki [ARCH-Service-Descriptor-Format](ARCH-Service-Descriptor-Format), sections "Lexical rules" and "Entry forms". In short: UTF-8 without a byte-order mark, at most 64 KiB, LF or CRLF line endings, `#` comments, two-space indentation, tabs rejected outside quoted text, `key: value` fields, `key:` blocks and `- ` list items.

### Value types

| Type | Form | Example |
| -- | -- | -- |
| policy name | `[a-z][a-z0-9]*(-[a-z0-9]+)*`, 1 to 64 characters | `outbox-publish` |
| duration | a decimal integer from 0 to 3,600,000 with no leading zero (except `0` itself), then `ms` or `s`; at most one hour | `0ms`, `100ms`, `60s` |
| count | a decimal integer with no leading zero, in the range the key gives | `25` |
| percent | an integer from the key's range, then `%` | `50%` |
| multiplier | a decimal from 1 to 10 with at most two digits after the point and no leading zero: `2`, `1.5`, `2.25` | `2` |
| window | `count N`, N from 1 to 10,000 (the last N recorded outcomes); or `time N`, N a duration in whole seconds from `1s` to `3600s` | `count 100`, `time 60s` |

A duration is held as whole milliseconds and a multiplier as whole hundredths (`2` is 200, `1.5` is 150), so both implementations compute in integers.

### Schema

Every file starts with `format: 1` as its first entry. Any other number is an error: "format N is not supported by this reader".

| Key | Required | Type |
| -- | -- | -- |
| `format` | yes, first | `1` |
| `policies` | yes | a list of 1 to 256 policies, below |

**`policies` items.** A mapping that starts with `- name: <policy name>`. Then, in any order, each at most once:

| Key | Required | Type |
| -- | -- | -- |
| `name` | yes, first | policy name, unique in the file |
| `attempt-timeout` | no | duration from 1 ms: the longest one attempt may take ([Attempt timeout](#attempt-timeout)). Without it an attempt is bounded only by the call's deadline |
| `bulkhead` | no | block, below |
| `breaker` | no | block, below |
| `retry` | no | block, below. Needs `budget` |
| `budget` | no | block, below. Needs `retry` |

A policy must have at least one of the five. A block left out turns its stage off (decision 21); `outbox-publish` has no `retry` and no `budget` because the outbox already redelivers (decision 14).

**`bulkhead` block** (Resilience4j's SemaphoreBulkhead, decision 10):

| Key | Required | Type |
| -- | -- | -- |
| `max-concurrent` | yes | count from 1 to 10,000: attempts in flight at once |
| `max-wait` | yes | duration: how long an attempt may wait for a permit; `0ms` fails at once |

**`breaker` block** (Resilience4j's CircuitBreaker, decision 6):

| Key | Required | Type |
| -- | -- | -- |
| `window` | yes | window |
| `minimum-calls` | yes | count from 1 to 10,000; for a `count N` window, at most N |
| `failure-rate` | yes | percent from 1 to 100 |
| `slow-call-rate` | yes | percent from 1 to 100 |
| `slow-call-duration` | yes | duration from 1 ms |
| `open-wait` | yes | duration from 1 ms |
| `half-open-calls` | yes | count from 1 to 1,000 |

**`retry` block** (decision 8):

| Key | Required | Type |
| -- | -- | -- |
| `max-attempts` | yes | count from 2 to 10: attempts in all, the first included |
| `initial-backoff` | yes | duration: the backoff before the second attempt |
| `max-backoff` | yes | duration, at least `initial-backoff` |
| `multiplier` | yes | multiplier |
| `jitter` | yes | `full`, the only value in format 1 |

**`budget` block** (Finagle's RetryBudget, decisions 7 and 27):

| Key | Required | Type |
| -- | -- | -- |
| `percent` | yes | percent from 0 to 100 |
| `min-per-second` | yes | count from 0 to 1,000 |
| `window` | yes | duration in whole seconds from `1s` to `60s` (Finagle's `ttl` range) |

Keys are a closed set at each place. A missing required key, an unknown or repeated key, a value out of range, a duplicate name, `retry` without `budget` or `budget` without `retry`, and a policy with no stage are errors.

### The values of `standard`, `outbox-publish` and `registry`

`standard` uses the published defaults of each model it follows (decision 22), with the budget's percentage at our 10% (decision 7). `outbox-publish` is `standard` without `retry` and `budget` (decision 23). `registry`, added in ARCH 11 (JAM-678, decision 38), is also `standard` without `retry` and `budget`: a registry client's retry is failing over to the next registry node ([ARCH Registry Format, calls and rule 10](ARCH-Registry-Format#calls-and-rule-10)).

| Value | Default | Source |
| -- | -- | -- |
| breaker `window` | `count 100` | Resilience4j CircuitBreaker: `slidingWindowType` `COUNT_BASED`, `slidingWindowSize` 100 ([CircuitBreaker docs](https://resilience4j.readme.io/docs/circuitbreaker), configuration table) |
| breaker `minimum-calls` | 100 | ibid., `minimumNumberOfCalls` 100 |
| breaker `failure-rate` | 50% | ibid., `failureRateThreshold` 50 |
| breaker `slow-call-rate` | 100% | ibid., `slowCallRateThreshold` 100 |
| breaker `slow-call-duration` | 60s | ibid., `slowCallDurationThreshold` 60000 ms |
| breaker `open-wait` | 60s | ibid., `waitDurationInOpenState` 60000 ms |
| breaker `half-open-calls` | 10 | ibid., `permittedNumberOfCallsInHalfOpenState` 10 |
| bulkhead `max-concurrent` | 25 | Resilience4j `BulkheadConfig.DEFAULT_MAX_CONCURRENT_CALLS = 25` ([BulkheadConfig.java](https://github.com/resilience4j/resilience4j/blob/master/resilience4j-bulkhead/src/main/java/io/github/resilience4j/bulkhead/BulkheadConfig.java); also the [Bulkhead docs](https://resilience4j.readme.io/docs/bulkhead)) |
| bulkhead `max-wait` | 0ms | ibid., `DEFAULT_MAX_WAIT_DURATION = Duration.ofSeconds(0)` |
| `attempt-timeout` | 1s | Resilience4j TimeLimiter: `timeoutDuration = Duration.ofSeconds(1)` ([TimeLimiterConfig.java](https://github.com/resilience4j/resilience4j/blob/master/resilience4j-timelimiter/src/main/java/io/github/resilience4j/timelimiter/TimeLimiterConfig.java)) |
| budget `percent` | 10% | Decision 7. Finagle's own default is 20% (`RetryBudget.apply()` passes `0.2`: [RetryBudget.scala](https://github.com/twitter/finagle/blob/develop/finagle-core/src/main/scala/com/twitter/finagle/service/RetryBudget.scala)) |
| budget `min-per-second` | 10 | ibid., `DefaultMinRetriesPerSec = 10` |
| budget `window` | 10s | ibid., `DefaultTtl = 10.seconds` |
| retry `max-attempts`, `initial-backoff`, `max-backoff`, `multiplier` | 3, 100ms, 1s, 2 | Decision 22 (approved by the user); these four values have no single published default that we follow |
| retry `jitter` | `full` | AWS's "full jitter": `random.uniform(0, min(cap, base * 2**n))` ([aws-arch-backoff-simulator, `ExpoBackoffFullJitter`](https://github.com/aws-samples/aws-arch-backoff-simulator/blob/master/src/backoff_simulator.py)), the same jitter MSG 5 uses |

With these defaults the slow-call rule never opens the breaker on its own: a slow-call rate of 100% needs every recorded call to be slow, and the 1 s attempt timeout ends an attempt long before 60 s. This follows Resilience4j's defaults as published; a policy that wants slow calls to count lowers both values.

## Pipeline semantics

### Stage order

The stages run in Resilience4j's documented order, `Retry ( CircuitBreaker ( RateLimiter ( TimeLimiter ( Bulkhead ( Function ) ) ) ) )` ([Getting started with Spring Boot 2, "Aspect order"](https://resilience4j.readme.io/docs/getting-started-3)), without a rate limiter, after a deadline check (decision 25):

1. **Deadline.** A call whose deadline has passed is rejected (`deadline`) before any stage.
2. **Retry**, with its budget: runs each attempt through the stages below, and decides whether a failed attempt is tried again.
3. **Circuit breaker**: admits or rejects each attempt (`breaker-open`), and records its outcome.
4. **Attempt timeout**: ends an attempt that takes longer than `attempt-timeout`.
5. **Bulkhead**: holds one permit for the length of each attempt, or rejects it (`bulkhead-full`).
6. The attempt itself: the RPC call, or the publish.

Each attempt passes the breaker again, so an open breaker stops retries at once.

### Local rejections

A call or attempt rejected by a stage fails at once with a local status and is never sent:

| Reason (`resilience.rejected` tag) | Status | When |
| -- | -- | -- |
| `deadline` | `DEADLINE_EXCEEDED` (4) | The call's deadline has passed when an attempt would start |
| `breaker-open` | `UNAVAILABLE` (14) | The breaker is open, or half-open with all its probes in flight |
| `bulkhead-full` | `RESOURCE_EXHAUSTED` (8) | No permit was free within `max-wait` |
| `budget-exhausted` | the failed attempt's own status | A retry was due but the budget had no room |

`breaker-open` is `UNAVAILABLE`, as gRPC's [status code guide](https://github.com/grpc/grpc/blob/master/doc/statuscodes.md) describes it ("The service is currently unavailable … a transient condition"). A local rejection is never retried by this pipeline and is never recorded by the breaker (decision 26).

### Deadline

The pipeline does not choose deadlines. A call's deadline is the one it carries (`CallContext` in Rust, the caller's context in C#), which the caller set from its consume's `deadline` in its `service.cxd` (rule 10) or inherited from the call it is serving (wiki [ARCH-RPC-Format](ARCH-RPC-Format), "Deadlines and cancellation"). Every wait in the pipeline (a bulkhead wait, a backoff) ends at the deadline: a retry whose backoff would end after the deadline is not attempted, and the call ends with the last attempt's status.

### Bulkhead

A semaphore of `max-concurrent` permits per dependency. An attempt takes a permit when it starts and returns it when it ends, however it ends. With no permit free, it waits up to `max-wait` (and never past the deadline) in first-come, first-served order; if none comes free in that time it is rejected (`bulkhead-full`). With `max-wait: 0ms` it is rejected at once.

### Circuit breaker

The breaker follows Resilience4j's state machine ([CircuitBreaker docs](https://resilience4j.readme.io/docs/circuitbreaker)):

- **What is recorded** (decision 26). An attempt that ends with `UNAVAILABLE`, `DEADLINE_EXCEEDED` (from the attempt timeout or the server), `INTERNAL`, `UNKNOWN`, or a `RESOURCE_EXHAUSTED` the server sent, is a **failure**. An attempt that ends with `OK` (a contract error is `OK`) or any other status (the caller's own mistake, such as `INVALID_ARGUMENT` or `UNIMPLEMENTED`) is a **success**. An attempt is **slow** if it took longer than `slow-call-duration`; a slow attempt is also a success or a failure. Not recorded: the caller cancelling, the call's deadline passing, and local rejections.
- **The window.** `count N` holds the last N recorded outcomes. `time N` holds the outcomes of the last N seconds in N one-second buckets: an outcome recorded at time t (milliseconds since the pipeline started) goes in bucket `floor(t / 1000)`, and the window holds buckets `b − N + 1` to `b`, where b is the current bucket.
- **Closed.** Each recorded outcome is added to the window. Then, if the window holds at least `minimum-calls` outcomes, the failure rate is `failures × 100 / outcomes` and the slow-call rate is `slow × 100 / outcomes`, both compared exactly (in integers, `failures × 100 ≥ failure-rate × outcomes`). If either is at or above its threshold, the breaker opens. With fewer than `minimum-calls` outcomes it never opens.
- **Open.** Every attempt is rejected (`breaker-open`) until `open-wait` has passed since it opened. The first attempt to start at or after that time moves it to half-open (Resilience4j's default, `automaticTransitionFromOpenToHalfOpenEnabled` false), so no timer runs while it is open.
- **Half-open.** Up to `half-open-calls` attempts are admitted, counted as they start; any attempt beyond them is rejected (`breaker-open`). An admitted attempt whose outcome is not recorded (the caller cancelled it) gives back its place. When all `half-open-calls` outcomes are recorded, their failure and slow-call rates are compared with the thresholds as above, without `minimum-calls`: at or above either, it opens again; below both, it closes.
- **Every transition** empties the window and counts one `resilience.breaker.transitions` with tag `to`.

### Attempt timeout

An attempt that has not ended `attempt-timeout` after it started is cancelled (RST_STREAM `CANCEL`, wiki ARCH-RPC-Format) and ends with `DEADLINE_EXCEEDED`, a recorded failure. If the call's deadline comes first, the call ends with `DEADLINE_EXCEEDED` and nothing is recorded. For a streaming call the timeout covers the attempt until its first received message; after that only the deadline applies.

### Retry

An attempt that failed is tried again only if all of these hold (decision 8):

1. Its status is `UNAVAILABLE`, and it carried no pushback that forbids retries (below). No other status is retried; `RESOURCE_EXHAUSTED` never is.
2. The call can be replayed. Every unary call can: a query, and a `@command`, which always carries its `IdempotencyKey` as `idempotency-key` (wiki [ARCH-Contract-IDL-Format](ARCH-Contract-IDL-Format), `@command`; CLAUDE.md rule 4). A streaming call can only until it has received its first message. The pipeline keeps the messages it sent, up to the rpc/1 message size limit in all, and sends them again on the next attempt; a call that sent more is not retried.
3. Fewer than `max-attempts` attempts have been made.
4. The wait before the next attempt (below) ends before the call's deadline; otherwise the call ends with this attempt's status.
5. The budget has room ([Retry budget](#retry-budget)); otherwise the call ends with this attempt's status and counts `resilience.rejected` with `reason` `budget-exhausted`. The budget is asked last, so a retry that is not made for another reason takes nothing from it.

The wait is the backoff with jitter ([Backoff and jitter](#backoff-and-jitter)), unless the server sent a pushback:

- **Pushback** (rpc/1 revision 1.2, wiki ARCH-RPC-Format, "Retry pushback"). A trailer `grpc-retry-pushback-ms` that holds a non-negative decimal integer sets the wait to exactly that many milliseconds, and the backoff of a later retry of the same call starts again from `initial-backoff` ("For subsequent retries, the delay period will be reset to the `initialBackoff` setting"). A negative or unparseable value means the server asks the client not to retry, so the call ends with this attempt's status. This is gRPC's rule in [A6: gRPC Retry Design](https://github.com/grpc/proposal/blob/master/A6-client-retries.md), "Pushback".

Each attempt after the first counts one `resilience.retried`.

### Retry budget

One budget per dependency, in integer arithmetic (decisions 7 and 27), after Finagle's RetryBudget, which allows "about 20% of the total requests to be immediately (no backoff) retried on top of 10 retries per second" by default ([Finagle Clients guide, "Retries"](https://twitter.github.io/finagle/guide/Clients.html#retries)):

- the budget keeps two counts per one-second bucket: **first attempts** and **retries**. Bucket `floor(t / 1000)` gets each count at the time t it happens. The window is the last `window` seconds of buckets, the current one included;
- each call's first attempt adds one first attempt when it starts, before the breaker and the bulkhead;
- a retry is allowed only while `retries < floor(first attempts × percent / 100) + min-per-second × window seconds`, summed over the window; an allowed retry adds one retry when it is allowed, before its wait.

With `standard` (10%, 10 per second, 10 s), a dependency that gets 1,000 calls in 10 s and fails all of them allows at most `floor(1000 × 10 / 100) + 10 × 10 = 200` retries in that window.

### Backoff and jitter

- **Backoff.** The k-th backoff of a call (k = 0 for its first retry, and back to 0 after a pushback) is `min(max-backoff, floor(initial-backoff × m^k / 100^k))`, where m is the multiplier in hundredths. It is computed exactly in integers, and once a value reaches `max-backoff` every later one is `max-backoff`.
- **Full jitter.** The wait is a uniformly random whole number of milliseconds from 0 to the backoff, both ends included: `in_range(0, backoff)`.
- **The generator.** Xoshiro256** seeded through SplitMix64, as `crossdb-prims` implements it (`crossdb/crates/crossdb-prims/src/rng.rs`, `Xoshiro256StarStar::seed_from_u64`), and `in_range(low, high)` is `low + below(high − low + 1)` with Lemire's multiply-and-reject `below` ("Fast Random Integer Generation in an Interval", ACM TOMACS 29(1), 2019), exactly as `rng.rs` does it. The C# twin implements the same three functions bit for bit (decision 2). Each pipeline has its own generator. A process seeds it once from `crossdb_sys::random_bytes` in Rust and `System.Security.Cryptography.RandomNumberGenerator` in C#; tests and demos seed it from the simulation seed. One draw is taken for each backoff used, in the order the retries are scheduled; a wait set by a pushback takes none.

MSG 5 uses the same full jitter through the same generator, with its own stored policy values; its backoff keeps its MSG 5 definition.

### Telemetry

Four counters, the same names in Rust (the `arch-chassis` telemetry registration point) and C# (`System.Diagnostics.Metrics`, meter `Crossdock.Resilience`), each with tag `dependency`, the dependency's service name (decisions 11 and 20):

| Counter | Extra tag | Counts |
| -- | -- | -- |
| `resilience.calls` | – | calls that entered the pipeline |
| `resilience.rejected` | `reason`: `breaker-open`, `bulkhead-full`, `budget-exhausted`, `deadline` | local rejections and denied retries |
| `resilience.retried` | – | attempts after the first |
| `resilience.breaker.transitions` | `to`: `open`, `half-open`, `closed` | breaker transitions |

## Generated code

`arch-policygen generate --root ..` (decisions 13 and 18) reads `contracts/policies.cxr` through `arch-policy` and writes:

- `src/Crossdock.Resilience/Policies.g.cs`: `public static partial class Policies`, one `public static ResiliencePolicy <Name> { get; }` per policy, named in PascalCase from its name (`outbox-publish` is `OutboxPublish`), and `public static ResiliencePolicy? Find(string name)`;
- `arch/crates/arch-resilience/src/policies.rs`: one `pub const <NAME>: Policy` per policy, named in upper case with `-` as `_`, and `pub fn by_name(name: &str) -> Option<&'static Policy>`;
- `tests/Crossdock.Resilience.Tests/VectorPolicies.g.cs`: the same C# for the vectors' own catalog (`arch/crates/arch-resilience/golden/resilience-vectors/v1/policies.cxr`), as `public static partial class VectorPolicies` in namespace `Crossdock.Resilience.Tests`, so the C# tests replay the vectors with policies generated the same way.

All three files start with a header naming the format and the source, and each is the same for the same catalog, byte for byte. Nothing reads the catalog at runtime. `arch-policygen check --root ..` fails if any of them differs from what `generate` would write; CI runs it.

`arch-fitness check` also fails a `service.cxd` whose sync consume names a `policy` that is not in the catalog (decision 5). ARCH 33 later overrides policy values at runtime.

## Shared vectors, format 1

The vectors drive the pipeline's decisions with no I/O: a simulated clock, calls that start, and attempts that end with a given status. Both the Rust tests (`arch/crates/arch-resilience/tests/vectors.rs`) and the C# tests (`tests/Crossdock.Resilience.Tests`) replay every file in `arch/crates/arch-resilience/golden/resilience-vectors/v1/` and must produce every expected line, in order.

The policies the vectors name are in `policies.cxr` in the same folder, a frozen catalog of format 1; vectors never use `contracts/policies.cxr`, which changes.

### Example

```
# Policy tiny: minimum-calls 2, failure-rate 50%. Two failed attempts open the breaker; b then fails fast.
resilience-vectors: 1
policy: tiny
seed: 7

0 start a
  attempt a 1
5 end a 1 UNAVAILABLE
  wait a 14
40 tick
  attempt a 2
42 end a 2 UNAVAILABLE
  breaker open
  done a UNAVAILABLE
43 start b
  reject b breaker-open
```

### Grammar

UTF-8, LF line endings, at most 64 KiB. Blank lines and lines starting with `#` are ignored. The header is three lines, in order: `resilience-vectors: 1`, `policy: <policy name in the folder's policies.cxr>` and `seed: <u64 decimal>`. Then each **step** is a line with no indentation, and the lines indented by two spaces after it are what the pipeline must emit for it, in order.

A step is `<t> <event>`, where t is milliseconds on the simulated clock (a decimal integer, never less than the previous step's). Before handling an event at time t, the pipeline first handles everything that falls due at or before t, in time order, ties in the order they were scheduled: backoff waits that end, bulkhead waits that expire, attempt timeouts and deadlines. Events:

| Event | Meaning |
| -- | -- |
| `start <call> [deadline <t>] [stream]` | A call starts. Call ids are `[a-z][a-z0-9]*`, unique in the file. `deadline` is an absolute time; without it the call has none. `stream` marks a streaming call |
| `end <call> <n> <status> [pushback <value>]` | Attempt n ends with this status (a gRPC name such as `OK` or `UNAVAILABLE`), after the time since it started. `pushback` gives the trailer's text as received |
| `message <call> <n>` | Attempt n of a streaming call received its first message |
| `cancel <call>` | The caller cancels the call |
| `tick` | Nothing happens, apart from what falls due |

**The order of emitted lines.** Each due item, and then the step's own event, is handled in full, one after another. Handling one gives its own lines first: an attempt's `timeout`, then the breaker line its outcome causes, then the call's `wait`, `done` or `reject`. Then, if it gave back a bulkhead permit, the `attempt` line of the queued attempt that takes it. A call's first attempt is decided when it starts: its `reject`, `queued` or `attempt` line. A retry's attempt is decided when its wait ends. An attempt the caller's deadline ends gives `done <call> DEADLINE_EXCEEDED`; a call whose deadline has passed when it starts gives `reject <call> deadline`.

Emitted lines:

| Line | Meaning |
| -- | -- |
| `attempt <call> <n>` | Attempt n is sent (it passed the breaker and took a permit) |
| `queued <call> <n>` | Attempt n waits for a bulkhead permit |
| `timeout <call> <n>` | Attempt n's timeout fired; it ends with `DEADLINE_EXCEEDED` |
| `wait <call> <ms>` | A retry is scheduled after this many milliseconds |
| `reject <call> <reason>` | The call fails locally (a reason from [Local rejections](#local-rejections)) |
| `done <call> <status> [budget-exhausted]` | The call ends with this status; `budget-exhausted` when a retry was denied by the budget |
| `breaker <state>` | The breaker moved to `open`, `half-open` or `closed` |

A file that breaks the grammar is an error in both test suites, with its line number; such a file is never committed to `v1/`.

## Golden files

- `arch/crates/arch-policy/golden/resilience-policy/v1/`: `<name>.cxr` catalogs, each with `<name>.expected` (the parsed policies in a fixed text form) or, for names starting with `bad-`, `<name>.error` (the error code, then `line:column`).
- `arch/crates/arch-resilience/golden/resilience-vectors/v1/`: `policies.cxr` and the `*.vectors` files.

Both folders are append-only and registered in `arch/formats.txt`, so `crossdb-policy formats --root arch` freezes them. Git treats them as binary (`.gitattributes`), so line endings are never converted.

## Fuzzing

Pending: JAM-1090 (Machinery, deferred until the MVP ships by rule 22) adds the fuzz targets for the catalog reader and the vector reader, and the rule 19 review of the pipeline's clock and duration code. `arch/formats.txt` records both formats as `pending:JAM-1090`, which the release gate refuses.

## Versioning

These are format 1 of `resilience-policy` and of `resilience-vectors`. A later format must read every golden file of `v1` the same way. Adding a key, a stage or a jitter kind to the catalog is a new format version, written on this page first.
