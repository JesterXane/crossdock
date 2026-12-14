//! Dates, times, timestamps and intervals (DB 23, JAM-750).
//!
//! Every value counts **ticks** of 100 nanoseconds on the proleptic Gregorian calendar (the Gregorian leap year
//! rule applied to every year, ISO 8601-1:2019), years 0001 to 9999, as .NET's `DateTime.Ticks`
//! (<https://learn.microsoft.com/en-us/dotnet/api/system.datetime.ticks>), `DateOnly.DayNumber`
//! (<https://learn.microsoft.com/en-us/dotnet/api/system.dateonly.daynumber>), `TimeOnly.Ticks` and
//! `TimeSpan.Ticks` count them. There are no leap seconds: every day has 86,400 seconds, as in .NET and POSIX time.
//!
//! The ranges and the canonical text are specified on the wiki page CrossDB-Storage-Format, section "Values and
//! types (DB 23)". Equality, ordering and hashing of [`TimeTz`] and [`TimestampTz`] use the instant only, whatever
//! the offsets, as that section's "Equality" paragraph says.
//!
//! Parsing accepts the canonical text, plus a `T` instead of the space between date and time and `Z` for
//! `+00:00`, the forms of RFC 3339's `date-time` (RFC 3339, section 5.6), in either case as that section's note
//! allows (`t`, `z`). Everything else is a [`ValueError::Parse`]: a value outside its type's range, a day the
//! month doesn't have, second 60 (a leap second, which ticks can't represent), more than 7 fraction digits, an
//! offset that is not whole minutes or is beyond ±14:00, `-00:00` (RFC 3339, section 4.3: an unknown local
//! offset, which a stored offset can't express), and a missing part. Constructors from numbers fail with
//! [`ValueError::OutOfRange`]. Output is always the canonical text.

mod cal;
#[rustfmt::skip]
mod generated_tz;
pub mod qualified;
pub mod tz;

use std::cmp::Ordering;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};

use crate::error::ValueError;

pub const TICKS_PER_SECOND: i64 = 10_000_000;
pub const TICKS_PER_MINUTE: i64 = 60 * TICKS_PER_SECOND;
pub const TICKS_PER_HOUR: i64 = 60 * TICKS_PER_MINUTE;
pub const TICKS_PER_DAY: i64 = 86_400 * TICKS_PER_SECOND;
/// 9999-12-31 as a day number.
pub const MAX_DAY: i32 = 3_652_058;
/// 9999-12-31T23:59:59.9999999 in ticks (.NET `DateTime.MaxValue.Ticks`).
pub const MAX_TIMESTAMP_TICKS: i64 = 3_155_378_975_999_999_999;
/// ±14:00, the offsets .NET's `DateTimeOffset` allows
/// (<https://learn.microsoft.com/en-us/dotnet/api/system.datetimeoffset.offset>).
pub const MAX_OFFSET_MINUTES: i16 = 840;

/// The day number of 1970-01-01, where [`cal`]'s day counts start.
const DAY_NUMBER_1970: i64 = 719_162;

const DATE: &str = "DATE";
const TIME: &str = "TIME";
const TIME_TZ: &str = "TIME WITH TIME ZONE";
const TIMESTAMP: &str = "TIMESTAMP";
const TIMESTAMP_TZ: &str = "TIMESTAMP WITH TIME ZONE";
const INTERVAL_YM: &str = "INTERVAL YEAR TO MONTH";
const INTERVAL_DS: &str = "INTERVAL DAY TO SECOND";

