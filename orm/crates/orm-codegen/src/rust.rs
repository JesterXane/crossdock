//! The Rust emitter (wiki ORM-Rust-Output). It writes rustfmt's default layout itself (decision 12), so a build needs
//! no rustfmt; the snapshot tests run `rustfmt --check` on its output.
//!
//! The layout follows rustfmt's default width heuristics (rustfmt `Configuration.md`, `use_small_heuristics =
//! "Default"`): `max_width` 100, a call's arguments on one line up to `fn_call_width` 60, an array's items up to
//! `array_width` 60, a struct literal's fields up to `struct_lit_width` 18; otherwise one item per line with a trailing
//! comma. An assignment keeps its right-hand side on the same line when it fits there on one line, else on the next
//! line when it fits there on one line, else breaks it on the same line. The emitter only writes constructs these rules
//! cover; the snapshot tests prove its output is rustfmt's.

use std::collections::HashMap;

use orm_compile::model::TableModel;
use orm_query::{Checked, ColumnSig, QuerySig, Rows, StatementKind};
use orm_runtime::Kind;
use orm_schema::Pos;
use orm_schema::ast::Decl;

use crate::Error;
use crate::names::{Names, camel, ident, upper};
use crate::types::{Lend, kind_expr, read, rust, view_type};

const MAX_WIDTH: usize = 100;
const FN_CALL_WIDTH: usize = 60;
const ARRAY_WIDTH: usize = 60;
const STRUCT_LIT_WIDTH: usize = 18;

/// The `use` line every generated module starts with.
const USE_RT: &str = "use ::orm_runtime as _rt;";

fn width(s: &str) -> usize {
    s.chars().count()
}

/// An expression the emitter lays out.
#[derive(Clone)]
enum Expr {
    Atom(String),
    /// `head(args)`.
    Call(String, Vec<Expr>),
    /// `head items]`, where `head` ends with `[`.
    Array(String, Vec<Expr>),
}

fn atom(s: impl Into<String>) -> Expr {
    Expr::Atom(s.into())
}

impl Expr {
    /// The first line of the broken form.
    fn head(&self) -> String {
        match self {
            Expr::Atom(s) => s.clone(),
            Expr::Call(h, _) => format!("{h}("),
            Expr::Array(h, _) => h.clone(),
        }
    }

    fn one_line(&self) -> String {
        match self {
            Expr::Atom(s) => s.clone(),
            Expr::Call(h, args) => format!("{h}({})", join(args)),
            Expr::Array(h, items) => format!("{h}{}]", join(items)),
        }
    }

    /// Whether rustfmt's width heuristics allow this expression on one line.
    fn small(&self) -> bool {
        match self {
            Expr::Atom(_) => true,
            Expr::Call(_, args) => {
                width(&join(args)) <= FN_CALL_WIDTH && args.iter().all(Expr::small)
            }
            Expr::Array(_, items) => {
                width(&join(items)) <= ARRAY_WIDTH && items.iter().all(Expr::small)
            }
        }
    }
}

fn join(items: &[Expr]) -> String {
    items
        .iter()
        .map(Expr::one_line)
        .collect::<Vec<_>>()
        .join(", ")
}

fn pad(depth: usize) -> String {
    "    ".repeat(depth)
}

/// The generated file, built line by line.
struct Out {
    text: String,
}

impl Out {
    fn line(&mut self, depth: usize, s: &str) {
        if !s.is_empty() {
            self.text.push_str(&pad(depth));
            self.text.push_str(s);
        }
        self.text.push('\n');
    }

    fn blank(&mut self) {
        self.text.push('\n');
    }

    fn doc(&mut self, depth: usize, lines: &[String]) {
        for d in lines {
            if d.is_empty() {
                self.line(depth, "///");
            } else {
                self.line(depth, &format!("/// {d}"));
            }
        }
    }

