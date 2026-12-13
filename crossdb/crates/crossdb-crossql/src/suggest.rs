//! Suggestions (user decision 8): "did you mean" for a misspelt keyword, and hand-written hints for common
//! mistakes (the 50 mistakes approved in decision 9; their snapshots are in `tests/mistakes.rs`).

use crate::error::{Code, Diagnostic};
use crate::keywords::Kw;
use crate::parse::Exp;
use crate::span::LineIndex;
use crate::token::{P, Tok, Token};

/// The keywords a statement may start with, for a typo where a statement was expected.
const STATEMENT_START: &[Kw] = &[
    Kw::From,
    Kw::With,
    Kw::Values,
    Kw::Match,
    Kw::Add,
    Kw::Truncate,
    Kw::Create,
    Kw::Alter,
    Kw::Drop,
    Kw::Start,
    Kw::Commit,
    Kw::Rollback,
    Kw::Savepoint,
    Kw::Release,
    Kw::Set,
    Kw::Explain,
];

/// Words that start a pipe step when written after `|>`, and the step to write for each (decision 25ax).
const STEP_WORDS: &[(&str, &str)] = &[
    ("WHERE", "|> WHERE ..."),
    ("SELECT", "|> SELECT ..."),
    ("GROUP", "|> AGGREGATE ... GROUP BY ..."),
    ("HAVING", "|> WHERE after |> AGGREGATE"),
    ("ORDER", "|> ORDER BY ..."),
    ("LIMIT", "|> LIMIT n"),
    ("JOIN", "|> JOIN t ON ..."),
];

/// Optimal string alignment distance (Damerau-Levenshtein with adjacent transpositions, each substring edited
/// once), on ASCII-uppercased text.
pub(crate) fn distance(a: &str, b: &str) -> usize {
    let a: Vec<u8> = a.bytes().map(|c| c.to_ascii_uppercase()).collect();
    let b: Vec<u8> = b.bytes().map(|c| c.to_ascii_uppercase()).collect();
    let (n, m) = (a.len(), b.len());
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = v;
        }
    }
    d[n][m]
}

/// The closest of `candidates` to `word`, if close enough to be a likely typo: at most 2 edits, and fewer edits
/// than half the word's length (so `AS` is never "corrected" to `AT`).
pub(crate) fn closest(word: &str, candidates: impl IntoIterator<Item = Kw>) -> Option<Kw> {
    if word.len() < 3 || !word.bytes().all(|c| c.is_ascii_alphabetic() || c == b'_') {
        return None;
    }
    let mut best: Option<(usize, Kw)> = None;
    for k in candidates {
        let t = k.text();
        if t.eq_ignore_ascii_case(word) {
            return None;
        }
        let dist = distance(word, t);
        if dist <= 2 && dist * 2 < word.len() && best.is_none_or(|(b, _)| dist < b) {
            best = Some((dist, k));
        }
    }
    best.map(|(_, k)| k)
}

/// "did you mean ...?" for a word found where keywords were expected.
pub(crate) fn keyword(found: &str, kind: Tok, expected: &[Exp]) -> Option<String> {
    if !matches!(kind, Tok::Ident | Tok::Kw(_)) {
        return None;
    }
    let mut candidates: Vec<Kw> = expected
        .iter()
        .filter_map(|e| match e {
            Exp::Kw(k) => Some(*k),
            _ => None,
        })
        .collect();
    if expected.contains(&Exp::Statement) {
        candidates.extend_from_slice(STATEMENT_START);
    }
    closest(found, candidates).map(|k| k.text().to_string())
}

/// The tokens of one diagnostic's statement, and where the diagnostic is in them.
struct At<'a> {
    src: &'a str,
    toks: &'a [Token],
    /// The token the diagnostic points at.
    i: usize,
    /// The statement's first token.
    first: usize,
    d: &'a Diagnostic,
}

