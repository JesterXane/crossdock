//! Dates, times and intervals: the session time zone, datetime arithmetic, `EXTRACT`, `AT TIME ZONE` and the
//! datetime conversions. Every value is in DB 23's ticks (100 ns) on the proleptic Gregorian calendar.

use std::cmp::Ordering;

use crossdb_types::num::Decimal;
use crossdb_types::time::tz::{self, LocalTimePolicy, Zone};
use crossdb_types::time::{
    Date, IntervalDs, IntervalYm, TICKS_PER_DAY, TICKS_PER_HOUR, TICKS_PER_MINUTE,
    TICKS_PER_SECOND, Time, TimeTz, Timestamp, TimestampTz,
};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use super::num::{self, Op};
use crate::error::{ExecError, Result};

/// A time zone: an IANA zone, or a fixed offset from UTC in minutes (positive east of Greenwich, as ISO 8601
/// writes it).
#[derive(Clone, Copy, Debug)]
pub enum TimeZone {
    Fixed(i16),
    Named(Zone),
}

impl Default for TimeZone {
    fn default() -> TimeZone {
        TimeZone::Fixed(0)
    }
}

impl TimeZone {
    /// An IANA zone name (`Europe/Paris`, `UTC`) or an ISO 8601 offset (`+01:00`, `-0530`, `+05`, `Z`).
    /// `CQ-RUN-0011` for anything else.
    pub fn parse(text: &str) -> Result<TimeZone> {
        let t = text.trim();
        if let Some(z) = tz::zone(t) {
            return Ok(TimeZone::Named(z));
        }
        if t.eq_ignore_ascii_case("z") {
            return Ok(TimeZone::Fixed(0));
        }
        let bad = || ExecError::invalid_argument(format!("'{text}' is not a time zone"));
        let (sign, rest) = match t.as_bytes().first() {
            Some(b'+') => (1, &t[1..]),
            Some(b'-') => (-1, &t[1..]),
            _ => return Err(bad()),
        };
        let digits: String = rest.chars().filter(|c| *c != ':').collect();
        if !digits.chars().all(|c| c.is_ascii_digit()) || !(rest.len() == 2 || digits.len() == 4) {
            return Err(bad());
        }
        let h: i16 = digits
            .get(0..2)
            .and_then(|d| d.parse().ok())
            .ok_or_else(bad)?;
        let m: i16 = if digits.len() == 4 {
            digits[2..4].parse().map_err(|_| bad())?
        } else {
            0
        };
        let off = sign * (h * 60 + m);
        if m >= 60 || !(-840..=840).contains(&off) {
            return Err(bad());
        }
        Ok(TimeZone::Fixed(off))
    }

    /// The instant in this zone: its UTC time with the zone's offset at that instant.
    pub fn at(&self, utc: i64) -> Result<TimestampTz> {
        Ok(match self {
            TimeZone::Fixed(o) => TimestampTz::new(utc, *o)?,
            TimeZone::Named(z) => TimestampTz::at_zone(utc, z)?,
        })
    }

    /// The UTC instant of a local time here. A local time a transition skips or repeats resolves as TC39
    /// Temporal's `compatible` option does: the later offset in a gap, the earlier instant in an overlap.
    pub fn local_to_utc(&self, local: i64) -> Result<i64> {
        Ok(match self {
            TimeZone::Fixed(o) => local - i64::from(*o) * TICKS_PER_MINUTE,
            TimeZone::Named(z) => z.local_to_utc(local, LocalTimePolicy::Compatible)?,
        })
    }

    /// The offset, in whole minutes, in effect at an instant.
    pub fn offset_at(&self, utc: i64) -> Result<i16> {
        Ok(self.at(utc)?.offset())
    }
}

fn err_dt(e: crossdb_types::error::ValueError) -> ExecError {
    ExecError::datetime_field(e.to_string())
}

