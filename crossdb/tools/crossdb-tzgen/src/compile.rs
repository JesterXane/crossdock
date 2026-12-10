//! Compiles one zone's lines and rules into UTC transitions, the way `zic` does, plus a repeating rule for the
//! years after the last explicit transition.
//!
//! The algorithm follows `outzone` and the "Optimize" step of `writezone` in `zic.c` (tz distribution,
//! <https://data.iana.org/time-zones/tz-link.html>) as described by zic.8
//! (<https://man7.org/linux/man-pages/man8/zic.8.html>): each zone line's rules are applied year by year in time
//! order; a rule's time is turned into UT with the line's standard offset and the amount saved by the rule before
//! it; the type in effect at the start of a line is the one set by the line's latest rule before that start; an
//! UNTIL time is turned into UT with the offsets in effect just before it.
//!
//! The repeating rule plays the part of the POSIX TZ string at the end of a TZif version 2+ file (RFC 9636,
//! section 3.3): two yearly rules, each with the type it switches to.
//!
//! Times are seconds counted from 1970-01-01T00:00:00Z without leap seconds (POSIX time), as zic counts them when
//! no leap second file is given.

use crate::cal::{days_from_civil, month_len, weekday, year_of_seconds};
use crate::parse::{AtKind, Data, DaySpec, LineRules, Rule, ZoneLine};

/// A local time type: total UT offset in seconds, daylight saving flag and abbreviation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Ty {
    pub off: i64,
    pub isdst: bool,
    pub abbr: String,
}

/// One rule of the repeating rule set used after the last explicit transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FooterRule {
    pub month: u32,
    pub day: DaySpec,
    /// The rule's AT time, seconds after local midnight.
    pub at: i64,
    /// Seconds to subtract from the AT time to get UT: 0 for `u`, the standard offset for `s`, and the standard
    /// offset plus the other rule's saved amount for wall clock time.
    pub at_utc_delta: i64,
    pub ty: Ty,
}

/// A compiled zone.
#[derive(Debug, Clone)]
pub struct Compiled {
    /// Every type used; index 0 is the type before the first transition.
    pub types: Vec<Ty>,
    /// `(UT second, type index)`, ascending.
    pub transitions: Vec<(i64, usize)>,
    /// The two yearly rules that apply after the last transition, if the zone still changes.
    pub footer: Option<[FooterRule; 2]>,
}

/// The day number (from 1970-01-01) that a DaySpec picks in year `y`, month `m`.
pub fn day_of(y: i64, m: u32, spec: DaySpec) -> i64 {
    match spec {
        DaySpec::Dom(d) => days_from_civil(y, m, d),
        DaySpec::Last(wd) => {
            let last = days_from_civil(y, m, month_len(y, m));
            last - i64::from((weekday(last) + 7 - wd) % 7)
        }
        DaySpec::Geq(wd, d) => {
            let base = days_from_civil(y, m, d);
            base + i64::from((wd + 7 - weekday(base)) % 7)
        }
        DaySpec::Leq(wd, d) => {
            let base = days_from_civil(y, m, d);
            base - i64::from((weekday(base) + 7 - wd) % 7)
        }
    }
}

/// zic's `rpytime`: the rule's time in year `y`, as seconds of local "rule time" (not yet turned into UT).
fn rule_time(month: u32, day: DaySpec, at: i64, y: i64) -> i64 {
    day_of(y, month, day) * 86_400 + at
}

/// `+hh`, `+hhmm` or `+hhmmss`: zic's `%z` abbreviation for a UT offset.
fn abbr_offset(off: i64) -> String {
    let sign = if off < 0 { '-' } else { '+' };
    let a = off.abs();
    let (h, m, s) = (a / 3600, a / 60 % 60, a % 60);
    let mut out = format!("{sign}{h:02}");
    if m != 0 || s != 0 {
        out.push_str(&format!("{m:02}"));
        if s != 0 {
            out.push_str(&format!("{s:02}"));
        }
    }
    out
}

