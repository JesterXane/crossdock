//! The parser: wiki ARCH-Contract-IDL-Format, "Grammar". Recursive descent over the lexer's tokens; it stops at the
//! first `syntax` error. Numbers, annotations and names are only shaped here; [`crate::check`] reads them.

use crate::ast::{
    AnnoArg, AnnoValue, Annotation, Base, Const, ConstValue, Decl, DeclKind, Enum, EnumValue,
    Field, File, Ident, Method, NumLit, Record, Scalar, Service, Type, Use,
};
use crate::lex::{Tok, Token};
use crate::{Error, Pos, code};

/// The keywords: never identifiers.
pub const KEYWORDS: [&str; 30] = [
    "package", "use", "record", "enum", "service", "const", "reserved", "list", "map", "true",
    "false", "decimal", "boolean", "int8", "int16", "int32", "int64", "uint8", "uint16", "uint32",
    "uint64", "float32", "float64", "text", "binary", "uuid", "date", "time", "instant",
    "duration",
];

/// The longest identifier, in bytes.
pub const MAX_IDENT: usize = 64;

struct Parser {
    toks: Vec<Token>,
    i: usize,
}

type R<T> = Result<T, Error>;

fn syntax(pos: Pos, msg: impl Into<String>) -> Error {
    Error::new(code::SYNTAX, pos, msg)
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Ident(s) => format!("`{s}`"),
        Tok::Num(s) => format!("the number `{s}`"),
        Tok::Duration(d, u) => format!("`{d}{u}`"),
        Tok::Str(_) => "a string".into(),
        Tok::Doc(_) => "a doc comment".into(),
        Tok::Punct(p) => format!("`{p}`"),
        Tok::Eof => "the end of the file".into(),
    }
}

/// Lower snake case: `[a-z][a-z0-9]*(_[a-z0-9]+)*`.
pub fn is_snake(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
        && !s.ends_with('_')
        && !s.contains("__")
}

