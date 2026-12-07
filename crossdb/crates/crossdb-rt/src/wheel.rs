//! A hierarchical timing wheel (DB 3, JAM-730), after Varghese and Lauck, "Hashed and Hierarchical Timing Wheels:
//! Data Structures for the Efficient Implementation of a Timer Facility" (SOSP 1987), scheme 7.
//!
//! Time is counted in ticks. Level 0 has one slot per tick; each slot of level `l` covers `slots^l` ticks. A timer
//! goes into the level of the highest base-`slots` digit in which its deadline differs from the current time, at
//! the slot of that digit. When time reaches a slot of a higher level, its timers are *cascaded*: re-inserted
//! relative to the new time, which places them in lower levels, until they reach level 0 and expire. Inserting and
//! cancelling are O(1); finding the next expiration scans one occupancy bitmap per level.
//!
//! Deadlines beyond the wheel's range (`slots^levels - 1` ticks ahead) are placed at the far edge and cascaded
//! again when reached, so they still fire on time.
//!
//! The wheel is pure data (no clock, no OS), so its tests also run under Miri.

use std::time::Duration;

/// The wheel's shape. CrossDB's default: 1 ms ticks, 6 levels of 64 slots, which spans 64^6 ms (about 2.2 years).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WheelConfig {
    pub tick: Duration,
    pub levels: u32,
    /// A power of two, at least 2.
    pub slots_per_level: u32,
}

impl Default for WheelConfig {
    fn default() -> WheelConfig {
        WheelConfig {
            tick: Duration::from_millis(1),
            levels: 6,
            slots_per_level: 64,
        }
    }
}

/// Why a [`WheelConfig`] was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WheelConfigError(pub String);

impl std::fmt::Display for WheelConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid timing wheel: {}", self.0)
    }
}

impl std::error::Error for WheelConfigError {}

impl WheelConfig {
    pub fn validate(&self) -> Result<(), WheelConfigError> {
        if self.tick.is_zero() {
            return Err(WheelConfigError("the tick must be longer than zero".into()));
        }
        if self.slots_per_level < 2 || !self.slots_per_level.is_power_of_two() {
            return Err(WheelConfigError(format!(
                "slots per level must be a power of two of at least 2, not {}",
                self.slots_per_level
            )));
        }
        if self.levels == 0 {
            return Err(WheelConfigError("at least one level is needed".into()));
        }
        let bits = self.slots_per_level.trailing_zeros();
        if bits * self.levels > 63 {
            return Err(WheelConfigError(format!(
                "{} levels of {} slots span more than 2^63 ticks",
                self.levels, self.slots_per_level
            )));
        }
        Ok(())
    }

    /// How many ticks ahead a deadline can be before it is parked at the edge.
    pub fn range_ticks(&self) -> u64 {
        let bits = self.slots_per_level.trailing_zeros() * self.levels;
        (1u64 << bits) - 1
    }

    /// `d` in ticks, rounded up, so a timer never fires early.
    pub fn ticks_for(&self, d: Duration) -> u64 {
        let tick = self.tick.as_nanos();
        let n = d.as_nanos().div_ceil(tick);
        u64::try_from(n).unwrap_or(u64::MAX)
    }
}

/// Identifies a timer in a [`TimingWheel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TimerKey {
    index: u32,
    generation: u32,
}

struct Entry<T> {
    generation: u32,
    deadline: u64,
    item: Option<T>,
    /// Where the entry is: `Some((level, slot, position in the slot's list))`, or `None` while in `due`.
    place: Option<(u32, u32, u32)>,
}

/// Timers carrying a `T` each.
pub struct TimingWheel<T> {
    bits: u32,
    mask: u64,
    levels: u32,
    range: u64,
    elapsed: u64,
    /// `levels * slots` lists of entry indices.
    slots: Vec<Vec<u32>>,
    /// One bit per slot, per level.
    occupied: Vec<Vec<u64>>,
    entries: Vec<Entry<T>>,
    free: Vec<u32>,
    /// Entries inserted with a deadline already reached; returned by the next `advance`.
    due: Vec<u32>,
    len: usize,
}