/// `DATE`: days since 0001-01-01, 0 to [`MAX_DAY`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date(i32);
/// `TIME`: ticks since midnight, 0 to one day less one tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time(i64);
/// `TIME WITH TIME ZONE`: local ticks since midnight and the offset in minutes. Equal, ordered and hashed by
/// [`TimeTz::utc_ticks`] only.
#[derive(Debug, Clone, Copy)]
pub struct TimeTz {
    ticks: i64,
    offset: i16,
}
/// `TIMESTAMP`: ticks since 0001-01-01T00:00:00, 0 to [`MAX_TIMESTAMP_TICKS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(i64);
/// `TIMESTAMP WITH TIME ZONE`: the UTC instant in ticks and the original offset in minutes. Equal, ordered and
/// hashed by the instant only.
#[derive(Debug, Clone, Copy)]
pub struct TimestampTz {
    utc: i64,
    offset: i16,
}
/// `INTERVAL YEAR TO MONTH`: months.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IntervalYm(pub i32);
/// `INTERVAL DAY TO SECOND`: ticks (.NET `TimeSpan.Ticks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IntervalDs(pub i64);

fn parse_error(ty: &'static str, text: &str, reason: &'static str) -> ValueError {
    ValueError::Parse {
        ty,
        text: text.to_string(),
        reason,
    }
}

fn check_offset(ty: &'static str, offset: i16) -> Result<(), ValueError> {
    if (-MAX_OFFSET_MINUTES..=MAX_OFFSET_MINUTES).contains(&offset) {
        Ok(())
    } else {
        Err(ValueError::OutOfRange {
            ty,
            reason: "the offset must be -840 to 840 minutes (±14:00)",
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Reading text.

/// A cursor over ASCII text. Any non-ASCII byte fails the digit and character tests, so it is rejected.
struct Text<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Text<'a> {
    fn new(s: &'a str) -> Text<'a> {
        Text {
            b: s.as_bytes(),
            i: 0,
        }
    }

    fn at_end(&self) -> bool {
        self.i == self.b.len()
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    /// Exactly `n` digits.
    fn fixed(&mut self, n: usize) -> Option<u32> {
        let s = self.b.get(self.i..self.i + n)?;
        if !s.iter().all(u8::is_ascii_digit) {
            return None;
        }
        self.i += n;
        Some(s.iter().fold(0, |v, &d| v * 10 + u32::from(d - b'0')))
    }

    /// One or more digits, as many as there are.
    fn run(&mut self) -> &'a [u8] {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        &self.b[start..self.i]
    }

    fn end(&self) -> Result<(), &'static str> {
        if self.at_end() {
            Ok(())
        } else {
            Err("unexpected text after the value")
        }
    }
}

/// The reasons a date or time text gives when it reads but one of its fields is out of range: ISO SQL's
/// "datetime field overflow" (SQLSTATE `22008`, CrossQL's `CQ-RUN-0005`), not an invalid format (`22007`).
pub const FIELD_OUT_OF_RANGE: &[&str] = &[
    "the year must be 0001 to 9999",
    "the month must be 01 to 12",
    "the month has no such day",
    "the hour must be 00 to 23",
    "the minutes must be 00 to 59",
    "the seconds must be 00 to 59",
    "the offset minutes must be 00 to 59",
    "the offset must be -14:00 to +14:00",
    "the months must be 0 to 11",
];

/// `YYYY-MM-DD` as a day number.
fn read_date(t: &mut Text) -> Result<i32, &'static str> {
    let y = t.fixed(4).ok_or("expected a 4-digit year")?;
    if !t.eat(b'-') {
        return Err("expected '-' after the year");
    }
    let m = t.fixed(2).ok_or("expected a 2-digit month")?;
    if !t.eat(b'-') {
        return Err("expected '-' after the month");
    }
    let d = t.fixed(2).ok_or("expected a 2-digit day")?;
    if y == 0 {
        return Err("the year must be 0001 to 9999");
    }
    if !(1..=12).contains(&m) {
        return Err("the month must be 01 to 12");
    }
    if d == 0 || d > cal::month_len(i64::from(y), m) {
        return Err("the month has no such day");
    }
    // In range: 1 <= y <= 9999.
    Ok((cal::days_from_civil(i64::from(y), m, d) + DAY_NUMBER_1970) as i32)
}

/// `hh:mm:ss[.f…]` with 1 to 7 fraction digits, as ticks since midnight.
fn read_time(t: &mut Text) -> Result<i64, &'static str> {
    let h = t.fixed(2).ok_or("expected a 2-digit hour")?;
    if !t.eat(b':') {
        return Err("expected ':' after the hour");
    }
    let m = t.fixed(2).ok_or("expected 2-digit minutes")?;
    if !t.eat(b':') {
        return Err("expected ':' after the minutes");
    }
    let s = t.fixed(2).ok_or("expected 2-digit seconds")?;
    if h > 23 {
        return Err("the hour must be 00 to 23");
    }
    if m > 59 {
        return Err("the minutes must be 00 to 59");
    }
    if s == 60 {
        return Err("second 60 (a leap second) can't be represented");
    }
    if s > 59 {
        return Err("the seconds must be 00 to 59");
    }
    let mut ticks = i64::from(h) * TICKS_PER_HOUR
        + i64::from(m) * TICKS_PER_MINUTE
        + i64::from(s) * TICKS_PER_SECOND;
    if t.eat(b'.') {
        let f = t.run();
        if f.is_empty() || f.len() > 7 {
            return Err("the fraction of a second must have 1 to 7 digits");
        }
        let mut v = f.iter().fold(0i64, |v, &d| v * 10 + i64::from(d - b'0'));
        for _ in f.len()..7 {
            v *= 10;
        }
        ticks += v;
    }
    Ok(ticks)
}

/// `±hh:mm`, `Z` or `z`, as minutes.
fn read_offset(t: &mut Text) -> Result<i16, &'static str> {
    if t.eat(b'Z') || t.eat(b'z') {
        return Ok(0);
    }
    let sign: i16 = if t.eat(b'+') {
        1
    } else if t.eat(b'-') {
        -1
    } else {
        return Err("expected an offset: +hh:mm, -hh:mm or Z");
    };
    let h = t.fixed(2).ok_or("expected a 2-digit offset hour")?;
    if !t.eat(b':') {
        return Err("expected ':' in the offset");
    }
    let m = t.fixed(2).ok_or("expected 2-digit offset minutes")?;
    if t.peek() == Some(b':') {
        return Err("the offset must be whole minutes");
    }
    if m > 59 {
        return Err("the offset minutes must be 00 to 59");
    }
    let total = h * 60 + m;
    if total > 840 {
        return Err("the offset must be -14:00 to +14:00");
    }
    if sign < 0 && total == 0 {
        // RFC 3339, section 4.3: -00:00 means the local offset is unknown, which a stored offset can't say.
        return Err("-00:00 (an unknown local offset) can't be stored; write +00:00 or Z");
    }
    // total <= 840 fits in i16.
    Ok(sign * total as i16)
}