    /// `prefix` then `e` then `tail`, starting at `depth`: on one line when it fits, else broken vertically.
    fn expr(&mut self, depth: usize, prefix: &str, e: &Expr, tail: &str) {
        let one = format!("{prefix}{}{tail}", e.one_line());
        if e.small() && depth * 4 + width(&one) <= MAX_WIDTH {
            self.line(depth, &one);
            return;
        }
        let (head, items, close) = match e {
            Expr::Atom(s) => {
                self.line(depth, &format!("{prefix}{s}{tail}"));
                return;
            }
            Expr::Call(h, args) => (format!("{h}("), args, ")"),
            Expr::Array(h, items) => (h.clone(), items, "]"),
        };
        self.line(depth, &format!("{prefix}{head}"));
        for i in items {
            self.expr(depth + 1, "", i, ",");
        }
        self.line(depth, &format!("{close}{tail}"));
    }

    /// `lhs = e;`, with rustfmt's choice of where the right-hand side goes. `lhs` ends with ` =`.
    fn assign(&mut self, depth: usize, lhs: &str, e: &Expr) {
        let one = e.one_line();
        let same = format!("{lhs} {one};");
        let next = format!("{one};");
        if e.small() && depth * 4 + width(&same) <= MAX_WIDTH {
            self.line(depth, &same);
        } else if e.small() && (depth + 1) * 4 + width(&next) <= MAX_WIDTH {
            self.line(depth, lhs);
            self.line(depth + 1, &next);
        } else if matches!(e, Expr::Atom(_))
            || depth * 4 + width(lhs) + 1 + width(&e.head()) <= MAX_WIDTH
        {
            // An atom too long for either line stays on the same line.
            self.expr(depth, &format!("{lhs} "), e, ";");
        } else {
            self.line(depth, lhs);
            self.expr(depth + 1, "", e, ";");
        }
    }

    /// `prefix ty = e;`. When the left-hand side doesn't fit, rustfmt puts the type's generic arguments one per line.
    fn assign_typed(&mut self, depth: usize, prefix: &str, ty: &str, e: &Expr) {
        let lhs = format!("{prefix} {ty} =");
        if depth * 4 + width(&lhs) <= MAX_WIDTH {
            self.assign(depth, &lhs, e);
            return;
        }
        let open = ty.find('<').expect("a long type is generic");
        self.line(depth, &format!("{prefix} {}", &ty[..=open]));
        for a in split_top(&ty[open + 1..ty.len() - 1]) {
            self.line(depth + 1, &format!("{a},"));
        }
        self.assign(depth, "> =", e);
    }

    /// A function signature `head(params) -> ret {`, its parameters on one line when it fits, else one per line.
    fn sig(&mut self, depth: usize, head: &str, params: &[String], ret: &str) {
        let arrow = if ret.is_empty() {
            String::new()
        } else {
            format!(" -> {ret}")
        };
        let one = format!("{head}({}){arrow} {{", params.join(", "));
        if depth * 4 + width(&one) <= MAX_WIDTH {
            self.line(depth, &one);
            return;
        }
        self.line(depth, &format!("{head}("));
        for p in params {
            self.line(depth + 1, &format!("{p},"));
        }
        let close = format!("){arrow} {{");
        // rustfmt keeps ` {` on this line only when the line stays under `max_width`.
        if depth * 4 + width(&close) < MAX_WIDTH {
            self.line(depth, &close);
            return;
        }
        // The return type fits without ` {`: the brace goes on its own line.
        if depth * 4 + width(&close) - 2 <= MAX_WIDTH {
            self.line(depth, &format!("){arrow}"));
            self.line(depth, "{");
            return;
        }
        // The return type is `Name<A, B>`: rustfmt puts its arguments one per line.
        let open = ret.find('<').expect("a long return type is generic");
        self.line(depth, &format!(") -> {}", &ret[..=open]));
        for a in split_top(&ret[open + 1..ret.len() - 1]) {
            self.line(depth + 1, &format!("{a},"));
        }
        self.line(depth, "> {");
    }

    /// A struct literal `name { fields }` then `tail`.
    fn struct_lit(&mut self, depth: usize, name: &str, fields: &[String], tail: &str) {
        let inner = fields.join(", ");
        let one = format!("{name} {{ {inner} }}{tail}");
        if width(&inner) <= STRUCT_LIT_WIDTH && depth * 4 + width(&one) <= MAX_WIDTH {
            self.line(depth, &one);
            return;
        }
        self.line(depth, &format!("{name} {{"));
        for f in fields {
            self.line(depth + 1, &format!("{f},"));
        }
        self.line(depth, &format!("}}{tail}"));
    }
}

