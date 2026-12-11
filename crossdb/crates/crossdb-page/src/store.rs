//! [`PageStore`]: reads and writes pages in a data directory's data files, through its doublewrite file
//! (wiki: CrossDB-Storage-Format, "The doublewrite file").
//!
//! Writing a set of pages:
//! 1. append one batch holding their images to the ring of `crossdb.dwb`, and flush it;
//! 2. write each page in place in its data file, and flush the data files.
//!
//! Opening runs recovery before any page is read: every page in an intact batch whose in-place copy fails its checks
//! is restored from the newest image of it.
//!
//! A read that finds a page failing its checksum or ID check later on repairs it the same way, from the newest image
//! of it in the ring (DB 13 decision 25). A page with no image there is recorded in DB 11's quarantine log
//! (`quarantine.cdbq`, decision 22): reads of it return [`PageError::Quarantined`] without touching the disk, and
//! writes to it are refused, until [`PageStore::release`] releases it.
//!
//! The WAL rule (DB 16 decisions 11 and 25): before pages are written, the write-ahead log passed to
//! [`PageStore::open`] is flushed past the highest page LSN among them. A store opened without a log writes only pages
//! whose LSN is 0 (never logged), and refuses any other with [`PageError::LogMissing`].
//!
//! Events go to the [`Storage`]'s event sink (decisions 20 and 27); metrics, when a telemetry hub is passed to
//! [`PageStore::open`], to the hub's registry (decisions 23 and 26).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crossdb_diag::Telemetry;
use crossdb_diag::error::{Diagnostic, Field};
use crossdb_diag::metrics::{Descriptor, MetricPoint, MetricValue};
use crossdb_diag_store::quarantine::QuarantineLog;
use crossdb_io::{DurableFile, Storage};
use crossdb_prims::format::Problem;
use crossdb_sys::events::Event;
use crossdb_sys::{Create, FileIo, OpenOptions};

use crate::data_file;
use crate::doublewrite::{self, BLOCK, Image, RING_AT, Scan};
use crate::error::PageError;
use crate::header::{FIRST_PAGE_AT, MAX_CLASS, MIN_CLASS, PageId, read_header};
use crate::log::LogFlush;

/// What recovery found when the store opened.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Recovery {
    /// Intact batches found in the ring.
    pub batches: usize,
    /// Pages whose in-place copy failed its checks and was restored from the doublewrite file.
    pub repaired: Vec<PageId>,
    /// Pages in the ring whose in-place copy passed its checks and was left alone.
    pub intact: usize,
}

struct Ring {
    file: DurableFile,
    size: u64,
    /// Where the next batch starts, relative to the ring.
    next_at: u64,
    next_sequence: u64,
}

const CLASSES: usize = (MAX_CLASS - MIN_CLASS + 1) as usize;

/// The page metrics, per size class (decision 23). The write path adds to them with relaxed atomics; a metrics
/// snapshot reads them.
struct Stats {
    /// Pages each data file holds: its length past the header, in pages.
    allocated: [AtomicU64; CLASSES],
    /// Pages written in place by [`PageStore::write`].
    writes: [AtomicU64; CLASSES],
}

impl Stats {
    fn slot(class: u8) -> usize {
        usize::from(class - MIN_CLASS)
    }

    fn points(&self, out: &mut Vec<MetricPoint>) {
        let allocated = Descriptor {
            name: "crossdb.page.allocated",
            unit: "{page}",
            description: "Pages each data file holds, by size class.",
        };
        let writes = Descriptor {
            name: "crossdb.page.writes",
            unit: "{page}",
            description: "Pages written in place, by size class.",
        };
        for slot in 0..CLASSES {
            let class = MIN_CLASS as usize + slot;
            let n = self.allocated[slot].load(Ordering::Relaxed);
            if n > 0 {
                out.push(MetricPoint {
                    descriptor: allocated.clone(),
                    attributes: vec![Field::new("class", class)],
                    value: MetricValue::Gauge(n as i64),
                });
            }
            let n = self.writes[slot].load(Ordering::Relaxed);
            if n > 0 {
                out.push(MetricPoint {
                    descriptor: writes.clone(),
                    attributes: vec![Field::new("class", class)],
                    value: MetricValue::Counter(n),
                });
            }
        }
    }
}

/// The pages of one data directory. Writes are serialized, each from its batch to its last flush; reads run alongside
/// them.
pub struct PageStore {
    storage: Storage,
    telemetry: Option<Arc<Telemetry>>,
    files: Mutex<BTreeMap<u8, DurableFile>>,
    ring: Mutex<Ring>,
    quarantine: Mutex<QuarantineLog>,
    stats: Arc<Stats>,
    log: Option<Arc<dyn LogFlush>>,
}

