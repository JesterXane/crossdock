//! A reader for zic's input format: `Rule`, `Zone` (with continuation lines) and `Link` lines.
//!
//! The format is specified by the `zic` manual page (zic.8, <https://man7.org/linux/man-pages/man8/zic.8.html>),
//! which ships in the tz distribution (<https://data.iana.org/time-zones/tz-link.html>) but is not pinned here; the
//! pinned data files' own comments describe the same fields. The reader accepts what the pinned data uses and fails
//! on anything else, so a new construct in a later release stops the generator instead of being misread.

use std::collections::BTreeMap;

/// Whether a time of day is local wall clock time (`w`, the default), local standard time (`s`), or universal time
/// (`u`, `g` or `z`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtKind {
    Wall,
    Std,
    Ut,
}

/// The ON field: a day of the month, or a weekday relative to one. Weekdays are 0 = Sunday to 6 = Saturday.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaySpec {
    /// `5`: that day of the month.
    Dom(u32),
    /// `lastSun`: the last such weekday of the month.
    Last(u32),
    /// `Sun>=8`: the first such weekday on or after the day (it may fall in the next month).
    Geq(u32, u32),
    /// `Sun<=25`: the last such weekday on or before the day (it may fall in the previous month).
    Leq(u32, u32),
}

/// One `Rule` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub from: i64,
    /// The last year, `i64::MAX` for `max`.
    pub to: i64,
    pub month: u32,
    pub day: DaySpec,
    /// Seconds after local midnight of the day; may be negative or past 24:00.
    pub at: i64,
    pub at_kind: AtKind,
    /// Seconds added to standard time.
    pub save: i64,
    pub isdst: bool,
    /// The LETTER/S field, `""` for `-`.
    pub letters: String,
}

/// The RULES field of a zone line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineRules {
    /// `-`: standard time always.
    None,
    /// An amount of time saved, for example `1:00`.
    Fixed { save: i64, isdst: bool },
    /// The name of a set of `Rule` lines.
    Named(String),
}

/// The UNTIL field: `YEAR [MONTH [DAY [TIME]]]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Until {
    pub year: i64,
    pub month: u32,
    pub day: DaySpec,
    pub time: i64,
    pub kind: AtKind,
}

/// One zone line: the first line of a `Zone` or a continuation line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoneLine {
    /// Standard time's offset from UT, in seconds.
    pub stdoff: i64,
    pub rules: LineRules,
    pub format: String,
    pub until: Option<Until>,
}

