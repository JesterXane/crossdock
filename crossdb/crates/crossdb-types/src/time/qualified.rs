//! Interval literals read with their qualifier, as in `INTERVAL '1:30' HOUR TO MINUTE` (DB 37 decision 46).
//!
//! The forms follow ISO/IEC 9075-2's `<interval literal>`: an optional sign, then the fields the qualifier names,
//! from its start field to its end field. Years and months are separated by `-`, days and hours by a space, hours,
//! minutes and seconds by `:`; only seconds take a fraction. The leading field has at most its leading precision in
//! digits (2 when the qualifier gives none); the other fields are 1 or 2 digits within their usual range (months 0
//! to 11, hours 0 to 23, minutes and seconds 0 to 59). Seconds have at most their fractional precision in digits
//! (6 when none is given), and at most 7, the tick's precision. PostgreSQL's
//! [Interval Input](https://www.postgresql.org/docs/current/datatype-datetime.html#DATATYPE-INTERVAL-INPUT)
//! documents the same SQL standard format.

use super::{
    INTERVAL_DS, INTERVAL_YM, IntervalDs, IntervalYm, TICKS_PER_DAY, TICKS_PER_HOUR,
    TICKS_PER_MINUTE, TICKS_PER_SECOND, Text, parse_error,
};
use crate::error::ValueError;

/// A field of an interval qualifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Field {
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
}

impl Field {
    fn from_word(w: &str) -> Option<Field> {
        Some(match w.to_ascii_uppercase().as_str() {
            "YEAR" => Field::Year,
            "MONTH" => Field::Month,
            "DAY" => Field::Day,
            "HOUR" => Field::Hour,
            "MINUTE" => Field::Minute,
            "SECOND" => Field::Second,
            _ => return None,
        })
    }

    fn year_month(self) -> bool {
        self <= Field::Month
    }
}

/// An interval qualifier: `DAY`, `YEAR TO MONTH`, `DAY(3) TO SECOND(2)`, `SECOND(2, 3)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Qualifier {
    pub start: Field,
    pub end: Field,
    /// The leading field's precision: its most digits.
    pub leading: u32,
    /// The seconds' fractional precision: their most fraction digits.
    pub fraction: u32,
}

impl Qualifier {
    /// Reads a qualifier as written: `<field>[(p)] [TO <field>[(f)]]`, or `SECOND[(p[, f])]`, with any spacing and
    /// letter case. The start field must come before the end field, and both must be year-month or both day-time.
    pub fn parse(text: &str) -> Result<Qualifier, &'static str> {
        let upper = text.to_ascii_uppercase();
        let (head, tail) = match upper.find(" TO ") {
            Some(i) => (upper[..i].trim(), Some(upper[i + 4..].trim())),
            None => (upper.trim(), None),
        };
        let (start, p) = field_with_precision(head)?;
        let mut q = Qualifier {
            start,
            end: start,
            leading: 2,
            fraction: 6,
        };
        if let Some(&l) = p.first() {
            q.leading = l;
        }
        if start == Field::Second
            && let Some(&f) = p.get(1)
        {
            q.fraction = f;
        } else if p.len() > 1 {
            return Err("only SECOND takes a fractional precision as its leading field");
        }
        if let Some(t) = tail {
            let (end, p) = field_with_precision(t)?;
            if end <= start {
                return Err("an interval qualifier must go from a larger field to a smaller one");
            }
            if end.year_month() != start.year_month() {
                return Err("an interval qualifier is year-month or day-time, not both");
            }
            match (end, p.as_slice()) {
                (_, []) => {}
                (Field::Second, [f]) => q.fraction = *f,
                _ => return Err("only SECOND takes a precision as the end field"),
            }
            q.end = end;
        }
        if q.leading == 0 {
            return Err("the leading field precision must be at least 1");
        }
        Ok(q)
    }

    /// A year-month qualifier.
    pub fn is_year_month(&self) -> bool {
        self.start.year_month()
    }
}

