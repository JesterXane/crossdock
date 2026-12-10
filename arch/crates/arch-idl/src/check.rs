//! The checks after parsing: wiki ARCH-Contract-IDL-Format, "Checks after parsing". [`check`] takes every file of a
//! set (a package's `use` may name any of them), checks the files in order, and stops at the first file with an
//! error. Within a file it reports the error with the smallest position.

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{
    AnnoValue, Annotation, Base, Decl, DeclKind, Field, File, Ident, NumLit, Record, Type,
};
use crate::names::{CS_RECORD_MEMBERS, RUST_NOT_RAW, camel, pascal, screaming};
use crate::{Error, code};

/// A checked set of packages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    /// In the order they were given.
    pub files: Vec<File>,
}

impl Model {
    /// The package called `name`.
    pub fn package(&self, name: &str) -> Option<&File> {
        self.files.iter().find(|f| f.name.text == name)
    }

    /// What a type name means inside `file`, in a scope with type parameters `params`.
    pub fn resolve<'a>(
        &'a self,
        file: &'a File,
        params: &[Ident],
        name: &str,
    ) -> Option<Target<'a>> {
        resolve(&self.files, file, params, name)
    }
}

/// What a type name refers to.
#[derive(Debug, Clone, Copy)]
pub enum Target<'a> {
    /// The scope's type parameter at this index.
    Param(usize),
    /// A declaration, and the package that declares it.
    Decl { package: &'a File, decl: &'a Decl },
}

/// Type parameters first, then the file's own declarations, then its imports.
pub fn resolve<'a>(
    files: &'a [File],
    file: &'a File,
    params: &[Ident],
    name: &str,
) -> Option<Target<'a>> {
    if let Some(i) = params.iter().position(|p| p.text == name) {
        return Some(Target::Param(i));
    }
    if let Some(decl) = file.decl(name) {
        return Some(Target::Decl {
            package: file,
            decl,
        });
    }
    let u = file
        .uses
        .iter()
        .find(|u| u.names.iter().any(|n| n.text == name))?;
    let package = files.iter().find(|f| f.name.text == u.package.text)?;
    let decl = package.decl(name)?;
    Some(Target::Decl { package, decl })
}

/// The largest field or parameter number.
pub const MAX_FIELD: u64 = 65_535;
/// The largest enum value number.
pub const MAX_ENUM_VALUE: u64 = 2_147_483_647;
/// The largest `decimal` precision.
pub const MAX_PRECISION: u64 = 28;
/// The longest cache hint: one day, in seconds.
pub const MAX_CACHE_SECONDS: u64 = 86_400;

/// A `@cache` duration in whole seconds, from 1 second to 1 day; `None` otherwise.
pub fn duration_seconds(n: &NumLit, unit: &str) -> Option<u32> {
    let v = n.value()?;
    let secs = match unit {
        "ms" if v % 1000 == 0 => v / 1000,
        "s" => v,
        "m" => v.checked_mul(60)?,
        "h" => v.checked_mul(3600)?,
        "d" => v.checked_mul(86_400)?,
        _ => return None,
    };
    if (1..=MAX_CACHE_SECONDS).contains(&secs) {
        u32::try_from(secs).ok()
    } else {
        None
    }
}

/// Checks a set of files. On an error, returns the index of the file and the error.
pub fn check(files: Vec<File>) -> Result<Model, (usize, Error)> {
    let rec = Recursion::new(&files);
    for (i, f) in files.iter().enumerate() {
        let mut c = Ctx {
            files: &files,
            f,
            errs: Vec::new(),
        };
        c.file(i);
        rec.check(f, &mut c.errs);
        if let Some(e) = c.errs.into_iter().min_by_key(|e| e.pos) {
            return Err((i, e));
        }
    }
    Ok(Model { files })
}

struct Ctx<'a> {
    files: &'a [File],
    f: &'a File,
    errs: Vec<Error>,
}

/// Records each name of a scope, and reports a second use of a name or of its converted form.
struct Names {
    seen: BTreeSet<String>,
}

impl Names {
    fn new() -> Names {
        Names {
            seen: BTreeSet::new(),
        }
    }

