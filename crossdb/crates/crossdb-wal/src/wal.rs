//! [`Wal`]: the write-ahead log of one data directory (wiki: CrossDB-Storage-Format, "Write-ahead log (DB 16)").
//!
//! - **The open batch.** Records are appended to one open batch in memory. Its start LSN is fixed once the batch
//!   before it is sealed, so a record's LSN is known when it is appended.
//! - **Group commit** (decision 15). A durable commit waits until the flushed LSN passes its record. The first waiter
//!   with no flush in progress becomes the leader: it seals the open batch, writes it and flushes it, then wakes the
//!   followers. Appends go on into the next open batch while it flushes (flush pipelining). No extra thread is used.
//! - **Relaxed commits** (decisions 9 and 16) return without waiting. A background thread flushes the open batch
//!   every `relaxed_delay` (200 ms by default), unless a leader has done it first.
//! - **Segments** (decisions 7, 8 and 31) are preallocated ahead of need, recycled or deleted once no longer needed.
//! - **Retention holds** and the **archive hook** (decision 10); the `wal.hold_blocking` warning (decisions 27, 32).
//! - **Opening** (decision 19) scans from the scan start, cuts the torn tail and zeroes the rest of its segment.
//!
//! A failed flush is never retried (DB 2's policy): the storage instance handles it (poison or abort), and the log
//! refuses every later write.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossdb_diag::Telemetry;
use crossdb_diag::error::Field;
use crossdb_diag::metrics::{Descriptor, Histogram, MetricPoint, MetricValue};
use crossdb_io::{DurableFile, Storage};
use crossdb_page::LogFlush;
use crossdb_prims::format::FormatError;
use crossdb_sys::events::Event;
use crossdb_sys::{Create, FileIo, OpenOptions};

use crate::error::WalError;
use crate::format::{
    self, BATCH_HEADER_LEN, BLOCK, Checkpoint, Control, Hold, MAX_HOLDS, RECORD_HEADER_LEN, Record,
    RecordBody, SEGMENT_DATA_AT, SEGMENT_VERSION, SegmentHeader, padded, segment_name,
    segment_start,
};

/// The log's folder in the data directory.
pub const DIR: &str = "wal";
/// The control file's name in [`DIR`].
pub const CONTROL_FILE: &str = "crossdb.walctl";
/// The most segments kept ahead of the one being written (decision 31).
pub const MAX_AHEAD: usize = 2;

/// Called on the flushing thread with each segment the flushed LSN has just passed the end of (decision 10).
pub type ArchiveHook = Arc<dyn Fn(&ArchivedSegment) + Send + Sync>;

/// A complete segment, as the archive hook is told of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedSegment {
    /// The file's name in [`DIR`].
    pub file: String,
    pub start: u64,
    pub end: u64,
}

/// The WAL options set at open.
#[derive(Clone)]
pub struct WalOptions {
    /// The segment size of a new log: a power of two of at least 64 KiB (decision 7). An existing log keeps its own.
    pub segment_size: u64,
    /// How long a relaxed commit may wait for its flush (decision 16).
    pub relaxed_delay: Duration,
    /// How many segments one hold may keep before `wal.hold_blocking` (decision 27).
    pub hold_blocking_segments: u64,
    pub archive: Option<ArchiveHook>,
}

impl Default for WalOptions {
    fn default() -> WalOptions {
        WalOptions {
            segment_size: format::DEFAULT_SEGMENT_SIZE,
            relaxed_delay: Duration::from_millis(200),
            hold_blocking_segments: 16,
            archive: None,
        }
    }
}

/// How a commit is made durable (decision 9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Durability {
    /// The commit returns once its record is flushed. The default; Crossdock modules use only this.
    Durable,
    /// The commit returns at once; its record is flushed by the next leader or within `relaxed_delay`. A crash in
    /// between loses it.
    Relaxed,
}

impl Durability {
    pub fn label(self) -> &'static str {
        match self {
            Durability::Durable => "durable",
            Durability::Relaxed => "relaxed",
        }
    }
}

/// What opening found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    /// Whether the log was created by this open.
    pub created: bool,
    pub scan_start: u64,
    /// Batches accepted from the scan start.
    pub batches: u64,
    /// The end of the log: where the next batch is written.
    pub end: u64,
    /// When the bytes at the end were not a clean, empty end: why the batch there was not accepted (a torn tail).
    pub cut: Option<FormatError>,
    /// Segments whose header was rewritten because a crash interrupted their recycling.
    pub spares: Vec<String>,
    /// The latest checkpoint record's LSN from the control file, checked; 0 when there is none (DB 17).
    pub checkpoint: u64,
}

/// A record just appended: its LSN and the LSN of the batch that holds it (DB 17 decision 18). A page changed by the
/// record takes the batch LSN as its recovery LSN.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Appended {
    pub lsn: u64,
    pub batch: u64,
}

struct State {
    /// The open batch's LSN.
    open_start: u64,
    /// The open batch's records.
    open: Vec<u8>,
    open_count: u32,
    open_commits: u64,
    /// The checksum of the last sealed batch.
    last_checksum: u64,
    flushed: u64,
    flushing: bool,
    /// The batch being written, while it is: its LSN and bytes, so its records can be read.
    in_flight: Option<(u64, Arc<Vec<u8>>)>,
    failed: Option<String>,
}

impl State {
    /// Where the next record will go.
    fn next_lsn(&self) -> u64 {
        self.open_start + (BATCH_HEADER_LEN + self.open.len()) as u64
    }
}

struct Ctl {
    /// The control file as on disk.
    control: Control,
    /// The holds as in memory: moved holds are ahead of the disk until the next control-file write.
    holds: BTreeMap<String, u64>,
    /// Holds over the `hold_blocking` limit, warned of once (decision 32).
    warned: BTreeSet<String>,
    /// What the latest checkpoint keeps (DB 17 decision 6): the oldest of its begin LSN, its lowest recovery LSN and
    /// its oldest active transaction's first LSN. `None` without a checkpoint.
    keep: Option<u64>,
}

/// A segment file and its format version (1 or 2): a checkpoint record is valid only in a batch that starts in a
/// version 2 segment (DB 17 decision 17).
struct Segment {
    file: DurableFile,
    version: u16,
}

impl Segment {
    fn new(file: DurableFile) -> Segment {
        Segment {
            file,
            version: SEGMENT_VERSION,
        }
    }
}

impl std::ops::Deref for Segment {
    type Target = DurableFile;

    fn deref(&self) -> &DurableFile {
        &self.file
    }
}

#[derive(Default)]
struct Stats {
    flushes: AtomicU64,
    bytes: AtomicU64,
    durable: AtomicU64,
    relaxed: AtomicU64,
    segments: AtomicU64,
    holds: AtomicU64,
    flushed: AtomicU64,
}

