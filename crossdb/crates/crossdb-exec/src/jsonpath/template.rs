//! `.datetime(template)` templates (DB 41 decisions 42 and 49).
//!
//! PostgreSQL 17's `to_timestamp` patterns (its docs' section 9.8, Table 9.27 and 9.28) in its standard mode, the
//! mode its jsonpath uses (`src/backend/utils/adt/formatting.c`, REL_17_STABLE: `parse_format` with `STD_FLAG`,
//! `DCH_from_char` with `std`, `do_to_timestamp`, `parse_datetime`): the three jsonpath limits are that every
//! pattern must be matched, only `-` `.` `/` `,` `'` `;` `:` and space are separators, and separators and quoted
//! text match the input exactly. The result type follows the patterns used: date fields give a `DATE`, time fields
//! a `TIME`, both a `TIMESTAMP`, and a zone field adds `WITH TIME ZONE`.
//!
//! Deviations, by decision: `TZ`/`tz` accepts only a signed offset (as `OF`) or the names UTC, GMT and Z (decision
//! 49), where PostgreSQL also accepts the abbreviations of its `timezone_abbreviations` setting; `TM` (localized
//! names) reads English names, as there is no locale. Results outside CrossDB's datetime range (years 1 to 9999)
//! are errors.

use crossdb_types::time::{
    Date, TICKS_PER_DAY, TICKS_PER_HOUR, TICKS_PER_MINUTE, TICKS_PER_SECOND, Time, TimeTz,
    Timestamp, TimestampTz,
};
use crossdb_types::value::Value;

use crate::error::{ExecError, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Mode {
    #[default]
    None,
    Gregorian,
    IsoWeek,
}

// The variants spell PostgreSQL's pattern names (`YYYY`, `TZH`), so they keep its capitals.
#[allow(clippy::upper_case_acronyms)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kw {
    ADDots,
    AMDots,
    AD,
    AM,
    BCDots,
    BC,
    CC,
    DayUpper,
    DDD,
    DD,
    DyUpper,
    Day,
    Dy,
    D,
    FF(u8),
    FX,
    HH24,
    HH12,
    HH,
    IDDD,
    ID,
    IW,
    IYYY,
    IYY,
    IY,
    I,
    J,
    MI,
    MM,
    MonthUpper,
    MonUpper,
    MS,
    Month,
    Mon,
    OF,
    PMDots,
    PM,
    Q,
    RM,
    SSSS,
    SS,
    TZH,
    TZM,
    TZ,
    US,
    WW,
    W,
    YCommaYYY,
    YYYY,
    YYY,
    YY,
    Y,
    AdDotsLower,
    AmDotsLower,
    AdLower,
    AmLower,
    BcDotsLower,
    BcLower,
    DayLower,
    DyLower,
    MonthLower,
    MonLower,
    PmDotsLower,
    PmLower,
    RmLower,
    TzLower,
}

/// PostgreSQL's `DCH_keywords`, in its order (a longer keyword before its prefixes): name, keyword, whether it reads
/// digits, and its date convention.
const KEYWORDS: &[(&str, Kw, bool, Mode)] = {
    use Kw::*;
    use Mode::{Gregorian as G, IsoWeek as W_, None as N};
    &[
        ("A.D.", ADDots, false, N),
        ("A.M.", AMDots, false, N),
        ("AD", AD, false, N),
        ("AM", AM, false, N),
        ("B.C.", BCDots, false, N),
        ("BC", BC, false, N),
        ("CC", CC, true, N),
        ("DAY", DayUpper, false, N),
        ("DDD", DDD, true, G),
        ("DD", DD, true, G),
        ("DY", DyUpper, false, N),
        ("Day", Day, false, N),
        ("Dy", Dy, false, N),
        ("D", D, true, G),
        ("FF1", FF(1), true, N),
        ("FF2", FF(2), true, N),
        ("FF3", FF(3), true, N),
        ("FF4", FF(4), true, N),
        ("FF5", FF(5), true, N),
        ("FF6", FF(6), true, N),
        ("FX", FX, false, N),
        ("HH24", HH24, true, N),
        ("HH12", HH12, true, N),
        ("HH", HH, true, N),
        ("IDDD", IDDD, true, W_),
        ("ID", ID, true, W_),
        ("IW", IW, true, W_),
        ("IYYY", IYYY, true, W_),
        ("IYY", IYY, true, W_),
        ("IY", IY, true, W_),
        ("I", I, true, W_),
        ("J", J, true, N),
        ("MI", MI, true, N),
        ("MM", MM, true, G),
        ("MONTH", MonthUpper, false, G),
        ("MON", MonUpper, false, G),
        ("MS", MS, true, N),
        ("Month", Month, false, G),
        ("Mon", Mon, false, G),
        ("OF", OF, false, N),
        ("P.M.", PMDots, false, N),
        ("PM", PM, false, N),
        ("Q", Q, true, N),
        ("RM", RM, false, G),
        ("SSSSS", SSSS, true, N),
        ("SSSS", SSSS, true, N),
        ("SS", SS, true, N),
        ("TZH", TZH, false, N),
        ("TZM", TZM, true, N),
        ("TZ", TZ, false, N),
        ("US", US, true, N),
        ("WW", WW, true, G),
        ("W", W, true, G),
        ("Y,YYY", YCommaYYY, true, G),
        ("YYYY", YYYY, true, G),
        ("YYY", YYY, true, G),
        ("YY", YY, true, G),
        ("Y", Y, true, G),
        ("a.d.", AdDotsLower, false, N),
        ("a.m.", AmDotsLower, false, N),
        ("ad", AdLower, false, N),
        ("am", AmLower, false, N),
        ("b.c.", BcDotsLower, false, N),
        ("bc", BcLower, false, N),
        ("cc", CC, true, N),
        ("day", DayLower, false, N),
        ("ddd", DDD, true, G),
        ("dd", DD, true, G),
        ("dy", DyLower, false, N),
        ("d", D, true, G),
        ("ff1", FF(1), true, N),
        ("ff2", FF(2), true, N),
        ("ff3", FF(3), true, N),
        ("ff4", FF(4), true, N),
        ("ff5", FF(5), true, N),
        ("ff6", FF(6), true, N),
        ("fx", FX, false, N),
        ("hh24", HH24, true, N),
        ("hh12", HH12, true, N),
        ("hh", HH, true, N),
        ("iddd", IDDD, true, W_),
        ("id", ID, true, W_),
        ("iw", IW, true, W_),
        ("iyyy", IYYY, true, W_),
        ("iyy", IYY, true, W_),
        ("iy", IY, true, W_),
        ("i", I, true, W_),
        ("j", J, true, N),
        ("mi", MI, true, N),
        ("mm", MM, true, G),
        ("month", MonthLower, false, G),
        ("mon", MonLower, false, G),
        ("ms", MS, true, N),
        ("of", OF, false, N),
        ("p.m.", PmDotsLower, false, N),
        ("pm", PmLower, false, N),
        ("q", Q, true, N),
        ("rm", RmLower, false, G),
        ("sssss", SSSS, true, N),
        ("ssss", SSSS, true, N),
        ("ss", SS, true, N),
        ("tzh", TZH, false, N),
        ("tzm", TZM, true, N),
        ("tz", TzLower, false, N),
        ("us", US, true, N),
        ("ww", WW, true, G),
        ("w", W, true, G),
        ("y,yyy", YCommaYYY, true, G),
        ("yyyy", YYYY, true, G),
        ("yyy", YYY, true, G),
        ("yy", YY, true, G),
        ("y", Y, true, G),
    ]
};