/// Splits at top-level commas (outside `<>`, `()` and `[]`).
fn split_top(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for ch in s.chars() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                out.push(cur.trim().to_string());
                cur.clear();
                continue;
            }
            _ => {}
        }
        cur.push(ch);
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// A column of a table or of a query's result, as the emitter needs it.
struct Col {
    /// The schema name.
    name: String,
    /// The Rust identifier (`r#type`).
    id: String,
    kind: Kind,
    nullable: bool,
}

fn kind_of(ty: &crossdb_types::ty::Type, pos: Pos, what: &str) -> Result<Kind, Error> {
    Kind::of(ty).ok_or_else(|| {
        Error::rust_name(
            pos,
            format!(
                "{what} has type {}, which generated Rust can't hold",
                ty.name()
            ),
        )
    })
}

fn table_cols(t: &TableModel) -> Result<Vec<Col>, Error> {
    t.columns
        .iter()
        .map(|c| {
            Ok(Col {
                name: c.name.clone(),
                id: ident(&c.name),
                kind: kind_of(
                    &orm_query::query::crossql_type(&c.ty),
                    t.pos,
                    &format!("{}.{}", t.name, c.name),
                )?,
                nullable: c.nullable,
            })
        })
        .collect()
}

/// A view query's result columns: each named, every name a distinct identifier (decision 21).
fn result_cols(q: &QuerySig) -> Result<Vec<Col>, Error> {
    let what = format!("the row type of query {}", q.name);
    let mut names = Names::new(what.clone());
    let mut out = Vec::new();
    for (i, c) in q.columns.iter().enumerate() {
        let ColumnSig {
            name, ty, nullable, ..
        } = c;
        let Some(name) = name else {
            return Err(Error::rust_name(
                q.pos,
                format!(
                    "result column {} of query {} has no name: give it one with AS",
                    i + 1,
                    q.name
                ),
            ));
        };
        names.claim(name, &format!("result column {} ({name})", i + 1), q.pos)?;
        out.push(Col {
            name: name.clone(),
            id: ident(name),
            kind: kind_of(
                ty,
                q.pos,
                &format!("result column {name} of query {}", q.name),
            )?,
            nullable: *nullable,
        });
    }
    let mut getters = Names::new(what);
    for c in &out {
        claim_getters(&mut getters, c, q.pos)?;
    }
    Ok(out)
}

/// A view's getters for one column: `name`, and `name_bytes` for kinds held as `row-key/1` bytes.
fn claim_getters(names: &mut Names, c: &Col, pos: Pos) -> Result<(), Error> {
    names.claim(&c.id, &format!("the getter of column {}", c.name), pos)?;
    if c.kind.is_encoded() {
        names.claim(
            &format!("{}_bytes", c.name),
            &format!("the bytes getter of column {}", c.name),
            pos,
        )?;
    }
    Ok(())
}

fn check_entity_names(t: &TableModel, cols: &[Col]) -> Result<(), Error> {
    let mut names = Names::new(format!("the entity of table {}", t.name));
    for fixed in ["new", "from_view", "state", "is_changed", "changed"] {
        names.claim(fixed, &format!("the method {fixed}"), t.pos)?;
    }
    for (i, c) in cols.iter().enumerate() {
        names.claim(&c.id, &format!("the getter of column {}", c.name), t.pos)?;
        if !t.primary_key.contains(&i) {
            names.claim(
                &format!("set_{}", c.name),
                &format!("the setter of column {}", c.name),
                t.pos,
            )?;
            names.claim(
                &format!("original_{}", c.name),
                &format!("the original getter of column {}", c.name),
                t.pos,
            )?;
        }
    }
    let mut variants = Names::new(format!("the column enum of table {}", t.name));
    for c in cols {
        variants.claim(&camel(&c.name), &format!("column {}", c.name), t.pos)?;
    }
    Ok(())
}