/// Every `Rule`, `Zone` and `Link` of the input files.
#[derive(Debug, Default)]
pub struct Data {
    pub rules: BTreeMap<String, Vec<Rule>>,
    pub zones: Vec<(String, Vec<ZoneLine>)>,
    /// `(target, link name)`.
    pub links: Vec<(String, String)>,
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// zic matches names case-insensitively and accepts an unambiguous prefix (zic.8, "abbreviations").
fn lookup(word: &str, table: &[&str]) -> Option<usize> {
    if word.is_empty() {
        return None;
    }
    if let Some(i) = table.iter().position(|t| t.eq_ignore_ascii_case(word)) {
        return Some(i);
    }
    let lower = word.to_ascii_lowercase();
    let hits: Vec<usize> = (0..table.len())
        .filter(|&i| table[i].to_ascii_lowercase().starts_with(&lower))
        .collect();
    if hits.len() == 1 { Some(hits[0]) } else { None }
}

/// Splits a line into fields: whitespace-separated, `#` starts a comment, and `"` quotes a part of a field.
fn fields(line: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_field = false;
    let mut quoted = false;
    for c in line.chars() {
        if quoted {
            if c == '"' {
                quoted = false;
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '#' => break,
            '"' => {
                quoted = true;
                in_field = true;
            }
            c if c.is_whitespace() => {
                if in_field {
                    out.push(std::mem::take(&mut cur));
                    in_field = false;
                }
            }
            c => {
                cur.push(c);
                in_field = true;
            }
        }
    }
    if quoted {
        return Err("unterminated quote".into());
    }
    if in_field {
        out.push(cur);
    }
    Ok(out)
}

/// `[-]h[:mm[:ss]]` in seconds. Hours may exceed 24 (zic.8: "the hour may be 24 or more"); minutes and seconds are
/// two digits below 60. A fraction of a second is not used by the pinned data and is rejected.
pub fn parse_hms(s: &str) -> Result<i64, String> {
    let (neg, body) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let parts: Vec<&str> = body.split(':').collect();
    if parts.is_empty() || parts.len() > 3 {
        return Err(format!("bad time {s:?}"));
    }
    let num = |p: &str| -> Result<i64, String> {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.len() > 6 {
            return Err(format!("bad time {s:?}"));
        }
        p.parse::<i64>().map_err(|_| format!("bad time {s:?}"))
    };
    let h = num(parts[0])?;
    let mut total = h * 3600;
    for (i, p) in parts.iter().enumerate().skip(1) {
        if p.len() != 2 {
            return Err(format!("bad time {s:?}"));
        }
        let v = num(p)?;
        if v >= 60 {
            return Err(format!("bad time {s:?}"));
        }
        total += if i == 1 { v * 60 } else { v };
    }
    Ok(if neg { -total } else { total })
}

/// A time of day with an optional `w`, `s`, `u`, `g` or `z` suffix (zic.8, the AT field).
fn parse_at(s: &str) -> Result<(i64, AtKind), String> {
    let (body, kind) = match s.as_bytes().last() {
        Some(b'w') => (&s[..s.len() - 1], AtKind::Wall),
        Some(b's') => (&s[..s.len() - 1], AtKind::Std),
        Some(b'u' | b'g' | b'z') => (&s[..s.len() - 1], AtKind::Ut),
        _ => (s, AtKind::Wall),
    };
    Ok((parse_hms(body)?, kind))
}

/// The SAVE field: an amount with an optional `s` (standard time) or `d` (daylight saving time) suffix; without one,
/// the time is daylight saving time when the amount is not zero (zic.8, the SAVE field). Negative amounts are
/// allowed (Europe/Dublin's winter time).
fn parse_save(s: &str) -> Result<(i64, bool), String> {
    let (body, dst) = match s.as_bytes().last() {
        Some(b'd') => (&s[..s.len() - 1], Some(true)),
        Some(b's') => (&s[..s.len() - 1], Some(false)),
        _ => (s, None),
    };
    let save = parse_hms(body)?;
    Ok((save, dst.unwrap_or(save != 0)))
}

fn parse_year(s: &str) -> Result<i64, String> {
    let digits = s.strip_prefix('-').unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) || digits.len() > 6 {
        return Err(format!("bad year {s:?}"));
    }
    s.parse::<i64>().map_err(|_| format!("bad year {s:?}"))
}

fn parse_month(s: &str) -> Result<u32, String> {
    lookup(s, &MONTHS)
        .map(|i| i as u32 + 1)
        .ok_or_else(|| format!("bad month {s:?}"))
}

fn parse_weekday(s: &str) -> Result<u32, String> {
    lookup(s, &WEEKDAYS)
        .map(|i| i as u32)
        .ok_or_else(|| format!("bad weekday {s:?}"))
}

fn parse_dom(s: &str) -> Result<u32, String> {
    if s.is_empty() || s.len() > 2 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("bad day {s:?}"));
    }
    let d: u32 = s.parse().map_err(|_| format!("bad day {s:?}"))?;
    if (1..=31).contains(&d) {
        Ok(d)
    } else {
        Err(format!("bad day {s:?}"))
    }
}

/// The ON field: `5`, `lastSun`, `Sun>=8` or `Sun<=25`.
pub fn parse_day(s: &str) -> Result<DaySpec, String> {
    if let Some(rest) = s.strip_prefix("last") {
        return Ok(DaySpec::Last(parse_weekday(rest)?));
    }
    if let Some((wd, d)) = s.split_once(">=") {
        return Ok(DaySpec::Geq(parse_weekday(wd)?, parse_dom(d)?));
    }
    if let Some((wd, d)) = s.split_once("<=") {
        return Ok(DaySpec::Leq(parse_weekday(wd)?, parse_dom(d)?));
    }
    Ok(DaySpec::Dom(parse_dom(s)?))
}

