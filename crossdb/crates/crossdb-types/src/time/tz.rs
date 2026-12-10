//! Time zones from the IANA time zone database (<https://www.iana.org/time-zones>; the project's pages are at
//! <https://data.iana.org/time-zones/tz-link.html>), compiled in by `crossdb-tzgen` from
//! `crossdb/data/tz/<release>/` (DB 23, JAM-750).
//!
//! Each zone is stored as zic would compile it: its local time types, its UT transitions, and the two yearly rules
//! that apply after the last transition (the part a POSIX TZ string plays at the end of a TZif version 2+ file,
//! RFC 9636, section 3.3), so a lookup is right for every year through 9999. Time is counted without leap seconds,
//! as tzdata's default (non-"right") zones count it.
//!
//! A stored `TIMESTAMP WITH TIME ZONE` holds an instant and an offset, never a zone name, so a new tzdata release
//! never changes a stored value; zones are used only to turn a zone name into an offset.

use super::generated_tz::{NAMES, RELEASE, ZONES};
use super::{MAX_TIMESTAMP_TICKS, TICKS_PER_SECOND, cal};
use crate::error::ValueError;

/// Day number (days from 0001-01-01) of 1970-01-01, where the compiled transitions' seconds are counted from.
const UNIX_EPOCH_DAY: i64 = 719_162;
const SECONDS_PER_DAY: i64 = 86_400;

/// The tzdata release compiled in, for example `"2026f"`, read from the release's `version` file when
/// `crossdb-tzgen` generated the tables.
pub fn release() -> &'static str {
    RELEASE
}

/// The zone with this exact IANA name (case-sensitive), a Zone or a Link name such as `US/Eastern`.
pub fn zone(name: &str) -> Option<Zone> {
    let i = NAMES.binary_search_by(|(n, _)| (*n).cmp(name)).ok()?;
    let (name, z) = NAMES[i];
    Some(Zone {
        name,
        data: &ZONES[usize::from(z)],
    })
}

/// Every Zone and Link name compiled in, sorted by their UTF-8 bytes.
pub fn zone_names() -> impl Iterator<Item = &'static str> {
    NAMES.iter().map(|(n, _)| *n)
}

/// The local time in effect in a zone at an instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ZoneOffset {
    /// The total offset from UTC (standard offset plus any saving), in seconds; positive east of Greenwich.
    pub offset_seconds: i32,
    /// tzdata's daylight saving flag: set when the zone's rules save a non-zero amount (zic.8, the SAVE field).
    /// It can be set in winter: Europe/Dublin's winter time saves −1:00.
    pub is_dst: bool,
    /// The time zone abbreviation, for example `EST` or `+0545`.
    pub abbreviation: &'static str,
}

/// How [`Zone::local_to_utc`] resolves a local time that a transition skips (a gap) or repeats (an overlap).
///
/// The four options are TC39 Temporal's `disambiguation` option
/// (<https://tc39.es/proposal-temporal/docs/zoneddatetime.html>; the specification's abstract operation
/// DisambiguatePossibleEpochNanoseconds). The examples are New York on 2026-03-08, when 02:00 EST jumps to
/// 03:00 EDT (a gap), and on 2026-11-01, when 02:00 EDT falls back to 01:00 EST (an overlap).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LocalTimePolicy {
    /// `Later` in a gap and `Earlier` in an overlap: 02:30 becomes 03:30 EDT (07:30Z), and 01:30 becomes
    /// 01:30 EDT (05:30Z).
    Compatible,
    /// In an overlap, the earlier of the two instants: 01:30 becomes 01:30 EDT (05:30Z). In a gap, the local time
    /// moved back by the gap's length: 02:30 becomes 01:30 EST (06:30Z).
    Earlier,
    /// In an overlap, the later of the two instants: 01:30 becomes 01:30 EST (06:30Z). In a gap, the local time
    /// moved forward by the gap's length: 02:30 becomes 03:30 EDT (07:30Z).
    Later,
    /// Refuse a local time in a gap or an overlap with `ValueError::OutOfRange`.
    Reject,
}

