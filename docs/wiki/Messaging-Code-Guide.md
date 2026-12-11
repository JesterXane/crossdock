# Messaging Code Guide

_Last updated: 2026-12-07, after JAM-164 (MSG 9)._

This page teaches the code of the Messaging module (`src/Modules/Crossdock.Messaging`), the broker Crossdock builds from scratch. It is written so you can read the code, change it by hand and explain it. It grows ticket by ticket: each ticket from MSG 7 on adds its chapter here as it is built. The module overview below describes the code as it is now. Since MSG 9 it also teaches `src/Crossdock.Eventing`, the shared project that holds the transactional outbox and inbox: it is not part of the module, but the module's event bus is its broker side.

**Planned rewrite.** This C# broker will be replaced by a Rust broker, built on CrossDB with the Rust standard library only, in "MSG on CrossDB" (JAM-910, with JAM-911 to JAM-919). The decision was made in the stack review (JAM-940, 2026-12-08; see [Tech Stack Review](Tech-Stack-Review)). The Rust broker will live in its own `msg/` workspace. C# modules will keep a thin C# side: the outbox and inbox in `src/Crossdock.Eventing`, plus a client over the C ABI or the wire. Until the rewrite lands, this page teaches the C# code as it is.

Every claim about the code points to a file, a `file:line` or a test. Paths are relative to `src/Modules/Crossdock.Messaging/` unless they start with `src/`, `tests/`, `demos/` or `benchmarks/`. For the bytes on disk see [Messaging Storage Format](Messaging-Storage-Format); for the tables see [Data Model](Data-Model); for the behaviour as built see [Architecture](Architecture).

## Module overview

### How the layers fit

```
Storage      one log per partition: segments, indexes, append, read, retention, compaction
   ^
Broker       a topic = its partition logs + routing by key hash; the open topics by name
Topics       commands and metadata for topics (create, change, delete, split, merge)
   ^
Exchanges    routing; each message stored once in an exchange log, queues hold pointers to it
   ^
Groups       consumer groups: leases, acks, retries, dead letters, replay, shadows, priority lanes
Scheduling   delayed messages: wait in the __delay log, then published to a topic, queue or exchange
   ^
RequestReply requests published like any message, answered by a consumer group into the caller's inbox topic
Events       MSG 9: the broker side of the outbox and inbox: an exchange per producing module, a queue and group per handler
   ^
Eventing     (src/Crossdock.Eventing, outside the module) the outbox and inbox in each module's own database
```

- A **topic** is a set of partition logs. Exchanges and queues are built on topics: an exchange's log and a queue's pointers are topics too (see [Architecture](Architecture)).
- **Groups** read topics and queues. **Scheduling** publishes into topics, or through exchanges for queues and exchanges.
- Metadata (topics, exchanges, queues, groups, audits) lives in SQLite through EF Core (`Data/`). The messages themselves live in the logs on disk.
- Almost everything is internal to the module, and there is no HTTP endpoint yet. The public surface is Wire interfaces only (in `Crossdock.Contracts` until ARCH 2 moved them to `Crossdock.Wire`): `IRequester` since MSG 8 (`src/Crossdock.Wire/Requests.cs`), so another module can send a request without referencing Messaging, and since MSG 9 `IEventPublisher` and `IEventSubscriber` (`src/Crossdock.Wire/Events.cs:82, 174`), which the outbox dispatcher and the inbox handler runners in `src/Crossdock.Eventing` call. The binary codec for request, reply and event bodies lives in `src/Crossdock.Infrastructure/Wire/`; the adapter that reads the Wire declarations, `WireMessages`, moved in MSG 9 from `RequestReply/` to `src/Crossdock.Eventing/Wire/WireMessages.cs`, so request/reply and the outbox share one registry of layouts and upgrades (its comment, lines 9-15).
- **Eventing** (`src/Crossdock.Eventing`, MSG 9) is a shared project, not a module: it references `Kernel`, `Wire` and `Infrastructure` only since ARCH 2 (`Contracts` and `Infrastructure` before; `src/Crossdock.Eventing/Crossdock.Eventing.csproj`; checked by `arch-fitness` since ARCH 1), and Messaging references it (`Crossdock.Messaging.csproj`). A module that publishes or handles events maps its tables with `ApplyOutbox` / `ApplyInbox` and registers `AddOutbox` / `AddEventHandler`; no production module does yet (the tests and the demo use their own DbContexts).

### Folders and main classes

| Folder | Main classes | What they do |
| -- | -- | -- |
| `Storage/` | `PartitionLog` (+ `PartitionLog.Cleaning.cs`), `LogSegment`, `RecordBatch`, `IndexFile`, `MappedFile`, `LogConfig`, `LogCleaner`, `LogCleanerService` | One partition's log: an ordered list of segments, one writer, lock-free readers below the published end (`Storage/PartitionLog.cs:6-16`). Retention and compaction touch closed segments only. `LogCleanerService` is a `BackgroundService` that runs the cleaner. |
| `Broker/` | `MessageBroker`, `TopicLog`, `PartitionMap`, `TopicReader`, `BrokerIds` | `MessageBroker` holds the open topics by name (`Broker/MessageBroker.cs:14-18`). `TopicLog` routes keyed records by the xxHash64 of the key and keyless ones through a sticky partitioner, one batch per partition (`Broker/TopicLog.cs:40-57`). `BrokerIds` makes the broker's UUIDv7 ids. |
| `Topics/` | `TopicCommands`, `TopicRegistry`, `TopicNames` | Commands `CreateTopic`, `ChangeTopic`, `DeleteTopic`, `SplitPartition`, `MergePartitions` (`Topics/TopicCommands.cs:12-45`) and the metadata reads. Names starting with `__` are internal (`Topics/TopicRegistry.cs:17-20`). |
| `Autoscaling/` | `PartitionAutoscaler`, `AutoscalerService`, `SplitPlanner` | Splits and merges partitions from load signals; `AutoscalerService` is a `BackgroundService`. |
| `Exchanges/` | `ExchangeBroker`, `ExchangeCommands`, `ExchangeRegistry`, `Routing/` (`ExchangeRouter`, `TopicTrie`), `StoreOnce/` (`PointerRecord`, `PointerTracker`), `QueueReader`, `ExchangeStartupService` | Routing (direct, topic, headers, fanout, consistent-hash), store-once delivery by pointer, and recovery of deliveries a crash interrupted (`Exchanges/ExchangeStartupService.cs:5-8`). |
| `Groups/` | `GroupCoordinator` (+ `GroupCoordinatorService`), `GroupRuntime` (partial: `.DeadLetters`, `.Rewind`, `.Shadows`), `GroupMember` | `GroupRuntime` runs one group: a queue per key, leases, acks, retries, parks and assignment (`Groups/GroupRuntime.cs:37-75`). `GroupMember` is a member's handle (`Poll`, `PollAsync`, `AckAsync`). |
| `Groups/Offsets/` | `OffsetsStore`, `OffsetRecord`, `AckState` | Group progress in the compacted `__consumer_offsets` topic. |
| `Groups/Retries/`, `Groups/DeadLetters/` | `RetryPolicy`, `DeadLetterQueues`, `DeadLetterCommands`, `DeadLetterFormat`, `DeadLetterAudit` | MSG 5: retries with backoff, dead-letter queues, redrive. |
| `Groups/Replay/`, `Groups/Shadows/` | `ReplayCommands`, `RewindPositions`, `ShadowCommands`, `ShadowComparison`, `ResultSinks` | MSG 6: rewinds, start positions, shadow groups, promotion. |
| `Groups/Priority/` | `LaneScheduler`, `LaneCycle`, `LaneWeights`, `PriorityLane` | MSG 7: priority lanes. |
| `Scheduling/` | `MessageScheduler`, `SchedulingCommands`, `DelayFormat`, `DueIndex`, `DueTimer`, `ScheduleAudit`, `ReservedHeaders`, `TimeToLive`, `SchedulerStartupService` | MSG 7: delayed and scheduled delivery, TTL, reserved headers. |
| `RequestReply/` | `RequestReplyBroker`, `RequesterInstance`, `PendingReplies`, `Requester`, `RequestDeliveries` / `IncomingRequest`, `RequestCancellations`, `CancelLog`, `RpcHeaders`, `ReplyInbox`, `RequestReplyAudit`, `RequestReplyServices` | MSG 8: request/reply: inboxes, correlation, timeouts, cancellation and the responder side. The codec adapter `WireMessages` was here until MSG 9 moved it to `src/Crossdock.Eventing/Wire/`. |
| `Events/` | `EventBus`, `EventBusSubscription`, `EventHeaders` | MSG 9: the broker side of the outbox and inbox. `EventBus` implements the Wire `IEventPublisher` and `IEventSubscriber` (`Events/EventBus.cs:24`); `EventHeaders` writes and reads the reserved `__event.*` headers (table in its comment, `Events/EventHeaders.cs:11-24`). |
| `Data/` | `MessagingDbContext`, `Entities/`, `Migrations/` | The module's tables (prefix `messaging_`) and migrations. |
| `Startup/` | `MessagingDatabaseMigrator` | Applies the migrations and creates the data directory at startup (`Startup/MessagingDatabaseMigrator.cs:12-16`). |
| root | `MessagingModule.cs` | `AddMessagingModule`: registers everything. |

### Wiring and startup

