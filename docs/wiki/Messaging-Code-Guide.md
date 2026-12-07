# Messaging Code Guide

_Last updated: 2026-12-07, after JAM-162 (MSG 7)._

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
```

- A **topic** is a set of partition logs. Exchanges and queues are built on topics: an exchange's log and a queue's pointers are topics too (see [Architecture](Architecture)).
- **Groups** read topics and queues. **Scheduling** publishes into topics, or through exchanges for queues and exchanges.
- Metadata (topics, exchanges, queues, groups, audits) lives in SQLite through EF Core (`Data/`). The messages themselves live in the logs on disk.
- Everything is internal to the module: no Contracts type and no HTTP endpoint yet.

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
| `Data/` | `MessagingDbContext`, `Entities/`, `Migrations/` | The module's tables (prefix `messaging_`) and migrations. |
| `Startup/` | `MessagingDatabaseMigrator` | Applies the migrations and creates the data directory at startup (`Startup/MessagingDatabaseMigrator.cs:12-16`). |
| root | `MessagingModule.cs` | `AddMessagingModule`: registers everything. |

### Wiring and startup

- `MessagingModule.AddMessagingModule` registers the services (`MessagingModule.cs`). The broker's clock is `TimeProvider`; the real clock is registered only if nothing else was (`MessagingModule.cs:71`, `TryAddSingleton`).
- Hosted services start in this order (`MessagingModule.cs:112-117`): `MessagingDatabaseMigrator`, `ExchangeStartupService`, `SchedulerStartupService`, `LogCleanerService`, `AutoscalerService`, `GroupCoordinatorService`. ASP.NET Core starts hosted services in registration order and waits for each `StartAsync` before the next ([hosted services](https://learn.microsoft.com/en-us/aspnet/core/fundamentals/host/hosted-services)).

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
| `Groups/GroupRuntime.cs` lines 237-284, 796-1091 | Where a consumer group picks a lane and checks expiry |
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
9. **Delivery.** The record is now in `shipments`. The consumer group's next `Poll` (`Groups/GroupRuntime.cs:237`) reads it (`Fill`, line 796) and leases it. The test asserts it arrives at tick 100, not 99, exactly once, also after a restart at tick 50 (`ScheduledDeliveryTests.cs:53-91`).

After a restart, `EnsureStartedAsync` (`MessageScheduler.cs:167`) runs `RebuildAsync` (line 233): it reads `__delay` from the start, rebuilds the index, settles interrupted releases by looking for the marker (`FindMarkerAsync`, line 308, called at line 273), writes missing audit rows (line 301), then arms the timer (lines 188-189). `SchedulerStartupService` (`Scheduling/SchedulerStartupService.cs:11`) calls it at app start.

#### Flow 2: one expiry

Example: a queue with a 10-minute TTL; a message published with its own 2-minute TTL (the `ttl` demo, `demos/Crossdock.Messaging.Demo/Scenarios/SchedulingScenarios.cs:294-357`).

1. **Stamp on the stored message.** `ExchangeBroker.PublishCoreAsync` (`Exchanges/ExchangeBroker.cs:465`) stamps the exchange-log message with `__ttl.expires-at` = now + the message's TTL (lines 496-507).
2. **Stamp on the pointer.** Each queue pointer is appended with `PointerExpiry(message)` (line 536, defined at 573): no TTL of its own, but a cap (`NotAfterMs`) at the message's expiry. `TopicLog.PublishAsync` (`Broker/TopicLog.cs:154`) computes `ExpiryStamp.ExpiresAt(now, topicTtl)` (line 165; `Scheduling/ReservedHeaders.cs:114-124`): the queue topic's TTL from now, capped by the message's expiry. The shorter wins. It adds the header to every record (lines 165-172).
3. **Buffer.** The group's `Fill` reads the pointer and `Pend` reads the lane and expiry once (`Groups/GroupRuntime.cs:1063-1069`).
4. **Check.** When the group would deliver, `NextReady` (line 988) takes the next key and checks its head message: `TimeToLive.IsExpired(expiresAt, now)` (line 1016; `Scheduling/TimeToLive.cs:30`: expired when `now >= expiry`).
5. **Expire** (line 1076): the message leaves its key's queue, is added to `KeylessPending` with a stored cause `FailureKind.Expired` and attempts = pending attempts + 1 (lines 1085-1086). The key is made ready again at once (line 1089), so its next message is not held up. The loop then looks at the next key (line 1019).
6. **Dead-letter.** After the poll, `StartPump` (line 1094) runs `PumpDeadLettersAsync` (`Groups/GroupRuntime.DeadLetters.cs:467`), which appends the letter with reason `EXPIRED` (`Groups/DeadLetters/DeadLetterFormat.cs:67,73`). In `__consumer_offsets` the cause byte is 3 (`Groups/Offsets/OffsetRecord.cs:390,474`).

Tests: `tests/Crossdock.Messaging.Tests/Scheduling/TtlTests.cs` (12 tests, lines 53-280).

#### Flow 3: one lane decision

Example: queue `picks` declared with `Lanes: LaneWeights.Default` (4:2:1), a backlog in every lane (`Scheduling/PriorityTests.cs:76`).

1. **Lane on the pointer.** A publish names its lane (`PublishToExchange.Lane`). `ExchangeBroker.Pointer` (`Exchanges/ExchangeBroker.cs:564-570`) writes `__lane` on the pointer only when the queue has lanes and the lane is not normal.
2. **The cycle.** When the queue is opened, `QueueState.Lanes` builds a `LaneCycle` from the weights (`Exchanges/ExchangeBroker.cs:20`). `LaneCycle.Build` (`Groups/Priority/LaneScheduler.cs:92-113`) runs smooth weighted round robin for one period: for 4:2:1 it gives H N H L H N H (test `Groups/LaneSchedulerTests.cs:11`).
3. **Scheduler per partition.** On each poll, `RefreshLanes` (`Groups/GroupRuntime.cs:1027`) gives the partition a `LaneScheduler` over that cycle, or none for a topic or a queue without lanes. A new scheduler is made only when the cycle object changes (line 1032), for example after `ChangeQueue` sets new weights.
4. **Ready lists.** Each partition has one ready list per lane (`PartitionState.Ready`, line 1169). `MakeReady` (line 975) puts a key in the lane of its **head** message, so a later high message never overtakes the key's earlier normal one (test `PriorityTests.cs:149`).
5. **Pick.** `NextReady` (line 988) builds the set of lanes with a ready key (lines 995-1000) and calls `LaneScheduler.Next(ready)` (`LaneScheduler.cs:156`). `Next` walks the cycle from the cursor and takes the first slot whose lane is ready, then moves the cursor past that slot (lines 161-169).
6. **Deliver** from the front of the picked lane's list (lines 1004-1022), unless the head message expired (Flow 2).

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
- **Design:** every schedule id gets at most one row per action code in `messaging_schedule_actions`: SCHEDULED, then RELEASED or CANCELLED (unique index, `Data/MessagingDbContext.cs:1060`). Cancel reads them when the id is not in the index (`EndedAsync`, `MessageScheduler.cs:440-476`, called at line 375).
- **Off the hot path:** rows go through an unbounded `Channel` to one background writer, batched, one `SaveChanges` per actor (`Scheduling/ScheduleAudit.cs:43-174`).
- **The gap between log and row:** an outcome is kept in `_recent` until its row is written (`MessageScheduler.cs:394, 404` for a cancel; `642, 651-652` for a release), so cancel answers right in that window.
- **After a crash:** every outcome tombstone carries what the audit needs (`DelayFormat.cs:200-215`), so startup writes any missing rows (`MessageScheduler.cs:289-301`). `SaveAsync` skips rows that exist (`ScheduleAudit.cs:129-138`), so writing twice adds nothing. Test: `ScheduledDeliveryTests.cs:408`.
- **Alternatives rejected:** outcomes in memory only (rebuilt from the log); keeping tombstones forever.

#### Reserved headers

- **Problem:** the expiry, the lane and the release marker must travel with the record, and producers must not forge them.
- **Design:** `__ttl.expires-at` (int64 Unix ms), `__lane` (1 byte) and `__delay.*` (`Scheduling/ReservedHeaders.cs:7-26`). Every producer entry point refuses these prefixes: `MessageBroker.PublishAsync` (`Broker/MessageBroker.cs:114`), `ExchangeBroker.PublishAsync` (`Exchanges/ExchangeBroker.cs:454-458`) and `SchedulingCommands` (`SchedulingCommands.cs:21`). The broker's own path `PublishCoreAsync` skips the check so it can add the marker (`ExchangeBroker.cs:465`). Test: `TtlTests.cs:280`.
- **When a header appears twice, the last one counts** (`ReservedHeaders.cs:68-77, 82-91`).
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
- **Design:** with lanes, reading goes on while any lane is under 10,000, up to 30,000 in all (`CanReadAhead`, `GroupRuntime.cs:1041-1054`; counts kept by `AddBuffered`, line 1056).
- **Alternative rejected:** separate lane logs.
- **Trade-off:** up to three times the buffer memory for a queue with lanes. Benchmark, one run: a queue drain was 439,949 msg/s with lanes and 453,096 without (proof, Benchmarks), about 3% slower.

#### BrokerIds

- **Problem:** ids must follow the broker's clock (so the fake clock drives them) and must sort in creation order. On a fake clock many ids share one millisecond. .NET's `Guid.CreateVersion7` fills `rand_a` with random data [S14], so ids in the same millisecond have no defined order.
- **Design:** `BrokerIds.New` (`Broker/BrokerIds.cs:23-53`) keeps the last millisecond and a 12-bit counter under a lock. Same or earlier millisecond: reuse the last one and count up. After 4,096 ids in one millisecond, move the timestamp on by 1 and reset the counter (lines 30-38). It writes the counter into `rand_a` (bytes 6-7, keeping version 7, lines 50-51).
- **Standard:** this is RFC 9562's "Fixed Bit-Length Dedicated Counter (Method 1)", using `rand_a` as the counter; on rollover RFC 9562 allows implementations to "increment the timestamp ahead of the actual time and reinitialize the counter" [S12].
- **Test:** `BrokerIdsTests` (`tests/Crossdock.Messaging.Tests/Scheduling/ReleaseRetryTests.cs:145`) makes 5,000 ids in one fake millisecond (more than the 4,096 the counter holds), then 10 more one millisecond later. Each id sorts after the one before, by `Guid.CompareTo` and as text, and each is version 7. Other tests rely on the order too, for example the audit helper sorts by action id (`tests/Crossdock.Messaging.Tests/Scheduling/SchedulingTestKit.cs:82`).

#### The clock guard

- **Problem:** one direct read of the real clock would make a fake-clock test depend on real time.
- **Design:** `ClockGuardTests` (`tests/Crossdock.Messaging.Tests/ClockGuardTests.cs`) scans every `.cs` file of the module, comments stripped, and fails on `DateTime.UtcNow`, `Stopwatch`, `Thread.Sleep`, `Task.Delay` or `PeriodicTimer` without a `TimeProvider`, `Guid.NewGuid`, and more (lines 103-133). Only `MessagingModule.cs` may name `TimeProvider.System` (line 103) and only `BrokerIds.cs` may call `Guid.CreateVersion7` (line 105). 32 test cases, including one per forbidden pattern to show it is caught (lines 35-59).
- **What it is:** a text scan, not a compiler analysis. It fails `dotnet test` (and so CI's **Build and test** check), not `dotnet build`.

### 3. Stack concepts

| Concept | Where the code uses it | What it is, from the official docs |
| -- | -- | -- |
| `TimeProvider` | Injected into the scheduler, groups, logs (`MessageScheduler.cs:75`) | An abstraction of time added in .NET 8: "The new TimeProvider class and ITimer interface add time abstraction functionality, which allows you to mock time in test scenarios" [S4]. Members used: `GetUtcNow()`, `GetTimestamp()`, `GetElapsedTime`, `CreateTimer` [S5]. |
| `TimeProvider.System` and `TryAddSingleton` | `MessagingModule.cs:71` | `TimeProvider.System` is the real clock [S5]. `TryAddSingleton` adds a service only "if the service type hasn't already been registered" [S17], so a test or the planned simulation registers its own clock first (`tests/.../MessagingTestHost.cs:67-71`). |
| `ITimer` | `DueTimer` (`Scheduling/DueTimer.cs:22, 44`) | Returned by `TimeProvider.CreateTimer`; `Change(dueTime, period)` "Changes the start time and the interval between method invocations for a timer" [S5]. `Timeout.InfiniteTimeSpan` as the period makes it one-shot. |
| `FakeTimeProvider` | The MSG 7 broker tests' clock (`SchedulingTestKit.cs:7, 33-37`; `MessagingTestHost.cs:67-71`) | From `Microsoft.Extensions.TimeProvider.Testing` (allowed by rule 12). "Represents a synthetic time provider that can be used to enable deterministic behavior in tests"; "Advancing time affects the timers created from this provider" [S7]. |
| `Task.Delay(TimeSpan, TimeProvider, …)`, `PeriodicTimer(TimeSpan, TimeProvider)` | Poll loop `Groups/GroupMember.cs:47`; hosted services, e.g. `Storage/LogCleanerService.cs:31` | .NET 8+ overloads that measure time on the given provider [S6, S18]. |
| UUIDv7, RFC 9562 | `Broker/BrokerIds.cs` | RFC 9562 (May 2024, obsoletes RFC 4122): 48-bit Unix ms timestamp, 4-bit version 7, 12-bit `rand_a`, 2-bit variant, 62-bit `rand_b` [S12]. `Guid.CreateVersion7(DateTimeOffset)` is .NET 9+ [S14]. |
| `Guid(ReadOnlySpan<byte>, bigEndian: true)` and `TryWriteBytes(..., bigEndian: true, ...)` | `BrokerIds.cs:49-52`, `DelayFormat.cs:227, 349-354` | The constructor reads 16 bytes as big-endian when `bigEndian` is `true` (.NET 8+) [S22]. The ids are written in RFC byte order (big-endian) on disk; see the format comment `DelayFormat.cs:93-95`. |
| `IHostedService`, `BackgroundService` | `SchedulerStartupService` is an `IHostedService`; `LogCleanerService`, `AutoscalerService`, `GroupCoordinatorService` are `BackgroundService`s | Hosted services start in registration order unless `ServicesStartConcurrently` is set (the repo does not set it), and "no further services are started until `StartAsync` runs to completion" [S8]. So `SchedulerStartupService`, registered after the migrator and `ExchangeStartupService` (`MessagingModule.cs:112-114`), starts after them. |
| `SemaphoreSlim` as an async lock | `_gate`, `_startLock`, `_wake` (`MessageScheduler.cs:80-82`) | Used because the release awaits I/O while holding the gate. A C# `lock` cannot hold across `await`; the `Lock` docs say to "ensure that there is no await between the enter and exit" [S19]. |
| `System.Threading.Lock` | `DueTimer._lock`, `BrokerIds.Gate` | .NET 9+ type for mutual exclusion, used with the C# `lock` keyword [S19]. Both uses hold it only for synchronous code. |
| `Channel<T>` | `ScheduleAudit` (`ScheduleAudit.cs:49-50, 94-118`) | A producer/consumer FIFO; an unbounded channel always accepts writes; `SingleReader = true` promises one reader [S16]. |
| `SortedSet<T>` | `DueIndex._byDue` (`DueIndex.cs:11`) | "A collection of objects that is maintained in sorted order"; duplicates are not allowed [S20]. The key `(DueMs, Sequence)` makes each entry unique and keeps same-tick entries in the order added. |
| `fsync` / `Flush(flushToDisk: true)` | `Storage/MappedFile.cs:95` | `FileStream.Flush(true)` "causes any buffered data to be written to the file, and also clears all intermediate file buffers" [S15]; POSIX `fsync` asks for all data to reach the storage device [S15]. |
| EF Core one-to-one, PK to PK | Subtype tables, e.g. `ScheduledMessage` (`Data/MessagingDbContext.cs:1069-1081`, the relationship at line 1073) | The dependent's primary key is also its foreign key [S13a]. **Note:** this is not EF Core TPT inheritance. TPT maps a class hierarchy to tables [S13]; here the subtypes are separate entity classes with `HasOne<ScheduleAction>().WithOne().HasForeignKey<ScheduledMessage>(e => e.ActionId)`. |
| EF Core `HasData` | Reference codes (`MessagingDbContext.cs:410-413, 1034, 1047`) | Model managed data: when a migration is added, EF Core turns `HasData` changes into `InsertData`, `UpdateData` and `DeleteData` operations [S13b]. That is how SCHEDULED, RELEASED, CANCELLED and `EXPIRED` reach the tables without hand-written SQL (rule 6). |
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
3. The 3s that are hard-coded: `PartitionState.Ready` (`GroupRuntime.cs:1169`, three lists), `BufferedByLane` (line 1172), `ReservedHeaders.LaneOf` and `DelayFormat.DecodeSchedule` accept only `<= Low` (`ReservedHeaders.cs:86`, `DelayFormat.cs:246`).
4. Data: `QueueLanes` gets a 4th weight column (`Data/Entities/SchedulingEntities.cs:19-28`), the check constraint and FD (`MessagingDbContext.cs:1016-1025`), `ExchangeRegistry.WithLanesAsync` and `ExchangeCommands` (lines 150-151, 221-225). Add a migration (`dotnet ef migrations add`), with no SQL in it (rule 6).
5. Format: `__lane` value 3 is new. Rule 14 ("formats are forever") means the wiki's Messaging-Storage-Format page must say it before it is written, and old files never hold 3.
6. Tests: the exhaustive test grows to 15 non-empty ready sets: 15^W × W windows. For weights 4:2:1:1 (W = 8) that is 8 × 15^8 ≈ 2.05 × 10^10, too many for a unit test. You would need a different proof method (for example checking every state of the cursor, which is only W states, with a smarter search). Ask before choosing.
7. Risk: this is a design change: it needs a ticket and the user's approval.

#### C. A maximum delay

1. Add the limit in `SchedulingCommands.HandleAsync` after the due time is computed (`SchedulingCommands.cs:69-75`): if `dueMs - now` is above the limit, return a new error code.
2. Add the code to `SchedulingErrorCode` (`SchedulingModel.cs:80-111`) and to the wiki Architecture list of errors.
3. Decide (ask the user): a fixed constant, or a setting like `Messaging:Delay:Partitions` (`MessagingModule.cs:40, 144-151`).
4. Tests: add one in `ScheduledDeliveryTests.cs` next to the refusals test (line 308). Check that no existing test schedules beyond the limit (the kill tests schedule 1 day ahead, `SchedulingKillTests.cs:156`).
5. Risk: the proof records "no maximum delay" as an approved decision. Changing it needs approval.

#### D. A per-batch expiry check (the Open item)

1. Today `Pend` reads `__ttl.expires-at` for every buffered record (`GroupRuntime.cs:1063-1069`) and `NextReady` checks each head (line 1016).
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

1. **Why a clock abstraction.** Scheduling, TTL, leases and retries all compare times. If code reads `DateTime.UtcNow`, a test of "delivered at tick 100" needs to wait real time and is flaky. .NET 8's `TimeProvider` [S4] lets the app inject the clock. The module registers the real clock only as a default (`MessagingModule.cs:71`, `TryAddSingleton` [S17]); tests register a `FakeTimeProvider` [S7] first. Timers come from the same provider (`DueTimer`, `PartitionLog`'s flush timer at `Storage/PartitionLog.cs:277-280`), so advancing the fake clock fires them. `ClockGuardTests` keeps it that way.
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
   A: The shorter of the message's and the setting's TTL, added to the broker's append time (`TimeToLive.ExpiresAt`, `TimeToLive.cs:24-27`). For a queue, the pointer expiry is the queue TTL from now, capped by the stored message's own expiry (`ReservedHeaders.cs:114-124`). RabbitMQ does the same "lower value" rule for per-queue and per-message TTL [S2].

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
    A: No. A key waits in the lane of its oldest unfinished message (`MakeReady`, `GroupRuntime.cs:975-981`). Test: a key's high message waits behind its earlier normal one (`PriorityTests.cs:149`).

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
   *Answer:* no; only high or low are written (`ExchangeBroker.cs:567-569`). The stored exchange-log message does carry `__lane` (line 504-505).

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