impl Stats {
    fn points(&self, out: &mut Vec<MetricPoint>) {
        let d = |name, unit, description| Descriptor {
            name,
            unit,
            description,
        };
        let counter =
            |out: &mut Vec<MetricPoint>, descriptor: Descriptor, attributes, v: &AtomicU64| {
                out.push(MetricPoint {
                    descriptor,
                    attributes,
                    value: MetricValue::Counter(v.load(Ordering::Relaxed)),
                })
            };
        let gauge = |out: &mut Vec<MetricPoint>, descriptor: Descriptor, v: &AtomicU64| {
            out.push(MetricPoint {
                descriptor,
                attributes: Vec::new(),
                value: MetricValue::Gauge(v.load(Ordering::Relaxed) as i64),
            })
        };
        counter(
            out,
            d(
                "crossdb.wal.flushes",
                "{flush}",
                "Batches written and flushed.",
            ),
            Vec::new(),
            &self.flushes,
        );
        counter(
            out,
            d(
                "crossdb.wal.bytes",
                "By",
                "Log bytes written, batch padding included.",
            ),
            Vec::new(),
            &self.bytes,
        );
        let commits = d("crossdb.wal.commits", "{commit}", "Commits, by durability.");
        counter(
            out,
            commits.clone(),
            vec![Field::new("durability", "durable")],
            &self.durable,
        );
        counter(
            out,
            commits,
            vec![Field::new("durability", "relaxed")],
            &self.relaxed,
        );
        gauge(
            out,
            d(
                "crossdb.wal.segments",
                "{segment}",
                "Segment files in wal/.",
            ),
            &self.segments,
        );
        gauge(
            out,
            d("crossdb.wal.holds", "{hold}", "Retention holds."),
            &self.holds,
        );
        gauge(
            out,
            d(
                "crossdb.wal.flushed_lsn",
                "By",
                "The flushed LSN: everything before it is durable.",
            ),
            &self.flushed,
        );
    }
}

struct Inner {
    storage: Storage,
    log_id: u64,
    seg: u64,
    options: WalOptions,
    state: Mutex<State>,
    cv: Condvar,
    files: Mutex<BTreeMap<u64, Segment>>,
    ctl: Mutex<Ctl>,
    stats: Arc<Stats>,
    commit_duration: Option<Arc<Histogram>>,
    group_size: Option<Arc<Histogram>>,
    stop: Mutex<bool>,
    stop_cv: Condvar,
    opened: Opened,
}

/// The write-ahead log of one data directory. Dropping it stops the relaxed-flush thread and flushes what is left.
pub struct Wal {
    inner: Arc<Inner>,
    timer: Option<JoinHandle<()>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn path(name: &str) -> String {
    format!("{DIR}/{name}")
}

fn open_existing(storage: &Storage, name: &str) -> Result<DurableFile, WalError> {
    Ok(storage.open_file(
        &path(name),
        &OpenOptions::read_write().create(Create::Existing),
    )?)
}

/// Writes `bytes` as `name` in [`DIR`] so that a crash leaves the old file or the new one, whole: `<name>.new` is
/// written, flushed and renamed over `name`.
fn write_whole(storage: &Storage, name: &str, bytes: &[u8]) -> Result<(), WalError> {
    let temp = format!("{name}.new");
    {
        let f = storage.open_file(
            &path(&temp),
            &OpenOptions::read_write().create(Create::Truncate),
        )?;
        f.write_all_at(bytes, 0)?;
        f.set_len(bytes.len() as u64)?;
        f.sync_all()?;
    }
    storage.rename_in(DIR, &temp, name)?;
    Ok(())
}

fn new_log_id() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    // `RandomState` is seeded from the operating system's random source.
    std::collections::hash_map::RandomState::new().hash_one((nanos, std::process::id()))
}

impl Wal {
    /// Opens the log in `storage`'s `wal/` folder, creating it when it does not exist (decision 19): reads the control
    /// file, checks every segment's header against it, scans the batches from the scan start, cuts the torn tail and
    /// zeroes the rest of its segment, then makes sure the next segment exists. With `telemetry`, the metrics of
    /// decision 17 are added to its registry. Events go to the storage's event sink.
    pub fn open(
        storage: Storage,
        telemetry: Option<&Arc<Telemetry>>,
        options: WalOptions,
    ) -> Result<Wal, WalError> {
        storage.create_subdir(DIR)?;
        let dir = storage.dir().join(DIR);
        let mut segments = BTreeMap::new();
        let mut control_exists = false;
        let mut leftovers = false;
        for entry in std::fs::read_dir(&dir)? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if name.ends_with(".new") {
                // A file that a crash left before its rename: never part of the log.
                std::fs::remove_file(dir.join(&name))?;
                leftovers = true;
            } else if name == CONTROL_FILE {
                control_exists = true;
            } else if let Some(start) = segment_start(&name) {
                segments.insert(start, name);
            }
        }
        if leftovers {
            storage.sync_subdir(DIR)?;
        }
        let mut created = false;
        let control = if control_exists {
            let bytes = std::fs::read(dir.join(CONTROL_FILE))?;
            format::decode_control(&bytes).map_err(|e| WalError::format(path(CONTROL_FILE), e))?
        } else {
            if !segments.is_empty() {
                return Err(WalError::ControlMissing {
                    segments: segments.len(),
                });
            }
            let size = options.segment_size;
            if size < format::MIN_SEGMENT_SIZE || !size.is_power_of_two() {
                return Err(WalError::invalid(format!(
                    "segment size {size} is not a power of two of at least 64 KiB"
                )));
            }
            // The control file is written before any segment, so a crash can never leave segments without it.
            let control = Control {
                log_id: new_log_id(),
                segment_size: size,
                scan_start: 0,
                checkpoint: 0,
                holds: Vec::new(),
            };
            write_whole(&storage, CONTROL_FILE, &format::encode_control(&control))?;
            created = true;
            control
        };
        let seg = control.segment_size;

