//! The parser: the grammar of the wiki page ORM-Schema-Format, from tokens into a [`Schema`] tree.
//!
//! Comments may appear anywhere white space may. The parser keeps them in a buffer and attaches them to the next
//! item that can carry them (a declaration, a table member, a graph part), or to the end of the enclosing block, so
//! the printer writes each on its own line before what follows it.

use crate::ast::*;
use crate::lex::{Tok, Token};
use crate::{Error, Pos, code};

/// Deepest nesting of braces and parentheses (decision 15).
pub const MAX_DEPTH: usize = 32;

/// Words that are never identifiers (wiki ORM-Schema-Format, "Lexical rules").
pub const RESERVED: &[&str] = &[
    "format",
    "schema",
    "table",
    "query",
    "key",
    "unique",
    "index",
    "fd",
    "mvd",
    "jd",
    "check",
    "path",
    "reason",
    "collate",
    "default",
    "true",
    "false",
    "max",
    "fixed",
    "precision",
    "with",
];

/// Words that start a policy (rule 6's closed list).
pub const POLICY_WORDS: &[&str] = &[
    "partition",
    "retain",
    "downsample",
    "row_security",
    "mask",
    "duality",
    "graph",
    "projection",
    "publication",
];

/// Parses a token list from [`crate::lex::lex`].
pub fn parse(tokens: Vec<Token>) -> Result<Schema, Error> {
    check_depth(&tokens)?;
    let mut p = Parser {
        toks: tokens,
        i: 0,
        pending: Vec::new(),
    };
    p.file()
}

