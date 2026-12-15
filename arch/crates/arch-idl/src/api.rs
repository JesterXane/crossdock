//! Snapshots and version bumps: wiki ARCH-Contract-IDL-Format, "Snapshots and version bumps" (ARCH 2).
//!
//! [`print`] writes a package as canonical `.cxi`, the text of its snapshot `contracts/<package>.api`. [`grade`]
//! compares an old and a new package member by member and finds the smallest bump the difference needs, with the first
//! change that needs it. [`next_version`] gives the only version a bump allows.
//!
//! The comparison works on the syntax tree, not on a checked model, so an old snapshot is graded even when a package it
//! used has changed since. A type is compared by its qualified spelling: a local declaration is `.Name`, an imported
//! one `package.Name`, and a record's type parameter `$0`, `$1`, ... by position.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::ast::{Annotation, Base, Const, Decl, DeclKind, Field, File, Ident, Method, Type};
use crate::canonical::quote;

/// The size of a version bump.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Bump {
    None,
    Patch,
    Minor,
    Major,
}

impl Bump {
    pub fn as_str(self) -> &'static str {
        match self {
            Bump::None => "none",
            Bump::Patch => "patch",
            Bump::Minor => "minor",
            Bump::Major => "major",
        }
    }
}

/// The smallest bump a difference needs, and the first change (in comparison order) that needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grade {
    pub bump: Bump,
    pub reason: String,
}

impl Grade {
    fn none() -> Grade {
        Grade {
            bump: Bump::None,
            reason: String::new(),
        }
    }

    fn note(&mut self, bump: Bump, reason: impl FnOnce() -> String) {
        if bump > self.bump {
            self.bump = bump;
            self.reason = reason();
        }
    }
}

/// The header line of every snapshot.
pub fn header(package: &str) -> String {
    format!("// Snapshot of contracts/{package}.cxi, written by arch-idlgen snapshot. Do not edit.")
}

/// The package's major, minor and patch numbers. Only for a checked file.
pub fn version(file: &File) -> [u64; 3] {
    let [a, b, c] = &file.version;
    [
        a.value().unwrap_or(0),
        b.value().unwrap_or(0),
        c.value().unwrap_or(0),
    ]
}

/// The only version a `bump` from `from` allows: `from` itself for no change, else the next version of that size.
pub fn next_version(from: [u64; 3], bump: Bump) -> [u64; 3] {
    let [a, b, c] = from;
    match bump {
        Bump::None => from,
        Bump::Patch => [a, b, c.saturating_add(1)],
        Bump::Minor => [a, b.saturating_add(1), 0],
        Bump::Major => [a.saturating_add(1), 0, 0],
    }
}

/// `1.2.3`.
pub fn version_text(v: [u64; 3]) -> String {
    format!("{}.{}.{}", v[0], v[1], v[2])
}

// ---------------------------------------------------------------------------------------------------------------
// The printer.

/// The package as canonical `.cxi`: the snapshot's text.
pub fn print(file: &File) -> String {
    let mut o = String::new();
    let _ = writeln!(o, "{}", header(&file.name.text));
    docs(&mut o, "", &file.doc);
    for a in &file.annotations {
        let _ = writeln!(o, "{}", annotation(a));
    }
    let _ = writeln!(o, "package {} {};", file.name.text, file.version_text());
    if !file.uses.is_empty() {
        o.push('\n');
        for u in &file.uses {
            let names: Vec<&str> = u.names.iter().map(|n| n.text.as_str()).collect();
            let _ = writeln!(o, "use {}.{{{}}};", u.package.text, names.join(", "));
        }
    }
    for c in &file.consts {
        o.push('\n');
        constant(&mut o, "", c);
    }
    for d in &file.decls {
        o.push('\n');
        decl(&mut o, d);
    }
    o
}

fn docs(o: &mut String, indent: &str, doc: &[String]) {
    for l in doc {
        if l.is_empty() {
            let _ = writeln!(o, "{indent}///");
        } else {
            let _ = writeln!(o, "{indent}/// {l}");
        }
    }
}