        // Check each segment's header against the control file. A start LSN that differs from the name is a spare
        // left by a crash during recycling; a header that fails its checks is decided after the scan.
        let mut files = BTreeMap::new();
        let mut spares = Vec::new();
        let mut bad: BTreeMap<u64, WalError> = BTreeMap::new();
        for (&start, name) in &segments {
            let file = open_existing(&storage, name)?;
            let mut header = vec![0u8; SEGMENT_DATA_AT as usize];
            let len = file.len()?;
            if len != SEGMENT_DATA_AT + seg {
                bad.insert(
                    start,
                    WalError::format(
                        path(name),
                        FormatError {
                            offset: 0,
                            field: "segment length",
                            problem: crossdb_prims::format::Problem::LengthMismatch {
                                stored: len,
                                computed: SEGMENT_DATA_AT + seg,
                            },
                        },
                    ),
                );
                files.insert(start, Segment::new(file));
                continue;
            }
            file.read_exact_at(&mut header, 0)?;
            match format::decode_segment_header(&header) {
                Ok(h) if h.log_id != control.log_id => {
                    return Err(WalError::ForeignSegment {
                        file: path(name),
                        field: "log ID",
                        expected: control.log_id,
                        found: h.log_id,
                    });
                }
                Ok(h) if h.size != seg => {
                    return Err(WalError::ForeignSegment {
                        file: path(name),
                        field: "segment size",
                        expected: seg,
                        found: h.size,
                    });
                }
                Ok(h) if h.start != start => {
                    if !start.is_multiple_of(seg) {
                        return Err(WalError::ForeignSegment {
                            file: path(name),
                            field: "start LSN",
                            expected: start - start % seg,
                            found: start,
                        });
                    }
                    rewrite_header(&file, start, seg, control.log_id)?;
                    spares.push(name.clone());
                    files.insert(start, Segment::new(file));
                    continue;
                }
                Ok(h) => {
                    files.insert(
                        start,
                        Segment {
                            file,
                            version: h.version,
                        },
                    );
                    continue;
                }
                Err(e) => {
                    bad.insert(start, WalError::format(path(name), e));
                }
            }
            files.insert(start, Segment::new(file));
        }

        let inner = Inner {
            storage,
            log_id: control.log_id,
            seg,
            options,
            state: Mutex::new(State {
                open_start: 0,
                open: Vec::new(),
                open_count: 0,
                open_commits: 0,
                last_checksum: 0,
                flushed: 0,
                flushing: false,
                in_flight: None,
                failed: None,
            }),
            cv: Condvar::new(),
            files: Mutex::new(files),
            ctl: Mutex::new(Ctl {
                holds: control
                    .holds
                    .iter()
                    .map(|h| (h.name.clone(), h.lsn))
                    .collect(),
                control,
                warned: BTreeSet::new(),
                keep: None,
            }),
            stats: Arc::new(Stats::default()),
            commit_duration: telemetry.map(|t| {
                t.metrics().histogram(
                    "crossdb.wal.commit.duration",
                    "ns",
                    "Commit time, from the call until it returns (durable: its flush included).",
                    3,
                )
            }),
            group_size: telemetry.map(|t| {
                t.metrics().histogram(
                    "crossdb.wal.group.size",
                    "{commit}",
                    "Commits made durable by one flush.",
                    2,
                )
            }),
            stop: Mutex::new(false),
            stop_cv: Condvar::new(),
            opened: Opened {
                created,
                scan_start: 0,
                batches: 0,
                end: 0,
                cut: None,
                spares,
                checkpoint: 0,
            },
        };
        let mut inner = inner;
        inner.recover(bad)?;
        if let Some(t) = telemetry {
            let stats = Arc::clone(&inner.stats);
            t.metrics().add_source(move |out| stats.points(out));
        }
        let inner = Arc::new(inner);
        let timer = {
            let inner = Arc::clone(&inner);
            std::thread::Builder::new()
                .name("crossdb-wal-relaxed".into())
                .spawn(move || inner.relaxed_flusher())?
        };
        Ok(Wal {
            inner,
            timer: Some(timer),
        })
    }

    /// The data directory the log is in; its event sink receives the log's events.
    pub fn storage(&self) -> &Storage {
        &self.inner.storage
    }

    /// What opening found.
    pub fn opened(&self) -> &Opened {
        &self.inner.opened
    }

    pub fn log_id(&self) -> u64 {
        self.inner.log_id
    }

    pub fn segment_size(&self) -> u64 {
        self.inner.seg
    }

    /// The scan start as in the control file.
    pub fn scan_start(&self) -> u64 {
        lock(&self.inner.ctl).control.scan_start
    }

    /// The LSN the next appended record will get.
    pub fn next_lsn(&self) -> u64 {
        lock(&self.inner.state).next_lsn()
    }

    /// The segment files in `wal/`, by start LSN.
    pub fn segments(&self) -> Vec<String> {
        lock(&self.inner.files)
            .keys()
            .map(|&s| segment_name(s))
            .collect()
    }

    /// Appends a record of transaction `txn` (at least 1) whose previous record is at `prev_lsn` (0 for its first) to
    /// the open batch, and returns its LSN and its batch's LSN. Nothing is flushed. A change's tuples are checked
    /// first. A checkpoint record is refused: [`Wal::write_checkpoint`] writes it.
    pub fn append(&self, txn: u64, prev_lsn: u64, body: &RecordBody) -> Result<Appended, WalError> {
        self.inner.append(txn, prev_lsn, body)
    }

    /// The begin LSN of a checkpoint starting now (DB 17 decisions 3 and 18): the LSN of the open batch, which holds
    /// the log's end. `None` while that batch is in a `wal-segment/1` segment, where a checkpoint is not allowed
    /// (decision 17): the checkpoint waits. The caller captures its tables after this call.
    pub fn checkpoint_begin(&self) -> Option<u64> {
        let open = lock(&self.inner.state).open_start;
        (self.inner.version_at(open) >= 2).then_some(open)
    }

    /// Writes checkpoint `c` (DB 17): appends its record, flushes it, then writes the control file with its LSN, and
    /// recycles the segments nothing keeps any more. Returns the record's LSN. `c.begin_lsn` must come from
    /// [`Wal::checkpoint_begin`]; the record must land in a batch that starts in a `wal-segment/2` segment.
    pub fn write_checkpoint(&self, c: &Checkpoint) -> Result<u64, WalError> {
        self.inner.write_checkpoint(c)
    }

    /// The latest checkpoint record's LSN, as in the control file; 0 when there is none.
    pub fn checkpoint_lsn(&self) -> u64 {
        lock(&self.inner.ctl).control.checkpoint
    }

    /// The latest checkpoint, read from the log; `None` when there is none.
    pub fn latest_checkpoint(&self) -> Result<Option<(u64, Checkpoint)>, WalError> {
        let lsn = self.checkpoint_lsn();
        if lsn == 0 {
            return Ok(None);
        }
        match self.inner.read_at(lsn)?.body {
            RecordBody::Checkpoint(c) => Ok(Some((lsn, c))),
            _ => Err(WalError::CheckpointMissing {
                lsn,
                reason: "the record there is not a checkpoint".into(),
            }),
        }
    }

    /// Appends transaction `txn`'s commit record and, for [`Durability::Durable`], waits until it is flushed (group
    /// commit). Returns the commit record's LSN.
    pub fn commit(&self, txn: u64, prev_lsn: u64, durability: Durability) -> Result<u64, WalError> {
        let started = Instant::now();
        let lsn = self.inner.append(txn, prev_lsn, &RecordBody::Commit)?.lsn;
        match durability {
            Durability::Durable => {
                self.inner.flush_past(lsn)?;
                self.inner.stats.durable.fetch_add(1, Ordering::Relaxed);
            }
            Durability::Relaxed => {
                self.inner.stats.relaxed.fetch_add(1, Ordering::Relaxed);
            }
        }
        if let Some(h) = &self.inner.commit_duration {
            h.record(0, started.elapsed().as_nanos() as u64);
        }
        Ok(lsn)
    }

    /// Appends transaction `txn`'s abort record: its rollback is complete. It is not flushed: a crash before it is
    /// only undoes the transaction again.
    pub fn abort(&self, txn: u64, prev_lsn: u64) -> Result<u64, WalError> {
        Ok(self.inner.append(txn, prev_lsn, &RecordBody::Abort)?.lsn)
    }

    /// The position just past the last durable batch.
    pub fn flushed_lsn(&self) -> u64 {
        lock(&self.inner.state).flushed
    }

    /// Waits until the record at `lsn` is flushed, leading the flush when no other is in progress.
    pub fn flush_past(&self, lsn: u64) -> Result<(), WalError> {
        self.inner.flush_past(lsn)
    }

    /// Sets (or replaces) the retention hold `name`: the log is kept from `lsn` onward. The control file is rewritten
    /// before it returns. `lsn` must still be in the log and not past its end.
    pub fn set_hold(&self, name: &str, lsn: u64) -> Result<(), WalError> {
        self.inner.set_hold(name, lsn)
    }

    /// Moves hold `name` forward to `lsn`. It is kept in memory and written with the next control-file change: a
    /// hold on disk older than in memory only keeps more log.
    pub fn move_hold(&self, name: &str, lsn: u64) -> Result<(), WalError> {
        self.inner.move_hold(name, lsn)
    }

    /// Releases hold `name`; the control file is rewritten before it returns, and segments no one needs any more are
    /// recycled or deleted.
    pub fn release_hold(&self, name: &str) -> Result<(), WalError> {
        self.inner.release_hold(name)
    }

    /// The holds, sorted by name, as in memory.
    pub fn holds(&self) -> Vec<Hold> {
        lock(&self.inner.ctl)
            .holds
            .iter()
            .map(|(name, &lsn)| Hold {
                name: name.clone(),
                lsn,
            })
            .collect()
    }

    /// Reads the flushed log from the batch at `from` (the scan start, a hold's batch, or any batch's LSN), checking
    /// each batch as opening does.
    pub fn reader(&self, from: u64) -> Result<LogReader<'_>, WalError> {
        let inner = &self.inner;
        if !from.is_multiple_of(BLOCK) {
            return Err(WalError::invalid(format!(
                "LSN {from:#x} is not a batch's: batches start on multiples of 4096"
            )));
        }
        inner.check_kept(from)?;
        Ok(LogReader {
            inner,
            next: from,
            prev: None,
            pending: VecDeque::new(),
            batch: from,
            done: false,
        })
    }

    /// Reads the record at `lsn` directly (undo follows a transaction's previous-LSN chain this way). The record may
    /// still be in the open batch or in the batch being flushed.
    pub fn read_at(&self, lsn: u64) -> Result<Record, WalError> {
        self.inner.read_at(lsn)
    }
}

