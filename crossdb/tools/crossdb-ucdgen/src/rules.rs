//! A parser for CLDR collation tailoring rules: UTS 35 Part 5, section "Collation Rule Syntax"
//! (https://www.unicode.org/reports/tr35/tr35-collation.html).
//!
//! The parser turns a rule string into a list of [`Item`]s. Starred relations (`<*`, `<<*`, ...) are expanded into
//! one relation per character, as the spec's "Abbreviating Ordering Specifications" table defines. Applying the
//! items to collation elements (weight allocation) is separate.
//!
//! Syntax, as the spec states it:
//! - The ASCII characters U+0021..U+002F, U+003A..U+0040, U+005B..U+0060 and U+007B..U+007E are reserved for syntax.
//! - Pattern_White_Space between tokens is ignored; unquoted white space ends a reset or relation string.
//! - A pair of apostrophes quotes literal text; two adjacent apostrophes are one apostrophe.
//! - `\uhhhh`, `\U00hhhhhh`, `\t` and `\n` escapes are unescaped before the rules are parsed, so escaped syntax
//!   characters must still be quoted.
//! - `#` starts a comment that runs to the end of the line.

/// A relation's strength.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Strength {
    Primary,
    Secondary,
    Tertiary,
    Quaternary,
    /// `=`: sorts identically.
    Identical,
}

/// The logical reset positions of the spec's "Logical Reset Positions" table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Logical {
    FirstTertiaryIgnorable,
    LastTertiaryIgnorable,
    FirstSecondaryIgnorable,
    LastSecondaryIgnorable,
    FirstPrimaryIgnorable,
    LastPrimaryIgnorable,
    FirstVariable,
    LastVariable,
    FirstRegular,
    LastRegular,
    FirstImplicit,
    LastImplicit,
    FirstTrailing,
    LastTrailing,
}

const LOGICAL: [(&str, Logical); 14] = [
    ("first tertiary ignorable", Logical::FirstTertiaryIgnorable),
    ("last tertiary ignorable", Logical::LastTertiaryIgnorable),
    (
        "first secondary ignorable",
        Logical::FirstSecondaryIgnorable,
    ),
    ("last secondary ignorable", Logical::LastSecondaryIgnorable),
    ("first primary ignorable", Logical::FirstPrimaryIgnorable),
    ("last primary ignorable", Logical::LastPrimaryIgnorable),
    ("first variable", Logical::FirstVariable),
    ("last variable", Logical::LastVariable),
    ("first regular", Logical::FirstRegular),
    ("last regular", Logical::LastRegular),
    ("first implicit", Logical::FirstImplicit),
    ("last implicit", Logical::LastImplicit),
    ("first trailing", Logical::FirstTrailing),
    ("last trailing", Logical::LastTrailing),
];

/// A reset position.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Position {
    Text(String),
    Logical(Logical),
}

/// A setting of the spec's "Collation Settings" table, in rule syntax.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Setting {
    /// `[strength 1|2|3|4|I]`: 1 to 4, or 5 for identical.
    Strength(u8),
    /// `[alternate non-ignorable|shifted]`: true for shifted.
    AlternateShifted(bool),
    /// `[backwards 2]`.
    Backwards,
    Normalization(bool),
    CaseLevel(bool),
    /// `[caseFirst upper|lower|off]`.
    CaseFirst(Option<bool>),
    HiraganaQ(bool),
    NumericOrdering(bool),
    Reorder(Vec<String>),
    MaxVariable(String),
}

/// One parsed element of a rule string.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Item {
    Setting(Setting),
    /// `[import tag]`: a BCP 47 tag, optionally with `-u-co-<type>`.
    Import(String),
    /// `[suppressContractions [set]]`: the UnicodeSet pattern, unparsed.
    SuppressContractions(String),
    /// `[optimize [set]]`: the UnicodeSet pattern, unparsed.
    Optimize(String),
    /// `&` with an optional `[before 1|2|3]`.
    Reset {
        before: Option<Strength>,
        position: Position,
    },
    /// A relation to the preceding reset or relation: `prefix | string / extension`.
    Relation {
        strength: Strength,
        prefix: String,
        string: String,
        extension: String,
    },
}