const DATED: u8 = 1;
const TIMED: u8 = 2;
const ZONED: u8 = 4;

impl Kw {
    /// PostgreSQL's `DCH_datetime_type` bit for the keyword.
    fn flags(self) -> u8 {
        use Kw::*;
        match self {
            FX | IW => 0,
            ADDots | AdDotsLower | AD | AdLower | BCDots | BcDotsLower | BC | BcLower => DATED,
            AMDots | AmDotsLower | AM | AmLower | PMDots | PmDotsLower | PM | PmLower | HH
            | HH12 | HH24 | MI | SS | MS | US | FF(_) | SSSS => TIMED,
            TZ | TzLower | OF | TZH | TZM => ZONED,
            _ => DATED,
        }
    }
}

#[derive(Clone, Debug)]
enum Node {
    Field {
        name: &'static str,
        kw: Kw,
        digits: bool,
        mode: Mode,
        fm: bool,
        th: bool,
    },
    /// A separator or a space: the input must have exactly this character.
    Sep(char),
    /// A character of double-quoted text: the input must have exactly this character.
    Char(char),
}

/// A parsed template.
#[derive(Clone, Debug)]
pub struct Template {
    nodes: Vec<Node>,
    flags: u8,
}

fn bad_format(msg: impl Into<String>) -> ExecError {
    ExecError::invalid_datetime(msg.into())
}

fn overflow(msg: impl Into<String>) -> ExecError {
    ExecError::datetime_field(msg.into())
}

impl Template {
    /// Parses a template in PostgreSQL's standard mode.
    pub fn parse(text: &str) -> Result<Template> {
        let cs: Vec<char> = text.chars().collect();
        let mut nodes = Vec::new();
        let mut i = 0;
        let starts = |i: usize, s: &str| -> bool {
            let n = s.chars().count();
            i + n <= cs.len() && cs[i..i + n].iter().copied().eq(s.chars())
        };
        while i < cs.len() {
            let mut fm = false;
            for p in ["FM", "fm", "TM", "tm"] {
                if starts(i, p) {
                    fm = p.eq_ignore_ascii_case("FM");
                    i += 2;
                    break;
                }
            }
            if i >= cs.len() {
                break;
            }
            if let Some(&(name, kw, digits, mode)) =
                KEYWORDS.iter().find(|(name, ..)| starts(i, name))
            {
                i += name.chars().count();
                let mut th = false;
                for p in ["TH", "th", "SP"] {
                    if starts(i, p) {
                        th = p != "SP";
                        i += 2;
                        break;
                    }
                }
                nodes.push(Node::Field {
                    name,
                    kw,
                    digits,
                    mode,
                    fm,
                    th,
                });
                continue;
            }
            let c = cs[i];
            if c == '"' {
                // Double-quoted text, with a backslash quoting the next character.
                i += 1;
                while i < cs.len() {
                    if cs[i] == '"' {
                        i += 1;
                        break;
                    }
                    if cs[i] == '\\' && i + 1 < cs.len() {
                        i += 1;
                    }
                    nodes.push(Node::Char(cs[i]));
                    i += 1;
                }
                continue;
            }
            if !"-./,':; ".contains(c) {
                return Err(ExecError::json_path_invalid(format!(
                    "invalid datetime format separator: \"{c}\""
                )));
            }
            nodes.push(Node::Sep(c));
            i += 1;
        }
        let flags = nodes
            .iter()
            .map(|n| match n {
                Node::Field { kw, .. } => kw.flags(),
                _ => 0,
            })
            .fold(0, |a, b| a | b);
        Ok(Template { nodes, flags })
    }