/// A time zone: a name from the IANA time zone database and its compiled rules.
#[derive(Clone, Copy)]
pub struct Zone {
    name: &'static str,
    data: &'static ZoneData,
}

impl std::fmt::Debug for Zone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Zone")
            .field("name", &self.name)
            .field("canonical_name", &self.data.name)
            .finish()
    }
}

/// A day within a month, as a zic rule's ON field gives it. Weekdays are 0 = Sunday to 6 = Saturday.
#[derive(Debug, Clone, Copy)]
#[allow(
    dead_code,
    reason = "the generated tables use the forms the pinned release needs; a later release may use any"
)]
pub(super) enum FooterDay {
    /// That day of the month.
    Dom(u8),
    /// The last such weekday of the month.
    Last(u8),
    /// The first such weekday on or after the day; it may fall in the next month.
    Geq(u8, u8),
    /// The last such weekday on or before the day; it may fall in the previous month.
    Leq(u8, u8),
}

/// One of the two yearly rules in effect after a zone's last explicit transition.
#[derive(Debug, Clone, Copy)]
pub(super) struct FooterRule {
    pub(super) month: u8,
    pub(super) day: FooterDay,
    /// Seconds after local midnight.
    pub(super) at: i32,
    /// Seconds to subtract from the local rule time to get UT.
    pub(super) at_utc_delta: i32,
    /// The local time type the rule switches to.
    pub(super) to: ZoneOffset,
}

/// A compiled zone.
#[derive(Debug)]
pub(super) struct ZoneData {
    /// The Zone line's name (a link's target).
    pub(super) name: &'static str,
    /// Local time types; index 0 is in effect before the first transition.
    pub(super) types: &'static [ZoneOffset],
    /// `(UT seconds from 1970-01-01T00:00:00Z, index into types)`, ascending.
    pub(super) transitions: &'static [(i64, u8)],
    pub(super) footer: Option<[FooterRule; 2]>,
}

impl FooterDay {
    fn day_number(self, y: i64, m: u32) -> i64 {
        match self {
            FooterDay::Dom(d) => cal::days_from_civil(y, m, u32::from(d)),
            FooterDay::Last(wd) => {
                let last = cal::days_from_civil(y, m, cal::month_len(y, m));
                last - i64::from((cal::weekday(last) + 7 - u32::from(wd)) % 7)
            }
            FooterDay::Geq(wd, d) => {
                let base = cal::days_from_civil(y, m, u32::from(d));
                base + i64::from((u32::from(wd) + 7 - cal::weekday(base)) % 7)
            }
            FooterDay::Leq(wd, d) => {
                let base = cal::days_from_civil(y, m, u32::from(d));
                base - i64::from((cal::weekday(base) + 7 - u32::from(wd)) % 7)
            }
        }
    }
}

impl FooterRule {
    /// The rule's instant in year `y`, in UT seconds from 1970-01-01.
    fn instant(&self, y: i64) -> i64 {
        self.day.day_number(y, u32::from(self.month)) * SECONDS_PER_DAY + i64::from(self.at)
            - i64::from(self.at_utc_delta)
    }
}

/// The UT seconds from 1970-01-01T00:00:00Z of a tick count, rounded down.
fn unix_seconds(ticks: i64) -> i64 {
    ticks.div_euclid(TICKS_PER_SECOND) - UNIX_EPOCH_DAY * SECONDS_PER_DAY
}

impl ZoneData {
    /// The footer's transitions in UT years `y0..=y1`, ascending.
    fn footer_transitions(&self, y0: i64, y1: i64) -> Vec<(i64, ZoneOffset)> {
        let mut out = Vec::new();
        if let Some(rules) = &self.footer {
            for y in y0..=y1 {
                for r in rules {
                    out.push((r.instant(y), r.to));
                }
            }
        }
        out.sort_by_key(|&(t, _)| t);
        out
    }

