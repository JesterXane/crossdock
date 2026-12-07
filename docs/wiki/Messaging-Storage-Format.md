# Messaging Storage Format

_Last updated: 2026-12-07, after JAM-163 (MSG 8)._

This page describes how the Messaging module (`Crossdock.Messaging`) stores its topics on disk: one log per partition, as built in MSG 1, laid out by topic and partition as built in MSG 2, how MSG 3 exchanges store each message once and point to it from queues, how MSG 4 consumer groups store their acks in the `__consumer_offsets` topic, the MSG 6 replay markers and shadow result topics, the MSG 7 delay log and reserved TTL, lane and release headers, and the MSG 8 request/reply headers, reply inboxes, cancel log and wire codec. The engine is internal to the module. All integers are big-endian unless noted.

## Directory layout

```
data/messaging/                              Messaging:DataDirectory (relative to the content root)
  <topic name>/                              one directory per topic
    <partition id>/                          one directory per partition: its UUIDv7, lowercase, with hyphens
      00000000000000000000.log               the partition's log, laid out as below
      ...
```

- The topic directory is named by the topic name (Kafka's rules: a-z, A-Z, 0-9, `.`, `_`, `-`). The partition directory is named by the partition id (`Guid` "D" format), which is never reused, so a split or merge never touches an existing directory: the children get new ones.
- Which partitions exist, their hash ranges, seals and lineage are in the `messaging_` tables (see [Data Model](Data-Model)), not on disk. A partition log does not know its topic, range or seal.
- A sealed partition's directory stays while it holds data. Once retention has deleted all of it (the log start reached the seal's end offset), the hosted cleaner closes the log and deletes the directory; the partition's rows stay. When a topic opens, a sealed partition with no directory counts as retired.
- Deleting a topic deletes its partitions' directories and then the topic directory if it is empty.
- **Orphan directories.** A split or merge opens its children's logs (creating their directories) before it commits their rows. A crash in between leaves directories no row points to; ids are never reused, so nothing would ever read them. When the broker opens a topic it deletes every directory under it that is named as a partition id and has no `messaging_partitions` row in any topic, and logs a warning for each. Directories with other names are left alone. If another open topic shares the directory (names that differ only in case, on a file system that ignores case), nothing is deleted, since that topic may be preparing a split at that moment.
- MSG 1 had no topics with logs, so there was nothing to move from an older layout.

## Files in a partition directory

Kafka style: each segment is named by its base offset (the offset of its first record), zero-padded to 20 digits.

| File | What it holds |
| -- | -- |
| `00000000000000000000.log` | Record batches, back to back. No file header. |
| `00000000000000000000.index` | Sparse offset index of that segment |
| `00000000000000000000.timeindex` | Time index of that segment |
| `.clean-shutdown` | Exists only after a clean close. Deleted as soon as the log opens. |
| `.lock` | Held open (no sharing) while a process has the log open, so two processes cannot open it. |
| `cleaner-offset-checkpoint` | Where the next compaction's dirty section starts: 8-byte offset + CRC32C of it. |
| `delivered-offset-checkpoint` | Exchange log partitions only: every delivery below this offset has all its queue pointers. 8-byte offset + 4-byte CRC32C of it (12 bytes; written to a temporary file, fsynced, then renamed). |
| `*.cleaned`, `*.swap`, `*.deleted` | Compaction or deletion in progress. Finished or undone when the log opens. |

The last segment is the **active** one: it receives appends. All others are **closed** and never change, except when compaction replaces them or retention deletes them.

## Record batch (Kafka RecordBatch v2)

The batch layout is Kafka's RecordBatch v2, byte for byte, so a later Kafka-protocol endpoint (MSG 19, planned) can send stored batches as they are. Fields Crossdock does not use yet hold Kafka's "none" values.

| Offset | Size | Field | Value in Crossdock |
| --: | --: | -- | -- |
| 0 | 8 | baseOffset | offset of the first record |
| 8 | 4 | batchLength | bytes after this field (total size − 12) |
| 12 | 4 | partitionLeaderEpoch | −1 (no replication yet) |
| 16 | 1 | magic | 2 |
| 17 | 4 | crc | CRC32C (Castagnoli) of bytes 21 to the end of the batch |
| 21 | 2 | attributes | 0: no compression, create time, not transactional, not a control batch. Bit 15 (0x8000) marks a **pointer batch** (MSG 3, below); Kafka does not use that bit. |
| 23 | 4 | lastOffsetDelta | last record's offset − baseOffset |
| 27 | 8 | baseTimestamp | first record's timestamp (Unix ms) |
| 35 | 8 | maxTimestamp | largest record timestamp |
| 43 | 8 | producerId | −1 |
| 51 | 2 | producerEpoch | −1 |
| 53 | 4 | baseSequence | −1 |
| 57 | 4 | recordCount | number of records |
| 61 | … | records | see below |

Each record (varints are zigzag-encoded, 7 bits per byte, as in Kafka and Protocol Buffers):

