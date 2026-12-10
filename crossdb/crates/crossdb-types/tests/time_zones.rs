//! Time zone lookups (DB 23, JAM-750) against the pinned tzdata 2026f. Every expected value comes from the pinned
//! data files' Rule and Zone lines in `crossdb/data/tz/2026f/`, quoted next to each test. Weekdays of far-future
//! dates were computed independently with Python's `datetime` module.
#![forbid(unsafe_code)]

use crossdb_types::ValueError;
use crossdb_types::time::tz::{self, LocalTimePolicy, Zone};
use crossdb_types::time::{Date, TICKS_PER_DAY, TICKS_PER_SECOND, TimestampTz};

/// Ticks of `y-m-d h:mi:s`, used both for UTC instants and for local times.
fn at(y: i32, m: u32, d: u32, h: i64, mi: i64, s: i64) -> i64 {
    i64::from(Date::from_ymd(y, m, d).unwrap().day()) * TICKS_PER_DAY
        + (h * 3600 + mi * 60 + s) * TICKS_PER_SECOND
}

fn zone(name: &str) -> Zone {
    tz::zone(name).unwrap_or_else(|| panic!("no zone {name}"))
}

/// Checks the type in effect one second before `t` and at `t`.
fn transition(z: &Zone, t: i64, before: (i32, bool, &str), after: (i32, bool, &str)) {
    let b = z.offset_at(t - TICKS_PER_SECOND);
    let a = z.offset_at(t);
    assert_eq!(
        (b.offset_seconds, b.is_dst, b.abbreviation),
        before,
        "{} before {t}",
        z.name()
    );
    assert_eq!(
        (a.offset_seconds, a.is_dst, a.abbreviation),
        after,
        "{} at {t}",
        z.name()
    );
}

#[test]
fn release_is_the_pinned_one() {
    assert_eq!(tz::release(), "2026f");
    assert_eq!(
        tz::release(),
        include_str!("../../../data/tz/2026f/version").trim()
    );
}

#[test]
fn new_york_2026() {
    // Rule US 2007 max - Mar Sun>=8 2:00 1:00 D / Rule US 2007 max - Nov Sun>=1 2:00 0 S; Zone -5:00 US E%sT.
    // 2026-03-08 and 2026-11-01 are Sundays.
    let z = zone("America/New_York");
    transition(
        &z,
        at(2026, 3, 8, 7, 0, 0),
        (-18_000, false, "EST"),
        (-14_400, true, "EDT"),
    );
    transition(
        &z,
        at(2026, 11, 1, 6, 0, 0),
        (-14_400, true, "EDT"),
        (-18_000, false, "EST"),
    );
}

#[test]
fn new_york_far_future_follows_the_last_rules() {
    // The second Sunday of March 2300 is the 11th, the first Sunday of November the 4th; in 9999 the 14th and the
    // 7th.
    let z = zone("America/New_York");
    transition(
        &z,
        at(2300, 3, 11, 7, 0, 0),
        (-18_000, false, "EST"),
        (-14_400, true, "EDT"),
    );
    transition(
        &z,
        at(2300, 11, 4, 6, 0, 0),
        (-14_400, true, "EDT"),
        (-18_000, false, "EST"),
    );
    transition(
        &z,
        at(9999, 3, 14, 7, 0, 0),
        (-18_000, false, "EST"),
        (-14_400, true, "EDT"),
    );
    transition(
        &z,
        at(9999, 11, 7, 6, 0, 0),
        (-14_400, true, "EDT"),
        (-18_000, false, "EST"),
    );
    assert_eq!(
        z.offset_at(at(9999, 12, 31, 23, 59, 59)).abbreviation,
        "EST"
    );
}

#[test]
fn new_york_local_mean_time_before_1883() {
    // Zone America/New_York -4:56:02 - LMT 1883 Nov 18 17:00u, then -5:00 US E%sT (no US rule before 1918).
    let z = zone("America/New_York");
    transition(
        &z,
        at(1883, 11, 18, 17, 0, 0),
        (-17_762, false, "LMT"),
        (-18_000, false, "EST"),
    );
    // Before the first transition, the first type applies, back to 0001-01-01.
    assert_eq!(z.offset_at(0).abbreviation, "LMT");
    assert_eq!(z.offset_at(0).offset_seconds, -17_762);
}

