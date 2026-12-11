//! The format gate (rule 14; DB 10, JAM-737). Specified on the wiki page CrossDB-Storage-Format, sections "Format
//! policy" and "Format registry".
//!
//! [`check`] needs only the files:
//! - every line of `formats.txt` parses and names a workspace crate, a wiki page (and section), a golden directory
//!   and source files that exist;
//! - every golden directory has a `DIGESTS` file whose lines match their files' lengths and CRC-32C, and that lists
//!   every other file in the directory;
//! - every `golden/<id>/v<N>/` directory in the workspace is registered, and no file sits in a `golden` folder
//!   outside a registered directory.
//!
//! [`check_fuzz_targets`] is rule 13's fuzz gate (DB 6, JAM-733): every format's fuzz target (field 7) has its file
//! `testing/crossdb-fuzz/src/targets/<module>.rs` (the name with `-` read as `_`), that file declares the target
//! under that name, and the registry `targets/mod.rs` lists it. There is no opt-out, but the field may be
//! `pending:JAM-<digits>`, the Linear machinery ticket that will add the target (decision AL, 2026-12-09): the
//! per-PR run accepts and lists it ([`Report::pending`]), and the release run ([`run`] with `release`) fails on it.
//!
//! [`check_changes`] compares with a base commit through `git`:
//! - no committed golden file (or `DIGESTS` line) is changed or deleted; a move that keeps the bytes is allowed, and
//!   a `DIGESTS` file may only grow at its end;
//! - a change to a format's source files comes with a change to its wiki page and golden directory, or a commit
//!   since the base carries `Format-unchanged: <id>/<version> <reason>`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::report::{Report, Rule};
use crate::workspace::Workspace;

/// The registry file, relative to the workspace root.
pub const REGISTRY: &str = "formats.txt";
/// The digest file of every golden directory.
pub const DIGESTS: &str = "DIGESTS";
/// The third field of a skip line.
pub const SKIPPED: &str = "skipped";

/// The commit trailer that declares a source change leaves a format's bytes unchanged.
pub const TRAILER: &str = "Format-unchanged:";

/// One line of `formats.txt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub version: u32,
    pub krate: String,
    pub wiki_page: String,
    pub wiki_anchor: Option<String>,
    /// Relative to the workspace root, with `/`.
    pub golden: String,
    /// Relative to the workspace root, with `/`.
    pub sources: Vec<String>,
    /// The format's fuzz target in crossdb-fuzz's registry (rule 13), or the ticket that will add it.
    pub fuzz_target: FuzzTarget,
    /// 1-based line in `formats.txt`.
    pub line: usize,
}

/// Field 7 of a `formats.txt` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FuzzTarget {
    /// A target in crossdb-fuzz's registry; DB 6 checks that it exists.
    Named(String),
    /// `pending:JAM-<digits>`: the Linear machinery ticket (`JAM-<digits>`) that will add the target (decision AL).
    Pending(String),
}

/// The prefix of a pending fuzz target.
pub const PENDING: &str = "pending:";

/// Parses field 7: a target name (lowercase letters, digits and '-') or `pending:JAM-<digits>`.
pub fn parse_fuzz_target(field: &str) -> Result<FuzzTarget, String> {
    if let Some(ticket) = field.strip_prefix(PENDING) {
        let digits = ticket.strip_prefix("JAM-").unwrap_or("");
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(FuzzTarget::Pending(ticket.to_string()));
        }
        return Err(format!(
            "pending fuzz target '{field}' must be `pending:JAM-<digits>`, naming the ticket that adds the target"
        ));
    }
    if is_id(field) {
        Ok(FuzzTarget::Named(field.to_string()))
    } else {
        Err(format!(
            "fuzz target '{field}' must be lowercase letters, digits and '-', or `pending:JAM-<digits>`"
        ))
    }
}

impl Entry {
    pub fn name(&self) -> String {
        format!("{}/{}", self.id, self.version)
    }
}

fn is_id(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_rel_path(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('/')
        && !s.contains('\\')
        && !s.contains(':')
        && s.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
}

/// Parses the registry text. Problems are added to `report` against `formats.txt`.
pub fn parse(text: &str, report: &mut Report) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    let mut skipped: Vec<(String, u32, usize)> = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = i + 1;
        if raw.is_empty() || raw.starts_with('#') {
            continue;
        }
        let mut bad = |msg: String| report.add(Rule::Format, REGISTRY, Some(line), msg);
        let f: Vec<&str> = raw.split(' ').collect();
        // A skip line: `<id> <version> skipped <reason...>`, a version number that will never exist.
        if f.len() >= 3 && f[2] == SKIPPED {
            let version = f[1]
                .parse::<u32>()
                .ok()
                .filter(|&v| v >= 1 && !f[1].starts_with('0'));
            match version {
                Some(v) if is_id(f[0]) && f.len() >= 4 && f[3..].iter().all(|w| !w.is_empty()) => {
                    if skipped.iter().any(|(id, sv, _)| id == f[0] && *sv == v) {
                        bad(format!("{}/{v} is skipped twice", f[0]));
                    } else {
                        skipped.push((f[0].to_string(), v, line));
                    }
                }
                _ => bad("a skip line is '<id> <version> skipped <reason>', the reason one or more words separated by single spaces".into()),
            }
            continue;
        }
        if f.len() != 7 || f.iter().any(|x| x.is_empty()) {
            bad(format!(
                "expected 7 fields separated by single spaces (<id> <version> <crate> <wiki-page> <golden-dir> <sources> <fuzz-target>), found {}",
                f.len()
            ));
            continue;
        }
        if !is_id(f[0]) {
            bad(format!(
                "format ID '{}' must be lowercase letters, digits and '-'",
                f[0]
            ));
            continue;
        }
        let version = match f[1].parse::<u32>() {
            Ok(v) if v >= 1 && !f[1].starts_with('0') => v,
            _ => {
                bad(format!(
                    "version '{}' must be a decimal integer from 1",
                    f[1]
                ));
                continue;
            }
        };
        let (page, anchor) = match f[3].split_once('#') {
            Some((p, a)) => (p, Some(a.to_string())),
            None => (f[3], None),
        };
        let sources: Vec<String> = f[5].split(',').map(str::to_string).collect();
        if !is_rel_path(f[4]) || sources.iter().any(|s| !is_rel_path(s)) {
            bad("golden directory and sources must be relative paths inside the workspace, with '/'".into());
            continue;
        }
        let fuzz_target = match parse_fuzz_target(f[6]) {
            Ok(t) => t,
            Err(msg) => {
                bad(msg);
                continue;
            }
        };
        if out.iter().any(|e| e.id == f[0] && e.version == version) {
            bad(format!("{}/{version} is registered twice", f[0]));
            continue;
        }
        out.push(Entry {
            id: f[0].to_string(),
            version,
            krate: f[2].to_string(),
            wiki_page: page.to_string(),
            wiki_anchor: anchor,
            golden: f[4].trim_end_matches('/').to_string(),
            sources,
            fuzz_target,
            line,
        });
    }
    let mut ids: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
    for e in &out {
        ids.entry(&e.id).or_default().push(e.version);
    }
    for (id, v, line) in &skipped {
        if out.iter().any(|e| e.id == *id && e.version == *v) {
            report.add(
                Rule::Format,
                REGISTRY,
                Some(*line),
                format!("{id}/{v} is both registered and skipped"),
            );
            continue;
        }
        ids.entry(id).or_default().push(*v);
    }
    for (id, mut versions) in ids {
        versions.sort();
        if versions
            .iter()
            .enumerate()
            .any(|(i, &v)| v as usize != i + 1)
        {
            report.add(
                Rule::Format,
                REGISTRY,
                None,
                format!("{id}'s registered and skipped versions must run from 1 without gaps, found {versions:?}; declare a number that will never exist with '<id> <version> skipped <reason>'"),
            );
        }
    }
    out
}