    /// Parses `input` by the template, giving a `DATE`, `TIME`, `TIME WITH TIME ZONE`, `TIMESTAMP` or `TIMESTAMP
    /// WITH TIME ZONE`.
    pub fn read(&self, input: &str) -> Result<Value> {
        let s: Vec<char> = input.chars().collect();
        let mut f = Fields::default();
        self.match_input(&s, &mut f)?;
        build(&f, self.flags, input)
    }

    /// `DCH_from_char` in standard (and so fixed-format) mode.
    fn match_input(&self, s: &[char], f: &mut Fields) -> Result<()> {
        let mut at = 0;
        let mut n = 0;
        while n < self.nodes.len() && at < s.len() {
            match &self.nodes[n] {
                Node::Sep(c) => {
                    if s[at] != *c {
                        return Err(bad_format(format!("unmatched format separator \"{c}\"")));
                    }
                    at += 1;
                }
                Node::Char(c) => {
                    if s[at] != *c {
                        return Err(bad_format(format!("unmatched format character \"{c}\"")));
                    }
                    at += 1;
                }
                Node::Field {
                    name, kw, mode, th, ..
                } => {
                    if *mode != Mode::None {
                        if f.mode == Mode::None {
                            f.mode = *mode;
                        } else if f.mode != *mode {
                            return Err(bad_format(
                                "invalid combination of date conventions: don't mix Gregorian and ISO week date \
                                 conventions in a formatting template",
                            ));
                        }
                    }
                    self.field(n, name, *kw, s, &mut at, f)?;
                    if *th && field_skips_th(*kw) {
                        at = (at + 2).min(s.len());
                    }
                }
            }
            n += 1;
        }
        if n < self.nodes.len() {
            return Err(bad_format("input string is too short for datetime format"));
        }
        while at < s.len() && is_space(s[at]) {
            at += 1;
        }
        if at < s.len() {
            return Err(bad_format(
                "trailing characters remain in input string after datetime format",
            ));
        }
        Ok(())
    }

    /// PostgreSQL's `is_next_separator`: whether the field at `n` may read a variable number of digits.
    fn next_is_separator(&self, n: usize) -> bool {
        if let Some(Node::Field { th: true, .. }) = self.nodes.get(n) {
            return true;
        }
        match self.nodes.get(n + 1) {
            None => true,
            Some(Node::Field { digits, .. }) => !digits,
            Some(Node::Char(c)) | Some(Node::Sep(c)) => !c.is_ascii_digit(),
        }
    }

    /// `from_char_parse_int_len`: an integer of at most `len` characters (any number in fill mode or before a
    /// non-digit node), set into `dest` unless the field was already set to another non-zero value.
    fn int(
        &self,
        n: usize,
        name: &str,
        s: &[char],
        at: &mut usize,
        len: usize,
        dest: Option<&mut i64>,
    ) -> Result<usize> {
        let init = *at;
        while *at < s.len() && is_space(s[*at]) {
            *at += 1;
        }
        let fm = matches!(self.nodes[n], Node::Field { fm: true, .. });
        let value = if fm || self.next_is_separator(n) {
            let (v, used) = strtol(&s[init..]);
            *at = init + used;
            v
        } else {
            let avail = s.len() - *at;
            if avail < len {
                return Err(bad_format(format!(
                    "source string too short for \"{name}\" formatting field: it needs {len} characters, but only \
                     {avail} remain"
                )));
            }
            let (v, used) = strtol(&s[*at..*at + len]);
            if used > 0 && used < len {
                return Err(bad_format(format!(
                    "invalid value \"{}\" for \"{name}\": it needs {len} characters, but only {used} could be parsed",
                    s[*at..*at + len].iter().collect::<String>()
                )));
            }
            *at += used;
            v
        };
        if *at == init {
            return Err(bad_format(format!(
                "invalid value \"{}\" for \"{name}\": the value must be an integer",
                s[init..(init + len).min(s.len())]
                    .iter()
                    .collect::<String>()
            )));
        }
        let v = value
            .filter(|v| (i64::from(i32::MIN)..=i64::from(i32::MAX)).contains(v))
            .ok_or_else(|| {
                overflow(format!(
                    "value for \"{name}\" in source string is out of range"
                ))
            })?;
        if let Some(d) = dest {
            set(d, v, name)?;
        }
        Ok(*at - init)
    }