/// The date, the `' '`, `'T'` or `'t'` separator and the time, as ticks.
fn read_timestamp(t: &mut Text) -> Result<i64, &'static str> {
    let day = read_date(t)?;
    if !t.eat(b' ') && !t.eat(b'T') && !t.eat(b't') {
        return Err("expected ' ' or 'T' between the date and the time");
    }
    Ok(i64::from(day) * TICKS_PER_DAY + read_time(t)?)
}

/// Digits with no leading zero (except `0` itself), at most `max` of them.
fn read_unpadded(t: &mut Text, max: usize) -> Result<i64, &'static str> {
    let d = t.run();
    if d.is_empty() {
        return Err("expected digits");
    }
    if d.len() > 1 && d[0] == b'0' {
        return Err("a number has no leading zeros");
    }
    if d.len() > max {
        return Err("the value is out of range");
    }
    Ok(d.iter().fold(0i64, |v, &c| v * 10 + i64::from(c - b'0')))
}

// ---------------------------------------------------------------------------------------------------------------
// Writing text.

fn push_date(out: &mut String, day: i32) {
    let (y, m, d) = cal::civil_from_days(i64::from(day) - DAY_NUMBER_1970);
    let _ = write!(out, "{y:04}-{m:02}-{d:02}");
}

/// `hh:mm:ss[.fffffff]`, trailing fraction zeros removed. `ticks` is 0 to one day less one tick.
fn push_time(out: &mut String, ticks: i64) {
    let (h, rest) = (ticks / TICKS_PER_HOUR, ticks % TICKS_PER_HOUR);
    let (m, rest) = (rest / TICKS_PER_MINUTE, rest % TICKS_PER_MINUTE);
    let (s, frac) = (rest / TICKS_PER_SECOND, rest % TICKS_PER_SECOND);
    let _ = write!(out, "{h:02}:{m:02}:{s:02}");
    if frac != 0 {
        let digits = format!("{frac:07}");
        out.push('.');
        out.push_str(digits.trim_end_matches('0'));
    }
}

