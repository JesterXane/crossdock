# ARCH Run API Format

_Last updated: 2026-12-09, during JAM-727 (ARCH 59). Format 1 was approved by the user on 2026-12-09, as drafted. Its reader and writer are `arch/tools/arch-run`._

The **run API** is how the node agent (ARCH 58), or an operator running the `arch-run` command, tells the process runner `arch-run` what to do. Through it they start an instance of an artifact ([ARCH-Artifact-Format](ARCH-Artifact-Format)), stop it, restart it, remove it, read the status of every instance, and watch a stream of events: starts, exits, out-of-memory kills and failed starts. The runner never decides what to run or where. It only does what it is asked (decision 18).

Rule 14 applies: this page is written before the code, the format is versioned, and golden files (planned: `arch/tools/arch-run/golden/run-api/v1/`) must be read the same way by every later version. Every message the runner receives is untrusted input, so rule 19 applies to its reader: it is fuzzed nightly for robustness (no crash or hang, bounded memory, every input refused or round-tripped).

## Transport

- **Socket.** A Unix domain stream socket at the path given by `arch-run serve --socket` (decision 42). The runner creates it with mode `0600`, owned by root.
- **Caller check.** On each new connection the runner reads the peer's credentials with `SO_PEERCRED` ([unix(7)](https://man7.org/linux/man-pages/man7/unix.7.html)). If the peer's user ID is not 0, the runner closes the connection without reading or sending anything. The socket's mode already keeps other users out; the check is a second, independent guard.
- **Turns.** A connection carries one request at a time. Every request gets exactly one reply before the next request is read, except `watch`: after it, the connection carries only event messages from the runner, until either side closes it.
- **Errors.** When a frame or a request can't be read, the runner sends one `error` reply and closes the connection, because it can no longer trust where the next frame starts. An error about a well-formed request (for example an unknown instance) leaves the connection open.

## Design rules

These are the artifact format's rules, applied to messages:

- **Canonical.** Every message has exactly one encoding. Integers are fixed-width little-endian; lists are strictly sorted; reserved fields are zero; nothing follows the last field. A reader refuses any input that is not the canonical encoding of what it decoded.
- **Bounded before allocating.** Every length and count is checked against the bytes that remain, and against its own limit, before anything is allocated.
- **Refuse, never repair.** No field has a default, and no error is skipped.
- **No clocks.** No message carries a wall-clock time. Events are ordered by sequence number, so the format needs no date or time handling (rule 19).

## Frame

```
+----------------+-------------------------+
| length (u32)   | body (length bytes)     |
+----------------+-------------------------+
```

`length` is the body's size in bytes: at least 8 (a bare header) and at most 4 MiB (4,194,304). A start request with its secrets is the largest message the runner reads (see [Limits](#limits)).

Every body starts with the same header:

| Offset | Size | Field | Value |
| --: | --: | -- | -- |
| 0 | 4 | magic | ASCII `CXRP` |
| 4 | 2 | format | `1` (u16) |
| 6 | 1 | kind | The message kind (below) |
| 7 | 1 | reserved | `0` |

Kinds 1 to 127 are requests, sent only by the client. Kinds 128 to 255 are replies and events, sent only by the runner. A reader refuses a kind from the wrong direction as `unknown-kind`.