    fn field(
        &self,
        n: usize,
        name: &str,
        kw: Kw,
        s: &[char],
        at: &mut usize,
        f: &mut Fields,
    ) -> Result<()> {
        use Kw::*;
        let klen = name.chars().count();
        match kw {
            FX => {}
            AMDots | PMDots | AmDotsLower | PmDotsLower => {
                let v = seq(s, at, &["a.m.", "p.m.", "A.M.", "P.M."], name)?;
                set(&mut f.pm, (v % 2) as i64, name)?;
                f.clock12 = true;
            }
            AM | PM | AmLower | PmLower => {
                let v = seq(s, at, &["am", "pm", "AM", "PM"], name)?;
                set(&mut f.pm, (v % 2) as i64, name)?;
                f.clock12 = true;
            }
            HH | HH12 => {
                self.int(n, name, s, at, 2, Some(&mut f.hh))?;
                f.clock12 = true;
            }
            HH24 => {
                self.int(n, name, s, at, 2, Some(&mut f.hh))?;
            }
            MI => {
                self.int(n, name, s, at, klen, Some(&mut f.mi))?;
            }
            SS => {
                self.int(n, name, s, at, klen, Some(&mut f.ss))?;
            }
            MS => {
                let len = self.int(n, name, s, at, 3, Some(&mut f.ms))?;
                // 25 is 0.25 and 250 is 0.25 too; 025 is 0.025.
                f.ms *= match len {
                    1 => 100,
                    2 => 10,
                    _ => 1,
                };
            }
            FF(_) | US => {
                let len = if let FF(k) = kw {
                    f.ff = i64::from(k);
                    usize::from(k)
                } else {
                    6
                };
                let used = self.int(n, name, s, at, len, Some(&mut f.us))?;
                f.us *= match used {
                    1 => 100_000,
                    2 => 10_000,
                    3 => 1_000,
                    4 => 100,
                    5 => 10,
                    _ => 1,
                };
            }
            SSSS => {
                self.int(n, name, s, at, klen, Some(&mut f.ssss))?;
            }
            TZ | TzLower => {
                // Decision 49: UTC, GMT or Z, else an offset as OF reads it.
                let rest: String = s[*at..].iter().take(3).collect::<String>();
                if rest.len() >= 3
                    && (rest[..3].eq_ignore_ascii_case("utc")
                        || rest[..3].eq_ignore_ascii_case("gmt"))
                {
                    f.has_tz = true;
                    f.tzsign = 0;
                    *at += 3;
                } else if s.get(*at).is_some_and(|c| c.eq_ignore_ascii_case(&'z')) {
                    f.has_tz = true;
                    f.tzsign = 0;
                    *at += 1;
                } else if s.get(*at).is_some_and(|c| c.is_ascii_alphabetic()) {
                    return Err(bad_format(format!(
                        "invalid value \"{}\" for \"{name}\": only UTC, GMT, Z and offsets are recognized as time \
                         zones",
                        s[*at..]
                            .iter()
                            .take_while(|c| !c.is_whitespace())
                            .collect::<String>()
                    )));
                } else {
                    self.offset(n, name, s, at, f, true)?;
                }
            }
            OF => self.offset(n, name, s, at, f, true)?,
            TZH => self.offset(n, name, s, at, f, false)?,
            TZM => {
                if f.tzsign == 0 {
                    f.tzsign = 1;
                }
                self.int(n, name, s, at, 2, Some(&mut f.tzm))?;
            }
            ADDots | BCDots | AdDotsLower | BcDotsLower => {
                let v = seq(s, at, &["a.d.", "b.c.", "A.D.", "B.C."], name)?;
                set(&mut f.bc, (v % 2) as i64, name)?;
            }
            AD | BC | AdLower | BcLower => {
                let v = seq(s, at, &["ad", "bc", "AD", "BC"], name)?;
                set(&mut f.bc, (v % 2) as i64, name)?;
            }
            MonthUpper | Month | MonthLower => {
                let v = seq(s, at, &MONTHS_FULL, name)?;
                set(&mut f.mm, v as i64 + 1, name)?;
            }
            MonUpper | Mon | MonLower => {
                let v = seq(s, at, &MONTHS, name)?;
                set(&mut f.mm, v as i64 + 1, name)?;
            }
            MM => {
                self.int(n, name, s, at, klen, Some(&mut f.mm))?;
            }
            DayUpper | Day | DayLower => {
                let v = seq(s, at, &DAYS, name)?;
                set(&mut f.d, v as i64, name)?;
                f.d += 1;
            }
            DyUpper | Dy | DyLower => {
                let v = seq(s, at, &DAYS_SHORT, name)?;
                set(&mut f.d, v as i64, name)?;
                f.d += 1;
            }
            DDD => {
                self.int(n, name, s, at, klen, Some(&mut f.ddd))?;
            }
            IDDD => {
                self.int(n, name, s, at, 3, Some(&mut f.ddd))?;
            }
            DD => {
                self.int(n, name, s, at, klen, Some(&mut f.dd))?;
            }
            D => {
                self.int(n, name, s, at, klen, Some(&mut f.d))?;
            }
            ID => {
                self.int(n, name, s, at, 1, Some(&mut f.d))?;
                // Shift to Sunday = 1.
                f.d += 1;
                if f.d > 7 {
                    f.d = 1;
                }
            }
            WW | IW => {
                self.int(n, name, s, at, klen, Some(&mut f.ww))?;
            }
            Q => {
                // Read and ignored, as PostgreSQL does.
                self.int(n, name, s, at, klen, None)?;
            }
            CC => {
                self.int(n, name, s, at, klen, Some(&mut f.cc))?;
            }
            YCommaYYY => {
                // sscanf("%d,%03d"): millennia, a comma, then up to three digits.
                let start = *at;
                let (m, used) = strtol(&s[*at..]);
                let m = m.filter(|_| used > 0);
                let mut j = *at + used;
                let years = if let Some(m) = m
                    && s.get(j) == Some(&',')
                {
                    j += 1;
                    let k = s[j..]
                        .iter()
                        .take(3)
                        .take_while(|c| c.is_ascii_digit())
                        .count();
                    (k > 0).then(|| {
                        let y: i64 = s[j..j + k].iter().collect::<String>().parse().unwrap_or(0);
                        j += k;
                        m * 1000 + y
                    })
                } else {
                    None
                };
                let Some(y) = years else {
                    *at = start;
                    return Err(bad_format("invalid input string for \"Y,YYY\""));
                };
                set(&mut f.year, y, name)?;
                f.yysz = 4;
                *at = j;
            }
            YYYY | IYYY => {
                self.int(n, name, s, at, klen, Some(&mut f.year))?;
                f.yysz = 4;
            }
            YYY | IYY | YY | IY | Y | I => {
                let len = self.int(n, name, s, at, klen, Some(&mut f.year))?;
                if len < 4 {
                    f.year = adjust_partial_year_to_2020(f.year);
                }
                f.yysz = klen as i64;
            }
            RM | RmLower => {
                let v = seq(
                    s,
                    at,
                    &[
                        "xii", "xi", "x", "ix", "viii", "vii", "vi", "v", "iv", "iii", "ii", "i",
                    ],
                    name,
                )?;
                set(&mut f.mm, 12 - v as i64, name)?;
            }
            W => {
                self.int(n, name, s, at, klen, Some(&mut f.w))?;
            }
            J => {
                self.int(n, name, s, at, klen, Some(&mut f.j))?;
            }
        }
        Ok(())
    }