#[test]
fn london_2026() {
    // Rule EU 1981 max - Mar lastSun 1:00u 1:00 S / Rule EU 1996 max - Oct lastSun 1:00u 0 -;
    // Zone 0:00 EU GMT/BST. The last Sundays are 2026-03-29 and 2026-10-25.
    let z = zone("Europe/London");
    transition(
        &z,
        at(2026, 3, 29, 1, 0, 0),
        (0, false, "GMT"),
        (3600, true, "BST"),
    );
    transition(
        &z,
        at(2026, 10, 25, 1, 0, 0),
        (3600, true, "BST"),
        (0, false, "GMT"),
    );
}

#[test]
fn dublin_has_negative_daylight_saving_in_winter() {
    // Rule Eire 1981 max - Mar lastSun 1:00u 0 - / Rule Eire 1996 max - Oct lastSun 1:00u -1:00 -;
    // Zone 1:00 Eire IST/GMT: "standard time in summer and negative daylight saving time in winter" (europe).
    let z = zone("Europe/Dublin");
    transition(
        &z,
        at(2026, 3, 29, 1, 0, 0),
        (0, true, "GMT"),
        (3600, false, "IST"),
    );
    transition(
        &z,
        at(2026, 10, 25, 1, 0, 0),
        (3600, false, "IST"),
        (0, true, "GMT"),
    );
}

#[test]
fn lord_howe_saves_thirty_minutes() {
    // Rule LH 2008 max - Apr Sun>=1 2:00 0 - / Rule LH 2008 max - Oct Sun>=1 2:00 0:30 -; Zone 10:30 LH %z.
    // 2026-04-05 02:00 at +11 is 2026-04-04 15:00Z; 2026-10-04 02:00 at +10:30 is 2026-10-03 15:30Z.
    let z = zone("Australia/Lord_Howe");
    transition(
        &z,
        at(2026, 4, 4, 15, 0, 0),
        (39_600, true, "+11"),
        (37_800, false, "+1030"),
    );
    transition(
        &z,
        at(2026, 10, 3, 15, 30, 0),
        (37_800, false, "+1030"),
        (39_600, true, "+11"),
    );
}

#[test]
fn kathmandu_is_five_forty_five() {
    // Zone Asia/Kathmandu ... 5:30 - %z 1986, then 5:45 - %z. Asia/Katmandu is a Link in backward.
    let z = zone("Asia/Kathmandu");
    transition(
        &z,
        at(1985, 12, 31, 18, 30, 0),
        (19_800, false, "+0530"),
        (20_700, false, "+0545"),
    );
    let link = zone("Asia/Katmandu");
    assert_eq!(link.name(), "Asia/Katmandu");
    assert_eq!(link.canonical_name(), "Asia/Kathmandu");
    assert_eq!(
        link.offset_at(at(2026, 1, 1, 0, 0, 0)),
        z.offset_at(at(2026, 1, 1, 0, 0, 0))
    );
    let v = TimestampTz::at_zone(at(2026, 12, 9, 0, 0, 0), &z).unwrap();
    assert_eq!(v.offset(), 345);
    assert_eq!(v.to_text(), "2026-12-09 05:45:00+05:45");
}