fn check_handle_names(t: &TableModel) -> Result<(), Error> {
    let mut names = Names::new(format!("the handle module of table {}", t.name));
    names.claim("TABLE", "the table handle", t.pos)?;
    for c in &t.columns {
        names.claim(
            &upper(&c.name),
            &format!("the handle of column {}", c.name),
            t.pos,
        )?;
    }
    for fk in &t.foreign_keys {
        names.claim(
            &upper(&fk.name),
            &format!("the handle of foreign key {}", fk.name),
            t.pos,
        )?;
    }
    Ok(())
}

/// The doc lines of each declared query, by name.
fn query_docs(checked: &Checked) -> HashMap<String, Vec<String>> {
    checked
        .schema
        .decls
        .iter()
        .filter_map(|d| match d {
            Decl::Query(q) => Some((q.name.text.clone(), q.lead.doc.clone())),
            _ => None,
        })
        .collect()
}

/// Generates the Rust for a checked schema file.
pub fn generate(checked: &Checked) -> Result<String, Error> {
    let model = &checked.model;
    let mut top = Names::new("the schema's module");
    // Claimed first, so a clash is located at the table or query that makes it.
    top.claim("queries", "the queries module", Pos::new(1, 1))?;
    let mut tables = Vec::new();
    for t in &model.tables {
        let cols = table_cols(t)?;
        let e = camel(&t.name);
        let n = &t.name;
        top.claim(&e, &format!("the entity of table {n}"), t.pos)?;
        top.claim(
            &format!("{e}Originals"),
            &format!("the originals of table {n}"),
            t.pos,
        )?;
        top.claim(
            &format!("{e}Column"),
            &format!("the column enum of table {n}"),
            t.pos,
        )?;
        top.claim(
            &format!("{e}View"),
            &format!("the view of table {n}"),
            t.pos,
        )?;
        top.claim(&ident(n), &format!("the handle module of table {n}"), t.pos)?;
        check_entity_names(t, &cols)?;
        check_handle_names(t)?;
        let mut getters = Names::new(format!("the view of table {n}"));
        for c in &cols {
            claim_getters(&mut getters, c, t.pos)?;
        }
        tables.push((t, cols));
    }
    let mut queries = Vec::new();
    let mut fns = Names::new("the queries module");
    for q in checked.signatures.queries() {
        let rows = match (&q.statement, &q.rows) {
            (StatementKind::Query, Rows::View) => {
                let cols = result_cols(q)?;
                let what = format!("the row type of query {}", q.name);
                top.claim(&format!("{}Row", camel(&q.name)), &what, q.pos)?;
                Some(cols)
            }
            _ => None,
        };
        fns.claim(&ident(&q.name), &format!("query {}", q.name), q.pos)?;
        let what = format!("the run text of query {}", q.name);
        fns.claim(&upper(&q.name), &what, q.pos)?;
        if matches!(q.rows, Rows::Entity(_)) {
            let what = format!("the views function of query {}", q.name);
            fns.claim(&format!("{}_views", q.name), &what, q.pos)?;
        }
        queries.push((q, rows));
    }

    let mut out = Out {
        text: String::new(),
    };
    out.line(
        0,
        &format!(
            "// Generated by orm-codegen (ORM 5, JAM-962) from schema `{}`. Do not edit: change the schema file.",
            model.schema
        ),
    );
    out.blank();
    out.line(0, USE_RT);
    for (t, cols) in &tables {
        out.blank();
        entity(&mut out, t, cols);
        out.blank();
        let doc = [format!(
            "A read-only row of `{}`, borrowed from a batch.",
            t.name
        )];
        view(&mut out, &doc, &format!("{}View", camel(&t.name)), cols);
        out.blank();
        handles(&mut out, t, cols);
    }
    for (q, rows) in &queries {
        if let Some(cols) = rows {
            out.blank();
            let doc = [format!("A row of query `{}`.", q.name)];
            view(&mut out, &doc, &format!("{}Row", camel(&q.name)), cols);
        }
    }
    out.blank();
    out.line(
        0,
        "/// The declared queries, as typed functions over an `orm_runtime::Execute`.",
    );
    if queries.is_empty() {
        out.line(0, "pub mod queries {}");
        return Ok(out.text);
    }
    out.line(0, "pub mod queries {");
    out.line(1, USE_RT);
    let docs = query_docs(checked);
    for (q, _) in &queries {
        out.blank();
        query(
            &mut out,
            q,
            docs.get(&q.name).map_or(&[][..], Vec::as_slice),
        );
    }
    out.line(0, "}");
    Ok(out.text)
}

