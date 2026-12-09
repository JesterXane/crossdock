# ARCH Artifact Format

_Last updated: 2026-12-09, during JAM-727 (ARCH 59). Format 1 was approved by the user on 2026-12-09: the signature as an appended trailer, regular files only. Its reader and writer are `arch/crates/arch-artifact`._

An **artifact** is the unit Crossdock's process runner (`arch-run`, ARCH 59) starts. It is one signed file, `<unit>-<release>.cxa`, holding a **manifest**: the program's entry point, its arguments and environment, its resource limits, ports, workload identity, any extra system calls it needs, and the list of its files with each file's SHA-512. The files themselves are not inside the artifact. They live once per node in a **content-addressed store**, named by their SHA-512, so two artifacts that ship the same file (for example two .NET apps on the same runtime) share one copy (decision 9).

Rule 14 applies: this page is written before the code, the format is versioned, and golden files (planned: `arch/crates/arch-artifact/golden/artifact/v1/`) must be read the same way by every later version. The artifact file is untrusted input, so rule 19 applies to its reader: it is fuzzed nightly for robustness (no crash or hang, bounded memory, every input refused or round-tripped). The signature is Ed25519 (RFC 8032), from `crossdb-crypto`.

## Design rules

- **Canonical.** Every manifest has exactly one encoding (decision 10). Integers are fixed-width little-endian; lists are sorted strictly; reserved fields are zero; nothing follows the last field. A reader refuses any input that is not the canonical encoding of its own result, so a signature always covers exactly one meaning.
- **Signature first.** A reader checks the signature over the manifest's bytes before it parses any field (see [Reading order](#reading-order)).
- **Refuse, never repair.** No field has a default and no error is skipped.

## File layout

An artifact file is the manifest bytes followed by a fixed 104-byte signature block:

```
+----------------------------+---------------------------+
| manifest (variable length) | signature block (104 B)   |
+----------------------------+---------------------------+
```

### Signature block

| Offset | Size | Field | Value |
| --: | --: | -- | -- |
| 0 | 4 | magic | ASCII `CXAS` |
| 4 | 2 | format | `1` (u16) |
| 6 | 2 | reserved | `0` |
| 8 | 32 | public key | The signer's Ed25519 public key (RFC 8032 section 5.1.5) |
| 40 | 64 | signature | Ed25519 signature of the 64-byte SHA-512 (FIPS 180-4) of the manifest bytes |

The signed message is the manifest's SHA-512 digest, 64 bytes, signed with plain Ed25519. (This is not Ed25519ph, the pre-hashed variant of RFC 8032 section 5.1; the digest is simply the message.) The runner accepts a signature only from a public key in its trusted-keys list.

### Manifest

