# ARCH Run State Format

_Last updated: 2026-12-11, during JAM-727 (ARCH 59). Format 1 was approved by the user on 2026-12-09 (JAM-727 decision 76). Its writer and reader are `arch/tools/arch-run` (`src/state.rs`)._

The process runner `arch-run` keeps one **state file** per instance, so its instances survive a restart of the runner itself (decision 70). The instances live in their own systemd unit, `arch-run-instances.service` (decisions 134 to 136), so stopping the runner leaves them running. When the runner starts again, it reads every state file, reattaches to each instance that is still running (its process and its cgroup; its init keeps writing its run log), and holds its slot again (decision 71).

Rule 14 applies: this page is written before the code, the format is versioned, and golden files (`arch/tools/arch-run/golden/run-state/v1/`) must be read the same way by every later version. Only the runner writes these files, as root, in a directory only root can open. They are still checked strictly when read, and a file that fails the checks is never trusted.

## What it holds, and what it never holds

- It holds what the runner cannot work out again after a restart: the instance's ID, unit and release, its slot and what the slot gave it (host uid range, address), its start and restart counts, its state, the host process ID of its init stage, its last exit, its out-of-memory kill count and its volumes.
- It never holds a secret's value (decision 17). Secrets are kept across a runner restart in a memory-only tmpfs, `/run/arch-run/secrets/<instance>/` (decision 77), never in this file.
- It holds no wall-clock time, so the format needs no date or time handling (rule 19).

## Where the files are

`<state>/instances/<instance>.cxs`, where `<instance>` is the instance ID as 32 lower-case hex digits. `<state>/instances/` has mode 0700 and is owned by root. `serve` sets `<state>` itself and `<state>/roots/` to mode 0711, so an instance's unprivileged init can pass through them to mount its own root without listing them, and `<state>/logs/` to 0700 (JAM-727 decision 133).

**Writing.** The runner writes the whole file again on every change of state: to `<instance>.cxs.tmp` in the same directory, `fsync`, rename over `<instance>.cxs`, then `fsync` the directory. A crash leaves either the old file or the new one, never a mix. A leftover `.tmp` file is deleted at start.

**Deleting.** On `remove`, after the instance's root, run logs, cgroup and network links are gone, the runner deletes the file and syncs the directory. A file whose instance was half removed is finished being removed at the next start.

## File layout

Integers are little-endian. **Text** is a u16 byte length followed by that many bytes, in a character set of [ARCH-Artifact-Format](ARCH-Artifact-Format#manifest).

| # | Field | Encoding | Rules |
| --: | -- | -- | -- |
| 1 | magic | 4 bytes | ASCII `CXRS` |
| 2 | format | u16 | `1` |
| 3 | reserved | u16 | `0` |
| 4 | instance ID | 16 bytes | Not all zero; equal to the ID in the file's name |
| 5 | unit | text | Name characters, 1 to 63 bytes |
| 6 | release | text | Release characters, 1 to 64 bytes |
| 7 | slot | u32 | The slot the instance holds (decision 71) |
| 8 | uid base | u32 | The host uid that uid 0 inside maps to; the range is 65,536 IDs from it |
| 9 | address | 4 bytes | The instance's IPv4 address, in network byte order |
| 10 | start | u32 | Which start of the instance this is: the number of its current run log (`<state>/logs/<instance>/<start>.cxl`, wiki [ARCH-Run-Log-Format](ARCH-Run-Log-Format)); `0` before the first start |
| 11 | restarts | u32 | How many `restart` requests have completed, as in the run API's status |
| 12 | state | u8 | As in the run API: `1` starting, `2` running, `3` stopping, `4` exited |
| 13 | init pid | u32 | The host process ID of the instance's init stage; non-zero exactly when the state is 1, 2 or 3 |
| 14 | exit kind | u8 | `0` none, `1` code, `2` signal; `0` unless the state is 4 |
| 15 | exit value | u8 | The code (0 to 255) or signal (1 to 64); `0` when the exit kind is 0 |
| 16 | oom kills | u64 | The cgroup's `oom_kill` count when last recorded |
| 17 | volumes | u16 count, then per volume: host path text, mount path text, read-only u8 (`0` or `1`) | At most 64, sorted by mount path, mount paths distinct; paths as in the run API's `start` |
| 18 | checksum | u32 | CRC-32C ([`crc32c/1`](CrossDB-Storage-Format#crc32c1)) of fields 1 to 17 |

Nothing follows the checksum.

**Reading order.** A reader checks fields 1 to 17 in order, each against its own rule, then the rules that tie fields together (init pid and exit against the state, volume order), then the checksum, and last that nothing follows it. The first check that fails gives the error code, so a file cut short is `truncated`, never `bad-checksum`. Every error golden file is broken in exactly one way, with its checksum made good again, so the order matters only for files broken in more than one way.

## Reattaching at start

For each file that reads without error, in instance ID order:

1. The runner holds the file's slot. If the slot, uid base or address disagrees with what the current flags (`--first-uid`, `--instance-subnet`, `--max-instances`) give that slot, the runner refuses to start: changing those flags needs every instance removed first.
2. If the state is 1, 2 or 3, the runner opens the init pid with `pidfd_open` and checks that `/proc/<pid>/cgroup` names the instance's cgroup. If both hold, the instance is still running, and its init is still writing its run log (decision 80): the runner waits on its pidfd again and, when init ends, reads the exit from the run log's last record. Otherwise the instance ended while the runner was down: its state becomes 4 with the exit from the run log's `exit` record, or exit kind 0 (not known) if the log has none, and the runner records an `exited` event.
3. If the state is 4, nothing runs; the instance waits for `start`, `restart` or `remove`.

A file that fails to read is moved to `<state>/instances/broken/` with its error code, and the runner logs it and starts without that instance. The slot it named stays free, so an operator decides what to do with the instance's leftovers.

## Errors

| Code | Meaning |
| -- | -- |
| `truncated` | The file ends inside a field |
| `bad-magic` | The file does not start with `CXRS` |
| `unsupported-format` | The format is not `1` |
| `reserved-not-zero` | The reserved field is not `0` |
| `bad-value` | A field breaks its rule: an all-zero ID or one that disagrees with the file name, an unknown state or exit kind, an init pid that is zero when it must be set or set when it must be zero, an exit value out of range, a read-only flag that is not 0 or 1, more than 64 volumes |
| `bad-text` | A text field has a character outside its set or a length outside its range, or a path breaks the run API's path rules |
| `bad-order` | The volumes are not sorted by mount path, or a mount path repeats |
| `bad-checksum` | The checksum does not match |
| `trailing-bytes` | Bytes follow the checksum |

## Golden files

`arch/tools/arch-run/golden/run-state/v1/`, registered in `arch/formats.txt`. Each `<name>.cxs` has exactly one of `<name>.model` (what it reads to, one fact per line) or `<name>.error` (the code every reader must report). The valid files cover every state, every exit kind, no volumes and 64 volumes, and the largest values of every field. Every error code is pinned by at least one file.

## Versioning

Format 1 readers refuse any other `format` value. A later format adds a new number and keeps reading format 1's golden files, so a runner upgrade can reattach to instances started by the version before it.