/// Converts between the datetime types. `TIMESTAMP` and `DATE` are local times in the session zone when they
/// meet a `TIMESTAMPTZ`; a `TIME` gets the session zone's offset at `now` when it becomes a `TIMETZ`, as
/// PostgreSQL does ([Date/Time Types](https://www.postgresql.org/docs/current/datatype-datetime.html)).
pub fn convert(v: &Value, ty: &Type, zone: &TimeZone, now: i64) -> Result<Option<Value>> {
    let local = |ts: &TimestampTz| -> Result<Timestamp> { Ok(zone.at(ts.utc())?.local()) };
    Ok(Some(match (v, ty) {
        (Value::Date(d), Type::Timestamp) => {
            Value::Timestamp(Timestamp::from_date_time(*d, Time::new(0)?))
        }
        (Value::Date(d), Type::TimestampTz) => {
            let l = Timestamp::from_date_time(*d, Time::new(0)?);
            Value::TimestampTz(zone.at(zone.local_to_utc(l.ticks())?)?)
        }
        (Value::Timestamp(t), Type::Date) => Value::Date(t.date()),
        (Value::Timestamp(t), Type::Time) => Value::Time(t.time()),
        (Value::Timestamp(t), Type::TimestampTz) => {
            Value::TimestampTz(zone.at(zone.local_to_utc(t.ticks())?)?)
        }
        (Value::TimestampTz(t), Type::Timestamp) => Value::Timestamp(local(t)?),
        (Value::TimestampTz(t), Type::Date) => Value::Date(local(t)?.date()),
        (Value::TimestampTz(t), Type::Time) => Value::Time(local(t)?.time()),
        (Value::TimestampTz(t), Type::TimeTz) => {
            let z = zone.at(t.utc())?;
            Value::TimeTz(TimeTz::new(z.local().time().ticks(), z.offset())?)
        }
        (Value::Time(t), Type::TimeTz) => {
            Value::TimeTz(TimeTz::new(t.ticks(), zone.offset_at(now)?)?)
        }
        (Value::TimeTz(t), Type::Time) => Value::Time(Time::new(t.ticks())?),
        _ => return Ok(None),
    }))
}

/// Months added to a date, clamping the day to the month's length (`2024-01-31 + 1 month` is `2024-02-29`), as
/// PostgreSQL does ([Date/Time Functions](https://www.postgresql.org/docs/current/functions-datetime.html)).
fn add_months(d: Date, months: i64) -> Result<Date> {
    let (y, m, day) = d.ymd();
    let total = i64::from(y) * 12 + i64::from(m) - 1 + months;
    let (ny, nm) = (total.div_euclid(12), total.rem_euclid(12) as u32 + 1);
    let ny =
        i32::try_from(ny).map_err(|_| ExecError::datetime_field("the date is out of range"))?;
    let mut nd = day;
    loop {
        match Date::from_ymd(ny, nm, nd) {
            Ok(x) => return Ok(x),
            Err(_) if nd > 28 => nd -= 1,
            Err(e) => return Err(err_dt(e)),
        }
    }
}

fn add_ticks_ts(t: Timestamp, ticks: i64) -> Result<Timestamp> {
    let n = t
        .ticks()
        .checked_add(ticks)
        .ok_or_else(|| ExecError::datetime_field("the timestamp is out of range"))?;
    Timestamp::new(n).map_err(err_dt)
}

/// Wraps a time of day into 0 to 24 hours.
fn wrap_time(ticks: i64) -> i64 {
    ticks.rem_euclid(TICKS_PER_DAY)
}

