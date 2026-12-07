# Architecture

_Last updated: 2026-12-06, after JAM-157 (MSG 2)._

## Shape: a modular monolith

Crossdock is one deployable app made of separate modules. Each business area is its own class library. The modules are combined in one ASP.NET Core host.

```
Crossdock.App  (ASP.NET Core host)
 ├── Crossdock.Orders      ─┐
 ├── Crossdock.Warehouse    │
 ├── Crossdock.Billing      ├──► Crossdock.Contracts
 ├── Crossdock.Partners     │
 ├── Crossdock.Simulation   ├──► Crossdock.Infrastructure
 ├── Crossdock.Pim          │
 └── Crossdock.Messaging   ─┘
```

| Project | Path | Role |
| -- | -- | -- |
| `Crossdock.App` | `src/Crossdock.App` | Host. Wires the modules together, turns every error into Problem Details and serves the OpenAPI document. |
| `Crossdock.Contracts` | `src/Crossdock.Contracts` | Shared commands, events, DTOs and the `Result<T, TError>` type |
| `Crossdock.Infrastructure` | `src/Crossdock.Infrastructure` | Cross-cutting technical code: change log, UUIDv7 keys, normalization annotations. No business logic. |
| `Crossdock.Pim` | `src/Modules/Crossdock.Pim` | Product information management: items, units of measure, pack levels, GTINs, conversions |
| `Crossdock.Messaging` | `src/Modules/Crossdock.Messaging` | Message broker. So far: the segmented log storage engine (files on disk), topics split into hash-range partitions with live split and merge, a lineage-aware reader, a partition auto-scaler, a hosted log cleaner, and the topic and partition metadata tables. See [Messaging Storage Format](Messaging-Storage-Format). |
| `Crossdock.Orders` | `src/Modules/Crossdock.Orders` | Orders module (empty) |
| `Crossdock.Warehouse` | `src/Modules/Crossdock.Warehouse` | Warehouse module (empty) |
| `Crossdock.Billing` | `src/Modules/Crossdock.Billing` | Billing module (empty) |
| `Crossdock.Partners` | `src/Modules/Crossdock.Partners` | Trading partners module (empty) |
| `Crossdock.Simulation` | `src/Modules/Crossdock.Simulation` | Simulation module (empty) |
| `Crossdock.Tests` | `tests/Crossdock.Tests` | Tests for the app and the global rules (module boundaries, normalization, query paths, no database code, change log) |
| `Crossdock.Pim.Tests` | `tests/Crossdock.Pim.Tests` | PIM unit and integration tests, including the API query-plan test |
| `Crossdock.Messaging.Tests` | `tests/Crossdock.Messaging.Tests` | Storage engine tests (CRC32C vectors, batch format, append and read, index use, recovery, the 1,000,000-record kill test, retention, compaction, including multi-pass compaction with a bounded key map) the topic metadata tests, and the topic tests (per-key order over 100,000 messages, live split 8 to 16 and merge back to 8 under traffic, seal races, reader lineage order, every command error, bounds, the auto-scaler on a fake clock, the hosted cleaner, orphan partition directories after a crash) |
| `Crossdock.Pim.Benchmarks` | `benchmarks/Crossdock.Pim.Benchmarks` | BenchmarkDotNet: the PIM queries against 1,000,000 items. Run by hand, not in CI. |
| `Crossdock.Messaging.Benchmarks` | `benchmarks/Crossdock.Messaging.Benchmarks` | BenchmarkDotNet: append, read and publish throughput, plus append latency and split latency harnesses. Run by hand, not in CI. |
| `Crossdock.PostMerge` | `tools/Crossdock.PostMerge` | Delivery tooling, not part of the app. See below. |
| `Crossdock.PostMerge.Tests` | `tests/Crossdock.PostMerge.Tests` | xUnit tests for the tooling |
| `Crossdock.TermRecord` | `tools/Crossdock.TermRecord` | Terminal recorder for visual demos: runs commands in a pseudo-terminal (ConPTY on Windows, a pty on Linux, pipes elsewhere) and writes an animated SVG and a last-frame PNG (drawn with an embedded public-domain bitmap font); also draws benchmark reports. Not part of the app. |
| `Crossdock.TermRecord.Tests` | `tests/Crossdock.TermRecord.Tests` | Escape-sequence parsing, the screen model, timing, SVG and PNG output, the BDF font reader, pseudo-terminal capture (on the OS the tests run on) and benchmark report rendering |
| `Crossdock.Messaging.Demo` | `demos/Crossdock.Messaging.Demo` | Narrated demo of the storage engine (crash recovery, compaction) and of topics and partitions (hash-range map, live split, merge, per-key order, the auto-scaler on a simulated clock). Not part of the app. |
| `Crossdock.Messaging.Demo.Tests` | `tests/Crossdock.Messaging.Demo.Tests` | Runs every demo scenario and checks what it shows |

## How a module plugs in

A module exposes two extension methods and nothing else. For PIM, `Program.cs` calls:

- `builder.Services.AddPimModule(builder.Configuration)`: registers the PIM `DbContext`, the change-log interceptor, `IItemCatalog` and a hosted service that applies the migrations at startup.
- `app.MapPimEndpoints()`: maps the HTTP API under `/api/pim/v1`.

The Messaging module has one entry point, `builder.Services.AddMessagingModule(builder.Configuration)`. It registers the messaging `DbContext`, the internal topic registry and topic commands, the broker, the log data directory (`Messaging:DataDirectory`, default `data/messaging` under the content root), the compaction memory budget (`Messaging:Cleaner:OffsetMapBytes`, default 128 MiB), a `TimeProvider` (the system clock unless one is already registered) and three hosted services, started in this order: the migrator (applies the migrations and creates the data directory), the log cleaner and the partition auto-scaler. It has no HTTP endpoints yet and nothing in `Crossdock.Contracts`: topics are created and changed through internal commands only.

Other modules use PIM through `IItemCatalog` in `Crossdock.Contracts`, never through its database. Expected failures come back as `Result<T, TError>` with a typed error, not as exceptions.

## Data

Each module owns its own SQLite tables, prefixed with its name (`pim_`, `messaging_`), its own `DbContext` and its own migrations history table (`pim___EFMigrationsHistory`, `messaging___EFMigrationsHistory`). The connection string is `ConnectionStrings:Crossdock`; a relative file path is resolved against the app's content root. On startup a hosted service applies pending migrations before the server accepts requests.

Every table is described, with its keys and functional dependencies, on the [Data Model](Data-Model) page.

### Change tracking

`ChangeLogInterceptor` (an EF Core `SaveChanges` interceptor in `Crossdock.Infrastructure`) turns every insert, update and delete into rows in the module's change-log tables. It adds them to the same `SaveChanges`, so they commit or roll back with the data. Each change set records the actor and a correlation ID from the scoped `IActorContext`. Saving without an actor is a programming error and throws. Every module `DbContext` derives from `ChangeLoggedDbContext`, which maps the change-log tables and refuses to save if the interceptor is missing.

Seed data inserted by a migration is not in the change log: the committed migration is its record. Change tracking covers every change the running app makes, from startup on.

### Messaging storage engine

The broker's messages are not in SQLite. Each partition is a log of segment files on disk (`PartitionLog`, internal to `Crossdock.Messaging`):

- **Segments.** Record batches in Kafka's RecordBatch v2 format, each with a CRC32C. The last segment is active and receives appends; the others are closed and read-only. Each segment has a sparse offset index and a time index.
- **Memory-mapped I/O.** A new segment is preallocated at `segment.bytes` and mapped once. The single writer encodes each batch straight into the map, then publishes the new log end with a volatile write. Readers never read past it, so they need no lock. A roll flushes, unmaps, truncates the file to its data and maps it again read-only.
- **Recovery.** A clean close leaves a marker. Without it, the active segment is validated batch by batch from the start; the first bad or all-zero batch ends the log, and the rest is zeroed. Damaged or missing index files are rebuilt.
- **Cleanup.** Retention deletes whole closed segments by age or total size. Compaction (a background cleaner) rewrites closed segments to keep the latest record per key, keeps tombstones for `delete.retention.ms`, and swaps the new segments in atomically. Offsets never change. Its memory is bounded: one fixed-size key map per broker (SHA-256 key hashes and offsets, `Messaging:Cleaner:OffsetMapBytes`, default 128 MiB), and a log with more keys than fit is compacted in several passes.

The topic metadata lives in the `messaging_` tables (see [Data Model](Data-Model)). The byte layouts, recovery steps and policies are on the [Messaging Storage Format](Messaging-Storage-Format) page.

### Messaging topics and partitions

A topic is a set of partitions, each one a `PartitionLog` in its own directory (`data/messaging/<topic>/<partition-id>/`). All of it is internal to `Crossdock.Messaging`.