    /// `OF` (and `TZ`'s offset form) and `TZH`: a sign (`+`, `-` or a space), two hour digits, and for `OF` an
    /// optional `:` and two minute digits.
    fn offset(
        &self,
        n: usize,
        name: &str,
        s: &[char],
        at: &mut usize,
        f: &mut Fields,
        minutes: bool,
    ) -> Result<()> {
        match s.get(*at) {
            Some('+') | Some(' ') => {
                f.tzsign = 1;
                *at += 1;
            }
            Some('-') => {
                f.tzsign = -1;
                *at += 1;
            }
            _ => f.tzsign = 1,
        }
        self.int(n, name, s, at, 2, Some(&mut f.tzh))?;
        if minutes && s.get(*at) == Some(&':') {
            *at += 1;
            self.int(n, name, s, at, 2, Some(&mut f.tzm))?;
        }
        Ok(())
    }
}

/// The keywords after which a `TH`/`th` suffix skips two input characters (`SKIP_THth` in the numeric fields).
fn field_skips_th(kw: Kw) -> bool {
    use Kw::*;
    matches!(
        kw,
        HH | HH12
            | HH24
            | MI
            | SS
            | MS
            | FF(_)
            | US
            | SSSS
            | MM
            | DDD
            | IDDD
            | DD
            | D
            | ID
            | WW
            | IW
            | Q
            | CC
            | YCommaYYY
            | YYYY
            | IYYY
            | YYY
            | IYY
            | YY
            | IY
            | Y
            | I
            | W
            | J
    )
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MONTHS_FULL: [&str; 12] = [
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
const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const DAYS_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// C's `isspace` in the C locale.
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// C's `strtol(s, &end, 10)`: leading spaces, a sign, then digits. The value (`None` on overflow) and the
/// characters used (0 when there are no digits).
fn strtol(s: &[char]) -> (Option<i64>, usize) {
    let mut i = 0;
    while i < s.len() && is_space(s[i]) {
        i += 1;
    }
    let neg = match s.get(i) {
        Some('-') => {
            i += 1;
            true
        }
        Some('+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let start = i;
    let mut v: Option<i64> = Some(0);
    while i < s.len() && s[i].is_ascii_digit() {
        let d = i64::from(s[i] as u8 - b'0');
        v = v
            .and_then(|v| v.checked_mul(10))
            .and_then(|v| v.checked_add(d));
        i += 1;
    }
    if i == start {
        return (Some(0), 0);
    }
    (v.map(|v| if neg { -v } else { v }), i)
}

/// `from_char_seq_search` over ASCII names: the index of the first name the input starts with, ignoring case.
fn seq(s: &[char], at: &mut usize, names: &[&str], field: &str) -> Result<usize> {
    for (k, name) in names.iter().enumerate() {
        let n = name.chars().count();
        if *at + n <= s.len()
            && s[*at..*at + n]
                .iter()
                .zip(name.chars())
                .all(|(a, b)| a.eq_ignore_ascii_case(&b))
        {
            *at += n;
            return Ok(k);
        }
    }
    Err(bad_format(format!(
        "invalid value \"{}\" for \"{field}\": the given value did not match any of the allowed values for this \
         field",
        s[*at..]
            .iter()
            .take_while(|c| !c.is_whitespace())
            .collect::<String>()
    )))
}

/// `from_char_set_int`: a field set twice must get the same value (zero counts as unset).
fn set(dest: &mut i64, v: i64, name: &str) -> Result<()> {
    if *dest != 0 && *dest != v {
        return Err(bad_format(format!(
            "conflicting values for \"{name}\" field in formatting string"
        )));
    }
    *dest = v;
    Ok(())
}

fn adjust_partial_year_to_2020(year: i64) -> i64 {
    match year {
        y if y < 70 => y + 2000,
        y if y < 100 => y + 1900,
        y if y < 520 => y + 2000,
        y if y < 1000 => y + 1000,
        y => y,
    }
}

/// The fields read from the input (PostgreSQL's `TmFromChar`).
#[derive(Default)]
struct Fields {
    mode: Mode,
    hh: i64,
    pm: i64,
    mi: i64,
    ss: i64,
    ssss: i64,
    d: i64,
    dd: i64,
    ddd: i64,
    mm: i64,
    ms: i64,
    year: i64,
    bc: i64,
    ww: i64,
    w: i64,
    cc: i64,
    j: i64,
    us: i64,
    yysz: i64,
    ff: i64,
    clock12: bool,
    tzsign: i64,
    tzh: i64,
    tzm: i64,
    has_tz: bool,
}

/// Julian Day Number of 1970-01-01.
const JD_1970: i64 = 2_440_588;

/// Days from 1970-01-01 to a proleptic Gregorian date, years astronomical (Howard Hinnant, "chrono-Compatible
/// Low-Level Date Algorithms", `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The inverse (`civil_from_days`).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn date2j(y: i64, m: i64, d: i64) -> i64 {
    days_from_civil(y, m, d) + JD_1970
}

fn j2date(j: i64) -> (i64, i64, i64) {
    civil_from_days(j - JD_1970)
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

/// PostgreSQL's `isoweek2j`: the Julian day of Monday of ISO week `week` of `year`.
fn isoweek2j(year: i64, week: i64) -> i64 {
    let day4 = date2j(year, 1, 4);
    // j2day: 0 is Sunday.
    let day0 = (day4 - 1 + 1).rem_euclid(7);
    (week - 1) * 7 + (day4 - day0)
}

/// `do_to_timestamp` and `parse_datetime`: the fields as a value of the template's type.
fn build(f: &Fields, flags: u8, input: &str) -> Result<Value> {
    let (mut hour, mut min, mut sec) = (0i64, 0i64, 0i64);
    let (mut year, mut mon, mut mday) = (0i64, 1i64, 1i64);
    let (mut has_year, mut has_mon, mut has_day) = (false, false, false);
    if f.ssss != 0 {
        hour = f.ssss / 3600;
        min = f.ssss % 3600 / 60;
        sec = f.ssss % 60;
    }
    if f.ss != 0 {
        sec = f.ss;
    }
    if f.mi != 0 {
        min = f.mi;
    }
    if f.hh != 0 {
        hour = f.hh;
    }
    if f.clock12 {
        if !(1..=12).contains(&hour) {
            return Err(bad_format(format!(
                "hour \"{hour}\" is invalid for the 12-hour clock: use the 24-hour clock, or give an hour between \
                 1 and 12"
            )));
        }
        if f.pm != 0 && hour < 12 {
            hour += 12;
        } else if f.pm == 0 && hour == 12 {
            hour = 0;
        }
    }
    let mut cc = f.cc;
    if f.year != 0 {
        if cc != 0 && f.yysz <= 2 {
            if f.bc != 0 {
                cc = -cc;
            }
            year = f.year % 100;
            if year != 0 {
                if cc >= 0 {
                    year += (cc - 1) * 100;
                } else {
                    year = (cc + 1) * 100 - year + 1;
                }
            } else {
                year = cc * 100 + if cc >= 0 { 0 } else { 1 };
            }
        } else {
            year = f.year;
            if f.bc != 0 {
                year = -year;
            }
            if year < 0 {
                year += 1;
            }
        }
        has_year = true;
    } else if cc != 0 {
        if f.bc != 0 {
            cc = -cc;
        }
        year = if cc >= 0 {
            (cc - 1) * 100 + 1
        } else {
            cc * 100 + 1
        };
        has_year = true;
    }
    if f.j != 0 {
        (year, mon, mday) = j2date(f.j);
        (has_year, has_mon, has_day) = (true, true, true);
    }
    let mut ddd = f.ddd;
    let mut dd = f.dd;
    if f.ww != 0 {
        if f.mode == Mode::IsoWeek {
            let mut j = isoweek2j(year, f.ww);
            if f.d != 0 {
                j += if f.d > 1 { f.d - 2 } else { 6 };
            }
            (year, mon, mday) = j2date(j);
            (has_year, has_mon, has_day) = (true, true, true);
        } else {
            ddd = (f.ww - 1) * 7 + 1;
        }
    }
    if f.w != 0 {
        dd = (f.w - 1) * 7 + 1;
    }
    if dd != 0 {
        mday = dd;
        has_day = true;
    }
    if f.mm != 0 {
        mon = f.mm;
        has_mon = true;
    }
    if ddd != 0 && (mon <= 1 || mday <= 1) {
        if year == 0 && f.bc == 0 {
            return Err(bad_format(
                "cannot calculate day of year without year information",
            ));
        }
        if f.mode == Mode::IsoWeek {
            let j0 = isoweek2j(year, 1) - 1;
            (year, mon, mday) = j2date(j0 + ddd);
            (has_year, has_mon, has_day) = (true, true, true);
        } else {
            const YSUM: [[i64; 13]; 2] = [
                [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334, 365],
                [0, 31, 60, 91, 121, 152, 182, 213, 244, 274, 305, 335, 366],
            ];
            let y = &YSUM[usize::from(is_leap(year))];
            let mut i = 1;
            while i <= 12 && ddd > y[i] {
                i += 1;
            }
            let i = i.min(12);
            if mon <= 1 {
                mon = i as i64;
            }
            if mday <= 1 {
                mday = ddd - y[i - 1];
            }
            (has_mon, has_day) = (true, true);
        }
    }
    let fsec = f.ms * 1000 + f.us;
    let field_overflow = || overflow(format!("date/time field value out of range: \"{input}\""));
    // ValidateDate, as far as the fields set.
    if has_mon && !(1..=12).contains(&mon) {
        return Err(field_overflow());
    }
    if has_day && !(1..=31).contains(&mday) {
        return Err(field_overflow());
    }
    if has_year && has_mon && has_day && mday > month_len(year, mon) {
        return Err(field_overflow());
    }
    if !(0..24).contains(&hour)
        || !(0..60).contains(&min)
        || !(0..60).contains(&sec)
        || !(0..1_000_000).contains(&fsec)
    {
        return Err(field_overflow());
    }
    let offset = if f.tzsign != 0 {
        if !(0..=15).contains(&f.tzh) || !(0..60).contains(&f.tzm) {
            return Err(overflow(format!(
                "time zone displacement out of range: \"{input}\""
            )));
        }
        Some(f.tzsign * (f.tzh * 60 + f.tzm))
    } else if f.has_tz {
        Some(0)
    } else {
        None
    };
    let ticks = round_ticks(
        hour * TICKS_PER_HOUR + min * TICKS_PER_MINUTE + sec * TICKS_PER_SECOND + fsec * 10,
        f.ff,
    );
    let date = || -> Result<Date> {
        let range = |_| overflow(format!("date out of range: \"{input}\""));
        let y = i32::try_from(year).map_err(range)?;
        let m = u32::try_from(mon).map_err(range)?;
        let d = u32::try_from(mday).map_err(range)?;
        Date::from_ymd(y, m, d)
            .map_err(|e| overflow(format!("date out of range: \"{input}\": {e}")))
    };
    let offset16 = |o: i64| -> Result<i16> {
        i16::try_from(o).map_err(|_| overflow("time zone displacement out of range"))
    };
    let dated = flags & DATED != 0;
    let timed = flags & TIMED != 0;
    let zoned = flags & ZONED != 0;
    let missing_zone = || bad_format("missing time zone in input string");
    Ok(match (dated, timed, zoned) {
        (true, true, true) => {
            let o = offset16(offset.ok_or_else(missing_zone)?)?;
            let local = timestamp(date()?, ticks)?;
            Value::TimestampTz(
                TimestampTz::from_local(local, o).map_err(|e| overflow(e.to_string()))?,
            )
        }
        (true, true, false) => Value::Timestamp(timestamp(date()?, ticks)?),
        (true, false, true) => return Err(bad_format("datetime format is zoned but not timed")),
        (true, false, false) => Value::Date(date()?),
        (false, true, true) => {
            let o = offset16(offset.ok_or_else(missing_zone)?)?;
            Value::TimeTz(
                TimeTz::new(ticks % TICKS_PER_DAY, o).map_err(|e| overflow(e.to_string()))?,
            )
        }
        (false, true, false) => {
            Value::Time(Time::new(ticks % TICKS_PER_DAY).map_err(|e| overflow(e.to_string()))?)
        }
        (false, false, _) => return Err(bad_format("datetime format is not dated and not timed")),
    })
}

fn timestamp(date: Date, ticks: i64) -> Result<Timestamp> {
    Timestamp::new(i64::from(date.day()) * TICKS_PER_DAY + ticks)
        .map_err(|e| overflow(e.to_string()))
}

fn month_len(y: i64, m: i64) -> i64 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Ticks rounded half up to `p` fractional digits of a second (0 or more than 6: unchanged, as PostgreSQL's
/// precision is at most microseconds).
pub fn round_ticks(ticks: i64, p: i64) -> i64 {
    if !(1..=6).contains(&p) {
        return ticks;
    }
    let unit = 10i64.pow((7 - p) as u32);
    (ticks + unit / 2) / unit * unit
}

/// The standard's ISO formats, which `.datetime()` without a template tries in order (PostgreSQL's
/// `executeDateTimeMethod`).
pub const ISO_FORMATS: &[&str] = &[
    "yyyy-mm-dd",
    "HH24:MI:SS.USTZ",
    "HH24:MI:SSTZ",
    "HH24:MI:SS.US",
    "HH24:MI:SS",
    "yyyy-mm-dd HH24:MI:SS.USTZ",
    "yyyy-mm-dd HH24:MI:SSTZ",
    "yyyy-mm-dd\"T\"HH24:MI:SS.USTZ",
    "yyyy-mm-dd\"T\"HH24:MI:SSTZ",
    "yyyy-mm-dd HH24:MI:SS.US",
    "yyyy-mm-dd HH24:MI:SS",
    "yyyy-mm-dd\"T\"HH24:MI:SS.US",
    "yyyy-mm-dd\"T\"HH24:MI:SS",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn read(t: &str, s: &str) -> Result<String> {
        Template::parse(t)?.read(s).map(|v| v.to_text())
    }

    #[test]
    fn reads_postgresql_examples() {
        // PostgreSQL's examples (section 9.16.2.3 and 9.8).
        assert_eq!(read("HH24:MI", "12:30").unwrap(), "12:30:00");
        assert_eq!(
            read("HH24:MI YYYY-MM-DD", "03:04 2015-02-01").unwrap(),
            "2015-02-01 03:04:00"
        );
        assert_eq!(read("yyyy-mm-dd", "2015-8-1").unwrap(), "2015-08-01");
        assert_eq!(
            read("HH24:MI:SS.MS", "15:12:02.020").unwrap(),
            "15:12:02.02"
        );
        assert_eq!(
            read("HH24:MI:SS.MS.US", "15:12:02.020.001230").unwrap(),
            "15:12:02.02123"
        );
        assert_eq!(read("SS.MS", "12.3").unwrap(), "00:00:12.3");
        assert_eq!(read("YYYY-MON-DD", "2000-JUN-03").unwrap(), "2000-06-03");
        assert_eq!(
            read("FMMonth DD, YYYY", "march 05, 2021").unwrap(),
            "2021-03-05"
        );
        assert_eq!(read("IYYY-IW-ID", "2006-42-4").unwrap(), "2006-10-19");
        assert_eq!(read("IYYY-IDDD", "2006-291").unwrap(), "2006-10-19");
        assert_eq!(read("YYYY-DDD", "2024-060").unwrap(), "2024-02-29");
        assert_eq!(read("YY-MM-DD", "95-01-02").unwrap(), "1995-01-02");
        assert_eq!(read("J", "2451545").unwrap(), "2000-01-01");
        assert_eq!(read("HH12:MI AM", "12:15 am").unwrap(), "00:15:00");
        assert_eq!(read("HH:MI P.M.", "01:15 p.m.").unwrap(), "13:15:00");
        assert_eq!(read("YYYY-RM-DD", "2020-xii-25").unwrap(), "2020-12-25");
        assert_eq!(
            read("YYYY-MM-DD\"T\"HH24:MI:SS", "2023-08-15T12:34:56").unwrap(),
            "2023-08-15 12:34:56"
        );
        assert!(
            read("HH24:MI:SSTZ", "12:34:56+05:30")
                .unwrap()
                .starts_with("12:34:56+05:30")
        );
        assert!(read("YYYY-MM-DD HH24:MI TZH:TZM", "2023-08-15 12:34 -03:00").is_ok());
        assert!(read("HH24:MI TZ", "12:34 UTC").is_ok());
        assert!(
            read("Y,YYY-MM-DD", "2,021-01-02")
                .unwrap()
                .starts_with("2021-01-02")
        );
    }

    #[test]
    fn standard_mode_limits() {
        // Separators match exactly, nothing is left unmatched, no trailing text.
        assert_eq!(
            read("YYYY-MM-DD", "2015/08/01").unwrap_err().code,
            "CQ-RUN-0004"
        );
        assert_eq!(
            read("YYYY-MM-DD HH24", "2015-08-01").unwrap_err().code,
            "CQ-RUN-0004"
        );
        assert_eq!(
            read("YYYY-MM-DD", "2015-08-01 junk").unwrap_err().code,
            "CQ-RUN-0004"
        );
        assert_eq!(Template::parse("YYYYxMM").unwrap_err().code, "CQ-JSON-0003");
        assert_eq!(
            read("YYYY-MM-DD", "2015-02-30").unwrap_err().code,
            "CQ-RUN-0005"
        );
        assert_eq!(read("HH24:MI", "25:00").unwrap_err().code, "CQ-RUN-0005");
        assert_eq!(read("HH12", "13").unwrap_err().code, "CQ-RUN-0004");
        assert_eq!(
            read("HH24:MI TZ", "12:34 EST").unwrap_err().code,
            "CQ-RUN-0004"
        );
        assert_eq!(read("YYYY-IW", "2020-10").unwrap_err().code, "CQ-RUN-0004");
        assert_eq!(
            read("YYYY-MM-ID", "2020-01-1").unwrap_err().code,
            "CQ-RUN-0004"
        );
        assert_eq!(read("TZH", "05").unwrap_err().code, "CQ-RUN-0004");
        assert_eq!(read("MI", "").unwrap_err().code, "CQ-RUN-0004");
    }

    #[test]
    fn julian_days_and_rounding() {
        assert_eq!(date2j(2000, 1, 1), 2_451_545);
        assert_eq!(j2date(2_451_545), (2000, 1, 1));
        assert_eq!(j2date(date2j(-4713, 11, 24)), (-4713, 11, 24));
        assert_eq!(round_ticks(1_234_567, 2), 1_200_000);
        assert_eq!(round_ticks(1_250_000, 1), 1_000_000);
        assert_eq!(round_ticks(1_550_000, 1), 2_000_000);
    }
}
