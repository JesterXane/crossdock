//! Dates, times, timestamps and intervals (DB 23, JAM-750): ranges, the calendar, canonical text, parsing and the
//! by-instant equality of the time zone types. The spec is the wiki page CrossDB-Storage-Format, "Values and types
//! (DB 23)".
#![forbid(unsafe_code)]

use std::hash::{DefaultHasher, Hash, Hasher};

use crossdb_types::ValueError;
use crossdb_types::time::{
    Date, IntervalDs, IntervalYm, MAX_DAY, MAX_TIMESTAMP_TICKS, TICKS_PER_DAY, TICKS_PER_MINUTE,
    TICKS_PER_SECOND, Time, TimeTz, Timestamp, TimestampTz,
};

fn hash<T: Hash>(v: &T) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

fn is_parse_error<T: std::fmt::Debug>(r: Result<T, ValueError>) -> bool {
    matches!(r, Err(ValueError::Parse { .. }))
}

// ------------------------------------------------------------------------------------------------- DATE

#[test]
fn date_limits_and_epochs() {
    assert_eq!(Date::new(0).unwrap().ymd(), (1, 1, 1));
    assert_eq!(Date::new(MAX_DAY).unwrap().ymd(), (9999, 12, 31));
    assert!(matches!(Date::new(-1), Err(ValueError::OutOfRange { .. })));
    assert!(Date::new(MAX_DAY + 1).is_err());
    // .NET: DateTime.UnixEpoch.Ticks / TimeSpan.TicksPerDay = 621,355,968,000,000,000 / 864,000,000,000.
    assert_eq!(Date::from_ymd(1970, 1, 1).unwrap().day(), 719_162);
    assert_eq!(Date::from_ymd(9999, 12, 31).unwrap().day(), MAX_DAY);
    assert_eq!(Date::new(0).unwrap().to_text(), "0001-01-01");
    assert_eq!(Date::new(MAX_DAY).unwrap().to_text(), "9999-12-31");
}

#[test]
fn date_leap_years() {
    for (y, leap) in [
        (2000, true),
        (1900, false),
        (2100, false),
        (2024, true),
        (2026, false),
        (4, true),
        (1600, true),
    ] {
        assert_eq!(Date::from_ymd(y, 2, 29).is_ok(), leap, "{y}");
    }
    for bad in [
        (0, 1, 1),
        (10_000, 1, 1),
        (2026, 0, 1),
        (2026, 13, 1),
        (2026, 1, 0),
        (2026, 4, 31),
        (-1, 1, 1),
    ] {
        assert!(
            matches!(
                Date::from_ymd(bad.0, bad.1, bad.2),
                Err(ValueError::OutOfRange { .. })
            ),
            "{bad:?}"
        );
    }
}

