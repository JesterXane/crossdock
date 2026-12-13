//! Dynamic values and the golden files' value notation (wiki ARCH-RPC-Format, "Value notation"; decision 24).

use arch_idl::{File, Model, Scalar, Target};
use arch_wire::text;

use crate::ty::{self, FieldTy, MethodTy, RecordRef, Ty};

/// A value of a resolved type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum V {
    Bool(bool),
    /// Every integer type.
    Int(i128),
    /// A `float32`'s bits.
    F32(u32),
    /// A `float64`'s bits.
    F64(u64),
    /// A decimal's unscaled value at its type's scale.
    Dec(i128),
    Text(String),
    Bin(Vec<u8>),
    Uuid([u8; 16]),
    /// Days since 0001-01-01.
    Date(i32),
    /// Ticks since midnight.
    Time(i64),
    /// UTC ticks since 0001-01-01T00:00:00Z.
    Instant(i64),
    /// Ticks.
    Duration(i64),
    /// An enum value's number.
    Enum(u64),
    /// The present fields, in ascending number. An absent optional field is left out.
    Record(Vec<(u32, V)>),
    List(Vec<V>),
    /// Entries in the writer's key order.
    Map(Vec<(V, V)>),
    /// An absent optional value: an item of `list<T?>`, a value of `map<K, V?>`, or an absent result.
    Absent,
}

/// A top-level value: a record, a request or a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Top {
    Record(RecordRef, V),
    Request(MethodTy, V),
    Reply(MethodTy, Reply),
}

/// A reply's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// The result; [`V::Absent`] for an absent optional result.
    Value(V),
    Error(V),
    /// The success head of a server-streaming method with `! E` (decision 36): its items follow.
    Stream,
}

/// A top-level form without a value: the type a `bad-` case is read as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Head {
    Record(RecordRef),
    Request(MethodTy),
    Reply(MethodTy),
}

impl Head {
    pub fn text(&self) -> String {
        match self {
            Head::Record(r) => record_head(r),
            Head::Request(m) => format!("{}.{}.{}()", m.package, m.service, m.name),
            Head::Reply(m) => format!("{}.{}.{} ->", m.package, m.service, m.name),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Printing

/// The canonical text of a top-level value.
pub fn print(model: &Model, top: &Top) -> String {
    let mut o = String::new();
    match top {
        Top::Record(r, v) => {
            o.push_str(&record_head(r));
            o.push(' ');
            record_body(model, &ty::fields(model, r), v, &mut o);
        }
        Top::Request(m, v) => {
            o.push_str(&format!("{}.{}.{}(", m.package, m.service, m.name));
            field_list(model, &m.params, v, &mut o);
            o.push(')');
        }
        Top::Reply(m, r) => {
            o.push_str(&format!("{}.{}.{} -> ", m.package, m.service, m.name));
            match r {
                Reply::Stream => o.push_str("stream"),
                Reply::Value(V::Absent) => o.push_str("absent"),
                Reply::Value(v) => value(model, &m.result, v, &mut o),
                Reply::Error(v) => {
                    o.push_str("! ");
                    value(model, m.error.as_ref().expect("an error type"), v, &mut o);
                }
            }
        }
    }
    o
}

fn record_head(r: &RecordRef) -> String {
    let mut s = format!("{}.{}", r.package, r.name);
    if !r.args.is_empty() {
        let args: Vec<String> = r.args.iter().map(type_text).collect();
        s.push_str(&format!("<{}>", args.join(", ")));
    }
    s
}

/// A type as the IDL writes it, with bare names.
pub fn type_text(t: &Ty) -> String {
    match t {
        Ty::Scalar(s) => scalar_name(*s).to_owned(),
        Ty::Decimal(p, s) => format!("decimal({p}, {s})"),
        Ty::Enum(_, n) => n.clone(),
        Ty::Record(r) => {
            if r.args.is_empty() {
                r.name.clone()
            } else {
                let a: Vec<String> = r.args.iter().map(type_text).collect();
                format!("{}<{}>", r.name, a.join(", "))
            }
        }
        Ty::List(e) => format!("list<{}>", type_text(e)),
        Ty::Map(k, v) => format!("map<{}, {}>", type_text(k), type_text(v)),
        Ty::Optional(t) => format!("{}?", type_text(t)),
    }
}

fn scalar_name(s: Scalar) -> &'static str {
    Scalar::ALL
        .iter()
        .find(|(x, _)| *x == s)
        .map(|(_, n)| *n)
        .expect("every scalar has a name")
}

fn record_body(model: &Model, fields: &[FieldTy], v: &V, o: &mut String) {
    let V::Record(present) = v else {
        panic!("not a record value: {v:?}")
    };
    if present.is_empty() {
        o.push_str("{}");
        return;
    }
    o.push_str("{ ");
    field_list(model, fields, v, o);
    o.push_str(" }");
}

fn field_list(model: &Model, fields: &[FieldTy], v: &V, o: &mut String) {
    let V::Record(present) = v else {
        panic!("not a record value: {v:?}")
    };
    for (i, (n, fv)) in present.iter().enumerate() {
        let f = fields
            .iter()
            .find(|f| f.number == *n)
            .expect("a known field");
        if i > 0 {
            o.push_str(", ");
        }
        o.push_str(&f.name);
        o.push_str(": ");
        let t = match &f.ty {
            Ty::Optional(t) => t,
            t => t,
        };
        value(model, t, fv, o);
    }
}

fn escape(s: &str, o: &mut String) {
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                o.push_str(&format!("\\u{{{:x}}}", c as u32))
            }
            c => o.push(c),
        }
    }
    o.push('"');
}

