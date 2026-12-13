//! [`BufferPool`]: the pages in memory under a byte budget (DB 14 decisions 1 to 9, 12 and 13).
//!
//! A frame holds one version of one page, named by a [`Key`]: a committed version (the commit sequence number that
//! published it) or the one write transaction's private copy. The newest committed version of a page is its
//! **current** version; the data file holds it, or will once it is written back. Older committed versions are kept
//! only while a reader's snapshot needs them (DB 28a).
//!
//! **Eviction** is clock-sweep (PostgreSQL's policy, decision 3): each resident frame has a usage count of 0 to 5 that
//! a hit raises; the hand sweeps the frames, lowers each count it passes, and evicts the first unpinned frame at 0. A
//! frame is pinned while a [`PageRef`] to it is alive (decision 8). What eviction does depends on the frame:
//!
//! - a clean current version is dropped: it is read back from its data file;
//! - a dirty current version is written back first, through the page store, which flushes the log past the page's
//!   LSN before the write (the WAL rule);
//! - an old version or a private page is written to a spill file (`spill/1`, decisions 5, 6 and 10) unless a spill
//!   file already holds these bytes, then dropped.
//!
//! **Loads** run with the pool's mutex released, with the frame marked loading: another reader of the same frame
//! waits for it (a stall), others go on (decision 9). Evictions and writes run under the mutex. A load that finds no
//! room because every frame it could evict is pinned fails with `OutOfMemory` (decision 13). Writing a page into the
//! pool never fails for room: when nothing can be evicted, a private page goes straight to its spill file and a
//! committed page straight to its data file.
//!
//! **The background writer** (decision 12) wakes when dirty pages pass `dirty_start` of the budget, and at least
//! every `writer_period`, and writes the dirty pages with the lowest recovery LSNs until they are under `dirty_stop`.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use crossdb_diag::Telemetry;
use crossdb_io::{DurableFile, Storage};
use crossdb_page::row::HAS_OLDER_VERSIONS;
use crossdb_page::{PageError, PageId, PageStore, PageType, RowPage, check_page};
use crossdb_sys::events::Event;

use crate::error::BufferError;
use crate::prefetch::{PrefetchOptions, Prefetcher, Request};
use crate::spill::{self, Kind, SpillFile};
use crate::stats::{PoolStats, Stats, bump};

/// The highest usage count a frame reaches (PostgreSQL's `BM_MAX_USAGE_COUNT`).
pub const MAX_USAGE: u8 = 5;
/// How many dirty pages the background writer writes per batch, between which it lets other threads in.
const WRITER_BATCH: usize = 16;

/// Which version of a page a frame holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Slot {
    /// The committed version published by commit sequence number `seq` (0 for the version read from the data file
    /// before any commit in this pool changed the page).
    Committed(u64),
    /// Write transaction `txn`'s private copy (no-steal: never written to the data files).
    Private(u64),
}

/// A frame's name: a page and which version of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key {
    pub page: PageId,
    pub slot: Slot,
}

impl Key {
    pub fn committed(page: PageId, seq: u64) -> Key {
        Key {
            page,
            slot: Slot::Committed(seq),
        }
    }

    pub fn private(page: PageId, txn: u64) -> Key {
        Key {
            page,
            slot: Slot::Private(txn),
        }
    }
}

/// A pinned page: while it is alive its frame is not evicted (decision 8). Its bytes never change: a later change to
/// the page makes a new buffer. Empty for a page that does not exist.
#[derive(Clone)]
pub struct PageRef(Arc<Vec<u8>>);

impl Deref for PageRef {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl From<Vec<u8>> for PageRef {
    /// Bytes no frame holds: a page version made for one reader (DB 28's rebuilt versions).
    fn from(bytes: Vec<u8>) -> PageRef {
        PageRef(Arc::new(bytes))
    }
}

impl AsRef<[u8]> for PageRef {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for PageRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PageRef({} bytes)", self.0.len())
    }
}

impl PartialEq for PageRef {
    fn eq(&self, other: &PageRef) -> bool {
        self.0[..] == other.0[..]
    }
}

impl Eq for PageRef {}

/// How the pool runs.
#[derive(Debug, Clone)]
pub struct BufferOptions {
    /// The memory budget in bytes: every resident version and private page counts, of every size class (decision
    /// 4). Default 128 MiB, PostgreSQL's `shared_buffers` default.
    pub budget: u64,
    /// The share of the budget in dirty pages that wakes the background writer. Default 0.10 (decision 12; Linux's
    /// `dirty_background_ratio` default is 10%).
    pub dirty_start: f64,
    /// The share of the budget in dirty pages the background writer writes down to. Default 0.05.
    pub dirty_stop: f64,
    /// The background writer checks at least this often. Default 1 second.
    pub writer_period: Duration,
}

impl Default for BufferOptions {
    fn default() -> BufferOptions {
        BufferOptions {
            budget: 128 << 20,
            dirty_start: 0.10,
            dirty_stop: 0.05,
            writer_period: Duration::from_secs(1),
        }
    }
}

