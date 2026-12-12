//! [`Mvcc`]: the version store (DB 28 decisions 7 to 13 and 15): row undo chains, inline GC, the background pruner
//! and the size alert, behind crossdb-recovery's [`VersionStore`] hook.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossdb_diag::Telemetry;
use crossdb_io::Storage;
use crossdb_page::PageId;
use crossdb_recovery::{Name, VersionStore};
use crossdb_sys::events::Event;

use crate::record::{VersionRecord, encoded_len};
use crate::stats::Stats;

/// How the version store runs.
#[derive(Debug, Clone)]
pub struct MvccOptions {
    /// A page gets a page copy instead of row undo when one commit's records for it would pass this share of the
    /// page's size, in percent (decision 11). Default 50.
    pub copy_percent: u8,
    /// The size alert's byte limit over row undo and page copies (decision 10). Default 32 MiB, 25% of the buffer
    /// pool's default 128 MiB budget; the engine sets it from its pool's budget.
    pub alert_bytes: u64,
    /// A chain longer than this wakes the pruner (decision 12). Default 8.
    pub prune_chain: usize,
    /// How often the pruner wakes without a signal (decision 12). Default 1 second.
    pub prune_every: Duration,
}

impl Default for MvccOptions {
    fn default() -> MvccOptions {
        MvccOptions {
            copy_percent: 50,
            alert_bytes: 32 << 20,
            prune_chain: 8,
            prune_every: Duration::from_secs(1),
        }
    }
}

/// One row version in a chain: the tuple a slot held, or the value a node held for a key, just before commit `seq`
/// (or `None`: no live tuple, or no entry). `len` is its `version-record/2` length.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Version {
    seq: u64,
    before: Option<Vec<u8>>,
    len: u64,
}

impl Version {
    fn len(&self) -> u64 {
        self.len
    }
}

#[derive(Default)]
struct Inner {
    /// Per page, per slot or key, its versions, oldest commit first.
    chains: BTreeMap<PageId, BTreeMap<Name, Vec<Version>>>,
    versions: u64,
    bytes: u64,
    copy_bytes: u64,
    /// The pinned sequence numbers, each with when the store first saw it pinned.
    pins: BTreeMap<u64, Instant>,
    current: u64,
    alerted: bool,
    prune_wanted: bool,
    stop: bool,
}

/// What a prune or a collection freed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Freed {
    pub versions: u64,
    pub bytes: u64,
}

/// What the store holds now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StoreStats {
    /// Row versions held.
    pub versions: u64,
    /// Their bytes, as `version-record/2`.
    pub undo_bytes: u64,
    /// The bytes of the page cache's page copies.
    pub copy_bytes: u64,
    /// The longest chain.
    pub longest_chain: usize,
}

/// The version store. Create it with [`Mvcc::new`], give it to the page cache with `PageCache::set_versions`, and
/// start its pruner with [`Mvcc::start_pruner`].
pub struct Mvcc {
    inner: Mutex<Inner>,
    wake: Condvar,
    options: MvccOptions,
    storage: Option<Storage>,
    stats: Option<Stats>,
    pruner: Mutex<Option<JoinHandle<()>>>,
    running: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Removes from `chain` every version no pin in `pins` can need: version `j` serves the pins in
/// `[seq of version j-1, seq of version j)` (from 0 for the oldest). Returns what it removed.
fn prune_chain(chain: &mut Vec<Version>, pins: &[u64]) -> Freed {
    let mut freed = Freed::default();
    let mut lo = 0u64;
    chain.retain(|v| {
        let keep = pins.iter().any(|p| *p >= lo && *p < v.seq);
        lo = v.seq;
        if !keep {
            freed.versions += 1;
            freed.bytes += v.len();
        }
        keep
    });
    freed
}

impl Mvcc {
    /// A version store. With `storage`, its events go to the storage's event sink; with `telemetry`, its metrics go
    /// to the hub's registry (decision 18).
    pub fn new(
        options: MvccOptions,
        storage: Option<Storage>,
        telemetry: Option<&Arc<Telemetry>>,
    ) -> Mvcc {
        Mvcc {
            inner: Mutex::new(Inner::default()),
            wake: Condvar::new(),
            options,
            storage,
            stats: telemetry.map(|t| Stats::new(t)),
            pruner: Mutex::new(None),
            running: AtomicBool::new(false),
        }
    }

    pub fn options(&self) -> &MvccOptions {
        &self.options
    }

    fn emit(&self, e: &Event) {
        if let Some(s) = &self.storage {
            s.events().emit(e);
        }
    }

    /// What the store holds now.
    pub fn stats(&self) -> StoreStats {
        let inner = lock(&self.inner);
        StoreStats {
            versions: inner.versions,
            undo_bytes: inner.bytes,
            copy_bytes: inner.copy_bytes,
            longest_chain: inner
                .chains
                .values()
                .flat_map(|slots| slots.values().map(Vec::len))
                .max()
                .unwrap_or(0),
        }
    }

