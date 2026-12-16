//! A registry node's state machine (wiki ARCH-Registry-Format, "A node"): writes, overrides, replication, startup,
//! eviction, self-preservation and deltas. Sans-IO: every call takes the time in milliseconds on the node's clock, and
//! the caller sends the forwards and runs [`Node::due`] on time.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use arch_topology::Timings;
use crossdb_prims::rng::Xoshiro256StarStar;

use crate::digest;
use crate::model::{ErrorCode, Instance, Override, Uuid};

/// A call a node accepts, from a client or forwarded by a peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Register(Instance),
    Renew {
        id: String,
        incarnation: Uuid,
        revision: u64,
    },
    Cancel {
        id: String,
        incarnation: Uuid,
    },
    /// `stamp` is `None` from an admin; a forwarding node sends the stamp it assigned.
    SetOverride {
        id: String,
        out_of_service: bool,
        stamp: Option<Override>,
    },
}

/// A node's answer to a write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// Whether the write changed the node's registry.
    pub changed: bool,
    /// The call to forward to every other node: present for an accepted client call, absent for a forwarded one.
    pub forward: Option<Call>,
}

/// Something a node's due work did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Evicted(String),
    SelfPreservation(bool),
}

/// The whole registry and its digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub instances: Vec<Instance>,
    pub digest: u64,
}

/// The changes in the retention window and the digest of the whole registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delta {
    pub changed: Vec<Instance>,
    pub removed: Vec<String>,
    pub digest: u64,
}

/// A node's own state, for the admin view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeStatus {
    pub node: u32,
    pub self_preservation: bool,
    pub expected: u64,
    pub threshold: u64,
    pub last_window_renewals: u64,
    pub syncing: bool,
}

/// One registry node.
#[derive(Debug, Clone)]
pub struct Node {
    timings: Timings,
    index: u32,
    start: u64,
    /// Records without their override, with each lease's end.
    records: BTreeMap<String, (Instance, u64)>,
    /// Overrides by instance id, set or cleared; they outlive the records.
    overrides: BTreeMap<String, Override>,
    /// The greatest override revision seen per id.
    override_revisions: BTreeMap<String, u64>,
    expected: u64,
    window: u64,
    window_count: u64,
    last_full: u64,
    self_preservation: bool,
    changes: VecDeque<(u64, String)>,
    syncing_until: Option<u64>,
    next_threshold: u64,
    next_eviction: u64,
    rng: Xoshiro256StarStar,
}

impl Node {
    /// A node at position `index` in the manifest's `registry` block, started at `now`. `seed` seeds its eviction
    /// shuffle; a running node seeds it from the operating system.
    pub fn new(timings: Timings, index: u32, now: u64, seed: u64) -> Node {
        Node {
            timings,
            index,
            start: now,
            records: BTreeMap::new(),
            overrides: BTreeMap::new(),
            override_revisions: BTreeMap::new(),
            expected: 0,
            window: 0,
            window_count: 0,
            last_full: 0,
            self_preservation: false,
            changes: VecDeque::new(),
            syncing_until: None,
            next_threshold: now + timings.threshold_update_interval,
            next_eviction: now + timings.eviction_interval,
            rng: Xoshiro256StarStar::seed_from_u64(seed),
        }
    }

    /// The node's position.
    pub fn index(&self) -> u32 {
        self.index
    }

    /// The timings it runs with.
    pub fn timings(&self) -> &Timings {
        &self.timings
    }

    /// Startup with a peer's full registry (wiki "Startup"): every record gets a fresh lease.
    /// A record the node already holds (a write that reached it while it synced) is kept if its version is newer.
    /// Fetches are answered again from here on.
    pub fn sync(&mut self, now: u64, snapshot: &Snapshot) {
        for i in &snapshot.instances {
            let mut rec = i.clone();
            if let Some(o) = rec.override_.take() {
                self.take_override(&i.id, o);
            }
            let lease = now + self.timings.expire;
            match self.records.get_mut(&i.id) {
                Some((held, _)) if held.version() > rec.version() => {}
                _ => {
                    self.records.insert(i.id.clone(), (rec, lease));
                }
            }
        }
        self.expected = self.records.len() as u64;
        self.syncing_until = None;
    }

    /// Startup with no peer answering: fetches are refused for `sync-empty-wait`.
    pub fn start_empty(&mut self, now: u64) {
        self.syncing_until = Some(now + self.timings.sync_empty_wait);
    }