impl LogFlush for Wal {
    fn flushed_lsn(&self) -> u64 {
        Wal::flushed_lsn(self)
    }

    fn flush_past(&self, lsn: u64) -> Result<(), crossdb_diag::Error> {
        Wal::flush_past(self, lsn).map_err(crossdb_diag::Error::from)
    }
}

impl Drop for Wal {
    fn drop(&mut self) {
        *lock(&self.inner.stop) = true;
        self.inner.stop_cv.notify_all();
        if let Some(t) = self.timer.take() {
            let _ = t.join();
        }
        // What relaxed commits left in the open batch is flushed on a clean close.
        self.inner.flush_open();
    }
}

fn rewrite_header(file: &DurableFile, start: u64, size: u64, log_id: u64) -> Result<(), WalError> {
    let header = format::encode_segment_header(&SegmentHeader {
        start,
        size,
        log_id,
        version: SEGMENT_VERSION,
    });
    file.write_all_at(&header, 0)?;
    file.sync_data()?;
    Ok(())
}

impl Inner {
    fn seg_of(&self, lsn: u64) -> u64 {
        lsn - lsn % self.seg
    }

    fn emit(&self, event: Event) {
        self.storage.events().emit(&event);
    }

    /// The format version of the segment holding `lsn`; a segment not yet created will be the newest version.
    fn version_at(&self, lsn: u64) -> u16 {
        lock(&self.files)
            .get(&self.seg_of(lsn))
            .map_or(SEGMENT_VERSION, |s| s.version)
    }

    /// The scan at open (decision 19), then the next segment and a recycling pass.
    fn recover(&mut self, mut bad: BTreeMap<u64, WalError>) -> Result<(), WalError> {
        let scan_start = lock(&self.ctl).control.scan_start;
        if !scan_start.is_multiple_of(BLOCK) {
            return Err(WalError::format(
                path(CONTROL_FILE),
                FormatError {
                    offset: 48,
                    field: "scan start",
                    problem: crossdb_prims::format::Problem::NotAllowed { value: scan_start },
                },
            ));
        }
        let first = self.seg_of(scan_start);
        if !lock(&self.files).contains_key(&first) {
            if scan_start == 0 && lock(&self.files).is_empty() {
                // A crash after the control file of a new log, before its first segment: nothing was ever written.
                self.create_segment(&mut lock(&self.files), 0)?;
            } else {
                return Err(WalError::SegmentMissing {
                    file: path(&segment_name(first)),
                    lsn: scan_start,
                });
            }
        }
        if let Some(e) = bad.remove(&first) {
            return Err(e);
        }
        let mut pos = scan_start;
        let mut prev = None;
        let mut batches = 0;
        let mut cut = None;
        loop {
            match self.read_batch(pos, prev, &bad) {
                Ok(Some((h, _))) => {
                    prev = Some(h.checksum);
                    pos += padded(h.len);
                    batches += 1;
                }
                Ok(None) => break,
                Err(e) => {
                    if pos == scan_start && scan_start != 0 {
                        // The scan start names a flushed batch: if it fails, the log is damaged, not torn.
                        return Err(e);
                    }
                    if let WalError::Format { error, .. } = e {
                        cut = Some(error);
                        break;
                    }
                    return Err(e);
                }
            }
        }
        let end = pos;
        // A segment with a bad header that the log needs is an error; one past the end is a spare.
        for (start, e) in bad {
            if start <= self.seg_of(end) {
                return Err(e);
            }
            let mut files = lock(&self.files);
            if let Some(f) = files.get_mut(&start) {
                f.set_len(SEGMENT_DATA_AT + self.seg)?;
                rewrite_header(f, start, self.seg, self.log_id)?;
                f.version = SEGMENT_VERSION;
                self.opened.spares.push(segment_name(start));
            }
        }
        self.zero_tail(end)?;
        {
            let mut st = lock(&self.state);
            st.open_start = end;
            st.flushed = end;
            st.last_checksum = prev.unwrap_or(0);
        }
        self.stats.flushed.store(end, Ordering::Relaxed);
        self.opened.scan_start = scan_start;
        self.opened.batches = batches;
        self.opened.end = end;
        self.opened.cut = cut;
        let checkpoint = lock(&self.ctl).control.checkpoint;
        if checkpoint != 0 {
            let missing = |reason: String| WalError::CheckpointMissing {
                lsn: checkpoint,
                reason,
            };
            let c = match self.read_at(checkpoint) {
                Ok(Record {
                    body: RecordBody::Checkpoint(c),
                    ..
                }) => c,
                Ok(r) => {
                    return Err(missing(format!(
                        "the record there is a {} record",
                        r.body.kind_name()
                    )));
                }
                Err(e) => return Err(missing(e.to_string())),
            };
            lock(&self.ctl).keep = Some(Self::keeps(&c));
            self.opened.checkpoint = checkpoint;
        }
        {
            let mut ctl = lock(&self.ctl);
            self.recycle(&mut ctl, end)?;
            self.check_blocking(&mut ctl);
            self.stats
                .holds
                .store(ctl.holds.len() as u64, Ordering::Relaxed);
        }
        self.preallocate(end)?;
        Ok(())
    }