fn annotation(a: &Annotation) -> String {
    match a.name.text.as_str() {
        "owner" => {
            let team = a
                .args
                .iter()
                .find_map(|arg| match &arg.value {
                    crate::ast::AnnoValue::Str(s) => Some(s.as_str()),
                    _ => None,
                })
                .unwrap_or_default();
            format!("@owner(team: {})", quote(team))
        }
        "cache" => {
            let secs = a.args.first().and_then(|arg| match &arg.value {
                crate::ast::AnnoValue::Duration(n, u) => crate::check::duration_seconds(n, u),
                _ => None,
            });
            format!("@cache(max_age: {}s)", secs.unwrap_or(0))
        }
        other => format!("@{other}"),
    }
}

fn constant(o: &mut String, indent: &str, c: &Const) {
    docs(o, indent, &c.doc);
    let _ = writeln!(
        o,
        "{indent}const {}: {} = {};",
        c.name.text,
        type_src(&c.ty),
        c.value.text()
    );
}

fn field(o: &mut String, indent: &str, f: &Field) {
    docs(o, indent, &f.doc);
    let _ = writeln!(
        o,
        "{indent}{}: {}: {};",
        f.number.text,
        f.name.text,
        type_src(&f.ty)
    );
}

fn reserved(o: &mut String, numbers: &[crate::ast::NumLit]) {
    if !numbers.is_empty() {
        let n: Vec<&str> = numbers.iter().map(|n| n.text.as_str()).collect();
        let _ = writeln!(o, "  reserved {};", n.join(", "));
    }
}

fn decl(o: &mut String, d: &Decl) {
    docs(o, "", &d.doc);
    match &d.kind {
        DeclKind::Record(r) => {
            let generics = if r.params.is_empty() {
                String::new()
            } else {
                let p: Vec<&str> = r.params.iter().map(|p| p.text.as_str()).collect();
                format!("<{}>", p.join(", "))
            };
            let _ = writeln!(o, "record {}{generics} {{", d.name.text);
            for f in &r.fields {
                field(o, "  ", f);
            }
            reserved(o, &r.reserved);
            o.push_str("}\n");
        }
        DeclKind::Enum(e) => {
            let _ = writeln!(o, "enum {} {{", d.name.text);
            for v in &e.values {
                docs(o, "  ", &v.doc);
                let _ = writeln!(o, "  {}: {};", v.number.text, v.name.text);
            }
            reserved(o, &e.reserved);
            o.push_str("}\n");
        }
        DeclKind::Service(s) => {
            let _ = writeln!(o, "service {} {{", d.name.text);
            for c in &s.consts {
                constant(o, "  ", c);
            }
            for m in &s.methods {
                method(o, m);
            }
            o.push_str("}\n");
        }
    }
}

/// A parameter's type, with format 2's `stream` when it has one.
fn param_src(p: &Field) -> String {
    if p.stream {
        format!("stream {}", type_src(&p.ty))
    } else {
        type_src(&p.ty)
    }
}

fn method(o: &mut String, m: &Method) {
    docs(o, "  ", &m.doc);
    for a in &m.annotations {
        let _ = writeln!(o, "  {}", annotation(a));
    }
    let documented = m.params.iter().any(|p| !p.doc.is_empty());
    let error = m
        .error
        .as_ref()
        .map(|e| format!(" ! {}", type_src(e)))
        .unwrap_or_default();
    let result = if m.result_stream {
        format!("stream {}", type_src(&m.result))
    } else {
        type_src(&m.result)
    };
    if documented {
        let _ = writeln!(o, "  {}(", m.name.text);
        for (i, p) in m.params.iter().enumerate() {
            docs(o, "    ", &p.doc);
            let end = if i + 1 == m.params.len() { "" } else { "," };
            let _ = writeln!(
                o,
                "    {}: {}: {}{end}",
                p.number.text,
                p.name.text,
                param_src(p)
            );
        }
        let _ = writeln!(o, "  ) -> {result}{error};");
    } else {
        let params: Vec<String> = m
            .params
            .iter()
            .map(|p| format!("{}: {}: {}", p.number.text, p.name.text, param_src(p)))
            .collect();
        let _ = writeln!(
            o,
            "  {}({}) -> {result}{error};",
            m.name.text,
            params.join(", ")
        );
    }
}