    /// Handles a write. `replicated` is true for a call a peer forwarded.
    pub fn handle(&mut self, now: u64, call: Call, replicated: bool) -> Result<Reply, ErrorCode> {
        let changed = match &call {
            Call::Register(i) => self.register(now, i)?,
            Call::Renew {
                id,
                incarnation,
                revision,
            } => self.renew(now, id, *incarnation, *revision)?,
            Call::Cancel { id, incarnation } => self.cancel(now, id, *incarnation)?,
            Call::SetOverride {
                id,
                out_of_service,
                stamp,
            } => {
                let stamp = match stamp {
                    Some(s) if replicated => Override {
                        out_of_service: *out_of_service,
                        ..*s
                    },
                    _ => Override {
                        out_of_service: *out_of_service,
                        revision: self.override_revisions.get(id).copied().unwrap_or(0) + 1,
                        node: self.index,
                    },
                };
                let changed = self.take_override(id, stamp);
                if changed {
                    self.changes.push_back((now, id.clone()));
                }
                return Ok(Reply {
                    changed,
                    forward: (!replicated).then(|| Call::SetOverride {
                        id: id.clone(),
                        out_of_service: *out_of_service,
                        stamp: Some(stamp),
                    }),
                });
            }
        };
        Ok(Reply {
            changed,
            forward: (!replicated).then_some(call),
        })
    }

    fn register(&mut self, now: u64, incoming: &Instance) -> Result<bool, ErrorCode> {
        incoming.validate()?;
        let mut rec = incoming.clone();
        rec.override_ = None;
        let lease = now + self.timings.expire;
        match self.records.get_mut(&rec.id) {
            Some((held, _)) if rec.version() < held.version() => Err(ErrorCode::Superseded),
            Some((held, end)) => {
                *end = lease;
                let changed = *held != rec;
                if changed {
                    *held = rec;
                    self.changes.push_back((now, incoming.id.clone()));
                }
                Ok(changed)
            }
            None => {
                self.records.insert(rec.id.clone(), (rec, lease));
                self.expected += 1;
                self.changes.push_back((now, incoming.id.clone()));
                Ok(true)
            }
        }
    }

    fn renew(
        &mut self,
        now: u64,
        id: &str,
        incarnation: Uuid,
        revision: u64,
    ) -> Result<bool, ErrorCode> {
        let Some((held, end)) = self.records.get_mut(id) else {
            return Err(ErrorCode::NotFound);
        };
        match held.version().cmp(&(incarnation, revision)) {
            std::cmp::Ordering::Less => Err(ErrorCode::NotFound),
            std::cmp::Ordering::Greater => Err(ErrorCode::Superseded),
            std::cmp::Ordering::Equal => {
                *end = now + self.timings.expire;
                self.roll(now);
                self.window_count += 1;
                Ok(false)
            }
        }
    }

    fn cancel(&mut self, now: u64, id: &str, incarnation: Uuid) -> Result<bool, ErrorCode> {
        match self.records.get(id) {
            None => Ok(false),
            Some((held, _)) if held.incarnation > incarnation => Err(ErrorCode::Superseded),
            Some(_) => {
                self.records.remove(id);
                self.expected = self.expected.saturating_sub(1);
                self.changes.push_back((now, id.to_string()));
                Ok(true)
            }
        }
    }

    /// Stores an override if its stamp is greater than the held one's. True when the effective value changed.
    fn take_override(&mut self, id: &str, o: Override) -> bool {
        let rev = self.override_revisions.entry(id.to_string()).or_insert(0);
        *rev = (*rev).max(o.revision);
        match self.overrides.get(id) {
            Some(h) if h.stamp() >= o.stamp() => false,
            held => {
                let was = held.is_some_and(|h| h.out_of_service);
                self.overrides.insert(id.to_string(), o);
                was != o.out_of_service
            }
        }
    }

    /// When a forwarded renewal is answered `not_found`, the record to send that peer as a forwarded register.
    pub fn record(&self, id: &str) -> Option<Instance> {
        self.records.get(id).map(|(i, _)| self.with_override(i))
    }

    fn with_override(&self, i: &Instance) -> Instance {
        let mut out = i.clone();
        out.override_ = self.overrides.get(&i.id).copied();
        out
    }

