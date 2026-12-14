//! `crossdb-abigen`'s library: the parser of the ABI declaration file (`crossdb-ffi/abi/crossdb.abi`) and the three
//! generators (DB 27, JAM-754). The syntax is specified on the wiki page CrossDB-C-ABI, section "ABI declaration
//! file".
//!
//! - [`parse`] reads the file into an [`Abi`], computes every struct's field offsets with natural alignment, and
//!   reports every problem with its line.
//! - [`c_header`] writes `crossdb.h`, [`rust_abi`] writes `crossdb-ffi/src/abi.rs` and [`csharp`] writes
//!   `src/Crossdock.CrossDb.Native/CrossDbNative.g.cs`.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fmt::Write as _;

/// A `<major>.<minor>` version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    /// The major version.
    pub major: u16,
    /// The minor version.
    pub minor: u16,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// A fixed-width integer type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Int {
    /// `u8`.
    U8,
    /// `u16`.
    U16,
    /// `u32`.
    U32,
    /// `u64`.
    U64,
    /// `i32`.
    I32,
    /// `i64`.
    I64,
}

impl Int {
    fn parse(s: &str) -> Option<Int> {
        Some(match s {
            "u8" => Int::U8,
            "u16" => Int::U16,
            "u32" => Int::U32,
            "u64" => Int::U64,
            "i32" => Int::I32,
            "i64" => Int::I64,
            _ => return None,
        })
    }

    /// The width in bytes, which is also the alignment.
    pub fn size(self) -> u64 {
        match self {
            Int::U8 => 1,
            Int::U16 => 2,
            Int::U32 | Int::I32 => 4,
            Int::U64 | Int::I64 => 8,
        }
    }

    fn range(self) -> (i128, i128) {
        match self {
            Int::U8 => (0, u8::MAX.into()),
            Int::U16 => (0, u16::MAX.into()),
            Int::U32 => (0, u32::MAX.into()),
            Int::U64 => (0, u64::MAX.into()),
            Int::I32 => (i32::MIN.into(), i32::MAX.into()),
            Int::I64 => (i64::MIN.into(), i64::MAX.into()),
        }
    }

    fn rust(self) -> &'static str {
        match self {
            Int::U8 => "u8",
            Int::U16 => "u16",
            Int::U32 => "u32",
            Int::U64 => "u64",
            Int::I32 => "i32",
            Int::I64 => "i64",
        }
    }

    fn c(self) -> &'static str {
        match self {
            Int::U8 => "uint8_t",
            Int::U16 => "uint16_t",
            Int::U32 => "uint32_t",
            Int::U64 => "uint64_t",
            Int::I32 => "int32_t",
            Int::I64 => "int64_t",
        }
    }

    fn cs(self) -> &'static str {
        match self {
            Int::U8 => "byte",
            Int::U16 => "ushort",
            Int::U32 => "uint",
            Int::U64 => "ulong",
            Int::I32 => "int",
            Int::I64 => "long",
        }
    }
}

/// A type in a field, parameter or return position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Type {
    /// A fixed-width integer.
    Int(Int),
    /// `crossdb_status`, an `i32`.
    Status,
    /// `<int>[<n>]`, an inline array (fields only).
    Array(Int, u64),
    /// `*const <T>` (`mutable` false) or `*mut <T>`.
    Ptr {
        /// Whether the pointee may be written through the pointer.
        mutable: bool,
        /// The pointee.
        to: Box<Type>,
    },
    /// A struct (by value: fields only) or a handle (behind a pointer only).
    Named(String),
    /// `str`: a `*const u8` and a `u64` length, two fields (fields only).
    Str,
    /// `utf8`: a `*const u8` and a `u64` length, two parameters (parameters only).
    Utf8,
    /// `bytes`: like `utf8`, but any bytes (parameters only).
    Bytes,
}