| # | Field | Encoding | Rules |
| --: | -- | -- | -- |
| 1 | magic | 4 bytes | ASCII `CXAM` |
| 2 | format | u16 | `1` |
| 3 | reserved | u16 | `0` |
| 4 | unit | text | Name characters (below), 1 to 63 bytes, starting with a letter |
| 5 | release | text | Release characters (below), 1 to 64 bytes |
| 6 | runtime | u8 | `1` self-contained .NET, `2` static native binary. Chooses the seccomp allow-list (decision 15) |
| 7 | entry | text | A path in the file list whose mode is `0o555` |
| 8 | args | u16 count, then text each | At most 256; each 0 to 4096 bytes of argument text |
| 9 | env | u16 count, then name text and value text each | At most 256; names strictly ascending; names are environment-name characters, 1 to 128 bytes, not starting with a digit; values 0 to 4096 bytes of argument text. Never secrets (decision 17) |
| 10 | cpu weight | u16 | 1 to 10000, the range of cgroup v2's `cpu.weight` ([Control Group v2](https://docs.kernel.org/admin-guide/cgroup-v2.html), "cpu.weight") |
| 11 | cpu quota | u32 | Microseconds per period; `0` means no quota |
| 12 | cpu period | u32 | Microseconds, 1000 to 1000000 (our own bounds: 1 ms to 1 s) |
| 13 | memory max | u64 | Bytes, above 0, a multiple of 4096 (our own rule: whole 4 KiB pages) |
| 14 | io weight | u16 | 1 to 10000, the range of cgroup v2's `io.weight` (same page, "io.weight") |
| 15 | pids max | u32 | Above 0 |
| 16 | ports | u16 count, then protocol u8 and port u16 each | At most 256; protocol `1` TCP or `2` UDP; port 1 to 65535; pairs strictly ascending |
| 17 | identity | text | Identity characters, 1 to 253 bytes: the workload identity ARCH 19 will issue a certificate for |
| 18 | extra syscalls | u16 count, then name text and reason text each | At most 64; names strictly ascending, syscall-name characters, 1 to 64 bytes; each reason 1 to 512 bytes of argument text |
| 19 | files | u32 count, then each file | 1 to 1,000,000 files; see [Files](#files) |

**Text** is a u16 byte length followed by that many bytes. Character sets, all ASCII:

| Set | Characters |
| -- | -- |
| name | `a`–`z`, `0`–`9`, `-` |
| release | `A`–`Z`, `a`–`z`, `0`–`9`, `.`, `_`, `-` |
| environment name | `A`–`Z`, `0`–`9`, `_` |
| identity | `a`–`z`, `0`–`9`, `.`, `-` |
| syscall name | `a`–`z`, `0`–`9`, `_` |
| path component | `A`–`Z`, `a`–`z`, `0`–`9`, `.`, `_`, `-`, `+`, `@` |
| argument text | bytes 0x20 to 0x7E |

### Files

Each file is:

| Field | Encoding | Rules |
| -- | -- | -- |
| path | text | 1 to 4096 bytes: components of path-component characters, 1 to 255 bytes each, joined by `/`. No leading or trailing `/`, no empty component, and no component `.` or `..` |
| mode | u16 | `0o444` (read-only) or `0o555` (read-only, executable) |
| size | u64 | Bytes |
| sha512 | 64 bytes | SHA-512 of the file's contents |

Paths are strictly ascending by bytes, so no path appears twice. No path may also be the directory of another (a file `a` and a file `a/b` cannot both appear). Directories are implied by the paths and are created `0o555`. Format 1 has no symbolic links, hard links, device files or empty directories.

## Reading order

1. Refuse a file over 64 MiB or under 104 + 8 bytes.
2. Split off the last 104 bytes as the signature block; check its magic, format and reserved field.
3. Refuse a public key not in the trusted-keys list.
4. Verify the Ed25519 signature over SHA-512 of the manifest bytes (strict, small-order points refused: `crossdb-crypto`).
5. Only then parse the manifest, field by field, applying every rule above, and refuse trailing bytes.
6. Re-encode the parsed manifest and refuse it unless the bytes are identical (the canonical check).

## Signing key file

`arch-artifact keygen` writes a signing key and `arch-artifact build` reads it (decision 33). The file is ASCII text, one line:

```
cxa-ed25519-seed-1 <64 lowercase hex digits>
```

- The 64 hex digits are the 32-byte Ed25519 secret seed (RFC 8032 section 5.1.5). The public key is derived from it, never stored beside it.
- The line ends with one LF, or the file ends right after the digits (83 or 84 bytes). Anything else, including CRLF, upper-case hex, a second line or another prefix, is refused.
- `keygen` creates the file new (it never overwrites one) with mode `0o600`. On Unix the reader refuses a key file that its group or others can read or write (any bit of `0o077`). Windows has no such mode bits, so the check runs on Unix only.
- A key is read only from a file named on the command line, never from an environment variable or a command-line argument, which other processes on the machine can read ([proc_pid_environ(5)](https://man7.org/linux/man-pages/man5/proc_pid_environ.5.html), [proc_pid_cmdline(5)](https://man7.org/linux/man-pages/man5/proc_pid_cmdline.5.html)).

The trusted-keys list a runner reads has the same form as the golden set's `trusted-keys`: one public key per line, 64 lowercase hex digits.

## Store layout

A node's store and a directory source (decision 11) share one layout:

```
<root>/
  blobs/<first 2 hex digits>/<128 hex digits of the SHA-512>     a file listed as not executable, mode 0o444
  blobs/<first 2 hex digits>/<128 hex digits of the SHA-512>.x   a file listed as executable, mode 0o555
  artifacts/<unit>/<release>.cxa                               artifact files (directory source only)
```

There is one blob per distinct content and mode. The runner builds an instance's root from hard links to blobs, and a hard link shares its file's mode, so a content listed as executable in one artifact and not in another is stored twice (JAM-727 decision 62, 2026-12-09). The builder writes each file into a directory source under the name for its mode, and a node copies it under the same name.

A file enters the store only after its SHA-512 is checked while it is copied in, and it is written to a temporary name in the same directory, synced, then renamed into place, so a crash never leaves a partial blob under a real name.

## Errors

A reader reports the first rule an input breaks, as one of these codes. Signature-block codes come first, because the reading order checks the signature before any manifest field.

| Code | Meaning |
| -- | -- |
| `bad-size` | The file is over 64 MiB or under 112 bytes |
| `bad-signature-block` | The signature block's magic, format or reserved field is wrong |
| `untrusted-key` | The signing key is not in the trusted-keys list |
| `bad-signature` | The Ed25519 signature does not verify (including a non-canonical S, a bad public key or R, and small-order points) |
| `truncated` | The manifest ends inside a field, or a file count is larger than the remaining bytes could hold |
| `bad-magic` | The manifest does not start with `CXAM` |
| `unsupported-format` | The manifest's format is not `1` |
| `reserved-not-zero` | The manifest's reserved field is not `0` |
| `bad-text` | A text field has the wrong length, a byte outside its character set, or a byte above 0x7F |
| `too-many` | A list is over its limit, or there are no files |
| `out-of-range` | A number, runtime kind, protocol or mode is outside its allowed values |
| `not-sorted` | A list that must be strictly ascending is not (this includes duplicates) |
| `bad-path` | A file path breaks the path rules |
| `path-prefix` | A directory of a file's path is itself a file of the list |
| `bad-entry` | The entry is not a file of the list with mode `0o555` |
| `trailing-bytes` | Bytes follow the last file |
| `not-canonical` | The bytes decode but are not the canonical encoding of the result. Step 6 keeps this check, but no format 1 input can reach it: fixed widths and strict ordering give each manifest exactly one encoding |

The code is `arch_artifact::manifest::Error::code` and `arch_artifact::signed::OpenError::code` (`arch/crates/arch-artifact/src/`).

## Golden files

`arch/crates/arch-artifact/golden/artifact/v1/`, checked by `version_1_golden_files_open_to_their_model_or_error` (`arch/crates/arch-artifact/tests/golden.rs`) and registered in `arch/formats.txt`, so `crossdb-policy formats --root arch` freezes them.

- `trusted-keys`: the public key the set is signed with, as 64 hex digits. It is a test key: its seed (32 bytes of 0x47) is public, so it must never be trusted by a real runner.
- Each `<name>.cxa` has exactly one of:
  - `<name>.model`: the manifest it opens to, one fact per line (`arch_artifact::manifest::canonical`). Valid files cover a static native server, a .NET app with nested paths and `+` and `@` in names, the smallest values of every field, and the largest.
  - `<name>.error`: the code every reader must report. Every code above except `not-canonical` is pinned by at least one file.
- Every valid file is also exactly what sealing its manifest with the golden key writes (Ed25519 signing is deterministic, RFC 8032 section 5.1.6).

## Fuzzing

The `artifact` target of `arch-fuzz` (`arch/testing/arch-fuzz/src/targets/artifact.rs`) mutates the golden files. Every input must be refused with a code from the table, or open and re-encode to the same bytes. A mutated file rarely keeps a valid signature, so the target also feeds the manifest decoder directly. CI runs 20,000 inputs per target, and the ARCH nightly workflow runs 10,000,000.

## Versioning

Format 1 readers refuse any other `format` value in either block. A later format adds a new number and keeps reading format 1's golden files.