/// `a op b` for datetimes and intervals, per the binder's `arithmetic` rules (`crossdb-bind/src/types.rs`).
pub fn arith(op: Op, a: &Value, b: &Value, ty: &Type, zone: &TimeZone) -> Result<Value> {
    let sign = if op == Op::Sub { -1 } else { 1 };
    let range = || ExecError::datetime_field("the result is out of range");
    Ok(match (a, b) {
        (Value::Date(d), Value::IntervalYm(i)) => {
            Value::Date(add_months(*d, sign * i64::from(i.0))?)
        }
        (Value::IntervalYm(i), Value::Date(d)) => Value::Date(add_months(*d, i64::from(i.0))?),
        (Value::Date(d), Value::IntervalDs(i)) => {
            let t = Timestamp::from_date_time(*d, Time::new(0)?);
            Value::Timestamp(add_ticks_ts(t, sign * i.0)?)
        }
        (Value::IntervalDs(i), Value::Date(d)) => Value::Timestamp(add_ticks_ts(
            Timestamp::from_date_time(*d, Time::new(0)?),
            i.0,
        )?),
        (Value::Timestamp(t), Value::IntervalYm(i))
        | (Value::IntervalYm(i), Value::Timestamp(t)) => {
            let m = if matches!(a, Value::Timestamp(_)) {
                sign
            } else {
                1
            } * i64::from(i.0);
            Value::Timestamp(Timestamp::from_date_time(
                add_months(t.date(), m)?,
                t.time(),
            ))
        }
        (Value::Timestamp(t), Value::IntervalDs(i)) => {
            Value::Timestamp(add_ticks_ts(*t, sign * i.0)?)
        }
        (Value::IntervalDs(i), Value::Timestamp(t)) => Value::Timestamp(add_ticks_ts(*t, i.0)?),
        (Value::TimestampTz(t), Value::IntervalYm(i))
        | (Value::IntervalYm(i), Value::TimestampTz(t)) => {
            // Months move the local date in the session zone, keeping the local time of day.
            let m = if matches!(a, Value::TimestampTz(_)) {
                sign
            } else {
                1
            } * i64::from(i.0);
            let l = zone.at(t.utc())?.local();
            let n = Timestamp::from_date_time(add_months(l.date(), m)?, l.time());
            Value::TimestampTz(zone.at(zone.local_to_utc(n.ticks())?)?)
        }
        (Value::TimestampTz(t), Value::IntervalDs(i))
        | (Value::IntervalDs(i), Value::TimestampTz(t)) => {
            let s = if matches!(a, Value::TimestampTz(_)) {
                sign
            } else {
                1
            };
            let u = t.utc().checked_add(s * i.0).ok_or_else(range)?;
            Value::TimestampTz(zone.at(u)?)
        }
        (Value::Time(t), Value::IntervalDs(i)) => {
            Value::Time(Time::new(wrap_time(t.ticks() + sign * i.0))?)
        }
        (Value::TimeTz(t), Value::IntervalDs(i)) => {
            Value::TimeTz(TimeTz::new(wrap_time(t.ticks() + sign * i.0), t.offset())?)
        }
        (Value::IntervalYm(x), Value::IntervalYm(y)) => Value::IntervalYm(IntervalYm(
            if sign > 0 {
                x.0.checked_add(y.0)
            } else {
                x.0.checked_sub(y.0)
            }
            .ok_or_else(range)?,
        )),
        (Value::IntervalDs(x), Value::IntervalDs(y)) => Value::IntervalDs(IntervalDs(
            if sign > 0 {
                x.0.checked_add(y.0)
            } else {
                x.0.checked_sub(y.0)
            }
            .ok_or_else(range)?,
        )),
        (Value::IntervalYm(_) | Value::IntervalDs(_), n) if num::is_numeric_value(n) => {
            scale(a, n, op)?
        }
        (n, Value::IntervalYm(_) | Value::IntervalDs(_)) if num::is_numeric_value(n) => {
            scale(b, n, op)?
        }
        _ if op == Op::Sub && *ty == Type::IntervalDs => {
            let (x, y) = (instant(a, zone)?, instant(b, zone)?);
            Value::IntervalDs(IntervalDs(x.checked_sub(y).ok_or_else(range)?))
        }
        _ => {
            return Err(ExecError::internal(format!(
                "{} and {} have no datetime arithmetic",
                a.kind(),
                b.kind()
            )));
        }
    })
}

/// A point in time as ticks, for subtraction: UTC for time-zone values, local otherwise (a `TIMESTAMP` minus a
/// `TIMESTAMPTZ` reads the `TIMESTAMP` in the session zone).
fn instant(v: &Value, zone: &TimeZone) -> Result<i64> {
    Ok(match v {
        Value::Date(d) => i64::from(d.day()) * TICKS_PER_DAY,
        Value::Timestamp(t) => t.ticks(),
        Value::TimestampTz(t) => zone.at(t.utc())?.local().ticks(),
        Value::Time(t) => t.ticks(),
        Value::TimeTz(t) => t.utc_ticks(),
        _ => {
            return Err(ExecError::internal(format!(
                "{} is not a datetime",
                v.kind()
            )));
        }
    })
}