    /// Reads the bytes `lsn..lsn + buf.len()` of the stream from the segment files.
    fn read_stream(&self, lsn: u64, buf: &mut [u8]) -> Result<(), WalError> {
        let files = lock(&self.files);
        let mut pos = lsn;
        let mut done = 0;
        while done < buf.len() {
            let start = self.seg_of(pos);
            let in_seg = pos - start;
            let n = ((self.seg - in_seg) as usize).min(buf.len() - done);
            let Some(f) = files.get(&start) else {
                return Err(WalError::SegmentMissing {
                    file: path(&segment_name(start)),
                    lsn: pos,
                });
            };
            f.read_exact_at(&mut buf[done..done + n], SEGMENT_DATA_AT + in_seg)?;
            done += n;
            pos += n as u64;
        }
        Ok(())
    }

    /// The bytes the segment files hold from `lsn` up to the first missing (or, at open, bad) segment.
    fn room(&self, lsn: u64, bad: &BTreeMap<u64, WalError>) -> u64 {
        let files = lock(&self.files);
        let mut start = self.seg_of(lsn);
        while files.contains_key(&start) && !bad.contains_key(&start) {
            start += self.seg;
        }
        start.saturating_sub(lsn)
    }

    /// Reads and checks the batch at `lsn`. `Ok(None)` is a clean end: no room for a header, or a header of zeros.
    fn read_batch(
        &self,
        lsn: u64,
        prev: Option<u64>,
        bad: &BTreeMap<u64, WalError>,
    ) -> Result<Option<(format::BatchHeader, Vec<Record>)>, WalError> {
        let room = self.room(lsn, bad);
        if room < BATCH_HEADER_LEN as u64 {
            return Ok(None);
        }
        let mut header = [0u8; BATCH_HEADER_LEN];
        self.read_stream(lsn, &mut header)?;
        if header.iter().all(|&b| b == 0) {
            return Ok(None);
        }
        let file = path(&segment_name(self.seg_of(lsn)));
        let h = format::decode_batch_header(&header, lsn, room)
            .map_err(|e| WalError::format(&file, e))?;
        let total = padded(h.len);
        if total > room {
            return Err(WalError::format(
                &file,
                FormatError {
                    offset: lsn + 16,
                    field: "batch length",
                    problem: crossdb_prims::format::Problem::Truncated {
                        needed: total,
                        available: room,
                    },
                },
            ));
        }
        let mut bytes = vec![0u8; total as usize];
        self.read_stream(lsn, &mut bytes)?;
        let version = self.version_at(lsn);
        let (h, records) = format::check_batch(&bytes, lsn, prev, version)
            .map_err(|e| WalError::format(&file, e))?;
        Ok(Some((h, records)))
    }

    /// Zeroes the rest of the end's segment (decision 19), where a torn batch may have left bytes, and flushes it.
    /// Blocks already zero are not rewritten.
    fn zero_tail(&self, end: u64) -> Result<(), WalError> {
        let files = lock(&self.files);
        let start = self.seg_of(end);
        let Some(f) = files.get(&start) else {
            return Ok(());
        };
        const CHUNK: u64 = 1 << 20;
        let mut pos = end - start;
        let mut buf = vec![0u8; CHUNK as usize];
        let mut wrote = false;
        while pos < self.seg {
            let n = CHUNK.min(self.seg - pos) as usize;
            f.read_exact_at(&mut buf[..n], SEGMENT_DATA_AT + pos)?;
            if buf[..n].iter().any(|&b| b != 0) {
                buf[..n].fill(0);
                f.write_all_at(&buf[..n], SEGMENT_DATA_AT + pos)?;
                wrote = true;
            }
            pos += n as u64;
        }
        if wrote {
            f.sync_data()?;
        }
        Ok(())
    }