/// Reads and parses `formats.txt` in `root`.
pub fn load(root: &Path, report: &mut Report) -> Vec<Entry> {
    match fs::read_to_string(root.join(REGISTRY)) {
        Ok(text) => parse(&text, report),
        Err(e) => {
            report.add(
                Rule::Format,
                REGISTRY,
                None,
                format!("cannot read the format registry: {e}"),
            );
            Vec::new()
        }
    }
}

/// The anchor GitHub gives a Markdown heading: lowercase, spaces become '-', and every character other than letters,
/// digits, '-' and '_' is dropped.
pub fn anchor_of(heading: &str) -> String {
    heading
        .trim()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c.to_ascii_lowercase()),
            _ => None,
        })
        .collect()
}

fn headings(markdown: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut fenced = false;
    for line in markdown.lines() {
        if line.starts_with("```") {
            fenced = !fenced;
        } else if !fenced && line.starts_with('#') {
            let text = line.trim_start_matches('#');
            if text.starts_with(' ') {
                out.insert(anchor_of(&text.replace('`', "")));
            }
        }
    }
    out
}

const P1: u64 = 0x9E37_79B1_85EB_CA87;
const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const P3: u64 = 0x1656_67B1_9E37_79F9;
const P4: u64 = 0x85EB_CA77_C2B2_AE63;
const P5: u64 = 0x27D4_EB2F_1656_67C5;

fn round(acc: u64, lane: u64) -> u64 {
    acc.wrapping_add(lane.wrapping_mul(P2))
        .rotate_left(31)
        .wrapping_mul(P1)
}

fn merge(acc: u64, v: u64) -> u64 {
    (acc ^ round(0, v)).wrapping_mul(P1).wrapping_add(P4)
}

fn le64(b: &[u8]) -> u64 {
    let mut w = [0u8; 8];
    w.copy_from_slice(&b[..8]);
    u64::from_le_bytes(w)
}

/// XXH64 (`xxh64/1`), as specified in the xxHash specification v0.2.0, section "XXH64 Algorithm Description"
/// (wiki: CrossDB-Storage-Format, "xxh64/1"). The policy tool has no dependency, so it carries its own copy; a test
/// checks it against the shared vector file `vectors/hashes-v1.txt`. Golden files are small, so it is not tuned.
pub fn xxh64(data: &[u8], seed: u64) -> u64 {
    let mut rest = data;
    let mut acc = if data.len() >= 32 {
        let mut v = [
            seed.wrapping_add(P1).wrapping_add(P2),
            seed.wrapping_add(P2),
            seed,
            seed.wrapping_sub(P1),
        ];
        while rest.len() >= 32 {
            for (i, lane) in v.iter_mut().enumerate() {
                *lane = round(*lane, le64(&rest[i * 8..]));
            }
            rest = &rest[32..];
        }
        let mut acc = v[0]
            .rotate_left(1)
            .wrapping_add(v[1].rotate_left(7))
            .wrapping_add(v[2].rotate_left(12))
            .wrapping_add(v[3].rotate_left(18));
        for lane in v {
            acc = merge(acc, lane);
        }
        acc
    } else {
        seed.wrapping_add(P5)
    };
    acc = acc.wrapping_add(data.len() as u64);
    while rest.len() >= 8 {
        acc = (acc ^ round(0, le64(rest)))
            .rotate_left(27)
            .wrapping_mul(P1)
            .wrapping_add(P4);
        rest = &rest[8..];
    }
    if rest.len() >= 4 {
        let lane = u64::from(u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]));
        acc = (acc ^ lane.wrapping_mul(P1))
            .rotate_left(23)
            .wrapping_mul(P2)
            .wrapping_add(P3);
        rest = &rest[4..];
    }
    for &b in rest {
        acc = (acc ^ u64::from(b).wrapping_mul(P5))
            .rotate_left(11)
            .wrapping_mul(P1);
    }
    acc ^= acc >> 33;
    acc = acc.wrapping_mul(P2);
    acc ^= acc >> 29;
    acc = acc.wrapping_mul(P3);
    acc ^ (acc >> 32)
}

/// The `DIGESTS` line for a file: `<file> len=<bytes> xxh64=<16 lowercase hex digits>`, XXH64 with seed 0 over the
/// whole file. (A whole-file CRC-32C would not do: over a file of blocks that each end in their own CRC, it depends
/// only on the length.)
pub fn digest_line(name: &str, bytes: &[u8]) -> String {
    format!("{name} len={} xxh64={:016x}", bytes.len(), xxh64(bytes, 0))
}

/// One parsed `DIGESTS` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Digest {
    pub file: String,
    pub len: u64,
    /// The whole-file XXH64, on the policy's lines. `None` on a format's own digest line (for example the runtime
    /// trace's `crc32c=` lines), which the format's tests check and the policy only reads for the file name.
    pub xxh64: Option<u64>,
}

/// Parses a `DIGESTS` line: `<file> [<note> ...] len=<n> xxh64=<16 hex digits>` (the policy's), or a format's own
/// `<file> [<note> ...] len=<n> <name>=<hex>`.
pub fn parse_digest(line: &str) -> Option<Digest> {
    let f: Vec<&str> = line.split(' ').collect();
    if f.len() < 3 {
        return None;
    }
    let len = f[f.len() - 2].strip_prefix("len=")?.parse().ok()?;
    let (name, hex) = f[f.len() - 1].split_once('=')?;
    let lower_hex =
        |h: &str| !h.is_empty() && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !lower_hex(hex) || name.is_empty() {
        return None;
    }
    let xxh64 = match name {
        "xxh64" if hex.len() == 16 => Some(u64::from_str_radix(hex, 16).ok()?),
        "xxh64" => return None,
        _ => None,
    };
    Some(Digest {
        file: f[0].to_string(),
        len,
        xxh64,
    })
}