/// Where a frame's bytes are kept when it is not resident.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Home {
    /// The page's data file (or nowhere, for a page never written: it reads as not existing). Only current versions.
    Data,
    /// Memory only: an old version or a private page not spilled yet. Always resident.
    Memory,
    /// A spill file's slot holds exactly these bytes.
    Spill { file: SpillId, slot: u64 },
}

/// A spill file: what it holds, its owner and its size class.
type SpillId = (Kind, u64, u8);

struct Frame {
    /// The bytes, when resident.
    bytes: Option<Arc<Vec<u8>>>,
    home: Home,
    /// For a current version not yet written back: the batch LSN of its first change since it was last written (its
    /// recovery LSN).
    dirty: Option<u64>,
    usage: u8,
    /// A thread is reading the bytes in, with the mutex released.
    loading: bool,
    /// The frame's place in the clock, when it is resident and not empty.
    ring: Option<usize>,
    /// The prefetcher loaded the bytes and no read has used them yet (DB 18 decision 30).
    prefetched: bool,
}

impl Frame {
    fn len(&self) -> u64 {
        self.bytes.as_ref().map_or(0, |b| b.len() as u64)
    }

    fn pinned(&self) -> bool {
        self.bytes
            .as_ref()
            .is_some_and(|b| Arc::strong_count(b) > 1)
    }
}

#[derive(Default)]
struct State {
    frames: HashMap<Key, Frame>,
    /// Each page's current committed version.
    current: HashMap<PageId, u64>,
    /// The clock: the resident, non-empty frames.
    ring: Vec<Key>,
    hand: usize,
    /// Bytes of resident frames, plus the room reserved by loads in progress and by query memory grants.
    used: u64,
    /// Bytes reserved for query memory ([`PoolCore::reserve`], DB 41 decision 8), counted in `used` too.
    reserved: u64,
    dirty: u64,
    spilled: u64,
    spills: HashMap<SpillId, SpillFile>,
    /// The write transactions that have spilled (for the first-spill event).
    spilled_txns: HashSet<u64>,
}

/// How the background writer is told to look.
#[derive(Default)]
struct Signal {
    state: Mutex<(bool, bool)>, // (wake, stop)
    cv: Condvar,
}

/// The pages of one data directory in memory under a byte budget.
///
/// A handle on the pool's [`PoolCore`], whose methods it derefs to. The background threads (the writer and the
/// prefetcher) hold only a weak reference to the core, never to this handle, so the handle's last reference is always
/// dropped on an owner's thread: its `Drop` stops and joins them there, and the core, its page store and the data
/// directory's lock are released before that drop returns.
pub struct BufferPool {
    core: Arc<PoolCore>,
}

impl std::ops::Deref for BufferPool {
    type Target = PoolCore;

    fn deref(&self) -> &PoolCore {
        &self.core
    }
}