/// `FIELD` or `FIELD(p)` or `FIELD(p, f)`.
fn field_with_precision(s: &str) -> Result<(Field, Vec<u32>), &'static str> {
    let (word, rest) = match s.find('(') {
        Some(i) => (s[..i].trim(), Some(&s[i..])),
        None => (s, None),
    };
    let f = Field::from_word(word).ok_or("expected YEAR, MONTH, DAY, HOUR, MINUTE or SECOND")?;
    let mut p = Vec::new();
    if let Some(r) = rest {
        let inner = r
            .strip_prefix('(')
            .and_then(|r| r.strip_suffix(')'))
            .ok_or("expected a precision in parentheses")?;
        for n in inner.split(',') {
            p.push(
                n.trim()
                    .parse::<u32>()
                    .map_err(|_| "a precision is an unsigned integer")?,
            );
        }
        if p.len() > 2 {
            return Err("a precision has at most two numbers");
        }
    }
    Ok((f, p))
}

/// The sign, then the fields from `q.start` to `q.end`, as a total in the end field's unit (months or ticks).
fn read(t: &mut Text, q: &Qualifier) -> Result<i128, &'static str> {
    let neg = if t.eat(b'-') {
        true
    } else {
        t.eat(b'+');
        false
    };
    let order = [
        Field::Year,
        Field::Month,
        Field::Day,
        Field::Hour,
        Field::Minute,
        Field::Second,
    ];
    let mut total: i128 = 0;
    let mut first = true;
    for f in order.into_iter().filter(|f| *f >= q.start && *f <= q.end) {
        if !first {
            let sep = match f {
                Field::Month => b'-',
                Field::Hour => b' ',
                _ => b':',
            };
            if !t.eat(sep) {
                return Err(match sep {
                    b'-' => "expected '-' between the years and the months",
                    b' ' => "expected ' ' between the days and the hours",
                    _ => "expected ':' between the time fields",
                });
            }
        }
        let digits = t.run();
        if digits.is_empty() {
            return Err("expected digits");
        }
        let max = if first { q.leading as usize } else { 2 };
        if digits.len() > max {
            return Err(if first {
                "the leading field has more digits than its precision"
            } else {
                "a field after the leading one has 1 or 2 digits"
            });
        }
        let v = digits
            .iter()
            .fold(0i128, |v, &d| v * 10 + i128::from(d - b'0'));
        if !first {
            let limit = match f {
                Field::Month => 12,
                Field::Hour => 24,
                _ => 60,
            };
            if v >= limit {
                return Err(match f {
                    Field::Month => "the months must be 0 to 11",
                    Field::Hour => "the hours must be 0 to 23",
                    Field::Minute => "the minutes must be 0 to 59",
                    _ => "the seconds must be 0 to 59",
                });
            }
        }
        let unit: i128 = match f {
            Field::Year => 12,
            Field::Month => 1,
            Field::Day => i128::from(TICKS_PER_DAY),
            Field::Hour => i128::from(TICKS_PER_HOUR),
            Field::Minute => i128::from(TICKS_PER_MINUTE),
            Field::Second => i128::from(TICKS_PER_SECOND),
        };
        total += v * unit;
        if f == Field::Second && t.eat(b'.') {
            let frac = t.run();
            if frac.len() > q.fraction.min(7) as usize {
                return Err("the seconds have more fraction digits than their precision");
            }
            let mut ticks = frac
                .iter()
                .fold(0i128, |v, &d| v * 10 + i128::from(d - b'0'));
            for _ in frac.len()..7 {
                ticks *= 10;
            }
            total += ticks;
        }
        first = false;
    }
    t.end()?;
    Ok(if neg { -total } else { total })
}