#[test]
fn apia_skipped_2011_12_30() {
    // Zone Pacific/Apia ... -11:00 WS %z 2011 Dec 29 24:00, then 13:00 WS %z; Rule WS 2011 only - Sep lastSat 3:00
    // 1 - keeps DST on: "Dateline Change skip Friday 30th Dec 2011" (australasia).
    let z = zone("Pacific/Apia");
    transition(
        &z,
        at(2011, 12, 30, 10, 0, 0),
        (-36_000, true, "-10"),
        (50_400, true, "+14"),
    );
    let noon = at(2011, 12, 30, 12, 0, 0);
    for p in [
        LocalTimePolicy::Earlier,
        LocalTimePolicy::Later,
        LocalTimePolicy::Compatible,
    ] {
        // The whole local day is in the gap; moving back or forward by its length lands outside it.
        let utc = z.local_to_utc(noon, p).unwrap();
        assert_ne!(
            utc + i64::from(z.offset_at(utc).offset_seconds) * TICKS_PER_SECOND,
            noon
        );
    }
    assert!(matches!(
        z.local_to_utc(noon, LocalTimePolicy::Reject),
        Err(ValueError::OutOfRange { .. })
    ));
    // Before: 2011-12-29 23:59:59 at -10; after: 2011-12-31 00:00:00 at +14.
    assert_eq!(
        z.local_to_utc(at(2011, 12, 31, 0, 0, 0), LocalTimePolicy::Reject)
            .unwrap(),
        at(2011, 12, 30, 10, 0, 0)
    );
}

#[test]
fn kiritimati_is_fourteen_hours_ahead() {
    // Zone Pacific/Kiritimati ... -10:00 - %z 1994 Dec 31, then 14:00 - %z.
    let z = zone("Pacific/Kiritimati");
    transition(
        &z,
        at(1994, 12, 31, 10, 0, 0),
        (-36_000, false, "-10"),
        (50_400, false, "+14"),
    );
    let v = TimestampTz::at_zone(at(2026, 1, 1, 0, 0, 0), &z).unwrap();
    assert_eq!(v.offset(), 840);
}

#[test]
fn st_johns_is_three_thirty_behind() {
    // Zone America/St_Johns ... -3:30 Canada N%sT; Rule Canada 2007 max - Mar Sun>=8 2:00 1:00 D /
    // Nov Sun>=1 2:00 0 S. 2026-03-08 02:00 at -3:30 is 05:30Z; 2026-11-01 02:00 at -2:30 is 04:30Z.
    let z = zone("America/St_Johns");
    transition(
        &z,
        at(2026, 3, 8, 5, 30, 0),
        (-12_600, false, "NST"),
        (-9000, true, "NDT"),
    );
    transition(
        &z,
        at(2026, 11, 1, 4, 30, 0),
        (-9000, true, "NDT"),
        (-12_600, false, "NST"),
    );
}

#[test]
fn etc_gmt_plus_5_is_behind_utc() {
    // Zone Etc/GMT+5 -5 - %z: "POSIX has positive signs west of Greenwich" (etcetera).
    let z = zone("Etc/GMT+5");
    let o = z.offset_at(at(2026, 6, 1, 0, 0, 0));
    assert_eq!(
        (o.offset_seconds, o.is_dst, o.abbreviation),
        (-18_000, false, "-05")
    );
}

#[test]
fn utc_and_links() {
    // Zone Etc/UTC 0 - UTC; backward: Link Etc/UTC UTC, Link America/New_York US/Eastern.
    let utc = zone("UTC");
    assert_eq!(utc.canonical_name(), "Etc/UTC");
    let o = utc.offset_at(at(2026, 6, 1, 0, 0, 0));
    assert_eq!(
        (o.offset_seconds, o.is_dst, o.abbreviation),
        (0, false, "UTC")
    );
    let east = zone("US/Eastern");
    assert_eq!(east.canonical_name(), "America/New_York");
    let t = at(2026, 7, 1, 12, 0, 0);
    assert_eq!(east.offset_at(t), zone("America/New_York").offset_at(t));
}

#[test]
fn names_are_exact() {
    assert!(tz::zone("america/new_york").is_none());
    assert!(tz::zone("America/New_York ").is_none());
    assert!(tz::zone("").is_none());
    assert!(tz::zone("Etc/Unknown").is_none());
    let names: Vec<&str> = tz::zone_names().collect();
    assert!(names.windows(2).all(|w| w[0] < w[1]));
    assert!(names.contains(&"US/Eastern") && names.contains(&"Factory"));
    for n in &names {
        assert_eq!(tz::zone(n).unwrap().name(), *n);
    }
}