- **Hash ranges.** Each partition owns a contiguous, inclusive range `[HashStart, HashEnd]` of the unsigned 64-bit hash space. A keyed record goes to the partition whose range holds `xxHash64(key)` (seed 0, `System.IO.Hashing`), so a key always lands in one partition and its records stay in order. The active partitions of a topic always tile the whole space exactly: no gap, no overlap (checked when a range map is built, and by the tests). A topic is created with N partitions over equal ranges (default 1). Partition ids are UUIDv7 and never reused.
- **Keyless records** use the sticky partitioner (Kafka KIP-480): records go to one active partition until about 16 KiB have been sent there, then to another one picked at random (never the one just filled), so the spread evens out over time.
- **Producers.** `MessageBroker.PublishAsync` routes each record by the current range map, appends each partition's records as one batch and returns every record's partition and offset. A batch that meets a sealed partition is refused by the log (`Sealed`), and the producer waits for the new map and routes those records again, so a race with a split never writes to a sealed partition and never loses or duplicates a record.
- **Split and merge (seal and lineage).** `SplitPartition` turns one active partition into 2 to 4 children (at given split points, or equal widths); `MergePartitions` turns 2 adjacent active partitions into 1 child. The parent is sealed at an exact end offset and takes no more appends; the children start empty and record their parents in the lineage table. The order is: seal the parents in memory, open the children's logs, commit the seal, partition and lineage rows in one `SaveChanges`, then publish the new range map. If the commit fails, the parents are unsealed and the children's directories deleted. If the process dies between opening the children's logs and the commit, their directories are left with no row pointing to them; the broker deletes such orphan partition directories (and logs a warning) the next time it opens the topic. A sealed partition stays readable until retention has deleted all its data; the hosted cleaner then closes its log and deletes its directory (its rows stay, for the lineage).
- **Reader.** `TopicReader` reads one hash range across a topic and follows the lineage: it reads a partition only once every parent that overlaps its range is finished (read up to its seal end offset), so after a split it finishes the parent before any child, and after a merge both parents (those in its range) before the child. Offsets are per partition. A `TopicReader` keeps its positions in memory; consumer groups (below) store theirs.
- **Commands.** `TopicCommands` handles `CreateTopic`, `ChangeTopic` (config, bounds, auto-scaling on or off; config changes apply to the open logs at once), `DeleteTopic`, `SplitPartition` and `MergePartitions`. Each returns `Result<T, TopicError>`; the error codes are `InvalidName`, `InvalidConfig`, `InvalidBounds`, `InvalidAutoscale`, `TopicExists`, `TopicNotFound`, `PartitionNotFound`, `PartitionNotActive`, `NotAdjacent`, `OutOfBounds` and `InvalidSplitPoint`. Every change is written through EF, so the change log records it.
- **Bounds.** Each topic has a minimum and maximum active partition count (default 1 and 1,024). A split or merge that would leave the topic outside them is refused with `OutOfBounds`; the auto-scaler never asks for one.

### Partition auto-scaler

Off by default, turned on per topic (`ChangeTopic` with an autoscale setting; every setting is a column of `messaging_topic_autoscale`). A hosted service evaluates every open topic once a second on the injected `TimeProvider` (tests use `FakeTimeProvider`).

- **Signals.** Each partition keeps per-second write counters for 15 minutes and a bounded reservoir sample of key hashes and sizes. Signals implement `IAutoscaleSignal` and return a load ratio (1 = at the limit); built in: write bytes/s and messages/s, as moving averages over a 60-second window, and consumer-lag growth (see consumer groups below).
- **Split.** A partition whose load stays at or above the limit (1 MiB/s, 1,000 messages/s, or consumer lag growing 100 messages/s) for 60 seconds is split at the load-weighted median of its sampled key hashes, not the middle of its range. At 4x the limit or more it is split up to 4 ways at weighted quantiles. The split is declined if one key is 25% or more of the samples (hot-key guard: a metric and a log entry instead), or if a side would get less than 30% of the sampled load (an N-way split falls back to fewer ways first).
- **Merge.** Two adjacent active partitions whose combined load stays under 25% of the limit for 10 minutes are merged.
- **Cooldown.** A partition made by a split or merge is not split or merged again for 5 minutes.
- **Decision log.** Every decision (split, merge or declined, with the reason and its numbers) is logged through `ILogger`, kept in memory (the last 1,000) and counted by the `Crossdock.Messaging` meter (`crossdock.messaging.autoscale.decisions`, `crossdock.messaging.autoscale.hot_keys`). A declined split is logged once until something changes.
- **Pre-split hook.** `IPartitionPreSplitter` lets later code (predictive pre-splitting, planned) ask for a split ahead of time and read each partition's load history.

### Messaging exchanges (routing)

On top of topics sit RabbitMQ-style exchanges, queues and bindings (`Crossdock.Messaging.Exchanges`, internal to the module). A producer publishes to an exchange with a routing key; the exchange's bindings decide which queues get the message.