impl At<'_> {
    fn text(&self, i: usize) -> &str {
        self.toks[i].span.text(self.src)
    }

    fn kind(&self, i: usize) -> Tok {
        self.toks[i].kind
    }

    fn found(&self) -> Tok {
        self.kind(self.i)
    }

    /// The `n`th token before the diagnostic's, within the statement.
    fn before(&self, n: usize) -> Option<usize> {
        (self.i >= self.first + n).then(|| self.i - n)
    }

    fn prev_is(&self, t: Tok) -> bool {
        self.before(1).is_some_and(|j| self.kind(j) == t)
    }

    fn expects(&self, what: &str) -> bool {
        self.d.expected.iter().any(|e| e == what)
    }

    /// The last `(` before the diagnostic that no `)` closes.
    fn unclosed_paren(&self) -> Option<usize> {
        let mut open = Vec::new();
        for j in self.first..self.i {
            match self.kind(j) {
                Tok::Punct(P::LParen) => open.push(j),
                Tok::Punct(P::RParen) => {
                    open.pop();
                }
                _ => {}
            }
        }
        open.pop()
    }

    fn statement_has(&self, k: Kw) -> bool {
        (self.first..self.i).any(|j| self.kind(j) == Tok::Kw(k))
    }
}

fn is_word(t: Tok) -> bool {
    matches!(t, Tok::Ident | Tok::Kw(_) | Tok::Delimited)
}

fn is_operand_end(t: Tok) -> bool {
    matches!(
        t,
        Tok::Ident
            | Tok::Delimited
            | Tok::Exact
            | Tok::Approx
            | Tok::String
            | Tok::Param
            | Tok::Punct(P::RParen | P::RBracket)
    )
}

/// A hand-written hint for a common mistake, or `None`.
pub(crate) fn hint(src: &str, toks: &[Token], d: &Diagnostic) -> Option<String> {
    let i = toks.iter().position(|t| {
        t.span.start == d.span.start && (t.span.end == d.span.end || d.code == Code::Syn0002)
    })?;
    let first = toks[..i]
        .iter()
        .rposition(|t| t.kind == Tok::Punct(P::Semi))
        .map_or(0, |j| j + 1);
    let at = At {
        src,
        toks,
        i,
        first,
        d,
    };
    lexical(&at)
        .or_else(|| arrows(&at))
        .or_else(|| graph_habits(&at))
        .or_else(|| pipes(&at))
        .or_else(|| commas(&at))
        .or_else(|| alias_typo(&at))
        .or_else(|| expressions(&at))
        .or_else(|| dialect_habits(&at))
        .or_else(|| statements(&at))
}

fn lexical(at: &At) -> Option<String> {
    let text = at.text(at.i);
    match at.d.code {
        Code::Lex0001 => {
            let q = text.chars().next()?;
            // `'it's'`: the string closed early at the inner quote, and the last quote opens a new one.
            if let (Some(p), Some(pp)) = (at.before(1), at.before(2))
                && at.toks[at.i].touches
                && at.toks[p].touches
                && at.kind(pp) == Tok::String
                && is_word(at.kind(p))
            {
                return Some(format!(
                    "the string ended at the {q} before {}; to put {q} inside a string, double it: {q}{q}",
                    at.text(p)
                ));
            }
            Some(format!(
                "close it with {q} (a {q} inside the string is written {q}{q})"
            ))
        }
        Code::Lex0002 => {
            let q = text.trim_start_matches('@').chars().next()?;
            Some(format!("close it with {q}"))
        }
        Code::Lex0003 => match text.chars().next()? {
            '`' => Some("quote identifiers with double quotes: \"name\"".into()),
            '&' => Some("&& is not an operator: use AND".into()),
            '\u{2018}' | '\u{2019}' => Some(
                "curly quotes often come from a word processor; use straight quotes: 'text'".into(),
            ),
            '\u{201C}' | '\u{201D}' => Some(
                "curly quotes often come from a word processor; quote names with straight double quotes: \"name\""
                    .into(),
            ),
            _ => None,
        },
        _ => {
            let found = at.found();
            // `/*` with no `*/` is not a comment: the lexer reads `/` and `*`.
            let slash_star = (found == Tok::Punct(P::Star)
                && at.prev_is(Tok::Punct(P::Slash))
                && at.toks[at.i].touches)
                || (found == Tok::Punct(P::Slash)
                    && at
                        .toks
                        .get(at.i + 1)
                        .is_some_and(|t| t.kind == Tok::Punct(P::Star) && t.touches));
            if slash_star {
                return Some("this /* starts no comment because nothing closes it; close it with */".into());
            }
            if found == Tok::Punct(P::Eq) && at.prev_is(Tok::Punct(P::Eq)) && at.toks[at.i].touches {
                return Some("comparison is a single =: a = 1".into());
            }
            None
        }
    }
}