| Field | Type |
| -- | -- |
| length | varint: bytes of the rest of the record |
| attributes | int8: 0 for a message. MSG 3 sets bit 0 for a **manifest** record and bit 1 for a **routing-key** record in an exchange log (below). |
| timestampDelta | varlong: timestamp − baseTimestamp (may be negative) |
| offsetDelta | varint: offset − baseOffset |
| keyLength, key | varint (−1 = null key), bytes |
| valueLength, value | varint (−1 = null value: a **tombstone**), bytes |
| headerCount | varint |
| per header: keyLength, key, valueLength, value | varint, UTF-8 bytes, varint (−1 = null), bytes |

CRC32C uses the CPU's CRC32C instruction (SSE4.2 or ARMv8) through `BitOperations.Crc32C`, with a software fallback, and is tested against the RFC 3720 vectors.

After compaction a batch can have gaps between record offsets; `lastOffsetDelta` is then the delta of the last record that is left.

## Exchange logs and pointer records (MSG 3)

Each exchange stores its messages in an internal topic named `__exchange.<exchange>` (the default exchange: `__exchange.`), partitioned by the xxHash64 of the routing key. Each queue is an internal topic named `__queue.<queue>`. User topic commands refuse names that start with `__`. Every byte format below is written and read by Crossdock's own code; no Kafka, Confluent or other format library is used.

**Delivery batch.** A publish appends one batch to the exchange log, with three records at consecutive offsets. The append is the commit point: once it is in the log, the delivery will complete, even after a crash.

| Offset | Record attributes | Key | Value |
| -- | -- | -- | -- |
| n | 0 | the message's key | the message's value; the message's headers and timestamp are the record's |
| n + 1 | 2 (routing key) | none | the routing key, UTF-8 |
| n + 2 | 1 (manifest) | none | version byte 1, int32 count, then `count` destination queue ids, 16 bytes each (UUID in RFC 4122 byte order, big-endian) |

Readers of an exchange log skip records whose attributes have bit 0 or 1 set (the reserved records).

**Pointer record.** After the commit, each destination queue gets one record in its own batch, whose batch attributes have bit 15 set (pointer batch):