/// The quiet NaNs with no payload, which print as `nan`.
const F32_NAN: u32 = 0x7fc0_0000;
const F64_NAN: u64 = 0x7ff8_0000_0000_0000;

fn value(model: &Model, t: &Ty, v: &V, o: &mut String) {
    match (t, v) {
        (Ty::Optional(_), V::Absent) => o.push_str("absent"),
        (Ty::Optional(t), v) => value(model, t, v, o),
        (Ty::Scalar(Scalar::Boolean), V::Bool(b)) => o.push_str(if *b { "true" } else { "false" }),
        (Ty::Scalar(_), V::Int(n)) => o.push_str(&n.to_string()),
        (Ty::Scalar(Scalar::Float32), V::F32(bits)) => {
            let f = f32::from_bits(*bits);
            if *bits == F32_NAN {
                o.push_str("nan");
            } else if f.is_nan() {
                o.push_str(&format!("f32 0x{bits:08x}"));
            } else if f.is_infinite() {
                o.push_str(if f < 0.0 { "-inf" } else { "inf" });
            } else {
                o.push_str(&text::f32_text(f));
            }
        }
        (Ty::Scalar(Scalar::Float64), V::F64(bits)) => {
            let f = f64::from_bits(*bits);
            if *bits == F64_NAN {
                o.push_str("nan");
            } else if f.is_nan() {
                o.push_str(&format!("f64 0x{bits:016x}"));
            } else if f.is_infinite() {
                o.push_str(if f < 0.0 { "-inf" } else { "inf" });
            } else {
                o.push_str(&text::f64_text(f));
            }
        }
        (Ty::Decimal(_, s), V::Dec(u)) => o.push_str(&text::decimal_text(*u, *s)),
        (_, V::Text(s)) => escape(s, o),
        (_, V::Bin(b)) => o.push_str(&format!("bytes \"{}\"", text::hex(b))),
        (_, V::Uuid(u)) => o.push_str(&format!("uuid \"{}\"", text::uuid_text(u))),
        (_, V::Date(d)) => o.push_str(&format!(
            "date \"{}\"",
            text::date_text(*d).expect("a date in range")
        )),
        (_, V::Time(t)) => o.push_str(&format!("time \"{}\"", text::time_text(*t))),
        (_, V::Instant(t)) => o.push_str(&format!(
            "instant \"{}\"",
            text::instant_text(*t).expect("an instant")
        )),
        (_, V::Duration(t)) => o.push_str(&format!("duration \"{}\"", text::duration_text(*t))),
        (Ty::Enum(p, n), V::Enum(num)) => {
            let name = ty::enum_values(model, p, n)
                .into_iter()
                .find(|(x, _)| x == num)
                .map(|(_, name)| name)
                .expect("a known enum value");
            o.push_str(&name);
        }
        (Ty::Record(r), v) => {
            o.push_str(&r.name);
            o.push(' ');
            record_body(model, &ty::fields(model, r), v, o);
        }
        (Ty::List(e), V::List(items)) => {
            o.push('[');
            for (i, x) in items.iter().enumerate() {
                if i > 0 {
                    o.push_str(", ");
                }
                value(model, e, x, o);
            }
            o.push(']');
        }
        (Ty::Map(k, val), V::Map(entries)) => {
            o.push('{');
            for (i, (kv, vv)) in entries.iter().enumerate() {
                if i > 0 {
                    o.push_str(", ");
                }
                value(model, k, kv, o);
                o.push_str(": ");
                value(model, val, vv, o);
            }
            o.push('}');
        }
        (t, v) => panic!("value {v:?} does not match type {t:?}"),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Parsing

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Num(String),
    Str(String),
    Punct(char),
    Arrow,
}

fn lex(s: &str) -> Result<Vec<Tok>, String> {
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c == ' ' || c == '\n' {
            i += 1;
        } else if c == '-' && b.get(i + 1) == Some(&'>') {
            out.push(Tok::Arrow);
            i += 2;
        } else if c.is_ascii_digit() || (c == '-' && b.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let start = i;
            i += 1;
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == '.') {
                i += 1;
            }
            out.push(Tok::Num(b[start..i].iter().collect()));
        } else if c.is_ascii_alphabetic() || c == '_' || c == '-' {
            let start = i;
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == '_') {
                i += 1;
            }
            out.push(Tok::Ident(b[start..i].iter().collect()));
        } else if c == '"' {
            i += 1;
            let mut v = String::new();
            loop {
                let Some(&c) = b.get(i) else {
                    return Err("an unterminated string".into());
                };
                i += 1;
                match c {
                    '"' => break,
                    '\\' => {
                        let e = *b.get(i).ok_or("an unterminated escape")?;
                        i += 1;
                        match e {
                            '"' => v.push('"'),
                            '\\' => v.push('\\'),
                            'n' => v.push('\n'),
                            'r' => v.push('\r'),
                            't' => v.push('\t'),
                            'u' => {
                                if b.get(i) != Some(&'{') {
                                    return Err("`\\u` without `{`".into());
                                }
                                let close = (i..b.len())
                                    .find(|&j| b[j] == '}')
                                    .ok_or("`\\u{` without `}`")?;
                                let hex: String = b[i + 1..close].iter().collect();
                                let n = u32::from_str_radix(&hex, 16)
                                    .map_err(|_| "a bad `\\u{}` escape")?;
                                v.push(
                                    char::from_u32(n)
                                        .ok_or("a `\\u{}` escape that is not a character")?,
                                );
                                i = close + 1;
                            }
                            e => return Err(format!("unknown escape `\\{e}`")),
                        }
                    }
                    c => v.push(c),
                }
            }
            out.push(Tok::Str(v));
        } else if "{}[]()<>:,!?.".contains(c) {
            out.push(Tok::Punct(c));
            i += 1;
        } else {
            return Err(format!("unexpected character {c:?}"));
        }
    }
    Ok(out)
}