/// A parse error with the character offset where it was found.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Error {
    pub at: usize,
    pub message: String,
}

fn err<T>(at: usize, message: impl Into<String>) -> Result<T, Error> {
    Err(Error {
        at,
        message: message.into(),
    })
}

fn is_syntax(c: char) -> bool {
    matches!(c, '\u{21}'..='\u{2F}' | '\u{3A}'..='\u{40}' | '\u{5B}'..='\u{60}' | '\u{7B}'..='\u{7E}')
}

/// Pattern_White_Space (UAX 31, section 4.1): U+0009..U+000D, U+0020, U+0085, U+200E, U+200F, U+2028, U+2029.
fn is_pattern_white_space(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{D}' | ' ' | '\u{85}' | '\u{200E}' | '\u{200F}' | '\u{2028}' | '\u{2029}'
    )
}

/// Unescapes `\uhhhh`, `\U00hhhhhh`, `\t` and `\n`. Any other backslash sequence is an error.
pub fn unescape(s: &str) -> Result<String, Error> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '\\' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let digits = match chars.get(i + 1) {
            Some('u') => 4,
            Some('U') => 8,
            Some('t') => {
                out.push('\t');
                i += 2;
                continue;
            }
            Some('n') => {
                out.push('\n');
                i += 2;
                continue;
            }
            _ => return err(i, "unsupported escape"),
        };
        let hex: String = chars.iter().skip(i + 2).take(digits).collect();
        // Every one must be an ASCII hex digit: `from_str_radix` alone also accepts a leading `+`.
        let cp = Some(&hex)
            .filter(|h| h.chars().count() == digits && h.chars().all(|c| c.is_ascii_hexdigit()))
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .and_then(char::from_u32);
        match cp {
            Some(c) => out.push(c),
            None => return err(i, format!("bad escape \\{}{hex}", chars[i + 1])),
        }
        i += 2 + digits;
    }
    Ok(out)
}

struct Parser {
    c: Vec<char>,
    i: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }

    /// Skips white space only: inside a reset, relation or setting, where UTS 35 Part 5 allows no comment.
    fn skip_space(&mut self) {
        while self.peek().is_some_and(is_pattern_white_space) {
            self.i += 1;
        }
    }

    /// Skips white space and comments: at the start, and after a complete reset, relation, setting or command
    /// (UTS 35 Part 5, "Rule Syntax").
    fn skip(&mut self) {
        while let Some(c) = self.peek() {
            if is_pattern_white_space(c) {
                self.i += 1;
            } else if c == '#' {
                while let Some(c) = self.peek() {
                    if c == '\n' || c == '\r' || c == '\u{85}' || c == '\u{2028}' || c == '\u{2029}'
                    {
                        break;
                    }
                    self.i += 1;
                }
            } else {
                break;
            }
        }
    }

    fn eat(&mut self, s: &str) -> bool {
        let n = s.chars().count();
        if self.c.len() >= self.i + n && self.c[self.i..self.i + n].iter().copied().eq(s.chars()) {
            self.i += n;
            true
        } else {
            false
        }
    }

    /// A reset or relation string: unquoted non-syntax, non-space characters and quoted segments.
    fn string(&mut self) -> Result<String, Error> {
        self.skip_space();
        let start = self.i;
        let mut s = String::new();
        while let Some(c) = self.peek() {
            if c == '\'' {
                self.i += 1;
                if self.peek() == Some('\'') {
                    s.push('\'');
                    self.i += 1;
                    continue;
                }
                loop {
                    match self.peek() {
                        None => return err(start, "unterminated quote"),
                        Some('\'') if self.c.get(self.i + 1) == Some(&'\'') => {
                            s.push('\'');
                            self.i += 2;
                        }
                        Some('\'') => {
                            self.i += 1;
                            break;
                        }
                        Some(q) => {
                            s.push(q);
                            self.i += 1;
                        }
                    }
                }
            } else if is_syntax(c) || is_pattern_white_space(c) {
                break;
            } else {
                s.push(c);
                self.i += 1;
            }
        }
        if s.is_empty() {
            return err(start, "expected a string");
        }
        Ok(s)
    }

    /// The text of a bracketed element after `[`, up to its matching `]` (nested brackets allowed).
    fn bracket(&mut self) -> Result<String, Error> {
        let start = self.i;
        let mut depth = 1;
        let mut s = String::new();
        while let Some(c) = self.peek() {
            self.i += 1;
            match c {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(s.trim().to_string());
                    }
                }
                _ => {}
            }
            s.push(c);
        }
        err(start, "unterminated [")
    }

    fn relation_op(&mut self) -> Option<(Strength, bool)> {
        let strength = if self.eat("<<<<") {
            Strength::Quaternary
        } else if self.eat("<<<") {
            Strength::Tertiary
        } else if self.eat("<<") {
            Strength::Secondary
        } else if self.eat("<") {
            Strength::Primary
        } else if self.eat("=") {
            Strength::Identical
        } else {
            return None;
        };
        Some((strength, self.eat("*")))
    }
}