/// An interval times or divided by a number, rounding half away from zero to whole months or ticks.
fn scale(interval: &Value, n: &Value, op: Op) -> Result<Value> {
    let factor = num::to_decimal(n)?;
    let range = || ExecError::datetime_field("the interval is out of range");
    let apply = |x: i64| -> Result<i64> {
        let d = Decimal::new(i128::from(x), 0)?;
        let r = match (&factor, op) {
            (Some(f), Op::Div) => d.checked_div(*f, 0, num::ROUND),
            (Some(f), _) => d.checked_mul(*f).and_then(|p| p.rescale(0, num::ROUND)),
            (None, _) => {
                let f = num::to_f64(n).ok_or_else(range)?;
                if op == Op::Div && f == 0.0 {
                    return Err(ExecError::division_by_zero("division by zero"));
                }
                let y = if op == Op::Div {
                    x as f64 / f
                } else {
                    x as f64 * f
                };
                if !y.is_finite() || y.abs() >= 9.2e18 {
                    return Err(range());
                }
                return Ok(y.round() as i64);
            }
        };
        let r = r.map_err(|e| match e {
            crossdb_types::error::ValueError::DivisionByZero => {
                ExecError::division_by_zero("division by zero")
            }
            _ => range(),
        })?;
        i64::try_from(r.coefficient()).map_err(|_| range())
    };
    Ok(match interval {
        Value::IntervalYm(i) => Value::IntervalYm(IntervalYm(
            i32::try_from(apply(i64::from(i.0))?).map_err(|_| range())?,
        )),
        Value::IntervalDs(i) => Value::IntervalDs(IntervalDs(apply(i.0)?)),
        _ => return Err(ExecError::internal("scale of a non-interval")),
    })
}

/// `EXTRACT(field FROM v)`: `INT32`, or `DECIMAL(9, 7)` for `second` (seconds with the fraction). A
/// `TIMESTAMPTZ` is read in the session zone; `timezone_hour` and `timezone_minute` give that offset's parts.
pub fn extract(field: &str, v: &Value, zone: &TimeZone) -> Result<Value> {
    let bad = || ExecError::datetime_field(format!("{} has no {field} field", v.kind()));
    let sec_of = |ticks_in_minute: i64| -> Result<Value> {
        Ok(Value::Decimal(Decimal::new(
            i128::from(ticks_in_minute),
            7,
        )?))
    };
    // (date, ticks of the day, offset in minutes)
    let (date, tod, off): (Option<Date>, Option<i64>, Option<i16>) = match v {
        Value::Date(d) => (Some(*d), None, None),
        Value::Timestamp(t) => (Some(t.date()), Some(t.time().ticks()), None),
        Value::TimestampTz(t) => {
            let z = zone.at(t.utc())?;
            (
                Some(z.local().date()),
                Some(z.local().time().ticks()),
                Some(z.offset()),
            )
        }
        Value::Time(t) => (None, Some(t.ticks()), None),
        Value::TimeTz(t) => (None, Some(t.ticks()), Some(t.offset())),
        Value::IntervalYm(i) => {
            let r = match field {
                "year" => i.0 / 12,
                "month" => i.0 % 12,
                _ => return Err(bad()),
            };
            return Ok(Value::Int32(r));
        }
        Value::IntervalDs(i) => {
            let t = i.0;
            return match field {
                "day" => Ok(Value::Int32((t / TICKS_PER_DAY) as i32)),
                "hour" => Ok(Value::Int32(((t % TICKS_PER_DAY) / TICKS_PER_HOUR) as i32)),
                "minute" => Ok(Value::Int32(
                    ((t % TICKS_PER_HOUR) / TICKS_PER_MINUTE) as i32,
                )),
                "second" => sec_of(t % TICKS_PER_MINUTE),
                _ => Err(bad()),
            };
        }
        _ => return Err(bad()),
    };
    Ok(match field {
        "year" | "month" | "day" => {
            let (y, m, d) = date.ok_or_else(bad)?.ymd();
            Value::Int32(match field {
                "year" => y,
                "month" => m as i32,
                _ => d as i32,
            })
        }
        "hour" => Value::Int32((tod.ok_or_else(bad)? / TICKS_PER_HOUR) as i32),
        "minute" => {
            Value::Int32(((tod.ok_or_else(bad)? % TICKS_PER_HOUR) / TICKS_PER_MINUTE) as i32)
        }
        "second" => sec_of(tod.ok_or_else(bad)? % TICKS_PER_MINUTE)?,
        "timezone_hour" => Value::Int32(i32::from(off.ok_or_else(bad)? / 60)),
        "timezone_minute" => Value::Int32(i32::from(off.ok_or_else(bad)? % 60)),
        _ => return Err(bad()),
    })
}