/// `±hh:mm`; zero is `+00:00`.
fn push_offset(out: &mut String, minutes: i16) {
    let sign = if minutes < 0 { '-' } else { '+' };
    let a = minutes.unsigned_abs();
    let _ = write!(out, "{sign}{:02}:{:02}", a / 60, a % 60);
}

// ---------------------------------------------------------------------------------------------------------------

impl Date {
    /// A day number, 0 (0001-01-01) to [`MAX_DAY`] (9999-12-31).
    pub fn new(day: i32) -> Result<Date, ValueError> {
        if (0..=MAX_DAY).contains(&day) {
            Ok(Date(day))
        } else {
            Err(ValueError::OutOfRange {
                ty: DATE,
                reason: "the day number must be 0 to 3,652,058",
            })
        }
    }

    pub fn day(self) -> i32 {
        self.0
    }

    /// The date of year `y` (1 to 9999), month `m` (1 to 12) and day `d` of the proleptic Gregorian calendar.
    pub fn from_ymd(y: i32, m: u32, d: u32) -> Result<Date, ValueError> {
        if !(1..=9999).contains(&y) {
            return Err(ValueError::OutOfRange {
                ty: DATE,
                reason: "the year must be 1 to 9999",
            });
        }
        if !(1..=12).contains(&m) {
            return Err(ValueError::OutOfRange {
                ty: DATE,
                reason: "the month must be 1 to 12",
            });
        }
        if d == 0 || d > cal::month_len(i64::from(y), m) {
            return Err(ValueError::OutOfRange {
                ty: DATE,
                reason: "the month has no such day",
            });
        }
        // In range: 0 to MAX_DAY.
        Ok(Date(
            (cal::days_from_civil(i64::from(y), m, d) + DAY_NUMBER_1970) as i32,
        ))
    }

    /// The `(year, month, day)` of the date.
    pub fn ymd(self) -> (i32, u32, u32) {
        let (y, m, d) = cal::civil_from_days(i64::from(self.0) - DAY_NUMBER_1970);
        // A valid Date's year is 1 to 9999.
        (y as i32, m, d)
    }

    /// `YYYY-MM-DD`.
    pub fn parse(text: &str) -> Result<Date, ValueError> {
        let mut t = Text::new(text);
        read_date(&mut t)
            .and_then(|d| t.end().map(|()| Date(d)))
            .map_err(|r| parse_error(DATE, text, r))
    }

    /// `YYYY-MM-DD`.
    pub fn to_text(self) -> String {
        let mut out = String::with_capacity(10);
        push_date(&mut out, self.0);
        out
    }
}

impl Time {
    /// Ticks since midnight, 0 to [`TICKS_PER_DAY`] − 1.
    pub fn new(ticks: i64) -> Result<Time, ValueError> {
        if (0..TICKS_PER_DAY).contains(&ticks) {
            Ok(Time(ticks))
        } else {
            Err(ValueError::OutOfRange {
                ty: TIME,
                reason: "the ticks must be 0 to 863,999,999,999",
            })
        }
    }

    pub fn ticks(self) -> i64 {
        self.0
    }

    /// `hh:mm:ss[.fffffff]`.
    pub fn parse(text: &str) -> Result<Time, ValueError> {
        let mut t = Text::new(text);
        read_time(&mut t)
            .and_then(|v| t.end().map(|()| Time(v)))
            .map_err(|r| parse_error(TIME, text, r))
    }