fn parse_type(s: &str) -> Result<Type, String> {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix("*const ") {
        return Ok(Type::Ptr {
            mutable: false,
            to: Box::new(parse_type(rest)?),
        });
    }
    if let Some(rest) = s.strip_prefix("*mut ") {
        return Ok(Type::Ptr {
            mutable: true,
            to: Box::new(parse_type(rest)?),
        });
    }
    if let Some((elem, n)) = s.split_once('[') {
        let n = n
            .strip_suffix(']')
            .and_then(|n| n.parse::<u64>().ok())
            .filter(|&n| n > 0)
            .ok_or_else(|| format!("`{s}`: an array is `<integer type>[<n>]` with n > 0"))?;
        let elem = Int::parse(elem)
            .ok_or_else(|| format!("`{s}`: an array's element must be an integer type"))?;
        return Ok(Type::Array(elem, n));
    }
    if let Some(i) = Int::parse(s) {
        return Ok(Type::Int(i));
    }
    match s {
        "crossdb_status" => Ok(Type::Status),
        "str" => Ok(Type::Str),
        "utf8" => Ok(Type::Utf8),
        "bytes" => Ok(Type::Bytes),
        _ if is_ident(s) => Ok(Type::Named(s.to_string())),
        _ => Err(format!("`{s}` is not a type")),
    }
}

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `const <NAME>: <type> = <integer>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Const {
    /// The name.
    pub name: String,
    /// The integer type.
    pub ty: Int,
    /// The value.
    pub value: i128,
}

/// A struct field, with the offset the parser computed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// The name (for a `str` field, the pointer's name; the length is `<name>_len`).
    pub name: String,
    /// The type.
    pub ty: Type,
    /// The version that added it.
    pub since: Version,
    /// The byte offset.
    pub offset: u64,
}

/// `struct <name> size <bytes> since <version>` and its fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Struct {
    /// The name.
    pub name: String,
    /// The declared (and computed) size in bytes.
    pub size: u64,
    /// The alignment in bytes.
    pub align: u64,
    /// The version that added it.
    pub since: Version,
    /// The fields, in order.
    pub fields: Vec<Field>,
}

/// The direction of an export's parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// `in`.
    In,
    /// `inout`.
    InOut,
    /// `out`.
    Out,
}

/// An export's parameter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Param {
    /// The direction.
    pub dir: Dir,
    /// The name (for `utf8` and `bytes`, the pointer's name; the length is `<name>_len`).
    pub name: String,
    /// The type.
    pub ty: Type,
}

/// `export <name> since <version>`, its parameters and its return type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Export {
    /// The exported symbol.
    pub name: String,
    /// The version that added it.
    pub since: Version,
    /// The parameters, in order.
    pub params: Vec<Param>,
    /// The return type: an integer or `crossdb_status`.
    pub returns: Type,
}

/// A parsed declaration file.
#[derive(Clone, Debug)]
pub struct Abi {
    /// The version on the `abi` line.
    pub version: Version,
    /// The constants, in file order.
    pub consts: Vec<Const>,
    /// The handle names, in file order.
    pub handles: Vec<String>,
    /// The structs, in file order.
    pub structs: Vec<Struct>,
    /// The exports, in file order.
    pub exports: Vec<Export>,
}

/// A problem in the declaration file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// The 1-based line.
    pub line: usize,
    /// What is wrong.
    pub message: String,
}

fn parse_version(s: &str) -> Option<Version> {
    let (major, minor) = s.split_once('.')?;
    Some(Version {
        major: major.parse().ok()?,
        minor: minor.parse().ok()?,
    })
}

fn parse_int(s: &str) -> Option<i128> {
    let (neg, digits) = match s.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, s),
    };
    if digits.is_empty()
        || !digits.bytes().all(|b| b.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return None;
    }
    let v: i128 = digits.parse().ok()?;
    Some(if neg { -v } else { v })
}

/// Splits `<head> since <version>` into the head and the version (or `None` when there is no `since`).
fn split_since(s: &str) -> Result<(&str, Option<Version>), String> {
    match s.rsplit_once(" since ") {
        Some((head, v)) => parse_version(v.trim())
            .map(|v| (head.trim(), Some(v)))
            .ok_or_else(|| format!("`{}` is not a version", v.trim())),
        None => Ok((s.trim(), None)),
    }
}

enum Item {
    Struct(usize),
    Export(usize),
}

/// Parses a declaration file. On failure, returns every problem found, each with its line.
pub fn parse(text: &str) -> Result<Abi, Vec<Problem>> {
    let mut problems = Vec::new();
    let mut lines = text
        .split('\n')
        .enumerate()
        .map(|(i, l)| (i + 1, l.strip_suffix('\r').unwrap_or(l)));
    let version = match lines.next() {
        Some((_, l)) => match l.strip_prefix("abi ").and_then(parse_version) {
            Some(v) => v,
            None => {
                return Err(vec![Problem {
                    line: 1,
                    message: "the first line must be `abi <major>.<minor>`".into(),
                }]);
            }
        },
        None => {
            return Err(vec![Problem {
                line: 1,
                message: "the file is empty".into(),
            }]);
        }
    };
    let mut abi = Abi {
        version,
        consts: Vec::new(),
        handles: Vec::new(),
        structs: Vec::new(),
        exports: Vec::new(),
    };
    let mut names = BTreeSet::new();
    let mut current: Option<Item> = None;
    let since_check = |line: usize, v: Version, problems: &mut Vec<Problem>| {
        if v > version {
            problems.push(Problem {
                line,
                message: format!("since {v} is later than the file's abi {version}"),
            });
        }
    };
    for (line, raw) in lines {
        let mut err = |message: String| problems.push(Problem { line, message });
        if raw.trim().is_empty() {
            current = None;
            continue;
        }
        if raw.starts_with('#') {
            continue;
        }
        if let Some(member) = raw.strip_prefix("  ") {
            if member.starts_with(' ') || member.starts_with('\t') {
                err("members are indented by exactly two spaces".into());
                continue;
            }
            match current {
                Some(Item::Struct(i)) => {
                    let Some((name, rest)) = member.split_once(':') else {
                        err("a field is `<name>: <type>`".into());
                        continue;
                    };
                    let (ty, since) = match split_since(rest) {
                        Ok(x) => x,
                        Err(m) => {
                            err(m);
                            continue;
                        }
                    };
                    let name = name.trim();
                    if !is_ident(name) {
                        err(format!("`{name}` is not a name"));
                        continue;
                    }
                    let ty = match parse_type(ty) {
                        Ok(Type::Utf8 | Type::Bytes | Type::Status) => {
                            err(format!("`{}` is not allowed in a struct field", ty.trim()));
                            continue;
                        }
                        Ok(t) => t,
                        Err(m) => {
                            err(m);
                            continue;
                        }
                    };
                    let st = &mut abi.structs[i];
                    let since = since.unwrap_or(st.since);
                    if since < st.since {
                        err(format!(
                            "field since {since} is earlier than its struct's since {}",
                            st.since
                        ));
                    }
                    since_check(line, since, &mut problems);
                    let mut field_names: Vec<String> = vec![name.to_string()];
                    if ty == Type::Str {
                        field_names.push(format!("{name}_len"));
                    }
                    for f in &field_names {
                        if st.fields.iter().any(|g| {
                            &g.name == f || (g.ty == Type::Str && &format!("{}_len", g.name) == f)
                        }) {
                            problems.push(Problem {
                                line,
                                message: format!("field `{f}` is declared twice in `{}`", st.name),
                            });
                        }
                    }
                    st.fields.push(Field {
                        name: name.to_string(),
                        ty,
                        since,
                        offset: line as u64, // replaced by the layout pass; holds the line until then
                    });
                }
                Some(Item::Export(i)) => {
                    let ex = &mut abi.exports[i];
                    if let Some(ret) = member.strip_prefix("returns ") {
                        match parse_type(ret) {
                            Ok(t @ (Type::Int(_) | Type::Status)) => ex.returns = t,
                            Ok(_) => {
                                err("an export returns an integer type or crossdb_status".into())
                            }
                            Err(m) => err(m),
                        }
                        continue;
                    }
                    let (dir, rest) = if let Some(r) = member.strip_prefix("inout ") {
                        (Dir::InOut, r)
                    } else if let Some(r) = member.strip_prefix("in ") {
                        (Dir::In, r)
                    } else if let Some(r) = member.strip_prefix("out ") {
                        (Dir::Out, r)
                    } else {
                        err("a parameter line starts with `in`, `inout` or `out`; the last line is `returns <type>`".into());
                        continue;
                    };
                    let Some((name, ty)) = rest.split_once(':') else {
                        err("a parameter is `<direction> <name>: <type>`".into());
                        continue;
                    };
                    let name = name.trim();
                    if !is_ident(name) {
                        err(format!("`{name}` is not a name"));
                        continue;
                    }
                    let ty = match parse_type(ty) {
                        Ok(Type::Str | Type::Array(..) | Type::Status) => {
                            err(format!("`{}` is not allowed as a parameter", ty.trim()));
                            continue;
                        }
                        Ok(Type::Named(n)) => {
                            err(format!("`{n}` is passed behind a pointer, not by value"));
                            continue;
                        }
                        Ok(t) => t,
                        Err(m) => {
                            err(m);
                            continue;
                        }
                    };
                    if matches!(ty, Type::Utf8 | Type::Bytes) && dir != Dir::In {
                        err("`utf8` and `bytes` parameters are `in`".into());
                    }
                    if dir != Dir::In && !matches!(ty, Type::Ptr { mutable: true, .. }) {
                        err(format!(
                            "an `{}` parameter is a `*mut` pointer",
                            if dir == Dir::Out { "out" } else { "inout" }
                        ));
                    }
                    if ex.params.iter().any(|p| p.name == name) {
                        err(format!(
                            "parameter `{name}` is declared twice in `{}`",
                            ex.name
                        ));
                    }
                    ex.params.push(Param {
                        dir,
                        name: name.to_string(),
                        ty,
                    });
                }
                None => err("a member line outside a struct or export".into()),
            }
            continue;
        }
        if raw.starts_with(' ') || raw.starts_with('\t') {
            err("members are indented by exactly two spaces".into());
            continue;
        }
        current = None;
        let (keyword, rest) = raw.split_once(' ').unwrap_or((raw, ""));
        let mut declare = |name: &str, err: &mut dyn FnMut(String)| {
            if !is_ident(name) {
                err(format!("`{name}` is not a name"));
                false
            } else if !names.insert(name.to_string()) {
                err(format!("`{name}` is declared twice"));
                false
            } else {
                true
            }
        };
        match keyword {
            "const" => {
                let Some((name, rest)) = rest.split_once(':') else {
                    err("a constant is `const <NAME>: <type> = <integer>`".into());
                    continue;
                };
                let Some((ty, value)) = rest.split_once('=') else {
                    err("a constant is `const <NAME>: <type> = <integer>`".into());
                    continue;
                };
                let name = name.trim();
                let Some(ty) = Int::parse(ty.trim()) else {
                    err(format!(
                        "`{}`: a constant's type is u8, u16, u32, u64, i32 or i64",
                        ty.trim()
                    ));
                    continue;
                };
                let Some(value) = parse_int(value.trim()) else {
                    err(format!("`{}` is not an integer", value.trim()));
                    continue;
                };
                let (lo, hi) = ty.range();
                if value < lo || value > hi {
                    err(format!("{value} does not fit in {}", ty.rust()));
                    continue;
                }
                if declare(name, &mut err) {
                    abi.consts.push(Const {
                        name: name.to_string(),
                        ty,
                        value,
                    });
                }
            }
            "handle" => {
                if declare(rest.trim(), &mut err) {
                    abi.handles.push(rest.trim().to_string());
                }
            }
            "struct" => {
                let (head, since) = match split_since(rest) {
                    Ok((h, Some(v))) => (h, v),
                    Ok((_, None)) => {
                        err(
                            "a struct is `struct <name> size <bytes> since <major>.<minor>`".into(),
                        );
                        continue;
                    }
                    Err(m) => {
                        err(m);
                        continue;
                    }
                };
                let Some((name, size)) = head.split_once(" size ") else {
                    err("a struct is `struct <name> size <bytes> since <major>.<minor>`".into());
                    continue;
                };
                let Some(size) = size.trim().parse::<u64>().ok().filter(|&s| s > 0) else {
                    err(format!("`{}` is not a size", size.trim()));
                    continue;
                };
                since_check(line, since, &mut problems);
                if declare(name.trim(), &mut |m| {
                    problems.push(Problem { line, message: m })
                }) {
                    abi.structs.push(Struct {
                        name: name.trim().to_string(),
                        size,
                        align: 1,
                        since,
                        fields: Vec::new(),
                    });
                    current = Some(Item::Struct(abi.structs.len() - 1));
                }
            }
            "export" => {
                let (name, since) = match split_since(rest) {
                    Ok((h, Some(v))) => (h, v),
                    Ok((_, None)) => {
                        err("an export is `export <name> since <major>.<minor>`".into());
                        continue;
                    }
                    Err(m) => {
                        err(m);
                        continue;
                    }
                };
                since_check(line, since, &mut problems);
                if declare(name, &mut |m| problems.push(Problem { line, message: m })) {
                    abi.exports.push(Export {
                        name: name.to_string(),
                        since,
                        params: Vec::new(),
                        returns: Type::Named(String::new()), // marks "no returns line yet"
                    });
                    current = Some(Item::Export(abi.exports.len() - 1));
                }
            }
            _ => err(format!(
                "`{keyword}` is not an item; items are const, handle, struct and export"
            )),
        }
    }
    resolve(&mut abi, &mut problems);
    if problems.is_empty() {
        Ok(abi)
    } else {
        problems.sort_by_key(|p| p.line);
        Err(problems)
    }
}

/// Checks every named type, computes struct layouts and checks declared sizes.
fn resolve(abi: &mut Abi, problems: &mut Vec<Problem>) {
    let handles: BTreeSet<String> = abi.handles.iter().cloned().collect();
    // Pointees may be structs, handles or integers; by-value fields must be structs declared earlier.
    fn check_named(
        ty: &Type,
        by_value: bool,
        handles: &BTreeSet<String>,
        structs: &[Struct],
    ) -> Result<(), String> {
        match ty {
            Type::Ptr { to, .. } => check_named(to, false, handles, structs),
            Type::Named(n) if by_value => {
                if structs.iter().any(|s| &s.name == n) {
                    Ok(())
                } else if handles.contains(n) {
                    Err(format!("handle `{n}` is used behind a pointer only"))
                } else {
                    Err(format!("`{n}` is not a struct declared above"))
                }
            }
            Type::Named(n) => {
                if structs.iter().any(|s| &s.name == n) || handles.contains(n) {
                    Ok(())
                } else {
                    Err(format!("`{n}` is not a declared struct or handle"))
                }
            }
            Type::Utf8 | Type::Bytes | Type::Str | Type::Status if !by_value => {
                Err("a pointer points at an integer, a struct or a handle".into())
            }
            _ => Ok(()),
        }
    }
    for i in 0..abi.structs.len() {
        let (done, rest) = abi.structs.split_at_mut(i);
        let st = &mut rest[0];
        let mut offset = 0u64;
        let mut align = 1u64;
        let mut ok = true;
        for f in &mut st.fields {
            let line = f.offset as usize;
            if let Err(m) = check_named(&f.ty, true, &handles, done) {
                problems.push(Problem { line, message: m });
                ok = false;
                continue;
            }
            let (size, a) = match &f.ty {
                Type::Int(t) => (t.size(), t.size()),
                Type::Array(t, n) => (t.size() * n, t.size()),
                Type::Ptr { .. } => (8, 8),
                Type::Str => (16, 8),
                Type::Named(n) => {
                    let s = done.iter().find(|s| &s.name == n).expect("checked above");
                    (s.size, s.align)
                }
                Type::Status | Type::Utf8 | Type::Bytes => unreachable!("refused by the parser"),
            };
            offset = offset.div_ceil(a) * a;
            f.offset = offset;
            offset += size;
            align = align.max(a);
        }
        let total = offset.div_ceil(align) * align;
        st.align = align;
        if ok && total != st.size {
            problems.push(Problem {
                line: 0,
                message: format!(
                    "struct `{}` is declared as {} bytes but its fields take {total}",
                    st.name, st.size
                ),
            });
        }
    }
    for ex in &abi.exports {
        if ex.returns == Type::Named(String::new()) {
            problems.push(Problem {
                line: 0,
                message: format!("export `{}` has no `returns` line", ex.name),
            });
        }
        for p in &ex.params {
            let Type::Ptr { to, .. } = &p.ty else {
                continue;
            };
            if let Err(m) = check_named(to, false, &handles, &abi.structs) {
                problems.push(Problem {
                    line: 0,
                    message: format!("export `{}`, parameter `{}`: {m}", ex.name, p.name),
                });
            }
        }
    }
}

const HEADER_NOTE: &str = "Generated by crossdb-abigen from crossdb/crates/crossdb-ffi/abi/crossdb.abi (DB 27, JAM-754). Do not edit by hand: change crossdb.abi and run `cargo run -p crossdb-abigen -- generate` from crossdb/.";

// ---- C ----

fn c_type(ty: &Type) -> String {
    match ty {
        Type::Int(i) => i.c().to_string(),
        Type::Status => "crossdb_status".into(),
        Type::Named(n) => n.clone(),
        Type::Ptr { mutable, to } => match (&**to, mutable) {
            (Type::Ptr { .. }, false) => format!("{}const *", c_type(to)),
            (Type::Ptr { .. }, true) => format!("{}*", c_type(to)),
            (_, false) => format!("const {} *", c_type(to)),
            (_, true) => format!("{} *", c_type(to)),
        },
        Type::Array(..) | Type::Str | Type::Utf8 | Type::Bytes => {
            unreachable!("expanded by the caller")
        }
    }
}

fn c_decl(ty: &Type, name: &str) -> String {
    let t = c_type(ty);
    if t.ends_with('*') {
        format!("{t}{name}")
    } else {
        format!("{t} {name}")
    }
}

fn c_const(c: &Const) -> String {
    match c.ty {
        Int::U64 => format!("UINT64_C({})", c.value),
        Int::I64 => format!("INT64_C({})", c.value),
        Int::U32 => format!("UINT32_C({})", c.value),
        Int::I32 if c.value < 0 => format!("(-INT32_C({}))", -c.value),
        Int::I32 => format!("INT32_C({})", c.value),
        Int::U16 => format!("((uint16_t){})", c.value),
        Int::U8 => format!("((uint8_t){})", c.value),
    }
}

fn c_params(ex: &Export) -> String {
    let mut out = Vec::new();
    for p in &ex.params {
        match &p.ty {
            Type::Utf8 | Type::Bytes => {
                out.push(format!("const uint8_t *{}", p.name));
                out.push(format!("uint64_t {}_len", p.name));
            }
            t => out.push(c_decl(t, &p.name)),
        }
    }
    if out.is_empty() {
        "void".into()
    } else {
        out.join(", ")
    }
}

/// Writes `crossdb.h`.
pub fn c_header(abi: &Abi) -> String {
    let mut o = String::new();
    let _ = writeln!(o, "/* {HEADER_NOTE} */");
    let _ = writeln!(
        o,
        "/* CrossDB's embedded-mode C ABI, c-abi/{}. Specified on the wiki page CrossDB-C-ABI. */",
        abi.version.major
    );
    o.push_str(
        "#ifndef CROSSDB_H\n#define CROSSDB_H\n\n#include <stddef.h>\n#include <stdint.h>\n\n#ifdef __cplusplus\nextern \"C\" {\n#define CROSSDB_STATIC_ASSERT(cond, msg) static_assert(cond, msg)\n#else\n#define CROSSDB_STATIC_ASSERT(cond, msg) _Static_assert(cond, msg)\n#endif\n\n#if defined(_WIN32)\n#define CROSSDB_API __declspec(dllimport)\n#else\n#define CROSSDB_API\n#endif\n\n",
    );
    o.push_str("/* Every export but crossdb_abi_version returns a crossdb_status: zero and positive values are outcomes, negative ones failures. */\ntypedef int32_t crossdb_status;\n\n");
    for c in &abi.consts {
        let _ = writeln!(o, "#define {} {}", c.name, c_const(c));
    }
    o.push('\n');
    for h in &abi.handles {
        let _ = writeln!(o, "typedef struct {h} {h};");
    }
    for st in &abi.structs {
        let _ = writeln!(
            o,
            "\n/* {} bytes, since {}. */\ntypedef struct {} {{",
            st.size, st.since, st.name
        );
        for f in &st.fields {
            let since = if f.since != st.since {
                format!(" /* since {} */", f.since)
            } else {
                String::new()
            };
            match &f.ty {
                Type::Array(t, n) => {
                    let _ = writeln!(o, "    {} {}[{n}];{since}", t.c(), f.name);
                }
                Type::Str => {
                    let _ = writeln!(o, "    const uint8_t *{};{since}", f.name);
                    let _ = writeln!(o, "    uint64_t {}_len;{since}", f.name);
                }
                t => {
                    let _ = writeln!(o, "    {};{since}", c_decl(t, &f.name));
                }
            }
        }
        let _ = writeln!(o, "}} {};", st.name);
        let _ = writeln!(
            o,
            "CROSSDB_STATIC_ASSERT(sizeof({0}) == {1}, \"{0} is {1} bytes\");",
            st.name, st.size
        );
        for f in &st.fields {
            let _ = writeln!(
                o,
                "CROSSDB_STATIC_ASSERT(offsetof({0}, {1}) == {2}, \"{0}.{1} is at {2}\");",
                st.name, f.name, f.offset
            );
        }
    }
    o.push('\n');
    for ex in &abi.exports {
        let _ = writeln!(o, "/* Since {}. */", ex.since);
        let _ = writeln!(
            o,
            "CROSSDB_API {} {}({});",
            c_type(&ex.returns),
            ex.name,
            c_params(ex)
        );
    }
    o.push_str("\n#ifdef __cplusplus\n}\n#endif\n\n#endif /* CROSSDB_H */\n");
    o
}

// ---- Rust ----

fn rust_type(ty: &Type) -> String {
    match ty {
        Type::Int(i) => i.rust().into(),
        Type::Status => "crossdb_status".into(),
        Type::Named(n) => n.clone(),
        Type::Array(i, n) => format!("[{}; {n}]", i.rust()),
        Type::Ptr { mutable, to } => format!(
            "*{} {}",
            if *mutable { "mut" } else { "const" },
            rust_type(to)
        ),
        Type::Str | Type::Utf8 | Type::Bytes => unreachable!("expanded by the caller"),
    }
}

fn rust_zero(ty: &Type) -> String {
    match ty {
        Type::Int(_) | Type::Status => "0".into(),
        Type::Array(_, n) => format!("[0; {n}]"),
        Type::Ptr { mutable: true, .. } => "core::ptr::null_mut()".into(),
        Type::Ptr { mutable: false, .. } => "core::ptr::null()".into(),
        Type::Named(n) => format!("{n}::zeroed()"),
        Type::Str | Type::Utf8 | Type::Bytes => unreachable!("expanded by the caller"),
    }
}

/// Writes `crossdb-ffi/src/abi.rs`: constants, `#[repr(C)]` structs with compile-time size and offset checks, and a
/// compile-time check that each export in `crate::exports` has its declared signature.
pub fn rust_abi(abi: &Abi) -> String {
    let mut o = String::new();
    let _ = writeln!(
        o,
        "//! The C ABI's constants and structs, and checks of the exports' signatures.\n//!\n//! {HEADER_NOTE}"
    );
    o.push_str("#![allow(non_camel_case_types, missing_docs, clippy::all)]\n\n");
    let _ = writeln!(
        o,
        "pub use crate::handles::{{{}}};\n",
        abi.handles.join(", ")
    );
    o.push_str("/// The status every export but `crossdb_abi_version` returns.\npub type crossdb_status = i32;\n\n");
    for c in &abi.consts {
        let _ = writeln!(o, "pub const {}: {} = {};", c.name, c.ty.rust(), c.value);
    }
    for st in &abi.structs {
        let _ = writeln!(
            o,
            "\n/// {} bytes, since {}.\n#[repr(C)]\n#[derive(Clone, Copy, Debug)]\npub struct {} {{",
            st.size, st.since, st.name
        );
        for f in &st.fields {
            match &f.ty {
                Type::Str => {
                    let _ = writeln!(o, "    pub {}: *const u8,", f.name);
                    let _ = writeln!(o, "    pub {}_len: u64,", f.name);
                }
                t => {
                    let _ = writeln!(o, "    pub {}: {},", f.name, rust_type(t));
                }
            }
        }
        let _ = writeln!(
            o,
            "}}\n\nimpl {} {{\n    /// Every field zero or null.\n    pub const fn zeroed() -> Self {{\n        Self {{",
            st.name
        );
        for f in &st.fields {
            match &f.ty {
                Type::Str => {
                    let _ = writeln!(o, "            {}: core::ptr::null(),", f.name);
                    let _ = writeln!(o, "            {}_len: 0,", f.name);
                }
                t => {
                    let _ = writeln!(o, "            {}: {},", f.name, rust_zero(t));
                }
            }
        }
        o.push_str("        }\n    }\n}\n\n");
        let _ = writeln!(
            o,
            "const _: () = assert!(core::mem::size_of::<{}>() == {});",
            st.name, st.size
        );
        for f in &st.fields {
            let _ = writeln!(
                o,
                "const _: () = assert!(core::mem::offset_of!({}, {}) == {});",
                st.name, f.name, f.offset
            );
        }
    }
    o.push_str("\n// Each export's signature, checked at compile time against the declaration.\n");
    for ex in &abi.exports {
        let mut params = Vec::new();
        for p in &ex.params {
            match &p.ty {
                Type::Utf8 | Type::Bytes => {
                    params.push("*const u8".to_string());
                    params.push("u64".to_string());
                }
                t => params.push(rust_type(t)),
            }
        }
        let _ = writeln!(
            o,
            "const _: unsafe extern \"C\" fn({}) -> {} = crate::exports::{};",
            params.join(", "),
            rust_type(&ex.returns),
            ex.name
        );
    }
    o
}