/// `v AT TIME ZONE zone`: the same instant shown in `zone`. A `TIMETZ` takes the zone's offset at `now`.
pub fn at_zone(v: &Value, zone: &TimeZone, session: &TimeZone, now: i64) -> Result<Value> {
    Ok(match v {
        Value::TimestampTz(t) => Value::TimestampTz(zone.at(t.utc())?),
        Value::Timestamp(t) => Value::TimestampTz(zone.at(session.local_to_utc(t.ticks())?)?),
        Value::TimeTz(t) => {
            let off = zone.offset_at(now)?;
            let local = wrap_time(t.utc_ticks() + i64::from(off) * TICKS_PER_MINUTE);
            Value::TimeTz(TimeTz::new(local, off)?)
        }
        Value::Time(t) => {
            let tz = TimeTz::new(t.ticks(), session.offset_at(now)?)?;
            return at_zone(&Value::TimeTz(tz), zone, session, now);
        }
        _ => return Err(ExecError::internal(format!("AT TIME ZONE on {}", v.kind()))),
    })
}

/// `OVERLAPS`, with PostgreSQL's meaning (the ISO 9075 rule it follows is not verified against the ISO text): two periods, each a start and an end (or a length), overlap. The ends are swapped
/// when the end is before the start; NULL ends follow the standard's rules.
pub fn overlaps(
    a: (Option<Value>, Option<Value>),
    b: (Option<Value>, Option<Value>),
    zone: &TimeZone,
) -> Result<Option<bool>> {
    let norm = |p: (Option<Value>, Option<Value>)| -> Result<(Option<i64>, Option<i64>)> {
        let s = p.0.as_ref().map(|v| instant(v, zone)).transpose()?;
        let e = match &p.1 {
            Some(Value::IntervalDs(_) | Value::IntervalYm(_)) => match &p.0 {
                Some(start) => Some(instant(
                    &arith(Op::Add, start, p.1.as_ref().unwrap(), &Type::Any, zone)?,
                    zone,
                )?),
                None => None,
            },
            Some(v) => Some(instant(v, zone)?),
            None => None,
        };
        Ok(match (s, e) {
            (Some(x), Some(y)) if y < x => (Some(y), Some(x)),
            (None, Some(y)) => (Some(y), None),
            other => other,
        })
    };
    let ((s1, e1), (s2, e2)) = (norm(a)?, norm(b)?);
    // (S1 > S2 AND NOT (S1 >= E2 AND E1 >= E2)) OR (S2 > S1 AND NOT (S2 >= E1 AND E2 >= E1)) OR (S1 = S2 AND
    // (E1 <> E2 OR E1 = E2))
    let gt = |x: Option<i64>, y: Option<i64>| Some(x? > y?);
    let ge = |x: Option<i64>, y: Option<i64>| Some(x? >= y?);
    let eq = |x: Option<i64>, y: Option<i64>| Some(x? == y?);
    let and = |x: Option<bool>, y: Option<bool>| match (x, y) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    };
    let or = |x: Option<bool>, y: Option<bool>| match (x, y) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    };
    let not = |x: Option<bool>| x.map(|b| !b);
    let c1 = and(gt(s1, s2), not(and(ge(s1, e2), ge(e1, e2))));
    let c2 = and(gt(s2, s1), not(and(ge(s2, e1), ge(e2, e1))));
    let c3 = and(eq(s1, s2), or(not(eq(e1, e2)), eq(e1, e2)));
    Ok(or(or(c1, c2), c3))
}