    /// `hh:mm:ss[.fffffff]`, trailing fraction zeros removed.
    pub fn to_text(self) -> String {
        let mut out = String::with_capacity(16);
        push_time(&mut out, self.0);
        out
    }
}

impl TimeTz {
    /// Local ticks since midnight (as [`Time`]) and an offset of −840 to 840 minutes.
    pub fn new(ticks: i64, offset: i16) -> Result<TimeTz, ValueError> {
        if !(0..TICKS_PER_DAY).contains(&ticks) {
            return Err(ValueError::OutOfRange {
                ty: TIME_TZ,
                reason: "the ticks must be 0 to 863,999,999,999",
            });
        }
        check_offset(TIME_TZ, offset)?;
        Ok(TimeTz { ticks, offset })
    }

    pub fn ticks(self) -> i64 {
        self.ticks
    }

    pub fn offset(self) -> i16 {
        self.offset
    }

    /// UTC time of day: (ticks − offset × TICKS_PER_MINUTE) mod one day. Equality and the key use this.
    pub fn utc_ticks(self) -> i64 {
        (self.ticks - i64::from(self.offset) * TICKS_PER_MINUTE).rem_euclid(TICKS_PER_DAY)
    }

    /// `hh:mm:ss[.fffffff]±hh:mm`, or `Z` for `+00:00`.
    pub fn parse(text: &str) -> Result<TimeTz, ValueError> {
        fn read(t: &mut Text) -> Result<TimeTz, &'static str> {
            let ticks = read_time(t)?;
            let offset = read_offset(t)?;
            t.end()?;
            Ok(TimeTz { ticks, offset })
        }
        read(&mut Text::new(text)).map_err(|r| parse_error(TIME_TZ, text, r))
    }

    /// `hh:mm:ss[.fffffff]±hh:mm`.
    pub fn to_text(self) -> String {
        let mut out = String::with_capacity(22);
        push_time(&mut out, self.ticks);
        push_offset(&mut out, self.offset);
        out
    }
}

impl PartialEq for TimeTz {
    fn eq(&self, other: &TimeTz) -> bool {
        self.utc_ticks() == other.utc_ticks()
    }
}
impl Eq for TimeTz {}
impl PartialOrd for TimeTz {
    fn partial_cmp(&self, other: &TimeTz) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for TimeTz {
    /// By UTC time of day.
    fn cmp(&self, other: &TimeTz) -> Ordering {
        self.utc_ticks().cmp(&other.utc_ticks())
    }
}
impl Hash for TimeTz {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.utc_ticks().hash(state);
    }
}

impl Timestamp {
    /// Ticks since 0001-01-01T00:00:00, 0 to [`MAX_TIMESTAMP_TICKS`].
    pub fn new(ticks: i64) -> Result<Timestamp, ValueError> {
        if (0..=MAX_TIMESTAMP_TICKS).contains(&ticks) {
            Ok(Timestamp(ticks))
        } else {
            Err(ValueError::OutOfRange {
                ty: TIMESTAMP,
                reason: "the ticks must be 0 to 3,155,378,975,999,999,999",
            })
        }
    }

    pub fn ticks(self) -> i64 {
        self.0
    }

    /// The timestamp of a date and a time of day.
    pub fn from_date_time(date: Date, time: Time) -> Timestamp {
        Timestamp(i64::from(date.0) * TICKS_PER_DAY + time.0)
    }

    /// The date part.
    pub fn date(self) -> Date {
        // At most MAX_DAY.
        Date((self.0 / TICKS_PER_DAY) as i32)
    }

    /// The time of day part.
    pub fn time(self) -> Time {
        Time(self.0 % TICKS_PER_DAY)
    }

    /// `YYYY-MM-DD hh:mm:ss[.fffffff]`, or with `T` instead of the space.
    pub fn parse(text: &str) -> Result<Timestamp, ValueError> {
        let mut t = Text::new(text);
        read_timestamp(&mut t)
            .and_then(|v| t.end().map(|()| Timestamp(v)))
            .map_err(|r| parse_error(TIMESTAMP, text, r))
    }