/// Pascal case: `[A-Z][A-Za-z0-9]*`.
pub fn is_pascal(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && b[0].is_ascii_uppercase() && b.iter().all(u8::is_ascii_alphanumeric)
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.toks[self.i]
    }

    fn next(&mut self) -> Token {
        let t = self.toks[self.i].clone();
        if !matches!(t.tok, Tok::Eof) {
            self.i += 1;
        }
        t
    }

    fn unexpected(&self, wanted: &str) -> Error {
        let t = self.peek();
        if matches!(t.tok, Tok::Doc(_)) {
            return syntax(
                t.pos,
                format!("a doc comment cannot go here; expected {wanted}"),
            );
        }
        syntax(
            t.pos,
            format!("expected {wanted}, found {}", describe(&t.tok)),
        )
    }

    fn is_punct(&self, p: &str) -> bool {
        matches!(self.peek().tok, Tok::Punct(q) if q == p)
    }

    fn is_kw(&self, kw: &str) -> bool {
        matches!(&self.peek().tok, Tok::Ident(s) if s == kw)
    }

    fn punct(&mut self, p: &str) -> R<Pos> {
        if self.is_punct(p) {
            Ok(self.next().pos)
        } else {
            Err(self.unexpected(&format!("`{p}`")))
        }
    }

    fn kw(&mut self, kw: &str) -> R<Pos> {
        if self.is_kw(kw) {
            Ok(self.next().pos)
        } else {
            Err(self.unexpected(&format!("`{kw}`")))
        }
    }

    fn ident_raw(&mut self, wanted: &str) -> R<Ident> {
        match &self.peek().tok {
            Tok::Ident(s) => {
                let s = s.clone();
                let pos = self.next().pos;
                if s.len() > MAX_IDENT {
                    return Err(syntax(
                        pos,
                        format!(
                            "a name is at most {MAX_IDENT} bytes; this one is {}",
                            s.len()
                        ),
                    ));
                }
                Ok(Ident { text: s, pos })
            }
            _ => Err(self.unexpected(wanted)),
        }
    }

    /// A lower snake case name that is not a keyword.
    fn snake(&mut self, what: &str) -> R<Ident> {
        let id = self.ident_raw(what)?;
        if KEYWORDS.contains(&id.text.as_str()) {
            return Err(syntax(
                id.pos,
                format!("`{}` is a keyword and cannot be {what}", id.text),
            ));
        }
        if !is_snake(&id.text) {
            return Err(syntax(
                id.pos,
                format!("{what} is lower snake case (`a_name`); found `{}`", id.text),
            ));
        }
        Ok(id)
    }

    /// A Pascal case name.
    fn pascal(&mut self, what: &str) -> R<Ident> {
        let id = self.ident_raw(what)?;
        if !is_pascal(&id.text) {
            return Err(syntax(
                id.pos,
                format!("{what} is Pascal case (`AName`); found `{}`", id.text),
            ));
        }
        Ok(id)
    }

    fn num(&mut self, what: &str) -> R<NumLit> {
        match &self.peek().tok {
            Tok::Num(s) => {
                let text = s.clone();
                let pos = self.next().pos;
                Ok(NumLit { text, pos })
            }
            _ => Err(self.unexpected(what)),
        }
    }

    /// Consecutive doc-comment lines, and the position of the first.
    fn docs(&mut self) -> (Vec<String>, Option<Pos>) {
        let mut out = Vec::new();
        let mut first = None;
        while let Tok::Doc(s) = &self.peek().tok {
            out.push(s.clone());
            let pos = self.next().pos;
            first.get_or_insert(pos);
        }
        (out, first)
    }

    /// Fails at the doc comment if one was read but `ok` (what may follow it) is false.
    fn doc_must_attach(&self, first: Option<Pos>, ok: bool, to: &str) -> R<()> {
        match first {
            Some(pos) if !ok => Err(syntax(
                pos,
                format!("a doc comment must be followed by {to}"),
            )),
            _ => Ok(()),
        }
    }

    fn annotations(&mut self) -> R<Vec<Annotation>> {
        let mut out = Vec::new();
        while self.is_punct("@") {
            let pos = self.next().pos;
            let name = self.ident_raw("an annotation name")?;
            let mut args = Vec::new();
            if self.is_punct("(") {
                self.next();
                loop {
                    let arg = self.snake("an annotation argument")?;
                    self.punct(":")?;
                    let value = match self.peek().tok.clone() {
                        Tok::Num(text) => AnnoValue::Num(NumLit {
                            text,
                            pos: self.next().pos,
                        }),
                        Tok::Duration(text, unit) => AnnoValue::Duration(
                            NumLit {
                                text,
                                pos: self.next().pos,
                            },
                            unit,
                        ),
                        Tok::Str(s) => {
                            self.next();
                            AnnoValue::Str(s)
                        }
                        Tok::Ident(s) if s == "true" || s == "false" => {
                            self.next();
                            AnnoValue::Bool(s == "true")
                        }
                        _ => {
                            return Err(self
                                .unexpected("a number, a duration, a string, `true` or `false`"));
                        }
                    };
                    args.push(AnnoArg { name: arg, value });
                    if self.is_punct(",") {
                        self.next();
                    } else {
                        break;
                    }
                }
                self.punct(")")?;
            }
            out.push(Annotation { name, args, pos });
        }
        Ok(out)
    }

    fn file(&mut self) -> R<File> {
        let (doc, first) = self.docs();
        self.doc_must_attach(
            first,
            self.is_punct("@") || self.is_kw("package"),
            "`package`",
        )?;
        let annotations = self.annotations()?;
        let package_pos = self.kw("package")?;
        let name = self.snake("a package name")?;
        let major = self.num("the package version (`1.0.0`)")?;
        self.punct(".")?;
        let minor = self.num("the minor version")?;
        self.punct(".")?;
        let patch = self.num("the patch version")?;
        self.punct(";")?;
        let mut uses = Vec::new();
        while self.is_kw("use") {
            self.next();
            let package = self.snake("a package name")?;
            self.punct(".")?;
            self.punct("{")?;
            let mut names = vec![self.pascal("a type name")?];
            while self.is_punct(",") {
                self.next();
                names.push(self.pascal("a type name")?);
            }
            self.punct("}")?;
            self.punct(";")?;
            uses.push(Use { package, names });
        }
        let mut decls = Vec::new();
        let mut consts = Vec::new();
        loop {
            let (doc, first) = self.docs();
            let starts = self.is_punct("@")
                || self.is_kw("record")
                || self.is_kw("enum")
                || self.is_kw("service")
                || self.is_kw("const");
            self.doc_must_attach(first, starts, "a declaration")?;
            if matches!(self.peek().tok, Tok::Eof) {
                break;
            }
            if self.is_kw("const") {
                consts.push(self.constant(doc)?);
                continue;
            }
            if self.is_kw("use") {
                return Err(syntax(
                    self.peek().pos,
                    "`use` lines come right after the package line",
                ));
            }
            let annotations = self.annotations()?;
            decls.push(self.decl(doc, annotations)?);
        }
        Ok(File {
            doc,
            annotations,
            package_pos,
            name,
            version: [major, minor, patch],
            uses,
            decls,
            consts,
        })
    }

    /// `const name: type = value;`, at the `const` keyword.
    fn constant(&mut self, doc: Vec<String>) -> R<Const> {
        self.kw("const")?;
        let name = self.snake("a constant name")?;
        self.punct(":")?;
        let ty = self.ty()?;
        self.punct("=")?;
        let value_pos = self.peek().pos;
        let value = match self.peek().tok.clone() {
            Tok::Punct("-") => {
                self.next();
                ConstValue::Int {
                    negative: true,
                    digits: self.num("a number after `-`")?,
                }
            }
            Tok::Num(text) => ConstValue::Int {
                negative: false,
                digits: NumLit {
                    text,
                    pos: self.next().pos,
                },
            },
            Tok::Str(s) => {
                self.next();
                ConstValue::Str(s)
            }
            Tok::Ident(s) if s == "true" || s == "false" => {
                self.next();
                ConstValue::Bool(s == "true")
            }
            _ => return Err(self.unexpected("a number, a string, `true` or `false`")),
        };
        self.punct(";")?;
        Ok(Const {
            doc,
            name,
            ty,
            value,
            value_pos,
        })
    }

    fn decl(&mut self, doc: Vec<String>, annotations: Vec<Annotation>) -> R<Decl> {
        if self.is_kw("record") {
            self.next();
            let name = self.pascal("a record name")?;
            let mut params = Vec::new();
            if self.is_punct("<") {
                self.next();
                params.push(self.pascal("a type parameter")?);
                while self.is_punct(",") {
                    self.next();
                    params.push(self.pascal("a type parameter")?);
                }
                self.punct(">")?;
            }
            self.punct("{")?;
            let mut fields = Vec::new();
            let mut reserved = Vec::new();
            loop {
                let (doc, first) = self.docs();
                self.doc_must_attach(first, matches!(self.peek().tok, Tok::Num(_)), "a field")?;
                if self.is_punct("}") {
                    self.next();
                    break;
                }
                if self.is_kw("reserved") {
                    self.reserved(&mut reserved)?;
                    continue;
                }
                fields.push(self.field(doc, "a field number, `reserved` or `}`", ";")?);
            }
            Ok(Decl {
                doc,
                annotations,
                name,
                kind: DeclKind::Record(Record {
                    params,
                    fields,
                    reserved,
                }),
            })
        } else if self.is_kw("enum") {
            self.next();
            let name = self.pascal("an enum name")?;
            self.punct("{")?;
            let mut values = Vec::new();
            let mut reserved = Vec::new();
            loop {
                let (doc, first) = self.docs();
                self.doc_must_attach(first, matches!(self.peek().tok, Tok::Num(_)), "a value")?;
                if self.is_punct("}") {
                    self.next();
                    break;
                }
                if self.is_kw("reserved") {
                    self.reserved(&mut reserved)?;
                    continue;
                }
                let number = self.num("a value number, `reserved` or `}`")?;
                self.punct(":")?;
                let vname = self.snake("an enum value name")?;
                self.punct(";")?;
                values.push(EnumValue {
                    doc,
                    number,
                    name: vname,
                });
            }
            Ok(Decl {
                doc,
                annotations,
                name,
                kind: DeclKind::Enum(Enum { values, reserved }),
            })
        } else if self.is_kw("service") {
            self.next();
            let name = self.pascal("a service name")?;
            self.punct("{")?;
            let mut methods = Vec::new();
            let mut consts = Vec::new();
            loop {
                let (mdoc, first) = self.docs();
                let starts = self.is_punct("@") || matches!(self.peek().tok, Tok::Ident(_));
                self.doc_must_attach(first, starts, "a method")?;
                if self.is_punct("}") {
                    self.next();
                    break;
                }
                if self.is_kw("const") {
                    consts.push(self.constant(mdoc)?);
                    continue;
                }
                let mannos = self.annotations()?;
                let mname = self.snake("a method name or `}`")?;
                self.punct("(")?;
                let mut params = Vec::new();
                if !self.is_punct(")") {
                    loop {
                        let (pdoc, pfirst) = self.docs();
                        self.doc_must_attach(
                            pfirst,
                            matches!(self.peek().tok, Tok::Num(_)),
                            "a parameter",
                        )?;
                        params.push(self.field_or_stream(pdoc)?);
                        if self.is_punct(",") {
                            self.next();
                        } else {
                            break;
                        }
                    }
                }
                self.punct(")")?;
                self.punct("->")?;
                let result_stream = self.stream_word();
                let result = self.ty()?;
                let error = if self.is_punct("!") {
                    self.next();
                    Some(self.ty()?)
                } else {
                    None
                };
                self.punct(";")?;
                methods.push(Method {
                    doc: mdoc,
                    annotations: mannos,
                    name: mname,
                    params,
                    result,
                    result_stream,
                    error,
                });
            }
            Ok(Decl {
                doc,
                annotations,
                name,
                kind: DeclKind::Service(Service { methods, consts }),
            })
        } else {
            Err(self.unexpected("`record`, `enum`, `service` or `const`"))
        }
    }

    fn reserved(&mut self, out: &mut Vec<NumLit>) -> R<()> {
        self.next();
        out.push(self.num("a reserved number")?);
        while self.is_punct(",") {
            self.next();
            out.push(self.num("a reserved number")?);
        }
        self.punct(";")?;
        Ok(())
    }

    /// `n: name: type` and, if `end` is not empty, the punctuation after it.
    fn field(&mut self, doc: Vec<String>, wanted: &str, end: &str) -> R<Field> {
        let number = self.num(wanted)?;
        self.punct(":")?;
        let name = self.snake("a field name")?;
        self.punct(":")?;
        let ty = self.ty()?;
        if !end.is_empty() {
            self.punct(end)?;
        }
        Ok(Field {
            doc,
            number,
            name,
            ty,
            stream: false,
        })
    }

    /// A method parameter: `n: name: type`, or in format 2 `n: name: stream T`.
    fn field_or_stream(&mut self, doc: Vec<String>) -> R<Field> {
        let number = self.num("a parameter number")?;
        self.punct(":")?;
        let name = self.snake("a field name")?;
        self.punct(":")?;
        let stream = self.stream_word();
        let ty = self.ty()?;
        Ok(Field {
            doc,
            number,
            name,
            ty,
            stream,
        })
    }

    /// Format 2's contextual word: `stream` directly before a type (an identifier token) in a method's parameter
    /// or result. Consumes it and returns true; anywhere else `stream` stays an identifier.
    fn stream_word(&mut self) -> bool {
        let is_stream = matches!(&self.peek().tok, Tok::Ident(w) if w == "stream")
            && matches!(
                self.toks.get(self.i + 1).map(|t| &t.tok),
                Some(Tok::Ident(_))
            );
        if is_stream {
            self.next();
        }
        is_stream
    }

    fn ty(&mut self) -> R<Type> {
        let pos = self.peek().pos;
        let Tok::Ident(word) = self.peek().tok.clone() else {
            return Err(self.unexpected("a type"));
        };
        let base = if word == "decimal" {
            self.next();
            self.punct("(")?;
            let p = self.num("the precision")?;
            self.punct(",")?;
            let s = self.num("the scale")?;
            self.punct(")")?;
            Base::Decimal(p, s)
        } else if let Some(s) = Scalar::from_name(&word) {
            self.next();
            Base::Scalar(s)
        } else if word == "list" {
            self.next();
            self.punct("<")?;
            let t = self.ty()?;
            self.punct(">")?;
            Base::List(Box::new(t))
        } else if word == "map" {
            self.next();
            self.punct("<")?;
            let k = self.ty()?;
            self.punct(",")?;
            let v = self.ty()?;
            self.punct(">")?;
            Base::Map(Box::new(k), Box::new(v))
        } else if is_pascal(&word) {
            let name = self.pascal("a type")?;
            let mut args = Vec::new();
            if self.is_punct("<") {
                self.next();
                args.push(self.ty()?);
                while self.is_punct(",") {
                    self.next();
                    args.push(self.ty()?);
                }
                self.punct(">")?;
            }
            Base::Named(name, args)
        } else {
            return Err(syntax(
                pos,
                format!(
                    "expected a type, found `{word}` (types are scalars, `list`, `map` or Pascal case names)"
                ),
            ));
        };
        let optional = if self.is_punct("?") {
            self.next();
            if self.is_punct("?") {
                return Err(syntax(self.peek().pos, "a type is optional at most once"));
            }
            true
        } else {
            false
        };
        Ok(Type {
            base,
            optional,
            pos,
        })
    }
}

pub(crate) fn parse(tokens: Vec<Token>) -> Result<File, Error> {
    let mut p = Parser { toks: tokens, i: 0 };
    p.file()
}
