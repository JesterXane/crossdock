//! The canonical printer (wiki ORM-Schema-Format, "Canonical form") and the tree dump the golden files hold.

use crate::ast::*;
use std::fmt::Write;

fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        if ch == '"' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

fn literal(l: &Literal) -> String {
    match l {
        Literal::Str(s) => quote(s),
        Literal::Int(n) => n.to_string(),
        Literal::Dec(d) => d.clone(),
        Literal::Bool(b) => b.to_string(),
    }
}

fn names(ns: &[Name]) -> String {
    ns.iter()
        .map(|n| n.text.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn duration(d: &Duration) -> String {
    format!("{} {}", d.count, d.unit.word())
}

fn comments(out: &mut String, indent: &str, cs: &[String]) {
    for c in cs {
        let _ = writeln!(out, "{indent}//{c}");
    }
}

fn lead(out: &mut String, indent: &str, l: &Lead) {
    comments(out, indent, &l.comments);
    for d in &l.doc {
        if d.is_empty() {
            let _ = writeln!(out, "{indent}///");
        } else {
            let _ = writeln!(out, "{indent}/// {d}");
        }
    }
}

/// Writes a tree in the canonical layout.
pub fn print(s: &Schema) -> String {
    let mut out = String::new();
    comments(&mut out, "", &s.header);
    let _ = writeln!(out, "format {}", s.format);
    out.push('\n');
    lead(&mut out, "", &s.lead);
    let _ = writeln!(out, "schema {}", s.name.text);
    for d in &s.decls {
        out.push('\n');
        lead(&mut out, "", d.lead());
        match d {
            Decl::Table(t) => table(&mut out, t),
            Decl::Query(q) => {
                let params: Vec<String> = q
                    .params
                    .iter()
                    .map(|p| {
                        format!(
                            "{} {}{}",
                            p.name.text,
                            p.ty.name(),
                            if p.nullable { "?" } else { "" }
                        )
                    })
                    .collect();
                let returns = q
                    .returns
                    .as_ref()
                    .map(|t| format!(" returns {}", t.text))
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "query {}({}){} = `{}`",
                    q.name.text,
                    params.join(", "),
                    returns,
                    q.text.text
                );
            }
            Decl::Policy(p) => policy(&mut out, p),
        }
    }
    if !s.trailing.is_empty() {
        out.push('\n');
        comments(&mut out, "", &s.trailing);
    }
    out
}

fn column_type(c: &Column) -> String {
    format!("{}{}", c.ty.name(), if c.nullable { "?" } else { "" })
}

fn column_options(c: &Column) -> Vec<String> {
    let mut o = Vec::new();
    if c.key {
        o.push("key".to_string());
    }
    if c.unique {
        o.push("unique".to_string());
    }
    if let Some((t, col)) = &c.references {
        o.push(format!("-> {}.{}", t.text, col.text));
    }
    if let Some(x) = &c.collate {
        o.push(format!("collate {}", quote(x)));
    }
    if let Some(n) = c.max {
        o.push(format!("max {n}"));
    }
    if let Some(n) = c.fixed {
        o.push(format!("fixed {n}"));
    }
    if let Some(n) = c.precision {
        o.push(format!("precision {n}"));
    }
    if let Some(l) = &c.default {
        o.push(format!("default {}", literal(l)));
    }
    o
}

fn table(out: &mut String, t: &Table) {
    let _ = writeln!(out, "table {} {{", t.name.text);
    let name_w = t.columns().map(|c| c.name.text.len()).max().unwrap_or(0);
    let type_w = t.columns().map(|c| column_type(c).len()).max().unwrap_or(0);
    let mut after_column = false;
    for m in &t.members {
        let is_column = matches!(m, Member::Column(_));
        if after_column && !is_column {
            out.push('\n');
        }
        after_column = is_column;
        match m {
            Member::Column(c) => {
                lead(out, "  ", &c.lead);
                let opts = column_options(c);
                let mut line = format!("  {:name_w$}  {}", c.name.text, column_type(c));
                if !opts.is_empty() {
                    line = format!(
                        "  {:name_w$}  {:type_w$}  {}",
                        c.name.text,
                        column_type(c),
                        opts.join(" ")
                    );
                }
                let _ = writeln!(out, "{}", line.trim_end());
                if let Some(r) = &c.reason {
                    let _ = writeln!(out, "    reason {}", quote(r));
                }
            }
            Member::Key {
                comments: cs,
                columns,
                ..
            } => {
                comments(out, "  ", cs);
                let _ = writeln!(out, "  key ({})", names(columns));
            }
            Member::Unique {
                comments: cs,
                columns,
                ..
            } => {
                comments(out, "  ", cs);
                let _ = writeln!(out, "  unique ({})", names(columns));
            }
            Member::ForeignKey {
                comments: cs,
                columns,
                table,
                targets,
                ..
            } => {
                comments(out, "  ", cs);
                let _ = writeln!(
                    out,
                    "  ({}) -> {} ({})",
                    names(columns),
                    table.text,
                    names(targets)
                );
            }
            Member::Fd {
                comments: cs,
                from,
                to,
                ..
            } => {
                comments(out, "  ", cs);
                let _ = writeln!(out, "  fd {} -> {}", names(from), names(to));
            }
            Member::Index {
                comments: cs,
                name,
                columns,
            } => {
                comments(out, "  ", cs);
                let _ = writeln!(out, "  index {} ({})", name.text, names(columns));
            }
            Member::Check {
                comments: cs,
                name,
                expr,
            } => {
                comments(out, "  ", cs);
                let _ = writeln!(out, "  check {} `{}`", name.text, expr.text);
            }
            Member::Mvd {
                comments: cs,
                from,
                to,
                ..
            } => {
                comments(out, "  ", cs);
                let _ = writeln!(out, "  mvd {} ->> {}", names(from), names(to));
            }
            Member::Jd {
                comments: cs,
                parts,
                ..
            } => {
                comments(out, "  ", cs);
                let parts: Vec<String> = parts.iter().map(|p| format!("({})", names(p))).collect();
                let _ = writeln!(out, "  jd {}", parts.join(", "));
            }
            Member::Path {
                comments: cs,
                name,
                columns,
                allow_scan,
            } => {
                comments(out, "  ", cs);
                let exempt = allow_scan
                    .as_ref()
                    .map(|r| format!(" allow scan {}", quote(r)))
                    .unwrap_or_default();
                let _ = writeln!(out, "  path {} ({}){}", name.text, names(columns), exempt);
            }
        }
    }
    comments(out, "  ", &t.trailing);
    out.push_str("}\n");
}

fn policy(out: &mut String, p: &Policy) {
    let head = format!("{} {}", p.kind.word(), p.name.text);
    let _ = match &p.kind {
        PolicyKind::Partition { table, by } => {
            let by = match by {
                Partitioning::Range { column, every } => {
                    format!("range ({}) every {}", column.text, duration(every))
                }
                Partitioning::Hash { columns, into } => {
                    format!("hash ({}) into {into}", names(columns))
                }
                Partitioning::List { column } => format!("list ({})", column.text),
            };
            writeln!(out, "{head} on {} by {by}", table.text)
        }
        PolicyKind::Retain { table, by, keep } => {
            writeln!(
                out,
                "{head} on {} by {} for {}",
                table.text,
                by.text,
                duration(keep)
            )
        }
        PolicyKind::Downsample {
            table,
            by,
            every,
            into,
            text,
        } => writeln!(
            out,
            "{head} on {} by {} every {} into {} = `{}`",
            table.text,
            by.text,
            duration(every),
            into.text,
            text.text
        ),
        PolicyKind::RowSecurity {
            table,
            verbs,
            using,
        } => {
            let vs: Vec<&str> = verbs.iter().map(|v| v.word()).collect();
            writeln!(
                out,
                "{head} on {} for {} using `{}`",
                table.text,
                vs.join(", "),
                using.text
            )
        }
        PolicyKind::Mask {
            table,
            column,
            function,
            args,
        } => {
            let args = if args.is_empty() {
                String::new()
            } else {
                format!(
                    "({})",
                    args.iter().map(literal).collect::<Vec<_>>().join(", ")
                )
            };
            writeln!(
                out,
                "{head} on {}.{} with {}{args}",
                table.text, column.text, function.text
            )
        }
        PolicyKind::Duality { text } | PolicyKind::Projection { text } => {
            writeln!(out, "{head} = `{}`", text.text)
        }
        PolicyKind::Publication { tables } => writeln!(out, "{head} tables ({})", names(tables)),
        PolicyKind::Graph { parts, trailing } => {
            let _ = writeln!(out, "{head} {{");
            for part in parts {
                match part {
                    GraphPart::Node {
                        comments: cs,
                        table,
                        label,
                    } => {
                        comments(out, "  ", cs);
                        let _ = writeln!(out, "  node {} label {}", table.text, label.text);
                    }
                    GraphPart::Edge {
                        comments: cs,
                        table,
                        from,
                        to,
                        label,
                    } => {
                        comments(out, "  ", cs);
                        let _ = writeln!(
                            out,
                            "  edge {} from {} to {} label {}",
                            table.text, from.text, to.text, label.text
                        );
                    }
                }
            }
            comments(out, "  ", trailing);
            writeln!(out, "}}")
        }
    };
}

/// Writes a tree as indented text, one node per line with its position, for the golden `.tree` files. Strings and
/// query text are quoted with the printer's escapes, and line endings in query text are written as `\n`, so each
/// node stays on one line.
pub fn dump(s: &Schema) -> String {
    let mut d = Dump { out: String::new() };
    for c in &s.header {
        d.line(0, &format!("comment {}", q(c)));
    }
    d.line(0, &format!("format {}", s.format));
    d.lead(0, &s.lead);
    d.line(0, &format!("schema {}", at(&s.name)));
    for decl in &s.decls {
        d.lead(1, decl.lead());
        match decl {
            Decl::Table(t) => {
                d.line(1, &format!("table {}", at(&t.name)));
                for m in &t.members {
                    d.member(2, m);
                }
                for c in &t.trailing {
                    d.line(2, &format!("comment {}", q(c)));
                }
            }
            Decl::Query(qy) => {
                d.line(1, &format!("query {}", at(&qy.name)));
                for p in &qy.params {
                    let null = if p.nullable { " nullable" } else { "" };
                    d.line(2, &format!("param {} {}{}", at(&p.name), p.ty.name(), null));
                }
                if let Some(t) = &qy.returns {
                    d.line(2, &format!("returns {}", at(t)));
                }
                d.line(2, &format!("text @{} {}", qy.text.loc.0, q(&qy.text.text)));
            }
            Decl::Policy(p) => d.policy(1, p),
        }
    }
    for c in &s.trailing {
        d.line(1, &format!("comment {}", q(c)));
    }
    d.out
}

fn at(n: &Name) -> String {
    format!("{} @{}", n.text, n.loc.0)
}

fn q(s: &str) -> String {
    quote(s).replace('\r', "\\r").replace('\n', "\\n")
}

struct Dump {
    out: String,
}

impl Dump {
    fn line(&mut self, depth: usize, text: &str) {
        for _ in 0..depth {
            self.out.push_str("  ");
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    fn lead(&mut self, depth: usize, l: &Lead) {
        for c in &l.comments {
            self.line(depth, &format!("comment {}", q(c)));
        }
        for d in &l.doc {
            self.line(depth, &format!("doc {}", q(d)));
        }
    }

    fn comments(&mut self, depth: usize, cs: &[String]) {
        for c in cs {
            self.line(depth, &format!("comment {}", q(c)));
        }
    }

    fn list(ns: &[Name]) -> String {
        ns.iter().map(at).collect::<Vec<_>>().join(", ")
    }

    fn member(&mut self, depth: usize, m: &Member) {
        match m {
            Member::Column(c) => {
                self.lead(depth, &c.lead);
                let mut s = format!(
                    "column {} type {} @{}",
                    at(&c.name),
                    c.ty.name(),
                    c.ty_loc.0
                );
                if c.nullable {
                    s.push_str(" nullable");
                }
                self.line(depth, &s);
                if c.key {
                    self.line(depth + 1, "key");
                }
                if c.unique {
                    self.line(depth + 1, "unique");
                }
                if let Some((t, col)) = &c.references {
                    self.line(depth + 1, &format!("references {} . {}", at(t), at(col)));
                }
                if let Some(x) = &c.collate {
                    self.line(depth + 1, &format!("collate {}", q(x)));
                }
                if let Some(n) = c.max {
                    self.line(depth + 1, &format!("max {n}"));
                }
                if let Some(n) = c.fixed {
                    self.line(depth + 1, &format!("fixed {n}"));
                }
                if let Some(n) = c.precision {
                    self.line(depth + 1, &format!("precision {n}"));
                }
                if let Some(l) = &c.default {
                    self.line(depth + 1, &format!("default {}", literal(l)));
                }
                if let Some(r) = &c.reason {
                    self.line(depth + 1, &format!("reason {}", q(r)));
                }
            }
            Member::Key {
                comments,
                columns,
                loc,
            } => {
                self.comments(depth, comments);
                self.line(depth, &format!("key @{} ({})", loc.0, Self::list(columns)));
            }
            Member::Unique {
                comments,
                columns,
                loc,
            } => {
                self.comments(depth, comments);
                self.line(
                    depth,
                    &format!("unique @{} ({})", loc.0, Self::list(columns)),
                );
            }
            Member::ForeignKey {
                comments,
                columns,
                table,
                targets,
                loc,
            } => {
                self.comments(depth, comments);
                self.line(
                    depth,
                    &format!(
                        "foreign-key @{} ({}) -> {} ({})",
                        loc.0,
                        Self::list(columns),
                        at(table),
                        Self::list(targets)
                    ),
                );
            }
            Member::Fd {
                comments,
                from,
                to,
                loc,
            } => {
                self.comments(depth, comments);
                self.line(
                    depth,
                    &format!("fd @{} {} -> {}", loc.0, Self::list(from), Self::list(to)),
                );
            }
            Member::Check {
                comments,
                name,
                expr,
            } => {
                self.comments(depth, comments);
                self.line(
                    depth,
                    &format!("check {} @{} {}", at(name), expr.loc.0, q(&expr.text)),
                );
            }
            Member::Index {
                comments,
                name,
                columns,
            } => {
                self.comments(depth, comments);
                self.line(
                    depth,
                    &format!("index {} ({})", at(name), Self::list(columns)),
                );
            }
            Member::Mvd {
                comments,
                from,
                to,
                loc,
            } => {
                self.comments(depth, comments);
                self.line(
                    depth,
                    &format!("mvd @{} {} ->> {}", loc.0, Self::list(from), Self::list(to)),
                );
            }
            Member::Jd {
                comments,
                parts,
                loc,
            } => {
                self.comments(depth, comments);
                let parts: Vec<String> = parts
                    .iter()
                    .map(|p| format!("({})", Self::list(p)))
                    .collect();
                self.line(depth, &format!("jd @{} {}", loc.0, parts.join(", ")));
            }
            Member::Path {
                comments,
                name,
                columns,
                allow_scan,
            } => {
                self.comments(depth, comments);
                let exempt = allow_scan
                    .as_ref()
                    .map(|r| format!(" allow-scan {}", q(r)))
                    .unwrap_or_default();
                self.line(
                    depth,
                    &format!("path {} ({}){}", at(name), Self::list(columns), exempt),
                );
            }
        }
    }

    fn policy(&mut self, depth: usize, p: &Policy) {
        self.line(depth, &format!("policy {} {}", p.kind.word(), at(&p.name)));
        let d = depth + 1;
        match &p.kind {
            PolicyKind::Partition { table, by } => {
                self.line(d, &format!("on {}", at(table)));
                match by {
                    Partitioning::Range { column, every } => self.line(
                        d,
                        &format!("by range {} every {}", at(column), duration(every)),
                    ),
                    Partitioning::Hash { columns, into } => {
                        self.line(d, &format!("by hash ({}) into {into}", Self::list(columns)))
                    }
                    Partitioning::List { column } => {
                        self.line(d, &format!("by list {}", at(column)))
                    }
                }
            }
            PolicyKind::Retain { table, by, keep } => {
                self.line(d, &format!("on {}", at(table)));
                self.line(d, &format!("by {}", at(by)));
                self.line(d, &format!("for {}", duration(keep)));
            }
            PolicyKind::Downsample {
                table,
                by,
                every,
                into,
                text,
            } => {
                self.line(d, &format!("on {}", at(table)));
                self.line(d, &format!("by {}", at(by)));
                self.line(d, &format!("every {}", duration(every)));
                self.line(d, &format!("into {}", at(into)));
                self.line(d, &format!("text @{} {}", text.loc.0, q(&text.text)));
            }
            PolicyKind::RowSecurity {
                table,
                verbs,
                using,
            } => {
                self.line(d, &format!("on {}", at(table)));
                let vs: Vec<&str> = verbs.iter().map(|v| v.word()).collect();
                self.line(d, &format!("for {}", vs.join(", ")));
                self.line(d, &format!("using @{} {}", using.loc.0, q(&using.text)));
            }
            PolicyKind::Mask {
                table,
                column,
                function,
                args,
            } => {
                self.line(d, &format!("on {} . {}", at(table), at(column)));
                self.line(d, &format!("with {}", at(function)));
                for a in args {
                    self.line(d + 1, &format!("arg {}", literal(a)));
                }
            }
            PolicyKind::Duality { text } | PolicyKind::Projection { text } => {
                self.line(d, &format!("text @{} {}", text.loc.0, q(&text.text)));
            }
            PolicyKind::Publication { tables } => {
                self.line(d, &format!("tables ({})", Self::list(tables)))
            }
            PolicyKind::Graph { parts, trailing } => {
                for part in parts {
                    match part {
                        GraphPart::Node {
                            comments,
                            table,
                            label,
                        } => {
                            self.comments(d, comments);
                            self.line(d, &format!("node {} label {}", at(table), at(label)));
                        }
                        GraphPart::Edge {
                            comments,
                            table,
                            from,
                            to,
                            label,
                        } => {
                            self.comments(d, comments);
                            self.line(
                                d,
                                &format!(
                                    "edge {} from {} to {} label {}",
                                    at(table),
                                    at(from),
                                    at(to),
                                    at(label)
                                ),
                            );
                        }
                    }
                }
                self.comments(d, trailing);
            }
        }
    }
}
