//! Co-access trees (DB 18 decisions 32, 35, 55 and 141 to 149): a primary B+tree of leaf kind 3 that a placement
//! group's tables share, sorted by an 8-byte coordinate (big-endian) instead of a key in the data, so records that
//! are read together sit together whatever table they belong to.
//!
//! **Entries** (wiki: CrossDB-Storage-Format, "Leaf kinds"). The key is the coordinate; the value is the table ID
//! (`u32`, little-endian), 4 zero bytes, the UID (`u64`, little-endian), then the row's `row-record/1` body. Each
//! record's Locator entry is its coordinate; every write here keeps it right in the same transaction.
//!
//! **Coordinates.** A record appended with nothing to follow goes [`STRIDE`] (2^32) after the tree's last coordinate
//! (decision 144); one placed after another record takes the midpoint of the gap after it (decision 143). When the
//! gap is used up, the coordinates around it are relabeled (decisions 32, 145 and 146): the smallest aligned block of
//! 2^i coordinates around the record, for i from 1 to 64, whose density with the new record is at most
//! τ_i = (128 − i) / 128 (1 at the smallest block, 1/2 at the whole space, linear between) has its records spread
//! evenly, the new one included, by an in-place rekey of the tree (decision 149). `u64::MAX` is the Locator's hole
//! and is never a coordinate. The relabel is logged in the caller's transaction (decision 145).

use std::ops::Bound;

use crossdb_page::btree::COORDINATE_LEN;
use crossdb_page::{BtreePage, LeafKind, PageId};

use crate::error::AccessError;
use crate::locator::Locator;
use crate::pages::{Pages, PagesMut, QuietMut};
use crate::scan::{Direction, Scan};
use crate::tree::{Btree, Contents};

/// How far after the last coordinate an appended record goes (decision 144).
pub const STRIDE: u64 = 1 << 32;

/// The largest coordinate: `u64::MAX` is the Locator's hole.
pub const MAX_COORDINATE: u64 = u64::MAX - 1;

/// The bytes of a co-access value before the row's body: table ID, 4 reserved bytes, UID.
const FIXED: usize = 16;

/// One record of a co-access tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub coordinate: u64,
    /// The object ID of the table the record belongs to.
    pub table: u32,
    pub uid: u64,
    /// The row's `row-record/1` body.
    pub body: Vec<u8>,
}

impl Record {
    fn from_entry(key: &[u8], value: &[u8]) -> Result<Record, AccessError> {
        let key: [u8; COORDINATE_LEN] = key.try_into().map_err(|_| AccessError::Invalid {
            what: "a co-access key is not an 8-byte coordinate".into(),
        })?;
        if value.len() < FIXED {
            return Err(AccessError::Invalid {
                what: "a co-access value is shorter than its fixed part".into(),
            });
        }
        Ok(Record {
            coordinate: u64::from_be_bytes(key),
            table: u32::from_le_bytes(value[..4].try_into().expect("4 bytes")),
            uid: u64::from_le_bytes(value[8..16].try_into().expect("8 bytes")),
            body: value[FIXED..].to_vec(),
        })
    }
}

/// A co-access value: table ID, 4 zero bytes, UID, body.
fn value_of(table: u32, uid: u64, body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(FIXED + body.len());
    v.extend_from_slice(&table.to_le_bytes());
    v.extend_from_slice(&[0; 4]);
    v.extend_from_slice(&uid.to_le_bytes());
    v.extend_from_slice(body);
    v
}

fn key_of(coordinate: u64) -> [u8; COORDINATE_LEN] {
    coordinate.to_be_bytes()
}

/// A co-access tree, named by its B+tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoAccessTree {
    tree: Btree,
}

/// What [`CoAccessTree::insert_after`] did: the new record's coordinate, and how many other records a relabel moved
/// (0 when none ran).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placed {
    pub coordinate: u64,
    pub relabeled: u64,
}