**Text** is a u16 byte length followed by that many bytes, in one of the character sets of [ARCH-Artifact-Format](ARCH-Artifact-Format#manifest) (name, release, path component, argument text) or the sets below:

| Set | Characters |
| -- | -- |
| absolute path | `/`, then path components separated by single `/`; no `.` or `..` component; no trailing `/`; 2 to 4096 bytes |
| error code | `a`–`z`, `-` |

An **instance ID** is 16 bytes chosen by the node agent (decision 47); all zero is refused. IDs are compared and sorted as bytes.

## Requests

| Kind | Name | Fields after the header |
| --: | -- | -- |
| 1 | `start` | instance ID; unit (name text, 1 to 63 bytes); release (release text, 1 to 64 bytes); volumes; secrets |
| 2 | `stop` | instance ID; grace (u32 milliseconds, 0 to 3,600,000) |
| 3 | `restart` | instance ID; grace (u32 milliseconds, 0 to 3,600,000) |
| 4 | `status` | selector (u8): `0` every instance, with nothing after it; `1` one instance, followed by its instance ID |
| 5 | `watch` | after (u64): the last sequence number the client has seen, or `0` for everything the runner still holds |
| 6 | `remove` | instance ID |

**Volumes** (start): a u16 count, at most 64, then each volume: host path (absolute path text), mount path (absolute path text), read-only (u8, `0` or `1`). Sorted strictly by mount path. No mount path may be `/`, start with `/proc`, `/dev`, `/sys` or `/run/secrets`, or be inside another volume's mount path. These are the local volumes the orchestrator assigned (ticket step "Root filesystem"); the host path must already exist as a directory, which the runner checks at start, not at decode.

**Secrets** (start): a u16 count, at most 256, then each secret: name (path component text, 1 to 255 bytes, not `.` or `..`), value (u32 length, then that many bytes, any byte values). Sorted strictly by name. The values together are at most 1 MiB. The runner writes each secret as the file `/run/secrets/<name>` on a memory-only tmpfs inside the instance (decision 17), and never logs, stores or echoes a value.

**What each request does:**

- `start`: opens `<source>/artifacts/<unit>/<release>.cxa`, checks its signature against the trusted keys, fills the node's store from the source, and starts the instance in its own namespaces and cgroup. If an instance with this ID already exists with the same unit and release, the runner replies `started` for it without starting another, so a retried start is safe. The same ID with a different unit or release is refused as `instance-exists`.
- `stop`: sends `SIGTERM` to the instance's entry process. If it has not exited when the grace runs out, the runner freezes the instance's cgroup (`cgroup.freeze`), sends `SIGKILL` to every process in it but init, and thaws it, so init stays alive to write the run log's `exit` record and sync it (decision 82; wiki [ARCH-Run-Log-Format](ARCH-Run-Log-Format)). If init has not ended a fixed time after the entry died, the runner kills the whole cgroup (`cgroup.kill`). Replies `ok` once the instance has exited. Stopping an instance that has already exited replies `ok`.
- `restart`: a `stop` with the given grace, then a start of the same artifact, volumes and secrets under the same instance ID. Replies `started`.
- `status`: replies `status` with one entry, or every entry sorted by instance ID.
- `watch`: replies with events (below) and nothing else, for as long as the connection lasts.
- `remove`: forgets an exited instance: its cgroup, scratch area, secrets, network link and user-ID range are released. An instance that is still running is refused as `still-running`.

## Replies

| Kind | Name | Fields after the header |
| --: | -- | -- |
| 128 | `ok` | instance ID |
| 129 | `started` | instance ID; pid (u32, the entry's process ID as seen from the host); first host user ID (u32, of its 65,536-ID range, decision 13); address (4 bytes, its IPv4 address from the node's instance subnet, decision 14) |
| 130 | `status` | u32 count, at most 65,536, then each entry, sorted strictly by instance ID (below) |
| 131 | `error` | code (error code text, 1 to 64 bytes); message (argument text, 0 to 1024 bytes) |

A **status entry** is:

| Field | Encoding | Rules |
| -- | -- | -- |
| instance ID | 16 bytes | |
| unit | name text | |
| release | release text | |
| state | u8 | `1` starting, `2` running, `3` stopping, `4` exited |
| pid | u32 | The entry's host process ID; `0` exactly when the state is `4` |
| exit | u8, then i32 | `0` none (state is not `4`), value `0`; `1` exited with a code, value 0 to 255; `2` killed by a signal, value 1 to 64 |
| restarts | u32 | How many `restart` requests this instance has completed |
| oom kills | u64 | The cgroup's `oom_kill` count from `memory.events` ([Control Group v2](https://docs.kernel.org/admin-guide/cgroup-v2.html), "memory.events") |
| memory current | u64 | Bytes, the cgroup's `memory.current` |
| cpu usage | u64 | Microseconds, the cgroup's `usage_usec` from `cpu.stat` |

## Events

After a `watch` request, the runner sends kind 132 `event` messages, and at most one kind 133 `gap` message.

| Kind | Name | Fields after the header |
| --: | -- | -- |
| 132 | `event` | sequence (u64, from 1, one higher for each event the runner records); instance ID; event kind (u8); event fields |
| 133 | `gap` | oldest (u64): the oldest sequence number the runner still holds |

| Event kind | Name | Event fields |
| --: | -- | -- |
| 1 | `started` | pid (u32) |
| 2 | `exited` | exit (u8 `1` code or `2` signal, then i32, as in a status entry) |
| 3 | `oom-killed` | oom kills (u64, the cgroup's count after this kill) |
| 4 | `start-failed` | code (error code text); message (argument text, 0 to 1024 bytes) |

The runner keeps the last 4,096 events in memory. On `watch` with `after` = *n*, it sends every held event with a sequence above *n*, in order, then each new event as it happens. If the client has missed events the runner no longer holds (*n* + 1 is below the oldest held, and *n* is not 0), it first sends `gap` with the oldest held number. The client then reads `status` on another connection to catch up. Sequence numbers start again from 1 when the runner restarts, so a client that sees a sequence number lower than the last one it saw also reads `status`.

## Limits

| Item | Limit | Why |
| -- | -- | -- |
| Frame body | 4 MiB | Covers the largest start request: 1 MiB of secret values, 256 secret names, 64 volumes of two 4096-byte paths, with room to spare |
| Volumes | 64 | Our own bound |
| Secrets | 256, values 1 MiB in total | Our own bound; the tmpfs is sized to fit |
| Status entries | 65,536 | Our own bound on instances per node |
| Event ring | 4,096 events | Our own bound; the oldest are dropped first |

## Errors

| Code | Meaning | Connection |
| -- | -- | -- |
| `bad-frame` | The length is under 8 or over 4 MiB, or the connection closed inside a frame | Closed |
| `bad-magic` | The body does not start with `CXRP` | Closed |
| `unsupported-format` | The format is not `1` | Closed |
| `reserved-not-zero` | A reserved field is not `0` | Closed |
| `unknown-kind` | The kind is not a request (from a client) or not a reply or event (from the runner) | Closed |
| `truncated` | The body ends inside a field, or a count is larger than the remaining bytes could hold | Closed |
| `trailing-bytes` | Bytes follow the last field | Closed |
| `bad-text` | A text field has a character outside its set, or a length outside its range | Closed |
| `bad-value` | A number is outside its range, an instance ID is all zero, or a path breaks its rules | Closed |
| `not-sorted` | A list is not strictly ascending | Closed |
| `too-many` | A count, or the secrets' total size, is over its limit | Closed |
| `unknown-instance` | No instance has this ID | Open |
| `instance-exists` | This ID already names an instance of a different unit or release | Open |
| `still-running` | `remove` of an instance that has not exited | Open |
| `artifact-missing` | The source has no artifact for this unit and release | Open |
| `artifact-refused` | The artifact failed to open; the message starts with the artifact error code ([ARCH-Artifact-Format](ARCH-Artifact-Format#errors)) | Open |
| `files-missing` | The store could not be filled with every file the manifest lists | Open |
| `start-failed` | The instance could not be started (namespaces, cgroup, mounts, network or exec); the message says which step | Open |

## Golden files

`arch/tools/arch-run/golden/run-api/v1/` (planned), registered in `arch/formats.txt`, so `crossdb-policy formats --root arch` freezes them. Each `<name>.msg` is one whole frame, length included, and has exactly one of:

- `<name>.model`: the message it decodes to, one fact per line; or
- `<name>.error`: the code every reader must report.

The valid files cover every request, reply, event and event kind, the smallest and largest values of every field, and a start request at the size limits. Every code from `bad-frame` to `too-many` is pinned by at least one file. The other codes are runner decisions, not decoding errors, and are covered by the runner's tests.

## Fuzzing

A `run-api` target in `arch-fuzz` mutates the golden files. Every input must be refused with a code from the table, or decode and re-encode to the same bytes. CI runs 20,000 inputs per target, and the ARCH nightly workflow runs 10,000,000.

## Versioning

Format 1 readers refuse any other `format` value. A later format adds a new number and keeps reading format 1's golden files. A runner and its clients are upgraded together on a node, so the runner answers only the format it is asked in.