fn parse_until(f: &[String]) -> Result<Option<Until>, String> {
    if f.is_empty() {
        return Ok(None);
    }
    if f.len() > 4 {
        return Err("too many UNTIL fields".into());
    }
    let year = parse_year(&f[0])?;
    let month = match f.get(1) {
        Some(m) => parse_month(m)?,
        None => 1,
    };
    let day = match f.get(2) {
        Some(d) => parse_day(d)?,
        None => DaySpec::Dom(1),
    };
    let (time, kind) = match f.get(3) {
        Some(t) => parse_at(t)?,
        None => (0, AtKind::Wall),
    };
    Ok(Some(Until {
        year,
        month,
        day,
        time,
        kind,
    }))
}

fn parse_format(s: &str) -> Result<String, String> {
    let mut chars = s.chars();
    let mut specs = 0;
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.next() {
                Some('s' | 'z') => specs += 1,
                _ => return Err(format!("bad FORMAT {s:?}")),
            }
        }
    }
    if specs > 1 || (specs == 1 && s.contains('/')) || s.is_empty() {
        return Err(format!("bad FORMAT {s:?}"));
    }
    Ok(s.to_string())
}

/// `STDOFF RULES FORMAT [UNTIL]`, the fields after a `Zone` line's name and of a continuation line.
fn parse_zone_line(f: &[String]) -> Result<ZoneLine, String> {
    if f.len() < 3 {
        return Err("a zone line needs STDOFF, RULES and FORMAT".into());
    }
    let stdoff = parse_hms(&f[0])?;
    let r = &f[1];
    let rules = if r == "-" || r.is_empty() {
        LineRules::None
    } else if r.as_bytes()[0].is_ascii_digit()
        || (r.len() > 1 && r.as_bytes()[0] == b'-' && r.as_bytes()[1].is_ascii_digit())
    {
        let (save, isdst) = parse_save(r)?;
        LineRules::Fixed { save, isdst }
    } else {
        LineRules::Named(r.clone())
    };
    let format = parse_format(&f[2])?;
    let until = parse_until(&f[3..])?;
    Ok(ZoneLine {
        stdoff,
        rules,
        format,
        until,
    })
}

fn parse_rule(f: &[String]) -> Result<(String, Rule), String> {
    if f.len() != 10 {
        return Err("a Rule line has 10 fields".into());
    }
    let from = match lookup(&f[2], &["minimum", "maximum"]) {
        Some(_) => return Err(format!("unsupported FROM {:?}", f[2])),
        None => parse_year(&f[2])?,
    };
    let to = match lookup(&f[3], &["only", "maximum", "minimum"]) {
        Some(0) => from,
        Some(1) => i64::MAX,
        Some(_) => return Err(format!("unsupported TO {:?}", f[3])),
        None => parse_year(&f[3])?,
    };
    if to < from {
        return Err("TO is before FROM".into());
    }
    if f[4] != "-" && !f[4].is_empty() {
        return Err(format!("unsupported TYPE {:?}", f[4]));
    }
    let month = parse_month(&f[5])?;
    let day = parse_day(&f[6])?;
    let (at, at_kind) = parse_at(&f[7])?;
    let (save, isdst) = parse_save(&f[8])?;
    let letters = if f[9] == "-" {
        String::new()
    } else {
        f[9].clone()
    };
    let rule = Rule {
        from,
        to,
        month,
        day,
        at,
        at_kind,
        save,
        isdst,
        letters,
    };
    Ok((f[1].clone(), rule))
}

