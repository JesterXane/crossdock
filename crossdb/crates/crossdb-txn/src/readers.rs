//! The live read transactions and their age limit.
//!
//! Every read transaction registers here when it begins, and gets a [`ReaderPin`]. The storage layer asks
//! [`ReaderRegistry::oldest`] for the oldest snapshot it must still keep. A read transaction older than the age limit is
//! released: its next [`ReaderPin::check`] fails with [`TxnError::SnapshotTooOld`], and `oldest` stops counting it at the
//! same moment, so one forgotten reader cannot hold old data forever (DB 28a decision 5, the user, 2026-12-09).
//!
//! The age limit is a constructor argument with no default until the user picks one.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::TxnError;

/// The live read transactions.
#[derive(Debug)]
pub struct ReaderRegistry {
    age_limit: Duration,
    /// Ticket to start time. Tickets are issued under the lock in start order, so the first entry is the oldest.
    live: Mutex<Live>,
}

#[derive(Debug, Default)]
struct Live {
    next: u64,
    readers: BTreeMap<u64, Instant>,
}

/// One registered read transaction. Dropping it unregisters it.
#[derive(Debug)]
pub struct ReaderPin {
    registry: Arc<ReaderRegistry>,
    ticket: u64,
    started: Instant,
}

/// Whether a reader that started at `started` is past `limit` at `now`. A reader exactly at the limit is still live.
fn expired(started: Instant, now: Instant, limit: Duration) -> bool {
    now.saturating_duration_since(started) > limit
}

impl ReaderRegistry {
    /// A registry whose readers expire once older than `age_limit`.
    pub fn new(age_limit: Duration) -> Arc<ReaderRegistry> {
        Arc::new(ReaderRegistry {
            age_limit,
            live: Mutex::new(Live::default()),
        })
    }

    pub fn age_limit(&self) -> Duration {
        self.age_limit
    }

    /// Registers a read transaction that starts now.
    pub fn register(self: &Arc<Self>) -> ReaderPin {
        let mut live = self.lock();
        let ticket = live.next;
        live.next += 1;
        // Read the clock under the lock, so start times rise with tickets.
        let started = Instant::now();
        live.readers.insert(ticket, started);
        ReaderPin {
            registry: Arc::clone(self),
            ticket,
            started,
        }
    }

    /// The start of the oldest reader still within the age limit, or `None` when there is none. Readers past the limit
    /// are released here.
    pub fn oldest(&self) -> Option<Instant> {
        let now = Instant::now();
        let mut live = self.lock();
        while let Some((&ticket, &started)) = live.readers.first_key_value() {
            if !expired(started, now, self.age_limit) {
                return Some(started);
            }
            live.readers.remove(&ticket);
        }
        None
    }

    /// The number of registered readers, including any past the limit that no call has released yet.
    pub fn len(&self) -> usize {
        self.lock().readers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The lock. No code panics while holding it, so a poisoned lock still holds consistent state.
    fn lock(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl ReaderPin {
    /// When the read transaction started.
    pub fn started(&self) -> Instant {
        self.started
    }

    /// Checks the pin before a read. Fails with [`TxnError::SnapshotTooOld`] once the reader is past the age limit, or
    /// was already released by [`ReaderRegistry::oldest`]; the pin is released and every later check fails too.
    pub fn check(&self) -> Result<(), TxnError> {
        let mut live = self.registry.lock();
        if !live.readers.contains_key(&self.ticket) {
            return Err(TxnError::SnapshotTooOld);
        }
        if expired(self.started, Instant::now(), self.registry.age_limit) {
            live.readers.remove(&self.ticket);
            return Err(TxnError::SnapshotTooOld);
        }
        Ok(())
    }
}

impl Drop for ReaderPin {
    fn drop(&mut self) {
        self.registry.lock().readers.remove(&self.ticket);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    const LONG: Duration = Duration::from_secs(3600);
    const SHORT: Duration = Duration::from_millis(50);

    #[test]
    fn an_empty_registry_has_no_oldest_reader() {
        let r = ReaderRegistry::new(LONG);
        assert_eq!(r.oldest(), None);
        assert!(r.is_empty());
    }

    #[test]
    fn oldest_is_the_first_live_reader_and_moves_when_it_drops() {
        let r = ReaderRegistry::new(LONG);
        let a = r.register();
        let b = r.register();
        assert!(b.started() >= a.started());
        assert_eq!(r.oldest(), Some(a.started()));
        drop(a);
        assert_eq!(r.oldest(), Some(b.started()));
        drop(b);
        assert_eq!(r.oldest(), None);
    }

    #[test]
    fn a_young_reader_passes_its_check() {
        let r = ReaderRegistry::new(LONG);
        let a = r.register();
        assert_eq!(a.check(), Ok(()));
        assert_eq!(a.check(), Ok(()));
    }

    #[test]
    fn a_reader_past_the_limit_fails_and_is_released() {
        let r = ReaderRegistry::new(SHORT);
        let a = r.register();
        thread::sleep(SHORT * 2);
        assert_eq!(a.check(), Err(TxnError::SnapshotTooOld));
        assert!(r.is_empty(), "the pin is released at the failed check");
        assert_eq!(
            a.check(),
            Err(TxnError::SnapshotTooOld),
            "later checks keep failing"
        );
        assert_eq!(r.oldest(), None);
    }

    #[test]
    fn oldest_skips_and_releases_expired_readers() {
        let r = ReaderRegistry::new(SHORT);
        let old = r.register();
        thread::sleep(SHORT * 2);
        let young = r.register();
        assert_eq!(
            r.oldest(),
            Some(young.started()),
            "storage stops keeping the expired snapshot at once"
        );
        assert_eq!(r.len(), 1);
        assert_eq!(
            old.check(),
            Err(TxnError::SnapshotTooOld),
            "the expired reader fails its next read"
        );
        assert_eq!(young.check(), Ok(()));
    }

    #[test]
    fn dropping_an_expired_pin_is_harmless() {
        let r = ReaderRegistry::new(SHORT);
        let a = r.register();
        thread::sleep(SHORT * 2);
        assert_eq!(r.oldest(), None);
        drop(a);
        assert!(r.is_empty());
    }

    #[test]
    fn the_limit_is_exclusive() {
        let t = Instant::now();
        assert!(!expired(t, t + SHORT, SHORT));
        assert!(expired(t, t + SHORT + Duration::from_nanos(1), SHORT));
        // A clock reading before the start (not possible with Instant, but saturating) is never expired.
        assert!(!expired(t + SHORT, t, SHORT));
    }

    #[test]
    fn readers_register_from_many_threads() {
        let r = ReaderRegistry::new(LONG);
        let pins: Vec<ReaderPin> = thread::scope(|s| {
            let handles: Vec<_> = (0..8).map(|_| s.spawn(|| r.register())).collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(r.len(), 8);
        let earliest = pins.iter().map(ReaderPin::started).min().unwrap();
        assert_eq!(r.oldest(), Some(earliest));
        drop(pins);
        assert!(r.is_empty());
    }
}