/// The owned field type of a column.
fn field_type(c: &Col) -> String {
    let t = rust(&c.kind).owned;
    if c.nullable {
        format!("Option<{t}>")
    } else {
        t.to_string()
    }
}

/// The type an entity getter returns.
fn lent_type(c: &Col) -> String {
    let t = rust(&c.kind).lent("");
    if c.nullable {
        format!("Option<{t}>")
    } else {
        t
    }
}

fn entity(out: &mut Out, t: &TableModel, cols: &[Col]) {
    let e = camel(&t.name);
    let words = cols.len().div_ceil(64).max(1);
    let doc: Vec<String> = if t.doc.is_empty() {
        vec![format!("A row of `{}`.", t.name)]
    } else {
        t.doc.lines().map(str::to_string).collect()
    };
    let is_key = |i: usize| t.primary_key.contains(&i);
    out.doc(0, &doc);
    out.line(0, "#[derive(Debug, Clone)]");
    out.line(0, &format!("pub struct {e} {{"));
    for c in cols {
        out.line(1, &format!("{}: {},", c.id, field_type(c)));
    }
    out.line(1, "_state: _rt::State,");
    out.line(1, &format!("_dirty: _rt::Bits<{words}>,"));
    out.line(1, &format!("_originals: Option<Box<{e}Originals>>,"));
    out.line(0, "}");
    out.blank();

    out.line(
        0,
        &format!("/// The loaded values of a `{e}`'s changed columns. The key has no setters."),
    );
    out.line(0, "#[derive(Debug, Clone, Default)]");
    let fields: Vec<&Col> = cols
        .iter()
        .enumerate()
        .filter(|(i, _)| !is_key(*i))
        .map(|(_, c)| c)
        .collect();
    if fields.is_empty() {
        out.line(0, &format!("pub struct {e}Originals {{}}"));
    } else {
        out.line(0, &format!("pub struct {e}Originals {{"));
        for c in &fields {
            out.line(1, &format!("{}: Option<{}>,", c.id, field_type(c)));
        }
        out.line(0, "}");
    }
    out.blank();

    out.line(
        0,
        &format!("/// The columns of `{}`, in schema order.", t.name),
    );
    out.line(0, "#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]");
    out.line(0, &format!("pub enum {e}Column {{"));
    for c in cols {
        out.line(1, &format!("{},", camel(&c.name)));
    }
    out.line(0, "}");
    out.blank();
    out.line(0, &format!("impl {e}Column {{"));
    let all = Expr::Array(
        "[".into(),
        cols.iter()
            .map(|c| atom(format!("{e}Column::{}", camel(&c.name))))
            .collect(),
    );
    out.assign(
        1,
        &format!("pub const ALL: [{e}Column; {}] =", cols.len()),
        &all,
    );
    out.blank();
    out.line(1, "/// The column's position in the table.");
    out.line(1, "pub fn index(self) -> usize {");
    out.line(2, "self as usize");
    out.line(1, "}");
    out.blank();
    out.line(1, "/// The column's schema name.");
    out.line(1, "pub fn name(self) -> &'static str {");
    out.line(2, "match self {");
    for c in cols {
        out.line(
            3,
            &format!("{e}Column::{} => {:?},", camel(&c.name), c.name),
        );
    }
    out.line(2, "}");
    out.line(1, "}");
    out.line(0, "}");
    out.blank();

    out.line(0, &format!("impl {e} {{"));
    out.line(1, "/// A new row, to be inserted whole.");
    let params: Vec<String> = cols
        .iter()
        .map(|c| format!("{}: {}", c.id, field_type(c)))
        .collect();
    if params.len() > 7 {
        out.line(1, "#[allow(clippy::too_many_arguments)]");
    }
    out.sig(1, "pub fn new", &params, &e);
    let mut lit: Vec<String> = cols.iter().map(|c| c.id.clone()).collect();
    lit.push("_state: _rt::State::New".into());
    lit.push("_dirty: _rt::Bits::default()".into());
    lit.push("_originals: None".into());
    out.struct_lit(2, &e, &lit, "");
    out.line(1, "}");
    out.blank();

    out.line(
        1,
        "/// A loaded row, from a view. Its setters record changes.",
    );
    out.sig(1, "pub fn from_view", &[format!("view: {e}View<'_>")], &e);
    let mut lit: Vec<String> = cols
        .iter()
        .map(|c| {
            let get = format!("view.{}()", c.id);
            // A view lends text, bytes and graph elements; it decodes the other kinds into owned values.
            let value = if view_type(&c.kind).starts_with('&') {
                format!("_rt::own({get})")
            } else {
                get
            };
            format!("{}: {value}", c.id)
        })
        .collect();
    lit.push("_state: _rt::State::Loaded".into());
    lit.push("_dirty: _rt::Bits::default()".into());
    lit.push("_originals: None".into());
    out.struct_lit(2, &e, &lit, "");
    out.line(1, "}");
    out.blank();

    out.line(1, "/// Whether the row is new or was loaded.");
    out.line(1, "pub fn state(&self) -> _rt::State {");
    out.line(2, "self._state");
    out.line(1, "}");
    out.blank();
    out.line(
        1,
        "/// Whether a loaded row's column differs from its loaded value.",
    );
    out.sig(
        1,
        "pub fn is_changed",
        &["&self".into(), format!("column: {e}Column")],
        "bool",
    );
    out.line(2, "self._dirty.get(column.index())");
    out.line(1, "}");
    out.blank();
    out.line(1, "/// A loaded row's changed columns, in schema order.");
    out.sig(
        1,
        "pub fn changed",
        &["&self".into()],
        &format!("impl Iterator<Item = {e}Column> + '_"),
    );
    out.line(2, &format!("let all = {e}Column::ALL;"));
    out.line(2, "self._dirty.iter().map(move |i| all[i])");
    out.line(1, "}");

    for (i, c) in cols.iter().enumerate() {
        out.blank();
        out.sig(
            1,
            &format!("pub fn {}", c.id),
            &["&self".into()],
            &lent_type(c),
        );
        let f = format!("self.{}", c.id);
        out.line(
            2,
            &match (rust(&c.kind).lend, c.nullable) {
                (Lend::Copy, _) => f,
                (Lend::Str | Lend::Bytes, true) => format!("{f}.as_deref()"),
                (Lend::Ref, true) => format!("{f}.as_ref()"),
                _ => format!("&{f}"),
            },
        );
        out.line(1, "}");
        if is_key(i) {
            continue;
        }
        setter(out, i, c);
    }
    out.line(0, "}");
}