    /// Adds `id` under its own spelling and `converted`; false if either was seen.
    fn add(&mut self, id: &str, converted: &str) -> bool {
        let fresh = !self.seen.contains(id) && !self.seen.contains(&format!("={converted}"));
        self.seen.insert(id.to_string());
        self.seen.insert(format!("={converted}"));
        fresh
    }
}

impl Ctx<'_> {
    fn err(&mut self, code: &'static str, pos: crate::Pos, msg: impl Into<String>) {
        self.errs.push(Error::new(code, pos, msg));
    }

    fn file(&mut self, index: usize) {
        let f = self.f;
        // Package names are unique, also after conversion (`a_1` and `a1` both give `A1`).
        if self.files[..index]
            .iter()
            .any(|g| g.name.text == f.name.text || pascal(&g.name.text) == pascal(&f.name.text))
        {
            self.err(
                code::DUPLICATE_NAME,
                f.name.pos,
                format!("another file already declares package `{}` or one with the same converted name", f.name.text),
            );
        }
        self.package_annotations();
        for part in &f.version {
            if part.value().is_none() {
                self.err(
                    code::BAD_VERSION,
                    part.pos,
                    format!(
                        "`{}` is not a version number (decimal digits, no leading zero)",
                        part.text
                    ),
                );
            }
        }
        self.uses();
        self.top_names();
        for d in &f.decls {
            for a in &d.annotations {
                self.err(
                    code::BAD_ANNOTATION,
                    a.pos,
                    format!(
                        "format 1 has no annotation `@{}` on a declaration",
                        a.name.text
                    ),
                );
            }
            if d.name.text == "Self" {
                self.err(
                    code::RESERVED_NAME,
                    d.name.pos,
                    "`Self` cannot be a Rust type name",
                );
            }
            match &d.kind {
                DeclKind::Record(r) => self.record(d, r),
                DeclKind::Enum(e) => {
                    if e.values.is_empty() {
                        self.err(
                            code::EMPTY_ENUM,
                            d.name.pos,
                            format!("enum `{}` needs at least one value", d.name.text),
                        );
                    }
                    let mut names = Names::new();
                    for v in &e.values {
                        if !names.add(&v.name.text, &pascal(&v.name.text)) {
                            self.err(
                                code::DUPLICATE_NAME,
                                v.name.pos,
                                format!("enum `{}` already has a value `{}` or one with the same converted name", d.name.text, v.name.text),
                            );
                        }
                        if v.name.text == "self" {
                            self.err(
                                code::RESERVED_NAME,
                                v.name.pos,
                                "the value `self` would be the Rust variant `Self`",
                            );
                        }
                    }
                    let numbers: Vec<&NumLit> = e.values.iter().map(|v| &v.number).collect();
                    self.numbers(&numbers, &e.reserved, MAX_ENUM_VALUE);
                }
                DeclKind::Service(s) => {
                    let mut names = Names::new();
                    for m in &s.methods {
                        if !names.add(&m.name.text, &pascal(&m.name.text)) {
                            self.err(
                                code::DUPLICATE_NAME,
                                m.name.pos,
                                format!("service `{}` already has a method `{}` or one with the same converted name", d.name.text, m.name.text),
                            );
                        }
                        self.not_raw(&m.name);
                        self.method_annotations(&m.annotations);
                        let mut pnames = Names::new();
                        for p in &m.params {
                            if !pnames.add(&p.name.text, &camel(&p.name.text)) {
                                self.err(
                                    code::DUPLICATE_NAME,
                                    p.name.pos,
                                    format!("method `{}` already has a parameter `{}` or one with the same converted name", m.name.text, p.name.text),
                                );
                            }
                            self.not_raw(&p.name);
                            if p.name.text == "cancellation_token" {
                                self.err(
                                    code::RESERVED_NAME,
                                    p.name.pos,
                                    "the generated C# method already has a `cancellationToken` parameter",
                                );
                            }
                        }
                        let numbers: Vec<&NumLit> = m.params.iter().map(|p| &p.number).collect();
                        self.numbers(&numbers, &[], MAX_FIELD);
                        let mut used = Vec::new();
                        for p in &m.params {
                            self.ty(&p.ty, &[], &mut used);
                        }
                        self.ty(&m.result, &[], &mut used);
                        if let Some(e) = &m.error {
                            self.ty(e, &[], &mut used);
                            if m.result.optional {
                                self.err(
                                    code::BAD_RESULT,
                                    m.result.pos,
                                    "with `! Error`, the result cannot be optional; return \"not found\" as an error value",
                                );
                            }
                            self.error_type(e);
                        }
                    }
                }
            }
        }
    }

    fn not_raw(&mut self, id: &Ident) {
        if RUST_NOT_RAW.contains(&id.text.as_str()) {
            self.err(
                code::RESERVED_NAME,
                id.pos,
                format!("`{}` cannot be written as a Rust identifier", id.text),
            );
        }
    }

    fn package_annotations(&mut self) {
        let f = self.f;
        let mut owner = false;
        for a in &f.annotations {
            match a.name.text.as_str() {
                "owner" => {
                    if owner {
                        self.err(code::BAD_ANNOTATION, a.pos, "`@owner` is given twice");
                    }
                    owner = true;
                    let ok = matches!(a.args.as_slice(), [arg] if arg.name.text == "team"
                        && matches!(&arg.value, AnnoValue::Str(s) if is_word(s)));
                    if !ok {
                        self.err(
                            code::BAD_ANNOTATION,
                            a.pos,
                            "`@owner` takes one argument, `team: \"<word>\"`, a word being `[A-Za-z][A-Za-z0-9_-]*`",
                        );
                    }
                }
                other => self.err(
                    code::BAD_ANNOTATION,
                    a.pos,
                    format!("format 1 has no annotation `@{other}` on a package"),
                ),
            }
        }
        if !owner {
            self.err(
                code::BAD_ANNOTATION,
                f.package_pos,
                "the package needs `@owner(team: \"<team>\")` before `package`",
            );
        }
    }

    fn method_annotations(&mut self, annos: &[Annotation]) {
        let mut cache = false;
        for a in annos {
            if a.name.text != "cache" {
                self.err(
                    code::BAD_ANNOTATION,
                    a.pos,
                    format!("format 1 has no annotation `@{}` on a method", a.name.text),
                );
                continue;
            }
            if cache {
                self.err(code::BAD_ANNOTATION, a.pos, "`@cache` is given twice");
            }
            cache = true;
            let ok = matches!(a.args.as_slice(), [arg] if arg.name.text == "max_age"
                && matches!(&arg.value, AnnoValue::Duration(n, u) if duration_seconds(n, u).is_some()));
            if !ok {
                self.err(
                    code::BAD_ANNOTATION,
                    a.pos,
                    "`@cache` takes one argument, `max_age: <duration>`, a whole number of seconds from 1s to 1d",
                );
            }
        }
    }

    fn uses(&mut self) {
        let f = self.f;
        for u in &f.uses {
            if u.package.text == f.name.text || self.reaches(&u.package.text, &f.name.text) {
                self.err(
                    code::USE_CYCLE,
                    u.package.pos,
                    format!(
                        "package `{}` would use itself through `{}`",
                        f.name.text, u.package.text
                    ),
                );
                continue;
            }
            let Some(other) = self.files.iter().find(|g| g.name.text == u.package.text) else {
                self.err(
                    code::UNKNOWN_TYPE,
                    u.package.pos,
                    format!("there is no package `{}`", u.package.text),
                );
                continue;
            };
            for n in &u.names {
                if other.decl(&n.text).is_none() {
                    self.err(
                        code::UNKNOWN_TYPE,
                        n.pos,
                        format!("package `{}` declares no `{}`", other.name.text, n.text),
                    );
                }
            }
        }
    }

    /// Whether package `from` uses `to`, directly or through other packages.
    fn reaches(&self, from: &str, to: &str) -> bool {
        let mut seen = BTreeSet::new();
        let mut stack = vec![from.to_string()];
        while let Some(p) = stack.pop() {
            if p == to {
                return true;
            }
            if !seen.insert(p.clone()) {
                continue;
            }
            if let Some(g) = self.files.iter().find(|g| g.name.text == p) {
                stack.extend(g.uses.iter().map(|u| u.package.text.clone()));
            }
        }
        false
    }

    fn top_names(&mut self) {
        let f = self.f;
        let mut seen = BTreeSet::new();
        for u in &f.uses {
            for n in &u.names {
                if !seen.insert(n.text.clone()) {
                    self.err(
                        code::DUPLICATE_NAME,
                        n.pos,
                        format!("`{}` is already imported", n.text),
                    );
                }
            }
        }
        for d in &f.decls {
            if !seen.insert(d.name.text.clone()) {
                self.err(
                    code::DUPLICATE_NAME,
                    d.name.pos,
                    format!("`{}` is already declared or imported", d.name.text),
                );
            }
        }
        // A service's C# interface is `I` + its name.
        for s in f
            .decls
            .iter()
            .filter(|d| matches!(d.kind, DeclKind::Service(_)))
        {
            let iface = format!("I{}", s.name.text);
            if let Some(d) = f.decl(&iface) {
                self.err(
                    code::RESERVED_NAME,
                    d.name.pos,
                    format!("`{iface}` is the C# interface of service `{}`", s.name.text),
                );
            }
        }
        // The Rust cache-hint constants are unique.
        let mut consts = BTreeSet::new();
        for d in &f.decls {
            if let DeclKind::Service(s) = &d.kind {
                for m in &s.methods {
                    if m.annotations.iter().any(|a| a.name.text == "cache") {
                        let c = format!("{}_{}", screaming(&d.name.text), screaming(&m.name.text));
                        if !consts.insert(c.clone()) {
                            self.err(
                                code::DUPLICATE_NAME,
                                m.name.pos,
                                format!("the Rust constant `{c}_CACHE_MAX_AGE_SECONDS` is already generated for another method"),
                            );
                        }
                    }
                }
            }
        }
    }

    fn record(&mut self, d: &Decl, r: &Record) {
        let mut pnames = BTreeSet::new();
        for p in &r.params {
            if !pnames.insert(p.text.clone()) {
                self.err(
                    code::DUPLICATE_NAME,
                    p.pos,
                    format!(
                        "`{}` already has a type parameter `{}`",
                        d.name.text, p.text
                    ),
                );
            }
            if p.text == "Self" {
                self.err(
                    code::RESERVED_NAME,
                    p.pos,
                    "`Self` cannot be a Rust type parameter",
                );
            }
        }
        let mut names = Names::new();
        for fl in &r.fields {
            let prop = pascal(&fl.name.text);
            if !names.add(&fl.name.text, &prop) {
                self.err(
                    code::DUPLICATE_NAME,
                    fl.name.pos,
                    format!(
                        "record `{}` already has a field `{}` or one with the same converted name",
                        d.name.text, fl.name.text
                    ),
                );
            }
            self.not_raw(&fl.name);
            if prop == d.name.text || r.params.iter().any(|p| p.text == prop) {
                self.err(
                    code::RESERVED_NAME,
                    fl.name.pos,
                    format!("the C# property `{prop}` would have the name of its record or of a type parameter"),
                );
            } else if CS_RECORD_MEMBERS.contains(&prop.as_str()) {
                self.err(
                    code::RESERVED_NAME,
                    fl.name.pos,
                    format!("the C# property `{prop}` would hide a member every C# record has"),
                );
            }
        }
        let numbers: Vec<&NumLit> = r.fields.iter().map(|f| &f.number).collect();
        self.numbers(&numbers, &r.reserved, MAX_FIELD);
        let mut used = vec![false; r.params.len()];
        for fl in &r.fields {
            self.ty(&fl.ty, &r.params, &mut used);
        }
        for (p, u) in r.params.iter().zip(used) {
            if !u {
                self.err(
                    code::BAD_GENERIC,
                    p.pos,
                    format!("type parameter `{}` is used by no field", p.text),
                );
            }
        }
    }

    /// Numbers in range, unique, and not reserved; reserved numbers in range and unique.
    fn numbers(&mut self, numbers: &[&NumLit], reserved: &[NumLit], max: u64) {
        let mut reserved_set = BTreeSet::new();
        for n in reserved {
            if let Some(v) = self.number(n, max)
                && !reserved_set.insert(v)
            {
                self.err(
                    code::DUPLICATE_NUMBER,
                    n.pos,
                    format!("{v} is already reserved"),
                );
            }
        }
        let mut seen = BTreeSet::new();
        for n in numbers {
            if let Some(v) = self.number(n, max) {
                if !seen.insert(v) {
                    self.err(
                        code::DUPLICATE_NUMBER,
                        n.pos,
                        format!("number {v} is already used"),
                    );
                }
                if reserved_set.contains(&v) {
                    self.err(
                        code::RESERVED_NUMBER,
                        n.pos,
                        format!("number {v} is reserved and cannot be used again"),
                    );
                }
            }
        }
    }

    fn number(&mut self, n: &NumLit, max: u64) -> Option<u64> {
        match n.value() {
            Some(v) if (1..=max).contains(&v) => Some(v),
            _ => {
                self.err(
                    code::BAD_NUMBER,
                    n.pos,
                    format!(
                        "`{}` must be a number from 1 to {max} with no leading zero",
                        n.text
                    ),
                );
                None
            }
        }
    }

    fn ty(&mut self, t: &Type, params: &[Ident], used: &mut Vec<bool>) {
        match &t.base {
            Base::Scalar(_) => {}
            Base::Decimal(p, s) => {
                let pv = p.value().filter(|v| (1..=MAX_PRECISION).contains(v));
                match pv {
                    None => self.err(
                        code::BAD_DECIMAL,
                        p.pos,
                        format!("the precision is a number from 1 to {MAX_PRECISION} with no leading zero"),
                    ),
                    Some(pv) => {
                        if s.value().is_none_or(|sv| sv > pv) {
                            self.err(
                                code::BAD_DECIMAL,
                                s.pos,
                                format!("the scale is a number from 0 to the precision ({pv}) with no leading zero"),
                            );
                        }
                    }
                }
            }
            Base::List(e) => self.ty(e, params, used),
            Base::Map(k, v) => {
                let ok = matches!(k.base, Base::Scalar(s) if s.is_key()) && !k.optional;
                if !ok {
                    self.err(
                        code::BAD_KEY_TYPE,
                        k.pos,
                        "a map key is boolean, an integer type, text, uuid or date, and not optional",
                    );
                }
                self.ty(v, params, used);
            }
            Base::Named(name, args) => {
                match resolve(self.files, self.f, params, &name.text) {
                    None => self.err(
                        code::UNKNOWN_TYPE,
                        name.pos,
                        format!(
                            "there is no type `{}` here; declare it or import it with `use`",
                            name.text
                        ),
                    ),
                    Some(Target::Param(i)) => {
                        if let Some(u) = used.get_mut(i) {
                            *u = true;
                        }
                        if !args.is_empty() {
                            self.err(
                                code::GENERIC_ARITY,
                                t.pos,
                                format!("type parameter `{}` takes no type arguments", name.text),
                            );
                        }
                        if t.optional {
                            self.err(
                                code::BAD_GENERIC,
                                t.pos,
                                format!("type parameter `{}` cannot be optional; pass an optional type argument instead", name.text),
                            );
                        }
                    }
                    Some(Target::Decl { decl, .. }) => match &decl.kind {
                        DeclKind::Record(r) => {
                            if args.len() != r.params.len() {
                                self.err(
                                    code::GENERIC_ARITY,
                                    t.pos,
                                    format!(
                                        "`{}` takes {} type argument(s); found {}",
                                        name.text,
                                        r.params.len(),
                                        args.len()
                                    ),
                                );
                            }
                        }
                        DeclKind::Enum(_) => {
                            if !args.is_empty() {
                                self.err(
                                    code::GENERIC_ARITY,
                                    t.pos,
                                    format!("enum `{}` takes no type arguments", name.text),
                                );
                            }
                        }
                        DeclKind::Service(_) => self.err(
                            code::UNKNOWN_TYPE,
                            name.pos,
                            format!("`{}` is a service, not a type", name.text),
                        ),
                    },
                }
                for a in args {
                    self.ty(a, params, used);
                }
            }
        }
    }

    fn error_type(&mut self, e: &Type) {
        if e.optional {
            self.err(code::BAD_RESULT, e.pos, "the error type cannot be optional");
            return;
        }
        let ok = match &e.base {
            Base::Named(name, _) => match resolve(self.files, self.f, &[], &name.text) {
                Some(Target::Decl { decl, .. }) => {
                    matches!(decl.kind, DeclKind::Record(_) | DeclKind::Enum(_))
                }
                // Already reported as unknown-type.
                _ => true,
            },
            _ => false,
        };
        if !ok {
            self.err(
                code::BAD_RESULT,
                e.pos,
                "the error type must be a record or an enum",
            );
        }
    }
}