/// What a [`BufferPool`] holds: its pages, budget and statistics. Reached through the handle.
pub struct PoolCore {
    store: Arc<PageStore>,
    options: BufferOptions,
    state: Mutex<State>,
    loaded: Condvar,
    stats: Arc<Stats>,
    signal: Arc<Signal>,
    writer: Mutex<Option<JoinHandle<()>>>,
    prefetcher: Mutex<Option<Prefetcher>>,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn sealed(bytes: &[u8]) -> Vec<u8> {
    let mut b = bytes.to_vec();
    crossdb_page::header::seal(&mut b);
    b
}

/// Reads page `id` from its data file: its bytes, or empty when it was never written. The page must be a page of a
/// type this binary reads (`ROW` or `BTREE`), and passes its format's checks. A `ROW` page's has-older-versions flags
/// are cleared: they are hints of DB 28's in-memory version store, which holds nothing for a page read back from its
/// file (DB 28 decision 8).
fn read_data(store: &PageStore, id: PageId) -> Result<Vec<u8>, BufferError> {
    match store.read(id) {
        Ok(b) => {
            check_page(&b[..], id, 0)?;
            Ok(clear_hints(b))
        }
        Err(PageError::NeverWritten { .. }) => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

/// Clears a `ROW` page's has-older-versions flags, which describe DB 28's in-memory version store and mean nothing
/// for a page read back from its file. Other pages are returned as they are. `bytes` has passed its checks.
pub(crate) fn clear_hints(mut b: Vec<u8>) -> Vec<u8> {
    if b.get(8..10) != Some(&(PageType::Row as u16).to_le_bytes()[..]) {
        return b;
    }
    let mut p = RowPage::trusted(&mut b[..]);
    for n in 0..p.slot_count() {
        if let Some(t) = p.get(n)
            && t.flags & HAS_OLDER_VERSIONS != 0
        {
            let flags = t.flags & !HAS_OLDER_VERSIONS;
            p.set_flags(n, flags);
        }
    }
    b
}

/// Where a load reads from.
enum Source {
    Data,
    Spill(Arc<DurableFile>, u8, u64),
}

impl BufferPool {
    /// A pool over `store`, which should be opened with the write-ahead log as its log so that writes keep the WAL
    /// rule. Empties `spill/` (decision 11). With `telemetry`, the pool's metrics go to its registry. The background
    /// writer is not started: see [`BufferPool::start_writer`].
    pub fn new(
        store: Arc<PageStore>,
        options: BufferOptions,
        telemetry: Option<&Arc<Telemetry>>,
    ) -> Result<Arc<BufferPool>, BufferError> {
        if options.budget == 0 {
            return Err(BufferError::invalid("the buffer budget must be above zero"));
        }
        if !(options.dirty_stop >= 0.0
            && options.dirty_stop < options.dirty_start
            && options.dirty_start <= 1.0)
        {
            return Err(BufferError::invalid(format!(
                "the dirty ratios must satisfy 0 <= stop < start <= 1, not stop {} and start {}",
                options.dirty_stop, options.dirty_start
            )));
        }
        if options.writer_period.is_zero() {
            return Err(BufferError::invalid(
                "the background writer's period must be above zero",
            ));
        }
        spill::empty_dir(store.storage())?;
        let stats = Arc::new(Stats::default());
        stats
            .budget
            .store(options.budget, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = telemetry {
            let stats = Arc::clone(&stats);
            t.metrics().add_source(move |out| stats.points(out));
        }
        Ok(Arc::new(BufferPool {
            core: Arc::new(PoolCore {
                store,
                options,
                state: Mutex::new(State::default()),
                loaded: Condvar::new(),
                stats,
                signal: Arc::new(Signal::default()),
                writer: Mutex::new(None),
                prefetcher: Mutex::new(None),
            }),
        }))
    }

    /// Starts the prefetch thread: see [`crate::prefetch`]. Until it runs, [`PoolCore::prefetch`] does nothing.
    pub fn start_prefetcher(&self, options: PrefetchOptions) -> Result<(), BufferError> {
        let mut p = lock(&self.core.prefetcher);
        if p.is_none() {
            *p = Some(Prefetcher::start(&self.core, options)?);
        }
        Ok(())
    }

    /// Starts the background writer thread (decision 12). It stops when [`PoolCore::stop_writer`] is called or the
    /// pool is dropped.
    pub fn start_writer(&self) -> Result<(), BufferError> {
        let core = &self.core;
        let mut w = lock(&core.writer);
        if w.is_some() {
            return Ok(());
        }
        lock(&core.signal.state).1 = false;
        let pool: Weak<PoolCore> = Arc::downgrade(core);
        let signal = Arc::clone(&core.signal);
        let period = core.options.writer_period;
        let handle = std::thread::Builder::new()
            .name("crossdb-bgwriter".to_string())
            .spawn(move || {
                loop {
                    {
                        let mut s = lock(&signal.state);
                        if !s.0 && !s.1 {
                            s = signal
                                .cv
                                .wait_timeout(s, period)
                                .unwrap_or_else(|p| p.into_inner())
                                .0;
                        }
                        if s.1 {
                            return;
                        }
                        s.0 = false;
                    }
                    let Some(pool) = pool.upgrade() else {
                        return;
                    };
                    // A failed write leaves its pages dirty: eviction or the next flush meets the error again.
                    let _ = pool.write_down();
                }
            })
            .map_err(BufferError::from)?;
        *w = Some(handle);
        Ok(())
    }
}

impl PoolCore {
    pub fn store(&self) -> &Arc<PageStore> {
        &self.store
    }

    pub fn options(&self) -> &BufferOptions {
        &self.options
    }

    fn storage(&self) -> &Storage {
        self.store.storage()
    }

    /// The pool's numbers now.
    pub fn stats(&self) -> PoolStats {
        self.stats.snapshot()
    }

    fn emit(&self, e: &Event) {
        self.storage().events().emit(e);
    }

    fn gauges(&self, st: &State) {
        use std::sync::atomic::Ordering::Relaxed;
        self.stats.bytes_used.store(st.used - st.reserved, Relaxed);
        self.stats.reserved_bytes.store(st.reserved, Relaxed);
        self.stats.dirty_bytes.store(st.dirty, Relaxed);
        self.stats.spilled_bytes.store(st.spilled, Relaxed);
    }

    fn dirty_limit(&self, share: f64) -> u64 {
        (self.options.budget as f64 * share) as u64
    }

    /// Wakes the background writer when the dirty pages pass `dirty_start`.
    fn nudge(&self, st: &State) {
        if st.dirty > self.dirty_limit(self.options.dirty_start) {
            let mut s = lock(&self.signal.state);
            s.0 = true;
            self.signal.cv.notify_one();
        }
    }

    // The clock.

    fn ring_push(st: &mut State, key: Key) {
        let i = st.ring.len();
        st.ring.push(key);
        st.frames.get_mut(&key).expect("a frame").ring = Some(i);
    }

    fn ring_remove(st: &mut State, key: Key) {
        let Some(i) = st.frames.get_mut(&key).and_then(|f| f.ring.take()) else {
            return;
        };
        st.ring.swap_remove(i);
        if let Some(&moved) = st.ring.get(i) {
            st.frames.get_mut(&moved).expect("a frame").ring = Some(i);
        }
        if st.hand >= st.ring.len() {
            st.hand = 0;
        }
    }

    /// Makes `bytes` the resident bytes of the frame `key` (which exists and has none), counted and in the clock.
    fn install(st: &mut State, key: Key, bytes: Arc<Vec<u8>>) {
        let len = bytes.len() as u64;
        let f = st.frames.get_mut(&key).expect("a frame");
        let dirty = f.dirty.is_some();
        f.bytes = Some(bytes);
        f.usage = 1;
        f.prefetched = false;
        st.used += len;
        if dirty {
            st.dirty += len;
        }
        if len > 0 {
            Self::ring_push(st, key);
        }
    }

    /// Takes the frame's resident bytes out of the count and the clock.
    fn uninstall(stats: &Stats, st: &mut State, key: Key) -> Option<Arc<Vec<u8>>> {
        Self::ring_remove(st, key);
        let f = st.frames.get_mut(&key).expect("a frame");
        let bytes = f.bytes.take()?;
        if std::mem::take(&mut f.prefetched) {
            bump(&stats.prefetch_unused, 1);
        }
        let len = bytes.len() as u64;
        st.used -= len;
        if f.dirty.is_some() {
            st.dirty -= len;
        }
        Some(bytes)
    }

    /// The clock-sweep: the first unpinned frame at usage 0, lowering the counts it passes.
    fn victim(st: &mut State) -> Option<Key> {
        let n = st.ring.len();
        for _ in 0..n * (usize::from(MAX_USAGE) + 1) + 1 {
            if st.ring.is_empty() {
                return None;
            }
            let key = st.ring[st.hand % st.ring.len()];
            st.hand = (st.hand + 1) % st.ring.len();
            let f = st.frames.get_mut(&key).expect("a frame in the clock");
            if f.pinned() || f.loading {
                continue;
            }
            if f.usage > 0 {
                f.usage -= 1;
                continue;
            }
            return Some(key);
        }
        None
    }

    /// Makes room for `need` more bytes, evicting until they fit; `OutOfMemory` when nothing more can be evicted.
    fn make_room(&self, st: &mut State, need: u64) -> Result<(), BufferError> {
        while st.used + need > self.options.budget {
            let Some(key) = Self::victim(st) else {
                let pinned = st
                    .frames
                    .values()
                    .filter(|f| f.pinned())
                    .map(Frame::len)
                    .sum();
                self.emit(&Event::BufferFull {
                    needed: need,
                    budget: self.options.budget,
                    pinned,
                });
                return Err(BufferError::OutOfMemory {
                    needed: need,
                    budget: self.options.budget,
                    pinned,
                });
            };
            self.evict(st, key)?;
        }
        Ok(())
    }

    /// The spill file of `kind`, `owner` and `class`, created on first use.
    fn spill_file(&self, st: &mut State, id: SpillId) -> Result<(), BufferError> {
        if !st.spills.contains_key(&id) {
            let f = SpillFile::create(self.storage(), id.0, id.1, id.2)?;
            if id.0 == Kind::Private && st.spilled_txns.insert(id.1) {
                self.emit(&Event::BufferSpill {
                    txn: id.1,
                    class: id.2,
                    file: f.name().to_string(),
                });
            }
            st.spills.insert(id, f);
        }
        Ok(())
    }

    fn spill_id(key: Key) -> SpillId {
        match key.slot {
            Slot::Private(txn) => (Kind::Private, txn, key.page.class()),
            Slot::Committed(_) => (Kind::Versions, 0, key.page.class()),
        }
    }

    /// Writes `bytes` (page `key`'s) to its spill file and returns the home that names the slot.
    fn spill(&self, st: &mut State, key: Key, bytes: &[u8]) -> Result<Home, BufferError> {
        let id = Self::spill_id(key);
        self.spill_file(st, id)?;
        let slot = st
            .spills
            .get_mut(&id)
            .expect("created")
            .write(&sealed(bytes))?;
        st.spilled += bytes.len() as u64;
        bump(&self.stats.spills, 1);
        Ok(Home::Spill { file: id, slot })
    }

    /// Frees the spill slot a frame's home names, if any.
    fn unspill(st: &mut State, key: Key) {
        let f = st.frames.get_mut(&key).expect("a frame");
        if let Home::Spill { file, slot } = f.home {
            f.home = match key.slot {
                Slot::Private(_) => Home::Memory,
                Slot::Committed(seq) if st.current.get(&key.page) == Some(&seq) => Home::Data,
                Slot::Committed(_) => Home::Memory,
            };
            if let Some(s) = st.spills.get_mut(&file) {
                s.free(slot);
                st.spilled -= key.page.size() as u64;
            }
        }
    }

    /// Writes the dirty current versions `keys` through the page store in one batch (the store keeps the WAL rule),
    /// and marks them clean.
    fn write_back(&self, st: &mut State, keys: &[Key]) -> Result<usize, BufferError> {
        let pages: Vec<(Key, Vec<u8>)> = keys
            .iter()
            .filter_map(|k| {
                let f = st.frames.get(k)?;
                f.dirty?;
                f.bytes.as_ref().map(|b| (*k, sealed(b)))
            })
            .collect();
        if pages.is_empty() {
            return Ok(0);
        }
        let refs: Vec<&[u8]> = pages.iter().map(|(_, b)| &b[..]).collect();
        self.store.write(&refs)?;
        for (k, _) in &pages {
            let f = st.frames.get_mut(k).expect("a frame");
            f.dirty = None;
            st.dirty -= f.len();
        }
        bump(&self.stats.writebacks, pages.len() as u64);
        self.gauges(st);
        Ok(pages.len())
    }

    /// Evicts frame `key`: writes it back or spills it if no copy elsewhere holds its bytes, then drops them.
    fn evict(&self, st: &mut State, key: Key) -> Result<(), BufferError> {
        let f = &st.frames[&key];
        match f.home {
            Home::Data if f.dirty.is_some() => {
                self.write_back(st, &[key])?;
            }
            Home::Memory => {
                let bytes = Arc::clone(f.bytes.as_ref().expect("a frame in the clock is resident"));
                let home = self.spill(st, key, &bytes)?;
                st.frames.get_mut(&key).expect("a frame").home = home;
            }
            Home::Data | Home::Spill { .. } => {}
        }
        Self::uninstall(&self.stats, st, key);
        bump(&self.stats.evictions, 1);
        self.gauges(st);
        Ok(())
    }

    fn wait_loaded<'a>(&self, mut st: MutexGuard<'a, State>, key: Key) -> MutexGuard<'a, State> {
        while st.frames.get(&key).is_some_and(|f| f.loading) {
            st = self.loaded.wait(st).unwrap_or_else(|p| p.into_inner());
        }
        st
    }

    // Reading.

    /// Makes page `page`'s current version known to the pool, as the version read from its data file, unless it
    /// already has one. Returns the current version's sequence number. Reads nothing.
    pub fn declare(&self, page: PageId) -> u64 {
        let mut st = lock(&self.state);
        if let Some(&seq) = st.current.get(&page) {
            return seq;
        }
        st.current.insert(page, 0);
        st.frames.insert(
            Key::committed(page, 0),
            Frame {
                bytes: None,
                home: Home::Data,
                dirty: None,
                usage: 0,
                loading: false,
                ring: None,
                prefetched: false,
            },
        );
        0
    }

    /// Page `page`'s current committed version's sequence number, if the pool knows the page.
    pub fn current(&self, page: PageId) -> Option<u64> {
        lock(&self.state).current.get(&page).copied()
    }

    /// The bytes of frame `key`, pinned: from memory (a hit), else read from its data file or spill file (a miss)
    /// with the mutex released. `None` when the pool has no such frame. `OutOfMemory` when the bytes do not fit and
    /// every frame that could be evicted is pinned.
    pub fn get(&self, key: Key) -> Result<Option<PageRef>, BufferError> {
        let mut st = lock(&self.state);
        loop {
            let Some(f) = st.frames.get_mut(&key) else {
                return Ok(None);
            };
            if let Some(b) = &f.bytes {
                f.usage = (f.usage + 1).min(MAX_USAGE);
                bump(&self.stats.hits, 1);
                if std::mem::take(&mut f.prefetched) {
                    bump(&self.stats.prefetch_used, 1);
                }
                return Ok(Some(PageRef(Arc::clone(b))));
            }
            if f.loading {
                bump(&self.stats.stalls, 1);
                st = self.loaded.wait(st).unwrap_or_else(|p| p.into_inner());
                continue;
            }
            break;
        }
        if st.frames[&key].home == Home::Memory {
            // Only a failed `set` leaves a memory-only frame without its bytes.
            return Err(BufferError::invalid(format!(
                "page {} has lost its bytes: an earlier write of it failed",
                key.page
            )));
        }
        bump(&self.stats.misses, 1);
        let need = key.page.size() as u64;
        self.make_room(&mut st, need)?;
        st.used += need;
        let f = st.frames.get_mut(&key).expect("checked above");
        f.loading = true;
        let source = match f.home {
            Home::Data => Source::Data,
            Home::Spill { file, slot } => {
                Source::Spill(st.spills[&file].handle(), key.page.class(), slot)
            }
            Home::Memory => unreachable!("checked above"),
        };
        self.gauges(&st);
        drop(st);
        let read = match source {
            Source::Data => read_data(&self.store, key.page),
            Source::Spill(file, class, slot) => {
                spill::read_slot(&file, class, slot, key.page).map_err(BufferError::from)
            }
        };
        let mut st = lock(&self.state);
        st.used -= need;
        st.frames
            .get_mut(&key)
            .expect("a loading frame stays")
            .loading = false;
        self.loaded.notify_all();
        let bytes = match read {
            Ok(b) => Arc::new(b),
            Err(e) => {
                self.gauges(&st);
                return Err(e);
            }
        };
        Self::install(&mut st, key, Arc::clone(&bytes));
        self.gauges(&st);
        Ok(Some(PageRef(bytes)))
    }

    /// Reserves `bytes` of the budget for query memory (DB 41 decision 8): unpinned frames are evicted as a load
    /// evicts them, then the bytes count as used until [`PoolCore::release`] returns them, so pages and query
    /// memory share one budget. `OutOfMemory` when pinned pages leave no room; the operator then spills instead.
    pub fn reserve(&self, bytes: u64) -> Result<(), BufferError> {
        if bytes == 0 {
            return Ok(());
        }
        let mut st = lock(&self.state);
        self.make_room(&mut st, bytes)?;
        st.used += bytes;
        st.reserved += bytes;
        self.gauges(&st);
        Ok(())
    }

    /// Returns `bytes` that [`PoolCore::reserve`] reserved. Returning more than is reserved is a caller bug; the
    /// count stops at zero.
    pub fn release(&self, bytes: u64) {
        let mut st = lock(&self.state);
        let n = bytes.min(st.reserved);
        st.reserved -= n;
        st.used -= n;
        self.gauges(&st);
    }

    /// Whether frame `key` is resident now.
    pub fn is_resident(&self, key: Key) -> bool {
        lock(&self.state)
            .frames
            .get(&key)
            .is_some_and(|f| f.bytes.is_some())
    }

    /// Whether a spill file holds frame `key`'s bytes.
    pub fn is_spilled(&self, key: Key) -> bool {
        lock(&self.state)
            .frames
            .get(&key)
            .is_some_and(|f| matches!(f.home, Home::Spill { .. }))
    }

    // Writing.

    /// Sets frame `key`'s bytes: a private page, or a page's current version changed in place (by recovery, or by a
    /// change with no writer). A current version becomes dirty from `rec_lsn` (the lower one wins); a private page
    /// is never dirty. The frame is created if it does not exist, except a committed one, which must be the current
    /// version. Never fails for room: when nothing can be evicted, the page goes to its spill file (a private page) or
    /// its data file (a current version) instead.
    pub fn set(&self, key: Key, bytes: Vec<u8>, rec_lsn: Option<u64>) -> Result<(), BufferError> {
        let mut st = self.wait_loaded(lock(&self.state), key);
        match key.slot {
            Slot::Committed(seq) => {
                if st.current.get(&key.page) != Some(&seq) {
                    return Err(BufferError::invalid(format!(
                        "page {} version {seq} is not its current version",
                        key.page
                    )));
                }
            }
            Slot::Private(_) => {
                st.frames.entry(key).or_insert(Frame {
                    bytes: None,
                    home: Home::Memory,
                    dirty: None,
                    usage: 0,
                    loading: false,
                    ring: None,
                    prefetched: false,
                });
            }
        }
        Self::uninstall(&self.stats, &mut st, key);
        Self::unspill(&mut st, key);
        if let Slot::Committed(_) = key.slot {
            let f = st.frames.get_mut(&key).expect("checked above");
            if let Some(r) = rec_lsn {
                f.dirty = Some(f.dirty.map_or(r, |d| d.min(r)));
            }
        }
        let len = bytes.len() as u64;
        match self.make_room(&mut st, len) {
            Ok(()) => Self::install(&mut st, key, Arc::new(bytes)),
            Err(BufferError::OutOfMemory { .. }) => self.bypass(&mut st, key, &bytes)?,
            Err(e) => return Err(e),
        }
        self.gauges(&st);
        self.nudge(&st);
        Ok(())
    }

    /// Keeps frame `key`'s `bytes` without memory: a private page or an old version in its spill file, a current
    /// version in its data file (written now, clean). The frame is not resident afterwards.
    fn bypass(&self, st: &mut State, key: Key, bytes: &[u8]) -> Result<(), BufferError> {
        let current =
            matches!(key.slot, Slot::Committed(seq) if st.current.get(&key.page) == Some(&seq));
        if current {
            self.store.write(&[&sealed(bytes)])?;
            bump(&self.stats.writebacks, 1);
            let f = st.frames.get_mut(&key).expect("a frame");
            f.home = Home::Data;
            f.dirty = None;
        } else {
            let home = self.spill(st, key, bytes)?;
            st.frames.get_mut(&key).expect("a frame").home = home;
        }
        Ok(())
    }

    /// Publishes write transaction `txn`'s private copy of `page` as the page's committed version `seq`, its new
    /// current version, dirty from `rec_lsn` (or the old current version's recovery LSN, if lower: its changes are
    /// not written either). With `keep_old`, the old current version stays as an old version that a reader's snapshot
    /// needs: it is read in first if it was evicted, while the data file still holds it. Without, it is dropped.
    /// Never fails for room.
    pub fn publish(
        &self,
        page: PageId,
        txn: u64,
        seq: u64,
        rec_lsn: u64,
        keep_old: bool,
    ) -> Result<(), BufferError> {
        let from = Key::private(page, txn);
        let to = Key::committed(page, seq);
        let mut st = self.wait_loaded(lock(&self.state), from);
        if !st.frames.contains_key(&from) {
            return Err(BufferError::invalid(format!(
                "transaction {txn} has no private copy of page {page}"
            )));
        }
        let mut rec = rec_lsn;
        if let Some(&old_seq) = st.current.get(&page) {
            let old = Key::committed(page, old_seq);
            st = self.wait_loaded(st, old);
            if let Some(d) = st.frames.get(&old).and_then(|f| f.dirty) {
                rec = rec.min(d);
            }
            if keep_old {
                self.retire(&mut st, old)?;
            } else {
                self.remove_locked(&mut st, old);
            }
        }
        st.current.insert(page, seq);
        // Move the private frame to its committed name.
        let mut f = st.frames.remove(&from).expect("checked above");
        if let Some(i) = f.ring {
            st.ring[i] = to;
        }
        let spilled = match f.home {
            Home::Spill { file, slot } => Some((file, slot)),
            _ => None,
        };
        f.home = Home::Data;
        f.dirty = None;
        let resident = f.bytes.clone();
        st.frames.insert(to, f);
        if let Some((file, slot)) = spilled {
            let s = st.spills.get_mut(&file).expect("a spill file");
            s.free(slot);
            st.spilled -= page.size() as u64;
        }
        match resident {
            Some(b) => {
                let f = st.frames.get_mut(&to).expect("inserted");
                f.dirty = Some(rec);
                st.dirty += b.len() as u64;
            }
            None => {
                // The private copy was spilled: read it back from its slot before the slot is reused.
                let (file, slot) = spilled.expect("a private page is resident or spilled");
                let handle = st.spills[&file].handle();
                let bytes = spill::read_slot(&handle, page.class(), slot, page)?;
                st.frames.get_mut(&to).expect("inserted").dirty = Some(rec);
                match self.make_room(&mut st, bytes.len() as u64) {
                    Ok(()) => Self::install(&mut st, to, Arc::new(bytes)),
                    Err(BufferError::OutOfMemory { .. }) => self.bypass(&mut st, to, &bytes)?,
                    Err(e) => return Err(e),
                }
            }
        }
        self.gauges(&st);
        self.nudge(&st);
        Ok(())
    }

    /// Makes current version `key` an old version kept for readers: memory-only (or spilled), not dirty. Reads it in
    /// from its data file first if it was evicted; when nothing can be evicted to make room, it goes straight to the
    /// versions spill file.
    fn retire(&self, st: &mut State, key: Key) -> Result<(), BufferError> {
        let Some(f) = st.frames.get_mut(&key) else {
            return Ok(());
        };
        if let Some(b) = &f.bytes {
            let len = b.len() as u64;
            if f.dirty.take().is_some() {
                st.dirty -= len;
            }
            if f.home == Home::Data {
                f.home = Home::Memory;
            }
            return Ok(());
        }
        if f.home != Home::Data {
            return Ok(());
        }
        let bytes = read_data(&self.store, key.page)?;
        let f = st.frames.get_mut(&key).expect("a frame");
        f.home = Home::Memory;
        f.dirty = None;
        bump(&self.stats.misses, 1);
        match self.make_room(st, bytes.len() as u64) {
            Ok(()) => Self::install(st, key, Arc::new(bytes)),
            Err(BufferError::OutOfMemory { .. }) => self.bypass(st, key, &bytes)?,
            Err(e) => return Err(e),
        }
        Ok(())
    }

    fn remove_locked(&self, st: &mut State, key: Key) {
        if !st.frames.contains_key(&key) {
            return;
        }
        Self::uninstall(&self.stats, st, key);
        Self::unspill(st, key);
        st.frames.remove(&key);
    }

    /// Drops frame `key` (an old version no snapshot needs, or a private page): from memory and its spill slot.
    pub fn remove(&self, key: Key) {
        let mut st = self.wait_loaded(lock(&self.state), key);
        self.remove_locked(&mut st, key);
        self.gauges(&st);
    }

    /// Ends write transaction `txn`: drops its private pages `pages` that were not published and deletes its spill
    /// files.
    pub fn end_txn(
        &self,
        txn: u64,
        pages: impl IntoIterator<Item = PageId>,
    ) -> Result<(), BufferError> {
        let mut st = lock(&self.state);
        for page in pages {
            let key = Key::private(page, txn);
            st = self.wait_loaded(st, key);
            self.remove_locked(&mut st, key);
        }
        let files: Vec<SpillId> = st
            .spills
            .keys()
            .filter(|(k, o, _)| *k == Kind::Private && *o == txn)
            .copied()
            .collect();
        for id in files {
            let f = st.spills.remove(&id).expect("listed");
            debug_assert_eq!(f.used(), 0, "every private page was dropped or published");
            let name = f.name().to_string();
            drop(f);
            spill::remove(self.storage(), &name)?;
        }
        st.spilled_txns.remove(&txn);
        self.gauges(&st);
        Ok(())
    }

    /// The dirty current versions and their recovery LSNs, for a checkpoint.
    pub fn dirty_pages(&self) -> Vec<(PageId, u64)> {
        let st = lock(&self.state);
        let mut v: Vec<(PageId, u64)> = st
            .frames
            .iter()
            .filter_map(|(k, f)| f.dirty.map(|r| (k.page, r)))
            .collect();
        v.sort();
        v
    }

    /// Writes every dirty current version (a checkpoint or a clean close). Returns how many were written.
    pub fn flush(&self) -> Result<usize, BufferError> {
        let mut st = lock(&self.state);
        let keys: Vec<Key> = st
            .frames
            .iter()
            .filter(|(_, f)| f.dirty.is_some())
            .map(|(k, _)| *k)
            .collect();
        self.write_back(&mut st, &keys)
    }

    /// One round of the background writer: when the dirty pages pass `dirty_start` of the budget, writes those with
    /// the lowest recovery LSNs, a batch at a time, until they are under `dirty_stop`. Returns how many it wrote.
    pub fn write_down(&self) -> Result<usize, BufferError> {
        let stop = self.dirty_limit(self.options.dirty_stop);
        let mut st = lock(&self.state);
        if st.dirty <= self.dirty_limit(self.options.dirty_start) {
            return Ok(0);
        }
        let mut written = 0;
        while st.dirty > stop {
            let mut dirty: Vec<(u64, Key)> = st
                .frames
                .iter()
                .filter_map(|(k, f)| f.dirty.map(|r| (r, *k)))
                .collect();
            if dirty.is_empty() {
                break;
            }
            dirty.sort();
            // The oldest pages, as many as bring the dirty bytes down to `stop`, at most a batch.
            let mut left = st.dirty;
            let mut keys = Vec::new();
            for (_, k) in &dirty {
                if left <= stop || keys.len() == WRITER_BATCH {
                    break;
                }
                left -= st.frames[k].len();
                keys.push(*k);
            }
            written += self.write_back(&mut st, &keys)?;
            // Let other threads in between batches.
            drop(st);
            st = lock(&self.state);
        }
        Ok(written)
    }

    // Prefetch (DB 18 decisions 30 and 74).

    /// Stops the prefetch thread and waits for it; reads still in flight are cancelled.
    pub fn stop_prefetcher(&self) {
        let p = lock(&self.prefetcher).take();
        if let Some(p) = p {
            p.stop();
        }
    }

    /// Starts reading frames `keys` in the background, and returns at once with how many were queued. A frame is
    /// queued only when it is a current version that is not resident and not being loaded, its bytes are in its data
    /// file, and its room fits in the budget without evicting a pinned frame. Nothing is queued while the prefetcher
    /// is not running.
    pub fn prefetch(&self, keys: &[Key]) -> usize {
        let Some(inbox) = lock(&self.prefetcher)
            .as_ref()
            .map(|p| Arc::clone(&p.inbox))
        else {
            return 0;
        };
        let mut queued = Vec::new();
        {
            let mut st = lock(&self.state);
            for &key in keys {
                let ok = st
                    .frames
                    .get(&key)
                    .is_some_and(|f| f.bytes.is_none() && !f.loading && f.home == Home::Data);
                if !ok {
                    continue;
                }
                let need = key.page.size() as u64;
                if st.used + need > self.options.budget && self.make_room(&mut st, need).is_err() {
                    break;
                }
                st.used += need;
                st.frames.get_mut(&key).expect("checked above").loading = true;
                queued.push(Request { key });
            }
            self.gauges(&st);
        }
        let n = queued.len();
        if n > 0 {
            bump(&self.stats.prefetch_issued, n as u64);
            if let Err(back) = inbox.push(queued) {
                for r in back {
                    self.finish_prefetch(r.key, None);
                }
            }
        }
        n
    }

    /// Ends the prefetch of frame `key`: installs `bytes` (checked by the caller), or with `None` gives the frame
    /// back unloaded. Releases the room reserved for it and wakes readers that waited for it.
    pub(crate) fn finish_prefetch(&self, key: Key, bytes: Option<Vec<u8>>) {
        let mut st = lock(&self.state);
        st.used -= key.page.size() as u64;
        let Some(f) = st.frames.get_mut(&key) else {
            self.loaded.notify_all();
            return;
        };
        f.loading = false;
        match bytes {
            Some(b) if f.bytes.is_none() => {
                Self::install(&mut st, key, Arc::new(b));
                st.frames.get_mut(&key).expect("a frame").prefetched = true;
                st.frames.get_mut(&key).expect("a frame").usage = 0;
            }
            _ => bump(&self.stats.prefetch_failed, 1),
        }
        self.loaded.notify_all();
        self.gauges(&st);
    }

    /// Stops the background writer and waits for it.
    pub fn stop_writer(&self) {
        {
            let mut s = lock(&self.signal.state);
            s.1 = true;
            self.signal.cv.notify_all();
        }
        if let Some(h) = lock(&self.writer).take()
            && h.thread().id() != std::thread::current().id()
        {
            let _ = h.join();
        }
    }

    /// Closes the pool: stops the background writer and empties `spill/` (decision 11). Dirty pages are not written:
    /// flush first.
    pub fn close(&self) -> Result<(), BufferError> {
        self.stop_prefetcher();
        self.stop_writer();
        let mut st = lock(&self.state);
        st.spills.clear();
        spill::empty_dir(self.storage())?;
        Ok(())
    }
}

impl Drop for BufferPool {
    /// Runs on an owner's thread (the background threads never hold the handle), so it can wait for them.
    fn drop(&mut self) {
        self.core.stop_prefetcher();
        self.core.stop_writer();
    }
}