fn setter(out: &mut Out, i: usize, c: &Col) {
    out.blank();
    out.line(
        1,
        &format!(
            "/// Sets `{}`. On a loaded row, records the change.",
            c.name
        ),
    );
    out.sig(
        1,
        &format!("pub fn set_{}", c.name),
        &["&mut self".into(), format!("value: {}", field_type(c))],
        "",
    );
    let replace = Expr::Call(
        "std::mem::replace".into(),
        vec![atom(format!("&mut self.{}", c.id)), atom("value")],
    );
    out.assign(2, "let old =", &replace);
    out.line(2, "if self._state == _rt::State::Loaded {");
    out.line(
        3,
        "let originals = self._originals.get_or_insert_with(Box::default);",
    );
    let track = Expr::Call(
        "_rt::track".into(),
        vec![
            atom("&mut self._dirty"),
            atom(i.to_string()),
            atom(format!("&mut originals.{}", c.id)),
            atom("old"),
            atom(format!("&self.{}", c.id)),
        ],
    );
    out.expr(3, "", &track, ";");
    out.line(3, "if self._dirty.is_empty() {");
    out.line(4, "self._originals = None;");
    out.line(3, "}");
    out.line(2, "}");
    out.line(1, "}");
    out.blank();
    out.line(
        1,
        &format!(
            "/// `{}` as loaded, when it has changed since; `None` when it hasn't.",
            c.name
        ),
    );
    out.sig(
        1,
        &format!("pub fn original_{}", c.name),
        &["&self".into()],
        &format!("Option<{}>", lent_type(c)),
    );
    out.line(2, "let o = self._originals.as_ref()?;");
    let f = format!("o.{}", c.id);
    out.line(
        2,
        &match (rust(&c.kind).lend, c.nullable) {
            (Lend::Copy, _) => f,
            (Lend::Str | Lend::Bytes, false) => format!("{f}.as_deref()"),
            (Lend::Ref, false) => format!("{f}.as_ref()"),
            (Lend::Str | Lend::Bytes, true) => format!("{f}.as_ref().map(Option::as_deref)"),
            (Lend::Ref, true) => format!("{f}.as_ref().map(Option::as_ref)"),
        },
    );
    out.line(1, "}");
}