    /// The versions of `name` on `page`, oldest first: each the replacing commit and the tuple or value it held.
    pub fn chain(&self, page: PageId, name: &Name) -> Vec<(u64, Option<Vec<u8>>)> {
        lock(&self.inner)
            .chains
            .get(&page)
            .and_then(|slots| slots.get(name))
            .map(|c| c.iter().map(|v| (v.seq, v.before.clone())).collect())
            .unwrap_or_default()
    }

    /// Every version the store holds, as `version-record/2` records, ordered by page, name and commit.
    pub fn records(&self) -> Vec<VersionRecord> {
        let inner = lock(&self.inner);
        let mut out = Vec::new();
        for (page, slots) in &inner.chains {
            for (name, chain) in slots {
                for v in chain {
                    out.push(VersionRecord {
                        seq: v.seq,
                        page: *page,
                        name: name.clone(),
                        before: v.before.clone(),
                    });
                }
            }
        }
        out
    }

    /// Prunes now: removes every version no pinned snapshot can need, including those between two pins (decision
    /// 12). The background pruner calls it; a test or the demo may call it by hand.
    pub fn prune(&self) -> Freed {
        let mut inner = lock(&self.inner);
        let freed = Self::prune_locked(&mut inner);
        inner.prune_wanted = false;
        self.after_free(&mut inner, freed, false);
        drop(inner);
        if freed.versions > 0 {
            self.emit(&Event::MvccPruned {
                versions: freed.versions,
                bytes: freed.bytes,
            });
        }
        freed
    }

    fn prune_locked(inner: &mut Inner) -> Freed {
        let pins: Vec<u64> = inner.pins.keys().copied().collect();
        let mut freed = Freed::default();
        inner.chains.retain(|_, slots| {
            slots.retain(|_, chain| {
                let f = prune_chain(chain, &pins);
                freed.versions += f.versions;
                freed.bytes += f.bytes;
                !chain.is_empty()
            });
            !slots.is_empty()
        });
        inner.versions -= freed.versions;
        inner.bytes -= freed.bytes;
        freed
    }

    /// Counts what was freed (inline GC or the pruner) and updates the gauges and the alert.
    fn after_free(&self, inner: &mut Inner, freed: Freed, inline: bool) {
        if let Some(s) = &self.stats {
            let (v, b) = if inline {
                (&s.gc_versions, &s.gc_bytes)
            } else {
                (&s.prune_versions, &s.prune_bytes)
            };
            v.add(0, freed.versions);
            b.add(0, freed.bytes);
        }
        self.gauges(inner);
    }

    fn oldest_age(inner: &Inner) -> Duration {
        inner
            .pins
            .values()
            .map(Instant::elapsed)
            .max()
            .unwrap_or_default()
    }

    /// Updates the gauges and checks the size alert: once per crossing of the limit (decision 10).
    fn gauges(&self, inner: &mut Inner) {
        let total = inner.bytes + inner.copy_bytes;
        let age = Self::oldest_age(inner);
        if let Some(s) = &self.stats {
            s.store_bytes.set(total as i64);
            s.oldest_age.set(age.as_millis() as i64);
        }
        if total > self.options.alert_bytes {
            if !inner.alerted {
                inner.alerted = true;
                if let Some(s) = &self.stats {
                    s.store_large.add(0, 1);
                }
                self.emit(&Event::TxnVersionStoreLarge {
                    bytes: total,
                    limit: self.options.alert_bytes,
                    oldest_age_ms: age.as_millis() as u64,
                });
            }
        } else {
            inner.alerted = false;
        }
    }

    /// Starts the background pruner (decision 12): it prunes when a chain passes [`MvccOptions::prune_chain`] and
    /// every [`MvccOptions::prune_every`]. Does nothing when it already runs.
    pub fn start_pruner(self: &Arc<Self>) -> std::io::Result<()> {
        let mut slot = lock(&self.pruner);
        if slot.is_some() {
            return Ok(());
        }
        lock(&self.inner).stop = false;
        let weak: Weak<Mvcc> = Arc::downgrade(self);
        let every = self.options.prune_every;
        let handle = std::thread::Builder::new()
            .name("crossdb-mvcc-pruner".into())
            .spawn(move || {
                loop {
                    let Some(m) = weak.upgrade() else { return };
                    {
                        let inner = lock(&m.inner);
                        let (inner, _) = m
                            .wake
                            .wait_timeout_while(inner, every, |i| !i.prune_wanted && !i.stop)
                            .unwrap_or_else(|p| p.into_inner());
                        if inner.stop {
                            return;
                        }
                    }
                    m.prune();
                }
            })?;
        *slot = Some(handle);
        self.running.store(true, Ordering::Release);
        Ok(())
    }

