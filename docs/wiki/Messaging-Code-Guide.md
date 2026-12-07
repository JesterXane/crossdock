# Messaging Code Guide

_Last updated: 2026-12-07, after JAM-163 (MSG 8)._

This page teaches the code of the Messaging module (`src/Modules/Crossdock.Messaging`), the broker Crossdock builds from scratch. It is written so you can read the code, change it by hand and explain it. It grows ticket by ticket: each ticket from MSG 7 on adds its chapter here as it is built. The module overview below describes the code as it is now.

Every claim about the code points to a file, a `file:line` or a test. Paths are relative to `src/Modules/Crossdock.Messaging/` unless they start with `tests/`, `demos/` or `benchmarks/`. For the bytes on disk see [Messaging Storage Format](Messaging-Storage-Format); for the tables see [Data Model](Data-Model); for the behaviour as built see [Architecture](Architecture).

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
```

- A **topic** is a set of partition logs. Exchanges and queues are built on topics: an exchange's log and a queue's pointers are topics too (see [Architecture](Architecture)).
- **Groups** read topics and queues. **Scheduling** publishes into topics, or through exchanges for queues and exchanges.
- Metadata (topics, exchanges, queues, groups, audits) lives in SQLite through EF Core (`Data/`). The messages themselves live in the logs on disk.
- Almost everything is internal to the module, and there is no HTTP endpoint yet. Since MSG 8 the one public surface is the Contracts interface `IRequester` (`src/Crossdock.Contracts/Messaging/RequestReply.cs`), so another module can send a request without referencing Messaging. The binary codec for request and reply bodies lives in `src/Crossdock.Infrastructure/Wire/`.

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
| `RequestReply/` | `RequestReplyBroker`, `RequesterInstance`, `PendingReplies`, `Requester`, `RequestDeliveries` / `IncomingRequest`, `RequestCancellations`, `CancelLog`, `RpcHeaders`, `ReplyInbox`, `RequestReplyAudit`, `WireMessages`, `RequestReplyServices` | MSG 8: request/reply: inboxes, correlation, timeouts, cancellation, the responder side and the codec adapter. |
| `Data/` | `MessagingDbContext`, `Entities/`, `Migrations/` | The module's tables (prefix `messaging_`) and migrations. |
| `Startup/` | `MessagingDatabaseMigrator` | Applies the migrations and creates the data directory at startup (`Startup/MessagingDatabaseMigrator.cs:12-16`). |
| root | `MessagingModule.cs` | `AddMessagingModule`: registers everything. |

### Wiring and startup

- `MessagingModule.AddMessagingModule` registers the services (`MessagingModule.cs`). The broker's clock is `TimeProvider`; the real clock is registered only if nothing else was (`MessagingModule.cs:82`, `TryAddSingleton`).
- Hosted services start in this order (`MessagingModule.cs:133-140`): `MessagingDatabaseMigrator`, `ExchangeStartupService`, `SchedulerStartupService`, `RequestReplyStartupService`, `RequestReplyMaintenanceService`, `LogCleanerService`, `AutoscalerService`, `GroupCoordinatorService`. ASP.NET Core starts hosted services in registration order and waits for each `StartAsync` before the next ([hosted services](https://learn.microsoft.com/en-us/aspnet/core/fundamentals/host/hosted-services)).

### Tests, demos and benchmarks

- `tests/Crossdock.Messaging.Tests`: the module's tests. `MessagingTestHost` wires the module as the app does, against a temporary SQLite file, and can register a fake clock (`tests/Crossdock.Messaging.Tests/MessagingTestHost.cs:67-71`).
- `demos/Crossdock.Messaging.Demo`: narrated console scenarios (see [Setup and Run](Setup-and-Run)).
- `benchmarks/Crossdock.Messaging.Benchmarks`: run by hand, not in CI.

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
| `TimeProvider.System` and `TryAddSingleton` | `MessagingModule.cs:82` | `TimeProvider.System` is the real clock [S5]. `TryAddSingleton` adds a service only "if the service type hasn't already been registered" [S17], so a test or the planned simulation registers its own clock first (`tests/.../MessagingTestHost.cs:67-71`). |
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
| `src/Crossdock.Contracts/Messaging/RequestReply.cs` | What a caller sees: `IRequest<TReply>`, `RequestTarget` (Topic, Queue, Exchange), `SendOptions`, `RequestErrorCode`, `RequestError`, `IPendingRequest<TReply>` and `IRequester` (120 lines) |
| `src/Crossdock.Contracts/Wire/IWireMessage.cs` | `IWireMessage` (static abstract `WireName` and `WireVersion`) and `[WireField(ordinal)]` |
| `RequestReply/RequestReplyBroker.cs` | The core (823 lines): startup, attach, send, cancel, reply, drain and the read position, the dead-letter reply, maintenance and inbox expiry. Its class comment (lines 33-52) is the design in one page. |
| `RequestReply/PendingReplies.cs` | One instance's waiting callers by correlation id, with one timer for all deadlines, and the memory of ended waits that classifies late replies |
| `RequestReply/RequesterInstance.cs` | One app instance's handle: its inbox, its pending table, its heartbeat |
| `RequestReply/Requester.cs` | `IRequester` for a scope (the caller's actor), and the mapping from a wait's end to `Result<TReply, RequestError>` |
| `RequestReply/IncomingRequest.cs` | The responder side: `RequestDeliveries.Open<TRequest>` and `IncomingRequest<TRequest>.ReplyAsync` |
| `RequestReply/RequestCancellations.cs`, `RequestReply/CancelLog.cs` | The cancel set and its log `__rpc.cancels` (the format is in the comment, `CancelLog.cs:15-32`) |
| `RequestReply/RpcHeaders.cs` | The `__rpc.` headers (table in the comment, lines 23-37) |
| `RequestReply/RequestReplyAudit.cs` | Writes the exception rows in the background, in batches; retries a failed batch with backoff and never drops one |
| `Groups/Offsets/OffsetRecord.cs`, `Groups/Offsets/OffsetsStore.cs` | Record type 5 of `__consumer_offsets`: an inbox's read position (`OffsetRecord.InboxReadType`, `OffsetsStore.InboxReadPositions`) |
| `RequestReply/WireMessages.cs`, `src/Crossdock.Infrastructure/Wire/` | The codec: the adapter that reads the Contracts declarations, and the codec itself (`WireSchema.cs`, `WireValueCodecs.cs`, `WireBuffers.cs`) |
| `Groups/GroupRuntime.cs:1027-1031, 1108-1123`; `Groups/GroupRuntime.DeadLetters.cs:588-596` | Where a consumer group skips a cancelled request and sends the dead-letter reply |

#### Flow 1: one round trip

1. A caller in any module asks for `IRequester` (scoped, `MessagingModule.cs:129`) and calls `RequestAsync<PriceQuery, PriceQuote>(new RequestTarget.Queue("price-checks"), query, TimeSpan.FromMinutes(2))` (`Requester.cs:92`). `Requester` is built with the scope's `IActorContext`, so the broker knows who asked.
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

1. Add the value to `RequestErrorCode` (`src/Crossdock.Contracts/Messaging/RequestReply.cs:40-74`), with its doc comment.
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