/// `[A-Za-z][A-Za-z0-9_-]*`: the service descriptor's word.
fn is_word(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b[0].is_ascii_alphabetic()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
}

/// A record anywhere in the set: its package and name.
type Key = (String, String);

/// What a type contains directly (not through a list or a map): records, and the scope's type parameters.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Item {
    Rec(Key),
    Param(usize),
}

/// The `recursive-type` check: a record may contain itself only through a list or a map.
struct Recursion<'a> {
    files: &'a [File],
    /// Every record, with its file.
    records: BTreeMap<Key, (&'a File, &'a Record)>,
    /// For each generic record, the type parameters it contains directly.
    direct_params: BTreeMap<Key, BTreeSet<usize>>,
}

impl<'a> Recursion<'a> {
    fn new(files: &'a [File]) -> Recursion<'a> {
        let mut records = BTreeMap::new();
        for f in files {
            for d in &f.decls {
                if let DeclKind::Record(r) = &d.kind {
                    records
                        .entry((f.name.text.clone(), d.name.text.clone()))
                        .or_insert((f, r));
                }
            }
        }
        let mut me = Recursion {
            files,
            records,
            direct_params: BTreeMap::new(),
        };
        // A fixed point: each pass can only add parameters, and there are finitely many.
        loop {
            let mut next = BTreeMap::new();
            for (k, (f, r)) in &me.records {
                let mut set = BTreeSet::new();
                for fl in &r.fields {
                    for it in me.direct(&fl.ty, f, &r.params) {
                        if let Item::Param(i) = it {
                            set.insert(i);
                        }
                    }
                }
                next.insert(k.clone(), set);
            }
            if next == me.direct_params {
                break;
            }
            me.direct_params = next;
        }
        me
    }

    fn direct(&self, t: &Type, file: &File, params: &[Ident]) -> Vec<Item> {
        let Base::Named(name, args) = &t.base else {
            return Vec::new();
        };
        match resolve(self.files, file, params, &name.text) {
            Some(Target::Param(i)) => vec![Item::Param(i)],
            Some(Target::Decl { package, decl }) if matches!(decl.kind, DeclKind::Record(_)) => {
                let key = (package.name.text.clone(), decl.name.text.clone());
                let mut out = Vec::new();
                if let Some(ps) = self.direct_params.get(&key) {
                    for &i in ps {
                        if let Some(a) = args.get(i) {
                            out.extend(self.direct(a, file, params));
                        }
                    }
                }
                out.push(Item::Rec(key));
                out
            }
            _ => Vec::new(),
        }
    }

    /// The records a record contains directly.
    fn edges(&self, key: &Key) -> Vec<Key> {
        let Some((f, r)) = self.records.get(key) else {
            return Vec::new();
        };
        r.fields
            .iter()
            .flat_map(|fl| self.direct(&fl.ty, f, &r.params))
            .filter_map(|it| match it {
                Item::Rec(k) => Some(k),
                Item::Param(_) => None,
            })
            .collect()
    }

    fn reaches(&self, from: &Key, to: &Key) -> bool {
        let mut seen = BTreeSet::new();
        let mut stack = vec![from.clone()];
        while let Some(k) = stack.pop() {
            if &k == to {
                return true;
            }
            if seen.insert(k.clone()) {
                stack.extend(self.edges(&k));
            }
        }
        false
    }

    fn check(&self, f: &File, errs: &mut Vec<Error>) {
        for d in &f.decls {
            let DeclKind::Record(r) = &d.kind else {
                continue;
            };
            let me = (f.name.text.clone(), d.name.text.clone());
            for fl in &r.fields {
                let hit = self
                    .direct(&fl.ty, f, &r.params)
                    .into_iter()
                    .any(|it| matches!(it, Item::Rec(k) if self.reaches(&k, &me)));
                if hit {
                    errs.push(recursive(fl, &d.name.text));
                }
            }
        }
    }
}

fn recursive(fl: &Field, record: &str) -> Error {
    Error::new(
        code::RECURSIVE_TYPE,
        fl.ty.pos,
        format!(
            "field `{}` makes `{record}` contain itself; a record may contain itself only inside a list or a map",
            fl.name.text
        ),
    )
}
