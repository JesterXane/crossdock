//! The durability self-test, run on every open of a data directory.
//!
//! It proves, on the directory's real storage, the things the storage engine relies on:
//!
//! 1. the file system is local and persistent: not NFS or SMB (or any Windows network signal), not tmpfs, ramfs or a
//!    RAM disk, not FUSE;
//! 2. direct I/O works, and the alignment it needs is known: asked of the OS, then verified by a real transfer, or,
//!    when the OS gives nothing, found by trying 512, 1024, 2048 and 4096 bytes;
//! 3. preallocation works (`fallocate` / `FileAllocationInfo`);
//! 4. 16 aligned pages of random bytes, written with direct I/O and flushed (file, then directory), read back
//!    identical;
//! 5. the probe file can be deleted and the deletion flushed.
//!
//! Every failed check becomes a [`StorageProblem`]; the test never stops at the first one, so the report lists them
//! all. The probe file has a unique random name, so concurrent tests in one directory cannot collide.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crossdb_sys::events::{AlignmentSource, StorageProblem};
use crossdb_sys::fs::FsInfo;
use crossdb_sys::{
    AlignedBuf, Create, DirectFile, FileIo, OpenOptions, WindowsIo, random_bytes, sync_dir,
};

/// Pages written and read back by the probe.
pub const PROBE_PAGES: u32 = 16;

/// The smallest probe page: one common memory page.
pub const MIN_PROBE_PAGE: u32 = 4096;

/// Alignments tried, smallest first, when the OS reports none.
pub const TRIAL_ALIGNMENTS: [u32; 4] = [512, 1024, 2048, 4096];

/// The direct-I/O alignment the engine will use for a data directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Alignment {
    /// Buffer addresses are multiples of this.
    pub memory: u32,
    /// File offsets and lengths are multiples of this.
    pub offset: u32,
    pub logical_sector: Option<u32>,
    pub physical_sector: Option<u32>,
    pub source: AlignmentSource,
    /// Whether a read at half the offset alignment was rejected, which shows the OS really enforces it. `None` when
    /// not tried (an alignment of 1, or no direct I/O).
    pub half_rejected: Option<bool>,
}

impl Alignment {
    /// The larger of the two: a buffer and a transfer size that satisfies both.
    pub fn block(&self) -> u32 {
        self.memory.max(self.offset)
    }
}

/// What the self-test found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfTestReport {
    pub dir: PathBuf,
    /// `None` if not even a probe file could be created.
    pub fs: Option<FsInfo>,
    /// `None` if direct I/O did not work.
    pub alignment: Option<Alignment>,
    /// The page size of the probe: the alignment block, at least [`MIN_PROBE_PAGE`].
    pub page_size: u32,
    pub pages: u32,
    pub problems: Vec<StorageProblem>,
    pub micros: u64,
}

impl SelfTestReport {
    pub fn passed(&self) -> bool {
        self.problems.is_empty()
    }
}

fn io_problem(step: &'static str, error: &io::Error) -> StorageProblem {
    StorageProblem::Io {
        step,
        error: error.to_string(),
    }
}

fn fs_problems(fs: &FsInfo) -> Vec<StorageProblem> {
    let mut problems = Vec::new();
    if fs.is_remote() {
        let signals: Vec<String> = fs.remote_signals.iter().map(|s| s.to_string()).collect();
        problems.push(StorageProblem::NetworkFileSystem {
            detail: signals.join(", "),
        });
    }
    if fs.volatile {
        problems.push(StorageProblem::VolatileFileSystem {
            name: fs.name.clone(),
        });
    }
    if fs.kind.is_fuse() {
        problems.push(StorageProblem::FuseFileSystem);
    }
    problems
}

/// A probe-file name no other run uses: process id plus 64 random bits.
fn probe_name() -> io::Result<String> {
    let mut nonce = [0u8; 8];
    random_bytes(&mut nonce)?;
    Ok(format!(
        ".crossdb-selftest-{}-{:016x}",
        std::process::id(),
        u64::from_le_bytes(nonce)
    ))
}

/// Whether a direct write of `align` bytes at offset `align`, from a buffer aligned to `align`, succeeds.
fn transfer_works(file: &DirectFile, align: u32) -> bool {
    let Ok(buf) = AlignedBuf::zeroed(align as usize, align as usize) else {
        return false;
    };
    file.write_all_at(&buf, u64::from(align)).is_ok()
}

/// Whether a read at `offset / 2` is rejected.
fn half_rejected(file: &DirectFile, alignment: &Alignment) -> Option<bool> {
    if alignment.offset < 2 {
        return None;
    }
    let block = alignment.block() as usize;
    let mut buf = AlignedBuf::zeroed(block, block).ok()?;
    Some(
        file.read_at(&mut buf, u64::from(alignment.offset / 2))
            .is_err(),
    )
}