fn files_in(dir: &Path) -> Result<Vec<(String, bool)>, std::io::Error> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        out.push((
            e.file_name().to_string_lossy().into_owned(),
            e.file_type()?.is_dir(),
        ));
    }
    out.sort();
    Ok(out)
}

/// Checks one golden directory's `DIGESTS`: every other file in the directory has exactly one `xxh64=` line, which
/// matches its bytes. With `write`, appends a line for every file without one (it never changes a line); returns the
/// number of lines written.
pub fn check_digests(root: &Path, golden: &str, write: bool, report: &mut Report) -> usize {
    let dir = root.join(golden);
    let digests_rel = format!("{golden}/{DIGESTS}");
    let files = match files_in(&dir) {
        Ok(f) => f,
        Err(e) => {
            report.add(
                Rule::Format,
                golden,
                None,
                format!("golden directory cannot be read: {e}"),
            );
            return 0;
        }
    };
    let text = fs::read_to_string(dir.join(DIGESTS)).unwrap_or_default();
    let mut listed = BTreeSet::new();
    for (i, line) in text.lines().enumerate() {
        let Some(d) = parse_digest(line) else {
            report.add(
                Rule::Format,
                &digests_rel,
                Some(i + 1),
                "expected `<file> [<note> ...] len=<bytes> xxh64=<16 lowercase hex digits>`",
            );
            continue;
        };
        let Ok(bytes) = fs::read(dir.join(&d.file)) else {
            report.add(
                Rule::Format,
                &digests_rel,
                Some(i + 1),
                format!(
                    "{} is listed but missing: a golden file was deleted",
                    d.file
                ),
            );
            continue;
        };
        let Some(want) = d.xxh64 else {
            continue;
        };
        if !listed.insert(d.file.clone()) {
            report.add(
                Rule::Format,
                &digests_rel,
                Some(i + 1),
                format!("{} has two xxh64 lines", d.file),
            );
            continue;
        }
        let (got_len, got) = (bytes.len() as u64, xxh64(&bytes, 0));
        if (got_len, got) != (d.len, want) {
            report.add(
                Rule::Format,
                &digests_rel,
                Some(i + 1),
                format!(
                    "{} is len={got_len} xxh64={got:016x}, DIGESTS says len={} xxh64={want:016x}: a golden file was changed",
                    d.file, d.len
                ),
            );
        }
    }
    let mut missing = Vec::new();
    for (name, is_dir) in &files {
        if name == DIGESTS {
            continue;
        }
        if *is_dir {
            report.add(
                Rule::Format,
                format!("{golden}/{name}"),
                None,
                "a golden directory holds files only",
            );
        } else if !listed.contains(name) {
            missing.push(name.clone());
        }
    }
    if write && !missing.is_empty() {
        let mut new = text.clone();
        if !new.is_empty() && !new.ends_with('\n') {
            new.push('\n');
        }
        for name in &missing {
            let bytes = fs::read(dir.join(name)).unwrap_or_default();
            new.push_str(&digest_line(name, &bytes));
            new.push('\n');
        }
        if let Err(e) = fs::write(dir.join(DIGESTS), new) {
            report.add(
                Rule::Format,
                &digests_rel,
                None,
                format!("cannot write: {e}"),
            );
        }
        return missing.len();
    }
    if !dir.join(DIGESTS).exists() {
        report.add(
            Rule::Format,
            &digests_rel,
            None,
            "missing: every golden directory has a DIGESTS file",
        );
    }
    for name in missing {
        report.add(
            Rule::Format,
            format!("{golden}/{name}"),
            None,
            "has no xxh64 line in DIGESTS (run `crossdb-policy formats --write-digests` to add it)",
        );
    }
    0
}

/// Every `golden` folder under the workspace members' directories, relative to the root.
fn golden_folders(ws: &Workspace) -> Vec<String> {
    let mut out = Vec::new();
    for m in &ws.members {
        let g = m.dir.join("golden");
        if g.is_dir() {
            out.push(format!("{}/golden", m.rel_dir));
        }
    }
    out.sort();
    out
}

fn walk_files(root: &Path, rel: &str, out: &mut Vec<String>) {
    let Ok(entries) = files_in(&root.join(rel)) else {
        return;
    };
    for (name, is_dir) in entries {
        let child = format!("{rel}/{name}");
        if is_dir {
            walk_files(root, &child, out);
        } else {
            out.push(child);
        }
    }
}

/// The static checks. `wiki` is the folder of the wiki pages (`docs/wiki/`). With `write_digests`, missing
/// `DIGESTS` lines are written first.
pub fn check(ws: &Workspace, wiki: &Path, write_digests: bool, report: &mut Report) -> Vec<Entry> {
    let root = &ws.root;
    let entries = load(root, report);
    let crates: BTreeSet<&str> = ws.members.iter().map(|m| m.name.as_str()).collect();
    let mut golden_dirs = BTreeSet::new();
    for e in &entries {
        let mut bad = |msg: String| {
            report.add(
                Rule::Format,
                REGISTRY,
                Some(e.line),
                format!("{}: {msg}", e.name()),
            )
        };
        if !crates.contains(e.krate.as_str()) {
            bad(format!("crate '{}' is not a workspace member", e.krate));
        }
        match fs::read_to_string(wiki.join(format!("{}.md", e.wiki_page))) {
            Ok(md) => {
                if let Some(a) = &e.wiki_anchor
                    && !headings(&md).contains(a)
                {
                    bad(format!(
                        "wiki page {} has no section with anchor #{a}",
                        e.wiki_page
                    ));
                }
            }
            Err(_) => bad(format!(
                "wiki page docs/wiki/{}.md does not exist",
                e.wiki_page
            )),
        }
        if !root.join(&e.golden).is_dir() {
            bad(format!("golden directory '{}' does not exist", e.golden));
        }
        for s in &e.sources {
            if !root.join(s).is_file() {
                bad(format!("source file '{s}' does not exist"));
            }
        }
        golden_dirs.insert(e.golden.clone());
    }
    for g in &golden_dirs {
        if root.join(g).is_dir() {
            check_digests(root, g, write_digests, report);
        }
    }
    let dir = fuzz_targets_dir(ws);
    check_fuzz_targets(root, &dir, &entries, report);
    for folder in golden_folders(ws) {
        let mut files = Vec::new();
        walk_files(root, &folder, &mut files);
        for f in files {
            let registered = golden_dirs.iter().any(|g| f.starts_with(&format!("{g}/")));
            if !registered {
                report.add(
                    Rule::Format,
                    &f,
                    None,
                    "golden file outside every registered golden directory: register its format in formats.txt, in golden/<id>/v<N>/",
                );
            }
        }
    }
    entries
}