| Field | Value |
| -- | -- |
| key | the message's key (so the queue partitions by it, like any topic) |
| timestamp | the message's timestamp |
| headers | none, or the MSG 7 reserved headers: `__lane` (a queue with lanes, a lane other than normal) and `__ttl.expires-at` (when a TTL applies); see [Reserved message headers](#reserved-message-headers-msg-7) |
| value | 25 bytes: version byte 1, the exchange log partition id (16 bytes, RFC 4122 byte order), the message's offset in that partition (int64) |

With one record per batch, a pointer batch is 101 bytes with an 8-byte key. A queue reader resolves each pointer by reading the exchange log at that offset (and the routing key at offset + 1), so a consumer receives the original message and never the pointer. A record written to a queue's topic directly (not through an exchange) is read as it is.

**Recovery (roll forward).** Deliveries to one exchange log partition are serialized, so after a crash only its last delivery batch can be missing pointers. When the broker starts, for each exchange log partition it reads the last delivery batch at or after the `delivered-offset-checkpoint`, decodes the manifest and checks each destination queue's partitions (newest segment first) for a pointer to that offset; it writes the missing ones and then the checkpoint. A delivery whose queue was deleted since is skipped for that queue. A missing or damaged checkpoint (bad CRC32C) means "check the last batch anyway".

**Retention hold.** An exchange log's `retention.ms` is the maximum, so time retention never deletes it. Its hold is, per partition, the lowest exchange offset still referenced by any retained pointer in any queue (tracked per queue segment, scanned incrementally), and never above the delivered frontier. The cleaner deletes a closed exchange log segment only when its next offset is at or below the hold. A queue's own retention and deletion therefore decide when the messages go.

## Consumer offsets (`__consumer_offsets`)

Consumer groups (MSG 4) store their progress in an internal topic named `__consumer_offsets`. It is created on first use (a `messaging_topics` row, written by the actor `system:messaging-groups`) with 1 partition, `cleanup.policy` compact, 100 MiB segments, auto-scaling off and the other settings at their defaults. User topic commands cannot create, change or subscribe to it (the `__` prefix is reserved).

Each record is a snapshot of one group's progress in one partition. The latest record of a key wins, so compaction keeps one record per (group, partition). Every byte format here is written and read by Crossdock's own code.

**Key** (34 bytes):

| Offset | Size | Field | Value |
| --: | --: | -- | -- |
| 0 | 1 | key version | 1 |
| 1 | 1 | record type | 1 = partition state; 2 = dead-letter queue (redrive) state (MSG 5); 3 = rewind pending, 4 = promotion (MSG 6 markers); 5 = inbox read position (MSG 8) |
| 2 | 16 | group id | `messaging_consumer_groups.Id` (UUID, RFC 4122 byte order); type 4, the promoted shadow; type 5, not a group: the reply inbox's `messaging_reply_inboxes.Id` |
| 18 | 16 | partition id | `messaging_partitions.Id` (UUID, RFC 4122 byte order): type 1, a source partition; type 2, the partition of one of the group's DLQ topics; type 3, the rewound topic's `messaging_topics.Id`; type 4, the retired live group's id; type 5, the inbox topic's one partition |

**Type 1 value, version 1** (MSG 4, 21 + 16 n bytes; still read after an upgrade, never written):

| Offset | Size | Field | Value |
| --: | --: | -- | -- |
| 0 | 1 | value version | 1 |
| 1 | 8 | committed offset | int64: every offset below it is acked |
| 9 | 8 | commit time | int64, Unix milliseconds |
| 17 | 4 | range count n | int32 |
| 21 | 16 n | acked ranges | n pairs (start int64, end int64), each the half-open range [start, end), sorted, disjoint, not touching each other and all above the committed offset |

So acks out of order are stored exactly: offsets 0 to 9 acked and 12, 13 and 20 acked is committed offset 10 with the ranges [12, 14) and [20, 21). A value that breaks these rules (wrong version or length, a negative committed offset, ranges unsorted, overlapping or not above the committed offset) is reported as corruption, not read.

**Type 1 value, version 2** (MSG 5, the version written now): version 1's fields after the version byte 2, then the failed attempts and the parked keys. A v1 record reads as v2 with no retries and no parks.

| Size | Field | Value |
| --: | -- | -- |
| 4 | retry count r | int32 |
| 12 r | retries | r × (offset int64, failed attempts int32): unacked messages with failed attempts, sorted, at or above the committed offset |
| 4 | park count p | int32 |
| | p parks | each as below |

A park:

| Size | Field | Value |
| --: | -- | -- |
| 1 | kind | 1 = own (this partition holds the message given up on); 2 = inherited (carried over a split or merge) |
| 4 | key length k | int32; -1 = no key (only an own park still pending: a keyless record holds nothing) |
| k | key | the record key |
| | own: 8 | parked offset | int64: the message given up on |
| | own: 1 | state | 1 = pending (the DLQ append is not confirmed yet), 2 = dead-lettered |
| | own: 16 | dead-letter id | the `__dlq.id` of its letter |
| | own: 8 | DLQ position | int64: pending, the DLQ's log end when the give-up was decided (where recovery searches for the letter); dead-lettered, the letter's DLQ offset |
| | own: cause | | see below |
| | inherited: 16 | origin partition | the partition the hold came from: the key's messages here wait until the key is done there |

A cause: reason (1 byte: 1 = nack, 2 = visibility timeout, 3 = expired (MSG 7)), attempts (int32), given up at (int64, Unix ms), detail length d (int32, -1 = none) and d bytes of UTF-8 detail (a nack's reason, at most 4,096 bytes).

**Type 2 value, version 1** (MSG 5): the group's progress in one partition of its DLQ, where "acked" means resolved (redriven and acked, discarded, or sent back to the DLQ).

| Size | Field | Value |
| --: | -- | -- |
| 1 | value version | 1 |
| 8 | resolved offset | int64: every DLQ offset below it is resolved |
| 8 | time | int64, Unix ms |
| 4 | range count n | int32 |
| 16 n | resolved ranges | as type 1's acked ranges |
| 4 | eligible count e | int32 |
| 32 e | eligible ranges | e × (start int64, end int64, redrive action id 16 bytes): letters a redrive asked to deliver again, sorted, disjoint, unresolved |
| 4 | retry count r | int32 |
| 12 r | retries | as type 1: redriven letters with failed attempts |
| 4 | reletter count q | int32 |
| | q reletters | each: old DLQ offset (int64, the redriven letter that failed again), new dead-letter id (16), DLQ log end when decided (int64), redrive action id (16), cause |

When a redrive is acked, the type 2 record is written before the type 1 record that lifts the park, so a crash between them leaves the letter resolved and the key resumed at the next startup, never the key resumed with the letter still open.

**Type 3 value, version 1: rewind pending** (MSG 6). A rewind's marker: everything its audit needs. It is written in the same record batch as the rewind's new type 1 and type 2 snapshots, and tombstoned once the audit rows are saved. Strings are an int32 byte length and UTF-8.

| Size | Field | Value |
| --: | -- | -- |
| 1 | value version | 1 |
| 16 | rewind action id | `messaging_group_actions.Id` of its REWOUND action |
| 8 | at | int64, Unix ms |
| 4 + n | actor | the actor of the rewind command |
| 1 | target | 1 = offsets, 2 = earliest, 3 = latest, 4 = time |
| 8 | time | int64, Unix ms; only when the target is a time |
| 4 | partition count p | int32 |
| 48 p | partitions | p × (partition id 16, from committed int64, to offset int64, stragglers skipped int32, retries cleared int32, parks cleared int32) |
| 4 | waiting count w | int32 |
| 16 w | waiting partitions | partition ids: descendants that wait for a rewound parent |
| 4 | superseded count s | int32 |
| 32 s | superseded letters | s × (source topic id 16, dead-letter id 16) |

**Type 4 value, version 1: promotion** (MSG 6). A promotion's marker, written in the same record batch as the switch (the live group's type 1 and 2 records copied to the shadow's id, the live keys and the shadow's stale keys tombstoned), and tombstoned once the promotion's database transaction is committed.

| Size | Field | Value |
| --: | -- | -- |
| 1 | value version | 1 |
| 16 | promotion action id | `messaging_group_actions.Id` of its PROMOTED action |
| 8 | at | int64, Unix ms |
| 4 + n | actor | the actor of the promote command |
| 8 | drain timeout | int64, ms |
| 4 | leases revoked | int32 |

**Type 5 value, version 2: inbox read position** (MSG 8). Not a group's record: a reply inbox's read position (`Groups/Offsets/OffsetRecord.cs`, `RequestReply/RequestReplyBroker.cs`). The value has type 1's version 2 layout, with the version byte 2: the committed offset is the inbox offset below which every reply was read (handed to its caller, or recorded as late), the commit time is when, and the range, retry and park counts are 0 (29 bytes). Version 1 is never written or read for type 5.

- It is written after every read of the inbox, and the write is appended before the call that read goes on: before a reply's append returns to its responder, and before an attach that adopted a kept inbox returns. Its record version is the offset, so of two racing writes the higher offset wins.
- At startup each kept inbox's reader starts from its read position, so a reply read before a restart is not read again (and not recorded as UNMATCHED or INBOX_EXPIRED) after it.
- It is tombstoned when the inbox is deleted. At startup a read position whose inbox no longer exists (a crash between the deletion and the tombstone) is tombstoned too.
- Group code ignores type 5: listing a group's keys, finding the groups with pending dead letters, and deleting a group never touch it, even if an inbox id were a group's id (`InboxTests.Group_code_ignores_an_inbox_read_position_even_one_whose_inbox_id_is_a_groups_id`).

Golden bytes (`RequestReplyFormatTests.An_inbox_read_position_is_written_as_offsets_record_type_5_in_the_type_1_version_2_layout`): for inbox `01938c2e-aaaa-7bbb-8ccc-ddddeeeeffff`, partition `01938c2e-0000-7000-8000-0000000000ff`, offset 3 at 1,796,601,600,000 ms, the key is `01 05 01938C2EAAAA7BBB8CCCDDDDEEEEFFFF 01938C2E0000700080000000000000FF` and the value `02 0000000000000003 000001A24DCCD800 00000000 00000000 00000000` (spaces added).

A marker holds no progress. At startup, before any group starts, the coordinator finishes every marker it finds (it writes the audit, or commits the promotion's database step, each idempotent), then tombstones it. So a crash at any point leaves the operation whole, audit included, or not started.

**Tombstones.** A record with a null value removes its key: written for every partition (both record types) of a group when the group is deleted, for a partition when it is retired (sealed, its log deleted) and fully committed by the group, and (type 5) for an inbox when it is deleted.

**Writes (group commit).** An ack appends the partition's new snapshot before it returns. Concurrent writes are merged: while one append is in progress the others wait, and the next append writes the newest pending snapshot of each key, all in one batch. A snapshot older than one already written is skipped.

**Reads.** At startup the coordinator reads the whole topic from the log start; the latest record per key is the group's position. Leases, backoff timers and assignments are not stored: after a restart every unacked message is delivered again (at once, with its saved failed-attempt count), an acked one never is, and a parked key's messages stay held.

## Result topics (MSG 6)

A live group with a shadow, and each shadow, has a hidden result topic: `__shadow.<group>.results` (or `__shadow.<group id>.results` when that name does not fit or is taken), mapped to its group in `messaging_result_sinks`. It is created with the shadow: 1 partition, auto-scaling off, the DELETE policy with 7 days' retention, fsync by the operating system. A handler records a result with `GroupMember.EmitResultAsync(delivery, key, value, headers)`; with no sink (no shadow compares it) the call records nothing. One record per result:

| Part | Encoding |
| -- | -- |
| key (41 bytes) | key version (1 byte: 1), then the source message's topic id (16; the source topic of a redriven letter), partition id (16) and offset (int64, big-endian) |
| value | the result's value (null allowed) |
| headers | the handler's headers in order, then `__result.key`: the result's key (a null header value is a null key). A handler's own headers may not start with `__result.` |
| timestamp | when the result was emitted, Unix ms: the comparison's latency |

`CompareShadow` reads both result topics and joins them by source position. The removal or promotion of the shadow deletes its sinks.

## Dead-letter queues (MSG 5)

A dead-letter queue is a hidden topic `__dlq.<group>.<topic>` (1 partition, DELETE policy, unlimited retention, fsync before each ack), mapped to its group and source topic in `messaging_dead_letter_queues`. A letter is a record of that topic: the original record's key, value and headers, then a block of reserved headers, in this order (`?`: only when there is one):

| Header | Encoding |
| -- | -- |
| `__dlq.version` | 1 byte: 1 |
| `__dlq.id` | 16 bytes: the dead letter's id (UUIDv7, RFC 4122 byte order) |
| `__dlq.reason` | UTF-8: `NACK`, `VISIBILITY_TIMEOUT` or `EXPIRED` (MSG 7) |
| `__dlq.reason.detail` ? | UTF-8: the nack's reason |
| `__dlq.attempts` | int32, big-endian: the failed attempts |
| `__dlq.group` | 16 bytes: `messaging_consumer_groups.Id` |
| `__dlq.source.topic` | 16 bytes: `messaging_topics.Id` of the topic (or queue topic) read |
| `__dlq.source.partition` | 16 bytes: `messaging_partitions.Id` |
| `__dlq.source.offset` | int64, big-endian |
| `__dlq.source.timestamp` | int64, big-endian, Unix ms: the original record's timestamp |
| `__dlq.routing-key` ? | UTF-8: a queue message's routing key |
| `__dlq.redrive` ? | 16 bytes: the redrive (its audit action id) this letter failed in again |

The record's timestamp is the time it was dead-lettered, so a time-range filter uses the DLQ's time index. For a queue, the original is the exchange-log message its pointer pointed at (a copy, so it outlives the queue's consumed retention). The reserved block starts at the last `__dlq.version` header; a redrive strips it, so a member gets the original record again. Recovery after a crash finds a pending letter by scanning the DLQ from the saved log end for its `__dlq.id`.

## Reserved message headers (MSG 7)

The broker adds these headers to a stored record, after the producer's headers. Producers may not set a header that starts with `__ttl.`, `__lane` or `__delay.`. When a header appears more than once, the last one counts.

| Header | Where | Encoding |
| -- | -- | -- |
| `__ttl.expires-at` | a topic record, a queue pointer, an exchange-log message | int64, big-endian, Unix ms: when the message expires (it counts as expired when now is at or after it). On a topic record: the broker's append time plus the shorter of the message's TTL and the topic's TTL. On an exchange-log message: the broker's append time plus the message's own TTL (written only when the publish gives one). On a queue pointer: the shorter of the stored message's expiry and the queue's TTL from the time the pointer is written. No header: it never expires. |
| `__lane` | a queue pointer, an exchange-log message | 1 byte: 0 = high, 1 = normal, 2 = low. On a queue pointer: written only when the queue has lanes and the lane is not normal; no header means normal. On an exchange-log message: written whenever the publish names a lane (normal included), whether or not any queue has lanes. |
| `__delay.released-from` | a released scheduled message, in its target | 24 bytes: the delay partition id (16, RFC 4122 byte order) and the offset of its schedule record (int64, big-endian). Recovery looks for it after a crash mid-release. |

The TTL settings themselves are in `messaging_topic_ttls` and the lane weights in `messaging_queue_lanes` (see [Data Model](Data-Model)).

## Delay log (`__delay`)

Scheduled messages (MSG 7) wait in the hidden topic `__delay`: the COMPACT policy, unlimited retention, fsync before each acknowledgement, a fixed number of partitions (`Messaging:Delay:Partitions`, 1 by default; the bounds are that number, so it is never split or merged). It is created on the first schedule. Every record is keyed by its schedule id (16 bytes, UUIDv7, RFC 4122 byte order), so compaction keeps only the latest record of each message and a tombstone removes it. The record's timestamp is when it was written, on the broker's clock. Version 1:

| Record | Key | Value | Reserved headers (after the message's own headers, in this order; `?`: only when there is one) |
| -- | -- | -- | -- |
| schedule (type 1) | schedule id | the message's value (empty when it is null) | `__delay.version` (1 byte: 1), `__delay.record` (1 byte: 1), `__delay.target.kind` (UTF-8: `TOPIC`, `QUEUE` or `EXCHANGE`), `__delay.target` (16 bytes: the target's id), `__delay.due` (int64, Unix ms), `__delay.key` ? (the message's key), `__delay.timestamp` ? (int64: the producer's timestamp), `__delay.routing-key` ? (UTF-8, an exchange target), `__delay.ttl` ? (int64 ms), `__delay.lane` ? (1 byte), `__delay.tombstone` ? (empty: the message's value is null), `__delay.actor` (UTF-8: who scheduled it) |
| intent (type 2) | schedule id, then 0x01 | version (1 byte: 1), the target topic id (16: the topic, or the exchange's log), count (int32), then per partition its id (16) and its log end (int64) before the publish | `__delay.version`, `__delay.record` (2) |
| intent done | schedule id, then 0x01 | null (a tombstone) | `__delay.version`, `__delay.record` (2) |
| released (type 3), cancelled (type 4) | schedule id | null (a tombstone) | `__delay.version`, `__delay.record` (3 or 4), `__delay.target.kind`, `__delay.target`, `__delay.due`, `__delay.actor` (who ended it: `system` for a release), `__delay.scheduled-by`, `__delay.scheduled-at` (int64), `__delay.position` (24 bytes: the schedule record's delay partition id and offset), `__delay.failure` ? (UTF-8: why a release failed) |

All integers are big-endian.

**Release.** For each batch of due messages (at most 512): (1) one intent per message, appended together; (2) the publish to each target, each message with `__delay.released-from`; (3) the released tombstones and the intent-done tombstones, appended together. The outcome tombstone carries what the audit needs, so the audit rows can be written again from the log.

**Startup.** The log is read from the start of each partition: a schedule record with no later outcome is waiting and goes into the time index; an intent with no intent done is a release a crash interrupted. For each, the target's partitions are scanned from the intent's recorded ends for `__delay.released-from`. If it is found, the message was published: its released tombstone is written and it is not published again. If not, the message stays waiting and, being due, is released again at once. Either way the intent-done tombstone is written. A release that fails part-way in a running process (an I/O error after its intents were written) does the same search on its retry, from the ends in the intents it wrote: a message whose marker is found gets only its released and intent-done tombstones; a message whose marker is not found is published again, under its existing intent when its target is unchanged. The on-disk format is the same for both. Audit rows missing after a crash are then written to the database from the schedule and outcome records.

## Request/reply (MSG 8)

### Reserved `__rpc.` headers

The broker adds these to a request or reply record, after the producer's headers (`RequestReply/RpcHeaders.cs`). Producers may not set a header that starts with `__rpc.` (the publish is refused with `ReservedHeader`). Version 1:

| Header | On | Encoding |
| -- | -- | -- |
| `__rpc.version` | requests, replies | 1 byte: 1. A record with another version is not read as a request or a reply. |
| `__rpc.correlation-id` | requests, replies, and the queue pointer of a request | 16 bytes: the request's UUIDv7 in RFC 9562 byte order (big-endian) |
| `__rpc.reply-to` | requests | 16 bytes: the id of the requester's inbox (`messaging_reply_inboxes.Id`), big-endian |
| `__rpc.replied-by` | replies | UTF-8: the responder's actor (`system` for the broker's own error reply) |
| `__rpc.status` | replies | 1 byte: 0 = a reply (the value is the encoded reply); 1 = the request was dead-lettered (the value is the reason, UTF-8) |

A request's deadline is its `__ttl.expires-at` (MSG 7), stamped with exactly the caller's deadline (the send time plus the timeout, on the broker's clock). Golden bytes: `RequestReplyFormatTests` (`tests/Crossdock.Messaging.Tests/RequestReply/RequestReplyFormatTests.cs`), for example the request headers `__rpc.version` = `01`, `__rpc.correlation-id` = `01938C2E111172228333444455556666`.

### Reply inboxes (`__rpc.inbox.<id>`)

One hidden topic per requester instance, named `__rpc.inbox.` and the inbox id (the `Guid` "D" format: lowercase, with hyphens). It has 1 partition (bounds 1 to 1, never split: replies are matched by correlation id, not by key), the DELETE policy, fsync before each acknowledgement, and retention and segment roll both at `Messaging:Rpc:MaxTimeout` twice (10 minutes by default: a reply is kept as long as its request could wait, plus the window in which an ended wait is remembered). Each record is a reply: the key is the correlation id (16 bytes, RFC 9562 order), then the value (the encoded reply, or the reason for status 1) and the `__rpc.` reply headers. The inbox's row in `messaging_reply_inboxes` is written in the same transaction as its topic; when the inbox expires the topic and the row are deleted together. How far the owner has read is stored in `__consumer_offsets` as record type 5 (above).

### Cancel log (`__rpc.cancels`)

The hidden topic `__rpc.cancels`: 1 partition (bounds 1 to 1), the COMPACT policy, unlimited retention, fsync before each acknowledgement, created on the first cancel (`RequestReply/RequestCancellations.cs:23-35`). Each record is keyed by the request's correlation id (16 bytes, RFC 9562 order), so compaction keeps only the latest record of each request, and has no headers. Value, version 1 (`RequestReply/CancelLog.cs:19-30`):

| Offset | Size | Field |
| --: | --: | -- |
| 0 | 1 | version: 1 |
| 1 | 8 | deadline: int64 Unix ms, the request's expiry |
| 9 | 8 | cancelled at: int64 Unix ms, on the broker's clock |
| 17 | 16 | the requester's inbox id (RFC 9562 order) |
| 33 | 1 | target kind: 1 topic, 2 queue, 3 exchange |
| 34 | 16 | target id: `messaging_topics.Id`, `messaging_queues.Id` or `messaging_exchanges.Id` |
| 50 | 8 | timeout: int64 milliseconds |
| 58 | n | actor: UTF-8, the rest of the value (who cancelled) |

Once the request's deadline has passed, the broker appends a tombstone (no value) for the key. At startup the log is read from the start: every entry whose deadline has not passed goes back into the cancel set, and any entry without its CANCELLED row in `messaging_request_ends` gets one, so a crash between the append and the audit row loses nothing. Golden bytes: `RequestReplyFormatTests`, value `01 000001A24DCEACC0 000001A24DCCEB88 01938C2EAAAA7BBB8CCCDDDDEEEEFFFF 02 01938C2E00007000800000000000ABCD 000000000001D4C0 6F70733A78` (spaces added): deadline 1,796,601,720,000 ms, cancelled at 1,796,601,605,000 ms (Unix ms), a queue, a timeout of 120,000 ms, actor `ops:x`.

### Wire codec (request and reply values)

Request and reply bodies are encoded by the codec in `Crossdock.Infrastructure.Wire`, from the declarations in Contracts (`IWireMessage` with `WireName` and `WireVersion`, and `[WireField(ordinal)]` on each property). Format version 1 (`src/Crossdock.Infrastructure/Wire/WireSchema.cs:117-125`, `WireValueCodecs.cs:16-39`):

```
u8      format version   1
varint  name length      unsigned LEB128, then the wire name in UTF-8 (lowercase letters and digits, parts joined by '.' or '-')
u16     type version     big-endian
...     fields           in ordinal order, with no tags: the type version fixes the layout
```

| Type | Encoding |
| -- | -- |
| bool | 1 byte: 0 or 1 |
| byte, sbyte, int16, uint16, int32, uint32, int64 | zigzag LEB128 of the value as an int64 (decoding checks the type's range). uint64 is not supported. |
| double | 8 bytes, IEEE 754, big-endian |
| decimal | 16 bytes: the four int32 of `decimal.GetBits`, each big-endian |
| string | unsigned LEB128 byte length, then strict UTF-8 |
| Guid | 16 bytes, RFC 9562 order |
| DateTimeOffset | zigzag LEB128 of the Unix time in ms (read back with offset +00:00) |
| DateOnly | zigzag LEB128 of its day number |
| TimeSpan | zigzag LEB128 of its ticks (100 ns) |
| enum | its underlying integer, as above; an undefined value is refused |
| byte[] | unsigned LEB128 length, then the bytes |
| `T?` | 1 presence byte (0 absent, 1 present), then T |
| `T[]`, `List<T>`, `IReadOnlyList<T>`, `IList<T>`, `IReadOnlyCollection<T>` | unsigned LEB128 count, then each item in enumeration order (an `IReadOnlyCollection<T>` decodes as a `List<T>`) |
| a nested record of wire fields | its fields in ordinal order, inline |

Decoding refuses, as a typed `WireError`, a wrong format version, a different name, a newer type version, truncated bytes, trailing bytes, a varint longer than 64 bits, a varint not in its shortest form (for example `80 00` for 0: every value has exactly one encoding), and a string that is not valid UTF-8. A message of an older type version is decoded with that version's layout and upgraded one version at a time through registered upgrades. Golden bytes: `WireCodecTests` (`tests/Crossdock.Messaging.Tests/RequestReply/WireCodecTests.cs:122`): `PriceQuery("SKU-1", 3)` as `test.price-query` v1 is `01 10 746573742E70726963652D7175657279 0001 05534B552D31 06`.

## Index files

Both index kinds share a 32-byte header, then fixed-size entries.

| Offset | Size | Field |
| --: | --: | -- |
| 0 | 4 | magic: `CXOI` (offset index) or `CXTI` (time index) |
| 4 | 1 | version: 1 |
| 5 | 1 | flags: bit 0 = sealed |
| 6 | 2 | entry size: 8 or 12 |
| 8 | 8 | base offset of the segment |
| 16 | 4 | entry count |
| 20 | 4 | segment length the index covers (when sealed) |
| 24 | 4 | CRC32C of bytes 0–23 and all entries (when sealed) |
| 28 | 4 | reserved, 0 |

- **Offset index entry (8 bytes):** relative offset (int32, offset − base) and file position (int32) of a batch.
- **Time index entry (12 bytes):** timestamp (int64) and relative offset (int32): the largest timestamp seen so far in the segment, and the batch that has it.

**Indexing rule** (the same for appends, recovery, rebuilds and compaction, so a rebuilt index is byte-identical): a batch gets an offset index entry when more than `index.interval.bytes` of batches were written since the previous entry. At the same moment, if the segment's largest timestamp has grown since the last time index entry, a time index entry is added. When a segment closes, a final time index entry records its largest timestamp.

**Lookup:** binary search for the last entry at or before the target offset, then a short scan of batch headers (at most about one index interval). A read at a random offset in a 4 MB segment scans about one index interval (4 KiB) plus the batch it returns; a test checks this with the read's diagnostics (index lookups, bytes scanned, start position). A time lookup searches the time index for the last entry before the timestamp, then scans forward. A rewind to a time (MSG 6) uses it in each partition to find the first offset stamped at or after the time; a test checks with the lookup's diagnostics that it reads the index and a short scan, not the log.

An index that is missing, has the wrong magic, base offset or entry size, has a bad checksum, or does not cover exactly the segment's length is rebuilt from the segment.

## I/O: memory-mapped, with safeguards

1. **Preallocate.** A new segment file is created at its full size (`segment.bytes`), sparse where the file system allows (on NTFS the sparse flag is set first; on Linux `ftruncate` leaves a hole), and mapped once, read-write. Its index files are preallocated the same way. An active segment is never resized while mapped.
2. **Publish point.** The writer encodes a batch straight into the map, adds its index entries, then publishes a new log end with a volatile write. Readers read the log end with a volatile read and never look past it, so they never see a half-written batch. Index entries are written before the entry count is advanced.
3. **Checksums.** Every batch has a length and a CRC32C. Reads check the CRC32C of every batch they return; a mismatch in a closed segment throws `LogCorruptionException` rather than being skipped.
4. **Roll.** When the next batch does not fit, the index is full, or the segment's first append is older than `segment.ms`: write the final time index entry, flush the view and the file (`FlushViewOfFile` + `FlushFileBuffers` on Windows, `msync` + `fsync` on Linux), then, with the segment's gate held so no reader is using the map, unmap, truncate the file to its data, and map it again read-only. The indexes are sealed (count, segment length, CRC32C), truncated and remapped the same way. A mapped file is never truncated. Then a new active segment is created at the next offset.
5. **Clean shutdown.** Closing the log flushes the active segment, seals its indexes in place, and writes `.clean-shutdown`.

## Recovery when a log opens

1. Finish interrupted work: delete `*.cleaned` and `*.deleted` files; for each `*.swap` segment, delete the original segments whose base offset falls inside its offset range and give the swap files their final names.
2. Closed segments: map read-only; rebuild any index that fails its checks.
3. Active (last) segment, extended back to `segment.bytes` if a crash happened between a roll's truncation and the new segment:
   - **After a clean shutdown** (marker present, indexes sealed and checksums correct): resume at the last offset index entry and validate from there to the end.
   - **Otherwise: full recovery.** With fsync left to the OS, pages may reach the disk out of order, so nothing in the active segment is trusted: every batch from the start is validated and the indexes are regenerated.
   - Validation stops at the first all-zero region, bad length, bad magic, bad CRC32C, or a base offset that is not exactly the next expected offset. Everything after that point is zeroed, so no stale bytes can later be read as data.

The kill test appends 1,000,000 records from a child process, kills it six times at random moments (with 512 KiB segments, so kills also land in rolls), restarts it each time, and then reads back every acknowledged record in order.

## Retention

For `delete` and `delete+compact` logs, closed segments are deleted oldest first while the oldest one's newest record is older than `retention.ms`, or while the log without it is still at least `retention.bytes` (when set). The active segment is never deleted. The log start offset becomes the first remaining segment's base offset. A deleted segment is retired (readers drain), renamed to `*.deleted`, then deleted.

## Compaction

For `compact` and `delete+compact` logs. A background cleaner (`LogCleaner`) runs retention and a compaction pass on each registered log on a timer.

- Only closed segments are compacted; the active segment is never touched.
- A run starts when the dirty ratio (bytes of the closed segments from the cleaner checkpoint on ÷ all closed bytes) reaches `min.cleanable.dirty.ratio` (default 0.5), or when a kept tombstone's retention has run out.
- The cleaner maps each key in the dirty section to its latest offset. Every older record of that key is dropped. A tombstone is kept until `delete.retention.ms` (default 24 h) after its batch's largest timestamp, then dropped too.
- **Bounded memory.** The key map (`OffsetMap`, after Kafka's SkimpyOffsetMap) is one preallocated buffer per broker, `Messaging:Cleaner:OffsetMapBytes` (default 128 MiB), reused for every log. Each slot is 40 bytes: the SHA-256 hash of the key (32 bytes) and its latest offset (8 bytes). Keys themselves are not stored. The map takes at most 90% of its slots (open addressing with double hashing over a prime number of slots).
- **Hash collisions.** Two keys with the same SHA-256 hash would be treated as one key, as in Kafka. SHA-256 is collision resistant: finding two keys with the same hash takes about 2^128 work, so neither chance nor a producer choosing its keys can make compaction drop another key's records. (Kafka's default, MD5, is not collision resistant; fast non-cryptographic 128-bit hashes are not either.)
- **Several passes when the map fills.** A pass maps the dirty records from the checkpoint on until the map is full, cleans every closed segment up to the first record not mapped, moves the checkpoint there (it can fall inside a segment) and persists it, then the next pass continues from it. Records past the mapped range are always kept in that pass, and an expired tombstone is dropped only inside the mapped range, where every older record of its key is already gone. The result is the same log one pass with an unlimited map would leave.
- Survivors keep their original offsets and timestamps (gaps are allowed). Consecutive segments are grouped while their total size fits one segment; each group is written as a new segment to `*.cleaned` files, synced, renamed to `*.swap`, and swapped in: originals are retired and renamed to `*.deleted`, the swap files get their final names, the new segment list is published, and the originals are deleted. A group with no survivors is simply deleted.
- Appends to a compacted log need a key on every record.

## Fsync policies

| Policy | Behavior |
| -- | -- |
| OS (default) | Never forced. An append is acknowledged once it is in the page cache: it survives a process crash, but a power loss can lose it (until replication, MSG 12, planned). |
| ACK | Every append is flushed to disk before it is acknowledged. |
| PERIODIC | A message limit n, a time limit t, or both: flushed once n records are unflushed or t ms have passed since the last flush, whichever comes first. The time limit is checked on append and on a timer. |

A roll always flushes the segment it closes.