fn determine_alignment(file: &DirectFile) -> Option<Alignment> {
    let hint = file.alignment_hint().ok();
    let reported = hint.and_then(|h| match (h.memory, h.offset) {
        (Some(memory), Some(offset)) if memory > 0 && offset > 0 => Some((h, memory, offset)),
        _ => None,
    });
    let mut alignment = match reported {
        Some((hint, memory, offset)) => Alignment {
            memory,
            offset,
            logical_sector: hint.logical_sector,
            physical_sector: hint.physical_sector,
            source: hint.source,
            half_rejected: None,
        },
        None => {
            let found = TRIAL_ALIGNMENTS
                .iter()
                .copied()
                .find(|&a| transfer_works(file, a))?;
            Alignment {
                memory: found,
                offset: found,
                logical_sector: hint.and_then(|h| h.logical_sector),
                physical_sector: hint.and_then(|h| h.physical_sector),
                source: AlignmentSource::Trial,
                half_rejected: None,
            }
        }
    };
    if reported.is_some() && !transfer_works(file, alignment.block()) {
        return None;
    }
    alignment.half_rejected = half_rejected(file, &alignment);
    Some(alignment)
}

/// Runs the self-test in `dir`, which must exist. On Windows, `windows_io` chooses the handle mode the probe uses,
/// the same the engine will use.
pub fn run(dir: &Path, windows_io: WindowsIo) -> SelfTestReport {
    let started = Instant::now();
    let mut report = SelfTestReport {
        dir: dir.to_path_buf(),
        fs: None,
        alignment: None,
        page_size: MIN_PROBE_PAGE,
        pages: PROBE_PAGES,
        problems: Vec::new(),
        micros: 0,
    };
    probe(dir, windows_io, &mut report);
    report.micros = started.elapsed().as_micros() as u64;
    report
}

fn probe(dir: &Path, windows_io: WindowsIo, report: &mut SelfTestReport) {
    let path = match probe_name() {
        Ok(name) => dir.join(name),
        Err(error) => {
            report.problems.push(io_problem("random name", &error));
            return;
        }
    };

    // 1. Create the probe buffered, to learn the file system even if direct I/O is refused later.
    let buffered = OpenOptions::read_write()
        .create(Create::New)
        .windows_io(windows_io);
    match DirectFile::open(&path, &buffered).and_then(|f| f.fs_info()) {
        Ok(fs) => {
            report.problems.extend(fs_problems(&fs));
            report.fs = Some(fs);
        }
        Err(error) => {
            report.problems.push(io_problem("create", &error));
            let _ = std::fs::remove_file(&path);
            return;
        }
    }

    // 2. to 4. Direct I/O, alignment, preallocation, write, flush, re-read.
    let direct = OpenOptions::read_write()
        .create(Create::Existing)
        .direct(true)
        .windows_io(windows_io);
    match DirectFile::open(&path, &direct) {
        Ok(file) => exercise(&file, dir, report),
        Err(error) => report.problems.push(StorageProblem::NoDirectIo {
            error: error.to_string(),
        }),
    }

    // 5. Delete the probe and make the deletion durable.
    if let Err(error) = std::fs::remove_file(&path) {
        report.problems.push(io_problem("delete", &error));
    } else if let Err(error) = sync_dir(dir) {
        report
            .problems
            .push(io_problem("directory flush after delete", &error));
    }
}

fn exercise(file: &DirectFile, dir: &Path, report: &mut SelfTestReport) {
    let Some(alignment) = determine_alignment(file) else {
        report.problems.push(StorageProblem::NoAlignment);
        return;
    };
    report.alignment = Some(alignment);
    let page = alignment.block().max(MIN_PROBE_PAGE);
    report.page_size = page;
    let total = u64::from(page) * u64::from(PROBE_PAGES);

    if let Err(error) = file.allocate(0, total) {
        report
            .problems
            .push(StorageProblem::PreallocationUnsupported {
                error: error.to_string(),
            });
    }

    let block = alignment.block() as usize;
    let mut written = match AlignedBuf::zeroed(total as usize, block) {
        Ok(buf) => buf,
        Err(error) => {
            report.problems.push(io_problem(
                "buffer",
                &io::Error::new(io::ErrorKind::InvalidInput, error),
            ));
            return;
        }
    };
    if let Err(error) = random_bytes(&mut written) {
        report.problems.push(io_problem("random data", &error));
        return;
    }
    for (index, chunk) in written.chunks(page as usize).enumerate() {
        // Each page is its own direct write, from an aligned address at an aligned offset.
        let at = index as u64 * u64::from(page);
        let staged = AlignedBuf::copy_of(chunk, block);
        if let Err(error) = staged
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
            .and_then(|buf| file.write_all_at(&buf, at))
        {
            report.problems.push(io_problem("write", &error));
            return;
        }
    }
    if let Err(error) = file.sync_data() {
        report.problems.push(io_problem("flush", &error));
        return;
    }
    if let Err(error) = sync_dir(dir) {
        report.problems.push(io_problem("directory flush", &error));
        return;
    }

    let mut read = match AlignedBuf::zeroed(page as usize, block) {
        Ok(buf) => buf,
        Err(_) => return,
    };
    for index in 0..PROBE_PAGES {
        let at = u64::from(index) * u64::from(page);
        if let Err(error) = file.read_exact_at(&mut read, at) {
            report.problems.push(io_problem("re-read", &error));
            return;
        }
        let start = at as usize;
        if read[..] != written[start..start + page as usize] {
            report
                .problems
                .push(StorageProblem::Mismatch { page: index });
        }
    }
}