/// The order of two datetime values of different types (`DATE` against `TIMESTAMP`, a `TIMESTAMP` against a
/// `TIMESTAMPTZ` in the session zone, `TIME` against `TIMETZ`).
pub fn cmp(a: &Value, b: &Value, zone: &TimeZone) -> Option<Ordering> {
    let utc = |v: &Value| -> Option<i64> {
        Some(match v {
            Value::Date(d) => zone.local_to_utc(i64::from(d.day()) * TICKS_PER_DAY).ok()?,
            Value::Timestamp(t) => zone.local_to_utc(t.ticks()).ok()?,
            Value::TimestampTz(t) => t.utc(),
            _ => return None,
        })
    };
    match (a, b) {
        (Value::Time(x), Value::TimeTz(y)) => Some(x.ticks().cmp(&y.utc_ticks())),
        (Value::TimeTz(x), Value::Time(y)) => Some(x.utc_ticks().cmp(&y.ticks())),
        (Value::Date(x), Value::Timestamp(y)) => {
            Some((i64::from(x.day()) * TICKS_PER_DAY).cmp(&y.ticks()))
        }
        (Value::Timestamp(x), Value::Date(y)) => {
            Some(x.ticks().cmp(&(i64::from(y.day()) * TICKS_PER_DAY)))
        }
        _ => Some(utc(a)?.cmp(&utc(b)?)),
    }
}

/// The current date and times at the statement's start, `now` (UTC ticks), in the session zone.
pub fn current(which: &str, now: i64, zone: &TimeZone) -> Result<Value> {
    let z = zone.at(now)?;
    let l = z.local();
    Ok(match which {
        "current_date" => Value::Date(l.date()),
        "current_time" => Value::TimeTz(TimeTz::new(l.time().ticks(), z.offset())?),
        "current_timestamp" => Value::TimestampTz(z),
        "local_time" => Value::Time(l.time()),
        _ => Value::Timestamp(l),
    })
}

/// Seconds since the Unix epoch as ticks since 0001-01-01, for the system clock.
pub fn unix_to_ticks(secs: i64, nanos: u32) -> i64 {
    // 719,162 days from 0001-01-01 to 1970-01-01.
    719_162 * TICKS_PER_DAY + secs * TICKS_PER_SECOND + i64::from(nanos / 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(t: &str) -> Value {
        Value::Timestamp(Timestamp::parse(t).unwrap())
    }

    #[test]
    fn month_arithmetic_clamps_the_day() {
        let d = Value::Date(Date::from_ymd(2024, 1, 31).unwrap());
        let r = arith(
            Op::Add,
            &d,
            &Value::IntervalYm(IntervalYm(1)),
            &Type::Date,
            &TimeZone::default(),
        )
        .unwrap();
        assert_eq!(r, Value::Date(Date::from_ymd(2024, 2, 29).unwrap()));
        let r = arith(
            Op::Sub,
            &ts("2024-03-01 10:00:00"),
            &ts("2024-02-28 10:00:00"),
            &Type::IntervalDs,
            &TimeZone::default(),
        )
        .unwrap();
        assert_eq!(r, Value::IntervalDs(IntervalDs(2 * TICKS_PER_DAY)));
    }

    #[test]
    fn extract_and_zones() {
        let z = TimeZone::parse("+05:30").unwrap();
        let v = ts("2024-06-01 12:34:56.5");
        assert_eq!(extract("minute", &v, &z).unwrap(), Value::Int32(34));
        assert_eq!(
            extract("second", &v, &z).unwrap(),
            Value::Decimal(Decimal::parse("56.5000000").unwrap())
        );
        let tz = convert(&v, &Type::TimestampTz, &z, 0).unwrap().unwrap();
        assert_eq!(
            extract("timezone_minute", &tz, &z).unwrap(),
            Value::Int32(30)
        );
        assert_eq!(
            extract("hour", &tz, &TimeZone::default()).unwrap(),
            Value::Int32(7)
        );
        let paris = TimeZone::parse("Europe/Paris").unwrap();
        let at = at_zone(&tz, &paris, &z, 0).unwrap();
        assert_eq!(extract("hour", &at, &paris).unwrap(), Value::Int32(9));
        assert!(TimeZone::parse("Mars/Olympus").is_err());
    }

    #[test]
    fn overlaps_follows_the_standard() {
        let p = |a: &str, b: &str| {
            (
                Some(ts(&format!("{a} 00:00:00"))),
                Some(ts(&format!("{b} 00:00:00"))),
            )
        };
        let z = TimeZone::default();
        assert_eq!(
            overlaps(
                p("2024-01-01", "2024-01-10"),
                p("2024-01-05", "2024-01-20"),
                &z
            )
            .unwrap(),
            Some(true)
        );
        assert_eq!(
            overlaps(
                p("2024-01-01", "2024-01-05"),
                p("2024-01-05", "2024-01-20"),
                &z
            )
            .unwrap(),
            Some(false)
        );
    }
}