/// A view type over a batch row: a table's view or a query's row (decision 9).
fn view(out: &mut Out, doc: &[String], name: &str, cols: &[Col]) {
    out.doc(0, doc);
    out.line(0, "#[derive(Debug, Clone, Copy)]");
    out.line(0, &format!("pub struct {name}<'b> {{"));
    out.line(1, "batch: &'b _rt::BatchRef<'b>,");
    out.line(1, "row: usize,");
    out.line(0, "}");
    out.blank();
    out.line(0, &format!("impl _rt::RowKind for {name}<'static> {{"));
    let kinds = Expr::Array(
        "&[".into(),
        cols.iter().map(|c| atom(kind_expr(&c.kind))).collect(),
    );
    out.assign(1, "const KINDS: &'static [_rt::Kind] =", &kinds);
    out.line(1, &format!("type Row<'b> = {name}<'b>;"));
    out.blank();
    out.sig(
        1,
        "fn row<'b>",
        &["batch: &'b _rt::BatchRef<'b>".into(), "row: usize".into()],
        &format!("{name}<'b>"),
    );
    out.struct_lit(2, name, &["batch".into(), "row".into()], "");
    out.line(1, "}");
    out.line(0, "}");
    out.blank();
    out.line(0, &format!("impl<'b> {name}<'b> {{"));
    for (i, c) in cols.iter().enumerate() {
        if i > 0 {
            out.blank();
        }
        let ty = view_type(&c.kind);
        getter(out, &c.id, &ty, c.nullable, i, &read(&c.kind, i));
        if c.kind.is_encoded() {
            out.blank();
            out.line(
                1,
                &format!(
                    "/// `{}` as its `row-key/1` bytes, borrowed, not decoded.",
                    c.name
                ),
            );
            let bytes = format!("self.batch.bytes({i}, self.row)");
            getter(
                out,
                &format!("{}_bytes", c.name),
                "&'b [u8]",
                c.nullable,
                i,
                &bytes,
            );
        }
    }
    out.line(0, "}");
}

/// A view getter `name` reading column `i` with `read`.
fn getter(out: &mut Out, name: &str, ty: &str, nullable: bool, i: usize, read: &str) {
    if nullable {
        out.sig(
            1,
            &format!("pub fn {name}"),
            &["&self".into()],
            &format!("Option<{ty}>"),
        );
        out.line(2, &format!("if self.batch.is_null({i}, self.row) {{"));
        out.line(3, "None");
        out.line(2, "} else {");
        out.line(3, &format!("Some({read})"));
        out.line(2, "}");
    } else {
        out.sig(1, &format!("pub fn {name}"), &["&self".into()], ty);
        out.line(2, read);
    }
    out.line(1, "}");
}

/// A table's handle module (decision 11).
fn handles(out: &mut Out, t: &TableModel, cols: &[Col]) {
    let e = camel(&t.name);
    let n = format!("{:?}", t.name);
    out.line(
        0,
        &format!(
            "/// Typed handles to `{}`'s table, columns and foreign keys.",
            t.name
        ),
    );
    out.line(0, &format!("pub mod {} {{", ident(&t.name)));
    out.line(1, USE_RT);
    out.blank();
    out.assign(
        1,
        &format!("pub const TABLE: _rt::Table<super::{e}> ="),
        &Expr::Call("_rt::Table::new".into(), vec![atom(n.clone())]),
    );
    for (i, c) in cols.iter().enumerate() {
        let new = Expr::Call(
            "_rt::Column::new".into(),
            vec![
                atom(n.clone()),
                atom(format!("{:?}", c.name)),
                atom(i.to_string()),
                atom(kind_expr(&c.kind)),
                atom(c.nullable.to_string()),
            ],
        );
        let prefix = format!("pub const {}:", upper(&c.name));
        let ty = format!("_rt::Column<super::{e}, {}>", field_type(c));
        out.assign_typed(1, &prefix, &ty, &new);
    }
    for fk in &t.foreign_keys {
        let to = camel(&fk.table);
        let new = Expr::Call(
            "_rt::ForeignKey::new".into(),
            vec![
                atom(format!("{:?}", fk.name)),
                atom(n.clone()),
                atom(format!("{:?}", fk.table)),
            ],
        );
        let prefix = format!("pub const {}:", upper(&fk.name));
        let ty = format!("_rt::ForeignKey<super::{e}, super::{to}>");
        out.assign_typed(1, &prefix, &ty, &new);
    }
    out.line(0, "}");
}