fn on_off(at: usize, v: &str) -> Result<bool, Error> {
    match v {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => err(at, format!("expected on or off, found {v:?}")),
    }
}

fn setting_or_command(at: usize, body: &str) -> Result<Item, Error> {
    let (key, value) = body
        .split_once(char::is_whitespace)
        .map_or((body, ""), |(k, v)| (k, v.trim()));
    let item = match key {
        "strength" => Item::Setting(Setting::Strength(match value {
            "1" => 1,
            "2" => 2,
            "3" => 3,
            "4" => 4,
            "I" => 5,
            _ => return err(at, format!("bad strength {value:?}")),
        })),
        "alternate" => Item::Setting(Setting::AlternateShifted(match value {
            "non-ignorable" => false,
            "shifted" => true,
            _ => return err(at, format!("bad alternate {value:?}")),
        })),
        "backwards" if value == "2" => Item::Setting(Setting::Backwards),
        "normalization" => Item::Setting(Setting::Normalization(on_off(at, value)?)),
        "caseLevel" => Item::Setting(Setting::CaseLevel(on_off(at, value)?)),
        "caseFirst" => Item::Setting(Setting::CaseFirst(match value {
            "upper" => Some(true),
            "lower" => Some(false),
            "off" => None,
            _ => return err(at, format!("bad caseFirst {value:?}")),
        })),
        "hiraganaQ" => Item::Setting(Setting::HiraganaQ(on_off(at, value)?)),
        "numericOrdering" => Item::Setting(Setting::NumericOrdering(on_off(at, value)?)),
        "reorder" => Item::Setting(Setting::Reorder(
            value.split_whitespace().map(str::to_string).collect(),
        )),
        "maxVariable" => match value {
            "space" | "punct" | "symbol" | "currency" => {
                Item::Setting(Setting::MaxVariable(value.to_string()))
            }
            _ => return err(at, format!("bad maxVariable {value:?}")),
        },
        "import" if !value.is_empty() => Item::Import(value.to_string()),
        "suppressContractions" if value.starts_with('[') => {
            Item::SuppressContractions(value.to_string())
        }
        "optimize" if value.starts_with('[') => Item::Optimize(value.to_string()),
        _ => return err(at, format!("unknown setting or command [{body}]")),
    };
    Ok(item)
}