- `MessagingModule.AddMessagingModule` registers the services (`MessagingModule.cs`). The broker's clock is `TimeProvider`; the real clock is registered only if nothing else was (`MessagingModule.cs:84`, `TryAddSingleton`).
- Since MSG 9 it registers `EventBus` as a singleton and as the Wire `IEventPublisher` and `IEventSubscriber` (`MessagingModule.cs:133-135`). The outbox and inbox services themselves are registered by the module that uses them, with `AddOutbox<TContext>` and `AddEventHandler<TContext, TEvent, THandler>` (`src/Crossdock.Eventing/EventingServiceCollectionExtensions.cs:23, 44`). The tests and the demo register them at `tests/Crossdock.Messaging.Tests/Events/EventsTestKit.cs:325-339` and `demos/Crossdock.Messaging.Demo/Scenarios/OutboxScenarios.cs:188-198`.
- Hosted services start in this order (`MessagingModule.cs:138-145`): `MessagingDatabaseMigrator`, `ExchangeStartupService`, `SchedulerStartupService`, `RequestReplyStartupService`, `RequestReplyMaintenanceService`, `LogCleanerService`, `AutoscalerService`, `GroupCoordinatorService`. ASP.NET Core starts hosted services in registration order and waits for each `StartAsync` before the next ([hosted services](https://learn.microsoft.com/en-us/aspnet/core/fundamentals/host/hosted-services)).

### Tests, demos and benchmarks

- `tests/Crossdock.Messaging.Tests`: the module's tests. `MessagingTestHost` wires the module as the app does, against a temporary SQLite file, and can register a fake clock (`tests/Crossdock.Messaging.Tests/MessagingTestHost.cs:69-70`) and extra configuration settings (lines 66-67, since MSG 9). The MSG 9 tests are in `tests/Crossdock.Messaging.Tests/Events/`, with a test-only producing module and consuming module (`EventsTestKit.cs`).
- `demos/Crossdock.Messaging.Demo`: narrated console scenarios (see [Setup and Run](Setup-and-Run)); the MSG 9 group `outbox` is in `Scenarios/OutboxScenarios.cs`.
- `benchmarks/Crossdock.Messaging.Benchmarks`: run by hand, not in CI. `benchmarks/Crossdock.Messaging.Competitors` (MSG 9) is outside `Crossdock.slnx` and built by hand only (see [Setup and Run](Setup-and-Run#benchmarks)).

## MSG 7: delayed, TTL and priority messages

Ticket JAM-162. Proof of done: `docs/proof/JAM-162.md`. Line numbers are for the JAM-162 branch, release-retry fix included. External claims cite official sources, listed at the end of this chapter as [S1] to [S22].

### 1. Code map and flow

#### Where to start reading

| Read in this order | What it is |
| -- | -- |
| `Scheduling/SchedulingModel.cs` | The command and result records: `ScheduleMessage`, `DeliveryTime.After` / `.At`, `CancelScheduled`, `ListScheduled`, `InspectScheduled`, `ScheduleInfo`, `SchedulingErrorCode` (lines 7-114) |
| `Scheduling/SchedulingCommands.cs` | Validates a command, finds the target, computes the due time, makes the schedule id (lines 18-84) |
| `Scheduling/MessageScheduler.cs` | The core: the delay log, the in-memory time index, startup rebuild, schedule, cancel, list, inspect, the 3-step release and its retry (888 lines) |
| `Scheduling/DelayFormat.cs` | The byte format of every `__delay` record (format table in the comment, lines 70-96) |
| `Scheduling/DueIndex.cs`, `Scheduling/DueTimer.cs` | The time index (a sorted set) and the one timer that wakes the release |
| `Scheduling/ScheduleAudit.cs` | Writes the audit rows in the background, in batches |
| `Scheduling/ReservedHeaders.cs`, `Scheduling/TimeToLive.cs` | `__ttl.expires-at` and `__lane`, the reserved-prefix rule, and the TTL arithmetic |
| `Groups/Priority/LaneScheduler.cs` | `PriorityLane`, `LaneWeights`, `LaneCycle` (the precomputed order) and `LaneScheduler` (the cursor) |
| `Groups/GroupRuntime.cs` lines 241-288, 800-1122 | Where a consumer group picks a lane and checks expiry |
| `Broker/BrokerIds.cs` | Monotonic UUIDv7 ids from the broker's clock |

#### Flow 1: one delayed publish, from the command to delivery

Example: schedule a message for topic `shipments` at tick 100 (the test `Scheduling/ScheduledDeliveryTests.cs:53`).

1. **Validate.** `SchedulingCommands.HandleAsync(ScheduleMessage)` (`Scheduling/SchedulingCommands.cs:18`):
   - refuses a reserved header with `ReservedHeader` (line 21);
   - checks the TTL is a positive whole number of milliseconds (lines 24-29, via `TopicCommands.TtlProblem`, `Topics/TopicCommands.cs:220`);
   - refuses a lane on a topic target with `LaneNotAllowed` (line 41);
   - finds the target by name and keeps its id (lines 38-66). A queue or exchange target needs a value (lines 48, 56).
2. **Due time.** `now` is read from the injected `TimeProvider` (line 68). `After(delay)` is `now + delay`, rounded up to whole ms and saturated instead of overflowing (`Saturate`, lines 112-116). `At(time)` is used as given. The result is capped at `DateTimeOffset.MaxValue` (line 75).
3. **Schedule id.** `BrokerIds.New(now)` (line 78): a UUIDv7 from the broker's clock.
4. **Durable write.** `MessageScheduler.ScheduleAsync` (`Scheduling/MessageScheduler.cs:332`):
   - creates `__delay` on the first schedule (`GetOrCreateLogAsync`, line 198; `CreateLogAsync`, line 213);
   - appends one schedule record (`DelayFormat.Schedule`, `Scheduling/DelayFormat.cs:152`). The log's config is `FsyncPolicy.BeforeAcknowledgement` (line 67), so the append is flushed to disk before `PublishAsync` returns (`Storage/PartitionLog.cs:148-151` comment, policy check at line 302; the flush is `FileStream.Flush(flushToDisk: true)`, `Storage/MappedFile.cs:95`).
5. **Index and timer.** Under the gate (a `SemaphoreSlim(1,1)`, line 80) the entry is added to the time index (line 351). The audit row SCHEDULED is queued (line 358). The timer is armed for the due time (line 359). `ArmAt` only moves the timer earlier (`Scheduling/DueTimer.cs:40`).
6. **Wait.** Nothing runs until the clock reaches tick 100. On the fake clock, `FakeTimeProvider.Advance` affects the timers created from it [S7].
7. **Wake.** The timer callback `Wake` (`MessageScheduler.cs:480`) releases a semaphore. The loop `RunAsync` (line 486) wakes and calls `ReleaseDueAsync` (line 517).
8. **Release** (`ReleaseBatchAsync`, line 555), for up to 512 due messages (`MaxBatch`, line 56):
   - read each message back from the delay log, once per log batch (`ReadEnvelope`, line 789);
   - find the target as it is now (`ResolveAsync`, line 657). A queue target goes through the default exchange with the queue's name as routing key (lines 669-680);
   - **step 0, only on a retry:** a message whose intent this process wrote in a failed earlier attempt (`_outstanding`, line 90) is looked for in its target with `FindMarkerAsync`; if found it is not published again (lines 571-588);
   - **step 1:** one intent record per message: where each target partition ends now. A message whose outstanding intent is for the same target keeps that intent and gets no new one (lines 586-587, 596). The intents written are kept in `_outstanding` until their tombstones are (lines 590-611);
   - **step 2:** publish, each message carrying `__delay.released-from` (added at line 726 for a topic, line 712 for an exchange), except those found in step 0 (lines 613-622);
   - **step 3:** a released tombstone per message plus an "intent done" tombstone (lines 624-637). Then clear `_outstanding`, remove from the index, remember the outcome in `_recent`, and write the RELEASED audit row (lines 638-653).
9. **Delivery.** The record is now in `shipments`. The consumer group's next `Poll` (`Groups/GroupRuntime.cs:241`) reads it (`Fill`, line 800) and leases it. The test asserts it arrives at tick 100, not 99, exactly once, also after a restart at tick 50 (`ScheduledDeliveryTests.cs:53-91`).

After a restart, `EnsureStartedAsync` (`MessageScheduler.cs:167`) runs `RebuildAsync` (line 233): it reads `__delay` from the start, rebuilds the index, settles interrupted releases by looking for the marker (`FindMarkerAsync`, line 308, called at line 273), writes missing audit rows (line 301), then arms the timer (lines 188-189). `SchedulerStartupService` (`Scheduling/SchedulerStartupService.cs:11`) calls it at app start.

#### Flow 2: one expiry

Example: a queue with a 10-minute TTL; a message published with its own 2-minute TTL (the `ttl` demo, `demos/Crossdock.Messaging.Demo/Scenarios/SchedulingScenarios.cs:294-357`).

1. **Stamp on the stored message.** `ExchangeBroker.PublishCoreAsync` (`Exchanges/ExchangeBroker.cs:465`) stamps the exchange-log message with `__ttl.expires-at` = now + the message's TTL (lines 496-507).
2. **Stamp on the pointer.** Each queue pointer is appended with `PointerExpiry(message)` (line 536, defined at 579): no TTL of its own, but a cap (`NotAfterMs`) at the message's expiry. `TopicLog.PublishAsync` (`Broker/TopicLog.cs:154`) computes `ExpiryStamp.ExpiresAt(now, topicTtl)` (line 165; `Scheduling/ReservedHeaders.cs:115-125`): the queue topic's TTL from now, capped by the message's expiry. The shorter wins. It adds the header to every record (lines 165-172).
3. **Buffer.** The group's `Fill` reads the pointer and `Pend` reads the lane and expiry once (`Groups/GroupRuntime.cs:1074-1080`).
4. **Check.** When the group would deliver, `NextReady` (line 993) takes the next key and checks its head message: `TimeToLive.IsExpired(expiresAt, now)` (line 1021; `Scheduling/TimeToLive.cs:30`: expired when `now >= expiry`).
5. **Expire** (line 1087): the message leaves its key's queue, is added to `KeylessPending` with a stored cause `FailureKind.Expired` and attempts = pending attempts + 1 (lines 1096-1097). The key is made ready again at once (line 1100), so its next message is not held up. The loop then looks at the next key (line 1024).
6. **Dead-letter.** After the poll, `StartPump` (line 1125) runs `PumpDeadLettersAsync` (`Groups/GroupRuntime.DeadLetters.cs:467`), which appends the letter with reason `EXPIRED` (`Groups/DeadLetters/DeadLetterFormat.cs:67,73`). In `__consumer_offsets` the cause byte is 3 (`Groups/Offsets/OffsetRecord.cs:408,492`).

Tests: `tests/Crossdock.Messaging.Tests/Scheduling/TtlTests.cs` (12 tests, lines 53-280).

#### Flow 3: one lane decision

Example: queue `picks` declared with `Lanes: LaneWeights.Default` (4:2:1), a backlog in every lane (`Scheduling/PriorityTests.cs:76`).

1. **Lane on the pointer.** A publish names its lane (`PublishToExchange.Lane`). `ExchangeBroker.Pointer` (`Exchanges/ExchangeBroker.cs:565-576`) writes `__lane` on the pointer only when the queue has lanes and the lane is not normal.
2. **The cycle.** When the queue is opened, `QueueState.Lanes` builds a `LaneCycle` from the weights (`Exchanges/ExchangeBroker.cs:20`). `LaneCycle.Build` (`Groups/Priority/LaneScheduler.cs:92-113`) runs smooth weighted round robin for one period: for 4:2:1 it gives H N H L H N H (test `Groups/LaneSchedulerTests.cs:11`).
3. **Scheduler per partition.** On each poll, `RefreshLanes` (`Groups/GroupRuntime.cs:1038`) gives the partition a `LaneScheduler` over that cycle, or none for a topic or a queue without lanes. A new scheduler is made only when the cycle object changes (line 1043), for example after `ChangeQueue` sets new weights.
4. **Ready lists.** Each partition has one ready list per lane (`PartitionState.Ready`, line 1200). `MakeReady` (line 979) puts a key in the lane of its **head** message, so a later high message never overtakes the key's earlier normal one (test `PriorityTests.cs:149`).
5. **Pick.** `NextReady` (line 993) builds the set of lanes with a ready key (lines 1000-1005) and calls `LaneScheduler.Next(ready)` (`LaneScheduler.cs:156`). `Next` walks the cycle from the cursor and takes the first slot whose lane is ready, then moves the cursor past that slot (lines 161-169).
6. **Deliver** from the front of the picked lane's list (lines 1009-1033), unless the head message expired or was cancelled (MSG 8) (Flow 2).

### 2. Designs and why

Each design below was approved by the user on 2026-12-07, or was a build-agent choice listed for review in the proof (see the proof's Decisions table).

#### The delay log and the 3-step release

- **Problem:** a scheduled message must survive a restart and be published to its target once, at or after its time.
- **Design:** the message waits in a hidden compacted topic `__delay`, keyed by schedule id (`DelayFormat.cs:70-96`). The in-memory `DueIndex` is rebuilt from it at startup (`MessageScheduler.cs:233-305`). A release has three durable steps (`MessageScheduler.cs:30-46`):
  1. an intent per message, with where each target partition ends now;
  2. the publish, with the `__delay.released-from` marker (delay partition id and offset, 24 bytes, `DelayFormat.cs:292-298`);
  3. the released tombstone and the intent-done tombstone.
- **Why it works after a crash:** if a crash hits between steps 1 and 3, startup has an intent with no "intent done". It scans the target only from the recorded ends for the marker (`FindMarkerAsync`, `MessageScheduler.cs:308-327`, called at line 273). Found: it was published, so only the tombstone is written. Not found: the message is still waiting and is released again. Kill tests prove both paths with real process kills (`Process.Kill`) at each step (`tests/Crossdock.Messaging.Tests/Scheduling/SchedulingKillTests.cs:30-58`).
- **Why it works on an in-process retry:** if a release throws after step 1 (an `IOException`, `InvalidOperationException`, `LogCorruptionException` or `DbUpdateException`, caught at `MessageScheduler.cs:499`; the retry is armed 1 s later at line 502), the intents it wrote stay in `_outstanding` (line 90, filled at line 609, cleared at line 640 once the tombstones are written). The retry runs the same `FindMarkerAsync` for each of them before publishing (lines 571-588): found, only the tombstones are written; not found, it is published again. A cancel in between does the same search (lines 384-392): found, it is refused with `AlreadyReleased`; not found, the cancel also writes the intent-done tombstone. `_outstanding` is in memory only: after a crash, startup recovery covers the same intents from the log. Tests, all in `tests/Crossdock.Messaging.Tests/Scheduling/ReleaseRetryTests.cs`, each throwing an `IOException` once at a probe point (lines 111-137):
  - after the publish, before the tombstones (`ReleasePublished`): published once, found by its marker (line 45);
  - before the second of two exchange publishes in a batch that also holds a topic message (`ReleaseExchangePublishing`): each of the three published once, two found by their markers (line 65);
  - after the intent, before any publish (`ReleaseIntended`), then a cancel: the cancel wins and nothing is published (line 91).
- **Why the intent has its own key:** the intent key is the schedule id plus one byte `0x01` (`DelayFormat.cs:142-148`). Compaction keeps the latest record per key, so the intent and the schedule record do not replace each other.
- **Why compacted, with no retention:** a waiting message must never age out (`MessageScheduler.cs:61-68`). Compaction removes released and cancelled messages through their tombstones.
- **Alternatives rejected (proof, Decisions):** keep the message in the target log and skip it until due; a database table; one delay topic per target.
- **Trade-off:** startup reads the whole delay log. The benchmark measured 1,099 ms for 100,000 waiting messages in one run (proof, Benchmarks).
- **Limits to know:**
  - "once" means published to the target once, not delivered to a consumer once.
  - The retry tests inject the failure through `ISchedulingProbe`; none fails a write inside the storage engine.
  - A failure while the intents themselves are written puts nothing in `_outstanding` (it is filled only after the append, lines 607-609). Nothing was published yet (step 2 comes after), so the retry writes new intents for those messages.

#### Outcome audit

- **Problem:** after a message ends, its tombstone is compacted away, but `CancelScheduled` must still answer `AlreadyReleased`, `AlreadyCancelled` or `Unknown` correctly.
- **Design:** every schedule id gets at most one row per action code in `messaging_schedule_actions`: SCHEDULED, then RELEASED or CANCELLED (unique index, `Data/MessagingDbContext.cs:1129`). Cancel reads them when the id is not in the index (`EndedAsync`, `MessageScheduler.cs:440-476`, called at line 375).
- **Off the hot path:** rows go through an unbounded `Channel` to one background writer, batched, one `SaveChanges` per actor (`Scheduling/ScheduleAudit.cs:43-174`).
- **The gap between log and row:** an outcome is kept in `_recent` until its row is written (`MessageScheduler.cs:394, 404` for a cancel; `642, 651-652` for a release), so cancel answers right in that window.
- **After a crash:** every outcome tombstone carries what the audit needs (`DelayFormat.cs:200-215`), so startup writes any missing rows (`MessageScheduler.cs:289-301`). `SaveAsync` skips rows that exist (`ScheduleAudit.cs:129-138`), so writing twice adds nothing. Test: `ScheduledDeliveryTests.cs:408`.
- **Alternatives rejected:** outcomes in memory only (rebuilt from the log); keeping tombstones forever.

#### Reserved headers

- **Problem:** the expiry, the lane and the release marker must travel with the record, and producers must not forge them.
- **Design:** `__ttl.expires-at` (int64 Unix ms), `__lane` (1 byte) and `__delay.*` (`Scheduling/ReservedHeaders.cs:7-27`). Every producer entry point refuses these prefixes: `MessageBroker.PublishAsync` (`Broker/MessageBroker.cs:114`), `ExchangeBroker.PublishAsync` (`Exchanges/ExchangeBroker.cs:454-458`) and `SchedulingCommands` (`SchedulingCommands.cs:21`). The broker's own path `PublishCoreAsync` skips the check so it can add the marker (`ExchangeBroker.cs:465`). Test: `TtlTests.cs:280`.
- **When a header appears twice, the last one counts** (`ReservedHeaders.cs:69-78, 83-92`).
- **Alternative rejected:** a new pointer format version 2.

#### The lane cursor over a precomputed smooth weighted round robin cycle

- **Smooth weighted round robin (SWRR)** is nginx's algorithm. On each pick, add each peer's weight to its current weight, take the peer with the largest current weight, and subtract the total from it [S10, S11]. `LaneCycle.Build` runs exactly this for one period (`LaneScheduler.cs:98-110`). Ties keep the higher-priority lane (`>` not `>=`, line 104).
- **Why plain SWRR was not enough:** in a queue, lanes empty and refill. Plain SWRR over only the ready lanes changes its state in ways that let low wait longer. Low can wait 8 deliveries (proof, choice 10; comment at `LaneScheduler.cs:130-133`). `LaneFairnessReferenceTests` shows it (`tests/Crossdock.Messaging.Tests/Scheduling/ReleaseRetryTests.cs:171-252`): a reference model of plain SWRR over the ready lanes (lines 177-198), on a fixed 11-step sequence where low is ready at every step, picks `HHLHNHHHNNH`, so low waits 8; `LaneScheduler` on the same sequence picks `HHLHNHHHLHN` and keeps low within 6 (line 217). A second test keeps `LaneScheduler` within 6 over 100,000 random picks (line 235).
- **The design:** precompute one period (7 slots for 4:2:1). A cursor walks it. Each pick takes the first slot at or after the cursor whose lane is ready, and moves the cursor past it (`LaneScheduler.cs:156-173`). Empty lanes are skipped, so no delivery waits for an empty lane.
- **The bound, and its proof:** a ready lane's slot is never skipped, and each pick moves the cursor at least one slot. So in any `W` consecutive picks (`W` = total weight) the cursor passes a whole period, and a lane ready the whole time gets at least its weight (`LaneScheduler.cs:122-129`). That argument holds for any weights. The **test** proves it for 4:2:1 only, exhaustively: 7 cursor positions × 7^7 sequences of ready sets = 5,764,801 windows (`tests/Crossdock.Messaging.Tests/Groups/LaneSchedulerTests.cs:63-100`). The cursor is the scheduler's only state (`LaneScheduler.cs:138-139`), which is why checking every cursor position covers every window.
- **Alternatives rejected:** 1 to 10 lanes; strict priority with aging.
- **Trade-off:** the cursor is in memory only and starts at high after a restart (proof, choice 6). Weights are limited to 1-100 each, so a cycle has at most 300 slots (`LaneScheduler.cs:35-36`).

#### Per-lane read-ahead

- **Problem:** the group buffers at most 10,000 messages per partition (`GroupRuntime.cs:78`). With one shared limit, a deep low backlog read first could fill the buffer and hide high messages behind it in the log.
- **Design:** with lanes, reading goes on while any lane is under 10,000, up to 30,000 in all (`CanReadAhead`, `GroupRuntime.cs:1052-1065`; counts kept by `AddBuffered`, line 1067).
- **Alternative rejected:** separate lane logs.
- **Trade-off:** up to three times the buffer memory for a queue with lanes. Benchmark, one run: a queue drain was 439,949 msg/s with lanes and 453,096 without (proof, Benchmarks), about 3% slower.

#### BrokerIds

- **Problem:** ids must follow the broker's clock (so the fake clock drives them) and must sort in creation order. On a fake clock many ids share one millisecond. .NET's `Guid.CreateVersion7` fills `rand_a` with random data [S14], so ids in the same millisecond have no defined order.
- **Design:** `BrokerIds.New` (`Broker/BrokerIds.cs:23-53`) keeps the last millisecond and a 12-bit counter under a lock. Same or earlier millisecond: reuse the last one and count up. After 4,096 ids in one millisecond, move the timestamp on by 1 and reset the counter (lines 30-38). It writes the counter into `rand_a` (bytes 6-7, keeping version 7, lines 50-51).
- **Standard:** this is RFC 9562's "Fixed Bit-Length Dedicated Counter (Method 1)", using `rand_a` as the counter; on rollover RFC 9562 allows implementations to "increment the timestamp ahead of the actual time and reinitialize the counter" [S12].
- **Test:** `BrokerIdsTests` (`tests/Crossdock.Messaging.Tests/Scheduling/ReleaseRetryTests.cs:145`) makes 5,000 ids in one fake millisecond (more than the 4,096 the counter holds), then 10 more one millisecond later. Each id sorts after the one before, by `Guid.CompareTo` and as text, and each is version 7. Other tests rely on the order too, for example the audit helper sorts by action id (`tests/Crossdock.Messaging.Tests/Scheduling/SchedulingTestKit.cs:82`).

#### The clock guard

- **Problem:** one direct read of the real clock would make a fake-clock test depend on real time.
- **Design:** `ClockGuardTests` (`tests/Crossdock.Messaging.Tests/ClockGuardTests.cs`) scans every `.cs` file of the module, comments stripped, and fails on `DateTime.UtcNow`, `Stopwatch`, `Thread.Sleep`, `Task.Delay` or `PeriodicTimer` without a `TimeProvider`, `Guid.NewGuid`, and more (lines 103-133). Only `MessagingModule.cs` may name `TimeProvider.System` (line 114) and only `BrokerIds.cs` may call `Guid.CreateVersion7` (line 105). 32 test cases, including one per forbidden pattern to show it is caught (lines 35-59).
- **What it is:** a text scan, not a compiler analysis. It fails `dotnet test` (and so CI's **Build and test** check), not `dotnet build`.

### 3. Stack concepts

| Concept | Where the code uses it | What it is, from the official docs |
| -- | -- | -- |
| `TimeProvider` | Injected into the scheduler, groups, logs (`MessageScheduler.cs:75`) | An abstraction of time added in .NET 8: "The new TimeProvider class and ITimer interface add time abstraction functionality, which allows you to mock time in test scenarios" [S4]. Members used: `GetUtcNow()`, `GetTimestamp()`, `GetElapsedTime`, `CreateTimer` [S5]. |
| `TimeProvider.System` and `TryAddSingleton` | `MessagingModule.cs:84` | `TimeProvider.System` is the real clock [S5]. `TryAddSingleton` adds a service only "if the service type hasn't already been registered" [S17], so a test or the planned simulation registers its own clock first (`tests/.../MessagingTestHost.cs:67-71`). |
| `ITimer` | `DueTimer` (`Scheduling/DueTimer.cs:22, 44`) | Returned by `TimeProvider.CreateTimer`; `Change(dueTime, period)` "Changes the start time and the interval between method invocations for a timer" [S5]. `Timeout.InfiniteTimeSpan` as the period makes it one-shot. |
| `FakeTimeProvider` | The MSG 7 broker tests' clock (`SchedulingTestKit.cs:7, 33-37`; `MessagingTestHost.cs:67-71`) | From `Microsoft.Extensions.TimeProvider.Testing` (allowed by rule 12). "Represents a synthetic time provider that can be used to enable deterministic behavior in tests"; "Advancing time affects the timers created from this provider" [S7]. |
| `Task.Delay(TimeSpan, TimeProvider, …)`, `PeriodicTimer(TimeSpan, TimeProvider)` | Poll loop `Groups/GroupMember.cs:47`; hosted services, e.g. `Storage/LogCleanerService.cs:31` | .NET 8+ overloads that measure time on the given provider [S6, S18]. |
| UUIDv7, RFC 9562 | `Broker/BrokerIds.cs` | RFC 9562 (May 2024, obsoletes RFC 4122): 48-bit Unix ms timestamp, 4-bit version 7, 12-bit `rand_a`, 2-bit variant, 62-bit `rand_b` [S12]. `Guid.CreateVersion7(DateTimeOffset)` is .NET 9+ [S14]. |
| `Guid(ReadOnlySpan<byte>, bigEndian: true)` and `TryWriteBytes(..., bigEndian: true, ...)` | `BrokerIds.cs:49-52`, `DelayFormat.cs:227, 349-354` | The constructor reads 16 bytes as big-endian when `bigEndian` is `true` (.NET 8+) [S22]. The ids are written in RFC byte order (big-endian) on disk; see the format comment `DelayFormat.cs:93-95`. |
| `IHostedService`, `BackgroundService` | `SchedulerStartupService` is an `IHostedService`; `LogCleanerService`, `AutoscalerService`, `GroupCoordinatorService` are `BackgroundService`s | Hosted services start in registration order unless `ServicesStartConcurrently` is set (the repo does not set it), and "no further services are started until `StartAsync` runs to completion" [S8]. So `SchedulerStartupService`, registered after the migrator and `ExchangeStartupService` (`MessagingModule.cs:133-135`), starts after them. |
| `SemaphoreSlim` as an async lock | `_gate`, `_startLock`, `_wake` (`MessageScheduler.cs:80-82`) | Used because the release awaits I/O while holding the gate. A C# `lock` cannot hold across `await`; the `Lock` docs say to "ensure that there is no await between the enter and exit" [S19]. |
| `System.Threading.Lock` | `DueTimer._lock`, `BrokerIds.Gate` | .NET 9+ type for mutual exclusion, used with the C# `lock` keyword [S19]. Both uses hold it only for synchronous code. |
| `Channel<T>` | `ScheduleAudit` (`ScheduleAudit.cs:49-50, 94-118`) | A producer/consumer FIFO; an unbounded channel always accepts writes; `SingleReader = true` promises one reader [S16]. |
| `SortedSet<T>` | `DueIndex._byDue` (`DueIndex.cs:11`) | "A collection of objects that is maintained in sorted order"; duplicates are not allowed [S20]. The key `(DueMs, Sequence)` makes each entry unique and keeps same-tick entries in the order added. |
| `fsync` / `Flush(flushToDisk: true)` | `Storage/MappedFile.cs:95` | `FileStream.Flush(true)` "causes any buffered data to be written to the file, and also clears all intermediate file buffers" [S15]; POSIX `fsync` asks for all data to reach the storage device [S15]. |
| EF Core one-to-one, PK to PK | Subtype tables, e.g. `ScheduledMessage` (`Data/MessagingDbContext.cs:1138-1150`, the relationship at line 1142) | The dependent's primary key is also its foreign key [S13a]. **Note:** this is not EF Core TPT inheritance. TPT maps a class hierarchy to tables [S13]; here the subtypes are separate entity classes with `HasOne<ScheduleAction>().WithOne().HasForeignKey<ScheduledMessage>(e => e.ActionId)`. |
| EF Core `HasData` | Reference codes (`MessagingDbContext.cs:479-482, 1103, 1116`) | Model managed data: when a migration is added, EF Core turns `HasData` changes into `InsertData`, `UpdateData` and `DeleteData` operations [S13b]. That is how SCHEDULED, RELEASED, CANCELLED and `EXPIRED` reach the tables without hand-written SQL (rule 6). |
| `[LoggerMessage]` | `MessageScheduler.cs:868-887` | Compile-time logging source generation on `partial` methods [S21]. |
| SQLite query plans | `tests/Crossdock.Messaging.Tests/QueryPlanTests.cs` | The test runs `EXPLAIN QUERY PLAN` on each recorded statement (lines 344-347) and fails on a table `SCAN` (lines 21, 331-338). |

### 4. Change it yourself

For each change: run `dotnet build`, then `dotnet test tests/Crossdock.Messaging.Tests`, then the whole `dotnet test`.

#### A. Change the default weights (for example 3:2:1)

1. Edit `LaneWeights.Default` (`Groups/Priority/LaneScheduler.cs:38`).
2. Tests that fail with 3:2:1 (checked for this guide by running the full `tests/Crossdock.Messaging.Tests` project on a scratch copy: 6 of 498 failed because of the change), and why:
   - `LaneSchedulerTests.cs:11` expects H N H L H N H;
   - `LaneSchedulerTests.cs:36, 64` use 7-wide windows of 4 high, 2 normal, 1 low;
   - `PriorityTests.cs:76` and `235` expect `HNHLHNH` (lines 86, 245);
   - `LaneFairnessReferenceTests` (`ReleaseRetryTests.cs:217`) expects the exact pick strings for 4:2:1.
   `LaneSchedulerTests.cs:103` ("at most 6") still passes: the 3:2:1 cycle is H N H L N H, and low waits at most 5. Update the failing tests with the new cycle (run `LaneCycle.Build` by hand: add weights, pick the largest, subtract the total).
3. Demo: `PriorityScenario` (`SchedulingScenarios.cs:364`, which declares the queue with `LaneWeights.Default` at lines 380-382) and its test `tests/Crossdock.Messaging.Demo.Tests/SchedulingScenarioTests.cs`.
4. Docs: the wiki Architecture page and this guide say 4:2:1.
5. Risk: `DeclareQueue` stores the weights the caller passes (`Exchanges/ExchangeCommands.cs:150-151`); `Lanes: null` means no lanes, not the default. So existing queues keep their stored weights in `messaging_queue_lanes`; only code that passes `LaneWeights.Default` (tests, the demo, the benchmarks) sees the change. Search for `LaneWeights.Default` before you change it.

#### B. Add a 4th lane (for example "bulk")

1. `PriorityLane` (`LaneScheduler.cs:4-9`): add `Bulk = 3`. `LaneSet` (lines 12-20): add the flag and include it in `All`.
2. `LaneWeights` (line 33): a 4th weight; update `Total`, `Of`, `Validate`.
3. The 3s that are hard-coded: `PartitionState.Ready` (`GroupRuntime.cs:1200`, three lists), `BufferedByLane` (line 1203), `ReservedHeaders.LaneOf` and `DelayFormat.DecodeSchedule` accept only `<= Low` (`ReservedHeaders.cs:87`, `DelayFormat.cs:246`).
4. Data: `QueueLanes` gets a 4th weight column (`Data/Entities/SchedulingEntities.cs:19-28`), the check constraint and FD (`MessagingDbContext.cs:1085-1094`), `ExchangeRegistry.WithLanesAsync` and `ExchangeCommands` (lines 150-151, 221-225). Add a migration (`dotnet ef migrations add`), with no SQL in it (rule 6).
5. Format: `__lane` value 3 is new. Rule 14 ("formats are forever") means the wiki's Messaging-Storage-Format page must say it before it is written, and old files never hold 3.
6. Tests: the exhaustive test grows to 15 non-empty ready sets: 15^W × W windows. For weights 4:2:1:1 (W = 8) that is 8 × 15^8 ≈ 2.05 × 10^10, too many for a unit test. You would need a different proof method (for example checking every state of the cursor, which is only W states, with a smarter search). Ask before choosing.
7. Risk: this is a design change: it needs a ticket and the user's approval.

#### C. A maximum delay

1. Add the limit in `SchedulingCommands.HandleAsync` after the due time is computed (`SchedulingCommands.cs:69-75`): if `dueMs - now` is above the limit, return a new error code.
2. Add the code to `SchedulingErrorCode` (`SchedulingModel.cs:80-111`) and to the wiki Architecture list of errors.
3. Decide (ask the user): a fixed constant, or a setting like `Messaging:Delay:Partitions` (`MessagingModule.cs:41, 167-174`).
4. Tests: add one in `ScheduledDeliveryTests.cs` next to the refusals test (line 308). Check that no existing test schedules beyond the limit (the kill tests schedule 1 day ahead, `SchedulingKillTests.cs:156`).
5. Risk: the proof records "no maximum delay" as an approved decision. Changing it needs approval.

#### D. A per-batch expiry check (the Open item)

1. Today `Pend` reads `__ttl.expires-at` for every buffered record (`GroupRuntime.cs:1074-1080`) and `NextReady` checks each head (line 1021).
2. Idea from the proof's Open items: keep a per-batch minimum expiry, and skip the per-message check when `now` is below it.
3. Where: `Fill` (line 796) sees one read batch at a time; you would store the minimum on the buffered entries or on the partition.
4. Tests to keep green: all 12 in `TtlTests.cs`, especially retries (line 140) and parked keys (line 174), where messages come back through `Requeue` (line 942) and `Pend` again.
5. Measure: `dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- scheduling`, compare the row "topic where every message has an expiry (none expired)".
6. Risk: the cause of today's 42% gap was not profiled. Profile first, so you fix the real cost.

#### E. The in-process retry searches for markers (done)

1. A release that throws is retried by `RunAsync` (`MessageScheduler.cs:499-502`); the intents written by the failed attempt are kept in `_outstanding` (line 90).
2. On the retry, `ReleaseBatchAsync` calls `FindMarkerAsync` (line 308) for each before publishing again (lines 571-588).
3. Tests: `ReleaseRetryTests` (`tests/Crossdock.Messaging.Tests/Scheduling/ReleaseRetryTests.cs:45, 65, 91`), with a probe that throws once at `ISchedulingProbe.ReleasePublished`, `ReleaseExchangePublishing` or `ReleaseIntended` (`Scheduling/SchedulingProbe.cs:10, 16, 19`).
4. To change it: keep the order "intent, publish, tombstone", and keep `_outstanding` under the gate (its comment, lines 86-90). Run `ReleaseRetryTests` and `SchedulingKillTests`.

### 5. Explain it

#### 2-minute version

Crossdock has its own message broker, written from scratch in C#. MSG 7 taught it about time.

First, one clock. Every time decision in the broker asks .NET's `TimeProvider` for the time. In production that is the real clock. In tests it is a fake clock where one tick is one minute, so a test can jump to tick 100 instantly. A guard test fails if any broker code reads the real clock.

Second, delayed messages. You can say "deliver at tick 100". The message waits in a hidden log on disk, flushed before you get an answer. A timer wakes at tick 100 and releases it in three steps: write an intent, publish with a marker, write a tombstone. If the process dies in between, startup looks for the marker in the target. If a step fails with an error while the broker keeps running, the retry looks for it the same way. So the message is published to its target once. You can cancel before it is due, and an audit table says who scheduled and who cancelled.

Third, TTL. A message, a queue or a topic can set a time to live; the shorter wins. The broker stamps the expiry from its own clock. When a consumer group would deliver an expired message, it sends it to the dead-letter queue with reason EXPIRED instead.

Fourth, priority. A queue can have high, normal and low lanes, weighted 4:2:1. With all lanes busy, every 7 deliveries are 4 high, 2 normal and 1 low, and a test checks all 5,764,801 possible windows to prove a ready low lane is never skipped for more than 6 deliveries.

#### 10-minute version

1. **Why a clock abstraction.** Scheduling, TTL, leases and retries all compare times. If code reads `DateTime.UtcNow`, a test of "delivered at tick 100" needs to wait real time and is flaky. .NET 8's `TimeProvider` [S4] lets the app inject the clock. The module registers the real clock only as a default (`MessagingModule.cs:82`, `TryAddSingleton` [S17]); tests register a `FakeTimeProvider` [S7] first. Timers come from the same provider (`DueTimer`, `PartitionLog`'s flush timer at `Storage/PartitionLog.cs:277-280`), so advancing the fake clock fires them. `ClockGuardTests` keeps it that way.
2. **The delay log.** Show the record table (`DelayFormat.cs:73-92`). Explain: keyed by schedule id, compacted, fsynced before the acknowledgement, never aged out. The in-memory index (`DueIndex`) is a sorted set by (due time, sequence), so same-tick messages go out in scheduling order (test `ScheduledDeliveryTests.cs:171`).
3. **The release protocol.** Walk the three steps and the two crash cases (killed after the intent: not published, released again; killed after the publish: marker found, only the tombstone written). Mention the kill tests use real process kills (`SchedulingKillTests.cs:30-58`). The same marker search runs on an in-process retry after a caught error (`MessageScheduler.cs:571-588`; `ReleaseRetryTests`).
4. **Exchanges.** A delayed message for an exchange is routed when it is due, with the bindings that exist then (test `ScheduledDeliveryTests.cs:214`). A queue target is published through the default exchange.
5. **Audit and cancel.** One row per action, unique per (schedule id, action). Cancel answers from the index, then from memory, then from the table. Startup rewrites lost rows from the tombstones, and the writer skips existing rows.
6. **TTL.** Three places to set it; the shorter wins (`TimeToLive.Effective`, `TimeToLive.cs:11-18`). The expiry is absolute and stamped by the broker at append time, so a producer timestamp cannot change it (test `TtlTests.cs:119`). A delayed message's TTL starts at its release, because the stamp happens at the release append. Expiry is checked whenever the group would deliver, including after retries and after a parked key is released. An expired message does not park its key. A redrive ignores TTL. A plain reader still sees an expired record (test `TtlTests.cs:214`).
7. **Lanes.** Precomputed SWRR cycle plus a cursor. Explain why plain SWRR was not used (its state lets low wait 8 when lanes empty and refill; shown by `LaneFairnessReferenceTests`, which runs a reference model of it in the test project, `ReleaseRetryTests.cs:217`). The per-key rule: a key sits in the lane of its oldest message. Per-lane read-ahead so a low backlog cannot hide high messages.
8. **Data model.** Seven new tables, all BCNF, no nullable columns; optional facts in subtype tables (`messaging_topic_ttls`, `messaging_queue_lanes`, `messaging_schedule_release_failures`). The query-plan test proves no table scan for the new commands.
9. **Numbers (one run, noisy).** 10,000 messages due at once: released in 0.79 s to a topic, last one 763 ms late. Rebuild: about 11 µs per waiting message. Lanes: about 3% slower drain. TTL check: about 42% slower topic drain, cause not profiled.
10. **What I would do next.** Profile the TTL check; parallel release per target partition.

### 6. Q&A drill

1. **Q: Why not just use `DateTime.UtcNow` and `Task.Delay`?**
   A: Then tests would wait real time and could not jump to tick 100. With `TimeProvider`, production uses `TimeProvider.System` and tests use `FakeTimeProvider`, whose `Advance` fires due timers [S5, S7]. `ClockGuardTests` stops anyone reintroducing the real clock.

2. **Q: How do you guarantee a scheduled message is delivered once after a crash?**
   A: Three durable steps with a marker. Startup finds an intent without "intent done", scans the target from the recorded partition ends for `__delay.released-from`, and publishes again only if it is missing. Kill tests kill a real child process after the intent and after the publish, for a topic and a queue, and assert exactly one delivery (`SchedulingKillTests.cs:30-58`).

3. **Q: Is it exactly once end to end?**
   A: No. It is "published to the target once" across a crash and restart. Consumers still get at-least-once delivery from the group (leases can expire and redeliver). A release retried in the same process after a caught error searches for its markers the same way (`MessageScheduler.cs:571-588`). `ReleaseRetryTests` covers a failure after the publish and before the tombstones, and a batch that failed part-way through its publishes; both failures are injected through the probe.

4. **Q: Why store the intent's partition ends?**
   A: So recovery scans only what was appended after the intent, not the whole target (`MessageScheduler.cs:313-318`).

5. **Q: Why a separate audit table if the log has everything?**
   A: Tombstones are compacted away, so the log forgets ended messages. Cancel must still say AlreadyReleased or AlreadyCancelled. The table keeps the final outcome, and it gives a who-and-when audit (rule 7 change-logs it with the actor).

6. **Q: What happens if a message is due while the broker is down?**
   A: At startup it is in the rebuilt index with a due time in the past, so the timer is armed for a past time and fires at once (`DueTimer.ArmAt` uses `Math.Max(0, …)`, `DueTimer.cs:43`; test `SchedulingPrimitivesTests.cs:84`). It is delivered after its time, never before.

7. **Q: How is the TTL computed when the message, queue and topic all set one?**
   A: The shorter of the message's and the setting's TTL, added to the broker's append time (`TimeToLive.ExpiresAt`, `TimeToLive.cs:24-27`). For a queue, the pointer expiry is the queue TTL from now, capped by the stored message's own expiry (`ReservedHeaders.cs:115-125`). RabbitMQ does the same "lower value" rule for per-queue and per-message TTL [S2].

8. **Q: Why doesn't an expired message park its key like a poison message?**
   A: Expiry says nothing about the key's later messages; they may be fresh. Parking would block them for no reason. Approved decision; test `TtlTests.cs:158`.

9. **Q: Why lanes only on queues?**
   A: Approved decision (proof, Decisions). Topics are read in log order per partition by many groups; a queue's pointer can carry a lane, and its group picks across lanes.

10. **Q: Explain smooth weighted round robin.**
    A: Each lane has a current value. Each pick: add every lane's weight to its current value, pick the largest, subtract the total weight from the winner. For 4:2:1 one period is H N H L H N H. This is nginx's algorithm [S10, S11].

11. **Q: Why not run SWRR live on the ready lanes?**
    A: When lanes empty and refill, its state lets low wait 8 deliveries, more than the 6 the cycle allows. `LaneFairnessReferenceTests` shows it on a fixed sequence with a reference model of plain SWRR (`ReleaseRetryTests.cs:217`). The cursor over a precomputed period keeps the same order and makes the bound exact.

12. **Q: How did you prove the fairness bound?**
    A: The scheduler's only state is its cursor (7 values). The test runs every cursor position against every sequence of 7 non-empty ready sets: 7 × 7^7 = 5,764,801 windows, and checks each always-ready lane gets at least its weight (`LaneSchedulerTests.cs:63-100`). That is exhaustive for 4:2:1. For other weights the argument in the code comment applies, but only 4:2:1 is checked exhaustively.

13. **Q: Can priority break per-key order?**
    A: No. A key waits in the lane of its oldest unfinished message (`MakeReady`, `GroupRuntime.cs:979-985`). Test: a key's high message waits behind its earlier normal one (`PriorityTests.cs:149`).

14. **Q: Why your own UUIDv7 generator instead of `Guid.CreateVersion7`?**
    A: `CreateVersion7` fills `rand_a` with random data [S14], so ids made in the same millisecond have no order, and on a fake clock that does not move, many are. `BrokerIds` uses `rand_a` as a counter, as RFC 9562 Method 1 describes [S12].

15. **Q: How does Kafka or RabbitMQ do delays?**
    A: Kafka has no delayed delivery in its documented features; KIP-1277 proposes it and is "Under Discussion" [S1]. RabbitMQ 4.4 added delayed delivery on quorum queues with `x-opt-delivery-time`, "No plugin or queue argument is required" [S3]. There is also a delayed-message-exchange plugin; its repository is archived, and "Team RabbitMQ no longer maintains this project" [S3b].

### 7. Glossary

| Term | Meaning |
| -- | -- |
| Tick | In the MSG 7 tests and demos, one minute of fake-clock time (`SchedulingTestKit.cs:19`). |
| `TimeProvider` | .NET's injectable clock and timer factory [S5]. |
| Fake clock | `FakeTimeProvider` [S7] in tests; `DemoClock` (a `TimeProvider` subclass, `demos/.../Scenarios/AutoscaleScenario.cs:35`) in demos. |
| Schedule id | The UUIDv7 a schedule returns; the delay-log key. |
| Delay log | The hidden compacted topic `__delay` where scheduled messages wait. |
| Due time | When a scheduled message may be released, in Unix ms. |
| Time index | `DueIndex`: the in-memory sorted set of waiting messages by due time. |
| Release | Moving a due message from the delay log to its target, in three steps. |
| Intent | A delay-log record written before the publish, with the target's partition ends. |
| Release marker | The `__delay.released-from` header (24 bytes) on a released message. |
| Tombstone | A record with a null value; compaction removes the key's earlier records. |
| Compaction | Keeping only the latest record per key (Kafka's model [S9]; the broker's own cleaner here). |
| Outcome | RELEASED or CANCELLED, with actor and time. |
| Release failure | A RELEASED outcome whose target was gone or routed nowhere. |
| TTL | Time to live: how long a message may wait before it expires. |
| Expiry | The absolute time (`__ttl.expires-at`) at which a message counts as expired (`now >= expiry`). |
| EXPIRED | The dead-letter reason code for an expired message; cause byte 3. |
| Dead-letter queue (DLQ) | A hidden topic per group and source where given-up messages go (MSG 5). |
| Redrive | Sending a dead letter back to be processed; ignores TTL. |
| Park | Holding a key's later messages after its message was given up (MSG 5). Expiry never parks. |
| Lane | One of high, normal, low on a queue with lanes. |
| Weight | How many slots a lane gets per cycle (1-100). |
| Cycle / period | The precomputed lane order, `Total` slots long. |
| Cursor | The slot the next pick starts from. |
| SWRR | Smooth weighted round robin, nginx's weighted selection [S10]. |
| Starvation | A ready item never being served because others always win. |
| Work-conserving | Never waiting for an empty lane while another lane has work. |
| Read-ahead | How many messages a group buffers per partition (10,000 per lane with lanes). |
| Reserved header | A header prefix only the broker may write: `__ttl.`, `__lane`, `__delay.`. |
| Pointer | A queue record that points at a message stored once in an exchange log (MSG 3). |
| Default exchange | The exchange that routes to a queue by the queue's name. |
| Kill test | A test that kills a real child process at a named point and restarts on its files. |
| Probe | `ISchedulingProbe`: named points between the durable steps of a release or a cancel (`SchedulingProbe.cs:7-25`). The kill tests stop the child there; `ReleaseRetryTests` throw an I/O error there. |
| BCNF | Every determinant is a candidate key (rule 5). |
| Subtype table | A table holding an optional fact, keyed by its parent's key, instead of a nullable column. |

### 8. Exercises (with answers)

1. **Read:** in `LaneCycle.Build`, compute the cycle for weights 1:1:1 by hand.
   *Answer:* H N L. Each step all three add 1; ties go to the earlier (higher) lane; the winner subtracts 3. Check with `LaneSchedulerTests.cs:25` (`[InlineData(1, 1, 1)]` asserts each lane has exactly one slot).

2. **Read:** in `LaneScheduler.Next`, from a fresh scheduler, what are the picks for ready sets `Low`, then `Normal | Low`?
   *Answer:* Low (slot 3), then Normal (slot 5, the cursor is at 4 and slot 4 is High, not ready). This is `LaneSchedulerTests.cs:50-56`.

3. **Run:** `dotnet test tests/Crossdock.Messaging.Tests --filter "FullyQualifiedName~LaneSchedulerTests"`. Then change `>` to `>=` at `LaneScheduler.cs:104`. Which test fails?
   *Answer:* not the 4:2:1 test: for 4:2:1 no tie decides a slot, so the cycle stays H N H L H N H. `Each_lane_has_exactly_its_weight_of_slots` fails for `(1, 1, 1)` and `(100, 100, 100)`: ties now go to the lower-priority lane, so the cycle starts with low (1:1:1 becomes L N H), and line 32 expects high first when high's weight is the largest or tied. In the whole project, `PriorityTests.Weights_are_configurable_on_DeclareQueue_and_ChangeQueue_and_lanes_cannot_be_turned_on_or_off` fails too (`PriorityTests.cs:120` expects `HNLHNL`, gets `LNHLNH`). Checked for this guide by running the full `tests/Crossdock.Messaging.Tests` project on a scratch copy with the change: 3 of 498 tests failed, exactly these. Revert after.

4. **Run:** `dotnet run --project demos/Crossdock.Messaging.Demo -- schedule`. At what tick is the broker restarted, and how many messages wait after it?
   *Answer:* tick 50; 2 waiting, due at 75 and 100 (`SchedulingScenarios.cs:97, 134-142`).

5. **Change:** in `TimeToLive.IsExpired` (`TimeToLive.cs:30`), change `>=` to `>`. Which tests should fail?
   *Answer:* `The_expiry_is_the_broker_append_time_plus_the_ttl_and_expires_at_that_instant` (`SchedulingPrimitivesTests.cs:119`) and `The_expiry_counts_from_the_broker_append_time_not_the_producer_timestamp_and_now_at_the_expiry_is_expired` (`TtlTests.cs:119`) both assert expiry at the instant. Checked for this guide on a scratch copy: with the change, exactly these 2 of the project's 498 tests failed. Revert after.

6. **Change:** comment out the `if (dueMs >= _armedMs) return` part of `DueTimer.ArmAt` (keep the `_disposed` check). Which test should fail?
   *Answer:* `Only_an_earlier_due_time_moves_the_timer` (`SchedulingPrimitivesTests.cs:66`). Checked for this guide on a scratch copy: with the change, it was the only one of the project's 498 tests to fail. Revert after.

7. **Read:** why does `DelayFormat.Schedule` store an empty value plus `__delay.tombstone` when the message's value is null (`DelayFormat.cs:171-174`)?
   *Answer:* a null value in a compacted log is a tombstone, which would delete the waiting message. The header remembers the null so the release publishes null again (`DelayFormat.cs:241`).

8. **Read:** what does cancel return for a message that was released one moment ago, before its audit row is written?
   *Answer:* `AlreadyReleased`, from `_recent` (`MessageScheduler.cs:442-443, 642`).

9. **Read:** a queue has lanes; a producer publishes to it with `Lane = Normal`. Does the pointer carry `__lane`?
   *Answer:* no; only high or low are written (`ExchangeBroker.cs:567-570`). The stored exchange-log message does carry `__lane` (line 504-505).

10. **Measure:** run `dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- scheduling` and compare your "queue with 3 lanes" and "queue without lanes" rows (`SchedulingBenchmarks.cs:208`) with the proof's.
    *Answer:* there is no fixed answer: it is one real-time run and the numbers vary by machine. Report your machine (the report starts with BenchmarkDotNet's host environment info, `SchedulingBenchmarks.cs:39`).

### Sources

- [S1] Apache Kafka, KIP-1277 "Support Delayed Message in Kafka", Current state: Under Discussion. https://cwiki.apache.org/confluence/display/KAFKA/KIP-1277:+Support+Delayed+Message+in+Kafka
- [S2] RabbitMQ, Time-to-Live and Expiration: "When both a per-queue and a per-message TTL are specified, the lower value between the two will be chosen." https://www.rabbitmq.com/docs/ttl
- [S3] RabbitMQ, Quorum Queues, "Delayed Messages": "Starting with RabbitMQ 4.4, publishers can delay delivery of a message by setting `x-opt-delivery-time`… No plugin or queue argument is required." https://www.rabbitmq.com/docs/quorum-queues
- [S3b] rabbitmq-delayed-message-exchange README: archived, "Team RabbitMQ no longer maintains this project." https://github.com/rabbitmq/rabbitmq-delayed-message-exchange
- [S4] What's new in .NET 8 runtime, "Time abstraction". https://learn.microsoft.com/en-us/dotnet/core/whats-new/dotnet-8/runtime
- [S5] `TimeProvider` class and `ITimer`. https://learn.microsoft.com/en-us/dotnet/api/system.timeprovider ; https://learn.microsoft.com/en-us/dotnet/api/system.threading.itimer ; overview: https://learn.microsoft.com/en-us/dotnet/standard/datetime/timeprovider-overview
- [S6] `Task.Delay(TimeSpan, TimeProvider, CancellationToken)`. https://learn.microsoft.com/en-us/dotnet/api/system.threading.tasks.task.delay
- [S7] `FakeTimeProvider` and `Advance`. https://learn.microsoft.com/en-us/dotnet/api/microsoft.extensions.time.testing.faketimeprovider ; https://learn.microsoft.com/en-us/dotnet/api/microsoft.extensions.time.testing.faketimeprovider.advance
- [S8] Background tasks with hosted services in ASP.NET Core. https://learn.microsoft.com/en-us/aspnet/core/fundamentals/host/hosted-services
- [S9] Apache Kafka design, Log Compaction. https://kafka.apache.org/44/design/design/
- [S10] nginx source, `ngx_http_upstream_get_peer`. https://github.com/nginx/nginx/blob/master/src/http/ngx_http_upstream_round_robin.c
- [S11] nginx commit "Upstream: smooth weighted round-robin balancing." https://github.com/nginx/nginx/commit/52327e0627f49dbda1e8db695e63a4b0af4448b1
- [S12] RFC 9562, Universally Unique IDentifiers (UUIDs), May 2024, sections 5.7 and 6.2. https://www.rfc-editor.org/rfc/rfc9562
- [S13] EF Core inheritance (TPH, TPT, TPC). https://learn.microsoft.com/en-us/ef/core/modeling/inheritance
- [S13a] EF Core one-to-one relationships, "primary key to primary key relationship". https://learn.microsoft.com/en-us/ef/core/modeling/relationships/one-to-one
- [S13b] EF Core data seeding, "Model managed data". https://learn.microsoft.com/en-us/ef/core/modeling/data-seeding
- [S14] `Guid.CreateVersion7`: "This method seeds the rand_a and rand_b sub-fields with random data." https://learn.microsoft.com/en-us/dotnet/api/system.guid.createversion7
- [S15] `FileStream.Flush(Boolean)`: https://learn.microsoft.com/en-us/dotnet/api/system.io.filestream.flush ; POSIX `fsync`: https://pubs.opengroup.org/onlinepubs/9799919799/functions/fsync.html
- [S16] .NET Channels. https://learn.microsoft.com/en-us/dotnet/core/extensions/channels
- [S17] `TryAddSingleton`. https://learn.microsoft.com/en-us/dotnet/api/microsoft.extensions.dependencyinjection.extensions.servicecollectiondescriptorextensions.tryaddsingleton
- [S18] `PeriodicTimer(TimeSpan, TimeProvider)`. https://learn.microsoft.com/en-us/dotnet/api/system.threading.periodictimer.-ctor
- [S19] `System.Threading.Lock`. https://learn.microsoft.com/en-us/dotnet/api/system.threading.lock
- [S20] `SortedSet<T>`. https://learn.microsoft.com/en-us/dotnet/api/system.collections.generic.sortedset-1
- [S21] Compile-time logging source generation. https://learn.microsoft.com/en-us/dotnet/core/extensions/logging/source-generation
- [S22] `Guid(ReadOnlySpan<Byte>, Boolean)`: "by using the value represented by the specified read-only span of bytes and the specified endianness". https://learn.microsoft.com/en-us/dotnet/api/system.guid.-ctor

## MSG 8: request/reply

Ticket JAM-163. Proof of done: `docs/proof/JAM-163.md`. Line numbers are for the JAM-163 branch. External claims cite official sources, listed at the end of this chapter as [R1] to [R20].

### 1. Code map and flow

#### Where to start reading

| Read in this order | What it is |
| -- | -- |
| `src/Crossdock.Wire/Requests.cs` | What a caller sees: `IRequest<TReply>`, `RequestTarget` (Topic, Queue, Exchange), `SendOptions`, `RequestErrorCode`, `RequestError`, `IPendingRequest<TReply>` and `IRequester` (120 lines; namespace `Crossdock.Wire.Requests` since ARCH 2) |
| `src/Crossdock.Wire/IWireMessage.cs` | `IWireMessage` (static abstract `WireName` and `WireVersion`) and `[WireField(ordinal)]` |
| `RequestReply/RequestReplyBroker.cs` | The core (823 lines): startup, attach, send, cancel, reply, drain and the read position, the dead-letter reply, maintenance and inbox expiry. Its class comment (lines 33-52) is the design in one page. |
| `RequestReply/PendingReplies.cs` | One instance's waiting callers by correlation id, with one timer for all deadlines, and the memory of ended waits that classifies late replies |
| `RequestReply/RequesterInstance.cs` | One app instance's handle: its inbox, its pending table, its heartbeat |
| `RequestReply/Requester.cs` | `IRequester` for a scope (the caller's actor), and the mapping from a wait's end to `Result<TReply, RequestError>` |
| `RequestReply/IncomingRequest.cs` | The responder side: `RequestDeliveries.Open<TRequest>` and `IncomingRequest<TRequest>.ReplyAsync` |
| `RequestReply/RequestCancellations.cs`, `RequestReply/CancelLog.cs` | The cancel set and its log `__rpc.cancels` (the format is in the comment, `CancelLog.cs:15-32`) |
| `RequestReply/RpcHeaders.cs` | The `__rpc.` headers (table in the comment, lines 23-37) |
| `RequestReply/RequestReplyAudit.cs` | Writes the exception rows in the background, in batches; retries a failed batch with backoff and never drops one |
| `Groups/Offsets/OffsetRecord.cs`, `Groups/Offsets/OffsetsStore.cs` | Record type 5 of `__consumer_offsets`: an inbox's read position (`OffsetRecord.InboxReadType`, `OffsetsStore.InboxReadPositions`) |
| `RequestReply/WireMessages.cs`, `src/Crossdock.Infrastructure/Wire/` | The codec: the adapter that reads the Wire declarations, and the codec itself (`WireSchema.cs`, `WireValueCodecs.cs`, `WireBuffers.cs`) |
| `Groups/GroupRuntime.cs:1027-1031, 1108-1123`; `Groups/GroupRuntime.DeadLetters.cs:588-596` | Where a consumer group skips a cancelled request and sends the dead-letter reply |

#### Flow 1: one round trip

1. A caller in any module asks for `IRequester` (scoped, `MessagingModule.cs:131`) and calls `RequestAsync<PriceQuery, PriceQuote>(new RequestTarget.Queue("price-checks"), query, TimeSpan.FromMinutes(2))` (`Requester.cs:92`). `Requester` is built with the scope's `IActorContext`, so the broker knows who asked.
2. `SendAsync` (`Requester.cs:81`) gets the process's default requester instance (`RequestReplyBroker.DefaultInstanceAsync`, line 237; its id is the `Messaging:Rpc:InstanceId` setting, or a generated one). The request is encoded with `WireMessages.Encode` (`WireMessages.cs:23`).
3. `RequestReplyBroker.SendRawAsync` (line 284) checks the timeout (`RequestReplyOptions.TimeoutProblem`, `RequestReplyOptions.cs:50`) and the target. Then `EnsureInboxAsync` (line 422) creates the inbox on the instance's first send: the topic `__rpc.inbox.<id>` and its row, in one transaction. If the topic or the row cannot be created, the send returns `InboxUnavailable` and nothing is sent (line 329).
4. The caller is registered **before** the publish: `instance.Pending.Register(id, deadline)` (line 339). This order matters: a responder could answer before the publish call returns, and the reply must find its caller.
5. The request is published with `RpcHeaders.ForRequest(id, inbox.Id)` (line 352). To a topic, `TopicLog.PublishAsync(..., expiry: new ExpiryStamp(null, deadline))` (line 357) stamps `__ttl.expires-at` with the deadline itself. To a queue or an exchange, the header is added directly (line 366). If the publish fails, `Withdraw` takes the registration back (lines 380, 386 and 394-398).
6. `WatchAsync` (line 404) follows the wait. A member of the responder group polls the request like any message, opens it with `RequestDeliveries.Open<PriceQuery>(member, delivery)` (`IncomingRequest.cs:45`), and calls `ReplyAsync(quote)` (line 110). That calls `RequestReplyBroker.ReplyAsync(replyTo, correlationId, Ok, payload, actor)` (line 506).
7. `ReplyAsync` appends the reply to the inbox, with an fsync before it returns (the inbox's policy). When the inbox's owner lives in this process, it then runs `Drain` (line 558): it polls the inbox and hands each reply to `owner.Pending.Complete(correlationId, reply)` (`PendingReplies.cs:149`). Then `CommitReadAsync` (line 616) stores the inbox's new read position in `__consumer_offsets` (record type 5), and `ReplyAsync` returns only once that record is appended. So after a restart the inbox is read from there, and a reply already handed to its caller is not read again.
8. `Complete` finds the waiter, ends its `TaskCompletionSource` with the reply, and remembers that the wait ended as Replied. `RequestOutcomes.Map` (`Requester.cs:47`) decodes the bytes into a `PriceQuote` and returns `Result.Success`.
9. The responder acks the delivery. It replies first, then acks (`IncomingRequest.cs:65`). A crash between the two delivers the request again; the second reply is recorded as DUPLICATE and is not delivered.

#### Flow 2: one timeout

1. `PendingReplies.Register` adds the deadline to a `DueIndex` and arms one `DueTimer` at the earliest deadline (`PendingReplies.cs:120-141`). Both are the MSG 7 classes, on the broker's `TimeProvider`.
2. When the clock reaches the deadline, the timer calls `OnDue` (line 263). Every wait whose deadline is now or earlier ends as TimedOut, and `Remember` (line 302) keeps it for `KeepEnded` (the max timeout).
3. `WatchAsync` queues the TIMED_OUT row (actor `system`) **before** it returns the result to the caller (`RequestReplyBroker.cs:404-415`). `Map` turns the result into `RequestErrorCode.TimedOut` with the message "No reply within 00:02:00.".
4. A reply that arrives later goes through `Drain` too. `Complete` finds the id in the ended map and returns `LateAfterTimeout`. `Drain` then records a TIMED_OUT late reply, with the responder (`__rpc.replied-by`) and the inbox position (`RequestReplyBroker.cs:586-605`). A reply read at or after the deadline is late even if the timer has not fired yet: `Complete` compares the clock with the waiter's deadline, ends the wait as TimedOut and returns `LateAfterTimeout` (`PendingReplies.cs:149-206`; test `PendingRepliesTests.A_reply_at_the_deadline_is_late_even_when_the_timer_has_not_fired_yet`).

#### Flow 3: one cancel

1. `IPendingRequest.CancelAsync` calls `RequestReplyBroker.CancelAsync` (line 475). `Pending.Cancel` ends the wait at once, as Cancelled. If the wait had already ended, it returns false and nothing else happens.
2. `RequestCancellations.CancelAsync` (`RequestCancellations.cs:135`) appends the entry to `__rpc.cancels` (with an fsync) and adds it to the in-memory set. Then the CANCELLED row is queued with the caller's actor.
3. A consumer group about to deliver the request checks `IsCancelled` right after the TTL check (`GroupRuntime.cs:1027`). `SkipCancelled` (line 1108) acks the request without delivering it and records the skip. A responder that already holds the request sees `IncomingRequest.IsCancelled` and the `Cancelled` token (`IncomingRequest.cs:101-104`); `RequestCancellations.Watch` cancels that token. Two open deliveries of one request share one token source, counted by holders, so disposing one does not stop the other from seeing the cancel (`RequestCancellations.cs:163-192`).
4. At the request's deadline, `Sweep` (`RequestCancellations.cs:205`) appends a tombstone and removes the entry. After that the request has expired anyway, and the group's TTL check dead-letters it as EXPIRED.

### 2. Designs and why

#### A request is an ordinary message

A request is published to any topic, queue or exchange, and its responders are an ordinary consumer group. So load sharing (MSG 4), retries and dead letters (MSG 5), replay and shadows (MSG 6), and lanes and TTL (MSG 7) all apply. Two places know about requests: a shadow group's reply goes to its result sink, never to the caller (`IncomingRequest.cs:115-121`), and a shadow group that gives up on a request sends the caller no error reply (`GroupRuntime.DeadLetters.cs:588`; test `ResponderGroupTests.A_shadow_group_giving_up_on_a_request_sends_no_error_reply_to_the_caller`).

- *Rejected:* a separate RPC channel, which would duplicate all of that.
- *Trade-off:* a request pays for a log append and a group lease, like any message.

#### One durable inbox per requester instance

Replies go to a hidden one-partition topic per instance. They do not go to one shared reply topic, or to a temporary destination per request.

- One partition is enough, because replies are matched by correlation id, not by key.
- The inbox is a log with an fsync, so a reply survives a crash of the requester (the kill test `A_broker_killed_after_appending_a_reply_keeps_it_and_records_it_when_the_inbox_expires`) and can be audited.
- *Compare:* RabbitMQ's Direct Reply-To has no queue that "buffers or persists reply messages", and its AMQP 0.9.1 replies "are dropped if the client that published the request disconnects" [R1].
- *Trade-off:* each reply costs one fsynced append, plus the write of the inbox's read position. The benchmark measured 537 round trips per second with 1,000 requests at once and 612 with 5,000 (see Setup-and-Run). Whether these appends are what limits that rate was not measured.

#### Register before publish, withdraw on failure

The caller is in the pending table before the request exists anywhere, so no reply can arrive for an unknown id. A failed publish is taken back with `PendingReplies.Withdraw` (`PendingReplies.cs:231`). Withdraw counts and remembers nothing, so a request that never left is not counted as a timeout or a late reply.

#### TTL equals the timeout, stamped with the exact deadline

The broker computes the deadline once, as `now + timeout` (`RequestReplyBroker.cs:333-335`). It uses the same number for the caller's timer and for `__ttl.expires-at`. So a responder group never starts on a request whose caller has given up: at that instant the request is expired, and the group dead-letters it as EXPIRED instead. Both sides use the same number on the same clock, so there is no gap between them: a reply read at or after the deadline is late even if the caller's timer has not fired yet (`PendingReplies.cs:149-206`).

#### One timer for all deadlines

`PendingReplies` keeps the deadlines in a `DueIndex` and arms one `DueTimer` at the earliest (`PendingReplies.cs:120-141, 263-299`), as MSG 7 does for scheduled messages. The same timer also forgets ended waits after `KeepEnded`.

- *Rejected:* one timer per request; 1,000 waiting callers would need 1,000 timers.

#### Remember ended waits, to classify late replies

After a wait ends, how it ended (Replied, TimedOut or Cancelled) is kept for `KeepEnded`, the max timeout (`RequestReplyOptions.cs:23`).

- A reply that arrives within that window is classified as DUPLICATE, TIMED_OUT or CANCELLED (`PendingReplies.cs:149-206`).
- A reply that arrives after the window is UNMATCHED.
- Nothing here is stored, and the window bounds the memory it uses.

#### The cancel set: a compacted log plus memory

The set must survive a restart; otherwise a group would deliver a cancelled request after a crash.

- Each entry is a record of the compacted topic `__rpc.cancels`, keyed by correlation id. Compaction keeps one record per request, and a tombstone removes it.
- The record carries everything the CANCELLED row needs (`CancelLog.cs:8-11`). So at startup, `EnsureStartedAsync` (`RequestReplyBroker.cs:144`) writes any row the crash lost, with `WriteNowAsync`.
- *Rejected:* a database table that every group delivery reads (a query per message), and a header on the request (a log record cannot be changed after it is written).

#### The check sits next to the TTL check, except for redrives

`GroupRuntime.NextReady` skips a cancelled request at the same point where it expires an old one (`GroupRuntime.cs:1021-1031`).

- A redrive (`partition.Redrive` is not null) is exempt from both checks: an operator who redrives a dead letter wants it processed.
- A queue pointer carries the correlation id too (`ExchangeBroker.cs:573-574`), so a group reading a queue can check it without reading the stored message.

#### The dead-letter reply

When a group gives up on a request (MSG 5: its retry policy's most attempts are used up), the caller would otherwise wait until its timeout.

- `GroupRuntime.DeadLetters.cs:588-596` calls `DeadLetteredAsync`. It sends an error reply with `__rpc.status` = 1 and the reason, so the caller gets `DeadLettered` at once.
- There is no such reply for the cause EXPIRED: that caller timed out at the same instant. Nor from a shadow group, which never replies to a caller.
- If the request is redriven and answered later, that reply is recorded as DUPLICATE, because the dead-letter reply already ended the wait (`ResponderGroupTests.cs:76`).

#### Only exceptions are stored

A successful round trip writes no row; it is counted in memory (the `RequestReplyBroker` counters). The tables hold what someone must look at: requests that ended without a reply, replies that reached no caller, and skips.

- *Trade-off:* the database has no history per request. The request and its reply stay in their logs for the logs' retention.

#### Every audit row has a natural key, and none is dropped

The audit is written by one background writer (`RequestReplyAudit.RunAsync`, `RequestReplyAudit.cs:127-180`). Writing a row twice must add nothing (rule 4), because a failed batch is written again, and a responder may reply twice to an inbox that is gone.

- Each row has a natural key, checked before it is added: a request end's correlation id, a stored late reply's inbox position, an unstored late reply's (correlation id, reason, responder), and a skip's group position (`SaveAsync`, `RequestReplyAudit.cs:188-302`).
- An unstored late reply (its inbox was gone, so it has no position) has its own subtype table, `messaging_unstored_late_replies`, with a unique index on that key. The correlation id and reason are copied from the supertype row so one index covers the key; the copies have a written reason in the model (`IsCopiedBecause`, `MessagingDbContext.cs:1287-1292`), and `MessagingDbContext` refuses a save where they differ (`CheckLateReplyCopies`, `MessagingDbContext.cs:63-83`, called by both `SaveChanges` overrides at lines 28-47). The responder is stored there only, not also in `messaging_late_reply_responders`.
- A failed batch is retried after 100 ms, then twice as long each time up to 30 s, on the injected `TimeProvider` (`RequestReplyAudit.cs:138-169`). It is never dropped while the app runs.
- At shutdown, `RequestReplyStartupService.StopAsync` calls `RequestReplyAudit.StopAsync` (`RequestReplyServices.cs:15`, `RequestReplyAudit.cs:120-125`). The writer keeps retrying until the host's shutdown timeout cancels the token; then it logs every row it could not write, in full, as an error, and returns, so shutdown never hangs.
- *Rejected:* dropping a failed batch with a warning (the first version did); and retrying forever at shutdown, which could hang the host.
- *Trade-off:* a row the database keeps refusing blocks the rows queued behind it until shutdown; each attempt is logged as a warning.

#### The inbox read position is stored

A reply inbox is a log, and its owner reads it with a `TopicReader`, which keeps its position in memory only. Without a stored position, a restart would read the inbox from its start, and every reply already handed to a caller would be recorded again as UNMATCHED or INBOX_EXPIRED.

- After every read, `CommitReadAsync` (`RequestReplyBroker.cs:616-621`) writes the inbox's position as record type 5 of `__consumer_offsets` (key: the inbox id and its partition; value: the type 1, version 2 layout). It is awaited, so the reply's append returns only after it is on disk.
- At startup each kept inbox's reader is moved to its position (`TopicReader.Seek`, called in `EnsureStartedAsync`, `RequestReplyBroker.cs:165-185`).
- Deleting an inbox writes a tombstone for its position; a position whose inbox is gone is tombstoned at startup.
- Group code ignores type 5 (`OffsetRecord.IsGroupType`, used by `OffsetsStore.KeysOf` and `GroupsWithPendingDeadLetters`).
- *Rejected:* a database table of positions (a write per reply in a second store), and a new internal topic (one more log to recover, when `__consumer_offsets` already has group commit and compaction).
- *Trade-off:* each reply costs a second append, to `__consumer_offsets`. Concurrent commits share one append (group commit).

#### Inbox lifecycle and ownership

- An inbox lives while its instance heartbeats or has a caller waiting (`TickAsync`, `RequestReplyBroker.cs:636-660`). So a caller with a 5-minute timeout keeps its inbox alive past the 45 s session timeout.
- A second live attach of the same instance id is refused with `InboxInUse` (`AttachAsync`, line 202), so two requester instances never read one inbox.
- Expiry is checked again under the lifecycle lock: an instance that heartbeat or got a waiting caller meanwhile is kept (`ExpireAsync`, line 689), and a kept inbox adopted meanwhile is not deleted (`ExpireOrphanAsync`, line 666).
- Deleting an inbox first closes it to new appends and waits for those in flight (`ReplyInbox.CloseAsync`), so a reply is either read by the final drain and recorded, or refused and recorded as INBOX_EXPIRED: never lost between the two (`DeleteInboxAsync`, line 726).
- After a restart, each inbox is kept, unowned, for one session timeout.
  - If its instance attaches again, it adopts the inbox, and its unread replies are recorded as UNMATCHED (the new process has no callers for them).
  - Otherwise the inbox is deleted, and its unread replies are recorded as INBOX_EXPIRED.
  - "Unread" means after the stored read position: a reply handed to its caller before the restart is not recorded (`InboxTests.A_reply_delivered_before_a_restart_is_not_read_again_after_it`).

#### The codec: declarations in Contracts, code in Infrastructure

_Since ARCH 2 (JAM-669) `Crossdock.Contracts` is split: the declarations below are in `Crossdock.Wire` (`src/Crossdock.Wire/IWireMessage.cs`) and the request types in `Crossdock.Wire.Requests`. This chapter says Contracts as it was written for MSG 8._

Request and reply types are Contracts types. So the module that sends a request and the module that answers it share the types without referencing each other (rule 1).

- Contracts holds only declarations (`IWireMessage`, `[WireField]`).
- The codec is in Infrastructure, which references no project, so it knows no Contracts type. Instead, `WireSchema.Build` takes a function that lists a type's fields (`WireSchema.cs:56-62`). `WireMessages`, in Messaging, supplies that function by reading the attributes (`WireMessages.cs:47-51`).
- The type version fixes the layout, so fields carry no tags. A change to the fields is a new version, and older versions are read through registered upgrades (`WireMessages.RegisterUpgrade`, line 39).
- Integers use zigzag and unsigned LEB128 varints: the same mappings as Protocol Buffers' `sint64` and varints [R2]. The decoder accepts only the shortest form of a varint (`WireBuffers.cs:138-158`), so every value has exactly one encoding.
- Lists are written by enumerating them, so an `IReadOnlyCollection<T>` (for example a `HashSet<T>`) works as well as a list (`ListCodec`, `WireValueCodecs.cs:345`).
- Layouts may be built on several threads at once: each build has its own `NullabilityInfoContext`, which is not thread-safe (`WireValueCodecs.cs:42-43`) [R17].
- *Rejected:* JSON (no fixed layout, and no version per type), and a third-party serializer (rule 12).

#### Requests return values, not exceptions

Every expected failure is a `RequestError` with a code, including an inbox that cannot be created (`InboxUnavailable`, `RequestReplyBroker.cs:329`; test `InboxTests.A_failed_inbox_creation_refuses_the_send_with_InboxUnavailable_and_the_next_send_creates_it`). `RequestAsync` sends with `CancellationToken.None` and turns the caller's token into a cancel (`Requester.cs:99-103`). So cancelling the token gives a typed `Cancelled` result, not an `OperationCanceledException`.

Programming errors still throw: a null target or payload (`ArgumentNullException`, `RequestReplyBroker.cs:287-288`), an invalid instance id at attach (`ArgumentException`, line 205), and a correlation id that is already waiting (`InvalidOperationException`, line 347; ids are fresh UUIDv7s, so this means a bug).

### 3. Stack concepts

| Concept | Where the code uses it | What it is |
| -- | -- | -- |
| `TaskCompletionSource<T>` with `RunContinuationsAsynchronously` | Each waiter's `Done` (`PendingReplies.cs:350`) | A task you complete by hand. `TrySetResult` completes it at most once; a later call returns false [R4]. So when a reply and a timeout race for the same caller, the caller's wait ends once. `RunContinuationsAsynchronously` makes the continuations run asynchronously instead of inside the code that completes the task [R5]. |
| `CancellationToken.Register` | `Requester.RequestAsync` (`Requester.cs:103`) | Registers a callback that runs when the token is cancelled; disposing the registration removes it [R6]. Here the callback cancels the request. |
| `CancellationTokenSource` | `RequestCancellations.Watch` and `Unwatch` (`RequestCancellations.cs:163-192`) | The source of the token a responder sees. Cancelling the source signals every holder of its token [R7]. One source per request is shared by its open deliveries and disposed when the last one is done. |
| `ConcurrentDictionary<TKey, TValue>` | Instances, inboxes, sent requests, the cancel set | A thread-safe dictionary [R8]. |
| `TimeProvider`, `ITimer`, `FakeTimeProvider`, `PeriodicTimer`, `Task.Delay(TimeSpan, TimeProvider, CancellationToken)` | Deadlines (`DueTimer`); `RequestReplyMaintenanceService` (`RequestReplyServices.cs:18-48`); the audit's retry waits (`RequestReplyAudit.cs:161`) | The .NET 8 time abstraction [R9]. The fake clock fires due timers when it is advanced [R10]; see the MSG 7 chapter. `Task.Delay` with a `TimeProvider` waits on that provider's timer, so the audit's backoff runs on the fake clock in tests [R18]. The demo has its own `SimulatedClock` (`demos/Crossdock.Messaging.Demo/SimulatedClock.cs`), a `TimeProvider` whose timers fire in due order inside `Advance`. |
| Static abstract interface members (C# 11) | `IWireMessage.WireName` and `WireVersion`, read as `T.WireName` (`WireMessages.cs:61`) | An interface can require a static member, and generic code calls it through the type parameter [R11]. So every message type states its name and version without an instance. |
| Reflection: `GetCustomAttribute`, `PropertyInfo`, `ConstructorInfo.Invoke`, `NullabilityInfoContext` | `WireMessages.FieldsOf` (lines 48-52); the record codec in `WireValueCodecs.cs` (from line 379) | Reads the `[WireField]` properties once per type, and builds a record through its constructor or its setters [R12]. Layouts are cached per type (`Cache<T>`, `WireMessages.cs:54-65`). |
| `BinaryPrimitives`, `ArrayBufferWriter<byte>` | `WireBuffers.cs:44-92, 166-188` | `BinaryPrimitives` reads and writes fixed-size integers and doubles big-endian [R13]. `ArrayBufferWriter<byte>` is a growable buffer to write into [R14]. |
| `decimal.GetBits` | `WireValueCodecs.cs:211` | Gives the four int32 values that make up a decimal [R15]; the codec writes them big-endian. |
| UUIDv7 (RFC 9562) | Correlation ids and inbox ids, from `BrokerIds` | Time-ordered ids that start with a 48-bit Unix timestamp in milliseconds [R3]. They are written big-endian in the headers and the cancel log. |
| Hosted services, `HostOptions.ShutdownTimeout` | `RequestReplyStartupService` and `RequestReplyMaintenanceService` (`RequestReplyServices.cs`) | Hosted services start in registration order, each `StartAsync` finishing before the next starts [R16], and stop in the reverse order. The startup service is registered before `GroupCoordinatorService` (`MessagingModule.cs:136-140`), so the cancel set is ready before any group delivers, and it stops after it, so the audit rows of the last deliveries are written. The `StopAsync` token is cancelled when the host's shutdown timeout runs out [R19]; the audit writer gives up then. |
| EF Core subtype tables, `HasData`, overriding `SaveChanges` | `messaging_late_reply_responders`, `messaging_late_reply_positions` and `messaging_unstored_late_replies` (in `Data/MessagingDbContext.cs`); `MessagingDbContext.SaveChangesAsync` | Optional facts as one-to-one tables keyed by the parent's key, and seeded reason codes; see the MSG 7 chapter. The context overrides `SaveChanges` and `SaveChangesAsync` to run the copy check before the base class saves [R20]. |

### 4. Change it yourself

For each change, run `dotnet build`, then `dotnet test tests/Crossdock.Messaging.Tests`, then the whole `dotnet test`.

#### A. Change the default max timeout or session timeout

1. Change `RequestReplyOptions.DefaultMaxTimeout` or `DefaultInboxSessionTimeout` (`RequestReply/RequestReplyOptions.cs:14-15`). For one deployment only, set `Messaging:Rpc:MaxTimeout` or `Messaging:Rpc:InboxSessionTimeout` instead (`MessagingModule.cs:44-47, 121-124`).
2. The max timeout also sets:
   - how long ended waits are remembered (`KeepEnded`, line 23);
   - the inbox retention (`InboxRetention`, line 26).

   Existing inbox topics keep the config they were created with.
3. Tests that use `RequestReplyOptions.DefaultInboxSessionTimeout` follow the change. Check the tests that state a timeout of their own.
4. Update the docs: Architecture, Messaging-Storage-Format (the inbox retention) and this chapter.

#### B. Add a request error code

1. Add the value to `RequestErrorCode` (`src/Crossdock.Wire/Requests.cs:40-74`), with its doc comment.
2. Return it from `RequestReplyBroker` (for example in `SendRawAsync`). If it comes from a new way for a wait to end, map that in `RequestOutcomes.Map` (`Requester.cs:47`).
3. Add a test in `RequestWireTests`, next to the other refusals.
4. Contracts are shared, so check every module that switches on the enum.

#### C. Add a field to a request type (a new wire version)

1. Make the new record with the same `WireName`, a `WireVersion` one higher, and the new field with the next ordinal.
2. Keep the old record under a new type name, with the same wire name and version, and register the upgrade: `WireMessages.RegisterUpgrade<PriceQueryV1, PriceQuery>(old => new PriceQuery(old.Sku, old.Quantity, newField))`.
3. Test both directions in `WireCodecTests`: older bytes are upgraded, and a reader older than the bytes refuses them with a typed error.
4. Risk: never change the fields of a published version. Its bytes stay in the logs for their retention.

#### D. Keep an inbox alive without traffic

Call `RequesterInstance.Heartbeat()` (`RequesterInstance.cs:66`) more often than the session timeout. The test to run is `InboxTests.Heartbeats_keep_an_instance_alive_and_without_them_it_expires_and_its_inbox_is_deleted` (`InboxTests.cs:70`).

### 5. Explain it

#### 2-minute version

Crossdock's broker now does request/reply.

- **Asking.** A module asks a question, such as "what does SKU-42 cost?", by publishing a request to a queue or a topic like any other message, with a timeout.
- **Answering.** A consumer group answers it, so every earlier feature applies: load sharing, retries, dead letters, replay and priority.
- **Matching.** Each app instance has its own reply inbox, a small log on disk. Each request carries a unique, time-ordered correlation id and names the inbox to reply to. The answer goes into that inbox and is matched back to the waiting caller by its id.
- **Timeouts.** Every request must give a timeout. The wait ends at exactly that time on the broker's clock, with a typed error rather than an exception. The same deadline is the message's time to live, so nobody works on a question whose asker has given up.
- **Late answers.** Late or duplicate answers are never delivered. They are recorded with who sent them and why.
- **Cancel.** A caller can cancel, and a cancelled request that was not delivered yet never reaches a responder, even across a restart (except when an operator redrives it, and only until the request's deadline).
- **The demo** shows 1,000 callers on three instances each getting their own answer, a timeout at exactly tick 2, and a cancelled request skipped.

#### 10-minute version

Add to the 2-minute version:

1. **Correlation.** The caller is registered in a pending table before the publish, keyed by a UUIDv7. One timer, on the broker's `TimeProvider`, watches the earliest deadline. Ended waits are remembered for the max timeout, so a later reply can be classified: late after a timeout, late after a cancel, a duplicate, or unmatched.
2. **Durability.** The inbox and the cancel log are logs with an fsync before each acknowledgement, and the inbox's read position is stored after every read, so a restart never reads a delivered reply again. The kill tests kill a real child process right after a cancel is logged, right after an inbox is created and right after a reply is appended. The restarted broker:
   - still skips the cancelled request, and writes the CANCELLED row the crash prevented;
   - deletes the inbox nobody came back for;
   - keeps the reply.
3. **Cancellation.** The cancel set is a compacted log. It is rebuilt at startup and kept in memory, and every group delivery checks it at the same place as the TTL. A responder that holds a request sees a cancelled token.
4. **Failing fast.** If the responders give up after their retry policy, the caller gets a DeadLettered error reply at once instead of waiting for its timeout.
5. **Audit.** Only exceptions are stored, in normalized tables: request ends, late replies (with subtypes for the responder and the inbox position, or the natural key of a reply that was never stored), and skips. Every row has a natural key, so writing it again adds nothing, and a failed batch is retried with backoff, never dropped.
6. **Contracts.** Request and reply types live in Contracts and are encoded by a versioned binary codec in Infrastructure, so modules never reference each other.
7. **Numbers.** On one laptop:
   - 537 round trips per second with 1,000 requests at once, and 612 with 5,000;
   - on the real clock, the median timeout ended 7.4 ms after its deadline (p99 17.6 ms);
   - the codec encodes a small request in 74 ns.

   On the fake clock of the tests and the demos, timeouts are exact.

### 6. Q&A drill

1. **Q: Why not let the callers just read a shared reply topic?**
   A: Every instance would read every reply. A per-instance inbox is read only by its owner (`ReplyInbox.Owner`), and a second attach of a live instance id is refused with `InboxInUse` (`InboxTests.cs:60`).

2. **Q: What stops a reply being delivered twice?**
   A: `PendingReplies.Complete` removes the waiter under a lock before it completes it, and `TrySetResult` completes a task at most once [R4]. A second reply finds the id in the ended map and is recorded as DUPLICATE (`PendingReplies.cs:147-190`; test `ResponderGroupTests.cs:49`).

3. **Q: Is the timeout exact?**
   A: On the fake or simulated clock, yes. `Done_when_a_request_with_no_responder_fails_with_a_typed_timeout_at_exactly_the_set_time` (`RequestReplyDoneWhenTests.cs:62`) checks that the caller is still waiting 1 ms before the deadline and has timed out at the deadline. A reply read at or after the deadline is late even if the timer has not fired yet. On the real clock, for 1,000 timeouts, the benchmark measured the caller's TimedOut at p50 7.4 ms and max 17.6 ms after the deadline (one run; what makes up the delay was not measured).

4. **Q: What if the responder crashes after replying but before acking?**
   A: The request is delivered again and answered again. The second reply is recorded as DUPLICATE (or as INBOX_EXPIRED if the inbox expired in between). The caller saw one reply.

5. **Q: How does a cancel reach a group in another process?**
   A: Today the broker is one process. The cancel set is in its memory, rebuilt from `__rpc.cancels` at startup. Replication is planned (MSG 12); nothing here claims cancel across processes.

6. **Q: Why is the TTL exactly the deadline?**
   A: The caller stops waiting at the deadline, so work started after it is wasted, and its reply could only be recorded as late. With the same number on both sides, the group dead-letters the request as EXPIRED at the instant the caller times out.

7. **Q: Why not store every request in the database?**
   A: Successful round trips are the common case, and they are already in the logs. The tables are for exceptions someone has to look at; successes are counted in memory.

8. **Q: Why does Infrastructure not know `IWireMessage`?**
   A: Infrastructure references no project, and `IWireMessage` lives in Contracts. So `WireSchema.Build` takes a function that lists the fields, and the Messaging adapter reads the attributes.

9. **Q: How do you change a message type without breaking old bytes?**
   A: Raise `WireVersion`, keep the old layout as its own type, and register an upgrade. Decoding reads the version from the envelope and upgrades one version at a time. A reader older than the bytes refuses them with a typed error (`WireCodecTests`).

10. **Q: What happens to the replies in an inbox when the app restarts?**
    A: The inbox is kept, unowned, for one session timeout, and its reader starts from the read position stored in `__consumer_offsets`, so a reply delivered before the restart is not read again. If the same instance id attaches again, it adopts the inbox, and the unread replies are recorded as UNMATCHED, since the new process has no callers for them. Otherwise the inbox is deleted and they are recorded as INBOX_EXPIRED (`InboxTests.cs:143, 175, 200`).

11. **Q: What happens if the database is down when the audit writes?**
    A: The batch is retried after 100 ms, doubling up to 30 s, and never dropped while the app runs; every row has a natural key, so a retry adds nothing twice. At shutdown the writer retries until the host's shutdown timeout, then logs each unwritten row in full as an error (`RequestReplyAuditTests`).

### 7. Glossary

- **Request/reply (RPC):** sending a message that expects one answer, and waiting for it.
- **Correlation id:** the request's UUIDv7, copied into its reply so the two can be matched.
- **Reply-to:** the request header that names the inbox the reply must go to.
- **Requester instance:** one app instance that sends requests. It owns one inbox.
- **Inbox:** the hidden one-partition topic `__rpc.inbox.<id>` that holds an instance's replies.
- **Heartbeat:** a sign that an instance is alive: a send, a received reply, or a call to `Heartbeat()`.
- **Session timeout:** how long an instance may be silent, with no caller waiting, before its inbox expires. 45 s by default.
- **Max timeout:** the longest timeout a request may have; 5 minutes by default. It is also how long ended waits are remembered.
- **Deadline:** the send time plus the timeout, on the broker's clock. It is also the request's `__ttl.expires-at`.
- **Late reply:** a reply that reached no caller: TIMED_OUT, CANCELLED, DUPLICATE, UNMATCHED or INBOX_EXPIRED.
- **Cancel log:** the compacted topic `__rpc.cancels`, which holds each cancelled request until its deadline.
- **Skip:** a consumer group acking a cancelled request without delivering it.
- **Dead-letter reply:** the broker's error reply (`__rpc.status` = 1) for a request its responders gave up on.
- **Wire name, wire version:** a message type's stable name and the version of its field layout, written in the codec's envelope.
- **Varint (LEB128):** an integer written in 7-bit groups, lowest first, with a continuation bit in each byte [R2].
- **Zigzag:** a mapping from signed to unsigned integers that keeps small negative numbers short: `(n << 1) ^ (n >> 63)` [R2].
- **Upgrade:** a function that turns a message of one version into the next version.
- **Adoption:** an instance attaching again after a restart and taking over the inbox that was kept for it.
- **Read position:** the inbox offset below which every reply was read, stored as record type 5 of `__consumer_offsets`.
- **Unstored late reply:** a reply refused because its inbox was gone; it has no inbox position, so its natural key is (correlation id, reason, responder).
- **Canonical varint:** the shortest encoding of a value; the decoder refuses any other.
- **Backoff:** waiting longer after each failure before retrying: here 100 ms, doubling, up to 30 s.

### 8. Exercises (with answers)

1. **Read:** in `RequestReplyBroker.SendRawAsync`, why is `Pending.Register` called before the publish?
   *Answer:* a responder in the same process could reply before `PublishAsync` returns, and the reply's `Complete` must find the caller (`RequestReplyBroker.cs:339-357`).

2. **Run:** `dotnet run --project demos/Crossdock.Messaging.Demo -- rpc-timeout`. At which tick and time does the caller get TimedOut, and what does it print 1 ms before?
   *Answer:* at tick 002, 09:02:00.000. At tick 001, 09:01:59.999, it prints "caller: waiting".

3. **Change:** in `PendingReplies.Complete` (`PendingReplies.cs:184`), change `ReplyWaitEnd.Replied => ReplyMatch.Duplicate` to `ReplyMatch.Unmatched`. Which tests fail?
   *Answer:* three tests, all about a second reply: `PendingRepliesTests.A_second_reply_to_the_same_request_is_a_duplicate_and_not_delivered_twice`, `ResponderGroupTests.A_retried_request_answered_twice_reaches_its_caller_once_and_the_duplicate_is_recorded` and `ResponderGroupTests.A_request_given_up_on_gets_a_DeadLettered_error_reply_and_a_redriven_one_is_recorded_not_delivered` (it expects DUPLICATE at line 99). The caller still gets one reply; only the recorded reason changes. Checked for this guide by running the full `tests/Crossdock.Messaging.Tests` project with the change: 3 of 579 failed; the 39 `tests/Crossdock.Messaging.Demo.Tests` all passed. Revert after.

4. **Change:** make the cancel check in `GroupRuntime.NextReady` (`GroupRuntime.cs:1027`) never true, for example by adding `&& Id == Guid.Empty` after `IsCancelled(request)`. Which tests fail?
   *Answer:* six tests, every one that expects a skip. In `tests/Crossdock.Messaging.Tests`: `CancelTests.A_request_cancelled_before_delivery_is_never_delivered_and_its_skip_and_cancel_are_recorded`, `CancelTests.A_request_on_a_queue_cancelled_before_delivery_is_skipped_by_its_pointer`, `CancelTests.The_cancel_log_survives_a_restart_and_a_cancel_ends_at_the_request_deadline_with_a_tombstone` and `RequestReplyKillTests.A_broker_killed_after_logging_a_cancel_still_skips_the_request_and_records_who_cancelled_it`. In `tests/Crossdock.Messaging.Demo.Tests`: `RequestReplyScenarioTests.A_cancelled_request_never_reaches_a_responder` and `RequestReplyScenarioTests.The_request_reply_group_runs_all_three`. The caller's own result is still `Cancelled`; what breaks is that the responder now gets the request. Checked for this guide by running both projects with the change: 4 of 579 and 2 of 39 failed. Revert after.

5. **Read:** why does the dead-letter path send no error reply for the cause EXPIRED (`GroupRuntime.DeadLetters.cs:588-593`)?
   *Answer:* an EXPIRED request's TTL is its caller's deadline, so the caller timed out at that same instant. A reply could only be recorded as late.

6. **Read:** in `RequestReplyBroker.TickAsync` (line 636), what keeps an instance with a 5-minute request alive past the 45 s session timeout?
   *Answer:* `instance.Waiting > 0`: while a caller waits, each pass touches the instance's heartbeat (lines 645-649).

7. **Compute:** how does the codec encode the int32 -3?
   *Answer:* zigzag maps it to 5 (2 × 3 − 1), and the LEB128 of 5 is one byte, `05`. Compare the cases in `WireCodecTests.cs:137-144` (for example -1 is `01` and 1 is `02`).

8. **Measure:** run `dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- request-reply` and compare the round-trip rows with the wiki's.
   *Answer:* there is no fixed answer: it is one real-time run, and the numbers vary by machine. Report your machine; the report starts with BenchmarkDotNet's host environment info (`RequestReplyBenchmarks.cs:47`).

### Sources (MSG 8)

- [R1] RabbitMQ, Direct Reply-To: "No queue buffers or persists reply messages"; for AMQP 0.9.1, replies "are dropped if the client that published the request disconnects". https://www.rabbitmq.com/docs/direct-reply-to
- [R2] Protocol Buffers, Encoding: base 128 varints, and ZigZag "(n << 1) ^ (n >> 63)" for `sint64`. https://protobuf.dev/programming-guides/encoding/
- [R3] RFC 9562, Universally Unique IDentifiers (UUIDs), section 5.7 (UUID version 7). https://www.rfc-editor.org/rfc/rfc9562
- [R4] `TaskCompletionSource<TResult>.TrySetResult`. https://learn.microsoft.com/en-us/dotnet/api/system.threading.tasks.taskcompletionsource-1.trysetresult
- [R5] `TaskCreationOptions.RunContinuationsAsynchronously`. https://learn.microsoft.com/en-us/dotnet/api/system.threading.tasks.taskcreationoptions
- [R6] `CancellationToken.Register`. https://learn.microsoft.com/en-us/dotnet/api/system.threading.cancellationtoken.register
- [R7] Cancellation in managed threads. https://learn.microsoft.com/en-us/dotnet/standard/threading/cancellation-in-managed-threads
- [R8] `ConcurrentDictionary<TKey,TValue>`. https://learn.microsoft.com/en-us/dotnet/api/system.collections.concurrent.concurrentdictionary-2
- [R9] `TimeProvider`. https://learn.microsoft.com/en-us/dotnet/api/system.timeprovider
- [R10] `FakeTimeProvider`. https://learn.microsoft.com/en-us/dotnet/api/microsoft.extensions.time.testing.faketimeprovider
- [R11] Static abstract and virtual interface members (C# 11). https://learn.microsoft.com/en-us/dotnet/csharp/whats-new/tutorials/static-virtual-interface-members
- [R12] Reflection in .NET. https://learn.microsoft.com/en-us/dotnet/fundamentals/reflection/reflection
- [R13] `BinaryPrimitives`. https://learn.microsoft.com/en-us/dotnet/api/system.buffers.binary.binaryprimitives
- [R14] `ArrayBufferWriter<T>`. https://learn.microsoft.com/en-us/dotnet/api/system.buffers.arraybufferwriter-1
- [R15] `Decimal.GetBits`. https://learn.microsoft.com/en-us/dotnet/api/system.decimal.getbits
- [R16] Background tasks with hosted services in ASP.NET Core. https://learn.microsoft.com/en-us/aspnet/core/fundamentals/host/hosted-services
- [R17] `NullabilityInfoContext` (remarks: not thread-safe). https://learn.microsoft.com/en-us/dotnet/api/system.reflection.nullabilityinfocontext
- [R18] `Task.Delay(TimeSpan, TimeProvider, CancellationToken)`. https://learn.microsoft.com/en-us/dotnet/api/system.threading.tasks.task.delay
- [R19] .NET Generic Host, host shutdown and `ShutdownTimeout`. https://learn.microsoft.com/en-us/dotnet/core/extensions/generic-host
- [R20] `DbContext.SaveChangesAsync`. https://learn.microsoft.com/en-us/dotnet/api/microsoft.entityframeworkcore.dbcontext.savechangesasync

## MSG 9: transactional outbox and inbox

Ticket JAM-164. Proof of done: `docs/proof/JAM-164.md`. Line numbers are for the JAM-164 branch. Paths that start with `src/Crossdock.Eventing/` are the shared Eventing project; `src/Crossdock.Wire/Events.cs` (in `src/Crossdock.Contracts/Messaging/` until ARCH 2) is the contract side; paths without `src/`, `tests/`, `demos/` or `benchmarks/` are in the Messaging module, as everywhere on this page. External claims cite official sources, listed at the end of this chapter as [E1] to [E23]; [R…] and [S…] are the MSG 8 and MSG 7 chapters' sources.

### 1. Code map and flow

#### Where to start reading

| Read in this order | What it is |
| -- | -- |
| `src/Crossdock.Wire/Events.cs` | What a module sees: `IEvent` (lines 10-17), `IEventHandler<TEvent>` (25-32), `EventContext` (42-43), and the two ports the Eventing project calls and Messaging implements: `IEventPublisher` with `OutgoingEvent`, `EventPublished` and `EventPublishErrorCode` (44-85), and `IEventSubscriber` with `EventSubscription`, `EventDelivery`, `RedeliverablePosition`, `EventSubscribeErrorCode` and `IEventSubscription` (87-177) |
| `src/Crossdock.Eventing/EventingModel.cs` | The tables, opt-in per module: `ApplyOutbox` (lines 45-74), `ApplyInbox` (76-118), `OutboxEvent<TEvent>` (126-127) and `OutboxEventDraining<TEvent>` (135-136), which map an event version's tables as EF property bags (`MapEvent`, 152-200), and `OutboxPrefixOf` (142-150), the one place the outbox's table prefix is read from |
| `src/Crossdock.Eventing/Outbox/EventLayout.cs` | How an event type becomes tables, mapped by convention from its `[WireField]`s (the class comment, lines 58-73), how the writer splits an event into rows (`Split`, 134-144) and how the dispatcher rebuilds it (`Rebuild`, 147-154) |
| `src/Crossdock.Eventing/Outbox/OutboxWriter.cs` | `AddAsync`: stages the event in the caller's unit of work (77 lines) |
| `src/Crossdock.Eventing/Outbox/OutboxSignal.cs` | The commit signal, and the EF Core interceptor that sets it after a commit (138 lines) |
| `src/Crossdock.Eventing/Outbox/OutboxDispatcher.cs` | The hosted dispatcher. Its remarks (lines 14-40) are the design in one page. |
| `src/Crossdock.Eventing/Inbox/InboxEntities.cs` | The inbox rows: `InboxHandler`, `InboxMessage` (one per handled message) and `InboxMessagePosition` (one per queue position a copy of it was delivered from) |
| `src/Crossdock.Eventing/Inbox/InboxHandlerRunner.cs` | The hosted runner of one handler: subscribe, handle each delivery in a transaction with its inbox rows, ack or nack, prune, and survive failures. Its remarks (lines 17-44) are the design in one page. |
| `src/Crossdock.Eventing/EventingOptions.cs` | `OutboxOptions` and `InboxOptions`: the `<module>:Outbox:*` and `<module>:Inbox:*` settings and their defaults |
| `src/Crossdock.Eventing/EventingServiceCollectionExtensions.cs` | `AddOutbox<TContext>` (lines 23-35) and `AddEventHandler<TContext, TEvent, THandler>` (44-58), which refuses a duplicate handler (`EventHandlerRegistrations`, 68-97) |
| `Events/EventBus.cs` | The broker side: `EventBus.PublishAsync` (lines 36-65) and `SubscribeAsync` (69-117), and `EventBusSubscription` (162-261) |
| `Events/EventHeaders.cs` | The reserved `__event.*` headers (table in the comment, lines 11-24) |
| `Groups/GroupRuntime.cs:368-391, 924-934` | The MSG 5 nack's new `retryable` flag |

#### Flow 1: one event, from the business write to the handler's effect

Example: the test producer places an order and raises `TestOrderPlaced`; the test consumer's `reserve-stock` handler reserves stock (`tests/Crossdock.Messaging.Tests/Events/EventsTestKit.cs:22-29, 166-184`).

1. **Stage the event.** In the producer's DI scope, the caller adds its order to the module DbContext and calls `OutboxWriter<TContext>.AddAsync(new TestOrderPlaced(order, "SKU-1", 3))` (`src/Crossdock.Eventing/Outbox/OutboxWriter.cs:24`), which:
   - finds the event's layout (line 28) and the outbox's table prefix (`EventingModel.OutboxPrefixOf`, line 29). It refuses an event the context does not map (lines 30-31), a version mapped only to drain (32-33), an empty aggregate id (34-35) and a correlation id that is not a GUID (36-37). The correlation id is the scope's `IActorContext.CorrelationId`, the one the change log records;
   - encodes the event once with the wire codec, so an event that cannot be encoded never reaches the outbox (line 40), and splits it into rows (line 41);
   - takes the aggregate's next sequence number from `outbox_aggregate_sequences`: a new row with 1, or `LastSequence + 1` (lines 43-56). An aggregate already stored with another aggregate type is refused (lines 49-52);
   - adds the header row (`OutboxMessage`, id `UuidV7.New(time)`, lines 58-68) and every typed row, each stamped with the header's id (lines 69-73). Nothing is written yet.
2. **Commit.** The caller's `SaveChangesAsync` writes the order, the outbox rows and the change-log rows in one transaction: EF Core runs `SaveChanges` in a transaction when none is open [E9], and the change-log interceptor adds its rows to the same save (`src/Crossdock.Infrastructure/ChangeLog/ChangeLogInterceptor.cs:11-13`).
3. **Signal.** `OutboxCommitInterceptor` marks the context in `SavingChanges` when it has added `OutboxMessage` entries (`src/Crossdock.Eventing/Outbox/OutboxSignal.cs:57-68, 109-116`). In `SavedChanges`, with no explicit transaction open, the save has committed, so it sets the module's `OutboxSignal` (lines 70-80, 118-131). With an explicit transaction it waits for `TransactionCommitted` (lines 93-99).
4. **Wake.** The dispatcher's loop (`src/Crossdock.Eventing/Outbox/OutboxDispatcher.cs:63-90`) resets the signal (line 67), runs a pass (line 70), then waits for the signal or for `NextWait()`: the poll interval, or less when a hold ends sooner, but never less than 1 ms (lines 83, 314-334). The set signal ends the wait at once.
5. **Find the waiting events.** `DispatchOnceAsync` (lines 93-130) reads the outbox in pages of the batch size, by id (lines 104-114), and takes each aggregate once, skipping held ones (lines 117-122). `DispatchAggregateAsync` (lines 137-167) opens a scope with the actor `system:outbox:<module>` (lines 51, 143). `PublishWaitingAsync` (lines 170-206) reads that aggregate's waiting events in sequence order, through the unique (AggregateId, AggregateSequence) index (lines 172-176).
6. **Rebuild and encode.** `ReadAsync` (lines 231-262) finds the layout by the row's own wire name and version (line 235), so each row is read with the layout of the version it was written as. It reads every table's rows for the message id (lines 241-250), rebuilds the event and encodes it with the wire codec (line 254), and builds the `OutgoingEvent` (line 256).
7. **Publish.** `IEventPublisher.PublishAsync` (line 188) is `EventBus.PublishAsync` (`Events/EventBus.cs:36-65`). It checks the names and the payload (lines 39-44), declares the exchange `<module>.events` once per process (lines 46-48, 141-152), and publishes to it through `ExchangeBroker.PublishCoreAsync` (lines 50-51), with:
   - routing key: the event's wire name;
   - record key: the aggregate id (16 bytes, big-endian);
   - the `__event.*` headers (`Events/EventHeaders.cs:46-62`).

   The result says how many queues the event reached (line 53).
8. **Delete.** After the broker's answer, the aggregate's published events are deleted, with every typed row, in one `SaveChanges` (`DeleteAsync`, `OutboxDispatcher.cs:209-228`). It runs in a `finally` block, with `CancellationToken.None`: the broker has the events, so they are deleted even when a later event of the aggregate failed or the host stops (lines 157-162, 220).
9. **Subscribe (once per handler).** On the consuming side, `InboxHandlerRunner` (`src/Crossdock.Eventing/Inbox/InboxHandlerRunner.cs:69-126`) first makes sure the handler has its `inbox_handlers` row (lines 80-81; `EnsureHandlerAsync`, lines 356-379), then subscribes (line 82; lines 342-353). `EventBus.SubscribeAsync` (`Events/EventBus.cs:69-117`):
   - declares the queue `<consumer module>.<handler name>` with the default partitions and auto-scaling on (line 84);
   - binds it to the source module's exchange for each event name (lines 88-99);
   - creates the consumer group of the same name and subscribes it to the queue (lines 101-107);
   - sets the MSG 5 retry policy with the handler's most attempts (line 108);
   - joins the group (line 113).

   Each step accepts "already exists", so a second instance of the handler joins the same group.
10. **Deliver.** `PollAsync` (`InboxHandlerRunner.cs:85`; `Events/EventBus.cs:168-193`) turns each group delivery into an `EventDelivery` from its `__event.*` headers, with the queue partition and offset (lines 184-189).
11. **Handle.** `HandleAsync` (`InboxHandlerRunner.cs:239-294`):
    - a new scope with the actor `system:event-handler:<module>.<handler>` and the event's correlation id (line 243);
    - a transaction (line 245);
    - the inbox lookup of (handler, message id) (line 247);
    - decode (line 259);
    - the handler's `HandleAsync` with an `EventContext` (lines 270-272);
    - the inbox message row, with `HandledAt`, and the row of the copy's queue position (lines 273-274);
    - `SaveChangesAsync` and `CommitAsync` (lines 275-276).

    The handler writes through the module's DbContext and never calls `SaveChanges` itself (`Events.cs:19-24`).
12. **Ack.** Only after the commit is the delivery acked (`InboxHandlerRunner.cs:291-293`).

Tests: every Done-when test runs this flow (`tests/Crossdock.Messaging.Tests/Events/OutboxDoneWhenTests.cs`). `OutboxBehaviourTests.Every_outbox_and_inbox_row_is_change_logged_with_who_wrote_and_deleted_it` (`OutboxBehaviourTests.cs:495-525`) checks the change log of every step, with each actor and the correlation id.

#### Flow 2: a crash after the commit, before the dispatch

1. The order and its outbox rows are committed in the producer's database (Flow 1, step 2). Nothing is published yet.
2. The process stops or dies. The signal was in memory, so it is lost; the rows are not.
3. At the next start the dispatcher's loop runs a pass at once, before it waits for anything (`OutboxDispatcher.cs:65-70`), and the pass reads the outbox from the start (`cursor = Guid.Empty`, line 99). The event is published and handled, and its row is deleted.

Tests:
- in-process: the dispatcher reaches the event and the host is stopped before the publish (`OutboxDoneWhenTests.An_event_committed_but_not_dispatched_when_the_host_stops_is_delivered_once_after_the_restart`, line 19); and an event written while no dispatcher runs at all (line 58);
- hard kill: a child process commits an order and is killed (the whole process tree, no shutdown) when its dispatcher reaches the publish (`OutboxKillTests.cs:25-40`; the child is `OutboxMemberProgram`, lines 120-149). A host restarted on the same files delivers the event once.

#### Flow 3: a duplicate

A duplicate reaches the handler in two ways:
- **The dispatcher crashes after the broker has the event and before the delete** (between steps 7 and 8). The next pass publishes the same row again, with the same message id: the id is the outbox row's id (`OutboxDispatcher.cs:256`), set once by the writer (`OutboxWriter.cs:60`). Tests: `OutboxBehaviourTests.cs:274` (the probe throws right after the publish: the dispatcher holds the aggregate, and a later pass publishes the event again; `OutboxDispatcher.cs:151-156, 199-201`) and `OutboxKillTests.cs:43` (a real kill at that point).
- **The handler's runner crashes after its commit and before its ack** (between steps 11 and 12). The group delivers the event again after the restart. Test: `OutboxBehaviourTests.cs:296` (the ack is dropped, then the host restarts).

Either way, the inbox lookup finds (handler, message id) (`InboxHandlerRunner.cs:247`). The handler never runs. The runner records the copy's queue position, if it is new (`RecordPositionAsync`, lines 297-304), and commits. Then it logs the duplicate, acks the delivery and the probe counts a duplicate skip (lines 249-256). The position is recorded so that the message is kept while this copy can still be delivered again, for example by a rewind (Flow 6). Test: `OutboxDoneWhenTests.The_same_event_delivered_twice_has_its_effect_once` (line 81): the stock is reserved once and the inbox has one message row.

#### Flow 4: a poison event, to the dead-letter queue

1. **The handler throws.** The catch rolls the transaction back, so nothing the handler wrote is kept, and nacks the delivery as retryable, with the exception's type and message as the reason (`InboxHandlerRunner.cs:282-288`). Only the handler's call, the inbox rows and their save and commit are inside that catch (lines 268-288). Any other failure is not nacked (Flow 7).
2. **MSG 5 retries.** `EventBusSubscription.NackAsync` (`Events/EventBus.cs:201-205`) calls `GroupMember.NackAsync` (`Groups/GroupMember.cs:64-66`). The event comes back after the retry backoff (MSG 5's full jitter), before the aggregate's later events.
3. **Give up.** At the subscription's most attempts, `GroupRuntime.Fail` gives up (`Groups/GroupRuntime.cs:930-933`). The most attempts are 5 by default (`InboxOptions.DefaultMaxAttempts`, `src/Crossdock.Eventing/EventingOptions.cs:48`), set on the queue's subscription at `Events/EventBus.cs:108`. The event is then in the handler's dead-letter queue with reason NACK, its attempts and the last reason. As for any MSG 5 give-up, its key (the aggregate id) is parked, so that aggregate's later events wait until a redrive or a release (`Groups/GroupMember.cs:59-62`).
4. **A payload that cannot be decoded** is never retried. The runner nacks it with `retryable: false` and the reason `undecodable: …` (`InboxHandlerRunner.cs:259-266`), and `Fail` gives up at once (`giveUpNow`, `GroupRuntime.cs:391, 930`). A record on the handler's queue without readable `__event.*` headers is dead-lettered the same way, as "not an event", before the handler sees it (`Events/EventBus.cs:177-181`).

Tests:
- `OutboxDoneWhenTests.An_event_whose_handler_fails_five_times_is_in_the_handlers_dead_letter_queue_and_other_orders_go_on` (line 101): attempts 1 to 5, then the letter with reason Nack and 5 attempts, while another order is handled;
- `OutboxBehaviourTests.cs:328` (fails twice, then succeeds on attempt 3), `:344` (undecodable: one attempt), `:364` (not an event) and `:168` (the most attempts come from `<module>:Inbox:MaxAttempts`);
- `Groups/DeadLetterTests.cs:117`: the non-retryable nack on its own.

#### Flow 5: a rollback

1. The caller opens a transaction, adds its order, stages the event with `AddAsync` and calls `SaveChangesAsync`, which writes the rows inside the open transaction. Then it rolls back (`tests/Crossdock.Messaging.Tests/Events/OutboxDoneWhenTests.cs:131-140`).
2. `SavedChanges` sees an open transaction, so it does not signal (`OutboxSignal.cs:118-122`); `TransactionRolledBack` forgets the context (lines 101-107, 133-137).
3. The database has no order, no outbox row and no sequence row: a rolled-back SQLite transaction keeps none of its changes [E15]. There is nothing to publish.

Test: `OutboxDoneWhenTests.A_rolled_back_transaction_publishes_nothing` (line 127): a dispatcher pass publishes 0, the outbox and the sequence table are empty, and a later committed order is published and handled.

#### Flow 6: pruning the inbox

The inbox has two tables. `inbox_messages` has one row per message a handler has handled. `inbox_message_positions` has one row per queue position a copy of that message was delivered from (`src/Crossdock.Eventing/Inbox/InboxEntities.cs:13-48`). A message can have more than one copy:
- the outbox publishes it again after a crash between the broker's ack and the delete (another offset, or another partition after a split);
- a redrive delivers it again from the handler's dead-letter queue.

The message must be kept while any copy can still be delivered. Pruning has two passes.

1. Every prune interval (1 minute by default), after a poll and its deliveries, the runner calls `PruneAsync` (`InboxHandlerRunner.cs:100-104`).
2. `PruneAsync` (lines 134-177) asks the subscription where copies can still come from (line 141). `EventBusSubscription.RedeliverableFromAsync` (`Events/EventBus.cs:207-228`) lists every partition of the handler's queue, sealed ones included, and of the consumer group's dead-letter queues, from which a redrive delivers (lines 221-223). For each it reports the retained log start (`PartitionLog.LogStartOffset`, `Storage/PartitionLog.cs:75`), or `long.MaxValue` for a partition whose log retention has deleted it entirely (line 227).
3. It takes the prune grace: `<Module>:Inbox:PruneGrace` when it is set, or else the handler queue's time retention, read from the broker at each prune (lines 148-159). `QueueRetentionAsync` (`Events/EventBus.cs:230-244`) reports the queue topic's `retention.ms`, or `TimeSpan.MaxValue` when its cleanup policy deletes nothing by age.
4. **Positions.** For each partition, `PrunePositionsAsync` deletes the handler's position rows below that offset, 500 per transaction (lines 161-162, 180-203). Positions in a partition the queue does not report are kept (remarks, lines 39-40).
5. **Messages.** `ForgetAsync` deletes the message rows that have no position left and were handled longer ago than the grace, 500 per transaction (lines 165-168, 210-237). With a grace of `TimeSpan.MaxValue` it forgets nothing (lines 164-167). If another instance of the handler records a position for the message meanwhile, the delete fails on the position's foreign key, and the next prune tries again (comment, lines 205-209).

Every delete goes through `SaveChanges`, so the change log records it with the handler's actor (lines 186, 198, 217, 231).

Why the grace: a copy may be in the queue but not yet delivered when the segment of the first copy is deleted. That copy has no position row yet. The grace keeps the message for it, so it is still skipped as a duplicate.

Tests:
- `OutboxBehaviourTests.Pruning_deletes_only_the_inbox_rows_below_the_queues_retained_log_start_and_a_rewind_after_it_runs_no_effect_twice` (line 383), with a 1 ms grace, so the positions alone decide: three acked events are not pruned while the queue's log still holds them; after retention deletes their segment, their three positions and their three messages go; a rewind to the earliest offset the queue still has delivers the fourth event again, and the inbox skips it;
- `OutboxReviewFixTests.cs:32` (a message delivered twice is kept while any copy is retained), `:77` (a copy delivered from a split child) and `:279` (a message handled from a redrive is pruned once the dead-letter queue no longer holds it);
- `InboxPruneGraceTests.cs:16` (a copy appended but not yet delivered when retention takes the first copy is skipped as a duplicate) and `:53` (a queue that deletes nothing by age keeps a handled message with no position left).

**Known limit.** Retention is a minimum age, not a maximum. A closed segment is deleted by age only once its newest record is older than `retention.ms`, and the active segment is never deleted (`Storage/PartitionLog.Cleaning.cs:19-22, 38-40`). So a copy can wait in the queue, undelivered, for longer than the grace after the first copy was handled. If it is delivered after the message was forgotten, the handler runs a second time. MSG 9 does not fix this. It is planned for the CrossDB restructure (JAM-919, under JAM-910).

#### Flow 7: the handler runner survives a failure

1. The runner's loop (`InboxHandlerRunner.cs:69-126`) catches any exception of one iteration (lines 106-115). A handler that throws is not this case: `HandleAsync` nacks it (Flow 4). This catch is for the rest: the database or the broker threw, for example while the transaction opens or the inbox is read (lines 245-247), or while polling.
2. The runner logs the failure and waits a backoff: 100 ms after the first failure, doubling up to 30 s while failures repeat (`InboxOptions.Backoff`, `src/Crossdock.Eventing/EventingOptions.cs:55-56, 78-79`; keys `<Module>:Inbox:InitialBackoff` and `MaxBackoff`). A poll whose deliveries are all handled resets the count (line 98).
3. If the failure came while polling or handling (the flag at lines 84 and 97), the runner first leaves its consumer group (`LeaveAsync`, lines 327-340). The deliveries leased to it are delivered again. They are not nacked, so the failure uses up no attempt. The next iteration subscribes again (line 82).
4. A poll that returns an error, rather than throwing, is logged. On `Gone` the runner leaves the group; either way it waits 1 s and polls again (lines 86-93).
5. Only the host's stopping token ends the loop (lines 106, 118-121).

Tests: `OutboxReviewFixTests.cs:185` (the database fails three times: the host keeps running, no attempt is used up, and the event is handled once it recovers) and `:204` (the subscription throws: the runner leaves, joins again and goes on handling).

#### Flow 8: a new version of an event

1. The producer keeps the old record under a new type name, with the same wire name and version. The new record has the same wire name and a `WireVersion` one higher. The consumers register the MSG 8 upgrader from the old version to the new (`WireMessages.RegisterUpgrade`, `src/Crossdock.Eventing/Wire/WireMessages.cs:40-46`).
2. Each version has tables of its own, `outbox_event_<name>_v<N>` (`EventLayout.TableName`, `EventLayout.cs:127-128`).
3. The producing module maps the new version with `OutboxEvent<TNew>()` and keeps the old one mapped with `OutboxEventDraining<TOld>()` until its rows drain (`EventingModel.cs:126-136`). `CheckVersions` allows one current version per wire name, refuses a version mapped twice, and lets only older versions drain (lines 203-217).
4. The writer refuses a version that is mapped only to drain (`OutboxWriter.cs:32-33`).
5. The dispatcher publishes each row as the version it was written as: it finds the layout by the row's `EventName` and `EventVersion` (`OutboxDispatcher.cs:235`). A version that is not mapped in the module's context is refused as `Invalid`, which holds its aggregate (lines 236-239).
6. The consumer decodes with `WireMessages.Decode<TEvent>`, which upgrades an older payload (`InboxHandlerRunner.cs:259`).

Tests: `OutboxVersioningTests.cs:35` (a v1 row written before the v2 deploy is published as v1 and handled as v2 through the upgrader), `:77` (the writer refuses a draining version) and `:86` (each version has its own tables; one current version per event; only older versions drain).

### 2. Designs and why

Each design below was approved by the user on 2026-12-07 or 2026-12-08, in the ticket's design rounds; the options weighed are in the proof's Decisions table. The build agent found three approved decisions that could not be built as written; each went back to the user before anything was built on it (rounds 4, 5 and 6 below).

#### The outbox and the inbox

- **Problem:** a module changes its data and must tell other modules. Its database and the broker are two systems, so writing to both (a "dual write") can leave one done and the other not: a crash after the commit loses the event, and a publish before a failed commit announces a change that never happened.
- **The outbox:** the transactional outbox pattern writes the event to an outbox table in the same local transaction as the business change; a separate process publishes it from there [E1, E3]. The event is stored durably until the broker has it, so a crash does not lose it: the idea of Guaranteed Delivery [E4], applied on the sender's side.
- **The inbox:** that publisher can publish an event more than once, so the consumer must be idempotent [E1]. The inbox is the idempotent consumer pattern: the consumer records the ids of the messages it has processed, in the same transaction as its own changes, and skips a message whose id it already has [E2, E5]. That is how rule 4 ("event handlers are idempotent") holds without each handler checking for itself.
- **Together:** at-least-once publishing plus an inbox in the handler's transaction gives each handler's effect once per event, as long as the effect is a database change in the handler's own module (Flow 3).

#### A shared project, `Crossdock.Eventing` (round 4)

- **Problem:** the first approved home was `Crossdock.Infrastructure`. But the outbox code needs Contracts types (`IEvent`, `IEventPublisher`, `IEventSubscriber`), and `ModuleBoundaryTests.Infrastructure_references_no_project` (`tests/Crossdock.Tests/ModuleBoundaryTests.cs:32` at the time) forbids Infrastructure to reference any project. Since ARCH 1 (JAM-668) `arch-fitness` checks this instead (`arch/tools/arch-fitness/src/checks.rs:311`).
- **Design:** a new project, `src/Crossdock.Eventing`, holds all of the outbox and inbox: tables, mapping, writer, signal, dispatcher, runner, pruner and DI.
  - It references Contracts and Infrastructure only, plus the ASP.NET Core shared framework for hosting, configuration and logging (`src/Crossdock.Eventing/Crossdock.Eventing.csproj`) [E18].
  - Modules may reference it (rule 1; then `ModuleBoundaryTests.cs:7, 11`, since ARCH 1 `arch/tools/arch-fitness/src/checks.rs:11, 309`), and it may reference no module (then `ModuleBoundaryTests.cs:23`, since ARCH 1 `checks.rs:13, 310`).
  - Infrastructure is unchanged and still references no project.
- **`WireMessages` moved** from Messaging to `src/Crossdock.Eventing/Wire/WireMessages.cs`, so request/reply and the outbox and inbox share one registry of layouts and upgrades (comment, lines 9-15).
- **Alternatives rejected:** let Infrastructure reference Contracts (Infrastructure would then depend on the domain's types); copy the glue into each module.

#### Typed tables built from the wire layout, as property bags (decisions 2 and 5, round 5)

- **Problem:** rule 5 forbids blobs and JSON columns, and wants optional facts in subtype tables, not nullable columns. So an event's payload cannot be stored as its encoded bytes.
- **Design:** every version of every event type has its own tables, mapped by convention from its `[WireField]`s (`EventLayout.cs:58-73`):
  - the event's table, `outbox_event_<wire name with '.' and '-' as '_'>_v<version>` (lines 127-128), keyed by `OutboxMessageId`, with one column per scalar field;
  - a nested record's fields inline, as `<Field>_<Sub>` (lines 260-261);
  - a nullable field in a subtype table `<table>_<field in snake case>`, with a row only when it has a value (lines 278-284);
  - a list in a child table keyed by the parent's key and `Position` (`Position2` for a list in a list; lines 286-294).

  The writer splits an event into rows (`Split`); the dispatcher rebuilds it (`Rebuild`) and encodes it with the MSG 8 wire codec at publish time. `OutboxMappingTests.cs:18-39` shows the seven tables of an event with every kind of field, and the test at line 42 shows every kind of field reaching the handler byte for byte.
- **Why property bags, not the record:** the first approved design (decision 5) mapped the event record itself as the EF entity, and the build found that it could not be built. As recorded in the proof's Decisions table: EF Core 10 cannot construct a record with nested, nullable or list fields as an entity, and entity splitting cannot put a nullable field in its own table without a nullable column. (That finding comes from the design round's probe; it was not re-run for this guide.) Round 5 replaced the design:
  - `OutboxEvent<TEvent>()` maps each table as an EF Core shared-type entity of `Dictionary<string, object>` (a property bag), one per table name (`MapEvent`, `EventingModel.cs:152-200`) [E6, E7];
  - rows are written and read as dictionaries (`OutboxWriter.cs:72`, `OutboxDispatcher.cs:245-247`);
  - `RecordFactory` builds the record the way the codec does (`EventLayout.cs:444-498`).
- **Rejected:** the record as the entity, with a parameterless-constructor constraint on every event type.
- **Every column is required.** The model test checks that no outbox property is nullable (`OutboxRulesTests.cs:46-47`).
- **Decimals as invariant text.** A converter keeps a decimal's scale, so `1.50` comes back as `1.50` and the rebuilt event encodes to the same bytes (`EventingModel.cs:33-35, 172-173`) [E12].
- **Doubles as their bits.** A converter stores a double as its IEEE 754 bit pattern, a 64-bit integer (`BitConverter.DoubleToInt64Bits`, `EventingModel.cs:37-43, 174-175`) [E12, E23]. The code's comment gives the reason: SQLite stores a NaN as NULL and may store an integral REAL as an integer, which loses the sign of -0.0 (taken from the comment; not checked against the SQLite documentation for this guide). With the bits, every double comes back exactly. Test: `OutboxReviewFixTests.cs:243` (NaN, the infinities and -0.0 round-trip byte for byte).
- **Versions (a review fix).** Each version of an event has tables of its own, so a row is always read back with the layout it was written with. A module maps the version it writes with `OutboxEvent<T>()` and an older version still in its outbox with `OutboxEventDraining<T>()` (`EventingModel.cs:120-136`). The writer refuses a draining version; the dispatcher publishes each row as its own version (Flow 8).
- **One prefix source.** The writer and the dispatcher read the outbox's table prefix from the model, through `EventingModel.OutboxPrefixOf` (`EventingModel.cs:142-150`; `OutboxWriter.cs:29`, `OutboxDispatcher.cs:237`), not from the context's own prefix. Test: `OutboxVersioningTests.cs:106`.
- **`AggregateType` is only in `outbox_aggregate_sequences`** (a round 6 build choice). In `outbox_messages` the aggregate id is not a key, so "AggregateId → AggregateType" there would be a dependency on a determinant that is not a candidate key, which BCNF forbids.
- **The copied `AggregateId` (round 5).** The event's own table has an `AggregateId` column because the event record has that wire field, so the event's row holds every field of the event.
  - It repeats `outbox_messages.AggregateId`, so it carries a written reason (`EventingModel.cs:176-178`): the `CopyReason` annotation that `IsCopiedBecause` writes (`src/Crossdock.Infrastructure/Normalization/NormalizationAnnotations.cs:26, 95-99`).
  - The writer fills both from the same event. No save-time check compares them.
- **Functional dependencies** are declared with the normalization annotations (`EventingModel.cs:56, 68-69, 88-89, 97, 112, 194-195`), so `NormalizationRules` checks the outbox, event and inbox tables (`OutboxRulesTests.cs:29`).

#### One exchange per producing module (decision 3)

- **Design:** each producing module publishes to one direct exchange, `<module>.events` (`Events/EventBus.cs:26, 30`). The routing key is the event's wire name; the record key is the aggregate id, so MSG 4 delivers one aggregate's events in order (class comment, lines 16-23).
- **Rejected:** a topic per module; a topic per event type.
- **Trade-off:** an exchange stores each event once in its log and writes a pointer per bound queue (MSG 3), so a second handler of the same event costs a pointer, not a copy.

#### One queue, group, inbox key and dead-letter queue per handler (decision 9, round 6)

- **Design:** each handler gets its own queue and consumer group, both named `<consumer module>.<handler name>` (`Events/EventBus.cs:32, 75`), its own inbox key (the handler's row in `inbox_handlers`), and the MSG 5 retries and dead-letter queue of its subscription. So one handler's poison event never holds up another handler of the same event.
- **Registered once (a review fix).** `AddEventHandler` refuses a second handler with the same module and handler name, which would share the first one's queue, group and inbox key, and the same handler class for the same event again (`EventHandlerRegistrations`, `EventingServiceCollectionExtensions.cs:68-97`). Test: `OutboxReviewFixTests.cs:222`.
- **Partitions (round 6):** the queue is declared with the MSG 2/3 default partition count and auto-scaling on (`EventBus.cs:82-84`; `DeclareQueue`'s default is 1 partition, `Exchanges/ExchangeModel.cs:197-199`).
  - The record key is the aggregate id, so a split spreads aggregates over partitions, and so over the handler's instances, while each aggregate stays in order. Test: `OutboxBehaviourTests.Two_instances_of_a_handler_share_its_queue_once_it_has_split_and_each_aggregate_stays_in_order` (line 68).
  - The starting partition count is to be decided in the MSG 9 performance round.
- **Rejected:** one subscription per consuming module.

#### Per-aggregate order, and holding an aggregate on failure (decision 10, round 5)

- **Order on the producing side:** each aggregate's events get a gapless sequence from 1, kept in `outbox_aggregate_sequences` (`OutboxWriter.cs:43-56`).
  - `LastSequence` is a concurrency token (`EventingModel.cs:55`) [E10]: two transactions that read the same number cannot both commit. The second gets a `DbUpdateConcurrencyException` [E22] and commits nothing (`OutboxBehaviourTests.cs:118`).
  - The dispatcher publishes one aggregate's events one at a time, in sequence order (`OutboxDispatcher.cs:170-206`).
- **Hold:** a failed publish holds that aggregate: its later events wait with it, while every other aggregate continues (`OutboxDispatcher.cs:191-195, 270-287`).
  - Any exception while one of the aggregate's events is read, rebuilt or published (the database, the probe or the publisher threw) holds the aggregate too, as if the broker were unavailable (lines 151-156). So one aggregate's failure never stops the pass (a review fix). Test: `OutboxReviewFixTests.cs:114`.
  - The events of the aggregate the broker already has are deleted in a `finally` block, whatever happened after them, so they are not published again (lines 157-162). A failed delete holds the aggregate (lines 223-227).
  - The hold lasts 100 ms after the first failure, doubling after each failure in a row, up to 30 s (`OutboxOptions.Backoff`, `EventingOptions.cs:33-34, 85-90`).
  - A publish that succeeds releases it (line 197).
  - At the end of a pass, a hold that had ended before the pass began and was not renewed is dropped: the pass found no event of its aggregate, for example because another instance published them (`DropStaleHolds`, lines 128, 295-306). Kept, it would make every wait end at once.
  - `NextWait` never returns less than 1 ms (`MinimumWait`, lines 308-334), and a hold that had ended before the last pass began does not shorten the wait, so a failing pass never spins. Test: `OutboxReviewFixTests.cs:151`.
  - Test: `OutboxBehaviourTests.cs:213`: holds of 100 ms, then 200 ms; the other aggregate is handled meanwhile; the held one continues in order once the broker accepts it.
- **NoRoute (round 5):** when no handler's queue is bound to the event yet, the broker stores nothing and returns `Unroutable` (`Exchanges/ExchangeBroker.cs:489-494`). `EventBus` maps that to `NoRoute` (`Events/EventBus.cs:57-58`), and the dispatcher holds the aggregate like any failure. Its events stay in the outbox, logged at Information level (`OutboxDispatcher.cs:282-283, 344-345`). Test: `OutboxBehaviourTests.cs:248` (held as NoRoute, then delivered once a handler subscribes).
- **Rejected:** stop the whole batch on a failure; for NoRoute, delete the event and log it.
- **Trade-off:** an event that can never be published (for example one whose type is not mapped in the process, `OutboxDispatcher.cs:235-236`) holds its aggregate for good, retried every 30 s with a warning.

#### Published rows are deleted after the broker's ack (decision 7)

- **Design:** once the broker has an event, its header row and every typed row are deleted in one `SaveChanges` per aggregate batch (`OutboxDispatcher.cs:209-228`).
  - The dispatcher removes each typed row itself, children first (lines 213-217), rather than leaving it to the foreign keys' cascade (`EventingModel.cs:184, 191`) [E11]. So every delete passes through the change tracker and is change-logged with the actor `system:outbox:<module>` (`OutboxBehaviourTests.cs:516-517`).
  - The change log keeps the history (rule 7).
- **Why a sequence table:** the published rows are gone, so the next sequence number cannot come from `MAX(AggregateSequence)` (`Outbox/OutboxEntities.cs:32-36`).
- **Rejected:** mark rows as published and prune them later.
- **At least once:** a crash between the broker's ack and the delete publishes the event again, with the same id (Flow 3).

#### Inbox pruning at the queue's retained log start (decision 8, round 6)

- **Decision:** prune an inbox row once the message can no longer be redelivered to that handler's queue.
- **As built (the round 6 conformance fix):** "can no longer be redelivered" means below the queue partition's retained log start, not below the group's committed offset. An MSG 6 rewind can deliver anything the log still holds, so a row pruned at the committed offset would let a rewind run the event's effect twice (Flow 6). `EventBusSubscription.RedeliverableFromAsync` reports the log start of every partition, sealed ones included (`Events/EventBus.cs:207-228`).
- **Round 7:** a partition created after the pruner read the queue's layout keeps its rows until the next pass; position rows live as long as the queue's log retention.
- **Positions in their own table (a review fix).** One message can be delivered from several positions: a republish after a crash, a split, a redrive from the dead-letter queue. With one position column per message, pruning that position could forget a message whose other copy was still in the log. So each copy's position is its own row in `inbox_message_positions`, and a message is kept while any of them can be delivered (`EventingModel.cs:103-115`). The dead-letter queue's partitions are reported too, so a redriven copy keeps its message (`Events/EventBus.cs:222-223`).
- **The prune grace (a review fix).** A message with no position left is forgotten only once it was handled longer ago than the grace: `<Module>:Inbox:PruneGrace`, by default the queue's time retention (Flow 6). It covers a copy appended but not yet delivered when the first copy's segment went. A queue that deletes nothing by age keeps every message. The known limit is in Flow 6: retention is a minimum age, so the grace does not cover a copy that waits longer.
- **Rejected:** prune past a fixed retention; keep forever; a fixed time window.
- **Trade-off:** the inbox grows with the queue's retention, not with what is acked.

#### The non-retryable nack (round 5)

- **Problem:** bytes that cannot be decoded will not decode on a retry. Five attempts with backoff would only delay the dead letter and keep the aggregate's later events waiting.
- **Design:** an optional `retryable` flag (default true) on the MSG 5 group nack (`Groups/GroupMember.cs:64-66`; `Groups/GroupRuntime.cs:368-376`). False gives the message up at once, whatever its attempt, recorded as a NACK failure (`GroupRuntime.cs:391, 930`).
  - The runner uses it for a decode failure (`InboxHandlerRunner.cs:259-266`).
  - The event bus uses it for a record with no readable `__event.*` headers (`Events/EventBus.cs:177-181`; a round 6 build choice).
- **Rejected:** retry an undecodable event 5 times, like any failure.

#### Commit signal plus poll (decision 6)

- **Design:** the interceptor sets the module's signal after a commit that wrote outbox rows (Flow 1, step 3), and the dispatcher also looks every poll interval (1 s by default) without a signal (`OutboxDispatcher.cs:15-18`). A set signal stays set until the dispatcher resets it at the start of a pass, so a commit during a pass is never missed (`OutboxSignal.cs:7-10`).
- **Test:** `OutboxBehaviourTests.cs:139` sets the poll interval to one hour, and still sees both a plain `SaveChanges` and an explicit transaction's commit published at once.
- **Why both:** the signal is in memory. It is lost in a crash, and it only reaches a dispatcher in the same process. The poll picks up anything the signal missed (the "polling publisher" pattern [E3]); the signal removes the poll's wait from the common case.
- **Rejected:** poll only.

#### The handler runner owns the transaction

- **Design:** the runner begins the transaction, checks the inbox, runs the handler, adds the inbox rows, saves and commits; the handler only changes the DbContext (`Events.cs:19-24`; `InboxHandlerRunner.cs:239-294`). The ack comes after the commit, so a crash in between redelivers the event and the inbox skips it (Flow 3).
- **Why:** the inbox rows and the handler's effect must commit together, or neither. If the handler saved by itself, a crash before the inbox rows would run the effect twice.
- **Failures that are not the handler's (a review fix).** The runner never stops the host. It backs off, leaves its consumer group and joins again, and it does not nack, so no attempt is used up (Flow 7).
- **Trade-off:** a handler's effect must be a database change in its own module's DbContext. Anything outside the transaction (a call to another system) is not covered by the inbox.

### 3. Stack concepts

| Concept | Where the code uses it | What it is |
| -- | -- | -- |
| EF Core shared-type entity types and property bags | `OutboxEvent<TEvent>` (`src/Crossdock.Eventing/EventingModel.cs:164`); rows as `Dictionary<string, object>` (`OutboxWriter.cs:72`, `OutboxDispatcher.cs:245`) | One CLR type can back several entity types, told apart by name. EF Core uses `Dictionary<string, object>` this way for property-bag entity types, and `Set<TEntity>(name)` gives the set of one of them [E6, E7]. |
| Indexer properties and `EF.Property` | `IndexerProperty` (`EventingModel.cs:168, 171`); `EF.Property<Guid>(r, "OutboxMessageId")` in a query (`OutboxDispatcher.cs:246`) | An indexer property is mapped through the type's indexer instead of a CLR property [E7]; `EF.Property` names a property by its name in a LINQ query [E19]. |
| `SaveChangesInterceptor` and `IDbTransactionInterceptor` | `OutboxCommitInterceptor` (`OutboxSignal.cs:49-138`) | EF Core calls interceptors before and after `SaveChanges` (`SavingChanges`, `SavedChanges`, `SaveChangesFailed`) and around transaction operations (`TransactionCommitted`, `TransactionRolledBack`, and their async forms) [E8]. |
| `ConfigureDbContext` | `AddOutbox` adds the interceptor to the module's DbContext options (`EventingServiceCollectionExtensions.cs:31`) | Adds configuration to a DbContext's options from DI, on top of the configuration given to `AddDbContext` [E13]. |
| EF Core transactions | Default: the caller's `SaveChanges`. Explicit: `BeginTransactionAsync`, `CommitAsync`, `RollbackAsync` (`InboxHandlerRunner.cs:245, 262, 276, 284`) | By default every `SaveChanges` runs in a transaction; an explicit transaction lets several operations commit or roll back together [E9]. |
| Concurrency tokens | `OutboxAggregateSequence.LastSequence` (`EventingModel.cs:55`) | EF Core checks the token's original value when it updates the row; if another transaction changed it, `SaveChanges` throws `DbUpdateConcurrencyException` [E10, E22]. |
| Cascade delete | The typed rows' foreign keys (`EventingModel.cs:184, 191`); explicit removal (`OutboxDispatcher.cs:213-218`) | How EF Core and the database delete dependents with their principal [E11]. |
| Value converters | Decimal as invariant text, double as its bits (`EventingModel.cs:33-43, 172-175`) | A converter maps a property's value to and from the stored value [E12]. `BitConverter.DoubleToInt64Bits` gives a double's 64-bit pattern, and `Int64BitsToDouble` turns it back [E23]. |
| `BackgroundService` | `OutboxDispatcher<TContext>` (`OutboxDispatcher.cs:41-43`), `InboxHandlerRunner<…>` (`InboxHandlerRunner.cs:45-47`) | A hosted service whose `ExecuteAsync` runs for the life of the host; the stopping token is cancelled at shutdown [E14]. |
| SQLite transactions | Every save and every handler transaction | SQLite makes a transaction atomic: all of its changes are kept, or none [E15]. |
| `ConditionalWeakTable` | The contexts with outbox rows not committed yet (`OutboxSignal.cs:55`) | A table keyed by object that does not keep its keys alive, so the interceptor (a singleton) does not hold on to a disposed DbContext [E16]. |
| `TaskCompletionSource` as a signal; `Task.WaitAsync(TimeSpan, TimeProvider, CancellationToken)` | `OutboxSignal` (`OutboxSignal.cs:14-41`) | `TrySetResult` completes the task at most once ([R4]); `Reset` swaps in a new one with `Interlocked.CompareExchange` [E20]. `WaitAsync` with a `TimeProvider` times out on that provider's clock [E17]. |
| ASP.NET Core shared framework in a class library | `<FrameworkReference Include="Microsoft.AspNetCore.App" />` (`Crossdock.Eventing.csproj`) | A class library can use ASP.NET Core APIs (here hosting, configuration and logging) through a framework reference instead of packages [E18]. |
| Static abstract interface members | `IEvent.AggregateType`, `IEventHandler<TEvent>.HandlerName` (`Events.cs:13, 29`), read as `TEvent.AggregateType` (`OutboxWriter.cs:46`) and `THandler.HandlerName` (`InboxHandlerRunner.cs:61`) | An interface can require a static member, and generic code reads it through the type parameter ([R11]). |
| `NullabilityInfoContext` | `EventLayout.LayoutBuilder` (`EventLayout.cs:202-203, 210, 219`) | Tells a nullable reference type (`string?`) from a non-nullable one, which decides whether a field gets a subtype table. It is not thread-safe, so each layout build has its own ([R17]). |
| UUIDv7 | Outbox message ids (`OutboxWriter.cs:60`), inbox handler ids (`InboxHandlerRunner.cs:367`), both from `UuidV7.New(time)` (`src/Crossdock.Infrastructure/Keys/UuidV7.cs:13-18`) | `Guid.CreateVersion7(DateTimeOffset)` makes a time-ordered id from the given time [E21]; `UuidV7.New(time)` passes it the `TimeProvider`'s now, so a fake clock decides the id's time too. So the dispatcher's scan by id is roughly oldest first. Ids made in the same millisecond have no defined order (`rand_a` is random, [S14]); the round 6 build choice "approximate page order" accepts that, because the order within an aggregate comes from its sequence, not from the id. |

### 4. Change it yourself

For each change: run `dotnet build`, then `dotnet test tests/Crossdock.Messaging.Tests --filter "FullyQualifiedName~Events"`, then `dotnet test tests/Crossdock.Tests` (module boundaries), then the whole `dotnet test`.

#### A. Add a new event type

1. Declare it in Contracts, since a module never references another module: a record that implements `IEvent`, with `static WireName`, `static WireVersion` and `static AggregateType`, a `[WireField(1)] Guid AggregateId` and its other `[WireField]`s. `TestShipmentPlanned` shows every kind of field (`tests/Crossdock.Messaging.Tests/Events/EventsTestKit.cs:42-59`). Without a `Guid AggregateId` wire field the layout is refused (`EventLayout.cs:166-168`; test `OutboxMappingTests.cs:140`).
2. In the producing module's DbContext `OnModelCreating`: `modelBuilder.ApplyOutbox(TablePrefix)` once, then `modelBuilder.OutboxEvent<TheEvent>()` (`EventsTestKit.cs:90-93`). `OutboxEvent` throws if `ApplyOutbox` was not called first (`EventingModel.cs:155-157`).
3. Tables: the test contexts create theirs with `EnsureCreated` (`EventsTestKit.cs:248-256`). A production module adds a migration (`dotnet ef migrations add`, see [Setup and Run](Setup-and-Run#database-migrations)), with no SQL in it (rule 6).
4. Raise it: `await outbox.AddAsync(theEvent)` with the scoped `OutboxWriter<TContext>`, then the module's own `SaveChangesAsync` (`demos/Crossdock.Messaging.Demo/Scenarios/OutboxScenarios.cs:212-221`).
5. Risks:
   - two field names that would give one column name are refused (`EventLayout.cs:170-175`; test `OutboxMappingTests.cs:147`);
   - two types with the same wire name and version are refused (`EventLayout.cs:114-116`; test `OutboxMappingTests.cs:132`);
   - the table name comes from the wire name and version, so renaming the wire name or raising the version makes new tables;
   - add the new tables to the [Data Model](Data-Model) page.

#### B. Add a handler

1. Write a class that implements `IEventHandler<TheEvent>`, with a `static HandlerName` (wire-name rules) and a `HandleAsync` that changes the module's DbContext and never calls `SaveChanges` (`ReserveStockHandler`, `EventsTestKit.cs:166-184`).
2. In the consuming module's DbContext: `modelBuilder.ApplyInbox(TablePrefix)` (`EventsTestKit.cs:148`).
3. Register it: `services.AddEventHandler<TheContext, TheEvent, TheHandler>(consumingModule, producingModule)` (`EventsTestKit.cs:337`). Its queue and group are `<consumingModule>.<HandlerName>`.
4. Risks:
   - a second handler with the same module and `HandlerName`, or the same handler class for the same event again, is refused at registration with an `InvalidOperationException` (`EventingServiceCollectionExtensions.cs:83-96`; test `OutboxReviewFixTests.cs:222`);
   - renaming `HandlerName` makes a new queue, group and inbox key: the new queue gets only events published after it is bound, and the old queue keeps its messages;
   - the effect is idempotent only if it is a change to this DbContext; a call to another system inside `HandleAsync` runs again on a retry.

#### C. Change the poll interval (or another setting)

1. For one deployment, set `<module>:Outbox:PollInterval`: a positive duration in the "c" format, for example `00:00:00.250` (`EventingOptions.cs:19-31, 92-100`). The test at `OutboxBehaviourTests.cs:145` sets `producer:Outbox:PollInterval` to `01:00:00`.
2. To change the default for every module: `OutboxOptions.DefaultPollInterval` (`EventingOptions.cs:14`).
3. What to know: the poll matters only when the signal is missed (a crash, another process) and for holds. `NextWait` already wakes early when a hold ends (`OutboxDispatcher.cs:314-331`). A shorter interval adds an outbox query per interval while the app is idle.
4. The other keys are listed in [Setup and Run](Setup-and-Run#outbox-and-inbox-settings-msg-9).

#### D. Add a field to an event (a new wire version with an upgrade)

1. On the consuming side this works as for a request type (MSG 8 chapter, change C). Keep the old record under a new type name, with the same wire name and version; make the new record with `WireVersion` one higher and the field at the next ordinal; register `WireMessages.RegisterUpgrade<TheEventV1, TheEvent>(old => …)` (`src/Crossdock.Eventing/Wire/WireMessages.cs:40-46`). The runner decodes with `WireMessages.Decode<TEvent>` (`InboxHandlerRunner.cs:259`), which upgrades older payloads. `OutboxVersioningTests.cs:31-32` registers such an upgrader.
2. On the producing side (Flow 8):
   - map the new version with `modelBuilder.OutboxEvent<TheEvent>()` and keep the old one with `modelBuilder.OutboxEventDraining<TheEventV1>()` (`EventingModel.cs:126-136`). The new version gets its own tables, `outbox_event_<name>_v2` and so on;
   - add a migration for the new tables;
   - the writer now refuses the old version (`OutboxWriter.cs:32-33`), and the dispatcher publishes each old row as v1, which consumers upgrade;
   - in a later release, once no v1 row is left in the outbox, remove the `OutboxEventDraining` call and drop the v1 tables. A v1 row whose type is no longer mapped is refused as `Invalid` and holds its aggregate (`OutboxDispatcher.cs:235-239`).
3. Deploy the consumers with the upgrader before the producer writes the new version.
4. Tests: add both directions to `tests/Crossdock.Messaging.Tests/RequestReply/WireCodecTests.cs`, a mapping test like `OutboxMappingTests.cs:42` for the new layout, and a drain test like `OutboxVersioningTests.cs:35`.

### 5. Explain it

#### 2-minute version

When the orders module saves an order, other modules (the warehouse, billing) must hear about it. Saving the order and sending a message touch two different systems, so a crash can leave one done and the other not: a lost event, or an event about an order that was never saved.

- **The outbox** fixes the sending side. The module writes the event into its own database, in the same transaction as the order: an outbox row, and the event's fields in normal tables (no JSON). Either both commit or neither does.
- **The dispatcher**, a background service, then publishes committed events to the broker and deletes them. A commit wakes it at once; it also looks every second, in case a wake-up was lost. If a publish fails, only that order's events wait, with a backoff from 100 ms to 30 s. One order's events always go out in order.
- **The inbox** fixes the receiving side. The dispatcher can publish an event twice (a crash after the broker has it, before its row is deleted). Each handler records the event's id in its own database, in the same transaction as its own changes, and skips an id it already has. So each handler's effect happens once.
- **Failures.** A handler that keeps failing is retried 5 times, then the event goes to that handler's dead-letter queue. A payload that cannot be decoded goes there at once.
- **The proof.** The tests show the four promises: an event committed before a stop or a hard kill is delivered after the restart; a duplicate has its effect once; a handler failing 5 times leaves the event in its dead-letter queue; a rolled-back transaction publishes nothing.

#### 10-minute version

Add to the 2-minute version:

1. **Where the code lives.** Contracts has the event and handler interfaces and two ports, `IEventPublisher` and `IEventSubscriber`. A new shared project, `Crossdock.Eventing`, has the tables, the writer, the dispatcher and the handler runner; it references only Contracts and Infrastructure. The Messaging module implements the two ports (`EventBus`). So a module that raises an event and one that handles it never reference each other, or the broker.
2. **Tables.** They are opt-in per module, with the module's table prefix:
   - `outbox_messages`: one row per waiting event;
   - `outbox_aggregate_sequences`: the last sequence per aggregate, a concurrency token;
   - one table per event type and version, built from its wire fields: nested fields inline, optional fields and lists in their own tables;
   - `inbox_handlers`, `inbox_messages` (the handler, the message id and when it was handled) and `inbox_message_positions` (each queue position a copy of the message came from).

   All are in BCNF with no nullable columns, all are change-logged, and every query the dispatcher and the runners issue uses an index (`OutboxRulesTests`).
3. **Topology.** One direct exchange per producing module, `<module>.events`; routing key = event name; record key = aggregate id. Each handler has its own queue and consumer group, `<module>.<handler>`. So MSG 4 delivers one aggregate's events one at a time and in order, across splits, and MSG 5 gives each handler its own retries and dead-letter queue.
4. **Headers.** Each event carries reserved `__event.*` headers (version, message id, aggregate id, sequence, time, correlation id, source module), which producers cannot forge.
5. **Crash windows.**
   - After the commit, before the publish: the row waits and is published on restart.
   - After the broker has it, before the delete: published again with the same id, skipped by the inbox.
   - After the handler's commit, before its ack: delivered again, skipped by the inbox.

   Kill tests use real process kills for the first two.
6. **Pruning.** A position row is kept while the handler's queue, or its dead-letter queue, can still deliver from that position, even through an MSG 6 rewind or an MSG 5 redrive. It is deleted once retention has removed the position from the log. A message is forgotten once it has no position left and was handled longer ago than the prune grace (by default the queue's retention). Retention is a minimum age, so a copy that waits undelivered longer than that can still run the handler twice; that is planned for the CrossDB restructure (JAM-919).
7. **Failures outside the handler.** If the database or the broker throws, the runner backs off, leaves its consumer group and joins again. It never stops the host and never uses up an attempt.
8. **Holds.** A publish that fails or throws (including "no handler bound yet") holds only that aggregate, with backoff, while every other aggregate goes on.
9. **Versions.** Each event version has its own tables. An old version is kept mapped, only to drain, until its rows are published; consumers upgrade it.
10. **Performance.** Rule 17 benchmarks against the hardware's flush limit; the numbers are in the proof, not on this page.

### 6. Q&A drill

1. **Q: Why not publish to the broker right after `SaveChanges`?**
   A: That is a dual write. A crash between the commit and the publish loses the event; a publish before a failing commit announces something that never happened. The outbox makes the event part of the local transaction and publishes it afterwards [E1].

2. **Q: Is delivery exactly once?**
   A: No. Publishing is at least once: a crash after the broker has the event and before its row is deleted publishes it again (`OutboxDispatcher.cs:37-38`, remarks). Each handler's effect happens once per event, because the inbox message row commits in the same transaction as the effect, keyed by (handler, message id) [E2, E5]. Tests: `OutboxBehaviourTests.cs:274, 296`, `OutboxKillTests.cs:43`.

3. **Q: Why is the message id the outbox row's id?**
   A: So every republish of one event carries the same id; the inbox can only recognise a duplicate by it (`OutboxWriter.cs:60`, `OutboxDispatcher.cs:256`; `Events.cs:35, 47`).

4. **Q: How do you keep one aggregate's events in order?**
   A: Gapless sequences per aggregate, with a concurrency token. The dispatcher publishes an aggregate's events one at a time in sequence order, and a failure holds the later ones. The record key is the aggregate id, so the broker delivers one key's messages one at a time, in order (MSG 4). Tests: `OutboxBehaviourTests.cs:21` (4 concurrent writers on 3 aggregates) and `:68` (two handler instances after a split).

5. **Q: What if an event is published before anyone subscribes?**
   A: The broker stores nothing and returns Unroutable. The dispatcher holds the aggregate as `NoRoute` and keeps the event in the outbox until a queue is bound (`OutboxBehaviourTests.cs:248`). Dropping it would lose events just because a consumer was deployed later.

6. **Q: Why prune the inbox at the queue's log start and not at what the group has acked?**
   A: An MSG 6 rewind can deliver anything still in the queue's log. A row pruned below the committed offset could be needed again, and the effect would run twice. Below the log start nothing can be delivered again (`Events/EventBus.cs:207-228`; test `OutboxBehaviourTests.cs:383`).

   *Follow-up: why a separate positions table?* One message can have several copies at different positions (a republish, a split, a redrive). The message is kept while any copy can be delivered, so each position is its own row (`EventingModel.cs:103-115`; tests `OutboxReviewFixTests.cs:32, 77, 279`).

   *Follow-up: is the inbox then exact?* Not quite. A message with no position left is forgotten after the prune grace, by default the queue's retention. Retention is a minimum age, so a copy that waits undelivered longer than that would run the handler twice. That limit is planned for the CrossDB restructure (JAM-919, under JAM-910).

7. **Q: Why does an undecodable event skip the retries?**
   A: Its bytes will not change, so every retry fails the same way and keeps the aggregate's later events waiting longer. A non-retryable nack dead-letters it at once (`InboxHandlerRunner.cs:259-266`; `GroupRuntime.cs:930`).

8. **Q: Two requests raise an event for the same order at the same time. What happens?**
   A: Both read the same `LastSequence`. The first commit wins; the second fails with `DbUpdateConcurrencyException` [E22] and commits nothing, neither its business change nor its event, and the caller runs its unit of work again (`OutboxBehaviourTests.cs:118`; the retry loop in the test at lines 37-48).

9. **Q: Why both a signal and a poll?**
   A: The signal is in memory and in one process: lost in a crash, invisible to another process. The poll catches what it misses; the signal saves the poll's delay in the normal case (`OutboxBehaviourTests.cs:139`).

10. **Q: Why is the event stored in tables and not as its encoded bytes?**
    A: Rule 5: no blobs or JSON columns, and optional facts in subtype tables. The bytes are made from the rows at publish time (`OutboxDispatcher.cs:254`).

11. **Q: Why a new project instead of putting this in Infrastructure?**
    A: The outbox needs Contracts types, and Infrastructure references no project (`arch/tools/arch-fitness/src/checks.rs:311`; `ModuleBoundaryTests.cs:32` before ARCH 1). Eventing references Contracts and Infrastructure only (`checks.rs:13, 310`; `ModuleBoundaryTests.cs:23` before ARCH 1).

12. **Q: Does the fake clock drive the outbox like the broker?**
    A: Yes. `OccurredAt`, `HandledAt`, the holds and the waits use the injected `TimeProvider` (`OutboxWriter.cs:65`, `InboxHandlerRunner.cs:273`, `OutboxDispatcher.cs:267, 277`, `OutboxSignal.cs:34`). The ids do too: they come from `UuidV7.New(time)` (`OutboxWriter.cs:60`, `InboxHandlerRunner.cs:367`), which passes the provider's now to `Guid.CreateVersion7` (`src/Crossdock.Infrastructure/Keys/UuidV7.cs:13-18`) [E21]. `ClockGuardTests` scans Eventing as well as the Messaging module (`tests/Crossdock.Messaging.Tests/ClockGuardTests.cs:36-50`), and it fails on `UuidV7.New` without a `TimeProvider`.

### 7. Glossary

| Term | Meaning |
| -- | -- |
| Dual write | Writing to two systems (a database and a broker) without one transaction over both. |
| Transactional outbox | Writing the event to a table in the same local transaction as the change, and publishing it from there afterwards [E1]. |
| Inbox, idempotent consumer | A table of the message ids a handler has processed, written in the handler's transaction, so a redelivered message is skipped [E2, E5]. |
| Inbox position | A row of `inbox_message_positions`: a queue partition and offset a copy of a handled message was delivered from. |
| Prune grace | How long after handling a message the inbox keeps it at least, even with no position left: `<Module>:Inbox:PruneGrace`, by default the handler queue's time retention. |
| Aggregate | The thing an event is about (an order, a shipment), identified by a UUIDv7; its events are ordered. |
| Aggregate type | The kind of aggregate (`IEvent.AggregateType`), stored once per aggregate in `outbox_aggregate_sequences`. |
| Aggregate sequence | An event's position among its aggregate's events, from 1, with no gaps. |
| Message id | The outbox row's UUIDv7: the same on every republish; with the handler, the inbox key. |
| Outbox row (header) | A row of `outbox_messages`: the event's id, aggregate, sequence, name, version, time and correlation id. |
| Event table | The table of one event version, `outbox_event_<name>_v<version>`, with its fields; plus its optional and list tables. |
| Current version, draining version | The one version of an event a module writes (`OutboxEvent<T>()`), and an older version kept mapped only so its waiting rows are published (`OutboxEventDraining<T>()`). |
| Property bag | An entity stored as `Dictionary<string, object>`, one key per column [E7]. |
| Shared-type entity type | An entity type named by a string, so one CLR type can back many tables [E6]. |
| Dispatcher | `OutboxDispatcher<TContext>`: the hosted service that publishes a module's committed events. |
| Commit signal | `OutboxSignal`: set after a commit that wrote outbox rows; it wakes the dispatcher. |
| Poll interval | How long the dispatcher waits without a signal before it looks anyway (1 s). |
| Hold | An aggregate whose publish failed: its events wait for a backoff (100 ms doubling to 30 s). |
| NoRoute | The publish error when no handler's queue is bound to the event yet. |
| Event exchange | `<module>.events`: the direct exchange of a producing module. |
| Handler queue, handler group | `<consumer module>.<handler name>`: the queue and the consumer group of one handler. |
| Handler runner | `InboxHandlerRunner<TContext, TEvent, THandler>`: the hosted service that runs one handler. |
| Duplicate skip | A delivery whose (handler, message id) is already in the inbox: acked without running the handler. |
| Retryable nack | A nack that counts as a failed attempt and is retried; a non-retryable one is dead-lettered at once. |
| Pruning | Deleting the inbox positions the handler's queue and dead-letter queue can no longer deliver again, then the messages with no position left that are older than the prune grace. |
| Retained log start | The lowest offset a partition's log still holds; nothing below it can be delivered, retried or rewound to. |
| `__event.*` headers | The reserved headers of an event record; producers may not set them. |
| Upgrade | A function from one wire version of a type to the next (`WireMessages.RegisterUpgrade`). |
| Copied column | A column that repeats another table's fact, with a written reason (`IsCopiedBecause`); here the event table's `AggregateId`. |
| At least once | Delivered one or more times, never zero. |

### 8. Exercises (with answers)

1. **Read:** in `OutboxDispatcher.ExecuteAsync`, why is the signal reset before the pass (`OutboxDispatcher.cs:67`) and not after it?
   *Answer:* a commit during the pass sets the signal again, so the wait at line 83 returns at once and the next pass picks that event up. Resetting after the pass would clear that signal, and the event would wait for the poll interval (`OutboxSignal.cs:7-10`).

2. **Compute:** with the default options, how long is an aggregate held after its 1st, 5th, 9th and 10th failed publish in a row?
   *Answer:* 100 ms, 1,600 ms, 25,600 ms and 30,000 ms: 100 ms × 2^(failures − 1), capped at 30 s (`OutboxOptions.Backoff`, `EventingOptions.cs:33-34, 85-90`). The test checks the first two, 100 and 200 ms (`OutboxBehaviourTests.cs:237`).

3. **Read:** which tables does `OutboxEvent<T>()` map for version 1 of an event named `orders.line-added`, with the wire fields `Guid AggregateId` (ordinal 1), `IReadOnlyList<Line> Lines` (2) and `string? Note` (3), where `Line` has `string Sku` (1) and `string? Lot` (2)? Give each table's key and other columns.
   *Answer:* in this order, each with the module's prefix in front (`EventLayout.cs:127-128, 245-299`):
   - `outbox_event_orders_line_added_v1`: key `OutboxMessageId`; column `AggregateId`;
   - `outbox_event_orders_line_added_v1_lines`: key (`OutboxMessageId`, `Position`); column `Sku`;
   - `outbox_event_orders_line_added_v1_lines_lot`: key (`OutboxMessageId`, `Position`); column `Value`;
   - `outbox_event_orders_line_added_v1_note`: key `OutboxMessageId`; column `Value`.

   Compare `OutboxMappingTests.cs:22-36`.

4. **Read:** in `TestShipmentPlanned`'s own table, why is there no `Note` or `Priority` column (`OutboxMappingTests.cs:27-30`)?
   *Answer:* both are nullable (`string?`, `int?`), so each has its own subtype table with a row only when it has a value (`EventLayout.cs:215-221, 278-284`). Rule 5: optional facts in subtype tables, no nullable columns.

5. **Read:** what does `RedeliverableFromAsync` report for a sealed partition whose log retention has deleted it entirely, and what happens to that partition's inbox rows?
   *Answer:* `long.MaxValue` (`Events/EventBus.cs:207-211, 227`), so every position row of that partition is below it and is deleted (`InboxHandlerRunner.cs:190`). A message whose last position went is forgotten once it was handled longer ago than the prune grace (`InboxHandlerRunner.cs:221-223`).

6. **Read:** a module saves inside an explicit transaction and commits it. Which interceptor method sets the signal, and why not `SavedChanges`?
   *Answer:* `TransactionCommitted` (`OutboxSignal.cs:93-99`). In `SavedChanges` the transaction is still open (`Database.CurrentTransaction` is not null, line 120), so the rows are not committed yet and could still roll back.

7. **Run:** `dotnet run --project demos/Crossdock.Messaging.Demo -- outbox-duplicate`. How much stock is reserved for SKU-0007 at the end, and how many inbox message rows are there?
   *Answer:* 3 (not 6) and 1. The scenario places an order of 3, publishes the same event again and checks that the second delivery was skipped (`demos/Crossdock.Messaging.Demo/Scenarios/OutboxScenarios.cs:327-348`). Its success check, `DemoRunner.Succeeded(OutboxDuplicateOutcome)`, requires `Reserved: 3` and `InboxRows: 1`.

8. **Change (reasoning from the code; not run for this guide):** delete the inbox lookup in `InboxHandlerRunner.HandleAsync` (lines 247-257). Is the stock now reserved twice for a duplicate?
   *Answer:* no, but the duplicate ends in the dead-letter queue.
   - The handler runs again, and `SaveChangesAsync` (line 275) tries to insert a second inbox message row with the same primary key (HandlerId, MessageId) (`EventingModel.cs:95`).
   - SQLite refuses the duplicate key, EF Core throws a `DbUpdateException`, and the catch at line 282 rolls the whole transaction back (the second reservation too) and nacks as retryable. After 5 attempts the duplicate is dead-lettered.
   - Tests that wait for a duplicate skip, for example `OutboxDoneWhenTests.The_same_event_delivered_twice_has_its_effect_once`, would fail.

   The primary key is a second line of defence; the lookup is what makes a duplicate a clean skip.

### Performance

Measured on SQLite on 2026-12-08 (one machine: Intel Core Ultra 9 185H, Windows 11, .NET SDK 10.0.404, SQLite 3.53.3, `synchronous=FULL`). These numbers are interim: Messaging moves onto CrossDB in JAM-910, and MSG 9's benchmarks are re-run there in JAM-919. Commands: `dotnet run -c Release --project benchmarks/Crossdock.Messaging.Benchmarks -- outbox` (end to end, 5 runs, medians) and `-- outbox-bdn` (BenchmarkDotNet).

- **The limit:** a 4 KiB write plus `Flush(true)` takes 1.470 ms (p50) on the same disk. A 1-row SQLite commit takes 1.482 ms in WAL mode and 4.937 ms in DELETE mode (the app's mode today). Every event commits three times: the write, the dispatcher's delete and the handler's inbox commit.
- **Outbox write** (one order and its event, p50 at 22/s): 3.65 ms in WAL mode, 2.17 ms above one commit; 8.48 ms in DELETE mode, 3.54 ms above. The commit itself is 1.81 ms and 5.11 ms.
- **Throughput at saturation** (8 writers): 121.3 events/s in WAL mode (17% of the 731/s commit floor) and 45.0 in DELETE mode (24% of 185/s).
- **Latency at 22/s**, commit to handled, p50: 10.22 ms in WAL mode, of which 5.58 ms is the handler's queue wait.
- **Duplicate skip:** 15.6 ms in both modes; what sets it was not measured.
- **A known cost:** the review fix that records each copy's queue position (Flow 6) adds 13 SQL commands per handled event. At saturation in WAL mode the handler's queue wait rose from about 10 ms to 26–86 ms (an A/B test, 5 runs each way). The user accepted it on SQLite; it is recorded on JAM-904 and JAM-919.
- **Tech-debt tickets:** JAM-901 to JAM-909, all blocked by JAM-910.

The full results, the gaps per stage, the regressions against the earlier run and how each was run are in the JAM-164 proof (`docs/proof/JAM-164.md`, Performance).

### Sources (MSG 9)

- [E1] microservices.io, Pattern: Transactional outbox. https://microservices.io/patterns/data/transactional-outbox.html
- [E2] microservices.io, Pattern: Idempotent Consumer. https://microservices.io/patterns/communication-style/idempotent-consumer.html
- [E3] microservices.io, Pattern: Polling publisher. https://microservices.io/patterns/data/polling-publisher.html
- [E4] Enterprise Integration Patterns, Guaranteed Delivery. https://www.enterpriseintegrationpatterns.com/patterns/messaging/GuaranteedMessaging.html
- [E5] Enterprise Integration Patterns, Idempotent Receiver. https://www.enterpriseintegrationpatterns.com/patterns/messaging/IdempotentReceiver.html
- [E6] EF Core, Entity types: shared-type entity types. https://learn.microsoft.com/en-us/ef/core/modeling/entity-types#shared-type-entity-types
- [E7] EF Core, Shadow and indexer properties: indexer properties and property bag entity types. https://learn.microsoft.com/en-us/ef/core/modeling/shadow-properties
- [E8] EF Core, Interceptors (SaveChanges interception; database interception, including transactions). https://learn.microsoft.com/en-us/ef/core/logging-events-diagnostics/interceptors
- [E9] EF Core, Using transactions. https://learn.microsoft.com/en-us/ef/core/saving/transactions
- [E10] EF Core, Handling concurrency conflicts. https://learn.microsoft.com/en-us/ef/core/saving/concurrency
- [E11] EF Core, Cascade delete. https://learn.microsoft.com/en-us/ef/core/saving/cascade-delete
- [E12] EF Core, Value conversions. https://learn.microsoft.com/en-us/ef/core/modeling/value-conversions
- [E13] `EntityFrameworkServiceCollectionExtensions.ConfigureDbContext`. https://learn.microsoft.com/en-us/dotnet/api/microsoft.extensions.dependencyinjection.entityframeworkservicecollectionextensions.configuredbcontext
- [E14] Background tasks with hosted services in ASP.NET Core. https://learn.microsoft.com/en-us/aspnet/core/fundamentals/host/hosted-services
- [E15] SQLite, Transaction. https://www.sqlite.org/lang_transaction.html ; Atomic Commit In SQLite. https://www.sqlite.org/atomiccommit.html
- [E16] `ConditionalWeakTable<TKey,TValue>`. https://learn.microsoft.com/en-us/dotnet/api/system.runtime.compilerservices.conditionalweaktable-2
- [E17] `Task.WaitAsync(TimeSpan, TimeProvider, CancellationToken)`. https://learn.microsoft.com/en-us/dotnet/api/system.threading.tasks.task.waitasync
- [E18] Use ASP.NET Core APIs in a class library (`FrameworkReference`). https://learn.microsoft.com/en-us/aspnet/core/fundamentals/target-aspnetcore
- [E19] `EF.Property<TProperty>`. https://learn.microsoft.com/en-us/dotnet/api/microsoft.entityframeworkcore.ef.property
- [E20] `Interlocked.CompareExchange`. https://learn.microsoft.com/en-us/dotnet/api/system.threading.interlocked.compareexchange ; `Volatile.Read`. https://learn.microsoft.com/en-us/dotnet/api/system.threading.volatile.read
- [E21] `Guid.CreateVersion7`. https://learn.microsoft.com/en-us/dotnet/api/system.guid.createversion7 ; RFC 9562, section 5.7. https://www.rfc-editor.org/rfc/rfc9562
- [E22] `DbUpdateConcurrencyException`. https://learn.microsoft.com/en-us/dotnet/api/microsoft.entityframeworkcore.dbupdateconcurrencyexception
- [E23] `BitConverter.DoubleToInt64Bits` and `BitConverter.Int64BitsToDouble`. https://learn.microsoft.com/en-us/dotnet/api/system.bitconverter.doubletoint64bits ; https://learn.microsoft.com/en-us/dotnet/api/system.bitconverter.int64bitstodouble