    /// `YYYY-MM-DD hh:mm:ss[.fffffff]`.
    pub fn to_text(self) -> String {
        let mut out = String::with_capacity(27);
        push_date(&mut out, self.date().0);
        out.push(' ');
        push_time(&mut out, self.time().0);
        out
    }
}

impl TimestampTz {
    /// A UTC instant in ticks and an offset of −840 to 840 minutes. Both the instant and the local time, the
    /// instant plus the offset, must be in `TIMESTAMP`'s range, as .NET's `DateTimeOffset` requires
    /// (<https://learn.microsoft.com/en-us/dotnet/api/system.datetimeoffset.-ctor>).
    pub fn new(utc: i64, offset: i16) -> Result<TimestampTz, ValueError> {
        if !(0..=MAX_TIMESTAMP_TICKS).contains(&utc) {
            return Err(ValueError::OutOfRange {
                ty: TIMESTAMP_TZ,
                reason: "the UTC instant is outside 0001-01-01 to 9999-12-31",
            });
        }
        check_offset(TIMESTAMP_TZ, offset)?;
        let local = utc + i64::from(offset) * TICKS_PER_MINUTE;
        if !(0..=MAX_TIMESTAMP_TICKS).contains(&local) {
            return Err(ValueError::OutOfRange {
                ty: TIMESTAMP_TZ,
                reason: "the local time (instant + offset) is outside 0001-01-01 to 9999-12-31",
            });
        }
        Ok(TimestampTz { utc, offset })
    }

    pub fn utc(self) -> i64 {
        self.utc
    }

    pub fn offset(self) -> i16 {
        self.offset
    }

    /// The value whose local time is `local` at `offset` minutes from UTC.
    pub fn from_local(local: Timestamp, offset: i16) -> Result<TimestampTz, ValueError> {
        check_offset(TIMESTAMP_TZ, offset)?;
        TimestampTz::new(local.0 - i64::from(offset) * TICKS_PER_MINUTE, offset)
    }

    /// The local time: the instant plus the offset.
    pub fn local(self) -> Timestamp {
        Timestamp(self.utc + i64::from(self.offset) * TICKS_PER_MINUTE)
    }

    /// The instant `utc_ticks` with the offset that `zone` has at that instant. Fails with `OutOfRange` when that
    /// offset is not a whole number of minutes (local mean time offsets such as New York's −4:56:02 before 1883),
    /// because the stored offset is in minutes, or when it is beyond ±14:00 (Asia/Manila's −15:56:08 before 1845).
    pub fn at_zone(utc_ticks: i64, zone: &tz::Zone) -> Result<TimestampTz, ValueError> {
        let off = zone.offset_at(utc_ticks).offset_seconds;
        if off % 60 != 0 {
            return Err(ValueError::OutOfRange {
                ty: TIMESTAMP_TZ,
                reason: "the zone's UTC offset at this instant is not a whole number of minutes",
            });
        }
        let minutes = i16::try_from(off / 60).map_err(|_| ValueError::OutOfRange {
            ty: TIMESTAMP_TZ,
            reason: "the offset must be -840 to 840 minutes (±14:00)",
        })?;
        TimestampTz::new(utc_ticks, minutes)
    }

    /// `YYYY-MM-DD hh:mm:ss[.fffffff]±hh:mm`, with `T` allowed for the space and `Z` for `+00:00`. The local
    /// time and the UTC instant must both be in range.
    pub fn parse(text: &str) -> Result<TimestampTz, ValueError> {
        fn read(t: &mut Text) -> Result<TimestampTz, &'static str> {
            let local = read_timestamp(t)?;
            let offset = read_offset(t)?;
            t.end()?;
            let utc = local - i64::from(offset) * TICKS_PER_MINUTE;
            if !(0..=MAX_TIMESTAMP_TICKS).contains(&utc) {
                return Err("the UTC instant is outside 0001-01-01 to 9999-12-31");
            }
            Ok(TimestampTz { utc, offset })
        }
        read(&mut Text::new(text)).map_err(|r| parse_error(TIMESTAMP_TZ, text, r))
    }

    /// The local time followed by `±hh:mm`: `2026-12-09 10:00:00+01:00`.
    pub fn to_text(self) -> String {
        let mut out = self.local().to_text();
        push_offset(&mut out, self.offset);
        out
    }
}