fn options() -> OpenOptions {
    // Buffered I/O with explicit flushes. Direct I/O is a performance choice, deferred to the final phase (rule 20).
    OpenOptions::read_write().create(Create::Existing)
}

/// Creates (or replaces) `name` holding `header` and `len` bytes in all, so that a crash leaves either no file (or
/// the old one) or the whole header: the bytes go to `<name>.new`, are flushed, and the file is renamed over `name`.
fn create(
    storage: &Storage,
    name: &str,
    header: &[u8],
    len: u64,
) -> Result<DurableFile, PageError> {
    let temp = format!("{name}.new");
    {
        let file = storage.open_file(&temp, &OpenOptions::read_write().create(Create::Truncate))?;
        file.write_all_at(header, 0)?;
        file.set_len(len)?;
        file.sync_all()?;
    }
    storage.rename(&temp, name)?;
    Ok(storage.open_file(name, &options())?)
}

fn exists(storage: &Storage, name: &str) -> Result<bool, PageError> {
    Ok(storage.dir().join(name).try_exists()?)
}

fn format_err(e: crossdb_prims::format::FormatError) -> PageError {
    PageError::format(None, e)
}

/// Whether `e` means the page's bytes are damaged: it failed its checksum, ID or another header check. A page never
/// written, a bad ID and I/O errors are not damage.
fn is_damage(e: &PageError) -> bool {
    matches!(
        e,
        PageError::Format { page: Some(_), .. } | PageError::Misdirected { .. }
    )
}

fn checksum_failed(id: PageId, e: &PageError) -> Event {
    let (problem, found) = match e {
        PageError::Misdirected { found, .. } => (
            "misdirected".to_string(),
            Some(match PageId::from_raw(*found) {
                Some(found) => found.to_string(),
                None => format!("{found:#x}"),
            }),
        ),
        PageError::Format { error, .. } => match error.problem {
            Problem::ChecksumMismatch { .. } => ("checksum".to_string(), None),
            _ => (error.field.to_string(), None),
        },
        _ => (e.to_string(), None),
    };
    Event::PageChecksumFailed {
        file: data_file::file_name(id.class()),
        page: id.to_string(),
        offset: id.offset().unwrap_or(0),
        problem,
        found,
    }
}

