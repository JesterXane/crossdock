//! CrossDB testing: benchmarks. Layer: test (never ships).
//!
//! DB 3 (JAM-730) built the first part: the **4 KiB random-read benchmark** of the runtime and its **fio gate**.
//!
//! - [`randread`]: one pinned core of [`crossdb_rt::RealRuntime`] keeps 32 direct 4 KiB reads in flight at
//!   uniformly random aligned offsets of a file (registered buffers on io_uring), and counts completed reads after
//!   a ramp-up.
//! - [`fio`]: runs fio with the same job (4 KiB `randread`, `direct=1`, `iodepth=32`, `numjobs=1`, the same file
//!   and times; engine `io_uring` on Linux, `windowsaio` on Windows) and reads its terse output.
//! - [`gate`]: CrossDB must reach at least 80% of fio's IOPS on the same machine.
//!
//! DB 4 (JAM-731) added [`prims`]: the benchmarks of the primitives and the hardware limits that bound them
//! (CLAUDE.md rule 17).
//!
//! DB 10 (JAM-737) added [`format`]: the header check of every page read against the CRC32C limit.
//!
//! The full benchmark harness and regression gate are planned for DB 9.
#![forbid(unsafe_code)]

pub mod fio;
pub mod format;
pub mod gate;
pub mod harness;
pub mod prims;
pub mod randread;
pub mod session;
pub mod suites;

/// The fuzz targets, compiled from crossdb-fuzz's own source files so the `fuzz` suite measures the targets the
/// nightly fuzzes (DB 6, JAM-733; approved 2026-12-09). They cannot move into crossdb-fuzz's library, which a fuzz
/// build never instruments (DB 6 decision I).
#[path = "../../crossdb-fuzz/src/targets/mod.rs"]
pub mod targets;

use std::io::{self, Write};
use std::path::Path;

use crossdb_prims::rng::Xoshiro256StarStar;

/// Creates `path` with `size` bytes of seeded random data and flushes it, unless it already has that size.
/// Random data keeps a storage layer that compresses or deduplicates from making reads cheaper than they are.
pub fn prepare_file(path: &Path, size: u64) -> io::Result<bool> {
    if std::fs::metadata(path).is_ok_and(|m| m.len() == size) {
        return Ok(false);
    }
    let mut file = std::fs::File::create(path)?;
    let mut rng = Xoshiro256StarStar::seed_from_u64(0xC205_D8B3);
    let mut chunk = vec![0u8; 1 << 20];
    let mut left = size;
    while left > 0 {
        let n = left.min(chunk.len() as u64) as usize;
        rng.fill_bytes(&mut chunk[..n]);
        file.write_all(&chunk[..n])?;
        left -= n as u64;
    }
    file.sync_all()?;
    Ok(true)
}

/// Parses a size such as `4096`, `64k`, `256m` or `1g` (binary units).
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_lowercase();
    let (digits, shift) = match s.chars().last()? {
        'k' => (&s[..s.len() - 1], 10),
        'm' => (&s[..s.len() - 1], 20),
        'g' => (&s[..s.len() - 1], 30),
        _ => (&s[..], 0),
    };
    digits.parse::<u64>().ok()?.checked_mul(1 << shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_parse_with_binary_units() {
        assert_eq!(parse_size("4096"), Some(4096));
        assert_eq!(parse_size("4k"), Some(4096));
        assert_eq!(parse_size("1G"), Some(1 << 30));
        assert_eq!(parse_size("256m"), Some(256 << 20));
        assert_eq!(parse_size("x"), None);
        assert_eq!(parse_size(""), None);
    }

    #[test]
    fn prepared_files_have_the_size_and_are_reused() {
        let path = std::env::temp_dir().join("crossdb-bench-prepare");
        let _ = std::fs::remove_file(&path);
        assert!(prepare_file(&path, 3 << 20).unwrap());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 3 << 20);
        assert!(!prepare_file(&path, 3 << 20).unwrap(), "same size: kept");
        std::fs::remove_file(&path).unwrap();
    }
}