/// Where the fuzz targets live, relative to the workspace root, unless the workspace says otherwise.
pub const FUZZ_TARGETS: &str = "testing/crossdb-fuzz/src/targets";

/// The fuzz-target folder of `ws`: its `[workspace.metadata.policy] fuzz-targets` ([`crate::workspace::Policy`],
/// whose path is checked when the workspace loads), else [`FUZZ_TARGETS`].
pub fn fuzz_targets_dir(ws: &Workspace) -> String {
    ws.policy
        .fuzz_targets
        .clone()
        .unwrap_or_else(|| FUZZ_TARGETS.to_string())
}

/// Rule 13's fuzz gate: every format names a fuzz target that exists and is registered in `dir` (relative to `root`).
/// A pending target is recorded in [`Report::pending`] instead; [`release_gate`] fails on it.
pub fn check_fuzz_targets(root: &Path, dir: &str, entries: &[Entry], report: &mut Report) {
    let registry = fs::read_to_string(root.join(dir).join("mod.rs")).unwrap_or_default();
    for e in entries {
        let target = match &e.fuzz_target {
            FuzzTarget::Named(t) => t,
            FuzzTarget::Pending(ticket) => {
                report.pending.push(crate::report::Pending {
                    format: e.name(),
                    ticket: ticket.clone(),
                    line: e.line,
                });
                continue;
            }
        };
        let module = target.replace('-', "_");
        let file = format!("{dir}/{module}.rs");
        let mut bad = |msg: String| {
            report.add(
                Rule::Fuzz,
                REGISTRY,
                Some(e.line),
                format!("{}: fuzz target '{target}' {msg}", e.name()),
            )
        };
        let Ok(source) = fs::read_to_string(root.join(&file)) else {
            bad(format!(
                "has no file {file}. Add the target before the format ships (rule 13)."
            ));
            continue;
        };
        if !source.contains(&format!("name: \"{target}\"")) {
            bad(format!(
                "is not declared in {file} (expected `name: \"{target}\"`)"
            ));
        }
        if !registry.contains(&format!("{module}::TARGET")) {
            bad(format!(
                "is not listed in {dir}/mod.rs (expected `{module}::TARGET` in `ALL`)"
            ));
        }
    }
}

/// The release gate (decision AL): a finding for every format whose fuzz target is still pending. Run before the MVP
/// is declared done, and nightly.
pub fn release_gate(report: &mut Report) {
    let pending = report.pending.clone();
    for p in pending {
        report.add(
            Rule::Fuzz,
            REGISTRY,
            Some(p.line),
            format!(
                "{}: fuzz target pending ({}). The release needs every format's fuzz target (rule 13).",
                p.format, p.ticket
            ),
        );
    }
}

/// One changed path between the base and `HEAD`, relative to the repository root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Added(String),
    Modified(String),
    Deleted(String),
    /// From, to, and whether the bytes are identical.
    Renamed(String, String, bool),
}

/// Parses `git diff --name-status -z -M` output.
pub fn parse_name_status(z: &str) -> Vec<Change> {
    let mut out = Vec::new();
    let mut it = z.split('\0').filter(|s| !s.is_empty());
    while let Some(status) = it.next() {
        let path = |it: &mut dyn Iterator<Item = &str>| it.next().unwrap_or_default().to_string();
        match status.as_bytes().first() {
            Some(b'A') | Some(b'C') => {
                if status.starts_with('C') {
                    path(&mut it);
                }
                out.push(Change::Added(path(&mut it)));
            }
            Some(b'D') => out.push(Change::Deleted(path(&mut it))),
            Some(b'R') => {
                let from = path(&mut it);
                let to = path(&mut it);
                out.push(Change::Renamed(from, to, status == "R100"));
            }
            _ => out.push(Change::Modified(path(&mut it))),
        }
    }
    out
}

/// What the change check needs from git; a trait so the tests can supply it.
pub trait History {
    /// The changes from `base` to `HEAD`.
    fn changes(&self, base: &str) -> Result<Vec<Change>, String>;
    /// A file's bytes at `base`, by repository-relative path.
    fn file_at(&self, base: &str, path: &str) -> Option<Vec<u8>>;
    /// The full messages of the commits in `base..HEAD`.
    fn messages(&self, base: &str) -> Result<String, String>;
    /// A file's bytes in the working tree, by repository-relative path.
    fn current(&self, path: &str) -> Option<Vec<u8>>;
}

/// [`History`] through the `git` command, run in the repository at `repo`.
pub struct Git {
    pub repo: PathBuf,
}

