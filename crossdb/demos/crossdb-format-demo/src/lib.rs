//! The DB 10 (JAM-737) visual demo, in three parts:
//!
//! 1. [`corpus`]: every format version in `crossdb/formats.txt` decodes its golden files and matches its `DIGESTS`;
//!    each decoded file is counted in `crossdb_prims::format`'s per-version counters, which the demo prints.
//! 2. [`broken_decoder`]: a `seq-pack/1` decoder with an incompatible change (one bit of one value) fails the
//!    golden check, which names the file, the byte offset and the field.
//! 3. [`edited_golden_file`]: in a temporary git worktree of the current commit, one byte of a committed golden file
//!    is changed and committed; `crossdb-policy formats --base <the original commit>` rejects it.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

use crossdb_golden::{GoldenError, Outcome};
use crossdb_policy::report::Report;
use crossdb_prims::bitpack::{PackError, seq};
use crossdb_prims::format::{self, Event, FormatKey, FormatStats};

/// Part 1: the outcome of every registered format version, and the counters after decoding.
pub fn corpus(root: &Path) -> (Vec<Outcome>, Vec<FormatStats>) {
    let outcomes = crossdb_golden::check_all(root);
    for o in &outcomes {
        if let (Ok((decoded, _)), Some((id, version))) = (&o.result, o.name.split_once('/')) {
            let key = FormatKey::of(id);
            let version: u16 = version.parse().unwrap_or(0);
            for _ in 0..*decoded {
                format::count(key, version, Event::Read);
            }
        }
    }
    (outcomes, format::stats())
}

/// The broken decoder of part 2: the real one, then value 7 of the 5-bit run has its low bit flipped.
pub fn off_by_one_bit(bytes: &[u8], width: u32, out: &mut [u64]) -> Result<(), PackError> {
    seq::unpack(bytes, width, out)?;
    if width == 5 {
        out[7] ^= 1;
    }
    Ok(())
}

/// Part 2: the golden check of `seq-pack/1` with [`off_by_one_bit`].
pub fn broken_decoder(root: &Path) -> Result<usize, GoldenError> {
    let dir = root.join("crates/crossdb-prims/golden/seq-pack/v1");
    crossdb_golden::check_seq_pack_with(&dir, off_by_one_bit)
}

/// The golden file part 3 edits, relative to the workspace root.
pub const EDITED: &str = "crates/crossdb-prims/golden/zigzag/v1/zigzag.txt";

/// What part 3 did and what the gate said.
pub struct Edit {
    /// The commit compared with.
    pub base: String,
    /// The byte changed: its offset and the old and new values.
    pub offset: usize,
    pub old: u8,
    pub new: u8,
    pub report: Report,
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=crossdb-format-demo",
            "-c",
            "user.email=demo@invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Part 3. The worktree is created in the system temp folder and removed afterwards; the checkout at `root` is not
/// touched.
pub fn edited_golden_file(root: &Path) -> Result<Edit, String> {
    let base = git(root, &["rev-parse", "HEAD"])?;
    let prefix = git(root, &["rev-parse", "--show-prefix"])?;
    let wt: PathBuf =
        std::env::temp_dir().join(format!("crossdb-format-demo-{}", std::process::id()));
    let _ = git(
        root,
        &["worktree", "remove", "--force", &wt.to_string_lossy()],
    );
    git(
        root,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            &wt.to_string_lossy(),
            &base,
        ],
    )?;
    let result = (|| {
        let ws = wt.join(&prefix);
        let file = ws.join(EDITED);
        let mut bytes = std::fs::read(&file).map_err(|e| e.to_string())?;
        // The last hex digit of the first line, `-64 000000000000007f`: the encoding of -64 becomes 0x7e.
        let offset = bytes.iter().position(|&b| b == b'\n').ok_or("no line")? - 1;
        let old = bytes[offset];
        let new = if old == b'f' { b'e' } else { b'f' };
        bytes[offset] = new;
        std::fs::write(&file, &bytes).map_err(|e| e.to_string())?;
        git(
            &wt,
            &[
                "commit",
                "--quiet",
                "-am",
                "Demo: edit a committed golden file",
            ],
        )?;
        let report = crossdb_policy::formats::run(&ws, Some(&base), false, false);
        Ok(Edit {
            base: base.clone(),
            offset,
            old,
            new,
            report,
        })
    })();
    git(
        root,
        &["worktree", "remove", "--force", &wt.to_string_lossy()],
    )?;
    result
}