impl<T> TimingWheel<T> {
    /// An empty wheel at tick 0. `config` must be valid ([`WheelConfig::validate`]).
    pub fn new(config: &WheelConfig) -> TimingWheel<T> {
        config.validate().expect("a valid wheel configuration");
        let bits = config.slots_per_level.trailing_zeros();
        let slots = config.slots_per_level as usize;
        let words = slots.div_ceil(64);
        TimingWheel {
            bits,
            mask: u64::from(config.slots_per_level) - 1,
            levels: config.levels,
            range: config.range_ticks(),
            elapsed: 0,
            slots: (0..slots * config.levels as usize)
                .map(|_| Vec::new())
                .collect(),
            occupied: (0..config.levels).map(|_| vec![0u64; words]).collect(),
            entries: Vec::new(),
            free: Vec::new(),
            due: Vec::new(),
            len: 0,
        }
    }

    /// The current time in ticks (the last time passed to [`TimingWheel::advance`]).
    pub fn elapsed(&self) -> u64 {
        self.elapsed
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Adds a timer that expires at tick `deadline`.
    pub fn insert(&mut self, deadline: u64, item: T) -> TimerKey {
        let index = match self.free.pop() {
            Some(i) => i,
            None => {
                self.entries.push(Entry {
                    generation: 0,
                    deadline: 0,
                    item: None,
                    place: None,
                });
                (self.entries.len() - 1) as u32
            }
        };
        let entry = &mut self.entries[index as usize];
        entry.generation = entry.generation.wrapping_add(1);
        entry.deadline = deadline;
        entry.item = Some(item);
        let key = TimerKey {
            index,
            generation: entry.generation,
        };
        self.len += 1;
        self.place(index);
        key
    }

    fn place(&mut self, index: u32) {
        let deadline = self.entries[index as usize].deadline;
        if deadline <= self.elapsed {
            self.entries[index as usize].place = None;
            self.due.push(index);
            return;
        }
        let effective = deadline.min(self.elapsed.saturating_add(self.range));
        let differing = (self.elapsed ^ effective) | self.mask;
        let level = ((63 - differing.leading_zeros()) / self.bits).min(self.levels - 1);
        let slot = ((effective >> (level * self.bits)) & self.mask) as u32;
        let list = &mut self.slots[(level as usize) * (self.mask as usize + 1) + slot as usize];
        let position = list.len() as u32;
        list.push(index);
        self.occupied[level as usize][(slot / 64) as usize] |= 1u64 << (slot % 64);
        self.entries[index as usize].place = Some((level, slot, position));
    }

    fn unplace(&mut self, index: u32) {
        match self.entries[index as usize].place.take() {
            None => {
                if let Some(p) = self.due.iter().position(|&i| i == index) {
                    self.due.swap_remove(p);
                }
            }
            Some((level, slot, position)) => {
                let list_index = (level as usize) * (self.mask as usize + 1) + slot as usize;
                let list = &mut self.slots[list_index];
                list.swap_remove(position as usize);
                if let Some(&moved) = list.get(position as usize)
                    && let Some(place) = self.entries[moved as usize].place.as_mut()
                {
                    place.2 = position;
                }
                if self.slots[list_index].is_empty() {
                    self.occupied[level as usize][(slot / 64) as usize] &= !(1u64 << (slot % 64));
                }
            }
        }
    }

    /// Cancels a timer, returning its item if it had not expired.
    pub fn remove(&mut self, key: TimerKey) -> Option<T> {
        let entry = self.entries.get(key.index as usize)?;
        if entry.generation != key.generation || entry.item.is_none() {
            return None;
        }
        self.unplace(key.index);
        self.len -= 1;
        self.free.push(key.index);
        self.entries[key.index as usize].item.take()
    }

    /// The tick of the earliest slot that holds timers, if any. Timers already due report the current tick.
    pub fn next_expiration(&self) -> Option<u64> {
        if !self.due.is_empty() {
            return Some(self.elapsed);
        }
        let slots = self.mask + 1;
        let mut best: Option<u64> = None;
        for level in 0..self.levels {
            let shift = level * self.bits;
            let position = (self.elapsed >> shift) & self.mask;
            let Some((slot, wrapped)) = self.next_occupied(level, position) else {
                continue;
            };
            let above = shift + self.bits;
            let base = if above >= 64 {
                0
            } else {
                (self.elapsed >> above) << above
            };
            let mut at = base | (slot << shift);
            if wrapped {
                at = at.saturating_add(slots << shift);
            }
            best = Some(best.map_or(at, |b| b.min(at)));
        }
        best
    }

    /// The first occupied slot after `position` at `level`, scanning forward and then (top level only) wrapping
    /// around. Returns the slot and whether it wrapped.
    fn next_occupied(&self, level: u32, position: u64) -> Option<(u64, bool)> {
        let bitmap = &self.occupied[level as usize];
        let slots = self.mask + 1;
        let find_from = |start: u64, end: u64| -> Option<u64> {
            let mut s = start;
            while s < end {
                let word = bitmap[(s / 64) as usize] >> (s % 64);
                if word != 0 {
                    let found = s + u64::from(word.trailing_zeros());
                    return (found < end).then_some(found);
                }
                s = (s / 64 + 1) * 64;
            }
            None
        };
        if let Some(s) = find_from(position + 1, slots) {
            return Some((s, false));
        }
        if level == self.levels - 1
            && let Some(s) = find_from(0, position + 1)
        {
            return Some((s, true));
        }
        None
    }

    /// Moves time forward to tick `now` and appends every timer whose deadline is at or before it to `out`, in
    /// deadline order across slots. `now` earlier than the current time is ignored.
    pub fn advance(&mut self, now: u64, out: &mut Vec<T>) {
        for index in std::mem::take(&mut self.due) {
            self.expire(index, out);
        }
        loop {
            match self.next_expiration() {
                Some(at) if at <= now => {
                    self.elapsed = self.elapsed.max(at);
                    self.process_slot_at(at, out);
                    for index in std::mem::take(&mut self.due) {
                        self.expire(index, out);
                    }
                }
                _ => break,
            }
        }
        self.elapsed = self.elapsed.max(now);
    }

    /// Takes every timer of every level whose slot starts at `at`; expires the due ones and re-places the rest.
    fn process_slot_at(&mut self, at: u64, out: &mut Vec<T>) {
        for level in 0..self.levels {
            let shift = level * self.bits;
            if at & ((1u64 << shift) - 1) != 0 {
                break;
            }
            let slot = ((at >> shift) & self.mask) as u32;
            let list_index = (level as usize) * (self.mask as usize + 1) + slot as usize;
            if self.slots[list_index].is_empty() {
                continue;
            }
            let indices = std::mem::take(&mut self.slots[list_index]);
            self.occupied[level as usize][(slot / 64) as usize] &= !(1u64 << (slot % 64));
            let mut expired = Vec::new();
            for index in indices {
                self.entries[index as usize].place = None;
                if self.entries[index as usize].deadline <= self.elapsed {
                    expired.push(index);
                } else {
                    self.place(index);
                }
            }
            expired.sort_by_key(|&i| (self.entries[i as usize].deadline, i));
            for index in expired {
                self.expire(index, out);
            }
        }
    }

    fn expire(&mut self, index: u32, out: &mut Vec<T>) {
        let entry = &mut self.entries[index as usize];
        entry.place = None;
        if let Some(item) = entry.item.take() {
            self.len -= 1;
            self.free.push(index);
            out.push(item);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_prims::rng::Xoshiro256StarStar;

    fn small(levels: u32, slots: u32) -> WheelConfig {
        WheelConfig {
            tick: Duration::from_millis(1),
            levels,
            slots_per_level: slots,
        }
    }

    #[test]
    fn configurations_are_validated() {
        assert!(WheelConfig::default().validate().is_ok());
        assert_eq!(WheelConfig::default().range_ticks(), (1u64 << 36) - 1);
        assert!(small(1, 3).validate().is_err());
        assert!(small(0, 64).validate().is_err());
        assert!(small(11, 64).validate().is_err());
        let zero = WheelConfig {
            tick: Duration::ZERO,
            ..WheelConfig::default()
        };
        assert!(zero.validate().unwrap_err().to_string().contains("tick"));
        let cfg = WheelConfig::default();
        assert_eq!(cfg.ticks_for(Duration::from_micros(1500)), 2);
        assert_eq!(cfg.ticks_for(Duration::from_millis(3)), 3);
    }

    #[test]
    fn timers_fire_at_their_tick_and_not_before() {
        let mut w = TimingWheel::new(&small(3, 4));
        for d in [1u64, 2, 3, 4, 5, 17, 63, 64] {
            w.insert(d, d);
        }
        let mut out = Vec::new();
        let mut fired_at = Vec::new();
        for now in 0..=70 {
            w.advance(now, &mut out);
            for v in out.drain(..) {
                fired_at.push((v, now));
            }
        }
        // Deadline 64 is beyond this wheel's range (4^3 - 1 = 63 ticks) and still fires on time.
        for (v, at) in fired_at {
            assert_eq!(v, at, "timer {v} fired at {at}");
        }
        assert!(w.is_empty());
    }

    #[test]
    fn jumping_far_ahead_fires_everything_in_deadline_order() {
        let mut w = TimingWheel::new(&WheelConfig::default());
        let mut rng = Xoshiro256StarStar::seed_from_u64(42);
        let mut deadlines: Vec<u64> = (0..500).map(|_| rng.in_range(1, 5_000_000)).collect();
        for &d in &deadlines {
            w.insert(d, d);
        }
        assert_eq!(w.len(), 500);
        let mut out = Vec::new();
        w.advance(10_000_000, &mut out);
        deadlines.sort();
        assert_eq!(out, deadlines);
        assert!(w.next_expiration().is_none());
    }

    #[test]
    fn stepping_through_random_timers_matches_a_reference() {
        let mut rng = Xoshiro256StarStar::seed_from_u64(7);
        let mut w = TimingWheel::new(&small(4, 8));
        let mut reference: Vec<(u64, u64)> = Vec::new();
        let mut keys = Vec::new();
        let mut now = 0u64;
        let mut out = Vec::new();
        for id in 0..2000u64 {
            match rng.below(4) {
                0 | 1 => {
                    let d = now + rng.in_range(0, 6000);
                    keys.push((w.insert(d, id), id));
                    reference.push((d, id));
                }
                2 if !keys.is_empty() => {
                    let (key, victim) = keys.swap_remove(rng.below(keys.len() as u64) as usize);
                    let removed = w.remove(key);
                    let was_live = reference.iter().any(|&(_, v)| v == victim);
                    assert_eq!(removed.is_some(), was_live);
                    reference.retain(|&(_, v)| v != victim);
                }
                _ => {
                    now += rng.in_range(0, 300);
                    w.advance(now, &mut out);
                    let mut expected: Vec<(u64, u64)> = reference
                        .iter()
                        .copied()
                        .filter(|&(d, _)| d <= now)
                        .collect();
                    reference.retain(|&(d, _)| d > now);
                    expected.sort();
                    let mut got: Vec<u64> = std::mem::take(&mut out);
                    got.sort();
                    let mut want: Vec<u64> = expected.iter().map(|&(_, v)| v).collect();
                    want.sort();
                    assert_eq!(got, want, "at {now}");
                }
            }
            assert_eq!(w.len(), reference.len());
            if let Some(next) = w.next_expiration() {
                let earliest = reference.iter().map(|&(d, _)| d).min().unwrap();
                assert!(
                    next <= earliest.max(now),
                    "next {next} > earliest {earliest}"
                );
            }
        }
    }

    #[test]
    fn removal_handles_stale_keys_and_due_timers() {
        let mut w = TimingWheel::new(&small(2, 4));
        let mut out = Vec::new();
        w.advance(10, &mut out);
        let past = w.insert(3, "past");
        assert_eq!(w.next_expiration(), Some(10));
        assert_eq!(w.remove(past), Some("past"));
        assert_eq!(w.remove(past), None, "stale key");
        let a = w.insert(12, "a");
        let b = w.insert(12, "b");
        assert_eq!(w.remove(a), Some("a"));
        w.advance(12, &mut out);
        assert_eq!(out, vec!["b"]);
        assert_eq!(w.remove(b), None, "already fired");
        assert_eq!(w.elapsed(), 12);
        w.advance(5, &mut out);
        assert_eq!(w.elapsed(), 12, "time never goes back");
    }
}