/// A type as `.cxi` source, with names as written.
pub fn type_src(t: &Type) -> String {
    let mut s = match &t.base {
        Base::Scalar(sc) => sc.name().to_string(),
        Base::Decimal(p, sc) => format!("decimal({}, {})", p.text, sc.text),
        Base::List(e) => format!("list<{}>", type_src(e)),
        Base::Map(k, v) => format!("map<{}, {}>", type_src(k), type_src(v)),
        Base::Named(name, args) => {
            let mut s = name.text.clone();
            if !args.is_empty() {
                let a: Vec<String> = args.iter().map(type_src).collect();
                let _ = write!(s, "<{}>", a.join(", "));
            }
            s
        }
    };
    if t.optional {
        s.push('?');
    }
    s
}

// ---------------------------------------------------------------------------------------------------------------
// The grader.

/// A type's qualified spelling in `file`, for comparison across versions.
fn qualified(file: &File, params: &[Ident], t: &Type) -> String {
    let mut s = match &t.base {
        Base::Scalar(_) | Base::Decimal(..) => type_src(&Type {
            optional: false,
            ..t.clone()
        }),
        Base::List(e) => format!("list<{}>", qualified(file, params, e)),
        Base::Map(k, v) => format!(
            "map<{}, {}>",
            qualified(file, params, k),
            qualified(file, params, v)
        ),
        Base::Named(name, args) => {
            let mut s = if let Some(i) = params.iter().position(|p| p.text == name.text) {
                format!("${i}")
            } else if file.decl(&name.text).is_some() {
                format!(".{}", name.text)
            } else if let Some(u) = file
                .uses
                .iter()
                .find(|u| u.names.iter().any(|n| n.text == name.text))
            {
                format!("{}.{}", u.package.text, name.text)
            } else {
                format!("?{}", name.text)
            };
            if !args.is_empty() {
                let a: Vec<String> = args.iter().map(|a| qualified(file, params, a)).collect();
                let _ = write!(s, "<{}>", a.join(", "));
            }
            s
        }
    };
    if t.optional {
        s.push('?');
    }
    s
}