/// zic's `doabbr`: the abbreviation for a zone line's FORMAT. `letters` is `None` where `%s` can't be resolved.
fn abbr(line: &ZoneLine, letters: Option<&str>, isdst: bool, save: i64) -> Result<String, String> {
    let f = &line.format;
    if let Some((std, dst)) = f.split_once('/') {
        return Ok(if isdst { dst } else { std }.to_string());
    }
    if f.contains("%z") {
        return Ok(f.replace("%z", &abbr_offset(line.stdoff + save)));
    }
    if f.contains("%s") {
        return match letters {
            Some(l) => Ok(f.replace("%s", l)),
            None => Err(format!("can't determine the abbreviation for FORMAT {f:?}")),
        };
    }
    Ok(f.clone())
}

fn until_local(line: &ZoneLine) -> Option<(i64, AtKind)> {
    line.until
        .map(|u| (rule_time(u.month, u.day, u.time, u.year), u.kind))
}

/// The last year of explicit transitions for a zone: after it, only the final line's `max` rules apply.
pub fn cutoff_year(data: &Data, lines: &[ZoneLine]) -> Result<i64, String> {
    let mut y = 1970;
    if lines.len() > 1 {
        y = y.max(
            lines[lines.len() - 2]
                .until
                .expect("a non-final line has UNTIL")
                .year,
        );
    }
    if let LineRules::Named(name) = &lines[lines.len() - 1].rules {
        for r in rules_of(data, name)? {
            y = y.max(if r.to == i64::MAX { r.from } else { r.to });
        }
    }
    Ok(y + 1)
}

fn rules_of<'a>(data: &'a Data, name: &str) -> Result<&'a [Rule], String> {
    data.rules
        .get(name)
        .map(Vec::as_slice)
        .ok_or_else(|| format!("unknown rule set {name:?}"))
}