impl PageStore {
    /// Opens the page store of `storage`'s directory: creates or checks `crossdb.dwb`, opens the quarantine log, then
    /// runs recovery. With `telemetry`, the page metrics are added to its registry and the quarantine log reports a
    /// torn tail to it. With `log`, every write keeps the WAL rule through it; without one, only pages whose LSN is 0
    /// can be written (DB 16 decision 25).
    pub fn open(
        storage: Storage,
        telemetry: Option<&Arc<Telemetry>>,
        log: Option<Arc<dyn LogFlush>>,
    ) -> Result<(PageStore, Recovery), PageError> {
        let (file, size) = if exists(&storage, doublewrite::FILE_NAME)? {
            let file = storage.open_file(doublewrite::FILE_NAME, &options())?;
            let mut header = vec![0u8; RING_AT as usize];
            file.read_exact_at(&mut header, 0)?;
            let size = doublewrite::decode_header(&header).map_err(format_err)?;
            (file, size)
        } else {
            let ring = doublewrite::DEFAULT_RING;
            let header = doublewrite::encode_header(ring);
            let file = create(&storage, doublewrite::FILE_NAME, &header, RING_AT + ring)?;
            (file, ring)
        };
        let quarantine = QuarantineLog::open(storage.dir(), telemetry.map(|t| &**t))
            .map_err(PageError::QuarantineLog)?;
        let stats = Arc::new(Stats {
            allocated: std::array::from_fn(|_| AtomicU64::new(0)),
            writes: std::array::from_fn(|_| AtomicU64::new(0)),
        });
        // The gauge counts every data file from the start, not only the ones read or written since open.
        for class in MIN_CLASS..=MAX_CLASS {
            match std::fs::metadata(storage.dir().join(data_file::file_name(class))) {
                Ok(m) => {
                    let pages = m.len().saturating_sub(FIRST_PAGE_AT) >> class;
                    stats.allocated[Stats::slot(class)].store(pages, Ordering::Relaxed);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        if let Some(t) = telemetry {
            let stats = Arc::clone(&stats);
            t.metrics().add_source(move |out| stats.points(out));
        }
        let store = PageStore {
            storage,
            telemetry: telemetry.cloned(),
            files: Mutex::new(BTreeMap::new()),
            ring: Mutex::new(Ring {
                file,
                size,
                next_at: 0,
                next_sequence: 1,
            }),
            quarantine: Mutex::new(quarantine),
            stats,
            log,
        };
        let recovery = store.recover()?;
        Ok((store, recovery))
    }

    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    fn emit(&self, event: Event) {
        self.storage.events().emit(&event);
    }

    fn now(&self) -> u64 {
        match &self.telemetry {
            Some(t) => t.now(),
            None => std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos() as u64),
        }
    }

    /// Scans the ring for intact batches (the caller holds its lock).
    fn scan(ring: &Ring) -> Result<Scan, PageError> {
        let file_len = ring.file.len()?;
        let file = &ring.file;
        doublewrite::scan(ring.size, &mut |at, buf: &mut [u8]| {
            let pos = RING_AT + at;
            // A ring that was never fully written reads as zeros past the file's end.
            let have = file_len.saturating_sub(pos).min(buf.len() as u64) as usize;
            buf[have..].fill(0);
            if have > 0 {
                file.read_exact_at(&mut buf[..have], pos)?;
            }
            Ok(())
        })
    }

    fn recover(&self) -> Result<Recovery, PageError> {
        let mut ring = self.ring.lock().expect("ring lock");
        let scan = Self::scan(&ring)?;
        if let Some((seq, end)) = scan.tail() {
            ring.next_sequence = seq + 1;
            ring.next_at = end;
        }
        drop(ring);
        let mut recovery = Recovery {
            batches: scan.batches.len(),
            ..Recovery::default()
        };
        let mut touched = BTreeSet::new();
        for (id, image) in &scan.images {
            match self.read_in_place(*id) {
                Ok(_) => recovery.intact += 1,
                Err(PageError::Io(e)) => return Err(PageError::Io(e)),
                Err(e) => {
                    if is_damage(&e) {
                        self.emit(checksum_failed(*id, &e));
                    }
                    self.repair(*id, image)?;
                    touched.insert(id.class());
                    recovery.repaired.push(*id);
                }
            }
        }
        self.flush(&touched)?;
        for id in &recovery.repaired {
            self.emit(Event::PageTornRepaired {
                file: data_file::file_name(id.class()),
                page: id.to_string(),
                sequence: scan.images[id].sequence,
            });
        }
        Ok(recovery)
    }

    /// The data file of size class `class`, created with its header on first use.
    fn with_file<T>(
        &self,
        class: u8,
        f: impl FnOnce(&DurableFile) -> Result<T, PageError>,
    ) -> Result<T, PageError> {
        let mut files = self.files.lock().expect("files lock");
        if let std::collections::btree_map::Entry::Vacant(slot) = files.entry(class) {
            let name = data_file::file_name(class);
            let file = if exists(&self.storage, &name)? {
                let file = self.storage.open_file(&name, &options())?;
                let mut header = vec![0u8; FIRST_PAGE_AT as usize];
                file.read_exact_at(&mut header, 0)?;
                data_file::decode_header(&header, class).map_err(format_err)?;
                file
            } else {
                let header = data_file::encode_header(class);
                create(&self.storage, &name, &header, header.len() as u64)?
            };
            let pages = file.len()?.saturating_sub(FIRST_PAGE_AT) >> class;
            self.stats.allocated[Stats::slot(class)].fetch_max(pages, Ordering::Relaxed);
            slot.insert(file);
        }
        f(&files[&class])
    }

    fn is_quarantined(&self, id: PageId) -> bool {
        self.quarantine
            .lock()
            .expect("quarantine lock")
            .is_quarantined(&data_file::file_name(id.class()), id.index())
    }

    /// Reads page `id` and checks its common header. Page types check their own bodies (for example
    /// [`crate::RowPage::open`]).
    ///
    /// A page that fails its checksum or ID check is repaired from the doublewrite file when it holds an image of
    /// the page, and the repaired page is returned. Otherwise the page is quarantined and the check's error
    /// returned; later reads return [`PageError::Quarantined`] without reading the disk.
    pub fn read(&self, id: PageId) -> Result<Vec<u8>, PageError> {
        if self.is_quarantined(id) {
            return Err(PageError::Quarantined { page: id });
        }
        match self.read_in_place(id) {
            Err(e) if is_damage(&e) => self.repair_or_quarantine(id, e),
            other => other,
        }
    }

    /// The bytes of page `id` in place, checked, with no repair.
    fn read_in_place(&self, id: PageId) -> Result<Vec<u8>, PageError> {
        let at = id.offset().ok_or(PageError::BadId { raw: id.raw() })?;
        let mut page = vec![0u8; id.size()];
        self.with_file(id.class(), |file| {
            if file.len()? < at + id.size() as u64 {
                return Err(PageError::NeverWritten { page: id });
            }
            file.read_exact_at(&mut page, at)?;
            Ok(())
        })?;
        read_header(&page, id, at)?;
        Ok(page)
    }

    /// Rewrites page `id` in place from `image` (not flushed), after reporting it as torn.
    fn repair(&self, id: PageId, image: &Image) -> Result<(), PageError> {
        self.emit(Event::PageTornDetected {
            file: data_file::file_name(id.class()),
            page: id.to_string(),
            offset: id.offset().unwrap_or(0),
            sequence: image.sequence,
        });
        self.write_in_place(id, &image.bytes)
    }

    fn repair_or_quarantine(&self, id: PageId, error: PageError) -> Result<Vec<u8>, PageError> {
        // Writes hold the ring's lock until their pages are flushed in place, so with it held no write of this page
        // is half done: the page in place is either damaged or was just fixed by a write that finished.
        let ring = self.ring.lock().expect("ring lock");
        match self.read_in_place(id) {
            Err(e) if is_damage(&e) => {}
            other => return other,
        }
        self.emit(checksum_failed(id, &error));
        let scan = Self::scan(&ring)?;
        if let Some(image) = scan.images.get(&id) {
            self.repair(id, image)?;
            self.with_file(id.class(), |file| Ok(file.sync_data()?))?;
            self.emit(Event::PageTornRepaired {
                file: data_file::file_name(id.class()),
                page: id.to_string(),
                sequence: image.sequence,
            });
            return Ok(image.bytes.clone());
        }
        // The ring's lock is still held, so no write can fix the page before it is quarantined.
        let file = data_file::file_name(id.class());
        let code = error.code();
        let now = self.now();
        self.quarantine
            .lock()
            .expect("quarantine lock")
            .quarantine(&file, id.index(), code, &error.to_string(), now)
            .map_err(PageError::QuarantineLog)?;
        drop(ring);
        self.emit(Event::PageQuarantined {
            file,
            page: id.to_string(),
            code: code.name().to_string(),
        });
        Err(error)
    }

    /// Releases quarantined page `page`, recording `reason` in the quarantine log (decision 24): it can be written
    /// again, and the next read checks it again. Returns a `UnitNotQuarantined` error if it is not quarantined.
    pub fn release(&self, page: PageId, reason: &str) -> Result<(), PageError> {
        let file = data_file::file_name(page.class());
        let now = self.now();
        self.quarantine
            .lock()
            .expect("quarantine lock")
            .release(&file, page.index(), reason, now)
            .map_err(PageError::QuarantineLog)?;
        self.emit(Event::PageReleased {
            file,
            page: page.to_string(),
            reason: reason.to_string(),
        });
        Ok(())
    }

    /// The pages quarantined now, in the order they were quarantined.
    pub fn quarantined(&self) -> Vec<PageId> {
        self.quarantine
            .lock()
            .expect("quarantine lock")
            .quarantined()
            .into_iter()
            .filter_map(|e| PageId::new(data_file::class_of(&e.file)?, e.unit))
            .collect()
    }

    fn write_in_place(&self, id: PageId, page: &[u8]) -> Result<(), PageError> {
        let at = id.offset().ok_or(PageError::BadId { raw: id.raw() })?;
        self.with_file(id.class(), |file| Ok(file.write_all_at(page, at)?))?;
        self.stats.allocated[Stats::slot(id.class())].fetch_max(id.index() + 1, Ordering::Relaxed);
        Ok(())
    }

    fn flush(&self, classes: &BTreeSet<u8>) -> Result<(), PageError> {
        for &class in classes {
            self.with_file(class, |file| Ok(file.sync_data()?))?;
        }
        Ok(())
    }

    /// Checks that each page is a sealed page of a valid ID that is not quarantined, and returns the IDs.
    fn ids(&self, pages: &[&[u8]]) -> Result<Vec<PageId>, PageError> {
        let ids = pages
            .iter()
            .map(|p| {
                let raw = if p.len() >= 32 {
                    crate::header::u64_at(p, 24)
                } else {
                    0
                };
                let id = PageId::from_raw(raw).ok_or(PageError::BadId { raw })?;
                read_header(p, id, 0)?;
                Ok(id)
            })
            .collect::<Result<Vec<_>, PageError>>()?;
        if let Some(&page) = ids.iter().find(|&&id| self.is_quarantined(id)) {
            return Err(PageError::Quarantined { page });
        }
        Ok(ids)
    }

    /// Keeps the WAL rule for `pages` (already checked by [`PageStore::ids`]): flushes the log past the highest page
    /// LSN when it is not yet durable, or refuses a page with an LSN when the store has no log.
    fn keep_wal_rule(&self, ids: &[PageId], pages: &[&[u8]]) -> Result<(), PageError> {
        let Some((id, lsn)) = ids
            .iter()
            .zip(pages)
            .map(|(id, p)| (*id, crate::header::u64_at(p, 16)))
            .max_by_key(|&(_, lsn)| lsn)
        else {
            return Ok(());
        };
        if lsn == 0 {
            return Ok(());
        }
        match &self.log {
            None => Err(PageError::LogMissing { page: id, lsn }),
            Some(log) if lsn >= log.flushed_lsn() => log.flush_past(lsn).map_err(PageError::Log),
            Some(_) => Ok(()),
        }
    }

    /// Appends one batch holding `pages` to the ring and flushes it (step 1). The caller holds the ring's lock until
    /// the pages are flushed in place, so no batch is overwritten (by a wrap or a grow) while its pages may still be
    /// torn.
    fn write_batch(
        &self,
        ring: &mut Ring,
        ids: &[PageId],
        pages: &[&[u8]],
    ) -> Result<(), PageError> {
        let len = doublewrite::batch_len(pages);
        let mut batch = vec![0u8; len as usize];
        if len > ring.size {
            // A batch larger than the ring grows it first: a new, empty ring replaces the old one. Every earlier
            // batch's pages are already flushed in place, so nothing in the old ring is needed any more.
            let size = len.next_multiple_of(BLOCK);
            let header = doublewrite::encode_header(size);
            ring.file = create(
                &self.storage,
                doublewrite::FILE_NAME,
                &header,
                RING_AT + size,
            )?;
            ring.size = size;
            ring.next_at = 0;
        }
        if ring.next_at + len > ring.size {
            ring.next_at = 0;
        }
        doublewrite::encode_batch(&mut batch, ring.next_sequence, ids, pages);
        ring.file.write_all_at(&batch, RING_AT + ring.next_at)?;
        ring.file.sync_data()?;
        ring.next_at += len;
        ring.next_sequence += 1;
        Ok(())
    }

    /// Writes `pages`, each a sealed page whose header names its ID, through the doublewrite file: a crash at any
    /// point leaves every page either intact or repairable on the next open. A quarantined page is refused with
    /// [`PageError::Quarantined`], and then nothing is written. The WAL rule is kept first: the log is flushed past the
    /// pages' highest LSN, or, with no log, a page whose LSN is not 0 is refused with [`PageError::LogMissing`].
    pub fn write(&self, pages: &[&[u8]]) -> Result<(), PageError> {
        if pages.is_empty() {
            return Ok(());
        }
        let mut ring = self.ring.lock().expect("ring lock");
        let ids = self.ids(pages)?;
        self.keep_wal_rule(&ids, pages)?;
        self.write_batch(&mut ring, &ids, pages)?;
        let mut touched = BTreeSet::new();
        for (id, page) in ids.iter().zip(pages) {
            self.write_in_place(*id, page)?;
            touched.insert(id.class());
        }
        self.flush(&touched)?;
        for id in &ids {
            self.stats.writes[Stats::slot(id.class())].fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Fault injection: writes `pages` to the doublewrite file as [`PageStore::write`] does, then only the first
    /// `cut` bytes of the first page in place, flushed, as a crash during the in-place write would leave it. The
    /// other pages are not written in place.
    #[cfg(feature = "fault-injection")]
    pub fn write_torn(&self, pages: &[&[u8]], cut: usize) -> Result<(), PageError> {
        let mut ring = self.ring.lock().expect("ring lock");
        let ids = self.ids(pages)?;
        self.keep_wal_rule(&ids, pages)?;
        self.write_batch(&mut ring, &ids, pages)?;
        let id = ids[0];
        let at = id.offset().ok_or(PageError::BadId { raw: id.raw() })?;
        self.with_file(id.class(), |file| {
            file.write_all_at(&pages[0][..cut], at)?;
            Ok(file.sync_data()?)
        })
    }
}