    fn year_of(s: i64) -> i64 {
        cal::civil_from_days(s.div_euclid(SECONDS_PER_DAY)).0
    }

    /// The type in effect at UT second `s`.
    fn at_second(&self, s: i64) -> ZoneOffset {
        let tr = self.transitions;
        let idx = tr.partition_point(|&(t, _)| t <= s);
        let (mut best, mut ty) = match idx {
            0 => (None, self.types[0]),
            _ => (Some(tr[idx - 1].0), self.types[usize::from(tr[idx - 1].1)]),
        };
        if idx == tr.len() && self.footer.is_some() {
            // Transitions computed from year y's rules fall within a day of year y, so years y−1 to y+1 hold the
            // latest one at or before s.
            let y = Self::year_of(s);
            for (t, to) in self.footer_transitions(y - 1, y + 1) {
                if t <= s && best.is_none_or(|b| t > b) {
                    best = Some(t);
                    ty = to;
                }
            }
        }
        ty
    }

    /// Every transition in UT seconds `(lo, hi]`, with the types before and after it.
    fn transitions_between(&self, lo: i64, hi: i64) -> Vec<(i64, ZoneOffset, ZoneOffset)> {
        let tr = self.transitions;
        let mut out = Vec::new();
        let start = tr.partition_point(|&(t, _)| t <= lo);
        for i in start..tr.len() {
            let (t, ty) = tr[i];
            if t > hi {
                break;
            }
            let before = if i == 0 {
                self.types[0]
            } else {
                self.types[usize::from(tr[i - 1].1)]
            };
            out.push((t, before, self.types[usize::from(ty)]));
        }
        let last = tr.last().map_or(i64::MIN, |t| t.0);
        if self.footer.is_some() && hi > last {
            for (t, to) in self.footer_transitions(Self::year_of(lo) - 1, Self::year_of(hi) + 1) {
                if t > lo.max(last) && t <= hi {
                    out.push((t, self.at_second(t - 1), to));
                }
            }
        }
        out
    }
}