fn check_depth(tokens: &[Token]) -> Result<(), Error> {
    let mut depth = 0usize;
    for t in tokens {
        match t.tok {
            Tok::LBrace | Tok::LParen => {
                depth += 1;
                if depth > MAX_DEPTH {
                    return Err(Error::new(
                        code::DEPTH,
                        t.pos,
                        format!("nesting deeper than {MAX_DEPTH}"),
                    ));
                }
            }
            Tok::RBrace | Tok::RParen => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Word(w) => format!("'{w}'"),
        Tok::Int(n) => format!("the number {n}"),
        Tok::Dec(d) => format!("the number {d}"),
        Tok::Str(_) => "a string".into(),
        Tok::Query(_) => "query text".into(),
        Tok::Doc(_) => "doc text".into(),
        Tok::Comment(_) => "a comment".into(),
        Tok::LBrace => "'{'".into(),
        Tok::RBrace => "'}'".into(),
        Tok::LParen => "'('".into(),
        Tok::RParen => "')'".into(),
        Tok::Comma => "','".into(),
        Tok::Dot => "'.'".into(),
        Tok::Arrow => "'->'".into(),
        Tok::DoubleArrow => "'->>'".into(),
        Tok::Question => "'?'".into(),
        Tok::Equals => "'='".into(),
        Tok::Eof => "the end of the file".into(),
    }
}

struct Parser {
    toks: Vec<Token>,
    i: usize,
    /// Comments read but not yet attached to an item.
    pending: Vec<String>,
}

impl Parser {
    /// Moves comments at the cursor into the buffer.
    fn skip_comments(&mut self) {
        while let Tok::Comment(c) = &self.toks[self.i].tok {
            self.pending.push(c.clone());
            self.i += 1;
        }
    }

    fn peek(&mut self) -> &Tok {
        self.skip_comments();
        &self.toks[self.i].tok
    }

    fn pos(&mut self) -> Pos {
        self.skip_comments();
        self.toks[self.i].pos
    }

    fn bump(&mut self) -> Token {
        self.skip_comments();
        let t = self.toks[self.i].clone();
        if !matches!(t.tok, Tok::Eof) {
            self.i += 1;
        }
        t
    }

    fn unexpected(&mut self, wanted: &str) -> Error {
        let pos = self.pos();
        if let Tok::Doc(_) = self.peek() {
            return Error::new(
                code::MISPLACED_DOC,
                pos,
                format!("doc text where {wanted} was expected documents nothing"),
            );
        }
        let found = describe(self.peek());
        Error::new(
            code::SYNTAX,
            pos,
            format!("expected {wanted}, found {found}"),
        )
    }

    /// At `key` or `unique`: whether it starts a `key (...)` or `unique (...)` member, that is, it is followed by a
    /// parenthesized list whose `)` is not followed by `->` (comments skipped).
    fn starts_list_member(&mut self) -> bool {
        self.skip_comments();
        let mut rest = self.toks[self.i + 1..]
            .iter()
            .filter(|x| !matches!(x.tok, Tok::Comment(_)));
        if !rest.next().is_some_and(|x| x.tok == Tok::LParen) {
            return false;
        }
        for x in rest.by_ref() {
            match x.tok {
                Tok::RParen => break,
                Tok::Word(_) | Tok::Comma => {}
                _ => return true,
            }
        }
        !rest.next().is_some_and(|x| x.tok == Tok::Arrow)
    }

    /// At `allow`: whether it is followed by `scan` (comments skipped), so it starts a path's exemption. No type is
    /// named `scan`, so `allow scan` can't start a column named `allow`.
    fn starts_allow_scan(&mut self) -> bool {
        if !self.is_word("allow") {
            return false;
        }
        self.toks[self.i + 1..]
            .iter()
            .find(|x| !matches!(x.tok, Tok::Comment(_)))
            .is_some_and(|x| matches!(&x.tok, Tok::Word(w) if w == "scan"))
    }

    fn is_word(&mut self, w: &str) -> bool {
        matches!(self.peek(), Tok::Word(x) if x == w)
    }

    fn expect_word(&mut self, w: &str) -> Result<Pos, Error> {
        if self.is_word(w) {
            Ok(self.bump().pos)
        } else {
            Err(self.unexpected(&format!("'{w}'")))
        }
    }

    fn expect(&mut self, t: Tok) -> Result<Pos, Error> {
        if *self.peek() == t {
            Ok(self.bump().pos)
        } else {
            Err(self.unexpected(&describe(&t)))
        }
    }

    fn eat(&mut self, t: &Tok) -> bool {
        if self.peek() == t {
            self.bump();
            true
        } else {
            false
        }
    }

    /// An identifier: a word that is not reserved.
    fn ident(&mut self, what: &str) -> Result<Name, Error> {
        let pos = self.pos();
        match self.peek().clone() {
            Tok::Word(w) if !RESERVED.contains(&w.as_str()) => {
                self.bump();
                Ok(Name {
                    text: w,
                    loc: Loc(pos),
                })
            }
            Tok::Word(w) => Err(Error::new(
                code::SYNTAX,
                pos,
                format!("'{w}' is a reserved word and can't be {what}"),
            )),
            _ => Err(self.unexpected(what)),
        }
    }

    /// An integer of at least `min`.
    fn int(&mut self, what: &str, min: i64) -> Result<(i64, Pos), Error> {
        let pos = self.pos();
        match *self.peek() {
            Tok::Int(n) if n >= min => {
                self.bump();
                Ok((n, pos))
            }
            Tok::Int(n) => Err(Error::new(
                code::SYNTAX,
                pos,
                format!("{what} must be at least {min}, found {n}"),
            )),
            _ => Err(self.unexpected(what)),
        }
    }

    fn string(&mut self, what: &str) -> Result<String, Error> {
        match self.peek().clone() {
            Tok::Str(s) => {
                self.bump();
                Ok(s)
            }
            _ => Err(self.unexpected(what)),
        }
    }

    fn query_text(&mut self) -> Result<QueryText, Error> {
        let pos = self.pos();
        match self.peek().clone() {
            Tok::Query(text) => {
                self.bump();
                Ok(QueryText {
                    text,
                    loc: Loc(pos),
                })
            }
            _ => Err(self.unexpected("query text in backticks")),
        }
    }

    fn literal(&mut self) -> Result<Literal, Error> {
        let lit = match self.peek().clone() {
            Tok::Str(s) => Literal::Str(s),
            Tok::Int(n) => Literal::Int(n),
            Tok::Dec(d) => Literal::Dec(d),
            Tok::Word(w) if w == "true" => Literal::Bool(true),
            Tok::Word(w) if w == "false" => Literal::Bool(false),
            _ => return Err(self.unexpected("a literal (a string, a number, 'true' or 'false')")),
        };
        self.bump();
        Ok(lit)
    }

    /// `ident { , ident }`.
    fn bare_list(&mut self, what: &str) -> Result<Vec<Name>, Error> {
        let mut out = vec![self.ident(what)?];
        while self.eat(&Tok::Comma) {
            out.push(self.ident(what)?);
        }
        Ok(out)
    }

    /// `( ident { , ident } )`.
    fn name_list(&mut self, what: &str) -> Result<Vec<Name>, Error> {
        self.expect(Tok::LParen)?;
        let out = self.bare_list(what)?;
        self.expect(Tok::RParen)?;
        Ok(out)
    }

    /// The comments, then the `///` lines, before an item. Comments after doc lines join the comments (the printer
    /// writes comments first).
    fn lead(&mut self) -> (Lead, Option<Pos>) {
        let mut doc = Vec::new();
        let mut doc_pos = None;
        loop {
            self.skip_comments();
            match &self.toks[self.i].tok {
                Tok::Doc(d) => {
                    doc_pos.get_or_insert(self.toks[self.i].pos);
                    doc.push(d.clone());
                    self.i += 1;
                }
                _ => break,
            }
        }
        (
            Lead {
                comments: std::mem::take(&mut self.pending),
                doc,
            },
            doc_pos,
        )
    }

    /// Comments only, before an item that takes no doc text.
    fn comments_only(&mut self, what: &str) -> Result<Vec<String>, Error> {
        let (lead, doc_pos) = self.lead();
        if let Some(p) = doc_pos {
            return Err(Error::new(
                code::MISPLACED_DOC,
                p,
                format!("{what} takes no doc text"),
            ));
        }
        Ok(lead.comments)
    }

    fn file(&mut self) -> Result<Schema, Error> {
        let header = self.comments_only("'format'")?;
        self.expect_word("format")?;
        let pos = self.pos();
        match *self.peek() {
            Tok::Int(1) => {
                self.bump();
            }
            Tok::Int(n) => {
                return Err(Error::new(
                    code::UNSUPPORTED_FORMAT,
                    pos,
                    format!("format {n} is not supported; this parser reads format 1"),
                ));
            }
            _ => return Err(self.unexpected("the format number")),
        }
        let (schema_lead, _) = self.lead();
        self.expect_word("schema")?;
        let name = self.ident("the schema name")?;
        let mut decls = Vec::new();
        loop {
            let (lead, doc_pos) = self.lead();
            let word = match self.peek().clone() {
                Tok::Eof => {
                    if let Some(p) = doc_pos {
                        return Err(Error::new(
                            code::MISPLACED_DOC,
                            p,
                            "doc text at the end of the file documents nothing",
                        ));
                    }
                    return Ok(Schema {
                        header,
                        format: 1,
                        lead: schema_lead,
                        name,
                        decls,
                        trailing: lead.comments,
                    });
                }
                Tok::Word(w) => w,
                _ => return Err(self.unexpected("'table', 'query' or a policy")),
            };
            let decl = match word.as_str() {
                "table" => Decl::Table(self.table(lead)?),
                "query" => Decl::Query(self.query(lead)?),
                w if POLICY_WORDS.contains(&w) => Decl::Policy(self.policy(lead)?),
                _ => return Err(self.unexpected("'table', 'query' or a policy")),
            };
            decls.push(decl);
        }
    }

    fn table(&mut self, lead: Lead) -> Result<Table, Error> {
        self.expect_word("table")?;
        let name = self.ident("a table name")?;
        self.expect(Tok::LBrace)?;
        let mut members = Vec::new();
        loop {
            let (mlead, doc_pos) = self.lead();
            let pos = self.pos();
            match self.peek().clone() {
                Tok::RBrace => {
                    if let Some(p) = doc_pos {
                        return Err(Error::new(
                            code::MISPLACED_DOC,
                            p,
                            "doc text before '}' documents nothing",
                        ));
                    }
                    self.bump();
                    return Ok(Table {
                        lead,
                        name,
                        members,
                        trailing: mlead.comments,
                    });
                }
                Tok::Word(w)
                    if matches!(
                        w.as_str(),
                        "key" | "unique" | "index" | "fd" | "mvd" | "jd" | "check" | "path"
                    ) =>
                {
                    if let Some(p) = doc_pos {
                        return Err(Error::new(
                            code::MISPLACED_DOC,
                            p,
                            format!("'{w}' takes no doc text"),
                        ));
                    }
                    let comments = mlead.comments;
                    self.bump();
                    let m = match w.as_str() {
                        "key" => Member::Key {
                            comments,
                            columns: self.name_list("a column name")?,
                            loc: Loc(pos),
                        },
                        "unique" => Member::Unique {
                            comments,
                            columns: self.name_list("a column name")?,
                            loc: Loc(pos),
                        },
                        "fd" => {
                            let from = self.bare_list("a column name")?;
                            self.expect(Tok::Arrow)?;
                            let to = self.bare_list("a column name")?;
                            Member::Fd {
                                comments,
                                from,
                                to,
                                loc: Loc(pos),
                            }
                        }
                        "index" => {
                            let name = self.ident("an index name")?;
                            let columns = self.name_list("a column name")?;
                            Member::Index {
                                comments,
                                name,
                                columns,
                            }
                        }
                        "mvd" => {
                            let from = self.bare_list("a column name")?;
                            self.expect(Tok::DoubleArrow)?;
                            let to = self.bare_list("a column name")?;
                            Member::Mvd {
                                comments,
                                from,
                                to,
                                loc: Loc(pos),
                            }
                        }
                        "check" => {
                            let name = self.ident("a check name")?;
                            let expr = self.query_text()?;
                            Member::Check {
                                comments,
                                name,
                                expr,
                            }
                        }
                        "jd" => {
                            let mut parts = vec![self.name_list("a column name")?];
                            self.expect(Tok::Comma)?;
                            parts.push(self.name_list("a column name")?);
                            while self.eat(&Tok::Comma) {
                                parts.push(self.name_list("a column name")?);
                            }
                            Member::Jd {
                                comments,
                                parts,
                                loc: Loc(pos),
                            }
                        }
                        _ => {
                            let name = self.ident("a path name")?;
                            let columns = self.name_list("a column name")?;
                            let allow_scan = if self.starts_allow_scan() {
                                self.bump();
                                self.expect_word("scan")?;
                                let pos = self.pos();
                                let reason = self.string("the exemption's reason")?;
                                if reason.is_empty() {
                                    return Err(Error::new(
                                        code::SYNTAX,
                                        pos,
                                        "an exemption's reason can't be empty",
                                    ));
                                }
                                Some(reason)
                            } else {
                                None
                            };
                            Member::Path {
                                comments,
                                name,
                                columns,
                                allow_scan,
                            }
                        }
                    };
                    members.push(m);
                }
                Tok::LParen => {
                    if let Some(p) = doc_pos {
                        return Err(Error::new(
                            code::MISPLACED_DOC,
                            p,
                            "a foreign key takes no doc text",
                        ));
                    }
                    let columns = self.name_list("a column name")?;
                    self.expect(Tok::Arrow)?;
                    let table = self.ident("a table name")?;
                    let targets = self.name_list("a column name")?;
                    members.push(Member::ForeignKey {
                        comments: mlead.comments,
                        columns,
                        table,
                        targets,
                        loc: Loc(pos),
                    });
                }
                Tok::Word(_) => members.push(Member::Column(self.column(mlead)?)),
                _ => {
                    return Err(self.unexpected(
                        "a column, 'key', 'unique', a foreign key, 'fd', 'path' or '}'",
                    ));
                }
            }
        }
    }

    fn column(&mut self, lead: Lead) -> Result<Column, Error> {
        let name = self.ident("a column name")?;
        let ty_pos = self.pos();
        let ty = self.ty()?;
        let nullable = self.eat(&Tok::Question);
        let mut c = Column {
            lead,
            name,
            ty,
            ty_loc: Loc(ty_pos),
            nullable,
            key: false,
            unique: false,
            references: None,
            collate: None,
            max: None,
            fixed: None,
            precision: None,
            default: None,
            reason: None,
        };
        loop {
            let pos = self.pos();
            let word = match self.peek().clone() {
                Tok::Arrow => "->".to_string(),
                Tok::DoubleArrow => "->>".to_string(),
                // `key (...)` and `unique (...)` start a table member, unless the `)` is followed by `->`: then the word
                // is this column's option and `(...) -> t (...)` is a foreign key member.
                Tok::Word(w) if (w == "key" || w == "unique") && self.starts_list_member() => {
                    return Ok(c);
                }
                Tok::Word(w) => w,
                _ => return Ok(c),
            };
            let dup = |set: bool| -> Result<(), Error> {
                if set {
                    Err(Error::new(
                        code::DUPLICATE_OPTION,
                        pos,
                        format!("'{word}' given twice for this column"),
                    ))
                } else {
                    Ok(())
                }
            };
            match word.as_str() {
                "key" => {
                    dup(c.key)?;
                    self.bump();
                    c.key = true;
                }
                "unique" => {
                    dup(c.unique)?;
                    self.bump();
                    c.unique = true;
                }
                "->" => {
                    dup(c.references.is_some())?;
                    self.bump();
                    let t = self.ident("a table name")?;
                    self.expect(Tok::Dot)?;
                    let col = self.ident("a column name")?;
                    c.references = Some((t, col));
                }
                "collate" => {
                    dup(c.collate.is_some())?;
                    self.bump();
                    c.collate = Some(self.string("a collation name in quotes")?);
                }
                "max" => {
                    dup(c.max.is_some())?;
                    self.bump();
                    c.max = Some(self.int("a maximum length", 0)?.0);
                }
                "fixed" => {
                    dup(c.fixed.is_some())?;
                    self.bump();
                    c.fixed = Some(self.int("a fixed length", 0)?.0);
                }
                "precision" => {
                    dup(c.precision.is_some())?;
                    self.bump();
                    c.precision = Some(self.int("a precision", 0)?.0);
                }
                "default" => {
                    dup(c.default.is_some())?;
                    self.bump();
                    c.default = Some(self.literal()?);
                }
                "reason" => {
                    dup(c.reason.is_some())?;
                    self.bump();
                    c.reason = Some(self.string("a reason in quotes")?);
                }
                _ => return Ok(c),
            }
        }
    }

    /// A type (wiki ORM-Schema-Format, "Types").
    fn ty(&mut self) -> Result<Type, Error> {
        let pos = self.pos();
        let w = match self.peek().clone() {
            Tok::Word(w) => w,
            _ => return Err(self.unexpected("a type")),
        };
        self.bump();
        let width = |prefix: &str, allowed: &[u16]| -> Option<u16> {
            w.strip_prefix(prefix)
                .and_then(|n| n.parse::<u16>().ok())
                .filter(|n| allowed.contains(n))
                .filter(|n| w == format!("{prefix}{n}"))
        };
        const INTS: &[u16] = &[8, 16, 32, 64, 128, 256];
        const FLOATS: &[u16] = &[16, 32, 64, 128, 256];
        let unknown = |msg: String| Error::new(code::UNKNOWN_TYPE, pos, msg);
        let t = match w.as_str() {
            "boolean" => Type::Boolean,
            "text" => Type::Text,
            "binary" => Type::Binary,
            "date" => Type::Date,
            "uuid" => Type::Uuid,
            "hierarchy" => Type::Hierarchy,
            "node" => Type::Node,
            "edge" => Type::Edge,
            "json" => Type::Json,
            "document" => Type::Document,
            "time" | "timestamp" => {
                let tz = if self.is_word("with") {
                    self.bump();
                    self.expect_word("time")?;
                    self.expect_word("zone")?;
                    true
                } else {
                    false
                };
                match (w.as_str(), tz) {
                    ("time", false) => Type::Time,
                    ("time", true) => Type::TimeTz,
                    (_, false) => Type::Timestamp,
                    _ => Type::TimestampTz,
                }
            }
            "interval" => {
                if self.is_word("year") {
                    self.bump();
                    self.expect_word("to")?;
                    self.expect_word("month")?;
                    Type::IntervalYearToMonth
                } else if self.is_word("day") {
                    self.bump();
                    self.expect_word("to")?;
                    self.expect_word("second")?;
                    Type::IntervalDayToSecond
                } else {
                    return Err(self.unexpected("'year to month' or 'day to second'"));
                }
            }
            "decimal" => {
                if *self.peek() != Tok::LParen {
                    return Err(unknown(
                        "decimal is written with its precision and scale: decimal(p, s)".into(),
                    ));
                }
                self.bump();
                let (p, ppos) = self.int("a precision", 0)?;
                self.expect(Tok::Comma)?;
                let (s, _) = self.int("a scale", 0)?;
                self.expect(Tok::RParen)?;
                if !(1..=38).contains(&p) || s > p {
                    return Err(Error::new(
                        code::UNKNOWN_TYPE,
                        ppos,
                        format!(
                            "decimal({p}, {s}): the precision is 1 to 38 and the scale 0 to the precision"
                        ),
                    ));
                }
                Type::Decimal(p as u8, s as u8)
            }
            "array" | "list" | "multiset" | "row" | "record" | "any" | "path" => {
                return Err(unknown(format!(
                    "'{w}' is a value type, not a column type (rule 5)"
                )));
            }
            _ => {
                if let Some(n) = width("uint", INTS) {
                    Type::Uint(n)
                } else if let Some(n) = width("int", INTS) {
                    Type::Int(n)
                } else if let Some(n) = width("float", FLOATS) {
                    Type::Float(n)
                } else {
                    return Err(unknown(format!(
                        "'{w}' is not one of DB 23's canonical type names"
                    )));
                }
            }
        };
        if *self.peek() == Tok::LParen {
            return Err(unknown(format!(
                "'{}' takes no parameters; length and precision are column options",
                t.name()
            )));
        }
        Ok(t)
    }

    fn query(&mut self, lead: Lead) -> Result<Query, Error> {
        self.expect_word("query")?;
        let name = self.ident("a query name")?;
        self.expect(Tok::LParen)?;
        let mut params = Vec::new();
        if *self.peek() != Tok::RParen {
            loop {
                let pname = self.ident("a parameter name")?;
                let ty = self.ty()?;
                let nullable = self.eat(&Tok::Question);
                params.push(Param {
                    name: pname,
                    ty,
                    nullable,
                });
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
        }
        self.expect(Tok::RParen)?;
        let returns = if self.is_word("returns") {
            self.bump();
            Some(self.ident("a table name")?)
        } else {
            None
        };
        self.expect(Tok::Equals)?;
        let text = self.query_text()?;
        Ok(Query {
            lead,
            name,
            params,
            returns,
            text,
        })
    }

    fn duration(&mut self) -> Result<Duration, Error> {
        let (count, _) = self.int("a count", 1)?;
        let unit = match self.peek().clone() {
            Tok::Word(w) => Unit::from_word(&w),
            _ => None,
        };
        match unit {
            Some(unit) => {
                self.bump();
                Ok(Duration { count, unit })
            }
            None => Err(self.unexpected("a unit (years, months, days, hours, minutes or seconds)")),
        }
    }

    fn verb(&mut self) -> Result<Verb, Error> {
        let v = match self.peek().clone() {
            Tok::Word(w) if w == "read" => Verb::Read,
            Tok::Word(w) if w == "insert" => Verb::Insert,
            Tok::Word(w) if w == "update" => Verb::Update,
            Tok::Word(w) if w == "delete" => Verb::Delete,
            _ => return Err(self.unexpected("'read', 'insert', 'update' or 'delete'")),
        };
        self.bump();
        Ok(v)
    }

    fn policy(&mut self, lead: Lead) -> Result<Policy, Error> {
        let Tok::Word(word) = self.bump().tok else {
            unreachable!("policy() is called on a policy word")
        };
        let name = self.ident("a policy name")?;
        let kind = match word.as_str() {
            "partition" => {
                self.expect_word("on")?;
                let table = self.ident("a table name")?;
                self.expect_word("by")?;
                let by = if self.is_word("range") {
                    self.bump();
                    self.expect(Tok::LParen)?;
                    let column = self.ident("a column name")?;
                    self.expect(Tok::RParen)?;
                    self.expect_word("every")?;
                    Partitioning::Range {
                        column,
                        every: self.duration()?,
                    }
                } else if self.is_word("hash") {
                    self.bump();
                    let columns = self.name_list("a column name")?;
                    self.expect_word("into")?;
                    Partitioning::Hash {
                        columns,
                        into: self.int("a partition count", 1)?.0,
                    }
                } else if self.is_word("list") {
                    self.bump();
                    self.expect(Tok::LParen)?;
                    let column = self.ident("a column name")?;
                    self.expect(Tok::RParen)?;
                    Partitioning::List { column }
                } else {
                    return Err(self.unexpected("'range', 'hash' or 'list'"));
                };
                PolicyKind::Partition { table, by }
            }
            "retain" => {
                self.expect_word("on")?;
                let table = self.ident("a table name")?;
                self.expect_word("by")?;
                let by = self.ident("a column name")?;
                self.expect_word("for")?;
                PolicyKind::Retain {
                    table,
                    by,
                    keep: self.duration()?,
                }
            }
            "downsample" => {
                self.expect_word("on")?;
                let table = self.ident("a table name")?;
                self.expect_word("by")?;
                let by = self.ident("a column name")?;
                self.expect_word("every")?;
                let every = self.duration()?;
                self.expect_word("into")?;
                let into = self.ident("a table name")?;
                self.expect(Tok::Equals)?;
                PolicyKind::Downsample {
                    table,
                    by,
                    every,
                    into,
                    text: self.query_text()?,
                }
            }
            "row_security" => {
                self.expect_word("on")?;
                let table = self.ident("a table name")?;
                self.expect_word("for")?;
                let mut verbs = vec![self.verb()?];
                while self.eat(&Tok::Comma) {
                    verbs.push(self.verb()?);
                }
                self.expect_word("using")?;
                PolicyKind::RowSecurity {
                    table,
                    verbs,
                    using: self.query_text()?,
                }
            }
            "mask" => {
                self.expect_word("on")?;
                let table = self.ident("a table name")?;
                self.expect(Tok::Dot)?;
                let column = self.ident("a column name")?;
                self.expect_word("with")?;
                let function = self.ident("a masking function name")?;
                let mut args = Vec::new();
                if self.eat(&Tok::LParen) {
                    args.push(self.literal()?);
                    while self.eat(&Tok::Comma) {
                        args.push(self.literal()?);
                    }
                    self.expect(Tok::RParen)?;
                }
                PolicyKind::Mask {
                    table,
                    column,
                    function,
                    args,
                }
            }
            "duality" => {
                self.expect(Tok::Equals)?;
                PolicyKind::Duality {
                    text: self.query_text()?,
                }
            }
            "projection" => {
                self.expect(Tok::Equals)?;
                PolicyKind::Projection {
                    text: self.query_text()?,
                }
            }
            "publication" => {
                self.expect_word("tables")?;
                PolicyKind::Publication {
                    tables: self.name_list("a table name")?,
                }
            }
            _ => {
                self.expect(Tok::LBrace)?;
                let mut parts = Vec::new();
                loop {
                    let comments = self.comments_only("a graph part")?;
                    if self.eat(&Tok::RBrace) {
                        break PolicyKind::Graph {
                            parts,
                            trailing: comments,
                        };
                    }
                    if self.is_word("node") {
                        self.bump();
                        let table = self.ident("a table name")?;
                        self.expect_word("label")?;
                        let label = self.ident("a label")?;
                        parts.push(GraphPart::Node {
                            comments,
                            table,
                            label,
                        });
                    } else if self.is_word("edge") {
                        self.bump();
                        let table = self.ident("a table name")?;
                        self.expect_word("from")?;
                        let from = self.ident("a table name")?;
                        self.expect_word("to")?;
                        let to = self.ident("a table name")?;
                        self.expect_word("label")?;
                        let label = self.ident("a label")?;
                        parts.push(GraphPart::Edge {
                            comments,
                            table,
                            from,
                            to,
                            label,
                        });
                    } else {
                        return Err(self.unexpected("'node', 'edge' or '}'"));
                    }
                }
            }
        };
        Ok(Policy { lead, name, kind })
    }
}