fn arrows(at: &At) -> Option<String> {
    (at.d.code == Code::Syn0003)
        .then(|| "the characters of -> and ->> are written together, with no spaces".into())
}

/// Graph patterns written with arrows or parentheses, as in GQL or Cypher: CrossQL's graph steps use words.
fn graph_habits(at: &At) -> Option<String> {
    let found = at.found();
    if at.prev_is(Tok::Kw(Kw::Match)) && found == Tok::Punct(P::LParen) {
        return Some("a graph read names its start node: MATCH NODE n IS Label".into());
    }
    if at.statement_has(Kw::Match)
        && matches!(found, Tok::Punct(P::Minus | P::Lt | P::LBracket))
        && at.before(1).is_some_and(|p| is_word(at.kind(p)))
    {
        return Some("graph steps use words, not arrows: |> FOLLOW OUT label TO m".into());
    }
    None
}

/// The step a word would start after `|>`, if it is one of [`STEP_WORDS`].
fn step_for(word: &str) -> Option<&'static str> {
    STEP_WORDS
        .iter()
        .find(|(w, _)| w.eq_ignore_ascii_case(word))
        .map(|(_, s)| *s)
}

fn pipes(at: &At) -> Option<String> {
    let found = at.found();
    if found == Tok::Punct(P::Pipe)
        && at
            .toks
            .get(at.i + 1)
            .is_some_and(|t| t.kind == Tok::Punct(P::Gt) && !t.touches)
    {
        return Some("the pipe operator is |> with no space".into());
    }
    if at.prev_is(Tok::Punct(P::PipeGt)) {
        if found == Tok::Kw(Kw::Group) {
            return Some("grouping is |> AGGREGATE ... GROUP BY ...".into());
        }
        if at.text(at.i).eq_ignore_ascii_case("HAVING") {
            return Some("filter groups with |> WHERE after |> AGGREGATE".into());
        }
        return None;
    }
    // A step word with no |> before it: `FROM t WHERE x`. WHERE may have been read as an alias, so the error can
    // fall on the word after it.
    if !matches!(
        at.kind(at.first),
        Tok::Kw(Kw::From | Kw::Values | Kw::Match)
    ) {
        return None;
    }
    // Only where a step could follow: `FROM t WHERE x` reads WHERE as an alias, and `|>` is then expected.
    if !at.expects("|>") {
        return None;
    }
    let mut word = at.i;
    let mut step = step_for(at.text(at.i)).filter(|_| is_word(found));
    if step.is_none()
        && let Some(p) = at.before(1)
        && is_word(at.kind(p))
        && at
            .before(2)
            .is_some_and(|pp| at.kind(pp) != Tok::Punct(P::PipeGt))
    {
        step = step_for(at.text(p));
        word = p;
    }
    let step = step?;
    if at
        .before(1)
        .is_some_and(|p| p != word && at.kind(p) == Tok::Punct(P::PipeGt))
    {
        return None;
    }
    Some(format!(
        "after the source, each step starts with |>: write {step}"
    ))
}

fn commas(at: &At) -> Option<String> {
    let found = at.found();
    if !at.prev_is(Tok::Punct(P::Comma)) {
        return None;
    }
    let what = match found {
        Tok::Punct(P::RParen) => ")".to_string(),
        Tok::Kw(k) if k.is_reserved() => k.text().to_string(),
        Tok::Eof => return Some("remove the trailing comma, or add the missing item".into()),
        _ => return None,
    };
    Some(format!("remove the trailing comma before {what}"))
}

