//! A client's side of the registry (wiki ARCH-Registry-Format, "A client"): the cache, round robin over UP
//! instances, the node it talks to and the staleness of its view. Sans-IO, like the node.

use std::collections::BTreeMap;

use crate::digest;
use crate::model::{Instance, Status, merge};

/// What applying a delta found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// The cache's digest equals the node's.
    Matches,
    /// It differs: the client must fetch the full registry.
    Mismatch,
}

/// A client's cached view of the registry.
#[derive(Debug, Clone, Default)]
pub struct Cache {
    records: BTreeMap<String, Instance>,
    counters: BTreeMap<String, u64>,
}

impl Cache {
    /// An empty cache.
    pub fn new() -> Cache {
        Cache::default()
    }

    /// The seed view from a plan's `peer` lines, until the first fetch: one `UP` instance per line.
    pub fn seed(peers: &[(String, String)]) -> Cache {
        let mut c = Cache::new();
        for (service, address) in peers {
            let id = format!("{service}@{address}");
            c.records.insert(
                id.clone(),
                Instance {
                    id,
                    service: service.clone(),
                    address: address.clone(),
                    zone: "default".into(),
                    cell: "default".into(),
                    build: "seed".into(),
                    incarnation: crate::model::Uuid::default(),
                    revision: 0,
                    status: Status::Up,
                    override_: None,
                },
            );
        }
        c
    }

    /// Replaces the cache with a full fetch.
    pub fn replace(&mut self, instances: &[Instance]) {
        self.records = instances
            .iter()
            .map(|i| (i.id.clone(), i.clone()))
            .collect();
    }

    /// Applies a delta, then compares the cache's digest with the node's.
    pub fn apply(&mut self, changed: &[Instance], removed: &[String], node_digest: u64) -> Applied {
        for i in changed {
            match self.records.get_mut(&i.id) {
                Some(held) => {
                    merge(held, i);
                }
                None => {
                    self.records.insert(i.id.clone(), i.clone());
                }
            }
        }
        for id in removed {
            self.records.remove(id);
        }
        if self.digest() == node_digest {
            Applied::Matches
        } else {
            Applied::Mismatch
        }
    }

    /// The digest of the cache.
    pub fn digest(&self) -> u64 {
        digest::digest(self.records.values())
    }

    /// Every cached record, in id order.
    pub fn records(&self) -> impl Iterator<Item = &Instance> {
        self.records.values()
    }

    /// The next `UP` instance of `service` in round robin over its `UP` instances sorted by id (wiki "Picking an
    /// instance"), or `None`.
    pub fn pick(&mut self, service: &str) -> Option<&Instance> {
        let up: Vec<&Instance> = self
            .records
            .values()
            .filter(|i| i.service == service && i.effective() == Status::Up)
            .collect();
        if up.is_empty() {
            return None;
        }
        let n = self.counters.entry(service.to_string()).or_insert(0);
        let at = (*n % up.len() as u64) as usize;
        *n = n.wrapping_add(1);
        let id = up[at].id.clone();
        self.records.get(&id)
    }
}

/// The node a client talks to (wiki "Choosing a node").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeChoice {
    nodes: usize,
    current: usize,
}

impl NodeChoice {
    /// Starts at `xxh3_64(key) mod nodes`; `key` is the client's instance id, or its listen address, or `0`.
    pub fn new(key: &str, nodes: usize) -> NodeChoice {
        assert!(nodes > 0, "a registry has at least one node");
        let h = xxh3(key.as_bytes());
        NodeChoice {
            nodes,
            current: (h % nodes as u64) as usize,
        }
    }

    /// The node to call now, by position.
    pub fn current(&self) -> usize {
        self.current
    }

    /// A call to the current node failed: move to the next, wrapping around.
    pub fn failed(&mut self) -> usize {
        self.current = (self.current + 1) % self.nodes;
        self.current
    }
}

/// When a client last fetched successfully, and what that means (wiki "The cache" and "When every node is down").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Freshness {
    last_ok: Option<u64>,
}

impl Freshness {
    /// A fetch succeeded at `now`.
    pub fn fetched(&mut self, now: u64) {
        self.last_ok = Some(now);
    }

    /// Whether the next fetch must be a full one: none succeeded yet, or the last is older than `delta_retention`.
    pub fn needs_full(&self, now: u64, delta_retention: u64) -> bool {
        self.last_ok
            .is_none_or(|t| now.saturating_sub(t) > delta_retention)
    }

    /// Whether the cache is stale: no fetch succeeded within `stale_after`, counted from `since` before the first.
    pub fn stale(&self, now: u64, since: u64, stale_after: u64) -> bool {
        now.saturating_sub(self.last_ok.unwrap_or(since)) > stale_after
    }
}

/// XXH3-64 with seed 0, as the digest and the node choice use it.
pub fn xxh3(data: &[u8]) -> u64 {
    crossdb_prims::xxhash::xxh3_64(data, 0)
}