impl CoAccessTree {
    /// Creates an empty co-access tree with nodes of size class `class`. The caller registers it in the object
    /// directory.
    pub fn create<W: PagesMut>(w: &mut W, class: u8) -> Result<CoAccessTree, AccessError> {
        Ok(CoAccessTree {
            tree: Btree::create(w, class, LeafKind::CoAccess)?,
        })
    }

    /// The co-access tree `tree`; refused when it is not of leaf kind 3.
    pub fn open(tree: Btree) -> Result<CoAccessTree, AccessError> {
        if tree.kind() != LeafKind::CoAccess {
            return Err(AccessError::Invalid {
                what: "a co-access tree's leaves are of kind 3".into(),
            });
        }
        Ok(CoAccessTree { tree })
    }

    pub fn tree(&self) -> Btree {
        self.tree
    }

    /// The record at `coordinate`.
    pub fn at<P: Pages>(&self, p: &P, coordinate: u64) -> Result<Option<Record>, AccessError> {
        let key = key_of(coordinate);
        let r = self
            .tree
            .get(p, &key)?
            .map(|v| Record::from_entry(&key, &v))
            .transpose()?;
        if let (Some(r), Some(t)) = (&r, p.trace()) {
            t.record(r.uid);
        }
        Ok(r)
    }

    /// The record whose UID is `uid`, found through its Locator entry: `None` when the Locator has none, or the
    /// coordinate it names holds another record (a UID of a table outside this tree).
    pub fn get<P: Pages>(&self, p: &P, uid: u64) -> Result<Option<Record>, AccessError> {
        let Some(coordinate) = Locator::get(p, uid)? else {
            return Ok(None);
        };
        Ok(self.at(p, coordinate)?.filter(|r| r.uid == uid))
    }