impl Data {
    /// Reads one input file's text into `self`. `file` names it in errors.
    pub fn read(&mut self, file: &str, text: &str) -> Result<(), String> {
        let mut continuation = false;
        for (n, line) in text.lines().enumerate() {
            let at = |e: String| format!("{file}:{}: {e}", n + 1);
            let f = fields(line).map_err(at)?;
            if f.is_empty() {
                continue;
            }
            if continuation {
                let zl = parse_zone_line(&f).map_err(at)?;
                continuation = zl.until.is_some();
                self.zones.last_mut().expect("a zone is open").1.push(zl);
                continue;
            }
            match lookup(&f[0], &["Rule", "Zone", "Link"]) {
                Some(0) => {
                    let (name, rule) = parse_rule(&f).map_err(at)?;
                    self.rules.entry(name).or_default().push(rule);
                }
                Some(1) => {
                    if f.len() < 5 {
                        return Err(at("a Zone line needs NAME STDOFF RULES FORMAT".into()));
                    }
                    let zl = parse_zone_line(&f[2..]).map_err(at)?;
                    continuation = zl.until.is_some();
                    self.zones.push((f[1].clone(), vec![zl]));
                }
                Some(2) => {
                    if f.len() != 3 {
                        return Err(at("a Link line has 3 fields".into()));
                    }
                    self.links.push((f[1].clone(), f[2].clone()));
                }
                _ => return Err(at(format!("unknown line type {:?}", f[0]))),
            }
        }
        if continuation {
            return Err(format!("{file}: the last zone expects a continuation line"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(parse_hms("2:00").unwrap(), 7200);
        assert_eq!(parse_hms("-0:25:21").unwrap(), -(25 * 60 + 21));
        assert_eq!(parse_hms("25:00").unwrap(), 90_000);
        assert_eq!(parse_hms("0").unwrap(), 0);
        assert_eq!(parse_hms("1").unwrap(), 3600);
        assert!(parse_hms("1:60").is_err());
        assert!(parse_hms("1:5").is_err());
        assert!(parse_hms("").is_err());
        assert!(parse_hms("1:00:00.5").is_err());
        assert_eq!(parse_at("1:00u").unwrap(), (3600, AtKind::Ut));
        assert_eq!(parse_at("2:00s").unwrap(), (7200, AtKind::Std));
        assert_eq!(parse_at("2:00").unwrap(), (7200, AtKind::Wall));
        assert_eq!(parse_save("-1:00").unwrap(), (-3600, true));
        assert_eq!(parse_save("0").unwrap(), (0, false));
        assert_eq!(parse_save("1:00s").unwrap(), (3600, false));
        assert_eq!(parse_save("0d").unwrap(), (0, true));
    }

    #[test]
    fn days() {
        assert_eq!(parse_day("lastSun").unwrap(), DaySpec::Last(0));
        assert_eq!(parse_day("Sun>=8").unwrap(), DaySpec::Geq(0, 8));
        assert_eq!(parse_day("Sat<=25").unwrap(), DaySpec::Leq(6, 25));
        assert_eq!(parse_day("15").unwrap(), DaySpec::Dom(15));
        assert_eq!(parse_day("lastSunday").unwrap(), DaySpec::Last(0));
        assert!(
            parse_day("lastS").is_err(),
            "S is ambiguous: Sunday or Saturday"
        );
        assert!(parse_day("32").is_err());
        assert_eq!(parse_month("Oct").unwrap(), 10);
        assert!(parse_month("Ju").is_err(), "June or July");
    }

    #[test]
    fn lines() {
        let mut d = Data::default();
        d.read(
            "t",
            "Rule\tUS\t2007\tmax\t-\tMar\tSun>=8\t2:00\t1:00\tD\n\
             Rule\tUS\t2007\tonly\t-\tNov\tSun>=1\t2:00\t0\tS # c\n\
             Zone X -4:56:02 - LMT 1883 Nov 18 17:00u\n\
             \t\t-5:00 US E%sT\n\
             Link X Y\n",
        )
        .unwrap();
        assert_eq!(d.rules["US"][0].to, i64::MAX);
        assert_eq!(d.rules["US"][1].to, 2007);
        assert_eq!(d.zones[0].1.len(), 2);
        let u = d.zones[0].1[0].until.unwrap();
        assert_eq!(
            (u.year, u.month, u.day, u.time, u.kind),
            (1883, 11, DaySpec::Dom(18), 61_200, AtKind::Ut)
        );
        assert_eq!(d.zones[0].1[1].rules, LineRules::Named("US".into()));
        assert_eq!(d.links, vec![("X".into(), "Y".into())]);
        assert!(Data::default().read("t", "Zone X 0 - A 1990\n").is_err());
        assert!(Data::default().read("t", "Zone X 0 - %q\n").is_err());
    }
}