    /// Creates segment `start` at its full length (`.new`, allocate, flush, rename; decision 8).
    fn create_segment(
        &self,
        files: &mut BTreeMap<u64, Segment>,
        start: u64,
    ) -> Result<(), WalError> {
        let name = segment_name(start);
        let temp = format!("{name}.new");
        {
            let f = self.storage.open_file(
                &path(&temp),
                &OpenOptions::read_write().create(Create::Truncate),
            )?;
            let header = format::encode_segment_header(&SegmentHeader {
                start,
                size: self.seg,
                log_id: self.log_id,
                version: SEGMENT_VERSION,
            });
            f.allocate(0, SEGMENT_DATA_AT + self.seg)?;
            f.set_len(SEGMENT_DATA_AT + self.seg)?;
            f.write_all_at(&header, 0)?;
            f.sync_all()?;
        }
        self.storage.rename_in(DIR, &temp, &name)?;
        files.insert(start, Segment::new(open_existing(&self.storage, &name)?));
        self.stats
            .segments
            .store(files.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    /// Makes sure the segment holding `end` and the one after it exist, so a commit never waits for a file.
    fn preallocate(&self, end: u64) -> Result<(), WalError> {
        let mut files = lock(&self.files);
        let cur = self.seg_of(end);
        for start in [cur, cur + self.seg] {
            if !files.contains_key(&start) {
                self.create_segment(&mut files, start)?;
            }
        }
        self.stats
            .segments
            .store(files.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    /// The oldest LSN the log must keep: the scan start, the oldest hold on disk, or what the latest checkpoint keeps
    /// (DB 17 decision 6).
    fn floor(ctl: &Ctl) -> u64 {
        ctl.control
            .holds
            .iter()
            .map(|h| h.lsn)
            .chain([ctl.control.scan_start])
            .chain(ctl.keep)
            .min()
            .unwrap_or(0)
    }

    /// What checkpoint `c` keeps: the oldest of its begin LSN, its lowest recovery LSN and its oldest active
    /// transaction's first LSN.
    fn keeps(c: &Checkpoint) -> u64 {
        c.pages
            .iter()
            .map(|p| p.rec_lsn)
            .chain(c.txns.iter().map(|t| t.first_lsn))
            .chain([c.begin_lsn])
            .min()
            .unwrap_or(c.begin_lsn)
    }

    /// Recycles or deletes every segment wholly before the floor (decision 31): renamed to the next future segment
    /// while fewer than [`MAX_AHEAD`] segments are ahead of the one holding `end`, deleted after that.
    fn recycle(&self, ctl: &mut Ctl, end: u64) -> Result<(), WalError> {
        let floor = Self::floor(ctl);
        let cur = self.seg_of(end);
        let mut files = lock(&self.files);
        let old: Vec<u64> = files
            .keys()
            .copied()
            .filter(|&s| s + self.seg <= floor && s < cur)
            .collect();
        let mut deleted = false;
        for start in old {
            let ahead = files.keys().filter(|&&s| s > cur).count();
            let name = segment_name(start);
            let file = files.remove(&start).expect("a listed segment");
            if ahead < MAX_AHEAD {
                let last = *files.keys().next_back().unwrap_or(&cur);
                let new = last.max(cur) + self.seg;
                let to = segment_name(new);
                drop(file);
                self.storage.rename_in(DIR, &name, &to)?;
                let f = open_existing(&self.storage, &to)?;
                rewrite_header(&f, new, self.seg, self.log_id)?;
                files.insert(new, Segment::new(f));
                self.emit(Event::WalSegmentRecycled { from: name, to });
            } else {
                drop(file);
                std::fs::remove_file(self.storage.dir().join(DIR).join(&name))?;
                deleted = true;
            }
        }
        if deleted {
            self.storage.sync_subdir(DIR)?;
        }
        self.stats
            .segments
            .store(files.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    /// Emits `wal.hold_blocking` for each hold that newly keeps more than the limit, and re-arms holds back under it
    /// (decision 32).
    fn check_blocking(&self, ctl: &mut Ctl) {
        let limit = self.options.hold_blocking_segments;
        let scan = ctl.control.scan_start;
        let mut events = Vec::new();
        for (name, &lsn) in &ctl.holds {
            let others = ctl
                .holds
                .iter()
                .filter(|(n, _)| *n != name)
                .map(|(_, &l)| l)
                .chain([scan])
                .min()
                .unwrap_or(scan);
            let (mine, theirs) = (self.seg_of(lsn), self.seg_of(others));
            let kept = if mine < theirs {
                (theirs - mine) / self.seg
            } else {
                0
            };
            if kept > limit {
                if !ctl.warned.contains(name) {
                    events.push((name.clone(), lsn, kept));
                }
            } else {
                ctl.warned.remove(name);
            }
        }
        for (name, lsn, segments) in events {
            ctl.warned.insert(name.clone());
            self.emit(Event::WalHoldBlocking {
                name,
                lsn,
                segments,
                limit,
            });
        }
    }

    /// Writes the control file with the scan start `scan_start`, the latest checkpoint and the in-memory holds.
    fn write_control(&self, ctl: &mut Ctl, scan_start: u64) -> Result<(), WalError> {
        let checkpoint = ctl.control.checkpoint;
        self.write_control_with(ctl, scan_start, checkpoint)
    }

    /// Writes the control file (`wal-control/2`) with the scan start, checkpoint LSN `checkpoint` and the holds.
    fn write_control_with(
        &self,
        ctl: &mut Ctl,
        scan_start: u64,
        checkpoint: u64,
    ) -> Result<(), WalError> {
        let control = Control {
            log_id: self.log_id,
            segment_size: self.seg,
            scan_start,
            checkpoint,
            holds: ctl
                .holds
                .iter()
                .map(|(name, &lsn)| Hold {
                    name: name.clone(),
                    lsn,
                })
                .collect(),
        };
        write_whole(
            &self.storage,
            CONTROL_FILE,
            &format::encode_control(&control),
        )?;
        ctl.control = control;
        self.stats
            .holds
            .store(ctl.holds.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    fn append(&self, txn: u64, prev_lsn: u64, body: &RecordBody) -> Result<Appended, WalError> {
        if matches!(body, RecordBody::Checkpoint(_)) {
            return Err(WalError::invalid(
                "a checkpoint record is written by write_checkpoint, not appended",
            ));
        }
        if txn == 0 {
            return Err(WalError::invalid(
                "transaction ID 0: transaction IDs start at 1",
            ));
        }
        if let Some(c) = body.change() {
            format::check_change(c)
                .map_err(|e| WalError::invalid(format!("the change is not valid: {e}")))?;
        }
        let mut st = lock(&self.state);
        if let Some(reason) = &st.failed {
            return Err(WalError::Failed {
                reason: reason.clone(),
            });
        }
        if let Some(c) = body.change() {
            let version = self.version_at(st.open_start);
            if version < c.op.min_segment_version() {
                // DB 18 decision 66: a change to a page type after `ROW` needs a batch in a `wal-segment/3` segment.
                return Err(WalError::invalid(format!(
                    "the open batch at {:#x} is in a wal-segment/{version} segment, which cannot hold a change to a \
                     page of type {}",
                    st.open_start,
                    c.op.page_type()
                )));
            }
        }
        if prev_lsn >= st.next_lsn() {
            return Err(WalError::invalid(format!(
                "previous LSN {prev_lsn:#x} is not a record before this one"
            )));
        }
        let lsn = st.next_lsn();
        format::encode_record(&mut st.open, txn, prev_lsn, body);
        st.open_count += 1;
        if matches!(body, RecordBody::Commit) {
            st.open_commits += 1;
        }
        Ok(Appended {
            lsn,
            batch: st.open_start,
        })
    }

    fn write_checkpoint(&self, c: &Checkpoint) -> Result<u64, WalError> {
        if !c.begin_lsn.is_multiple_of(BLOCK) {
            return Err(WalError::invalid(format!(
                "begin LSN {:#x} is not a batch's",
                c.begin_lsn
            )));
        }
        if let Some(p) = c.pages.iter().find(|p| !p.rec_lsn.is_multiple_of(BLOCK)) {
            return Err(WalError::invalid(format!(
                "recovery LSN {:#x} of page {:?} is not a batch's",
                p.rec_lsn, p.page
            )));
        }
        if let Some(t) = c
            .txns
            .iter()
            .find(|t| t.txn == 0 || t.first_lsn > t.last_lsn || t.undo_next > t.last_lsn)
        {
            return Err(WalError::invalid(format!(
                "transaction entry {t:?} is not valid"
            )));
        }
        let lsn = {
            let mut st = lock(&self.state);
            if let Some(reason) = &st.failed {
                return Err(WalError::Failed {
                    reason: reason.clone(),
                });
            }
            if self.version_at(st.open_start) < 2 {
                return Err(WalError::invalid(format!(
                    "the open batch at {:#x} is in a wal-segment/1 segment, where a checkpoint is not allowed",
                    st.open_start
                )));
            }
            let lsn = st.next_lsn();
            if c.begin_lsn >= lsn {
                return Err(WalError::invalid(format!(
                    "begin LSN {:#x} is not before the checkpoint record ({lsn:#x})",
                    c.begin_lsn
                )));
            }
            format::encode_record(&mut st.open, 0, 0, &RecordBody::Checkpoint(c.clone()));
            st.open_count += 1;
            lsn
        };
        self.flush_past(lsn)?;
        // The control file names the checkpoint only once its record is durable.
        let mut ctl = lock(&self.ctl);
        let scan = ctl.control.scan_start;
        self.write_control_with(&mut ctl, scan, lsn)?;
        ctl.keep = Some(Self::keeps(c));
        let end = lock(&self.state).open_start;
        self.recycle(&mut ctl, end)?;
        self.check_blocking(&mut ctl);
        Ok(lsn)
    }

    fn flush_past(&self, lsn: u64) -> Result<(), WalError> {
        let mut st = lock(&self.state);
        loop {
            if let Some(reason) = &st.failed {
                return Err(WalError::Failed {
                    reason: reason.clone(),
                });
            }
            if st.flushed > lsn {
                return Ok(());
            }
            if lsn >= st.open_start && (st.open.is_empty() || lsn >= st.next_lsn()) {
                return Err(WalError::invalid(format!(
                    "LSN {lsn:#x} is past the last record appended"
                )));
            }
            if st.flushing {
                st = self.cv.wait(st).unwrap_or_else(|p| p.into_inner());
                continue;
            }
            // Lead: seal the open batch and flush it, while appends go on into the next one.
            let start = st.open_start;
            let mut batch = Vec::with_capacity(BATCH_HEADER_LEN + st.open.len());
            batch.resize(BATCH_HEADER_LEN, 0);
            batch.extend_from_slice(&st.open);
            let checksum = format::seal_batch(&mut batch, start, st.last_checksum, st.open_count);
            let len = batch.len() as u64;
            batch.resize(padded(len) as usize, 0);
            let batch = Arc::new(batch);
            let commits = st.open_commits;
            let end = start + batch.len() as u64;
            st.open.clear();
            st.open_count = 0;
            st.open_commits = 0;
            st.open_start = end;
            st.last_checksum = checksum;
            st.flushing = true;
            st.in_flight = Some((start, Arc::clone(&batch)));
            drop(st);
            let written = self.write_batch(start, &batch);
            st = lock(&self.state);
            st.in_flight = None;
            if let Err(e) = written {
                st.failed = Some(e.to_string());
                st.flushing = false;
                self.cv.notify_all();
                return Err(e);
            }
            st.flushed = end;
            self.cv.notify_all();
            drop(st);
            self.stats.flushed.store(end, Ordering::Relaxed);
            self.stats.flushes.fetch_add(1, Ordering::Relaxed);
            self.stats.bytes.fetch_add(end - start, Ordering::Relaxed);
            if commits > 0
                && let Some(h) = &self.group_size
            {
                h.record(0, commits);
            }
            let after = self.after_flush(start, end);
            st = lock(&self.state);
            st.flushing = false;
            self.cv.notify_all();
            if let Err(e) = after {
                st.failed = Some(e.to_string());
                return Err(e);
            }
        }
    }

    /// Writes a sealed, padded batch at `start` into its segments (creating any that is missing) and flushes them.
    fn write_batch(&self, start: u64, batch: &[u8]) -> Result<(), WalError> {
        let mut files = lock(&self.files);
        let mut touched = Vec::new();
        let mut pos = start;
        let mut done = 0;
        while done < batch.len() {
            let seg_start = self.seg_of(pos);
            let in_seg = pos - seg_start;
            let n = ((self.seg - in_seg) as usize).min(batch.len() - done);
            if !files.contains_key(&seg_start) {
                self.create_segment(&mut files, seg_start)?;
            }
            files[&seg_start].write_all_at(&batch[done..done + n], SEGMENT_DATA_AT + in_seg)?;
            touched.push(seg_start);
            done += n;
            pos += n as u64;
        }
        for s in touched {
            files[&s].sync_data()?;
        }
        Ok(())
    }

    /// After a flush of `start..end`: the archive hook for each segment just completed, the scan start moved when the
    /// batch is the first in a new segment (then recycling and the hold check), and the next segment preallocated.
    fn after_flush(&self, start: u64, end: u64) -> Result<(), WalError> {
        if let Some(hook) = &self.options.archive {
            let mut e = self.seg_of(start) + self.seg;
            while e <= end {
                hook(&ArchivedSegment {
                    file: segment_name(e - self.seg),
                    start: e - self.seg,
                    end: e,
                });
                e += self.seg;
            }
        }
        {
            let mut ctl = lock(&self.ctl);
            if self.seg_of(start) > self.seg_of(ctl.control.scan_start) {
                self.write_control(&mut ctl, start)?;
                self.recycle(&mut ctl, end)?;
                self.check_blocking(&mut ctl);
            }
        }
        self.preallocate(end)
    }

    /// The relaxed-flush thread: every `relaxed_delay`, flushes the open batch if it holds records.
    fn relaxed_flusher(&self) {
        let mut stop = lock(&self.stop);
        loop {
            let (guard, _) = self
                .stop_cv
                .wait_timeout(stop, self.options.relaxed_delay)
                .unwrap_or_else(|p| p.into_inner());
            stop = guard;
            if *stop {
                return;
            }
            drop(stop);
            self.flush_open();
            stop = lock(&self.stop);
        }
    }

    /// Flushes whatever the open batch holds; a failure is already recorded in the state.
    fn flush_open(&self) {
        let lsn = {
            let st = lock(&self.state);
            if st.open.is_empty() || st.failed.is_some() {
                return;
            }
            st.open_start + BATCH_HEADER_LEN as u64
        };
        let _ = self.flush_past(lsn);
    }

    /// Checks that `lsn` is still kept and not past the end.
    fn check_kept(&self, lsn: u64) -> Result<(), WalError> {
        let oldest = lock(&self.files).keys().next().copied().unwrap_or(0);
        let next = lock(&self.state).next_lsn();
        if lsn < oldest {
            return Err(WalError::invalid(format!(
                "LSN {lsn:#x} is no longer in the log, which starts at {oldest:#x}"
            )));
        }
        if lsn > next {
            return Err(WalError::invalid(format!(
                "LSN {lsn:#x} is past the end of the log ({next:#x})"
            )));
        }
        Ok(())
    }

    fn set_hold(&self, name: &str, lsn: u64) -> Result<(), WalError> {
        if !format::valid_hold_name(name) {
            return Err(WalError::invalid(format!(
                "{name:?} is not a hold name: 1 to 64 ASCII letters, digits, '.', '_' or '-'"
            )));
        }
        let mut ctl = lock(&self.ctl);
        self.check_kept(lsn)?;
        if !ctl.holds.contains_key(name) && ctl.holds.len() >= MAX_HOLDS {
            return Err(WalError::HoldLimitReached { limit: MAX_HOLDS });
        }
        ctl.holds.insert(name.to_string(), lsn);
        let scan = ctl.control.scan_start;
        self.write_control(&mut ctl, scan)?;
        self.emit(Event::WalHoldSet {
            name: name.to_string(),
            lsn,
        });
        self.check_blocking(&mut ctl);
        Ok(())
    }

    fn move_hold(&self, name: &str, lsn: u64) -> Result<(), WalError> {
        let mut ctl = lock(&self.ctl);
        let Some(&old) = ctl.holds.get(name) else {
            return Err(WalError::HoldUnknown {
                name: name.to_string(),
            });
        };
        if lsn < old {
            return Err(WalError::invalid(format!(
                "hold {name:?} is at {old:#x}: a hold moves only forward, not to {lsn:#x}"
            )));
        }
        self.check_kept(lsn)?;
        ctl.holds.insert(name.to_string(), lsn);
        self.check_blocking(&mut ctl);
        Ok(())
    }

    fn release_hold(&self, name: &str) -> Result<(), WalError> {
        let mut ctl = lock(&self.ctl);
        let Some(lsn) = ctl.holds.remove(name) else {
            return Err(WalError::HoldUnknown {
                name: name.to_string(),
            });
        };
        ctl.warned.remove(name);
        let scan = ctl.control.scan_start;
        self.write_control(&mut ctl, scan)?;
        self.emit(Event::WalHoldReleased {
            name: name.to_string(),
            lsn,
        });
        let end = lock(&self.state).open_start;
        self.recycle(&mut ctl, end)?;
        self.check_blocking(&mut ctl);
        Ok(())
    }

    fn read_at(&self, lsn: u64) -> Result<Record, WalError> {
        if !lsn.is_multiple_of(8) {
            return Err(WalError::invalid(format!("LSN {lsn:#x} is not a record's")));
        }
        let flushed = {
            let st = lock(&self.state);
            // In memory: the open batch, or the batch being written.
            let mut memory: Option<(u64, &[u8])> = None;
            if lsn >= st.open_start + BATCH_HEADER_LEN as u64 && lsn < st.next_lsn() {
                memory = Some((st.open_start + BATCH_HEADER_LEN as u64, &st.open[..]));
            } else if let Some((start, batch)) = &st.in_flight
                && lsn >= *start
                && lsn < st.open_start
            {
                memory = Some((*start, &batch[..]));
            }
            if let Some((base, bytes)) = memory {
                let off = (lsn - base) as usize;
                // The batch starts a header's length before `base` for the open batch, at `base` when in flight.
                let version = self.version_at(base);
                return format::decode_record(
                    &bytes[off..],
                    lsn,
                    (bytes.len() - off) as u64,
                    version,
                )
                .map_err(|e| WalError::format("open batch", e));
            }
            st.flushed
        };
        if lsn >= flushed {
            return Err(WalError::invalid(format!(
                "no record starts at LSN {lsn:#x}"
            )));
        }
        self.check_kept(lsn)?;
        let file = path(&segment_name(self.seg_of(lsn)));
        let room = flushed - lsn;
        let mut header = [0u8; RECORD_HEADER_LEN];
        self.read_stream(lsn, &mut header)?;
        let len = format::record_header_len(&header, lsn, room)
            .map_err(|e| WalError::format(&file, e))?;
        let mut bytes = vec![0u8; len as usize];
        self.read_stream(lsn, &mut bytes)?;
        // A record in a version 1 segment is in a batch that starts in one; a version 2 segment's records may belong
        // to a batch that started in the version 1 segment before it, which only a forward read can tell.
        let version = self.version_at(lsn);
        format::decode_record(&bytes, lsn, len, version).map_err(|e| WalError::format(&file, e))
    }
}

/// Reads the flushed log's records in order, from a batch's LSN, checking each batch as opening does (its checksum,
/// the checksum chain after the first, its padding and every record).
pub struct LogReader<'a> {
    inner: &'a Inner,
    next: u64,
    prev: Option<u64>,
    /// Records read but not yet returned, each with its batch's LSN.
    pending: VecDeque<(u64, Record)>,
    /// The batch LSN of the record returned last.
    batch: u64,
    done: bool,
}

impl LogReader<'_> {
    /// The LSN of the next batch to read.
    pub fn position(&self) -> u64 {
        self.next
    }

    /// The LSN of the batch that holds the record returned last (DB 17 decision 18): a page changed by it is dirty
    /// from this batch on.
    pub fn batch(&self) -> u64 {
        self.batch
    }
}

impl Iterator for LogReader<'_> {
    type Item = Result<Record, WalError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some((batch, r)) = self.pending.pop_front() {
                self.batch = batch;
                return Some(Ok(r));
            }
            if self.done || self.next >= lock(&self.inner.state).flushed {
                return None;
            }
            match self
                .inner
                .read_batch(self.next, self.prev, &BTreeMap::new())
            {
                Ok(Some((h, records))) => {
                    self.prev = Some(h.checksum);
                    let batch = self.next;
                    self.next += padded(h.len);
                    self.pending.extend(records.into_iter().map(|r| (batch, r)));
                }
                Ok(None) => {
                    self.done = true;
                    return Some(Err(WalError::invalid(format!(
                        "no batch at LSN {:#x}, before the flushed LSN",
                        self.next
                    ))));
                }
                Err(e) => {
                    self.done = true;
                    return Some(Err(e));
                }
            }
        }
    }
}