/// Compares the old and new versions of one package.
pub fn grade(old: &File, new: &File) -> Grade {
    let mut g = Grade::none();
    if old.doc != new.doc {
        g.note(Bump::Patch, || "the package's doc comment changed".into());
    }
    consts(&mut g, old, new, &old.consts, &new.consts, "package");
    let olds: BTreeMap<&str, &Decl> = old
        .decls
        .iter()
        .map(|d| (d.name.text.as_str(), d))
        .collect();
    let news: BTreeMap<&str, &Decl> = new
        .decls
        .iter()
        .map(|d| (d.name.text.as_str(), d))
        .collect();
    for (name, od) in &olds {
        let Some(nd) = news.get(name) else {
            g.note(Bump::Major, || format!("`{name}` was removed"));
            continue;
        };
        if od.doc != nd.doc {
            g.note(Bump::Patch, || {
                format!("the doc comment of `{name}` changed")
            });
        }
        match (&od.kind, &nd.kind) {
            (DeclKind::Record(or), DeclKind::Record(nr)) => {
                let op: Vec<&str> = or.params.iter().map(|p| p.text.as_str()).collect();
                let np: Vec<&str> = nr.params.iter().map(|p| p.text.as_str()).collect();
                if op != np {
                    g.note(Bump::Major, || {
                        format!("the type parameters of record `{name}` changed")
                    });
                }
                fields(
                    &mut g,
                    (old, &or.params, &or.fields),
                    (new, &nr.params, &nr.fields),
                    &format!("record `{name}`"),
                    "field",
                );
                reserved_numbers(&mut g, &or.reserved, &nr.reserved, name);
            }
            (DeclKind::Enum(oe), DeclKind::Enum(ne)) => {
                let ov: BTreeMap<u32, _> = oe.values.iter().map(|v| (v.number(), v)).collect();
                let nv: BTreeMap<u32, _> = ne.values.iter().map(|v| (v.number(), v)).collect();
                for (n, v) in &ov {
                    match nv.get(n) {
                        None => g.note(Bump::Major, || {
                            format!("value {n} `{}` of enum `{name}` was removed", v.name.text)
                        }),
                        Some(w) if w.name.text != v.name.text => g.note(Bump::Major, || {
                            format!(
                                "value {n} of enum `{name}` was renamed from `{}` to `{}`",
                                v.name.text, w.name.text
                            )
                        }),
                        Some(w) if w.doc != v.doc => g.note(Bump::Patch, || {
                            format!("the doc comment of `{name}.{}` changed", v.name.text)
                        }),
                        Some(_) => {}
                    }
                }
                for (n, v) in &nv {
                    if !ov.contains_key(n) {
                        g.note(Bump::Minor, || {
                            format!("value {n} `{}` was added to enum `{name}`", v.name.text)
                        });
                    }
                }
                reserved_numbers(&mut g, &oe.reserved, &ne.reserved, name);
            }
            (DeclKind::Service(os), DeclKind::Service(ns)) => {
                consts(
                    &mut g,
                    old,
                    new,
                    &os.consts,
                    &ns.consts,
                    &format!("service `{name}`"),
                );
                let om: BTreeMap<&str, &Method> = os
                    .methods
                    .iter()
                    .map(|m| (m.name.text.as_str(), m))
                    .collect();
                let nm: BTreeMap<&str, &Method> = ns
                    .methods
                    .iter()
                    .map(|m| (m.name.text.as_str(), m))
                    .collect();
                for (mname, m) in &om {
                    let Some(n) = nm.get(mname) else {
                        g.note(Bump::Major, || {
                            format!("method `{name}.{mname}` was removed")
                        });
                        continue;
                    };
                    let what = format!("method `{name}.{mname}`");
                    if m.doc != n.doc {
                        g.note(Bump::Patch, || format!("the doc comment of {what} changed"));
                    }
                    if m.is_command() != n.is_command() {
                        g.note(Bump::Major, || {
                            format!("`@command` was added to or removed from {what}")
                        });
                    }
                    if m.is_batch() != n.is_batch() {
                        g.note(Bump::Minor, || {
                            format!("`@batch` was added to or removed from {what}")
                        });
                    }
                    if m.cache_max_age_seconds() != n.cache_max_age_seconds() {
                        g.note(Bump::Minor, || {
                            format!("the `@cache` hint of {what} changed")
                        });
                    }
                    if m.result_stream != n.result_stream {
                        g.note(Bump::Major, || {
                            format!("{what} started or stopped streaming its result")
                        });
                    }
                    if qualified(old, &[], &m.result) != qualified(new, &[], &n.result) {
                        g.note(Bump::Major, || format!("the result type of {what} changed"));
                    }
                    let oe = m.error.as_ref().map(|e| qualified(old, &[], e));
                    let ne = n.error.as_ref().map(|e| qualified(new, &[], e));
                    if oe != ne {
                        g.note(Bump::Major, || format!("the error type of {what} changed"));
                    }
                    fields(
                        &mut g,
                        (old, &[], &m.params),
                        (new, &[], &n.params),
                        &what,
                        "parameter",
                    );
                }
                for mname in nm.keys() {
                    if !om.contains_key(mname) {
                        g.note(Bump::Minor, || format!("method `{name}.{mname}` was added"));
                    }
                }
            }
            _ => g.note(Bump::Major, || {
                format!("`{name}` changed what kind of declaration it is")
            }),
        }
    }
    for name in news.keys() {
        if !olds.contains_key(name) {
            g.note(Bump::Minor, || format!("`{name}` was added"));
        }
    }
    g
}