    /// Stops and joins the background pruner. Does nothing when it does not run.
    pub fn stop_pruner(&self) {
        let handle = lock(&self.pruner).take();
        if let Some(h) = handle {
            lock(&self.inner).stop = true;
            self.wake.notify_all();
            // The pruner holds a reference while it waits and prunes, so the last reference can drop on its own
            // thread; it must not join itself then.
            if h.thread().id() != std::thread::current().id() {
                let _ = h.join();
            }
        }
        self.running.store(false, Ordering::Release);
    }

    /// Whether the background pruner runs.
    pub fn pruner_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }
}

impl Drop for Mvcc {
    fn drop(&mut self) {
        self.stop_pruner();
    }
}

impl VersionStore for Mvcc {
    fn record_len(&self, name: &Name, before: Option<&[u8]>) -> usize {
        encoded_len(name, before)
    }

    fn copy_threshold(&self, page_size: usize) -> usize {
        page_size * usize::from(self.options.copy_percent) / 100
    }

    fn keep(&self, seq: u64, page: PageId, records: &[(Name, Option<&[u8]>)]) {
        let mut inner = lock(&self.inner);
        let mut longest = 0;
        let mut added = 0u64;
        for (name, before) in records {
            let v = Version {
                seq,
                before: before.map(<[u8]>::to_vec),
                len: encoded_len(name, *before) as u64,
            };
            added += v.len();
            let chain = inner
                .chains
                .entry(page)
                .or_default()
                .entry(name.clone())
                .or_default();
            chain.push(v);
            longest = longest.max(chain.len());
            if let Some(s) = &self.stats {
                s.chain_length.record(0, chain.len() as u64);
            }
        }
        inner.versions += records.len() as u64;
        inner.bytes += added;
        if longest > self.options.prune_chain {
            inner.prune_wanted = true;
            self.wake.notify_all();
        }
        self.gauges(&mut inner);
    }

    fn chained(&self, page: PageId, name: &Name) -> bool {
        lock(&self.inner)
            .chains
            .get(&page)
            .is_some_and(|s| s.contains_key(name))
    }

    fn has_page(&self, page: PageId) -> bool {
        lock(&self.inner).chains.contains_key(&page)
    }

    fn before(&self, page: PageId, name: &Name, n: u64, end: u64) -> Option<Option<Vec<u8>>> {
        lock(&self.inner)
            .chains
            .get(&page)?
            .get(name)?
            .iter()
            .find(|v| v.seq > n && v.seq < end)
            .map(|v| v.before.clone())
    }

    fn before_all(&self, page: PageId, n: u64, end: u64) -> Vec<(Name, Option<Vec<u8>>)> {
        let inner = lock(&self.inner);
        let Some(slots) = inner.chains.get(&page) else {
            return Vec::new();
        };
        slots
            .iter()
            .filter_map(|(slot, chain)| {
                chain
                    .iter()
                    .find(|v| v.seq > n && v.seq < end)
                    .map(|v| (slot.clone(), v.before.clone()))
            })
            .collect()
    }

    fn collect(&self, pins: &[u64], current: u64) {
        let mut inner = lock(&self.inner);
        let now = Instant::now();
        let old = std::mem::take(&mut inner.pins);
        inner.pins = pins
            .iter()
            .map(|p| (*p, old.get(p).copied().unwrap_or(now)))
            .collect();
        inner.current = current;
        let oldest = pins.first().copied().unwrap_or(current);
        let mut freed = Freed::default();
        inner.chains.retain(|_, slots| {
            slots.retain(|_, chain| {
                chain.retain(|v| {
                    let keep = v.seq > oldest;
                    if !keep {
                        freed.versions += 1;
                        freed.bytes += v.len();
                    }
                    keep
                });
                !chain.is_empty()
            });
            !slots.is_empty()
        });
        inner.versions -= freed.versions;
        inner.bytes -= freed.bytes;
        self.after_free(&mut inner, freed, true);
    }

    fn page_copies(&self, bytes: u64) {
        let mut inner = lock(&self.inner);
        inner.copy_bytes = bytes;
        self.gauges(&mut inner);
    }

    fn chose(&self, page_copy: bool) {
        if let Some(s) = &self.stats {
            if page_copy {
                s.page_copies.add(0, 1);
            } else {
                s.row_undo.add(0, 1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(seq: u64) -> Version {
        Version {
            seq,
            before: None,
            len: 29,
        }
    }

    #[test]
    fn pruning_keeps_exactly_the_versions_some_pin_reads() {
        // Versions replaced by commits 3, 5, 9 and 12: version 3 serves pins 0..3, 5 serves 3..5, 9 serves 5..9 and
        // 12 serves 9..12.
        let mut c = vec![v(3), v(5), v(9), v(12)];
        let f = prune_chain(&mut c, &[4, 10]);
        assert_eq!(c, vec![v(5), v(12)]);
        assert_eq!(f.versions, 2);
        let mut c = vec![v(3), v(5)];
        prune_chain(&mut c, &[]);
        assert!(c.is_empty());
    }
}