/// Compiles a zone, with explicit transitions for every year up to `cutoff` (inclusive).
pub fn compile_to(data: &Data, lines: &[ZoneLine], cutoff: i64) -> Result<Compiled, String> {
    let mut tts: Vec<(i64, Ty)> = Vec::new();
    let mut first_type: Option<Ty> = None;
    let mut default: Option<Ty> = None;
    let mut starttime = i64::MIN;
    let n = lines.len();
    for (i, zp) in lines.iter().enumerate() {
        let useuntil = i + 1 < n;
        let mut usestart = i > 0;
        let stdoff = zp.stdoff;
        let mut save: i64 = 0;
        let mut startbuf: Option<String> = None;
        let mut startoff = stdoff;
        let until = until_local(zp);
        fn add(first_type: &mut Option<Ty>, tts: &mut Vec<(i64, Ty)>, t: i64, ty: Ty) {
            if first_type.is_none() {
                *first_type = Some(ty.clone());
            }
            tts.push((t, ty));
        }
        match &zp.rules {
            LineRules::None | LineRules::Fixed { .. } => {
                let (s, isdst) = match zp.rules {
                    LineRules::Fixed { save, isdst } => (save, isdst),
                    _ => (0, false),
                };
                save = s;
                let ty = Ty {
                    off: stdoff + s,
                    isdst,
                    abbr: abbr(zp, None, isdst, s)?,
                };
                if usestart {
                    add(&mut first_type, &mut tts, starttime, ty);
                    usestart = false;
                } else {
                    if first_type.is_none() {
                        first_type = Some(ty.clone());
                    }
                    default = Some(ty);
                }
            }
            LineRules::Named(name) => {
                let rules = rules_of(data, name)?;
                let lo = rules.iter().map(|r| r.from).min().unwrap_or(cutoff);
                let hi = match zp.until {
                    Some(u) => u.year,
                    None => cutoff,
                };
                for year in lo..=hi {
                    let mut todo: Vec<Option<i64>> = rules
                        .iter()
                        .map(|r| {
                            (year >= r.from && year <= r.to)
                                .then(|| rule_time(r.month, r.day, r.at, year))
                        })
                        .collect();
                    loop {
                        let untiltime = until.map(|(t, kind)| {
                            let mut t = t;
                            if kind != AtKind::Ut {
                                t -= stdoff;
                            }
                            if kind == AtKind::Wall {
                                t -= save;
                            }
                            t
                        });
                        // The rule to do that takes effect earliest.
                        let mut k: Option<(usize, i64)> = None;
                        for (j, r) in rules.iter().enumerate() {
                            let Some(temp) = todo[j] else { continue };
                            let mut offset = if r.at_kind == AtKind::Ut { 0 } else { stdoff };
                            if r.at_kind == AtKind::Wall {
                                offset += save;
                            }
                            let jtime = temp - offset;
                            match k {
                                Some((_, kt)) if jtime == kt => {
                                    return Err(format!(
                                        "two rules of {name:?} for the same instant"
                                    ));
                                }
                                Some((_, kt)) if jtime > kt => {}
                                _ => k = Some((j, jtime)),
                            }
                        }
                        let Some((j, ktime)) = k else { break };
                        let rp = &rules[j];
                        todo[j] = None;
                        if let Some(ut) = untiltime
                            && useuntil
                            && ktime >= ut
                        {
                            if startbuf.is_none() && stdoff + rp.save == startoff {
                                startbuf = Some(abbr(zp, Some(&rp.letters), rp.isdst, rp.save)?);
                            }
                            break;
                        }
                        save = rp.save;
                        if usestart && ktime == starttime {
                            usestart = false;
                        }
                        if usestart {
                            if ktime < starttime {
                                startoff = stdoff + save;
                                startbuf = Some(abbr(zp, Some(&rp.letters), rp.isdst, rp.save)?);
                                continue;
                            }
                            if startbuf.is_none() && startoff == stdoff + save {
                                startbuf = Some(abbr(zp, Some(&rp.letters), rp.isdst, rp.save)?);
                            }
                        }
                        let ty = Ty {
                            off: stdoff + rp.save,
                            isdst: rp.isdst,
                            abbr: abbr(zp, Some(&rp.letters), rp.isdst, rp.save)?,
                        };
                        if default.is_none() && !rp.isdst {
                            default = Some(ty.clone());
                        }
                        add(&mut first_type, &mut tts, ktime, ty);
                    }
                }
            }
        }
        if usestart {
            let isdst = startoff != stdoff;
            let ab = match startbuf.take() {
                Some(b) => b,
                None => abbr(zp, None, isdst, save)?,
            };
            let ty = Ty {
                off: startoff,
                isdst,
                abbr: ab,
            };
            if default.is_none() && !isdst {
                default = Some(ty.clone());
            }
            add(&mut first_type, &mut tts, starttime, ty);
        }
        if let (true, Some((t, kind))) = (useuntil, until) {
            starttime = t;
            if kind == AtKind::Wall {
                starttime -= save;
            }
            if kind != AtKind::Ut {
                starttime -= stdoff;
            }
        }
    }
    let default = default.or(first_type).ok_or("a zone with no types")?;

    tts.sort_by_key(|&(t, _)| t);
    if tts.windows(2).any(|w| w[0].0 == w[1].0) {
        return Err("two transitions at the same instant".into());
    }
    // zic's "Optimize": a transition whose local time (just before it) is not after the previous kept transition's
    // local time (just before that one) replaces the previous one's type; a transition to the same type as the
    // previous kept one is dropped.
    let mut kept: Vec<(i64, Ty)> = Vec::new();
    for (at, ty) in tts {
        if let Some(last) = kept.last() {
            let before_last = if kept.len() == 1 {
                default.off
            } else {
                kept[kept.len() - 2].1.off
            };
            if at + last.1.off <= last.0 + before_last {
                let idx = kept.len() - 1;
                kept[idx].1 = ty;
                continue;
            }
            if last.1 == ty {
                continue;
            }
        }
        kept.push((at, ty));
    }

    let mut types = vec![default];
    let mut transitions = Vec::with_capacity(kept.len());
    for (at, ty) in kept {
        let idx = match types.iter().position(|t| *t == ty) {
            Some(i) => i,
            None => {
                types.push(ty);
                types.len() - 1
            }
        };
        transitions.push((at, idx));
    }
    let footer = footer(data, &lines[n - 1])?;
    Ok(Compiled {
        types,
        transitions,
        footer,
    })
}