// ---- C# ----

fn cs_type(ty: &Type) -> String {
    match ty {
        Type::Int(i) => i.cs().into(),
        Type::Status => "int".into(),
        Type::Named(n) => n.clone(),
        Type::Ptr { to, .. } => format!("{}*", cs_type(to)),
        Type::Array(..) | Type::Str | Type::Utf8 | Type::Bytes => {
            unreachable!("expanded by the caller")
        }
    }
}

fn cs_const(c: &Const) -> String {
    match c.ty {
        Int::U32 => format!("{}u", c.value),
        Int::U64 => format!("{}ul", c.value),
        Int::I64 => format!("{}L", c.value),
        _ => c.value.to_string(),
    }
}

/// Writes `src/Crossdock.CrossDb.Native/CrossDbNative.g.cs`: the constants, handle and struct types, the
/// `LibraryImport` declarations, and `CrossDbNative.Layout()`, which a test compares with the declared layout.
pub fn csharp(abi: &Abi) -> String {
    let mut o = String::new();
    let _ = writeln!(
        o,
        "// <auto-generated>\n// {HEADER_NOTE}\n// </auto-generated>"
    );
    o.push_str("#nullable enable\n#pragma warning disable CS8981, IDE1006 // The names are the C names, as in crossdb.h.\n\nusing System.Runtime.InteropServices;\n\nnamespace Crossdock.CrossDb.Native;\n");
    for h in &abi.handles {
        let _ = writeln!(
            o,
            "\n/// <summary>An opaque handle; used only behind a pointer.</summary>\ninternal struct {h}\n{{\n}}"
        );
    }
    for st in &abi.structs {
        let _ = writeln!(
            o,
            "\n/// <summary>{} bytes, since {}.</summary>\n[StructLayout(LayoutKind.Sequential)]\ninternal unsafe struct {}\n{{",
            st.size, st.since, st.name
        );
        for f in &st.fields {
            match &f.ty {
                Type::Array(t, n) => {
                    let _ = writeln!(o, "    public fixed {} {}[{n}];", t.cs(), f.name);
                }
                Type::Str => {
                    let _ = writeln!(o, "    public byte* {};", f.name);
                    let _ = writeln!(o, "    public ulong {}_len;", f.name);
                }
                t => {
                    let _ = writeln!(o, "    public {} {};", cs_type(t), f.name);
                }
            }
        }
        o.push_str("}\n");
    }
    o.push_str("\n/// <summary>The C ABI's constants and exports.</summary>\ninternal static unsafe partial class CrossDbNative\n{\n    /// <summary>The library name: <c>crossdb.dll</c> on Windows, <c>libcrossdb.so</c> on Linux.</summary>\n    public const string Library = \"crossdb\";\n\n");
    for c in &abi.consts {
        let _ = writeln!(
            o,
            "    public const {} {} = {};",
            c.ty.cs(),
            c.name,
            cs_const(c)
        );
    }
    for ex in &abi.exports {
        let mut params = Vec::new();
        for p in &ex.params {
            match &p.ty {
                Type::Utf8 | Type::Bytes => {
                    params.push(format!("byte* {}", p.name));
                    params.push(format!("ulong {}_len", p.name));
                }
                t => params.push(format!("{} {}", cs_type(t), p.name)),
            }
        }
        let _ = writeln!(
            o,
            "\n    /// <summary>Since {}.</summary>\n    [LibraryImport(Library, EntryPoint = \"{1}\")]\n    public static partial {2} {1}({3});",
            ex.since,
            ex.name,
            cs_type(&ex.returns),
            params.join(", ")
        );
    }
    o.push_str("\n    /// <summary>Each struct's size and each field's offset in this runtime, with the declared values.</summary>\n    public static (string Name, int Actual, int Declared)[] Layout()\n    {\n        var rows = new System.Collections.Generic.List<(string, int, int)>();\n");
    for st in &abi.structs {
        let local = format!("v_{}", st.name);
        let _ = writeln!(
            o,
            "        {{\n            {} {local} = default;\n            byte* b = (byte*)&{local};",
            st.name
        );
        let _ = writeln!(
            o,
            "            rows.Add((\"{0}\", sizeof({0}), {1}));",
            st.name, st.size
        );
        for f in &st.fields {
            let addr = match f.ty {
                Type::Array(..) => format!("(byte*){local}.{}", f.name),
                _ => format!("(byte*)&{local}.{}", f.name),
            };
            let _ = writeln!(
                o,
                "            rows.Add((\"{}.{}\", (int)({addr} - b), {}));",
                st.name, f.name, f.offset
            );
        }
        o.push_str("        }\n");
    }
    o.push_str("        return rows.ToArray();\n    }\n}\n");
    o
}