#[test]
fn every_zone_in_the_tab_files_resolves() {
    for (file, text) in [
        (
            "zone1970.tab",
            include_str!("../../../data/tz/2026f/zone1970.tab"),
        ),
        ("zone.tab", include_str!("../../../data/tz/2026f/zone.tab")),
    ] {
        let mut count = 0;
        for line in text
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        {
            let name = line.split('\t').nth(2).unwrap();
            assert!(tz::zone(name).is_some(), "{file}: {name}");
            count += 1;
        }
        assert!(count > 300, "{file}: {count} zones");
    }
}

#[test]
fn gap_and_overlap_policies() {
    use LocalTimePolicy::{Compatible, Earlier, Later, Reject};
    // TC39 Temporal's disambiguation: in an overlap, Earlier and Later pick the earlier and the later instant; in a
    // gap, they move the local time back or forward by the gap's length; Compatible is Later in a gap and Earlier
    // in an overlap.
    let check = |name: &str, local: i64, earlier: i64, later: i64, compatible: i64| {
        let z = zone(name);
        assert_eq!(
            z.local_to_utc(local, Earlier).unwrap(),
            earlier,
            "{name} Earlier"
        );
        assert_eq!(z.local_to_utc(local, Later).unwrap(), later, "{name} Later");
        assert_eq!(
            z.local_to_utc(local, Compatible).unwrap(),
            compatible,
            "{name} Compatible"
        );
        assert!(
            matches!(
                z.local_to_utc(local, Reject),
                Err(ValueError::OutOfRange { .. })
            ),
            "{name} Reject"
        );
    };
    // New York, 2026-03-08: 02:00 EST jumps to 03:00 EDT. 02:30 moved back is 01:30 EST (06:30Z), moved forward
    // 03:30 EDT (07:30Z).
    check(
        "America/New_York",
        at(2026, 3, 8, 2, 30, 0),
        at(2026, 3, 8, 6, 30, 0),
        at(2026, 3, 8, 7, 30, 0),
        at(2026, 3, 8, 7, 30, 0),
    );
    // New York, 2026-11-01: 01:30 happens at 05:30Z (EDT) and at 06:30Z (EST).
    check(
        "America/New_York",
        at(2026, 11, 1, 1, 30, 0),
        at(2026, 11, 1, 5, 30, 0),
        at(2026, 11, 1, 6, 30, 0),
        at(2026, 11, 1, 5, 30, 0),
    );
    // Dublin's October overlap (IST +1:00 to GMT 0, negative DST).
    check(
        "Europe/Dublin",
        at(2026, 10, 25, 1, 30, 0),
        at(2026, 10, 25, 0, 30, 0),
        at(2026, 10, 25, 1, 30, 0),
        at(2026, 10, 25, 0, 30, 0),
    );
    // Lord Howe's 30-minute overlap in April: 01:45 at +11:00 is 14:45Z, at +10:30 15:15Z.
    check(
        "Australia/Lord_Howe",
        at(2026, 4, 5, 1, 45, 0),
        at(2026, 4, 4, 14, 45, 0),
        at(2026, 4, 4, 15, 15, 0),
        at(2026, 4, 4, 14, 45, 0),
    );
    // Its 30-minute gap in October: 02:15 moved back is 01:45 at +10:30 (15:15Z), moved forward 02:45 at +11:00
    // (15:45Z).
    check(
        "Australia/Lord_Howe",
        at(2026, 10, 4, 2, 15, 0),
        at(2026, 10, 3, 15, 15, 0),
        at(2026, 10, 3, 15, 45, 0),
        at(2026, 10, 3, 15, 45, 0),
    );

    let z = zone("America/New_York");
    // The gap's first instant is skipped too; its end is not. Likewise for the overlap.
    assert!(z.local_to_utc(at(2026, 3, 8, 2, 0, 0), Reject).is_err());
    assert_eq!(
        z.local_to_utc(at(2026, 3, 8, 3, 0, 0), Reject).unwrap(),
        at(2026, 3, 8, 7, 0, 0)
    );
    assert_eq!(
        z.local_to_utc(at(2026, 3, 8, 1, 59, 59), Reject).unwrap(),
        at(2026, 3, 8, 6, 59, 59)
    );
    assert!(z.local_to_utc(at(2026, 11, 1, 1, 0, 0), Reject).is_err());
    assert_eq!(
        z.local_to_utc(at(2026, 11, 1, 2, 0, 0), Reject).unwrap(),
        at(2026, 11, 1, 7, 0, 0)
    );
    // An ordinary local time is the same under every policy.
    for p in [Compatible, Earlier, Later, Reject] {
        assert_eq!(
            z.local_to_utc(at(2026, 7, 4, 12, 0, 0), p).unwrap(),
            at(2026, 7, 4, 16, 0, 0)
        );
    }
}