/// The final line's `max` rules, if it has any: exactly two, as in every POSIX TZ string with DST.
fn footer(data: &Data, last: &ZoneLine) -> Result<Option<[FooterRule; 2]>, String> {
    let LineRules::Named(name) = &last.rules else {
        return Ok(None);
    };
    let max: Vec<&Rule> = rules_of(data, name)?
        .iter()
        .filter(|r| r.to == i64::MAX)
        .collect();
    match max.len() {
        0 => Ok(None),
        2 => {
            let make = |r: &Rule, other: &Rule| -> Result<FooterRule, String> {
                let at_utc_delta = match r.at_kind {
                    AtKind::Ut => 0,
                    AtKind::Std => last.stdoff,
                    AtKind::Wall => last.stdoff + other.save,
                };
                Ok(FooterRule {
                    month: r.month,
                    day: r.day,
                    at: r.at,
                    at_utc_delta,
                    ty: Ty {
                        off: last.stdoff + r.save,
                        isdst: r.isdst,
                        abbr: abbr(last, Some(&r.letters), r.isdst, r.save)?,
                    },
                })
            };
            Ok(Some([make(max[0], max[1])?, make(max[1], max[0])?]))
        }
        k => Err(format!(
            "rule set {name:?} has {k} rules running to max; 0 or 2 are supported"
        )),
    }
}

/// The footer's transitions in years `y0..=y1`: `(UT second, type)`.
pub fn footer_transitions(f: &[FooterRule; 2], y0: i64, y1: i64) -> Vec<(i64, &Ty)> {
    let mut out = Vec::new();
    for y in y0..=y1 {
        for r in f {
            out.push((rule_time(r.month, r.day, r.at, y) - r.at_utc_delta, &r.ty));
        }
    }
    out.sort_by_key(|&(t, _)| t);
    out
}

/// The type in effect at UT second `s`: the runtime lookup that `crossdb-types` repeats.
pub fn lookup(c: &Compiled, s: i64) -> &Ty {
    let idx = c.transitions.partition_point(|&(t, _)| t <= s);
    let (mut best, mut ty) = match idx {
        0 => (None, &c.types[0]),
        _ => (
            Some(c.transitions[idx - 1].0),
            &c.types[c.transitions[idx - 1].1],
        ),
    };
    if idx == c.transitions.len()
        && let Some(f) = &c.footer
    {
        let y = year_of_seconds(s);
        for (t, fty) in footer_transitions(f, y - 1, y + 1) {
            if t <= s && best.is_none_or(|b| t > b) {
                best = Some(t);
                ty = fty;
            }
        }
    }
    ty
}