struct P<'m> {
    model: &'m Model,
    /// The file whose names the head's type arguments use: the golden contract `sample`.
    ctx: &'m File,
    toks: Vec<Tok>,
    pos: usize,
}

type R<T> = Result<T, String>;

impl P<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> R<Tok> {
        let t = self
            .toks
            .get(self.pos)
            .cloned()
            .ok_or("the text ends early")?;
        self.pos += 1;
        Ok(t)
    }

    fn punct(&mut self, c: char) -> R<()> {
        match self.next()? {
            Tok::Punct(x) if x == c => Ok(()),
            t => Err(format!("expected `{c}`, found {t:?}")),
        }
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(&Tok::Punct(c)) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn ident(&mut self) -> R<String> {
        match self.next()? {
            Tok::Ident(s) => Ok(s),
            t => Err(format!("expected a name, found {t:?}")),
        }
    }

    fn string(&mut self) -> R<String> {
        match self.next()? {
            Tok::Str(s) => Ok(s),
            t => Err(format!("expected a string, found {t:?}")),
        }
    }

    fn prefixed(&mut self, word: &str) -> R<String> {
        match self.ident()? {
            w if w == word => self.string(),
            w => Err(format!("expected `{word}`, found `{w}`")),
        }
    }

    fn head(&mut self) -> R<HeadParse> {
        let package = self.ident()?;
        self.punct('.')?;
        let name = self.ident()?;
        if self.eat('.') {
            let method = self.ident()?;
            let m = ty::method(self.model, &package, &name, &method)
                .ok_or_else(|| format!("no method {package}.{name}.{method}"))?;
            return match self.next()? {
                Tok::Punct('(') => Ok(HeadParse::Request(m)),
                Tok::Arrow => Ok(HeadParse::Reply(m)),
                t => Err(format!("expected `(` or `->`, found {t:?}")),
            };
        }
        let file = self
            .model
            .package(&package)
            .ok_or_else(|| format!("no package `{package}`"))?;
        if !matches!(
            file.decl(&name).map(|d| &d.kind),
            Some(arch_idl::DeclKind::Record(_))
        ) {
            return Err(format!("no record {package}.{name}"));
        }
        let mut args = Vec::new();
        if self.eat('<') {
            loop {
                args.push(self.ty()?);
                if self.eat('>') {
                    break;
                }
                self.punct(',')?;
            }
        }
        Ok(HeadParse::Record(RecordRef {
            package,
            name,
            args,
        }))
    }

    /// An IDL type, with names as `ctx` sees them.
    fn ty(&mut self) -> R<Ty> {
        let name = self.ident()?;
        let base = if let Some((s, _)) = Scalar::ALL.iter().find(|(_, n)| *n == name) {
            Ty::Scalar(*s)
        } else if name == "decimal" {
            self.punct('(')?;
            let p = self.small()?;
            self.punct(',')?;
            let s = self.small()?;
            self.punct(')')?;
            Ty::Decimal(p, s)
        } else if name == "list" {
            self.punct('<')?;
            let e = self.ty()?;
            self.punct('>')?;
            Ty::List(Box::new(e))
        } else if name == "map" {
            self.punct('<')?;
            let k = self.ty()?;
            self.punct(',')?;
            let v = self.ty()?;
            self.punct('>')?;
            Ty::Map(Box::new(k), Box::new(v))
        } else {
            let mut args = Vec::new();
            if self.eat('<') {
                loop {
                    args.push(self.ty()?);
                    if self.eat('>') {
                        break;
                    }
                    self.punct(',')?;
                }
            }
            match self.model.resolve(self.ctx, &[], &name) {
                Some(Target::Decl { package, decl }) => match decl.kind {
                    arch_idl::DeclKind::Enum(_) => Ty::Enum(package.name.text.clone(), name),
                    arch_idl::DeclKind::Record(_) => Ty::Record(RecordRef {
                        package: package.name.text.clone(),
                        name,
                        args,
                    }),
                    arch_idl::DeclKind::Service(_) => return Err(format!("`{name}` is a service")),
                },
                _ => return Err(format!("unknown type `{name}`")),
            }
        };
        Ok(if self.eat('?') {
            Ty::Optional(Box::new(base))
        } else {
            base
        })
    }

    fn small(&mut self) -> R<u8> {
        match self.next()? {
            Tok::Num(n) => n
                .parse()
                .map_err(|_| format!("`{n}` is not a small number")),
            t => Err(format!("expected a number, found {t:?}")),
        }
    }

    /// `name: value, ...` up to `close`, as a record value.
    fn fields(&mut self, fields: &[FieldTy], close: char) -> R<V> {
        let mut present: Vec<(u32, V)> = Vec::new();
        if self.eat(close) {
            return Ok(V::Record(present));
        }
        loop {
            let name = self.ident()?;
            let f = fields
                .iter()
                .find(|f| f.name == name)
                .ok_or_else(|| format!("no field `{name}`"))?;
            if present.iter().any(|(n, _)| *n == f.number) {
                return Err(format!("field `{name}` is repeated"));
            }
            self.punct(':')?;
            let t = match &f.ty {
                Ty::Optional(t) => (**t).clone(),
                t => t.clone(),
            };
            present.push((f.number, self.value(&t)?));
            if self.eat(close) {
                break;
            }
            self.punct(',')?;
        }
        present.sort_by_key(|(n, _)| *n);
        Ok(V::Record(present))
    }

    fn int(&mut self, min: i128, max: i128) -> R<V> {
        match self.next()? {
            Tok::Num(n) => match n.parse::<i128>() {
                Ok(v) if (min..=max).contains(&v) => Ok(V::Int(v)),
                _ => Err(format!("`{n}` is not an integer in range")),
            },
            t => Err(format!("expected an integer, found {t:?}")),
        }
    }

    fn value(&mut self, t: &Ty) -> R<V> {
        if let Ty::Optional(inner) = t {
            if self.peek() == Some(&Tok::Ident("absent".into())) {
                self.pos += 1;
                return Ok(V::Absent);
            }
            return self.value(inner);
        }
        Ok(match t {
            Ty::Scalar(s) => match s {
                Scalar::Boolean => match self.ident()?.as_str() {
                    "true" => V::Bool(true),
                    "false" => V::Bool(false),
                    w => return Err(format!("`{w}` is not a boolean")),
                },
                Scalar::Int8 => self.int(i8::MIN.into(), i8::MAX.into())?,
                Scalar::Int16 => self.int(i16::MIN.into(), i16::MAX.into())?,
                Scalar::Int32 => self.int(i32::MIN.into(), i32::MAX.into())?,
                Scalar::Int64 => self.int(i64::MIN.into(), i64::MAX.into())?,
                Scalar::UInt8 => self.int(0, u8::MAX.into())?,
                Scalar::UInt16 => self.int(0, u16::MAX.into())?,
                Scalar::UInt32 => self.int(0, u32::MAX.into())?,
                Scalar::UInt64 => self.int(0, u64::MAX.into())?,
                Scalar::Float32 => match self.next()? {
                    Tok::Num(n) => V::F32(n.parse::<f32>().map_err(|e| e.to_string())?.to_bits()),
                    Tok::Ident(w) if w == "nan" => V::F32(F32_NAN),
                    Tok::Ident(w) if w == "inf" => V::F32(f32::INFINITY.to_bits()),
                    Tok::Ident(w) if w == "-inf" => V::F32(f32::NEG_INFINITY.to_bits()),
                    Tok::Ident(w) if w == "f32" => V::F32(self.bits()? as u32),
                    t => return Err(format!("expected a float32, found {t:?}")),
                },
                Scalar::Float64 => match self.next()? {
                    Tok::Num(n) => V::F64(n.parse::<f64>().map_err(|e| e.to_string())?.to_bits()),
                    Tok::Ident(w) if w == "nan" => V::F64(F64_NAN),
                    Tok::Ident(w) if w == "inf" => V::F64(f64::INFINITY.to_bits()),
                    Tok::Ident(w) if w == "-inf" => V::F64(f64::NEG_INFINITY.to_bits()),
                    Tok::Ident(w) if w == "f64" => V::F64(self.bits()?),
                    t => return Err(format!("expected a float64, found {t:?}")),
                },
                Scalar::Text => V::Text(self.string()?),
                Scalar::Binary => V::Bin(
                    text::parse_hex(&self.prefixed("bytes")?, true).ok_or("bad lowercase hex")?,
                ),
                Scalar::Uuid => {
                    V::Uuid(text::parse_uuid(&self.prefixed("uuid")?).ok_or("a bad uuid")?)
                }
                Scalar::Date => {
                    V::Date(text::parse_date(&self.prefixed("date")?).ok_or("a bad date")?)
                }
                Scalar::Time => {
                    V::Time(text::parse_time(&self.prefixed("time")?).ok_or("a bad time")?)
                }
                Scalar::Instant => V::Instant(
                    text::parse_instant(&self.prefixed("instant")?)
                        .map_err(|e| format!("a bad instant: {e:?}"))?,
                ),
                Scalar::Duration => V::Duration(
                    text::parse_duration(&self.prefixed("duration")?)
                        .map_err(|e| format!("a bad duration: {e:?}"))?,
                ),
            },
            Ty::Decimal(p, s) => match self.next()? {
                Tok::Num(n) => V::Dec(
                    text::parse_decimal(&n, *p, *s).map_err(|e| format!("decimal `{n}`: {e:?}"))?,
                ),
                t => return Err(format!("expected a decimal, found {t:?}")),
            },
            Ty::Enum(p, n) => {
                let name = self.ident()?;
                let num = ty::enum_values(self.model, p, n)
                    .into_iter()
                    .find(|(_, v)| *v == name)
                    .map(|(num, _)| num)
                    .ok_or_else(|| format!("`{name}` is not a value of {n}"))?;
                V::Enum(num)
            }
            Ty::Record(r) => {
                let name = self.ident()?;
                if name != r.name {
                    return Err(format!("expected record `{}`, found `{name}`", r.name));
                }
                self.punct('{')?;
                let fields = ty::fields(self.model, r);
                self.fields(&fields, '}')?
            }
            Ty::List(e) => {
                self.punct('[')?;
                let mut items = Vec::new();
                if !self.eat(']') {
                    loop {
                        items.push(self.value(e)?);
                        if self.eat(']') {
                            break;
                        }
                        self.punct(',')?;
                    }
                }
                V::List(items)
            }
            Ty::Map(k, v) => {
                self.punct('{')?;
                let mut entries = Vec::new();
                if !self.eat('}') {
                    loop {
                        let key = self.value(k)?;
                        self.punct(':')?;
                        entries.push((key, self.value(v)?));
                        if self.eat('}') {
                            break;
                        }
                        self.punct(',')?;
                    }
                }
                V::Map(entries)
            }
            Ty::Optional(_) => unreachable!("handled above"),
        })
    }

    fn bits(&mut self) -> R<u64> {
        match self.next()? {
            Tok::Num(n) if n == "0" => match self.next()? {
                Tok::Ident(h) if h.starts_with('x') => {
                    u64::from_str_radix(&h[1..], 16).map_err(|_| format!("bad hex bits `{h}`"))
                }
                t => Err(format!("expected hex bits, found {t:?}")),
            },
            t => Err(format!("expected `0x` bits, found {t:?}")),
        }
    }

    fn end(&self) -> R<()> {
        if self.pos == self.toks.len() {
            Ok(())
        } else {
            Err(format!(
                "text after the value: {:?}",
                &self.toks[self.pos..]
            ))
        }
    }
}