/// Parses a rule string (after XML decoding).
pub fn parse(rules: &str) -> Result<Vec<Item>, Error> {
    let mut p = Parser {
        c: unescape(rules)?.chars().collect(),
        i: 0,
    };
    let mut items = Vec::new();
    let mut in_chain = false;
    loop {
        p.skip();
        let at = p.i;
        let Some(c) = p.peek() else { break };
        if c == '&' {
            p.i += 1;
            p.skip_space();
            let mut before = None;
            if p.eat("[before") {
                // `[before 1]`: the space is part of the syntax, so `[before1]` is not accepted.
                if !p.peek().is_some_and(is_pattern_white_space) {
                    return err(at, "[before n] needs a space before n");
                }
                let body = p.bracket()?;
                before = Some(match body.as_str() {
                    "1" => Strength::Primary,
                    "2" => Strength::Secondary,
                    "3" => Strength::Tertiary,
                    _ => return err(at, format!("bad [before {body}]")),
                });
                p.skip_space();
            }
            let position = if p.peek() == Some('[') {
                p.i += 1;
                let body = p.bracket()?;
                match LOGICAL.iter().find(|(n, _)| *n == body) {
                    Some(&(_, l)) => Position::Logical(l),
                    None => return err(at, format!("unknown logical position [{body}]")),
                }
            } else {
                Position::Text(p.string()?)
            };
            items.push(Item::Reset { before, position });
            in_chain = true;
        } else if c == '[' {
            p.i += 1;
            let body = p.bracket()?;
            items.push(setting_or_command(at, &body)?);
            in_chain = false;
        } else if let Some((strength, starred)) = p.relation_op() {
            if !in_chain {
                return err(at, "a relation must follow a reset or another relation");
            }
            if let Some(Item::Reset {
                before: Some(b), ..
            }) = items.last()
                && *b != strength
            {
                return err(
                    at,
                    "the strength of [before n] must equal the following relation's",
                );
            }
            if starred {
                for ch in starred_chars(&mut p, at)? {
                    items.push(Item::Relation {
                        strength,
                        prefix: String::new(),
                        string: ch.to_string(),
                        extension: String::new(),
                    });
                }
                continue;
            }
            let mut string = p.string()?;
            let mut prefix = String::new();
            p.skip_space();
            if p.peek() == Some('|') {
                p.i += 1;
                prefix = string;
                string = p.string()?;
                p.skip_space();
            }
            let mut extension = String::new();
            if p.peek() == Some('/') {
                p.i += 1;
                extension = p.string()?;
            }
            items.push(Item::Relation {
                strength,
                prefix,
                string,
                extension,
            });
        } else {
            return err(at, format!("unexpected {c:?}"));
        }
    }
    Ok(items)
}