    /// The records with coordinates between two bounds, in `dir` order.
    pub fn scan<'p, P: Pages>(
        &self,
        p: &'p P,
        low: Bound<u64>,
        high: Bound<u64>,
        dir: Direction,
    ) -> Result<Records<'p, P>, AccessError> {
        let (lk, hk) = (low.map(key_of), high.map(key_of));
        let inner = self.tree.scan(p, as_ref(&lk), as_ref(&hk), dir)?;
        Ok(Records { pages: p, inner })
    }

    /// The last coordinate in the tree.
    pub fn last<P: Pages>(&self, p: &P) -> Result<Option<u64>, AccessError> {
        Ok(self
            .scan(p, Bound::Unbounded, Bound::Unbounded, Direction::Backward)?
            .next()
            .transpose()?
            .map(|r| r.coordinate))
    }

    /// Inserts a record of table `table` with UID `uid` and `body` right after the record at `after` (refused when there is none), or, with
    /// `None`, after the last record (decisions 143 and 144), relabeling when the gap is used up (decisions 145 and
    /// 146). Sets the record's Locator entry.
    pub fn insert_after<W: PagesMut>(
        &self,
        w: &mut W,
        after: Option<u64>,
        table: u32,
        uid: u64,
        body: &[u8],
    ) -> Result<Placed, AccessError> {
        // The engine's own reads here are not the transaction's (decision 153).
        let w = &mut QuietMut(w);
        let value = value_of(table, uid, body);
        let after = match after {
            Some(c) => {
                if self.at(w, c)?.is_none() {
                    return Err(AccessError::Invalid {
                        what: format!("no record is at coordinate {c} to place a record after"),
                    });
                }
                Some(c)
            }
            None => self.last(w)?,
        };
        let placed = match after {
            None => Placed {
                coordinate: STRIDE,
                relabeled: 0,
            },
            Some(c) => match self.gap_after(w, c)? {
                Some(coordinate) => Placed {
                    coordinate,
                    relabeled: 0,
                },
                None => self.relabel(w, c)?,
            },
        };
        self.tree.insert(w, &key_of(placed.coordinate), &value)?;
        Locator::set(w, uid, placed.coordinate)?;
        Ok(placed)
    }

    /// A free coordinate right after `c`: the midpoint of the gap to the next record, or [`STRIDE`] after `c` when
    /// `c` is the last (or the midpoint to the end of the space when that is closer). `None` when the gap is used up.
    fn gap_after<P: Pages>(&self, p: &P, c: u64) -> Result<Option<u64>, AccessError> {
        let next = self
            .scan(p, Bound::Excluded(c), Bound::Unbounded, Direction::Forward)?
            .next()
            .transpose()?
            .map(|r| r.coordinate);
        Ok(match next {
            Some(n) => (n - c >= 2).then(|| c + (n - c) / 2),
            None if c <= MAX_COORDINATE - STRIDE => Some(c + STRIDE),
            // Coordinates c + 1 to MAX_COORDINATE are free: u64::MAX is never one.
            None => (u64::MAX - c >= 2).then(|| c + (u64::MAX - c) / 2),
        })
    }

    /// Relabels the smallest block around `c` that can take one more record at its density threshold (decision 146)
    /// and returns the coordinate it left free right after `c`.
    fn relabel<W: PagesMut>(&self, w: &mut W, c: u64) -> Result<Placed, AccessError> {
        for i in 1..=64u32 {
            let len: u128 = 1 << i;
            let start: u64 = if i == 64 { 0 } else { c & !((1u64 << i) - 1) };
            let end: u128 = u128::from(start) + len;
            // The block's last coordinate is u64::MAX, the hole, when it reaches the end of the space.
            let usable: u128 = if end == 1 << 64 { len - 1 } else { len };
            let high = if end == 1 << 64 {
                Bound::Unbounded
            } else {
                Bound::Excluded(end as u64)
            };
            let held: Vec<u64> = self
                .scan(w, Bound::Included(start), high, Direction::Forward)?
                .map(|r| r.map(|r| r.coordinate))
                .collect::<Result<_, _>>()?;
            let slots = held.len() as u128 + 1;
            if slots * 128 > usable * (128 - u128::from(i)) {
                continue;
            }
            // Spread `slots` positions evenly over the block; the free one comes right after `c`.
            let hole = held.partition_point(|&x| x <= c);
            let spot = |j: u128| start + ((2 * j + 1) * usable / (2 * slots)) as u64;
            let mut keys = Vec::with_capacity(held.len());
            for (j, &old) in held.iter().enumerate() {
                let j = j as u128 + u128::from(j >= hole);
                keys.push((key_of(old).to_vec(), key_of(spot(j)).to_vec()));
            }
            let free = spot(hole as u128);
            let lo = key_of(start);
            let hi = (end < 1 << 64).then(|| key_of(end as u64));
            self.tree
                .rekey(w, &lo, hi.as_ref().map(|h| &h[..]), &keys)?;
            let mut moved = 0;
            for (old, new) in &keys {
                if old == new {
                    continue;
                }
                let coordinate = u64::from_be_bytes(new[..].try_into().expect("8 bytes"));
                let record = self
                    .at(w, coordinate)?
                    .ok_or_else(|| AccessError::Invalid {
                        what: "a relabeled record is missing".into(),
                    })?;
                Locator::set(w, record.uid, coordinate)?;
                moved += 1;
            }
            return Ok(Placed {
                coordinate: free,
                relabeled: moved,
            });
        }
        Err(AccessError::Exhausted {
            what: "co-access coordinates",
            limit: u64::MAX,
        })
    }

    /// Replaces record `uid`'s body in place; `false` (and no change) when the tree has no such record.
    pub fn update<W: PagesMut>(
        &self,
        w: &mut W,
        uid: u64,
        body: &[u8],
    ) -> Result<bool, AccessError> {
        let w = &mut QuietMut(w);
        let Some(r) = self.get(w, uid)? else {
            return Ok(false);
        };
        self.tree
            .update(w, &key_of(r.coordinate), &value_of(r.table, uid, body))?;
        Ok(true)
    }

    /// The run of up to `max` leaves that starts at the leaf holding `start`, left to right, each with its records
    /// (decision 161). Reads through `p` as it is: pass a quiet view for the engine's own reads.
    pub fn region<P: Pages>(
        &self,
        p: &P,
        start: u64,
        max: usize,
    ) -> Result<Vec<(PageId, Vec<Record>)>, AccessError> {
        let mut out = Vec::new();
        let mut next = Some(self.tree.leaf_for(p, &key_of(start))?);
        while let Some(id) = next {
            if out.len() >= max {
                break;
            }
            let c = Contents::of(self.tree.page(p, id)?);
            let n = BtreePage::trusted(&c[..]);
            let records = n
                .entries()
                .map(|(k, v)| Record::from_entry(&k, v))
                .collect::<Result<Vec<_>, _>>()?;
            next = n.right();
            out.push((id, records));
        }
        Ok(out)
    }

    /// The bytes record `r` takes in a leaf of this tree, slot included, before prefix truncation.
    pub fn entry_bytes(&self, r: &Record) -> usize {
        crate::tree::entry_size(&key_of(r.coordinate), &value_of(r.table, r.uid, &r.body))
    }

    /// Re-places records (decision 159): `records` are every record with a coordinate in `[first, last]`, in their
    /// new order. They are given new coordinates spread evenly over the free range between the records just outside
    /// `[first, last]`, loaded into fresh leaves at `fill_percent`, a new leaf starting at each index in `breaks`, and
    /// their Locator entries are set. Returns the
    /// records with their new coordinates.
    pub fn rearrange<W: PagesMut>(
        &self,
        w: &mut W,
        first: u64,
        last: u64,
        records: &[Record],
        breaks: &[usize],
        fill_percent: u8,
    ) -> Result<Vec<Record>, AccessError> {
        let w = &mut QuietMut(w);
        let below = self
            .scan(
                w,
                Bound::Unbounded,
                Bound::Excluded(first),
                Direction::Backward,
            )?
            .next()
            .transpose()?
            .map(|r| r.coordinate);
        let above = self
            .scan(
                w,
                Bound::Excluded(last),
                Bound::Unbounded,
                Direction::Forward,
            )?
            .next()
            .transpose()?
            .map(|r| r.coordinate);
        // The free coordinates: after `below` (or from 0) up to before `above` (or MAX_COORDINATE).
        let lo = below.map_or(0, |b| b + 1);
        let hi = above.unwrap_or(u64::MAX);
        let usable = u128::from(hi - lo);
        let n = records.len() as u128;
        if n > usable {
            return Err(AccessError::Invalid {
                what: "a re-placed region has more records than free coordinates".into(),
            });
        }
        let placed: Vec<Record> = records
            .iter()
            .enumerate()
            .map(|(j, r)| Record {
                coordinate: lo + ((2 * j as u128 + 1) * usable / (2 * n.max(1))) as u64,
                ..r.clone()
            })
            .collect();
        let entries: Vec<_> = placed
            .iter()
            .map(|r| {
                (
                    key_of(r.coordinate).to_vec(),
                    value_of(r.table, r.uid, &r.body),
                )
            })
            .collect();
        let mut held: Vec<u64> = self
            .scan(
                w,
                Bound::Included(first),
                Bound::Included(last),
                Direction::Forward,
            )?
            .map(|r| r.map(|r| r.uid))
            .collect::<Result<_, _>>()?;
        let mut given: Vec<u64> = records.iter().map(|r| r.uid).collect();
        held.sort_unstable();
        given.sort_unstable();
        if held != given {
            return Err(AccessError::Invalid {
                what: "a re-placement must list exactly the records of its range".into(),
            });
        }
        self.tree.replace_range(
            w,
            &key_of(lo),
            above.map(key_of).as_ref().map(|k| &k[..]),
            &entries,
            breaks,
            fill_percent,
        )?;
        for r in &placed {
            Locator::set(w, r.uid, r.coordinate)?;
        }
        Ok(placed)
    }

    /// Puts re-placed records back at their old coordinates (`(uid, coordinate)` pairs), the inverse of
    /// [`CoAccessTree::rearrange`] (decision 177). Their bodies stay as they are now. `false` (and no change) when
    /// it no longer applies: a record is gone, the records no longer hold their coordinate range alone, or an old
    /// coordinate falls outside the free range between the records just around them now.
    pub fn restore<W: PagesMut>(&self, w: &mut W, old: &[(u64, u64)]) -> Result<bool, AccessError> {
        let w = &mut QuietMut(w);
        if old.is_empty() {
            return Ok(true);
        }
        let mut now = Vec::with_capacity(old.len());
        for &(uid, _) in old {
            match self.get(w, uid)? {
                Some(r) => now.push(r),
                None => return Ok(false),
            }
        }
        let first = now.iter().map(|r| r.coordinate).min().expect("not empty");
        let last = now.iter().map(|r| r.coordinate).max().expect("not empty");
        let held = self
            .scan(
                w,
                Bound::Included(first),
                Bound::Included(last),
                Direction::Forward,
            )?
            .count();
        if held != now.len() {
            return Ok(false);
        }
        let below = self
            .scan(
                w,
                Bound::Unbounded,
                Bound::Excluded(first),
                Direction::Backward,
            )?
            .next()
            .transpose()?
            .map(|r| r.coordinate);
        let above = self
            .scan(
                w,
                Bound::Excluded(last),
                Bound::Unbounded,
                Direction::Forward,
            )?
            .next()
            .transpose()?
            .map(|r| r.coordinate);
        let lo = below.map_or(0, |b| b + 1);
        let hi = above.unwrap_or(u64::MAX);
        if old
            .iter()
            .any(|&(_, c)| c < lo || c >= hi || c > MAX_COORDINATE)
        {
            return Ok(false);
        }
        let body: std::collections::HashMap<u64, &Record> =
            now.iter().map(|r| (r.uid, r)).collect();
        let mut placed: Vec<Record> = old
            .iter()
            .map(|&(uid, coordinate)| Record {
                coordinate,
                ..body[&uid].clone()
            })
            .collect();
        placed.sort_by_key(|r| r.coordinate);
        if placed
            .windows(2)
            .any(|p| p[0].coordinate == p[1].coordinate)
        {
            return Ok(false);
        }
        let entries: Vec<_> = placed
            .iter()
            .map(|r| {
                (
                    key_of(r.coordinate).to_vec(),
                    value_of(r.table, r.uid, &r.body),
                )
            })
            .collect();
        self.tree.replace_range(
            w,
            &key_of(lo),
            above.map(key_of).as_ref().map(|k| &k[..]),
            &entries,
            &[],
            90,
        )?;
        for r in &placed {
            Locator::set(w, r.uid, r.coordinate)?;
        }
        Ok(true)
    }

    /// Deletes record `uid` and clears its Locator entry; returns the record, or `None` when the tree has none.
    pub fn delete<W: PagesMut>(&self, w: &mut W, uid: u64) -> Result<Option<Record>, AccessError> {
        let w = &mut QuietMut(w);
        let Some(r) = self.get(w, uid)? else {
            return Ok(None);
        };
        self.tree.delete(w, &key_of(r.coordinate))?;
        Locator::clear(w, uid)?;
        Ok(Some(r))
    }
}

fn as_ref(b: &Bound<[u8; COORDINATE_LEN]>) -> Bound<&[u8]> {
    match b {
        Bound::Included(k) => Bound::Included(&k[..]),
        Bound::Excluded(k) => Bound::Excluded(&k[..]),
        Bound::Unbounded => Bound::Unbounded,
    }
}

/// The records of a co-access scan.
pub struct Records<'p, P: Pages> {
    pages: &'p P,
    inner: Scan<'p, P>,
}

impl<P: Pages> Iterator for Records<'_, P> {
    type Item = Result<Record, AccessError>;

    fn next(&mut self) -> Option<Self::Item> {
        let r = self
            .inner
            .next()?
            .and_then(|(k, v)| Record::from_entry(&k, &v));
        if let (Ok(r), Some(t)) = (&r, self.pages.trace()) {
            t.record(r.uid);
        }
        Some(r)
    }
}