/// The golden check of `c-abi` (wiki CrossDB-C-ABI, "Golden files and the format gate"): every constant, handle,
/// struct and export of an older minor version's declarations `old` is in `current` and declared the same. A struct
/// may only grow at its end: its old fields are a prefix of its current ones, at the same offsets. Its alignment may
/// grow only when no struct holds it by value, so no other layout moves (JAM-1057 decision 25cg). The constant
/// `CROSSDB_ABI_MINOR` is the file's minor version, so it grows with it. Returns one problem per difference.
pub fn compatible(old: &Abi, current: &Abi) -> Vec<String> {
    let mut problems = Vec::new();
    if old.version.major != current.version.major {
        problems.push(format!(
            "major version {} is not {}",
            current.version.major, old.version.major
        ));
    }
    if old.version.minor > current.version.minor {
        problems.push(format!(
            "minor version {} is older than the snapshot's {}",
            current.version.minor, old.version.minor
        ));
    }
    for c in &old.consts {
        match current.consts.iter().find(|x| x.name == c.name) {
            None => problems.push(format!("constant {} is gone", c.name)),
            Some(x)
                if c.name == "CROSSDB_ABI_MINOR"
                    && x.ty == c.ty
                    && x.value == i128::from(current.version.minor)
                    && x.value >= c.value => {}
            Some(x) if x != c => problems.push(format!("constant {} changed", c.name)),
            Some(_) => {}
        }
    }
    for h in &old.handles {
        if !current.handles.contains(h) {
            problems.push(format!("handle {h} is gone"));
        }
    }
    for st in &old.structs {
        match current.structs.iter().find(|x| x.name == st.name) {
            None => problems.push(format!("struct {} is gone", st.name)),
            Some(x) => {
                let prefix = x.fields.len() >= st.fields.len()
                    && x.fields[..st.fields.len()] == st.fields[..];
                let held = current.structs.iter().any(|o| {
                    o.fields
                        .iter()
                        .any(|f| f.ty == Type::Named(st.name.clone()))
                });
                let align_ok = x.align == st.align || (x.align > st.align && !held);
                if !prefix || x.since != st.since || x.size < st.size || !align_ok {
                    problems.push(format!(
                        "struct {} changed: an old field moved, changed or went away",
                        st.name
                    ));
                }
            }
        }
    }
    for e in &old.exports {
        match current.exports.iter().find(|x| x.name == e.name) {
            None => problems.push(format!("export {} is gone", e.name)),
            Some(x) if x != e => problems.push(format!("export {} changed", e.name)),
            Some(_) => {}
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: &str = "abi 1.0\n\nconst CROSSDB_OK: i32 = 0\nconst CROSSDB_ERROR: i32 = -1\n\nhandle crossdb_db\n\nstruct crossdb_trace size 32 since 1.0\n  trace_id: u8[16]\n  span_id: u8[8]\n  flags: u8\n  reserved: u8[7]\n\nstruct crossdb_x size 56 since 1.0\n  size: u32\n  name: str\n  trace: crossdb_trace since 1.0\n\nexport crossdb_open since 1.0\n  in path: utf8\n  out out_db: *mut *mut crossdb_db\n  returns crossdb_status\n";

    fn problems(text: &str) -> Vec<String> {
        parse(text)
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.message)
            .collect()
    }

    #[test]
    fn parses_and_lays_out() {
        let abi = parse(SMALL).expect("parses");
        assert_eq!(abi.version, Version { major: 1, minor: 0 });
        assert_eq!(abi.consts[1].value, -1);
        let x = &abi.structs[1];
        let offsets: Vec<u64> = x.fields.iter().map(|f| f.offset).collect();
        // A u32 at 0, a str (alignment 8) at 8, then the 32-byte trace (alignment 1) at 24: 56 bytes in all.
        assert_eq!(offsets, vec![0, 8, 24]);
        assert_eq!(x.align, 8);
    }

    #[test]
    fn real_file_parses() {
        let text = include_str!("../../../crates/crossdb-ffi/abi/crossdb.abi");
        let abi = parse(text).unwrap_or_else(|p| panic!("{p:?}"));
        assert_eq!(abi.exports.len(), 30);
    }

    #[test]
    fn size_mismatch_is_refused() {
        let text = SMALL.replace("size 32", "size 33");
        assert!(
            problems(&text)
                .iter()
                .any(|m| m.contains("declared as 33 bytes but its fields take 32"))
        );
    }

    #[test]
    fn since_after_file_version_is_refused() {
        let text = SMALL.replace(
            "export crossdb_open since 1.0",
            "export crossdb_open since 1.1",
        );
        assert!(
            problems(&text)
                .iter()
                .any(|m| m.contains("later than the file's abi 1.0"))
        );
    }

    #[test]
    fn duplicate_names_are_refused() {
        let text = SMALL.replace("handle crossdb_db", "handle crossdb_db\nhandle crossdb_db");
        assert!(problems(&text).iter().any(|m| m.contains("declared twice")));
        let text = SMALL.replace("  flags: u8\n", "  flags: u8\n  span_id: u8\n");
        assert!(
            problems(&text)
                .iter()
                .any(|m| m.contains("field `span_id` is declared twice"))
        );
    }

    #[test]
    fn bad_types_are_refused() {
        assert!(
            problems(&SMALL.replace("flags: u8", "flags: float"))
                .iter()
                .any(|m| m.contains("`float` is not a struct"))
        );
        assert!(
            problems(&SMALL.replace("  in path: utf8", "  in path: crossdb_trace"))
                .iter()
                .any(|m| m.contains("behind a pointer"))
        );
        assert!(
            problems(&SMALL.replace("*mut *mut crossdb_db", "*const crossdb_db"))
                .iter()
                .any(|m| m.contains("`*mut` pointer"))
        );
        assert!(
            problems(&SMALL.replace("*mut *mut crossdb_db", "*mut *mut crossdb_nope"))
                .iter()
                .any(|m| m.contains("crossdb_nope"))
        );
        assert!(
            problems(&SMALL.replace("const CROSSDB_OK: i32 = 0", "const CROSSDB_OK: u8 = 300"))
                .iter()
                .any(|m| m.contains("does not fit"))
        );
    }

    #[test]
    fn indentation_and_first_line() {
        assert!(
            problems(&SMALL.replace("  flags: u8", "   flags: u8"))
                .iter()
                .any(|m| m.contains("exactly two spaces"))
        );
        assert!(
            problems("abi one\n")
                .iter()
                .any(|m| m.contains("first line"))
        );
        assert!(
            problems(&SMALL.replace("  returns crossdb_status\n", ""))
                .iter()
                .any(|m| m.contains("no `returns` line"))
        );
    }

    #[test]
    fn generators_render_the_small_file() {
        let abi = parse(SMALL).expect("parses");
        let h = c_header(&abi);
        assert!(h.contains("CROSSDB_API crossdb_status crossdb_open(const uint8_t *path, uint64_t path_len, crossdb_db **out_db);"), "{h}");
        assert!(h.contains("#define CROSSDB_ERROR (-INT32_C(1))"));
        assert!(h.contains("    uint8_t trace_id[16];"));
        assert!(h.contains("CROSSDB_STATIC_ASSERT(offsetof(crossdb_x, trace) == 24"));
        let r = rust_abi(&abi);
        assert!(r.contains("const _: unsafe extern \"C\" fn(*const u8, u64, *mut *mut crossdb_db) -> crossdb_status = crate::exports::crossdb_open;"), "{r}");
        assert!(r.contains("    pub name_len: u64,"));
        let cs = csharp(&abi);
        assert!(cs.contains("public static partial int crossdb_open(byte* path, ulong path_len, crossdb_db** out_db);"), "{cs}");
        assert!(cs.contains("    public fixed byte trace_id[16];"));
    }

    #[test]
    fn const_pointer_to_pointer_in_c() {
        let t = parse_type("*const *mut crossdb_stmt").expect("type");
        assert_eq!(c_decl(&t, "statements"), "crossdb_stmt *const *statements");
        let t = parse_type("*mut *const crossdb_batch_header").expect("type");
        assert_eq!(
            c_decl(&t, "out_header"),
            "const crossdb_batch_header **out_header"
        );
    }

    #[test]
    fn a_minor_version_may_only_add() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/crossdb-ffi/abi/crossdb.abi"
        );
        let text = std::fs::read_to_string(path).expect("crossdb.abi reads");
        let abi = parse(&text).expect("crossdb.abi parses");
        assert!(compatible(&abi, &abi).is_empty());
        let changed = parse(&text.replace(
            "const CROSSDB_BATCH_ROWS: u32 = 4096",
            "const CROSSDB_BATCH_ROWS: u32 = 2048",
        ))
        .expect("parses");
        assert_eq!(
            compatible(&abi, &changed),
            ["constant CROSSDB_BATCH_ROWS changed"]
        );
        let mut gone = abi.clone();
        gone.exports.retain(|e| e.name != "crossdb_metrics");
        assert_eq!(compatible(&abi, &gone), ["export crossdb_metrics is gone"]);
        // An unheld struct's alignment may grow; one another struct holds by value may not.
        let mut aligned = abi.clone();
        let trace = aligned
            .structs
            .iter()
            .position(|s| s.name == "crossdb_trace")
            .unwrap();
        aligned.structs[trace].align = 8;
        let mut older = abi.clone();
        older.structs[trace].align = 1;
        assert_eq!(
            compatible(&older, &aligned),
            ["struct crossdb_trace changed: an old field moved, changed or went away"]
        );
        let options = abi
            .structs
            .iter()
            .position(|s| s.name == "crossdb_open_options")
            .unwrap();
        let mut older = abi.clone();
        older.structs[options].align = 4;
        assert!(compatible(&older, &abi).is_empty());
        // The minor-version constant grows with the file's minor version, and only with it.
        let mut bumped = abi.clone();
        bumped.version.minor = 2;
        let minor = bumped
            .consts
            .iter()
            .position(|c| c.name == "CROSSDB_ABI_MINOR")
            .unwrap();
        bumped.consts[minor].value = 2;
        assert!(compatible(&abi, &bumped).is_empty());
        bumped.consts[minor].value = 3;
        assert_eq!(
            compatible(&abi, &bumped),
            ["constant CROSSDB_ABI_MINOR changed"]
        );
        let mut grown = abi.clone();
        grown.version.minor = 2;
        assert!(compatible(&abi, &grown).is_empty());
        assert_eq!(
            compatible(&grown, &abi),
            ["minor version 1 is older than the snapshot's 2"]
        );
    }
}