/// `FROM t |> SELECT a FORM t`: the misspelt keyword was read as an alias, and the error falls on the next word.
fn alias_typo(at: &At) -> Option<String> {
    let p = at.before(1)?;
    if at.kind(p) != Tok::Ident || !is_word(at.found()) {
        return None;
    }
    let word = at.text(p);
    let k = closest(word, [Kw::From, Kw::Join, Kw::On, Kw::Union, Kw::Using])?;
    Some(format!(
        "{word} was read as an alias; did you mean {}?",
        k.text()
    ))
}

fn expressions(at: &At) -> Option<String> {
    let found = at.found();
    let lines = LineIndex::new(at.src);
    if found == Tok::Punct(P::RParen) && at.unclosed_paren().is_none() && !at.expects(")") {
        return Some("this ) closes nothing: remove it, or add the missing (".into());
    }
    if at.expects(")")
        && let Some(open) = at.unclosed_paren()
    {
        let lc = lines.line_col(at.toks[open].span.start);
        return Some(format!("add ) to close the ( at {}:{}", lc.line, lc.column));
    }
    if at.expects("BY")
        && let Some(p) = at.before(1)
        && matches!(at.kind(p), Tok::Kw(Kw::Group | Kw::Order | Kw::Partition))
    {
        let w = at.text(p).to_ascii_uppercase();
        return Some(format!("write {w} BY ..."));
    }
    if at.expects("AND") && at.statement_has(Kw::Between) {
        return Some("write BETWEEN low AND high".into());
    }
    if (at.expects("(") && at.prev_is(Tok::Kw(Kw::In)))
        || (found == Tok::Punct(P::Comma)
            && at.before(2).is_some_and(|j| at.kind(j) == Tok::Kw(Kw::In)))
    {
        return Some("a list after IN goes in parentheses: IN (1, 2)".into());
    }
    if at.expects("JOIN")
        && let Some(p) = at.before(1)
        && matches!(
            at.kind(p),
            Tok::Kw(Kw::Inner | Kw::Left | Kw::Right | Kw::Full | Kw::Outer)
        )
    {
        let w = at.text(p).to_ascii_uppercase();
        return Some(format!("write {w} JOIN ..."));
    }
    if at.expects("THEN") && at.statement_has(Kw::When) {
        return Some("write WHEN condition THEN result".into());
    }
    if at.expects("END") && at.statement_has(Kw::Case) {
        return Some("close CASE with END".into());
    }
    if at.expects("KEY") && at.prev_is(Tok::Kw(Kw::Primary)) {
        return Some("write PRIMARY KEY".into());
    }
    if at.expects("SET") && at.statement_has(Kw::Update) {
        return Some("write |> UPDATE SET column = value".into());
    }
    if at.expects("ON") && at.statement_has(Kw::Join) {
        return Some("give the join a condition: JOIN t ON a.x = t.x, or USING (x); for none write CROSS JOIN".into());
    }
    if at.expects("a type")
        && let Some(p) = at.before(1)
        && is_word(at.kind(p))
    {
        let c = at.text(p);
        return Some(format!("give every column a type: {c} INT"));
    }
    if at.statement_has(Kw::Navigate)
        && (at.text(at.i).eq_ignore_ascii_case("RETURNING")
            || at
                .before(1)
                .is_some_and(|p| at.text(p).eq_ignore_ascii_case("RETURNING")))
    {
        return Some("a typed path is written NAVIGATE path AS type".into());
    }
    if at.prev_is(Tok::Kw(Kw::Navigate)) && found == Tok::Punct(P::Dollar) {
        return Some("a NAVIGATE path starts at the value, with no $: doc NAVIGATE items".into());
    }
    if let Some(p) = at.before(1)
        && let Tok::Punct(op @ (P::Plus | P::Minus | P::Star | P::Slash | P::PipePipe | P::Percent)) =
            at.kind(p)
        && !is_operand_end(found)
        && at.expects("an expression")
    {
        return Some(format!(
            "complete the expression after {}, or remove the {}",
            op.text(),
            op.text()
        ));
    }
    if at.d.code == Code::Syn0001
        && found == Tok::Ident
        && let (Some(p), Some(pp)) = (at.before(1), at.before(2))
        && at.kind(p) == Tok::Ident
        && matches!(at.kind(pp), Tok::Ident | Tok::Delimited)
    {
        let (a, b) = (at.text(pp), at.text(p));
        return Some(format!(
            "{a} {b} reads as {a} with the alias {b}; add commas between columns"
        ));
    }
    None
}