impl Git {
    fn run(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(args)
            .output()
            .map_err(|e| format!("cannot run git: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(out.stdout)
    }
}

impl Git {
    /// The repository holding the workspace at `workspace`, and the workspace's path in it with a trailing `/`
    /// (for example `crossdb/`), both as git reports them.
    pub fn locate(workspace: &Path) -> Result<(Git, String), String> {
        let here = Git {
            repo: workspace.to_path_buf(),
        };
        let line = |out: Vec<u8>| {
            String::from_utf8_lossy(&out)
                .trim_end_matches(['\r', '\n'])
                .to_string()
        };
        let top = line(here.run(&["rev-parse", "--show-toplevel"])?);
        let prefix = line(here.run(&["rev-parse", "--show-prefix"])?);
        Ok((
            Git {
                repo: PathBuf::from(top),
            },
            prefix,
        ))
    }
}

impl History for Git {
    fn changes(&self, base: &str) -> Result<Vec<Change>, String> {
        let out = self.run(&["diff", "--name-status", "-z", "-M", base, "HEAD", "--"])?;
        Ok(parse_name_status(&String::from_utf8_lossy(&out)))
    }
    fn file_at(&self, base: &str, path: &str) -> Option<Vec<u8>> {
        self.run(&["show", &format!("{base}:{path}")]).ok()
    }
    fn messages(&self, base: &str) -> Result<String, String> {
        let out = self.run(&["log", "--format=%B%x00", &format!("{base}..HEAD")])?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
    fn current(&self, path: &str) -> Option<Vec<u8>> {
        fs::read(self.repo.join(path)).ok()
    }
}

/// The `Format-unchanged` trailers in commit messages: the `<id>/<version>` each one names.
pub fn trailers(messages: &str) -> BTreeSet<String> {
    messages
        .lines()
        .filter_map(|l| l.trim().strip_prefix(TRAILER))
        .filter_map(|rest| {
            let mut parts = rest.split_whitespace();
            let name = parts.next()?;
            // A reason is required.
            parts.next()?;
            Some(name.to_string())
        })
        .collect()
}

/// Whether `to` is a `DIGESTS` file whose bytes at `base` (as `from`) are a prefix of its bytes now: lines were
/// only appended.
fn digests_grew(history: &dyn History, base: &str, from: &str, to: &str) -> bool {
    to.ends_with(&format!("/{DIGESTS}"))
        && history
            .file_at(base, from)
            .zip(history.current(to))
            .is_some_and(|(old, new)| new.len() > old.len() && new.starts_with(&old))
}

/// The checks against a base commit. `prefix` is the workspace's path in the repository (for example `crossdb/`),
/// `wiki_prefix` the wiki folder's (`docs/wiki/`).
pub fn check_changes(
    entries: &[Entry],
    history: &dyn History,
    base: &str,
    prefix: &str,
    wiki_prefix: &str,
    report: &mut Report,
) {
    let changes = match history.changes(base) {
        Ok(c) => c,
        Err(e) => {
            report.add(
                Rule::Format,
                REGISTRY,
                None,
                format!("cannot compare with {base}: {e}"),
            );
            return;
        }
    };
    let rel = |p: &str| p.strip_prefix(prefix).map(str::to_string);
    let golden_dirs: Vec<String> = entries
        .iter()
        .map(|e| format!("{}{}/", prefix, e.golden))
        .collect();
    let is_golden = |p: &str| {
        golden_dirs.iter().any(|g| p.starts_with(g.as_str()))
            || (p.starts_with(prefix) && p.split('/').any(|c| c == "golden"))
    };
    let mut touched: BTreeSet<String> = BTreeSet::new();
    for c in &changes {
        match c {
            Change::Added(p) => {
                touched.insert(p.clone());
            }
            Change::Modified(p) => {
                touched.insert(p.clone());
                if is_golden(p) && !digests_grew(history, base, p, p) {
                    report.add(
                            Rule::Format,
                            rel(p).unwrap_or(p.clone()),
                            None,
                            format!("a committed golden file was changed since {base}; golden files are frozen (add a new version instead)"),
                        );
                }
            }
            Change::Deleted(p) => {
                touched.insert(p.clone());
                if is_golden(p) {
                    report.add(
                        Rule::Format,
                        rel(p).unwrap_or(p.clone()),
                        None,
                        format!("a committed golden file was deleted since {base}; golden files are frozen"),
                    );
                }
            }
            Change::Renamed(from, to, same) => {
                touched.insert(from.clone());
                touched.insert(to.clone());
                if is_golden(from) && !same && !digests_grew(history, base, from, to) {
                    report.add(
                        Rule::Format,
                        rel(to).unwrap_or(to.clone()),
                        None,
                        format!("a committed golden file ({from}) was moved with its bytes changed; golden files are frozen"),
                    );
                }
            }
        }
    }
    let declared = match history.messages(base) {
        Ok(m) => trailers(&m),
        Err(e) => {
            report.add(
                Rule::Format,
                REGISTRY,
                None,
                format!("cannot read the commit messages since {base}: {e}"),
            );
            BTreeSet::new()
        }
    };
    for e in entries {
        let changed_sources: Vec<&String> = e
            .sources
            .iter()
            .filter(|s| touched.contains(&format!("{prefix}{s}")))
            .collect();
        if changed_sources.is_empty() || declared.contains(&e.name()) {
            continue;
        }
        let wiki = touched.contains(&format!("{wiki_prefix}{}.md", e.wiki_page));
        let golden_dir = format!("{prefix}{}/", e.golden);
        let golden = touched.iter().any(|p| p.starts_with(&golden_dir));
        if !(wiki && golden) {
            let missing = match (wiki, golden) {
                (false, false) => "its wiki page and golden directory",
                (false, true) => "its wiki page",
                _ => "its golden directory",
            };
            report.add(
                Rule::Format,
                changed_sources[0].as_str(),
                None,
                format!(
                    "{} source changed without {missing}. If the bytes are unchanged, add the commit trailer `{TRAILER} {} <reason>`",
                    e.name(),
                    e.name()
                ),
            );
        }
    }
}

/// Runs the static checks and, with `base`, the change checks. With `release`, a pending fuzz target is a finding
/// ([`release_gate`]). `root` is the workspace root; the repository root is its parent.
pub fn run(root: &Path, base: Option<&str>, write_digests: bool, release: bool) -> Report {
    let mut report = Report::default();
    let Some(ws) = crate::workspace::load(root, &mut report) else {
        return report;
    };
    report.crates = ws.members.len();
    // The wiki is `docs/wiki/` beside the workspace folder (`crossdb/`); ws.root is absolute.
    let wiki = crate::workspace::normalize(&ws.root.join("..").join("docs").join("wiki"));
    let entries = check(&ws, &wiki, write_digests, &mut report);
    report.formats = entries.len();
    if release {
        release_gate(&mut report);
    }
    if let Some(base) = base {
        match Git::locate(&ws.root) {
            Ok((git, prefix)) => {
                check_changes(&entries, &git, base, &prefix, "docs/wiki/", &mut report)
            }
            Err(e) => report.add(
                Rule::Format,
                REGISTRY,
                None,
                format!("cannot compare with {base}: {e}"),
            ),
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = "seq-pack 1 crossdb-prims CrossDB-Storage-Format#seq-pack1 crates/p/golden/seq-pack/v1 crates/p/src/seq.rs bitpack";

    #[test]
    fn parses_lines_and_rejects_bad_ones() {
        let mut r = Report::default();
        let e = parse(&format!("# c\n\n{LINE}\n"), &mut r);
        assert!(r.is_clean(), "{:?}", r.findings);
        assert_eq!(e[0].name(), "seq-pack/1");
        assert_eq!(e[0].wiki_anchor.as_deref(), Some("seq-pack1"));
        assert_eq!(e[0].fuzz_target, FuzzTarget::Named("bitpack".into()));
        assert_eq!(e[0].line, 3);

        for bad in [
            "seq-pack 1 crossdb-prims W g s",
            "Seq 1 c W g s f",
            "seq 0 c W g s f",
            "seq 01 c W g s f",
            "seq 1 c W ../g s f",
            "seq 1 c W g C:\\s f",
            "seq 1 c W g s F!",
            "seq 1 c W g s  f",
        ] {
            let mut r = Report::default();
            assert!(parse(bad, &mut r).is_empty(), "{bad}");
            assert_eq!(r.findings.len(), 1, "{bad}");
        }
        let mut r = Report::default();
        parse("a 1 c W g s f\na 1 c W g s f\nb 2 c W g s f", &mut r);
        assert_eq!(r.findings.len(), 2, "{:?}", r.findings);
    }

    #[test]
    fn skip_lines_fill_a_gap_and_nothing_else() {
        // A gap with no skip line is refused; the same gap with one is accepted.
        let mut r = Report::default();
        parse("a 1 c W g s f\na 3 c W g s f", &mut r);
        assert_eq!(r.findings.len(), 1, "{:?}", r.findings);
        let mut r = Report::default();
        let e = parse(
            "a 1 c W g s f\na 2 skipped a frozen file pins it\na 3 c W g s f",
            &mut r,
        );
        assert!(r.is_clean(), "{:?}", r.findings);
        assert_eq!(
            e.iter().map(Entry::name).collect::<Vec<_>>(),
            ["a/1", "a/3"]
        );

        for (text, findings) in [
            ("a 1 c W g s f\na 1 skipped why", 1), // both registered and skipped
            ("a 1 c W g s f\na 2 skipped why\na 2 skipped why", 1), // skipped twice
            ("a 1 c W g s f\na 2 skipped", 1),     // no reason
            ("a 1 c W g s f\na 2 skipped  why", 1), // double space
            ("a 1 c W g s f\na 02 skipped why", 1), // leading zero
        ] {
            let mut r = Report::default();
            parse(text, &mut r);
            assert_eq!(r.findings.len(), findings, "{text}: {:?}", r.findings);
        }
    }

    #[test]
    fn the_workspace_can_move_the_fuzz_targets() {
        let dir_of = |manifest: &str, folder: Option<&str>| {
            let s = crate::scratch::Scratch::empty("formats-fuzz-key").unwrap();
            s.write("Cargo.toml", manifest);
            if let Some(f) = folder {
                s.write(&format!("{f}/mod.rs"), "");
            }
            let mut r = Report::default();
            let ws = crate::workspace::load(&s.path(""), &mut r).expect("the workspace loads");
            // The scratch workspace has no lock file or members; count only the fuzz-targets findings.
            let found = r
                .findings
                .iter()
                .filter(|f| f.message.contains("fuzz-targets"))
                .count();
            (fuzz_targets_dir(&ws), found)
        };
        let ws = "[workspace]\nmembers = []\n";
        assert_eq!(
            dir_of(ws, None),
            (FUZZ_TARGETS.to_string(), 0),
            "the default"
        );
        let key = |v: &str| format!("{ws}\n[workspace.metadata.policy]\nfuzz-targets = {v}\n");
        assert_eq!(
            dir_of(&key("\"fuzz/src/targets\""), Some("fuzz/src/targets")),
            ("fuzz/src/targets".to_string(), 0)
        );
        for bad in [
            "\"fuzz/missing\"",
            "\"../elsewhere\"",
            "\"/abs\"",
            "\"\"",
            "3",
        ] {
            assert_eq!(
                dir_of(&key(bad), None),
                (FUZZ_TARGETS.to_string(), 1),
                "{bad}"
            );
        }
    }

    #[test]
    fn every_format_needs_a_registered_fuzz_target() {
        let s = crate::scratch::Scratch::empty("formats-fuzz").unwrap();
        let mut r = Report::default();
        let e = parse(
            &format!("{LINE}\nzigzag 1 c W g s varint\nrt 1 c W g s runtime-trace"),
            &mut r,
        );
        s.write(
            &format!("{FUZZ_TARGETS}/mod.rs"),
            "pub const ALL: &[Target] = &[bitpack::TARGET, runtime_trace::TARGET];\n",
        );
        s.write(
            &format!("{FUZZ_TARGETS}/bitpack.rs"),
            "pub const TARGET: Target = Target { name: \"bitpack\" };\n",
        );
        s.write(
            &format!("{FUZZ_TARGETS}/runtime_trace.rs"),
            "pub const TARGET: Target = Target { name: \"rt\" };\n",
        );
        check_fuzz_targets(&s.path(""), FUZZ_TARGETS, &e, &mut r);
        let got: Vec<(Rule, Option<usize>, bool)> = r
            .findings
            .iter()
            .map(|f| (f.rule, f.line, f.message.contains("has no file")))
            .collect();
        // bitpack passes; varint has no file; runtime-trace's file declares another name.
        assert_eq!(
            got,
            vec![(Rule::Fuzz, Some(2), true), (Rule::Fuzz, Some(3), false)],
            "{:#?}",
            r.findings
        );
        assert!(
            r.findings[1].message.contains("is not declared"),
            "{}",
            r.findings[1]
        );

        let mut r = Report::default();
        s.write(
            &format!("{FUZZ_TARGETS}/mod.rs"),
            "pub const ALL: &[Target] = &[];\n",
        );
        check_fuzz_targets(&s.path(""), FUZZ_TARGETS, &e[..1], &mut r);
        assert_eq!(r.findings.len(), 1);
        assert!(
            r.findings[0].message.contains("is not listed"),
            "{}",
            r.findings[0]
        );
    }

    #[test]
    fn anchors_follow_github() {
        assert_eq!(
            anchor_of("xxh3-64/1 and xxh3-128/1"),
            "xxh3-641-and-xxh3-1281"
        );
        assert_eq!(anchor_of("crc32c/1"), "crc32c1");
        assert_eq!(
            anchor_of("Compatibility: write epochs and finalize"),
            "compatibility-write-epochs-and-finalize"
        );
        let h = headings("# A\n```\n# not\n```\n## `seq-pack/1`\n#no");
        assert_eq!(
            h,
            BTreeSet::from(["a".to_string(), "seq-pack1".to_string()])
        );
    }

    fn splitmix_bytes(n: usize) -> Vec<u8> {
        let mut state = n as u64;
        let mut out = Vec::new();
        while out.len() < n {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            out.extend_from_slice(&(z ^ (z >> 31)).to_le_bytes());
        }
        out.truncate(n);
        out
    }

    #[test]
    fn xxh64_matches_the_shared_vector_file() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vectors/hashes-v1.txt");
        let text = fs::read_to_string(path).unwrap();
        let mut checked = 0;
        for line in text.lines().filter(|l| l.starts_with("xxh64 ")) {
            let f: Vec<&str> = line.split(' ').collect();
            let seed = u64::from_str_radix(f[1], 16).unwrap();
            let n: usize = f[2].strip_prefix("sm:").unwrap().parse().unwrap();
            let want = u64::from_str_radix(f[3], 16).unwrap();
            assert_eq!(xxh64(&splitmix_bytes(n), seed), want, "{line}");
            checked += 1;
        }
        assert!(checked > 1000, "{checked} vectors");
    }

    #[test]
    fn digest_lines_parse() {
        assert_eq!(digest_line("x", b""), "x len=0 xxh64=ef46db3751d8e999");
        let d = parse_digest("a.bin len=9 xxh64=00000000000000ff").unwrap();
        assert_eq!((d.file.as_str(), d.len, d.xxh64), ("a.bin", 9, Some(255)));
        let d = parse_digest("a.bin trace v1 len=9 crc32c=e3069283").unwrap();
        assert_eq!(
            (d.len, d.xxh64),
            (9, None),
            "a format's own digest line is read for its file only"
        );
        assert_eq!(parse_digest("a.bin len=9 xxh64=FF"), None);
        assert_eq!(parse_digest("a.bin len=9 xxh64=ff"), None);
        assert_eq!(parse_digest("a.bin 9 e3069283"), None);
    }

    #[test]
    fn digests_are_checked_and_only_ever_appended() {
        let s = crate::scratch::Scratch::empty("formats-digests").unwrap();
        s.write("g/a.bin", "hello");
        s.write("g/b.bin", "world");
        let mut r = Report::default();
        check_digests(&s.root, "g", false, &mut r);
        assert_eq!(r.findings.len(), 3, "{:?}", r.findings); // no DIGESTS, two unlisted files
        s.write("g/DIGESTS", "a.bin note len=5 crc32c=00000000\n");
        let mut r = Report::default();
        check_digests(&s.root, "g", false, &mut r);
        assert_eq!(
            r.findings.len(),
            2,
            "a format's own line doesn't count: {:?}",
            r.findings
        );
        s.remove("g/DIGESTS");

        let mut r = Report::default();
        assert_eq!(check_digests(&s.root, "g", true, &mut r), 2);
        assert!(r.is_clean());
        assert_eq!(
            s.read("g/DIGESTS"),
            format!(
                "{}\n{}\n",
                digest_line("a.bin", b"hello"),
                digest_line("b.bin", b"world")
            )
        );

        s.write("g/a.bin", "HELLO");
        s.remove("g/b.bin");
        s.write("g/c.bin", "new");
        let mut r = Report::default();
        assert_eq!(check_digests(&s.root, "g", true, &mut r), 1);
        let msgs: Vec<String> = r.findings.iter().map(|f| f.message.clone()).collect();
        assert_eq!(msgs.len(), 2, "{msgs:?}");
        assert!(msgs[0].contains("a golden file was changed"), "{msgs:?}");
        assert!(msgs[1].contains("deleted"), "{msgs:?}");
        assert!(
            s.read("g/DIGESTS")
                .starts_with(&digest_line("a.bin", b"hello")),
            "existing lines are never rewritten"
        );
    }

    #[test]
    fn name_status_and_trailers_parse() {
        let z = "M\0crossdb/a\0D\0crossdb/b\0R100\0x/old\0x/new\0R087\0y/old\0y/new\0A\0z\0";
        assert_eq!(
            parse_name_status(z),
            vec![
                Change::Modified("crossdb/a".into()),
                Change::Deleted("crossdb/b".into()),
                Change::Renamed("x/old".into(), "x/new".into(), true),
                Change::Renamed("y/old".into(), "y/new".into(), false),
                Change::Added("z".into()),
            ]
        );
        let t = trailers(
            "JAM-1: x\n\nFormat-unchanged: crc32c/1 speed-up only\n\0Format-unchanged: seq-pack/1\n",
        );
        assert_eq!(
            t,
            BTreeSet::from(["crc32c/1".to_string()]),
            "a trailer needs a reason"
        );
    }

    struct Fake {
        changes: Vec<Change>,
        messages: String,
        old: Option<Vec<u8>>,
        new: Option<Vec<u8>>,
    }
    impl History for Fake {
        fn changes(&self, _: &str) -> Result<Vec<Change>, String> {
            Ok(self.changes.clone())
        }
        fn file_at(&self, _: &str, _: &str) -> Option<Vec<u8>> {
            self.old.clone()
        }
        fn messages(&self, _: &str) -> Result<String, String> {
            Ok(self.messages.clone())
        }
        fn current(&self, _: &str) -> Option<Vec<u8>> {
            self.new.clone()
        }
    }

    fn entries() -> Vec<Entry> {
        let mut r = Report::default();
        parse(LINE, &mut r)
    }

    fn run_fake(changes: Vec<Change>, messages: &str) -> Vec<String> {
        run_fake_files(changes, messages, None, None)
    }

    fn run_fake_files(
        changes: Vec<Change>,
        messages: &str,
        old: Option<&str>,
        new: Option<&str>,
    ) -> Vec<String> {
        let mut r = Report::default();
        let fake = Fake {
            changes,
            messages: messages.into(),
            old: old.map(|s| s.as_bytes().to_vec()),
            new: new.map(|s| s.as_bytes().to_vec()),
        };
        check_changes(&entries(), &fake, "base", "crossdb/", "docs/wiki/", &mut r);
        r.findings
            .iter()
            .map(|f| format!("{}: {}", f.file, f.message))
            .collect()
    }

    #[test]
    fn frozen_golden_files_and_moves() {
        let g = "crossdb/crates/p/golden/seq-pack/v1/seq.bin".to_string();
        assert!(run_fake(vec![Change::Modified(g.clone())], "")[0].contains("was changed"));
        assert!(run_fake(vec![Change::Deleted(g.clone())], "")[0].contains("was deleted"));
        assert!(
            run_fake(
                vec![Change::Deleted("crossdb/crates/q/golden/old/v1/x".into())],
                ""
            )[0]
            .contains("deleted")
        );
        assert!(
            run_fake(
                vec![Change::Renamed(
                    "crossdb/crates/p/golden/seq.bin".into(),
                    g.clone(),
                    true
                )],
                ""
            )
            .is_empty()
        );
        assert!(
            run_fake(
                vec![Change::Renamed(
                    "crossdb/crates/p/golden/seq.bin".into(),
                    g.clone(),
                    false
                )],
                ""
            )[0]
            .contains("bytes changed")
        );
        assert!(run_fake(vec![Change::Added(g)], "").is_empty());
        let d = "crossdb/crates/p/golden/seq-pack/v1/DIGESTS".to_string();
        let moved = || {
            vec![Change::Renamed(
                "crossdb/crates/p/golden/x/DIGESTS".into(),
                d.clone(),
                false,
            )]
        };
        assert!(
            run_fake_files(
                moved(),
                "",
                Some(
                    "a
"
                ),
                Some(
                    "a
b
"
                )
            )
            .is_empty(),
            "appended"
        );
        assert_eq!(
            run_fake_files(
                moved(),
                "",
                Some(
                    "a
"
                ),
                Some(
                    "c
b
"
                )
            )
            .len(),
            1,
            "rewritten"
        );
        assert!(
            run_fake_files(
                vec![Change::Modified(d.clone())],
                "",
                Some(
                    "a
"
                ),
                Some(
                    "a
b
"
                )
            )
            .is_empty()
        );
        assert_eq!(
            run_fake_files(
                vec![Change::Modified(d)],
                "",
                Some(
                    "a
b
"
                ),
                Some(
                    "a
"
                )
            )
            .len(),
            1,
            "shrunk"
        );
        assert!(
            run_fake(
                vec![Change::Modified("crossdb/crates/p/src/other.rs".into())],
                ""
            )
            .is_empty()
        );
    }

    /// The change check through the real `git`, from a workspace folder below the repository root, as in CI.
    #[test]
    fn real_git_from_a_workspace_subfolder() {
        let s = crate::scratch::Scratch::empty("formats-git").unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&s.root)
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q"]);
        s.write("crossdb/crates/p/golden/seq-pack/v1/a.bin", "frozen");
        s.write("crossdb/crates/p/src/seq.rs", "// v1");
        s.write("docs/wiki/CrossDB-Storage-Format.md", "# x");
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "base"]);
        let base = git(&["rev-parse", "HEAD"]);
        s.write("crossdb/crates/p/golden/seq-pack/v1/a.bin", "changed");
        s.write("crossdb/crates/p/src/seq.rs", "// v1, faster");
        git(&["commit", "-q", "-am", "change"]);

        let (repo, prefix) = Git::locate(&s.root.join("crossdb")).unwrap();
        assert_eq!(prefix, "crossdb/");
        let mut r = Report::default();
        check_changes(&entries(), &repo, &base, &prefix, "docs/wiki/", &mut r);
        let msgs: Vec<String> = r
            .findings
            .iter()
            .map(|f| format!("{}: {}", f.file, f.message))
            .collect();
        assert_eq!(msgs.len(), 2, "{msgs:?}");
        assert!(
            msgs[0].starts_with(
                "crates/p/golden/seq-pack/v1/a.bin: a committed golden file was changed"
            ),
            "{msgs:?}"
        );
        assert!(
            msgs[1].contains("seq-pack/1 source changed without its wiki page."),
            "{msgs:?}"
        );

        // A trailer on a later commit declares the source change byte-neutral; the frozen file still fails.
        git(&[
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
            "-m",
            "Format-unchanged: seq-pack/1 comment only",
        ]);
        let mut r = Report::default();
        check_changes(&entries(), &repo, &base, &prefix, "docs/wiki/", &mut r);
        assert_eq!(r.findings.len(), 1, "{:?}", r.findings);
    }

    #[test]
    fn source_changes_need_wiki_and_golden_or_a_trailer() {
        let src = Change::Modified("crossdb/crates/p/src/seq.rs".into());
        let wiki = Change::Modified("docs/wiki/CrossDB-Storage-Format.md".into());
        let golden = Change::Added("crossdb/crates/p/golden/seq-pack/v1/more.bin".into());
        let f = run_fake(vec![src.clone()], "");
        assert_eq!(f.len(), 1);
        assert!(
            f[0].contains("seq-pack/1 source changed without its wiki page and golden directory"),
            "{f:?}"
        );
        assert!(
            run_fake(vec![src.clone(), wiki.clone()], "")[0]
                .contains("without its golden directory")
        );
        assert!(
            run_fake(vec![src.clone(), golden.clone()], "")[0].contains("without its wiki page")
        );
        assert!(run_fake(vec![src.clone(), wiki, golden], "").is_empty());
        assert!(
            run_fake(
                vec![src.clone()],
                "x\n\nFormat-unchanged: seq-pack/1 doc comment only\n"
            )
            .is_empty()
        );
        assert_eq!(
            run_fake(vec![src], "Format-unchanged: crc32c/1 other format\n").len(),
            1
        );
    }

    #[test]
    fn a_malformed_pending_marker_is_a_syntax_error() {
        for good in ["pending:JAM-1", "pending:JAM-733"] {
            let mut r = Report::default();
            let e = parse(&format!("a 1 c W g s {good}"), &mut r);
            assert!(r.is_clean(), "{good}: {:?}", r.findings);
            assert_eq!(
                e[0].fuzz_target,
                FuzzTarget::Pending(good[PENDING.len()..].to_string())
            );
        }
        for bad in [
            "pending:",
            "pending:JAM-",
            "pending:JAM-7a",
            "pending:jam-7",
            "pending:LIN-7",
            "pending:JAM-7,JAM-8",
            "pending:JAM--7",
            "Pending:JAM-7",
            "pending-JAM-7",
        ] {
            let mut r = Report::default();
            assert!(
                parse(&format!("a 1 c W g s {bad}"), &mut r).is_empty(),
                "{bad}"
            );
            assert_eq!(r.findings.len(), 1, "{bad}");
            assert_eq!(r.findings[0].rule, Rule::Format, "{bad}");
        }
    }

    #[test]
    fn a_pending_fuzz_target_passes_per_pr_and_fails_at_release() {
        let s = crate::scratch::Scratch::empty("formats-fuzz-pending").unwrap();
        s.write(
            &format!("{FUZZ_TARGETS}/mod.rs"),
            "pub const ALL: &[Target] = &[];
",
        );
        let mut r = Report::default();
        let e = parse(
            "a 1 c W g s pending:JAM-976
b 1 c W g s missing",
            &mut r,
        );
        check_fuzz_targets(&s.path(""), FUZZ_TARGETS, &e[..1], &mut r);
        // Per PR: accepted, and listed with its ticket.
        assert!(r.is_clean(), "{:?}", r.findings);
        assert_eq!(
            r.pending,
            vec![crate::report::Pending {
                format: "a/1".into(),
                ticket: "JAM-976".into(),
                line: 1
            }]
        );
        assert!(
            r.github_pending_annotations("crossdb/")
                .starts_with("::warning file=crossdb/formats.txt,line=1,")
        );
        // At release: a finding.
        release_gate(&mut r);
        assert_eq!(r.findings.len(), 1);
        assert_eq!(r.findings[0].rule, Rule::Fuzz);
        assert!(
            r.findings[0]
                .message
                .contains("a/1: fuzz target pending (JAM-976)")
        );

        // A pending target never excuses a named one that is missing.
        let mut r = Report::default();
        check_fuzz_targets(&s.path(""), FUZZ_TARGETS, &e, &mut r);
        assert_eq!(r.findings.len(), 1, "{:?}", r.findings);
        assert!(r.findings[0].message.contains("has no file"));
        assert_eq!(r.pending.len(), 1);
    }
}