- **Exchange types.** `direct` (the routing key equals the binding key), `topic` (dot-separated words; `*` is exactly one word, `#` is zero or more; matched through a trie of the binding patterns), `headers` (the message's headers against the binding's arguments, mode `all`, `any`, `all-with-x` or `any-with-x`; the plain modes ignore `x-` arguments; values compared as UTF-8 text), `fanout` (every bound queue) and `consistent-hash` (a ring of xxHash64 points, one point per unit of a binding's weight, 1 to 1,000; the routing key's hash picks the next point, so a key always goes to the same queue and adding a queue moves only about its share of keys).
- **Queues.** A queue is a topic named `__queue.<queue>`, so it has partitions, hash ranges, split and merge like any topic. Inside a queue, messages are partitioned by the record key; keyless messages use the sticky partitioner. Reading a queue never removes anything: a new reader replays it from the first retained offset.
- **Store once.** Each exchange has its own log, an internal topic named `__exchange.<exchange>` routed by the hash of the routing key. A publish appends one batch to the exchange log: the message, then a routing-key record and a manifest record (the destination queue ids), flagged in their record attributes. That append is the commit point. Each queue then gets a 25-byte pointer record (exchange log partition and offset) in a pointer batch (attribute bit 15). The `QueueReader` resolves each pointer to the original message, so a consumer never sees a pointer, and readers of an exchange log skip the reserved records. A message fanned out to 20 queues is stored once.
- **All-or-nothing delivery.** Deliveries are serialized per exchange log partition, so only the last delivery can be incomplete after a crash. Each exchange log partition keeps a `delivered-offset-checkpoint` file (offset and CRC32C). On startup the broker reads the last delivery batch, finds the queues whose pointer is missing and writes them (roll forward). A crash test kills the publishing process at random points and checks that every queue holds every message exactly once, in order.
- **Retention hold.** An exchange log has no retention of its own (its `retention.ms` is the maximum). Its closed segments are deleted only when no retained pointer in any queue refers to them: the hold of each exchange log partition is the lowest offset still referenced by a queue (and never above the delivered frontier). The log cleaner applies the holds after each pass. Deleting a queue releases its pointers; a deleted exchange's log stays until no queue points into it.
- **Exchange-to-exchange bindings.** A binding's destination is a queue or another exchange, so exchanges form a routing tree. A bind that would close a cycle is refused (`Cycle`); routing also keeps a visited set, and a queue reached by two paths gets the message once.
- **Unroutable messages.** If no queue is reached, the exchange's alternate exchange (if it has one) routes the message instead; otherwise the publish fails with `Unroutable` and nothing is stored. The default exchange (name `""`) routes to the queue whose name equals the routing key; it cannot be declared, deleted or bound.
- **Commands.** `ExchangeCommands` handles `DeclareExchange`, `DeleteExchange`, `DeclareQueue`, `DeleteQueue`, `Bind`, `Unbind` and `PublishToExchange(Exchange, RoutingKey, Message)`. Each returns `Result<T, ExchangeError>`; the codes are `InvalidName`, `InvalidConfig`, `AlreadyExists`, `ExchangeNotFound`, `QueueNotFound`, `InvalidRule`, `BindingExists`, `BindingNotFound`, `Cycle`, `InUse`, `Unroutable`, `Empty` and `RecordTooLarge`. Declaring is idempotent when the arguments match. Bindings take effect at once, with no restart; a duplicate binding is refused in a serializable transaction under the broker's binding lock. User topic commands refuse names starting with `__`, which are reserved for exchange logs and queues.

### Messaging consumer groups

A consumer group (`Crossdock.Messaging.Groups`, internal to the module) shares the work of reading topics and queues among its members, and stores how far it got. Everything is in-process for now: a member is a `GroupMember` object, not a network client (network clients come with MSG 19, planned).