    /// Moves the renewal windows to the one that holds `now` (wiki "Self-preservation").
    fn roll(&mut self, now: u64) {
        let w = 2 * self.timings.renew;
        let idx = now.saturating_sub(self.start) / w;
        if idx == self.window {
            return;
        }
        self.last_full = if idx == self.window + 1 {
            self.window_count
        } else {
            0
        };
        self.window = idx;
        self.window_count = 0;
    }

    /// The renewals below which self-preservation stops eviction.
    pub fn threshold(&self) -> u64 {
        self.expected * 2 * self.timings.renewal_threshold / 100
    }

    /// Runs the threshold updates and eviction runs due at or before `now`, in time order (a threshold update first at
    /// the same time).
    pub fn due(&mut self, now: u64) -> Vec<Event> {
        let mut events = Vec::new();
        loop {
            if self.next_threshold <= now && self.next_threshold <= self.next_eviction {
                self.expected = self.records.len() as u64;
                self.next_threshold += self.timings.threshold_update_interval;
            } else if self.next_eviction <= now {
                let at = self.next_eviction;
                self.next_eviction += self.timings.eviction_interval;
                self.evict(at, &mut events);
            } else {
                return events;
            }
        }
    }

    fn evict(&mut self, now: u64, events: &mut Vec<Event>) {
        self.roll(now);
        let threshold = self.threshold();
        let on = threshold > 0 && self.last_full < threshold;
        if on != self.self_preservation {
            self.self_preservation = on;
            events.push(Event::SelfPreservation(on));
        }
        if on {
            return;
        }
        let mut expired: Vec<String> = self
            .records
            .iter()
            .filter(|(_, (_, end))| now > *end)
            .map(|(id, _)| id.clone())
            .collect();
        let size = self.records.len() as u64;
        let limit = (size - size * self.timings.renewal_threshold / 100) as usize;
        if expired.len() > limit {
            for i in (1..expired.len()).rev() {
                let j = self.rng.below(i as u64 + 1) as usize;
                expired.swap(i, j);
            }
            expired.truncate(limit);
        }
        for id in expired {
            self.records.remove(&id);
            self.expected = self.expected.saturating_sub(1);
            self.changes.push_back((now, id.clone()));
            events.push(Event::Evicted(id));
        }
    }

    fn syncing(&self, now: u64) -> bool {
        self.syncing_until.is_some_and(|u| now < u)
    }

    fn all(&self) -> Vec<Instance> {
        self.records
            .values()
            .map(|(i, _)| self.with_override(i))
            .collect()
    }

    /// The whole registry.
    pub fn fetch_full(&self, now: u64) -> Result<Snapshot, ErrorCode> {
        if self.syncing(now) {
            return Err(ErrorCode::Syncing);
        }
        let instances = self.all();
        let digest = digest::digest(&instances);
        Ok(Snapshot { instances, digest })
    }

    /// The changes in the last `delta-retention`, and the digest of the whole registry.
    pub fn fetch_delta(&mut self, now: u64) -> Result<Delta, ErrorCode> {
        if self.syncing(now) {
            return Err(ErrorCode::Syncing);
        }
        let floor = now.saturating_sub(self.timings.delta_retention);
        while self.changes.front().is_some_and(|(t, _)| *t < floor) {
            self.changes.pop_front();
        }
        let ids: BTreeSet<&String> = self.changes.iter().map(|(_, id)| id).collect();
        let mut changed = Vec::new();
        let mut removed = Vec::new();
        for id in ids {
            match self.records.get(id) {
                Some((i, _)) => changed.push(self.with_override(i)),
                None => removed.push(id.clone()),
            }
        }
        let digest = digest::digest(&self.all());
        Ok(Delta {
            changed,
            removed,
            digest,
        })
    }

    /// When [`Node::due`] next has work: the earlier of the next threshold update and the next eviction run.
    pub fn next_due(&self) -> u64 {
        self.next_threshold.min(self.next_eviction)
    }

    /// Every record with its override, in id order, even while fetches are refused: for the admin view and the
    /// store.
    pub fn instances(&self) -> Vec<Instance> {
        self.all()
    }

    /// The override held for an id, set or cleared, with or without a record.
    pub fn override_of(&self, id: &str) -> Option<Override> {
        self.overrides.get(id).copied()
    }

    /// The node's own state.
    pub fn status(&mut self, now: u64) -> NodeStatus {
        self.roll(now);
        NodeStatus {
            node: self.index,
            self_preservation: self.self_preservation,
            expected: self.expected,
            threshold: self.threshold(),
            last_window_renewals: self.last_full,
            syncing: self.syncing(now),
        }
    }
}
