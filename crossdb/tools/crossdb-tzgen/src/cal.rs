//! Proleptic Gregorian calendar arithmetic on day numbers counted from 1970-01-01.
//!
//! `days_from_civil` and `civil_from_days` are Howard Hinnant's algorithms ("chrono-Compatible Low-Level Date
//! Algorithms", <http://howardhinnant.github.io/date_algorithms.html>), which count days in 400-year eras of
//! 146,097 days; they are exact for every year an `i64` day count can hold here.

/// Days from 1970-01-01 to `y-m-d` (negative before it).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The `(year, month, day)` of a day number counted from 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Gregorian leap year: divisible by 4, except centuries not divisible by 400.
pub fn is_leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

/// Days in month `m` (1 to 12) of year `y`.
pub fn month_len(y: i64, m: u32) -> u32 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Day of the week of a day number, 0 = Sunday to 6 = Saturday (1970-01-01 was a Thursday).
pub fn weekday(z: i64) -> u32 {
    (z + 4).rem_euclid(7) as u32
}

/// The UTC year that second `s` (counted from 1970-01-01T00:00:00Z) falls in.
pub fn year_of_seconds(s: i64) -> i64 {
    civil_from_days(s.div_euclid(86_400)).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_and_known_days() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(days_from_civil(1, 1, 1), -719_162);
        assert_eq!(weekday(0), 4);
        // 2026-03-08 is a Sunday.
        assert_eq!(weekday(days_from_civil(2026, 3, 8)), 0);
    }

    #[test]
    fn round_trip_and_consecutive() {
        let mut expected = days_from_civil(1599, 1, 1);
        for y in 1599..=2401 {
            for m in 1..=12 {
                for d in 1..=month_len(y, m) {
                    let z = days_from_civil(y, m, d);
                    assert_eq!(z, expected);
                    assert_eq!(civil_from_days(z), (y, m, d));
                    expected += 1;
                }
            }
        }
    }
}