/// Every day of 0001-01-01 to 9999-12-31, against a day-by-day count with its own leap year rule.
#[test]
fn every_date_round_trips() {
    let leap = |y: i32| (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let lens = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut day = 0;
    for y in 1..=9999 {
        for m in 1..=12u32 {
            let len = if m == 2 && leap(y) {
                29
            } else {
                lens[m as usize - 1]
            };
            for d in 1..=len {
                let date = Date::from_ymd(y, m, d).unwrap();
                assert_eq!(date.day(), day);
                assert_eq!(date.ymd(), (y, m, d));
                if d == 1 || d == len {
                    let text = format!("{y:04}-{m:02}-{d:02}");
                    assert_eq!(date.to_text(), text);
                    assert_eq!(Date::parse(&text).unwrap(), date);
                }
                day += 1;
            }
        }
    }
    assert_eq!(day - 1, MAX_DAY);
}

#[test]
fn date_text() {
    assert_eq!(
        Date::parse("2026-12-09").unwrap(),
        Date::from_ymd(2026, 12, 9).unwrap()
    );
    for bad in [
        "2026-02-30",
        "2025-02-29",
        "2026-13-01",
        "2026-00-10",
        "2026-01-00",
        "0000-01-01",
        "10000-01-01",
        "2026-1-01",
        "2026-01-1",
        "26-01-01",
        "2026/01/01",
        " 2026-01-01",
        "2026-01-01 ",
        "2026-01-01T00:00:00",
        "+2026-01-01",
        "-2026-01-01",
        "",
        "２０２６-01-01",
    ] {
        assert!(is_parse_error(Date::parse(bad)), "{bad:?}");
    }
}

// ------------------------------------------------------------------------------------------------- TIME

#[test]
fn time_text() {
    let cases = [
        ("00:00:00", 0),
        ("23:59:59.9999999", TICKS_PER_DAY - 1),
        ("12:00:00.5", 12 * 3600 * TICKS_PER_SECOND + 5_000_000),
        ("00:00:00.0000001", 1),
        (
            "10:20:30.123",
            (10 * 3600 + 20 * 60 + 30) * TICKS_PER_SECOND + 1_230_000,
        ),
    ];
    for (text, ticks) in cases {
        let t = Time::parse(text).unwrap();
        assert_eq!(t.ticks(), ticks, "{text}");
        assert_eq!(t.to_text(), text);
    }
    // Trailing zeros are removed on output.
    assert_eq!(
        Time::parse("12:00:00.1000000").unwrap().to_text(),
        "12:00:00.1"
    );
    assert_eq!(Time::parse("12:00:00.0").unwrap().to_text(), "12:00:00");
    for bad in [
        "24:00:00",
        "23:60:00",
        "23:59:60",
        "23:59:61",
        "12:00",
        "12",
        "1:00:00",
        "12:00:00.",
        "12:00:00.12345678",
        "12:00:00Z",
        "12:00:00+01:00",
        "12:00:00,5",
        "",
    ] {
        assert!(is_parse_error(Time::parse(bad)), "{bad:?}");
    }
    assert!(matches!(
        Time::parse("23:59:60"),
        Err(ValueError::Parse { reason, .. }) if reason.contains("leap second")
    ));
    assert!(Time::new(-1).is_err());
    assert!(Time::new(TICKS_PER_DAY).is_err());
    assert_eq!(
        Time::new(TICKS_PER_DAY - 1).unwrap().ticks(),
        TICKS_PER_DAY - 1
    );
}

// ------------------------------------------------------------------------------------------------- TIMESTAMP

#[test]
fn timestamp_text() {
    let t = Timestamp::parse("2026-12-09 10:00:00").unwrap();
    assert_eq!(Timestamp::parse("2026-12-09T10:00:00").unwrap(), t);
    // RFC 3339, section 5.6, note: `t` may be lowercase.
    assert_eq!(Timestamp::parse("2026-12-09t10:00:00").unwrap(), t);
    assert_eq!(t.to_text(), "2026-12-09 10:00:00");
    assert_eq!(Timestamp::parse("0001-01-01 00:00:00").unwrap().ticks(), 0);
    let max = Timestamp::parse("9999-12-31 23:59:59.9999999").unwrap();
    assert_eq!(max.ticks(), MAX_TIMESTAMP_TICKS);
    assert_eq!(max.to_text(), "9999-12-31 23:59:59.9999999");
    for bad in [
        "2026-12-09x10:00:00",
        "2026-12-09  10:00:00",
        "2026-12-09",
        "2026-12-09 10:00",
        "2026-12-09 10:00:00Z",
        "2026-02-29 10:00:00",
        "2026-12-09 24:00:00",
    ] {
        assert!(is_parse_error(Timestamp::parse(bad)), "{bad:?}");
    }
    assert!(Timestamp::new(-1).is_err());
    assert!(Timestamp::new(MAX_TIMESTAMP_TICKS + 1).is_err());
}

#[test]
fn timestamp_parts() {
    let d = Date::from_ymd(2026, 12, 9).unwrap();
    let t = Time::parse("10:20:30.5").unwrap();
    let ts = Timestamp::from_date_time(d, t);
    assert_eq!((ts.date(), ts.time()), (d, t));
    assert_eq!(ts.to_text(), "2026-12-09 10:20:30.5");
    let max = Timestamp::new(MAX_TIMESTAMP_TICKS).unwrap();
    assert_eq!(max.date().day(), MAX_DAY);
    assert_eq!(max.time().ticks(), TICKS_PER_DAY - 1);
}

// ------------------------------------------------------------------------------------------------- WITH TIME ZONE

#[test]
fn timestamptz_text() {
    let v = TimestampTz::parse("2026-12-09 10:00:00+01:00").unwrap();
    assert_eq!(v.offset(), 60);
    assert_eq!(
        v.utc(),
        Timestamp::parse("2026-12-09 09:00:00").unwrap().ticks()
    );
    assert_eq!(v.to_text(), "2026-12-09 10:00:00+01:00");
    assert_eq!(v.local(), Timestamp::parse("2026-12-09 10:00:00").unwrap());
    assert_eq!(
        TimestampTz::parse("2026-12-09T10:00:00Z")
            .unwrap()
            .to_text(),
        "2026-12-09 10:00:00+00:00"
    );
    // RFC 3339, section 5.6, note: `t` and `z` may be lowercase. Output stays canonical.
    assert_eq!(
        TimestampTz::parse("2026-12-09t10:00:00z")
            .unwrap()
            .to_text(),
        "2026-12-09 10:00:00+00:00"
    );
    // RFC 3339, section 4.3: -00:00 is an unknown local offset, which can't be stored.
    assert!(matches!(
        TimestampTz::parse("2026-12-09 10:00:00-00:00"),
        Err(ValueError::Parse { reason, .. }) if reason.contains("unknown local offset")
    ));
    assert!(is_parse_error(TimeTz::parse("10:00:00-00:00")));
    assert_eq!(
        TimeTz::parse("10:00:00z").unwrap().to_text(),
        "10:00:00+00:00"
    );
    assert_eq!(
        TimestampTz::parse("2026-12-09 10:00:00.25-05:30")
            .unwrap()
            .to_text(),
        "2026-12-09 10:00:00.25-05:30"
    );
    assert_eq!(
        TimestampTz::parse("2026-12-09 10:00:00+14:00")
            .unwrap()
            .offset(),
        840
    );
    assert_eq!(
        TimestampTz::parse("2026-12-09 10:00:00-14:00")
            .unwrap()
            .offset(),
        -840
    );
    for bad in [
        "2026-12-09 10:00:00+14:01",
        "2026-12-09 10:00:00+15:00",
        "2026-12-09 10:00:00+05:30:15",
        "2026-12-09 10:00:00+0530",
        "2026-12-09 10:00:00+05",
        "2026-12-09 10:00:00+05:60",
        "2026-12-09 10:00:00 +01:00",
        "2026-12-09 10:00:00-00:00",
        "2026-12-09 10:00:00",
        "2026-12-09 10:00:00+01:00 ",
    ] {
        assert!(is_parse_error(TimestampTz::parse(bad)), "{bad:?}");
    }
}

#[test]
fn timestamptz_range_checks_instant_and_local_time() {
    // The local time is in range but the instant is not.
    assert!(is_parse_error(TimestampTz::parse(
        "0001-01-01 00:00:00+00:01"
    )));
    assert!(is_parse_error(TimestampTz::parse(
        "9999-12-31 23:59:59-00:01"
    )));
    assert!(TimestampTz::parse("0001-01-01 00:00:00-00:01").is_ok());
    assert!(TimestampTz::parse("9999-12-31 23:59:59.9999999+14:00").is_ok());
    // The instant is in range but the local time is not.
    assert!(matches!(
        TimestampTz::new(0, -1),
        Err(ValueError::OutOfRange { .. })
    ));
    assert!(TimestampTz::new(MAX_TIMESTAMP_TICKS, 1).is_err());
    assert!(TimestampTz::new(0, 1).is_ok());
    assert!(TimestampTz::new(MAX_TIMESTAMP_TICKS, -1).is_ok());
    assert!(TimestampTz::new(-1, 0).is_err());
    assert!(TimestampTz::new(0, 841).is_err());
    assert!(TimestampTz::new(10 * TICKS_PER_DAY, -841).is_err());
    let local = Timestamp::parse("2026-12-09 10:00:00").unwrap();
    let v = TimestampTz::from_local(local, -300).unwrap();
    assert_eq!((v.local(), v.offset()), (local, -300));
    assert_eq!(v.utc(), local.ticks() + 300 * TICKS_PER_MINUTE);
    assert!(TimestampTz::from_local(Timestamp::new(0).unwrap(), 60).is_err());
    assert!(TimestampTz::from_local(local, 900).is_err());
}

#[test]
fn timestamptz_equality_is_by_instant() {
    let a = TimestampTz::parse("2026-12-09 10:00:00+01:00").unwrap();
    let b = TimestampTz::parse("2026-12-09 09:00:00Z").unwrap();
    let c = TimestampTz::parse("2026-12-09 04:00:00-05:00").unwrap();
    assert_eq!(a, b);
    assert_eq!(b, c);
    assert_eq!(hash(&a), hash(&c));
    assert_ne!(a.to_text(), c.to_text(), "the offset is kept");
    let later = TimestampTz::parse("2026-12-09 09:30:00+01:00").unwrap();
    // 09:30+01:00 is 08:30Z: earlier than 04:00-05:00 (09:00Z) although its local time is later.
    assert!(later < c);
    assert_eq!(a.cmp(&c), std::cmp::Ordering::Equal);
}

#[test]
fn timetz_text_and_equality() {
    let v = TimeTz::parse("10:00:00+01:00").unwrap();
    assert_eq!((v.ticks(), v.offset()), (10 * 3600 * TICKS_PER_SECOND, 60));
    assert_eq!(v.to_text(), "10:00:00+01:00");
    assert_eq!(
        TimeTz::parse("10:00:00Z").unwrap().to_text(),
        "10:00:00+00:00"
    );
    assert_eq!(v, TimeTz::parse("09:00:00Z").unwrap());
    assert_eq!(hash(&v), hash(&TimeTz::parse("04:00:00-05:00").unwrap()));
    // The UTC time of day wraps around midnight.
    let w = TimeTz::parse("00:30:00+01:00").unwrap();
    assert_eq!(w.utc_ticks(), (23 * 3600 + 1800) * TICKS_PER_SECOND);
    assert_eq!(w, TimeTz::parse("23:30:00Z").unwrap());
    let x = TimeTz::parse("23:30:00-14:00").unwrap();
    assert_eq!(x.utc_ticks(), (13 * 3600 + 1800) * TICKS_PER_SECOND);
    assert!(TimeTz::parse("01:00:00Z").unwrap() < TimeTz::parse("03:00:00+01:00").unwrap());
    for bad in [
        "10:00:00",
        "10:00:00+14:30",
        "24:00:00Z",
        "10:00+01:00",
        "10:00:00 Z",
    ] {
        assert!(is_parse_error(TimeTz::parse(bad)), "{bad:?}");
    }
    assert!(TimeTz::new(TICKS_PER_DAY, 0).is_err());
    assert!(TimeTz::new(0, -841).is_err());
    assert!(TimeTz::new(TICKS_PER_DAY - 1, -840).is_ok());
}

// ------------------------------------------------------------------------------------------------- INTERVALS

#[test]
fn interval_year_to_month() {
    for (months, text) in [
        (14, "1-2"),
        (-3, "-0-3"),
        (0, "0-0"),
        (12, "1-0"),
        (-12, "-1-0"),
        (11, "0-11"),
        (i32::MAX, "178956970-7"),
        (i32::MIN, "-178956970-8"),
    ] {
        assert_eq!(IntervalYm(months).to_text(), text);
        assert_eq!(
            IntervalYm::parse(text).unwrap(),
            IntervalYm(months),
            "{text}"
        );
    }
    for bad in [
        "1-12",
        "01-2",
        "1-02",
        "+1-2",
        "-0-0",
        "1",
        "1-",
        "-1",
        "-178956970-9",
        "178956970-8",
        " 1-2",
        "1 - 2",
        "",
    ] {
        assert!(is_parse_error(IntervalYm::parse(bad)), "{bad:?}");
    }
}

#[test]
fn interval_day_to_second() {
    for (ticks, text) in [
        (0, "0 00:00:00"),
        (-1, "-0 00:00:00.0000001"),
        (TICKS_PER_DAY + 15 * TICKS_PER_SECOND / 10, "1 00:00:01.5"),
        (
            -(2 * TICKS_PER_DAY + 3600 * TICKS_PER_SECOND),
            "-2 01:00:00",
        ),
        // .NET TimeSpan.MaxValue and MinValue: 10675199.02:48:05.4775807 and -10675199.02:48:05.4775808.
        (i64::MAX, "10675199 02:48:05.4775807"),
        (i64::MIN, "-10675199 02:48:05.4775808"),
    ] {
        assert_eq!(IntervalDs(ticks).to_text(), text);
        assert_eq!(
            IntervalDs::parse(text).unwrap(),
            IntervalDs(ticks),
            "{text}"
        );
    }
    for bad in [
        "-0 00:00:00",
        "01 00:00:00",
        "1 24:00:00",
        "1 1:00:00",
        "1 00:00",
        "1  00:00:00",
        "1T00:00:00",
        "10675199 02:48:05.4775808",
        "-10675199 02:48:05.4775809",
        "123456789 00:00:00",
        "+1 00:00:00",
        "1 00:00:00.12345678",
        "",
    ] {
        assert!(is_parse_error(IntervalDs::parse(bad)), "{bad:?}");
    }
}