#[test]
fn local_to_utc_range() {
    let z = zone("America/New_York");
    assert!(z.local_to_utc(-1, LocalTimePolicy::Earlier).is_err());
    assert!(z.local_to_utc(i64::MAX, LocalTimePolicy::Earlier).is_err());
    // 9999-12-31 23:00 local is 10000-01-01 04:00Z: out of range.
    assert!(
        z.local_to_utc(at(9999, 12, 31, 23, 0, 0), LocalTimePolicy::Earlier)
            .is_err()
    );
    // 0001-01-01 00:00 local in Tokyo (LMT +9:18:59) is before 0001-01-01 00:00Z.
    assert!(
        zone("Asia/Tokyo")
            .local_to_utc(0, LocalTimePolicy::Earlier)
            .is_err()
    );
    assert_eq!(
        z.local_to_utc(0, LocalTimePolicy::Earlier).unwrap(),
        17_762 * TICKS_PER_SECOND
    );
}

#[test]
fn at_zone_needs_whole_minutes() {
    let z = zone("America/New_York");
    // LMT -4:56:02 is not a whole number of minutes.
    let lmt = at(1880, 1, 1, 0, 0, 0);
    assert!(matches!(
        TimestampTz::at_zone(lmt, &z),
        Err(ValueError::OutOfRange { .. })
    ));
    let v = TimestampTz::at_zone(at(2026, 7, 1, 12, 0, 0), &z).unwrap();
    assert_eq!(
        (v.offset(), v.to_text()),
        (-240, "2026-07-01 08:00:00-04:00".to_string())
    );
    let v = TimestampTz::at_zone(at(2026, 12, 9, 12, 0, 0), &z).unwrap();
    assert_eq!(v.to_text(), "2026-12-09 07:00:00-05:00");
    // Zone Asia/Manila -15:56:08 - LMT 1844 Dec 31: neither whole minutes nor within ±14:00.
    assert!(TimestampTz::at_zone(at(1800, 1, 1, 0, 0, 0), &zone("Asia/Manila")).is_err());
    // A zone offset would put the local time past 9999-12-31.
    assert!(TimestampTz::at_zone(at(9999, 12, 31, 23, 0, 0), &zone("Asia/Tokyo")).is_err());
}

#[test]
fn every_zone_round_trips_its_own_local_times() {
    // For every zone, an instant every 29 hours through 2026 (and through 1900, for older rules): its local time
    // maps back to it under at least one policy.
    for name in tz::zone_names() {
        let z = zone(name);
        for start in [at(1900, 1, 1, 0, 0, 0), at(2026, 1, 1, 0, 0, 0)] {
            for h in (0..365 * 24).step_by(29) {
                let utc = start + h * 3600 * TICKS_PER_SECOND;
                let local = utc + i64::from(z.offset_at(utc).offset_seconds) * TICKS_PER_SECOND;
                let e = z.local_to_utc(local, LocalTimePolicy::Earlier).unwrap();
                let l = z.local_to_utc(local, LocalTimePolicy::Later).unwrap();
                assert!(e == utc || l == utc, "{name} {utc}");
            }
        }
    }
}