/// Habits from SQL dialects, with the CrossQL form (decision 25ax).
fn dialect_habits(at: &At) -> Option<String> {
    let found = at.found();
    if let Some(p) = at.before(1) {
        if at.text(p).eq_ignore_ascii_case("TOP") && found == Tok::Exact {
            return Some("TOP is T-SQL: write |> LIMIT n".into());
        }
        if at.kind(p) == Tok::Kw(Kw::Distinct) && found == Tok::Kw(Kw::On) {
            return Some(
                "DISTINCT ON is PostgreSQL; use a window function, or |> AGGREGATE with ANY_VALUE"
                    .into(),
            );
        }
        if found == Tok::Punct(P::Comma)
            && at.kind(p) == Tok::Exact
            && at
                .before(2)
                .is_some_and(|pp| at.kind(pp) == Tok::Kw(Kw::Limit))
        {
            let offset = at.text(p);
            let count = at
                .toks
                .get(at.i + 1)
                .filter(|t| t.kind == Tok::Exact)
                .map_or("count", |t| t.span.text(at.src));
            return Some(format!(
                "write |> LIMIT {count} OFFSET {offset} (LIMIT offset, count is MySQL)"
            ));
        }
        if at.kind(p) == Tok::Kw(Kw::With) && at.text(at.i).eq_ignore_ascii_case("RECURSIVE") {
            return Some(
                "a recursive query is a step: FROM base |> RECURSIVE UNION ALL (|> ...)".into(),
            );
        }
        if at.kind(p) == Tok::Kw(Kw::Delete) && found == Tok::Kw(Kw::From) {
            return Some(
                "|> DELETE names no table: it deletes the rows before it, FROM t |> WHERE ... |> DELETE"
                    .into(),
            );
        }
        if found == Tok::Punct(P::LBracket)
            && matches!(
                at.kind(p),
                Tok::Kw(Kw::From | Kw::Join | Kw::Into | Kw::Table)
            )
        {
            return Some("quote names with double quotes, \"name\"; [name] is T-SQL".into());
        }
    }
    if at.i != at.first || !at.expects("a statement") {
        return None;
    }
    let first = at.text(at.first).to_ascii_uppercase();
    let hint = match first.as_str() {
        "SELECT" => "a query starts with its source: FROM t |> SELECT a",
        "INSERT" => {
            "rows are inserted by a step: VALUES (...) |> INSERT INTO t, or FROM s |> INSERT INTO t"
        }
        "UPDATE" => "rows are changed by a step: FROM t |> WHERE ... |> UPDATE SET c = v",
        "DELETE" => "rows are deleted by a step: FROM t |> WHERE ... |> DELETE",
        "MERGE" => "a merge is a step: FROM s |> MERGE INTO t ON ... WHEN ...",
        "UPSERT" => "an upsert is a step: VALUES (...) |> UPSERT INTO t",
        _ => return None,
    };
    Some(hint.into())
}

fn statements(at: &At) -> Option<String> {
    let found = at.found();
    if let Tok::Kw(k) = found
        && STATEMENT_START.contains(&k)
        && at.expects("end of statement")
    {
        return Some("end each statement with ;".into());
    }
    if found == Tok::Eof
        && let Some(p) = at.before(1)
    {
        let w = at.text(p);
        return Some(format!("the input ends after {w}; complete the statement"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance_counts_transpositions_once() {
        assert_eq!(distance("WEHRE", "WHERE"), 1);
        assert_eq!(distance("SELCT", "SELECT"), 1);
        assert_eq!(distance("FORM", "FROM"), 1);
        assert_eq!(distance("abc", "abc"), 0);
        assert_eq!(distance("", "abc"), 3);
    }

    #[test]
    fn short_words_are_not_corrected() {
        assert_eq!(closest("AT", [Kw::As]), None);
        assert_eq!(closest("FROM", [Kw::From]), None);
        assert_eq!(closest("SELCT", [Kw::Select, Kw::Set]), Some(Kw::Select));
    }
}