impl Zone {
    /// The name this zone was looked up by (a Zone or a Link name).
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The name of the Zone line that defines it: a Link's target, otherwise the same as [`Zone::name`].
    pub fn canonical_name(&self) -> &'static str {
        self.data.name
    }

    /// The local time in effect at an instant, given as UTC ticks since 0001-01-01T00:00:00 (any `i64`; before
    /// the zone's first transition, its first local time type applies, usually local mean time).
    pub fn offset_at(&self, utc_ticks: i64) -> ZoneOffset {
        self.data.at_second(unix_seconds(utc_ticks))
    }

    /// The UTC instant of a local time in this zone, both in ticks since 0001-01-01T00:00:00. A local time that a
    /// transition skips or repeats is resolved by `policy`. Fails with `OutOfRange` when the local time or the
    /// result is outside `TIMESTAMP`'s range, or when `policy` is [`LocalTimePolicy::Reject`] and the local time
    /// is in a gap or an overlap.
    pub fn local_to_utc(
        &self,
        local_ticks: i64,
        policy: LocalTimePolicy,
    ) -> Result<i64, ValueError> {
        const TY: &str = "TIMESTAMP";
        if !(0..=MAX_TIMESTAMP_TICKS).contains(&local_ticks) {
            return Err(ValueError::OutOfRange {
                ty: TY,
                reason: "the local time is outside 0001-01-01 to 9999-12-31",
            });
        }
        // Every UT offset in the data is under one day in size, so every candidate instant lies within two days.
        let local_s = unix_seconds(local_ticks);
        let (lo, hi) = (local_s - 2 * SECONDS_PER_DAY, local_s + 2 * SECONDS_PER_DAY);
        let transitions = self.data.transitions_between(lo, hi);
        let mut offsets = vec![self.data.at_second(lo).offset_seconds];
        offsets.extend(transitions.iter().map(|t| t.2.offset_seconds));
        let mut found: Vec<i64> = Vec::new();
        for o in offsets {
            let utc = local_ticks - i64::from(o) * TICKS_PER_SECOND;
            if self.offset_at(utc).offset_seconds == o && !found.contains(&utc) {
                found.push(utc);
            }
        }
        found.sort_unstable();
        let utc = match (found.as_slice(), policy) {
            ([one], _) => *one,
            ([first, ..], LocalTimePolicy::Earlier | LocalTimePolicy::Compatible) => *first,
            ([.., last], LocalTimePolicy::Later) => *last,
            ([_, _, ..], LocalTimePolicy::Reject) => {
                return Err(ValueError::OutOfRange {
                    ty: TY,
                    reason: "the local time is ambiguous: a time zone transition repeats it",
                });
            }
            ([], _) => {
                // A gap: find the transition whose skipped local times hold this one.
                let gap = transitions.iter().find(|(t, before, after)| {
                    let t = t * TICKS_PER_SECOND;
                    let start = t + i64::from(before.offset_seconds) * TICKS_PER_SECOND;
                    let end = t + i64::from(after.offset_seconds) * TICKS_PER_SECOND;
                    let local_unix =
                        local_ticks - UNIX_EPOCH_DAY * SECONDS_PER_DAY * TICKS_PER_SECOND;
                    start <= local_unix && local_unix < end
                });
                let Some((_, before, after)) = gap else {
                    return Err(ValueError::OutOfRange {
                        ty: TY,
                        reason: "no UTC instant has this local time",
                    });
                };
                // Moving the local time back by the gap's length (after − before) and reading it with the
                // offset before is the same instant as reading it with the offset after; moving it forward and
                // reading it with the offset after is the same as reading it with the offset before.
                let o = match policy {
                    LocalTimePolicy::Earlier => after.offset_seconds,
                    LocalTimePolicy::Later | LocalTimePolicy::Compatible => before.offset_seconds,
                    LocalTimePolicy::Reject => {
                        return Err(ValueError::OutOfRange {
                            ty: TY,
                            reason: "the local time does not exist: a time zone transition skips it",
                        });
                    }
                };
                local_ticks - i64::from(o) * TICKS_PER_SECOND
            }
        };
        if !(0..=MAX_TIMESTAMP_TICKS).contains(&utc) {
            return Err(ValueError::OutOfRange {
                ty: TY,
                reason: "the UTC instant is outside 0001-01-01 to 9999-12-31",
            });
        }
        Ok(utc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_sorted_and_unique() {
        assert!(NAMES.windows(2).all(|w| w[0].0 < w[1].0));
        for z in &ZONES {
            assert!(!z.types.is_empty());
            // local_to_utc's two-day search window relies on this.
            assert!(
                z.types.iter().all(|t| t.offset_seconds.abs() < 86_400),
                "{}",
                z.name
            );
            assert!(
                z.transitions.windows(2).all(|w| w[0].0 < w[1].0),
                "{}",
                z.name
            );
            assert!(
                z.transitions
                    .iter()
                    .all(|&(_, t)| usize::from(t) < z.types.len()),
                "{}",
                z.name
            );
            assert_eq!(zone(z.name).map(|f| f.canonical_name()), Some(z.name));
        }
    }

    #[test]
    fn unix_seconds_rounds_down() {
        let epoch = UNIX_EPOCH_DAY * SECONDS_PER_DAY * TICKS_PER_SECOND;
        assert_eq!(
            epoch, 621_355_968_000_000_000,
            ".NET DateTime.UnixEpoch.Ticks"
        );
        assert_eq!(unix_seconds(epoch), 0);
        assert_eq!(unix_seconds(epoch - 1), -1);
        assert_eq!(unix_seconds(epoch + TICKS_PER_SECOND - 1), 0);
    }
}
