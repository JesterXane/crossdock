//! The corpus: inputs that reached new coverage, in memory and on disk (DB 6, JAM-733).
//!
//! On disk a corpus is a folder of raw input files, each named by the XXH3-64 of its bytes as 16 lowercase hex digits
//! (`crossdb-fuzz/corpus/<target>/`). The bytes are inputs to an existing format, not a format of their own, so the
//! folder is not registered in `formats.txt` (design decision 10, 2026-12-08). Files are written to a temporary name
//! and renamed, so a reader (another fuzz process syncing the folder) never sees a partial file.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use crossdb_prims::xxhash::xxh3_64;

use crate::schedule::SeedStats;

/// The name of an input's file: its XXH3-64 (seed 0) as 16 hex digits.
pub fn input_hash(data: &[u8]) -> u64 {
    xxh3_64(data, 0)
}

pub fn file_name(hash: u64) -> String {
    format!("{hash:016x}")
}

/// Writes `data` into `dir` under its hash, if no such file exists. Returns the hash.
pub fn save(dir: &Path, data: &[u8]) -> io::Result<u64> {
    let hash = input_hash(data);
    let path = dir.join(file_name(hash));
    if path.exists() {
        return Ok(hash);
    }
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".tmp-{}-{}", std::process::id(), file_name(hash)));
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, &path)?;
    Ok(hash)
}

/// The input files in `dir` (hidden temporary files excluded), sorted by name. A missing folder is empty.
pub fn list(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let hidden = name.to_string_lossy().starts_with('.');
        if !hidden && entry.file_type()?.is_file() {
            out.push(entry.path());
        }
    }
    out.sort();
    Ok(out)
}

/// The inputs in memory, with their schedule state.
#[derive(Default)]
pub struct Corpus {
    pub data: Vec<Vec<u8>>,
    pub stats: Vec<SeedStats>,
    known: HashSet<u64>,
}

impl Corpus {
    pub fn new() -> Corpus {
        Corpus::default()
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Whether an input with these bytes is already in the corpus (or was seen and skipped).
    pub fn knows(&self, hash: u64) -> bool {
        self.known.contains(&hash)
    }

    /// Records a hash as seen without adding the input.
    pub fn mark_known(&mut self, hash: u64) {
        self.known.insert(hash);
    }

    /// Adds an input; returns false if it is already present.
    pub fn add(&mut self, data: Vec<u8>, stats: SeedStats) -> bool {
        if !self.known.insert(input_hash(&data)) {
            return false;
        }
        self.data.push(data);
        self.stats.push(stats);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("crossdb-fuzz-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri: it uses the file system")]
    fn saved_inputs_are_named_by_hash_and_listed() {
        let dir = scratch("corpus");
        let h = save(&dir, b"abc").unwrap();
        assert_eq!(h, xxh3_64(b"abc", 0));
        assert_eq!(save(&dir, b"abc").unwrap(), h);
        save(&dir, b"").unwrap();
        std::fs::write(dir.join(".tmp-partial"), b"x").unwrap();
        let files = list(&dir).unwrap();
        assert_eq!(files.len(), 2);
        assert!(files.iter().any(|p| p.ends_with(file_name(h))));
        assert_eq!(std::fs::read(dir.join(file_name(h))).unwrap(), b"abc");
        assert!(list(&dir.join("missing")).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