impl IntervalYm {
    /// `text` read with a year-month qualifier: `INTERVAL '1-2' YEAR TO MONTH`, `INTERVAL '14' MONTH`.
    pub fn parse_qualified(text: &str, q: &Qualifier) -> Result<IntervalYm, ValueError> {
        let r = if q.is_year_month() {
            read(&mut Text::new(text), q).and_then(|v| {
                i32::try_from(v).map_err(|_| "the value is out of range (a 32-bit count of months)")
            })
        } else {
            Err("a year-month interval needs a YEAR or MONTH qualifier")
        };
        r.map(IntervalYm)
            .map_err(|reason| parse_error(INTERVAL_YM, text, reason))
    }
}

impl IntervalDs {
    /// `text` read with a day-time qualifier: `INTERVAL '3' DAY`, `INTERVAL '1:30' HOUR TO MINUTE`.
    pub fn parse_qualified(text: &str, q: &Qualifier) -> Result<IntervalDs, ValueError> {
        let r = if q.is_year_month() {
            Err("a day-time interval needs a DAY, HOUR, MINUTE or SECOND qualifier")
        } else {
            read(&mut Text::new(text), q).and_then(|v| {
                i64::try_from(v).map_err(|_| "the value is out of range (a 64-bit count of ticks)")
            })
        };
        r.map(IntervalDs)
            .map_err(|reason| parse_error(INTERVAL_DS, text, reason))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(s: &str) -> Qualifier {
        Qualifier::parse(s).unwrap()
    }

    fn ds(text: &str, qual: &str) -> String {
        IntervalDs::parse_qualified(text, &q(qual))
            .map(|v| v.to_text())
            .unwrap_or_else(|e| format!("error: {e}"))
    }

    fn ym(text: &str, qual: &str) -> String {
        IntervalYm::parse_qualified(text, &q(qual))
            .map(|v| v.to_text())
            .unwrap_or_else(|e| format!("error: {e}"))
    }

    #[test]
    fn qualifiers() {
        assert_eq!(
            q("DAY(3) TO SECOND(2)"),
            Qualifier {
                start: Field::Day,
                end: Field::Second,
                leading: 3,
                fraction: 2
            }
        );
        assert_eq!(q("second(2, 3)").fraction, 3);
        assert_eq!(q("year to month").end, Field::Month);
        assert!(Qualifier::parse("MONTH TO YEAR").is_err());
        assert!(Qualifier::parse("YEAR TO DAY").is_err());
        assert!(Qualifier::parse("DAY TO HOUR(2)").is_err());
        assert!(Qualifier::parse("DAY(0)").is_err());
        assert!(Qualifier::parse("WEEK").is_err());
    }

    #[test]
    fn day_time() {
        assert_eq!(ds("3", "DAY"), "3 00:00:00");
        assert_eq!(ds("1:30", "HOUR TO MINUTE"), "0 01:30:00");
        assert_eq!(ds("-2 03:04:05.5", "DAY TO SECOND"), "-2 03:04:05.5");
        assert_eq!(ds("+90", "MINUTE"), "0 01:30:00");
        assert_eq!(ds("45.25", "SECOND"), "0 00:00:45.25");
        assert_eq!(ds("100", "DAY(3)"), "100 00:00:00");
        assert!(ds("100", "DAY").starts_with("error"));
        assert!(ds("1:60", "HOUR TO MINUTE").starts_with("error"));
        assert!(ds("1 24", "DAY TO HOUR").starts_with("error"));
        assert!(ds("1.1234567", "SECOND").starts_with("error"));
        assert_eq!(ds("1.1234567", "SECOND(2, 7)"), "0 00:00:01.1234567");
        assert!(ds("1:30", "HOUR").starts_with("error"));
        assert!(ds("1", "YEAR").starts_with("error"));
    }

    #[test]
    fn year_month() {
        assert_eq!(ym("1-2", "YEAR TO MONTH"), "1-2");
        assert_eq!(ym("14", "MONTH"), "1-2");
        assert_eq!(ym("-3", "YEAR"), "-3-0");
        assert!(ym("1-12", "YEAR TO MONTH").starts_with("error"));
        assert!(ym("1", "DAY").starts_with("error"));
    }
}