/// Fields or parameters, compared by number.
fn fields(
    g: &mut Grade,
    (old, op, of): (&File, &[Ident], &[Field]),
    (new, np, nf): (&File, &[Ident], &[Field]),
    owner: &str,
    tag: &str,
) {
    let ob: BTreeMap<u32, &Field> = of.iter().map(|f| (f.number(), f)).collect();
    let nb: BTreeMap<u32, &Field> = nf.iter().map(|f| (f.number(), f)).collect();
    for (n, f) in &ob {
        let Some(h) = nb.get(n) else {
            g.note(Bump::Major, || {
                format!("{tag} {n} `{}` of {owner} was removed", f.name.text)
            });
            continue;
        };
        if f.name.text != h.name.text {
            g.note(Bump::Major, || {
                format!(
                    "{tag} {n} of {owner} was renamed from `{}` to `{}`",
                    f.name.text, h.name.text
                )
            });
        }
        if f.stream != h.stream || qualified(old, op, &f.ty) != qualified(new, np, &h.ty) {
            g.note(Bump::Major, || {
                format!("the type of {tag} `{}` of {owner} changed", f.name.text)
            });
        }
        if f.doc != h.doc {
            g.note(Bump::Patch, || {
                format!(
                    "the doc comment of {tag} `{}` of {owner} changed",
                    f.name.text
                )
            });
        }
    }
    for (n, h) in &nb {
        if !ob.contains_key(n) {
            if h.ty.optional {
                g.note(Bump::Minor, || {
                    format!("optional {tag} {n} `{}` was added to {owner}", h.name.text)
                });
            } else {
                g.note(Bump::Major, || {
                    format!("required {tag} {n} `{}` was added to {owner}", h.name.text)
                });
            }
        }
    }
}

/// Removing a reserved number would let it be reused: major. Adding one changes no API: patch.
fn reserved_numbers(
    g: &mut Grade,
    old: &[crate::ast::NumLit],
    new: &[crate::ast::NumLit],
    name: &str,
) {
    let o: Vec<Option<u64>> = old.iter().map(|n| n.value()).collect();
    let n: Vec<Option<u64>> = new.iter().map(|n| n.value()).collect();
    if o.iter().any(|v| !n.contains(v)) {
        g.note(Bump::Major, || {
            format!("a reserved number of `{name}` was removed")
        });
    } else if n.iter().any(|v| !o.contains(v)) {
        g.note(Bump::Patch, || {
            format!("a reserved number was added to `{name}`")
        });
    }
}

/// Constants, compared by name.
fn consts(g: &mut Grade, old: &File, new: &File, oc: &[Const], nc: &[Const], scope: &str) {
    let ob: BTreeMap<&str, &Const> = oc.iter().map(|c| (c.name.text.as_str(), c)).collect();
    let nb: BTreeMap<&str, &Const> = nc.iter().map(|c| (c.name.text.as_str(), c)).collect();
    for (name, c) in &ob {
        let Some(d) = nb.get(name) else {
            g.note(Bump::Major, || {
                format!("constant `{name}` of {scope} was removed")
            });
            continue;
        };
        if qualified(old, &[], &c.ty) != qualified(new, &[], &d.ty)
            || c.value.text() != d.value.text()
        {
            g.note(Bump::Major, || {
                format!("the type or value of constant `{name}` of {scope} changed")
            });
        }
        if c.doc != d.doc {
            g.note(Bump::Patch, || {
                format!("the doc comment of constant `{name}` of {scope} changed")
            });
        }
    }
    for name in nb.keys() {
        if !ob.contains_key(name) {
            g.note(Bump::Minor, || {
                format!("constant `{name}` was added to {scope}")
            });
        }
    }
}