/// The characters of a starred relation: strings, with `-` between two single characters meaning a code point
/// range. The same character cannot end one range and start another.
fn starred_chars(p: &mut Parser, at: usize) -> Result<Vec<char>, Error> {
    let mut out: Vec<char> = p.string()?.chars().collect();
    let mut last_range_end: Option<usize> = None;
    loop {
        p.skip_space();
        if p.peek() != Some('-') {
            break;
        }
        p.i += 1;
        if last_range_end == Some(out.len()) {
            return err(at, "a character cannot end one range and start another");
        }
        let next: Vec<char> = p.string()?.chars().collect();
        let (Some(&lo), Some(&hi)) = (out.last(), next.first()) else {
            return err(at, "empty range");
        };
        if hi < lo {
            return err(at, format!("range {lo}-{hi} is reversed"));
        }
        for cp in lo as u32 + 1..=hi as u32 {
            if let Some(c) = char::from_u32(cp) {
                out.push(c);
            }
        }
        last_range_end = Some(out.len());
        out.extend(next.into_iter().skip(1));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(strength: Strength, s: &str) -> Item {
        Item::Relation {
            strength,
            prefix: String::new(),
            string: s.into(),
            extension: String::new(),
        }
    }

    fn reset(s: &str) -> Item {
        Item::Reset {
            before: None,
            position: Position::Text(s.into()),
        }
    }

    #[test]
    fn comments_only_between_items() {
        // At the start and after a complete reset, relation or setting.
        assert!(parse("# c\n&a # c\n< b # c\n[caseFirst upper] # c\n&c < d").is_ok());
        // Inside a reset, a relation or a starred list.
        for bad in ["& # c\na < b", "&a < # c\nb", "&a <* b # c\n- d"] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn before_needs_its_space() {
        assert!(parse("&[before 1]a < b").is_ok());
        assert!(parse("&[before1]a < b").is_err());
    }

    #[test]
    fn escapes_take_hex_digits_only() {
        assert_eq!(unescape(r"A\U0001F600").unwrap(), "A\u{1F600}");
        for bad in [r"\u+041", r"\u004", r"\u-041", r"\U+0001F60", r"\uD800"] {
            assert!(unescape(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn chains_and_strengths() {
        let items = parse("&a < b << c <<< d <<<< e = f").unwrap();
        assert_eq!(
            items,
            vec![
                reset("a"),
                rel(Strength::Primary, "b"),
                rel(Strength::Secondary, "c"),
                rel(Strength::Tertiary, "d"),
                rel(Strength::Quaternary, "e"),
                rel(Strength::Identical, "f"),
            ]
        );
    }

    #[test]
    fn before_contractions_and_extensions() {
        let items = parse("&[before 1]ǀ<å<<<Å<<<aa\n&t<<<þ/h").unwrap();
        assert_eq!(
            items[0],
            Item::Reset {
                before: Some(Strength::Primary),
                position: Position::Text("ǀ".into())
            }
        );
        assert_eq!(items[3], rel(Strength::Tertiary, "aa"));
        assert_eq!(
            items[5],
            Item::Relation {
                strength: Strength::Tertiary,
                prefix: String::new(),
                string: "þ".into(),
                extension: "h".into()
            }
        );
        assert!(
            parse("&[before 2]a<b").is_err(),
            "before strength must match"
        );
    }

    #[test]
    fn prefixes_quotes_escapes_and_comments() {
        // Two adjacent apostrophes are one apostrophe (as in ICU's CollationRuleParser::parseString), so ''''
        // is two apostrophes and '' is one.
        let items =
            parse("&a <<< a | '-' # comment\n&'\\u0020'='\\u3000' & '' < x & '''' < y").unwrap();
        assert_eq!(
            items[1],
            Item::Relation {
                strength: Strength::Tertiary,
                prefix: "a".into(),
                string: "-".into(),
                extension: String::new()
            }
        );
        assert_eq!(items[2], reset(" "));
        assert_eq!(items[3], rel(Strength::Identical, "\u{3000}"));
        assert_eq!(items[4], reset("'"));
        assert_eq!(items[6], reset("''"));
    }

    #[test]
    fn starred_ranges() {
        let items = parse("&a <* bcd-gp-s").unwrap();
        let strings: Vec<String> = items[1..]
            .iter()
            .map(|i| match i {
                Item::Relation { string, .. } => string.clone(),
                _ => panic!(),
            })
            .collect();
        assert_eq!(strings.concat(), "bcdefgpqrs");
        assert!(parse("&a <* a-d-g").is_err());
    }

    #[test]
    fn settings_commands_and_logical_positions() {
        let items = parse("[caseFirst upper][import de-u-co-phonebk]&[last variable]<x[suppressContractions [Љ-ґ]]").unwrap();
        assert_eq!(items[0], Item::Setting(Setting::CaseFirst(Some(true))));
        assert_eq!(items[1], Item::Import("de-u-co-phonebk".into()));
        assert_eq!(
            items[2],
            Item::Reset {
                before: None,
                position: Position::Logical(Logical::LastVariable)
            }
        );
        assert_eq!(items[4], Item::SuppressContractions("[Љ-ґ]".into()));
        assert!(parse("< x").is_err(), "a relation needs a reset");
        assert!(parse("[frobnicate on]").is_err());
    }
}
