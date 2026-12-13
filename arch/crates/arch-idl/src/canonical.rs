//! The canonical model of a checked package, as text: wiki ARCH-Contract-IDL-Format, "Golden files". One fact per
//! line, nested facts indented by two spaces, in source order. Types are written in one spelling, with an imported
//! type qualified by its package (`sample_base.Money`), so the text also shows how each name was resolved. Every
//! later reader must produce the same text from a format-1 golden file.

use std::fmt::Write as _;

use crate::ast::{Base, Const, DeclKind, Field, File, Ident, Type};
use crate::check::{Model, Target};

/// The canonical model of package `file`, which must be in `model`.
pub fn canonical(model: &Model, file: &File) -> String {
    let mut o = String::new();
    let _ = writeln!(o, "package {} {}", file.name.text, file.version_text());
    let _ = writeln!(o, "owner {}", file.owner());
    docs(&mut o, 1, &file.doc);
    for u in &file.uses {
        for n in &u.names {
            let _ = writeln!(o, "use {} {}", u.package.text, n.text);
        }
    }
    for c in &file.consts {
        constant(&mut o, model, file, 0, c);
    }
    for d in &file.decls {
        match &d.kind {
            DeclKind::Record(r) => {
                let _ = writeln!(o, "record {}", d.name.text);
                docs(&mut o, 1, &d.doc);
                for p in &r.params {
                    let _ = writeln!(o, "  type-param {}", p.text);
                }
                for f in &r.fields {
                    field(&mut o, model, file, &r.params, 1, "field", f);
                }
                for n in &r.reserved {
                    let _ = writeln!(o, "  reserved {}", n.text);
                }
            }
            DeclKind::Enum(e) => {
                let _ = writeln!(o, "enum {}", d.name.text);
                docs(&mut o, 1, &d.doc);
                for v in &e.values {
                    let _ = writeln!(o, "  value {} {}", v.number(), v.name.text);
                    docs(&mut o, 2, &v.doc);
                }
                for n in &e.reserved {
                    let _ = writeln!(o, "  reserved {}", n.text);
                }
            }
            DeclKind::Service(s) => {
                let _ = writeln!(o, "service {}", d.name.text);
                docs(&mut o, 1, &d.doc);
                for c in &s.consts {
                    constant(&mut o, model, file, 1, c);
                }
                for m in &s.methods {
                    let stream = if m.result_stream { "stream " } else { "" };
                    let result = format!("{stream}{}", type_text(model, file, &[], &m.result));
                    match &m.error {
                        Some(e) => {
                            let e = type_text(model, file, &[], e);
                            let _ = writeln!(o, "  method {} -> {result} ! {e}", m.name.text);
                        }
                        None => {
                            let _ = writeln!(o, "  method {} -> {result}", m.name.text);
                        }
                    }
                    docs(&mut o, 2, &m.doc);
                    if let Some(s) = m.cache_max_age_seconds() {
                        let _ = writeln!(o, "    cache-max-age-seconds {s}");
                    }
                    if m.is_command() {
                        let _ = writeln!(o, "    command");
                    }
                    if m.is_batch() {
                        let _ = writeln!(o, "    batch");
                    }
                    for p in &m.params {
                        field(&mut o, model, file, &[], 2, "param", p);
                    }
                }
            }
        }
    }
    o
}

fn field(
    o: &mut String,
    model: &Model,
    file: &File,
    params: &[Ident],
    depth: usize,
    tag: &str,
    f: &Field,
) {
    let stream = if f.stream { "stream " } else { "" };
    let t = format!("{stream}{}", type_text(model, file, params, &f.ty));
    let _ = writeln!(
        o,
        "{}{tag} {} {} {t}",
        "  ".repeat(depth),
        f.number(),
        f.name.text
    );
    docs(o, depth + 1, &f.doc);
}

fn constant(o: &mut String, model: &Model, file: &File, depth: usize, c: &Const) {
    let t = type_text(model, file, &[], &c.ty);
    let _ = writeln!(
        o,
        "{}const {} {t} {}",
        "  ".repeat(depth),
        c.name.text,
        c.value.text()
    );
    docs(o, depth + 1, &c.doc);
}

fn docs(o: &mut String, depth: usize, lines: &[String]) {
    for l in lines {
        let _ = writeln!(o, "{}doc {}", "  ".repeat(depth), quote(l));
    }
}

/// A string in double quotes, with `"` and `\` escaped.
pub fn quote(s: &str) -> String {
    let mut q = String::from("\"");
    for c in s.chars() {
        if c == '"' || c == '\\' {
            q.push('\\');
        }
        q.push(c);
    }
    q.push('"');
    q
}

/// A type in its canonical spelling.
pub fn type_text(model: &Model, file: &File, params: &[Ident], t: &Type) -> String {
    let mut s = match &t.base {
        Base::Scalar(sc) => sc.name().to_string(),
        Base::Decimal(p, sc) => format!("decimal({}, {})", p.text, sc.text),
        Base::List(e) => format!("list<{}>", type_text(model, file, params, e)),
        Base::Map(k, v) => format!(
            "map<{}, {}>",
            type_text(model, file, params, k),
            type_text(model, file, params, v)
        ),
        Base::Named(name, args) => {
            let mut s = match model.resolve(file, params, &name.text) {
                Some(Target::Decl { package, .. }) if package.name.text != file.name.text => {
                    format!("{}.{}", package.name.text, name.text)
                }
                _ => name.text.clone(),
            };
            if !args.is_empty() {
                let a: Vec<String> = args
                    .iter()
                    .map(|a| type_text(model, file, params, a))
                    .collect();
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