/// A parameter's Rust type and its `Param` expression.
fn param(p: &orm_query::ParamSig) -> (String, Expr) {
    let kind = Kind::of(&p.ty).expect("orm-query checked the parameter type");
    let rt = rust(&kind);
    let ty = rt.lent("");
    let id = ident(&p.name);
    let variant = format!("_rt::Param::{}", rt.param);
    if p.nullable {
        let expr = Expr::Call(
            format!("{id}.map_or"),
            vec![atom("_rt::Param::Null"), atom(variant)],
        );
        (format!("Option<{ty}>"), expr)
    } else {
        (ty, Expr::Call(variant, vec![atom(id)]))
    }
}

fn query(out: &mut Out, q: &QuerySig, doc: &[String]) {
    let text = upper(&q.name);
    out.line(1, &format!("/// The run text of `{}`.", q.name));
    out.assign(
        1,
        &format!("pub const {text}: &str ="),
        &atom(format!("{:?}", q.run)),
    );
    out.blank();
    let mut sig = vec!["exec: &mut E".to_string()];
    let mut args = Vec::new();
    for p in &q.params {
        let (ty, expr) = param(p);
        sig.push(format!("{}: {ty}", ident(&p.name)));
        args.push(expr);
    }
    let doc: Vec<String> = if doc.is_empty() {
        vec![format!("Runs `{}`.", q.name)]
    } else {
        doc.to_vec()
    };
    let params = Expr::Array("[".into(), args);
    let err = "_rt::QueryError<E::Error>";
    let emit = |out: &mut Out, name: &str, doc: &[String], ret: String, call: Expr| {
        out.doc(1, doc);
        if sig.len() > 7 {
            out.line(1, "#[allow(clippy::too_many_arguments)]");
        }
        out.sig(1, &format!("pub fn {name}<E: _rt::Execute>"), &sig, &ret);
        out.assign(2, "let params =", &params);
        out.expr(2, "", &call, "");
        out.line(1, "}");
    };
    let base = vec![atom("exec"), atom(text.clone()), atom("&params")];
    match &q.rows {
        Rows::Entity(t) => {
            let e = camel(t);
            let mut entities = base.clone();
            entities.push(atom(format!("super::{e}::from_view")));
            emit(
                out,
                &ident(&q.name),
                &doc,
                format!("Result<Vec<super::{e}>, {err}>"),
                Expr::Call(
                    format!("_rt::query_entities::<super::{e}View<'static>, E, _>"),
                    entities,
                ),
            );
            out.blank();
            let views = [format!(
                "Runs `{}`, yielding read-only views instead of entities.",
                q.name
            )];
            emit(
                out,
                &format!("{}_views", q.name),
                &views,
                format!("Result<_rt::Rows<super::{e}View<'static>, E::Result>, {err}>"),
                Expr::Call("_rt::query_rows".into(), base),
            );
        }
        Rows::View => {
            let r = format!("{}Row", camel(&q.name));
            emit(
                out,
                &ident(&q.name),
                &doc,
                format!("Result<_rt::Rows<super::{r}<'static>, E::Result>, {err}>"),
                Expr::Call("_rt::query_rows".into(), base),
            );
        }
        Rows::None => {
            emit(
                out,
                &ident(&q.name),
                &doc,
                format!("Result<u64, {err}>"),
                Expr::Call("_rt::change".into(), base),
            );
        }
    }
}
