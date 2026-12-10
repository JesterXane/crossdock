//! [`PageStore`]: reads and writes pages in a data directory's data files, through its doublewrite file
//! (wiki: CrossDB-Storage-Format, "The doublewrite file").
//!
//! Writing a set of pages:
//! 1. append one batch holding their images to the ring of `crossdb.dwb`, and flush it;
//! 2. write each page in place in its data file, and flush the data files.
//!
//! Opening runs recovery before any page is read: every page in an intact batch whose in-place copy fails its checks
//! is restored from the newest image of it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use crossdb_io::{DurableFile, Storage};
use crossdb_sys::{Create, FileIo, OpenOptions};

use crate::data_file;
use crate::doublewrite::{self, BLOCK, RING_AT};
use crate::error::PageError;
use crate::header::{PageId, read_header};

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

/// The pages of one data directory. Writes are serialized, each from its batch to its last flush; reads run alongside
/// them.
pub struct PageStore {
    storage: Storage,
    files: Mutex<BTreeMap<u8, DurableFile>>,
    ring: Mutex<Ring>,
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

impl PageStore {
    /// Opens the page store of `storage`'s directory: creates or checks `crossdb.dwb`, then runs recovery.
    pub fn open(storage: Storage) -> Result<(PageStore, Recovery), PageError> {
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
        let store = PageStore {
            storage,
            files: Mutex::new(BTreeMap::new()),
            ring: Mutex::new(Ring {
                file,
                size,
                next_at: 0,
                next_sequence: 1,
            }),
        };
        let recovery = store.recover()?;
        Ok((store, recovery))
    }

    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    fn recover(&self) -> Result<Recovery, PageError> {
        let mut ring = self.ring.lock().expect("ring lock");
        let size = ring.size;
        let file_len = ring.file.len()?;
        let scan = {
            let file = &ring.file;
            doublewrite::scan(size, &mut |at, buf: &mut [u8]| {
                let pos = RING_AT + at;
                // A ring that was never fully written reads as zeros past the file's end.
                let have = file_len.saturating_sub(pos).min(buf.len() as u64) as usize;
                buf[have..].fill(0);
                if have > 0 {
                    file.read_exact_at(&mut buf[..have], pos)?;
                }
                Ok(())
            })?
        };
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
            match self.read(*id) {
                Ok(_) => recovery.intact += 1,
                Err(PageError::Io(e)) => return Err(PageError::Io(e)),
                Err(_) => {
                    self.write_in_place(*id, image)?;
                    touched.insert(id.class());
                    recovery.repaired.push(*id);
                }
            }
        }
        self.flush(&touched)?;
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
                let mut header = vec![0u8; crate::header::FIRST_PAGE_AT as usize];
                file.read_exact_at(&mut header, 0)?;
                data_file::decode_header(&header, class).map_err(format_err)?;
                file
            } else {
                let header = data_file::encode_header(class);
                create(&self.storage, &name, &header, header.len() as u64)?
            };
            slot.insert(file);
        }
        f(&files[&class])
    }

    /// Reads page `id` and checks its common header. Page types check their own bodies (for example
    /// [`crate::RowPage::open`]).
    pub fn read(&self, id: PageId) -> Result<Vec<u8>, PageError> {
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

    fn write_in_place(&self, id: PageId, page: &[u8]) -> Result<(), PageError> {
        let at = id.offset().ok_or(PageError::BadId { raw: id.raw() })?;
        self.with_file(id.class(), |file| Ok(file.write_all_at(page, at)?))
    }

    fn flush(&self, classes: &BTreeSet<u8>) -> Result<(), PageError> {
        for &class in classes {
            self.with_file(class, |file| Ok(file.sync_data()?))?;
        }
        Ok(())
    }

    /// Checks that each page is a sealed page of a valid ID, and returns the IDs.
    fn ids(pages: &[&[u8]]) -> Result<Vec<PageId>, PageError> {
        pages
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
            .collect()
    }

    /// Appends one batch holding `pages` to the ring and flushes it (step 1). Returns the page IDs. The caller holds
    /// the ring's lock until the pages are flushed in place, so no batch is overwritten (by a wrap or a grow) while
    /// its pages may still be torn.
    fn write_batch(&self, ring: &mut Ring, pages: &[&[u8]]) -> Result<Vec<PageId>, PageError> {
        let ids = Self::ids(pages)?;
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
        doublewrite::encode_batch(&mut batch, ring.next_sequence, &ids, pages);
        ring.file.write_all_at(&batch, RING_AT + ring.next_at)?;
        ring.file.sync_data()?;
        ring.next_at += len;
        ring.next_sequence += 1;
        Ok(ids)
    }

    /// Writes `pages`, each a sealed page whose header names its ID, through the doublewrite file: a crash at any
    /// point leaves every page either intact or repairable on the next open.
    pub fn write(&self, pages: &[&[u8]]) -> Result<(), PageError> {
        if pages.is_empty() {
            return Ok(());
        }
        let mut ring = self.ring.lock().expect("ring lock");
        let ids = self.write_batch(&mut ring, pages)?;
        let mut touched = BTreeSet::new();
        for (id, page) in ids.iter().zip(pages) {
            self.write_in_place(*id, page)?;
            touched.insert(id.class());
        }
        self.flush(&touched)
    }

    /// Fault injection: writes `pages` to the doublewrite file as [`PageStore::write`] does, then only the first
    /// `cut` bytes of the first page in place, flushed, as a crash during the in-place write would leave it. The
    /// other pages are not written in place.
    #[cfg(feature = "fault-injection")]
    pub fn write_torn(&self, pages: &[&[u8]], cut: usize) -> Result<(), PageError> {
        let mut ring = self.ring.lock().expect("ring lock");
        let ids = self.write_batch(&mut ring, pages)?;
        let id = ids[0];
        let at = id.offset().ok_or(PageError::BadId { raw: id.raw() })?;
        self.with_file(id.class(), |file| {
            file.write_all_at(&pages[0][..cut], at)?;
            Ok(file.sync_data()?)
        })
    }
}