/// Compiles a zone and checks that its footer reproduces 40 more years of explicit transitions.
pub fn compile(data: &Data, name: &str, lines: &[ZoneLine]) -> Result<Compiled, String> {
    let cutoff = cutoff_year(data, lines)?;
    let c = compile_to(data, lines, cutoff)?;
    let ext = compile_to(data, lines, cutoff + 40)?;
    let last = c.transitions.last().map_or(i64::MIN, |t| t.0);
    let end = days_from_civil(cutoff + 39, 1, 1) * 86_400;
    let mut probes: Vec<i64> = ext.transitions.iter().map(|t| t.0).collect();
    if let Some(f) = &c.footer {
        probes.extend(
            footer_transitions(f, cutoff - 1, cutoff + 40)
                .iter()
                .map(|t| t.0),
        );
    }
    for t in probes {
        for s in [t - 1, t, t + 1] {
            if s > last && s < end && lookup(&c, s) != lookup(&ext, s) {
                return Err(format!(
                    "{name}: the repeating rule disagrees with the explicit transitions at second {s}"
                ));
            }
        }
    }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(text: &str) -> Data {
        let mut d = Data::default();
        d.read("t", text).unwrap();
        d
    }

    #[test]
    fn day_specs() {
        // 2026: March 1 and November 1 are Sundays.
        assert_eq!(
            day_of(2026, 3, DaySpec::Geq(0, 8)),
            days_from_civil(2026, 3, 8)
        );
        assert_eq!(
            day_of(2026, 11, DaySpec::Geq(0, 1)),
            days_from_civil(2026, 11, 1)
        );
        assert_eq!(
            day_of(2026, 3, DaySpec::Last(0)),
            days_from_civil(2026, 3, 29)
        );
        assert_eq!(
            day_of(2026, 3, DaySpec::Leq(0, 25)),
            days_from_civil(2026, 3, 22)
        );
        // Rolls into the next month: the first Sunday on or after 2026-02-23 is 2026-03-01.
        assert_eq!(
            day_of(2026, 2, DaySpec::Geq(0, 23)),
            days_from_civil(2026, 3, 1)
        );
    }

    #[test]
    fn abbreviations() {
        assert_eq!(abbr_offset(20_700), "+0545");
        assert_eq!(abbr_offset(-18_000), "-05");
        assert_eq!(abbr_offset(-(4 * 3600 + 56 * 60 + 2)), "-045602");
        assert_eq!(abbr_offset(0), "+00");
    }

    #[test]
    fn new_york_like_zone() {
        let d = data(
            "Rule US 2007 max - Mar Sun>=8 2:00 1:00 D\n\
             Rule US 2007 max - Nov Sun>=1 2:00 0 S\n\
             Zone X -4:56:02 - LMT 2000\n\
             \t-5:00 US E%sT\n",
        );
        let c = compile(&d, "X", &d.zones[0].1).unwrap();
        assert_eq!(c.types[0].abbr, "LMT");
        // 2026-03-08 07:00Z switches to EDT, 2026-11-01 06:00Z back to EST.
        let start = days_from_civil(2026, 3, 8) * 86_400 + 7 * 3600;
        let end = days_from_civil(2026, 11, 1) * 86_400 + 6 * 3600;
        assert_eq!(lookup(&c, start - 1).abbr, "EST");
        assert_eq!(lookup(&c, start).abbr, "EDT");
        assert_eq!(lookup(&c, start).off, -4 * 3600);
        assert_eq!(lookup(&c, end - 1).abbr, "EDT");
        assert_eq!(lookup(&c, end).abbr, "EST");
        // The zone starts in 2000 on EST: no rule before it, so the start takes standard time.
        // 2000-01-01 00:00 LMT (-4:56:02) is 04:56:02Z.
        let y2000 = days_from_civil(2000, 1, 1) * 86_400 + 17_762;
        assert_eq!(lookup(&c, y2000).abbr, "EST");
        assert_eq!(lookup(&c, y2000 - 1).abbr, "LMT");
    }

    #[test]
    fn rules_before_a_line_start_set_its_type() {
        // The line starts in July, when the rules say DST is on.
        let d = data(
            "Rule R 1990 max - Apr 1 2:00 1:00 S\n\
             Rule R 1990 max - Oct 1 2:00 0 -\n\
             Zone X 1:00 - A 1995 Jul 1\n\
             \t1:00 R B%s\n",
        );
        let c = compile(&d, "X", &d.zones[0].1).unwrap();
        let t = days_from_civil(1995, 7, 1) * 86_400 - 3600;
        assert_eq!(lookup(&c, t - 1).abbr, "A");
        assert_eq!(lookup(&c, t - 1).off, 3600);
        assert_eq!(lookup(&c, t).abbr, "BS");
        assert_eq!(lookup(&c, t).off, 7200);
        assert!(lookup(&c, t).isdst);
    }

    #[test]
    fn three_max_rules_are_refused() {
        let d = data(
            "Rule R 1990 max - Apr 1 2:00 1:00 S\n\
             Rule R 1990 max - Jun 1 2:00 2:00 S\n\
             Rule R 1990 max - Oct 1 2:00 0 -\n\
             Zone X 1:00 R B%s\n",
        );
        assert!(compile(&d, "X", &d.zones[0].1).is_err());
    }
}