enum HeadParse {
    Record(RecordRef),
    Request(MethodTy),
    Reply(MethodTy),
}

fn parser<'m>(model: &'m Model, ctx: &'m File, s: &str) -> R<P<'m>> {
    Ok(P {
        model,
        ctx,
        toks: lex(s.trim_end_matches('\n'))?,
        pos: 0,
    })
}

/// Reads a `.value` or `.skip` text. Names in a head's type arguments resolve as in `ctx`.
pub fn parse(model: &Model, ctx: &File, s: &str) -> R<Top> {
    let mut p = parser(model, ctx, s)?;
    let top = match p.head()? {
        HeadParse::Record(r) => {
            p.punct('{')?;
            let fields = ty::fields(model, &r);
            let v = p.fields(&fields, '}')?;
            Top::Record(r, v)
        }
        HeadParse::Request(m) => {
            let v = p.fields(&m.params, ')')?;
            Top::Request(m, v)
        }
        HeadParse::Reply(m) => {
            if m.server_streams && m.error.is_none() {
                return Err(
                    "a server-streaming method without `!` has no reply: its items are records"
                        .into(),
                );
            }
            let r = if p.eat('!') {
                let e = m
                    .error
                    .clone()
                    .ok_or("a `!` reply of a method without an error")?;
                Reply::Error(p.value(&e)?)
            } else if m.server_streams {
                if p.peek() != Some(&Tok::Ident("stream".into())) {
                    return Err("a server-streaming reply is `stream` or `! error`".into());
                }
                p.pos += 1;
                Reply::Stream
            } else if p.peek() == Some(&Tok::Ident("absent".into())) {
                p.pos += 1;
                Reply::Value(V::Absent)
            } else {
                let t = match &m.result {
                    Ty::Optional(t) => (**t).clone(),
                    t => t.clone(),
                };
                Reply::Value(p.value(&t)?)
            };
            Top::Reply(m, r)
        }
    };
    p.end()?;
    Ok(top)
}

/// Reads a `.type` text: a head with no value.
pub fn parse_head(model: &Model, ctx: &File, s: &str) -> R<Head> {
    let mut p = parser(model, ctx, s)?;
    let h = match p.head()? {
        HeadParse::Record(r) => Head::Record(r),
        HeadParse::Request(m) => {
            p.punct(')')?;
            Head::Request(m)
        }
        HeadParse::Reply(m) => Head::Reply(m),
    };
    p.end()?;
    Ok(h)
}