- **Groups and subscriptions.** `GroupCommands` handles `CreateGroup`, `ChangeGroupSettings`, `DeleteGroup`, `Subscribe` (a topic, or a queue by its queue name), `Unsubscribe` and `RemoveStaticMember`. Each returns `Result<T, GroupError>`; the codes are `InvalidName`, `InvalidSettings`, `GroupExists`, `GroupNotFound`, `TopicNotFound`, `QueueNotFound`, `AlreadySubscribed`, `NotSubscribed`, `StaticMemberNotFound`, `GroupNotEmpty` (a group with live members cannot be deleted), `InvalidStart` and `HasShadow` (a shadow, or a live group that has one, cannot be deleted; see [Messaging replay and shadows](#messaging-replay-and-shadows)). `Subscribe` takes an optional start position (MSG 6). Settings: session timeout (default 45 s), visibility timeout (30 s) and the most keys a member may have in flight (1,000). Group names follow the topic name rules. Deleting a topic or a queue removes its subscriptions.
- **Members.** `GroupCoordinator.JoinAsync(group, instanceId?)` returns a member. A member with an instance id is static: its row is kept, and if it joins again within the session timeout (a restart) it takes over its old partitions with no rebalance; its old incarnation's leased messages are delivered again at once. Every member call counts as a heartbeat; a member silent for the session timeout is declared dead and its partitions move. A graceful `Leave` rebalances at once.
- **Parallel by key.** Within a partition every key has its own queue. A key has at most one message leased at a time, so each key is processed strictly in order, while many keys are leased at once (up to the member's keys-in-flight limit). One slow key holds back only its own messages, not the partition. A keyless record is its own key. The group reads up to 10,000 messages ahead per partition.
- **Acks.** `AckAsync` acks one or many deliveries (all or none: a stale delivery fails the call). Each partition's acks are a committed offset (everything below it is acked) plus the acked ranges above it, so acks out of order leave holes but lose nothing. The new snapshot is appended to the internal compacted topic `__consumer_offsets` before the ack returns; concurrent acks share appends (group commit). The record format is on the [Messaging Storage Format](Messaging-Storage-Format) page.
- **Leases and nacks.** A delivery is leased for the visibility timeout; `ExtendLease` moves its expiry. An expired lease, a `NackAsync` or a dead member puts the message back at the head of its key's queue, so it comes again before the key's later messages (its attempt count goes up). An expired lease and a nack are failed attempts: the message waits its retry backoff, or the delay the nack gives, and after the retry policy's last attempt it is dead-lettered (see [Messaging retries and dead letters](#messaging-retries-and-dead-letters)). A member that leaves, dies or is replaced is not the message's fault: its messages come back at once and the attempt does not count. An ack after the lease expired fails with `LeaseExpired`. Leases live in memory only: after a broker restart every unacked message is delivered again (with its saved failed-attempt count, at once), and an acked one never.
- **Assignment: cooperative sticky, lineage-aware** (like Kafka KIP-429). Members keep their partitions across a rebalance. A partition that moves is first revoked: its owner gets no new messages from it, and it is handed over once the owner's leased messages in it are acked, nacked or expired. Only the moved partitions pause; the others keep delivering. The balance changes only when members or subscriptions change; a split or merge only assigns the new partitions. A partition is assigned only once all its parents are finished (fully acked up to their seal end). The children of a split go to the member that held the parent, the child of a merge to the holder of its left parent (lower hash range), otherwise to the least loaded member. So per-key order holds across splits, merges and rebalances.
- **Queues.** A group subscribed to a queue reads the queue's topic and resolves each pointer to the exchange-log message before delivery, so a member never sees a pointer.
- **Consumed retention.** For a queue that groups read, the cleaner deletes the closed queue segments wholly below the lowest committed offset of every group subscribed to it, with their pointers; that lowers the queue's hold on the exchange log, so the exchange log's segments go too. No pointer is left dangling. Queues no group reads keep MSG 3's behaviour.
- **Lag.** A group's lag in a partition is the log end offset minus its committed offset (or the log start, if retention moved past it) minus the acked messages above it. The held messages of parked keys count as lag, but not as lag growth: `ConsumerLagSignal` subtracts them, because a split cannot help a parked key. `ConsumerLagSignal` is an auto-scaler signal: it keeps each group's lag per partition over the 60-second window, and its load ratio is the fastest-growing group's lag growth divided by the topic's `SplitLagGrowthPerSecond` (default 100 messages/s, a column of `messaging_topic_autoscale`). A split for lag has the reason `LagAboveLimit`, splits weighted by message count, and its decision detail starts with the lag, the growth and the limit.
- **Coordinator.** `GroupCoordinatorService` (a `BackgroundService`) loads `__consumer_offsets` at startup, finishes any rewind or promotion a crash left half done (MSG 6 markers), and starts every group a crash left with a dead letter half written (so it is finished first), then once a second on the injected `TimeProvider` checks sessions and leases, rebalances where needed, saves failed attempts and carried-over parks, writes pending dead letters, and writes tombstones for retired partitions every group has finished. Deleting a group writes tombstones for all its offsets records (both record types). Assignment changes are logged through `ILogger`.

### Messaging retries and dead letters

Poison isolation (MSG 5, `Crossdock.Messaging.Groups.Retries` and `.DeadLetters`, internal to the module): a message that keeps failing is retried with backoff, then set aside in a dead-letter queue, and only its own key waits for it.

- **Retry policy, per subscription.** Each subscription has a row in `messaging_subscription_retry_policies`: the most attempts (default 5, at most 1,000), the first backoff (1 s), the multiplier (2.0, at most 10) and the longest backoff (60 s, at most 24 h). `GroupCommands.HandleAsync(SetRetryPolicy)` changes it (`InvalidRetryPolicy`, `NotSubscribed`); a change applies to the next failure. Subscribing adds the default policy; subscriptions made before MSG 5 get it from a C# backfill at startup (rule 6 keeps SQL out of migrations).
- **Backoff with full jitter.** After failed attempt *n* the message waits a random time from 0 to `min(first × multiplier^(n−1), longest)` (both ends included), at the head of its key's queue; a nack with its own delay waits exactly that delay. The key's later messages wait behind it; every other key keeps flowing. Failed attempts are saved in `__consumer_offsets` with each failure, so a restart keeps the count.
- **Park per key.** After the last attempt the message is given up on: it is appended to the subscription's dead-letter queue (DLQ) with its reason and attempt count, acked in its source partition, and its key is parked. The key's later messages are held: left unacked in the log, not buffered, in order. They resume when a redrive of the letter is processed, or when an operator releases the key. A record without a key holds nothing, so it is dead-lettered without a park. A nack that gives up returns once the letter is on disk and audited.
- **Crash-safe dead-lettering.** The give-up is saved first as a pending park with a new dead-letter id and the DLQ's log end; then the letter is appended (fsync), audited, and the park becomes dead-lettered with the source offset acked, in one snapshot. After a crash at any point the pending park is found at startup, the DLQ is searched for the letter's id from the saved log end, and the rest runs: one letter, never two, never none.
- **The DLQ: a hidden topic per subscription.** `__dlq.<group>.<topic or queue topic>` (or `__dlq.<group id>.<topic id>` when that name does not fit or is taken), mapped in `messaging_dead_letter_queues`, created on the first dead letter: 1 partition, auto-scaling off, the DELETE policy with unlimited retention, fsync before each ack. A letter is the original record (a queue's letter holds a copy of the message its pointer pointed at, so it outlives consumed retention) plus reserved `__dlq.*` headers (see [Messaging Storage Format](Messaging-Storage-Format)). Unsubscribing keeps the DLQ; deleting the group deletes it.
- **Redrive, for this group only.** `DeadLetterCommands` handles `ListDeadLetters`, `InspectDeadLetter`, `RedriveDeadLetters`, `ReleaseKey`, `DiscardDeadLetter` and `ListDeadLetterQueues`, each returning `Result<T, DeadLetterError>` (internal: no Contracts type and no HTTP endpoint yet). A filter takes letter ids, keys, a dead-letter time range, reason text (in the reason code or the nack's reason, case ignored) and source partitions; values of one criterion are ORed, criteria ANDed, and an empty filter takes all. A redrive marks the matching open letters eligible in the DLQ partition's state (`__consumer_offsets` record type 2), and the group delivers them from the DLQ, in DLQ order per key, as deliveries carrying the original message and a `Redrive` field; no other group sees them. A redriven letter's ack resolves it and resumes its parked key: the letter first, then the held messages, in their original order, once each. A redriven letter that fails all its attempts again goes back to the DLQ as a new letter (attempts counted afresh, with the redrive's id), the park follows it, and the old letter is resolved. Errors: `GroupNotFound`, `TargetNotFound`, `NoDeadLetterQueue`, `InvalidFilter`, `NothingToRedrive`, `SourceGone` (the source topic was deleted: list and discard still work), `NotSubscribed`, `DeadLetterNotFound`, `AlreadyResolved`, `RedriveInProgress`, `KeyParked` (discard a parked key's letter: release the key first), `KeyNotParked` and `DeadLetterPending`.
- **Release and discard.** Releasing a parked key resumes its held messages without its letter, which stays open. Discarding resolves an open letter without processing it.
- **Audit.** Every action is a row of `messaging_dead_letter_actions` (action code, group, source topic, actor, time) with its own subtype rows: DEAD_LETTERED (the letter, its reason detail and key), REDRIVEN (the filter and the letters taken), REDRIVE_COMPLETED, RELEASED and DISCARDED. Operator actions are recorded before the state changes, with the operator as the actor; the broker's own (dead-lettering, completions, DLQ creation) have the actor `system`. Deleting a group deletes its audit rows through EF; deleting a source topic keeps them.
- **Splits and merges while parked.** A sealed parent whose only unacked messages are the held messages of dead-lettered parks is drained: its children can be assigned. Each park is carried over to the child the key hashes to (an inherited park, origin = the parent), so the key's messages there wait; the parent's held messages run first, then the child's.
- **Retention.** Source retention may delete held messages of a parked key; the group moves past them and logs a warning.

### Messaging replay and shadows

Replay and reprocessing (MSG 6, `Crossdock.Messaging.Groups.Replay` and `.Shadows`, internal to the module): a group can be moved back to reprocess messages, a new group can start where it chooses, and a new version of a handler can run as a shadow beside the live one, be compared with it, and take over. The commands return `Result<T, ReplayError>` or `Result<T, ShadowError>` (no Contracts type and no HTTP endpoint yet).

- **Rewind.** `ReplayCommands.HandleAsync(RewindGroup(Group, Target, To))` moves a group's position in one subscribed topic or queue to `Offsets` (each named partition to an offset, checked against its log start and end), `Earliest`, `Latest` or `Time` (in each partition, the first offset stamped at or after the time, found with the time index). Messages after that point stamped before the time (producers can set timestamps) that were processed already are skipped, so exactly the messages stamped at or after the time are processed again. Errors: `GroupNotFound`, `TopicNotFound`, `QueueNotFound`, `NotSubscribed`, `NoPartitions`, `DuplicatePartition`, `PartitionNotFound`, `PartitionHasNoData`, `OffsetOutOfRange` and `DeadLetterPending`.
- **Cooperative and atomic.** Only the partitions a rewind touches pause (the targets, the descendants of a sealed target, and the group's DLQ partition for that topic); their leased messages are revoked and every other partition keeps delivering. The new snapshots and a rewind marker are appended to `__consumer_offsets` in one record batch, so after a crash the rewind happened whole or not at all; the audit is then written and the marker tombstoned. A marker left by a crash is finished at startup.
- **Across splits and merges.** A rewind to before a split resets the sealed parent and its children: the children wait until the parent is finished again, so the parent is reprocessed first and every key stays in order.
- **With dead letters.** Retry counts of the messages delivered again are cleared. A key parked on a message delivered again is unparked, and that message's open dead letter is resolved as SUPERSEDED, so it is never processed both from the log and from the DLQ. Parks on messages that stay processed are kept.
- **Start positions.** `Subscribe(Group, Target, Start)` with `Earliest`, `Latest` or `Time` writes the new subscription's starting snapshots before the subscription is saved; `Offsets` is refused with `InvalidStart`. Without a start a subscription starts at the log start, as before.
- **Shadow groups.** `ShadowCommands` handles `CreateShadow(LiveGroup, Name, StartAt?, Settings?)`, `RemoveShadow`, `CompareShadow(Shadow, IgnoredHeaders?)` and `PromoteShadow(Shadow, DrainTimeout?)`. A shadow is a consumer group linked to a live group (`messaging_shadow_groups`): copies of the live group's subscriptions and retry policies, the live settings unless others are given, its own offsets, from the latest offset or from a time. Errors: `InvalidName`, `InvalidSettings`, `GroupNotFound`, `GroupExists`, `NotAShadow`, `LiveIsAShadow`, `HasMembers`, `OtherShadows`, `InvalidIgnoredHeaders` and `InvalidDrainTimeout`.
- **Isolation.** A shadow's deliveries carry `IsShadow = true`, so a handler can skip its production writes. A shadow member's `PublishAsync` may write only to its own result topic, and `GroupMember.SendAsync` refuses any group command for another group (the live one included) and `PromoteShadow`, with `ShadowRefused`. A live member may not publish to the broker's internal topics.
- **Results and comparison.** Handlers record results with `EmitResultAsync`; each goes to the group's hidden result topic keyed by the source message's position (format on the [Messaging Storage Format](Messaging-Storage-Format) page). `CompareShadow` joins live and shadow results by source position and reports matches, mismatches (with both results), results only live has (missing), results only the shadow has (extra), duplicates, and the shadow's latency (minimum, median, p95, maximum, mean). Headers on the ignore list are left out of the comparison.
- **Promotion with a drain.** `PromoteShadow` first drains the live group: its members get nothing new and finish what they hold, for at most the drain timeout (the live group's visibility timeout by default); leases still out then are revoked. Both groups are closed (their members get `MemberGone`), and in one atomic batch the live group's offsets, acks, parks and DLQ state are copied to the shadow's id, the old keys are tombstoned and a promotion marker is written. One database transaction then gives the shadow the live group's name, settings, retry policies and dead-letter queues, retires the live definition and removes the result topics; the marker is tombstoned. The promoted group continues exactly where the live group stopped: nothing skipped, nothing processed twice (revoked messages are delivered again). A crash at any point leaves the promotion done (finished at startup) or not started.
- **Audit.** Every action is a row of `messaging_group_actions` (group, action code, actor, time) with its own subtype rows: REWOUND (target, time, each partition's from and to, waiting partitions, superseded letters), START_POSITION, SHADOW_CREATED, SHADOW_REMOVED, SHADOW_COMPARED (the counts, latency and ignored headers) and PROMOTED (drain timeout, leases revoked). Shadow actions are audited under the live group, the promotion under the promoted group; the retired live group's rows are kept. Deleting a group deletes its rows and those of the live groups its promotions retired.

### Hosted log cleaner

`LogCleanerService` (a `BackgroundService`) runs every 5 minutes over every open partition: consumed retention for the queues that groups read, then retention and compaction as described above, then the exchange logs' retention holds, then it retires drained sealed partitions and deletes the logs of deleted exchanges that no queue points into any more.

### Error responses

Every error the app returns, from any module, is RFC 9457 Problem Details with a `code` extension and a `traceId`. Modules set their own codes (for example `ItemNotFound`). The host (`ErrorResponses` in `Crossdock.App`) adds a code to anything else: `RouteNotFound` for an unmatched route (404), `InternalError` for an unhandled exception (500), and `BadRequest`, `MethodNotAllowed` and similar for other statuses. A 500 never carries the exception message or a stack trace.

## Delivery workflow

Every change reaches `main` through a pull request that the owner merges. `main` is protected, admins included, and merges are squash only. Linear ticket status follows the PR:

```
branch created ─► In Progress       (set by the agent; Linear has no push trigger)
every push    ──► CI: Build and test (required on main; branch must be up to date)
PR opened     ──► In Review          (Linear GitHub automation)
PR merged     ──► post-merge.yml ──► publish wiki ──► finalize Linear proof doc
                                 ──► re-upload proof file ──► comment ──► Done
```

Tickets that change nothing in the repo, such as LinkedIn work, skip the branch and the PR. Their proof of done lives in Linear only, the owner moves them to Done, and they don't appear in the Progress Log.

`tools/Crossdock.PostMerge` does the wrap-up. Its parts:

- **TicketKey:** reads the ticket key from the branch name or the PR title.
- **ProofDocument:** parses the front matter of the proof docs.
- **ProgressLog:** generates the Progress Log from the proof docs and the squash commits on `main`.
- **WikiPublisher:** copies `docs/wiki/` into the wiki repo, adding and updating pages but never deleting them.
- **WrapUp:** runs the Linear steps over `ILinearApi`.

Each step is idempotent, and Done is always last. If any step fails, the ticket stays in In Review.

Each ticket's proof of done also carries a visual demo where one can be made. Terminal demos are recorded with `tools/Crossdock.TermRecord`, which runs the commands and writes an animated SVG and a last-frame PNG; ticket demos that need code of their own live in `demos/` and reach module internals the way tests do (`InternalsVisibleTo`). The media go in `docs/proof/media/JAM-N/`, stored in Git LFS. Every proof also has a "How to read the proof" section, a guide to each attachment and where its key moment is. It also has a "LinkedIn demo" section with a hook, the key result, the media to post and a draft post.

## Rules

1. **Modules reference `Contracts` and `Infrastructure` only.** A module never references another module. `ModuleBoundaryTests` reads every module's `.csproj` and fails on any other `ProjectReference`. It also checks that `Crossdock.Infrastructure` references no project.
2. **Every feature ships with a test.**
3. **Model calls live in one module.** The model never changes data directly. It creates a proposal. The proposal goes through the same validation as a human command, and a human approves it. That module is named when the agent work starts; until then, no code calls a model.
4. **Event handlers are idempotent.**
5. **Every relational table is normalized** (BCNF at least; optional facts in subtype tables; every foreign key, business key and query path indexed). Checked by `NormalizationTests` and `DeclaredQueryPathPlanTests` for every module's `DbContext`, by each module's API query-plan test, and documented on the [Data Model](Data-Model) page. The broker's file-based segment logs are not relational tables, so these rules don't apply to them; the broker's metadata tables follow them.
6. **No database code**: no stored procedures, triggers, views or user-defined functions. `NoDatabaseCodeTests` scans every module's migration and create scripts, its EF model and the source code.
7. **Change tracking is always on**, through the EF Core interceptor described above, from startup on; migration seed data is recorded by the committed migration itself. `ChangeLogRuleTests` checks that every module `DbContext` maps the change log. The broker's file-based logs are immutable records of their own history and are not change-logged; its metadata tables are.

## Built so far

- Solution layout and module boundaries (JAM-6)
- PR gate on `main` (JAM-45)
- Post-merge automation and Linear status flow (JAM-46)
- CI on every push and PR, required on `main`; warnings are errors (JAM-7)
- Rules file for coding agents (`CLAUDE.md`), tested on a fresh agent (JAM-8)
- User secrets for the Claude API key and a CI secret scan (JAM-10)
- PIM foundation: EF Core on SQLite, 20 seeded items with units of measure, pack levels and GTINs, unit conversion, the `/api/pim/v1` API, the change log and the normalization, query-plan and no-database-code checks (JAM-11)
- Messaging MSG 1: the segmented log storage engine for one partition (memory-mapped segments, Kafka v2 record batches with CRC32C, sparse offset and time indexes, crash recovery, retention, compaction with a bounded key map and a background cleaner, fsync policies OS, ACK and PERIODIC) and the topic metadata tables (JAM-156)
- Messaging MSG 2: topics and hash-range partitions (xxHash64), the sticky partitioner, live split and merge by seal and lineage, the lineage-aware topic reader, topic commands with bounds, the partition auto-scaler and the hosted log cleaner (JAM-157)
- Messaging MSG 3: routing exchanges (direct, topic, headers, fanout, consistent-hash), queues on internal topics, bindings at runtime, exchange-to-exchange routing with cycle checks, alternate and default exchanges, store-once fan-out by pointer with all-or-nothing delivery and the retention hold (JAM-158)
- Messaging MSG 5: poison isolation: retry policies per subscription with full-jitter backoff, parked keys, hidden dead-letter queues, redrive with filters for one group, release and discard, the dead-letter audit tables, and offsets record v2 (JAM-160)
- Messaging MSG 6: replay and reprocessing: rewind to offsets, earliest, latest or a time (stragglers skipped, across splits, dead letters superseded), start positions for new subscriptions, shadow groups with isolation, result topics and a comparison report, promotion with a drain, crash-safe markers in `__consumer_offsets`, and the group action audit tables (JAM-161)
- Messaging MSG 4: consumer groups with per-message acks, parallel by key, visibility-timeout leases and nacks, static membership, cooperative sticky lineage-aware assignment, the compacted `__consumer_offsets` topic, consumed retention for queues and consumer lag as an auto-scaler signal (JAM-159)

## Planned (not built yet)

- Messaging: security (MSG 16), replication (MSG 12), a Kafka-protocol endpoint and network clients (MSG 19)
- Outbox event bus connecting the modules (JAM-20)
- MCP server exposing read tools and proposal-creating action tools (milestone 2)
- Agent loop, exception desk and scorecard (milestone 3)
- TypeScript canvas front end for the live warehouse view (JAM-21)
- Hosting on a provider-neutral Linux machine with our own deployer: SSH, a systemd service and our own reverse proxy with TLS (JAM-40); later our own orchestrator and process runner (ARCH 58 and 59)