impl PartialEq for TimestampTz {
    fn eq(&self, other: &TimestampTz) -> bool {
        self.utc == other.utc
    }
}
impl Eq for TimestampTz {}
impl PartialOrd for TimestampTz {
    fn partial_cmp(&self, other: &TimestampTz) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for TimestampTz {
    /// By instant.
    fn cmp(&self, other: &TimestampTz) -> Ordering {
        self.utc.cmp(&other.utc)
    }
}
impl Hash for TimestampTz {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.utc.hash(state);
    }
}

impl IntervalYm {
    /// `[-]Y-M`: years with no leading zeros, then months 0 to 11 (`1-2`, `-0-3`). The SQL standard's year-month
    /// interval literal form (ISO/IEC 9075-2, `<interval literal>`), with the sign applying to the whole interval.
    pub fn parse(text: &str) -> Result<IntervalYm, ValueError> {
        fn read(t: &mut Text) -> Result<i32, &'static str> {
            let neg = t.eat(b'-');
            let y = read_unpadded(t, 10)?;
            if !t.eat(b'-') {
                return Err("expected '-' between the years and the months");
            }
            let m = read_unpadded(t, 2)?;
            t.end()?;
            if m > 11 {
                return Err("the months must be 0 to 11");
            }
            let total = y * 12 + m;
            if neg && total == 0 {
                return Err("zero has no sign: it is 0-0");
            }
            let v = if neg { -total } else { total };
            i32::try_from(v).map_err(|_| "the value is out of range (a 32-bit count of months)")
        }
        read(&mut Text::new(text))
            .map(IntervalYm)
            .map_err(|r| parse_error(INTERVAL_YM, text, r))
    }

    /// `[-]Y-M`.
    pub fn to_text(self) -> String {
        let v = i64::from(self.0);
        let sign = if v < 0 { "-" } else { "" };
        let a = v.abs();
        format!("{sign}{}-{}", a / 12, a % 12)
    }
}

impl IntervalDs {
    /// `[-]D hh:mm:ss[.fffffff]`: days with no leading zeros, then a time of day. The SQL standard's day-time
    /// interval literal form (ISO/IEC 9075-2, `<interval literal>`), with the sign applying to the whole interval.
    pub fn parse(text: &str) -> Result<IntervalDs, ValueError> {
        fn read(t: &mut Text) -> Result<i64, &'static str> {
            let neg = t.eat(b'-');
            let d = read_unpadded(t, 8)?;
            if !t.eat(b' ') {
                return Err("expected ' ' between the days and the time");
            }
            let time = read_time(t)?;
            t.end()?;
            let total = i128::from(d) * i128::from(TICKS_PER_DAY) + i128::from(time);
            if neg && total == 0 {
                return Err("zero has no sign: it is 0 00:00:00");
            }
            let v = if neg { -total } else { total };
            i64::try_from(v).map_err(|_| "the value is out of range (a 64-bit count of ticks)")
        }
        read(&mut Text::new(text))
            .map(IntervalDs)
            .map_err(|r| parse_error(INTERVAL_DS, text, r))
    }

    /// `[-]D hh:mm:ss[.fffffff]`.
    pub fn to_text(self) -> String {
        let sign = if self.0 < 0 { "-" } else { "" };
        let a = self.0.unsigned_abs();
        let per_day = TICKS_PER_DAY.unsigned_abs();
        let mut out = format!("{sign}{} ", a / per_day);
        // The remainder is below one day.
        push_time(&mut out, (a % per_day) as i64);
        out
    }
}
