//! The C# emitter (ORM 6, JAM-963; wiki ORM-CSharp-Output). Generated code depends only on `src/Crossdock.Orm`,
//! named `_rt` (decision 1). It names every .NET type with `global::` and has no other `using` line, so no generated
//! name shadows a .NET type (decision 32).
//!
//! C# has no standard formatter the build could run, so the layout is fixed here: four-space indents, braces on their
//! own lines, one member per line, and a signature's parameters one per line when it would pass 120 characters.

use orm_compile::model::TableModel;
use orm_query::{Checked, ColumnSig, ParamSig, QuerySig, Rows, StatementKind};
use orm_runtime::Kind;
use orm_schema::Pos;
use orm_schema::ast::Decl;

use crate::Error;
use crate::names::Names;

/// The longest signature line before its parameters go one per line.
const LINE: usize = 120;

/// C#'s reserved keywords (C# language reference, "C# keywords"). Contextual keywords are valid identifiers.
const KEYWORDS: &[&str] = &[
    "abstract",
    "as",
    "base",
    "bool",
    "break",
    "byte",
    "case",
    "catch",
    "char",
    "checked",
    "class",
    "const",
    "continue",
    "decimal",
    "default",
    "delegate",
    "do",
    "double",
    "else",
    "enum",
    "event",
    "explicit",
    "extern",
    "false",
    "finally",
    "fixed",
    "float",
    "for",
    "foreach",
    "goto",
    "if",
    "implicit",
    "in",
    "int",
    "interface",
    "internal",
    "is",
    "lock",
    "long",
    "namespace",
    "new",
    "null",
    "object",
    "operator",
    "out",
    "override",
    "params",
    "private",
    "protected",
    "public",
    "readonly",
    "ref",
    "return",
    "sbyte",
    "sealed",
    "short",
    "sizeof",
    "stackalloc",
    "static",
    "string",
    "struct",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "uint",
    "ulong",
    "unchecked",
    "unsafe",
    "ushort",
    "using",
    "virtual",
    "void",
    "volatile",
    "while",
];

const LIST: &str = "global::System.Collections.Generic.List";
const SPAN: &str = "global::System.ReadOnlySpan<byte>";
const VALUE_TASK: &str = "global::System.Threading.Tasks.ValueTask";
const TOKEN: &str = "global::System.Threading.CancellationToken";

/// A snake_case schema name in PascalCase: `units_of_measure` → `UnitsOfMeasure`. PascalCase names are never
/// keywords: every C# keyword is lower case.
pub fn pascal(name: &str) -> String {
    let mut out = String::new();
    for part in name.split('_').filter(|p| !p.is_empty()) {
        let mut cs = part.chars();
        if let Some(c) = cs.next() {
            out.push(c.to_ascii_uppercase());
            out.extend(cs);
        }
    }
    out
}

/// A snake_case schema name in camelCase, for parameters: `brand_id` → `brandId`; a keyword gets `@` (`@class`).
pub fn camel(name: &str) -> String {
    let p = pascal(name);
    let mut cs = p.chars();
    let out = match cs.next() {
        Some(c) => c.to_ascii_lowercase().to_string() + cs.as_str(),
        None => p,
    };
    if KEYWORDS.contains(&out.as_str()) {
        format!("@{out}")
    } else {
        out
    }
}

/// Whether `ns` is a dotted C# namespace name: identifiers of ASCII letters, digits and `_`, none a keyword.
fn valid_namespace(ns: &str) -> bool {
    !ns.is_empty()
        && ns.split('.').all(|part| {
            let mut cs = part.chars();
            matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
                && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !KEYWORDS.contains(&part)
        })
}

/// A C# string literal holding `s`.
fn literal(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20
                || c == '\u{7f}'
                || c == '\u{2028}'
                || c == '\u{2029}'
                || c == '\u{85}' =>
            {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Text for an XML doc comment.
fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// How a kind's view getter lends its value.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lend {
    /// A value type, returned by copy; `T?` when nullable.
    Value,
    /// UTF-8 bytes in place, plus `<Name>String()`.
    Text,
    /// Bytes in place.
    Bytes,
    /// Decoded into `_rt.Hierarchy`, plus `<Name>Bytes`.
    Hierarchy,
    /// `_rt.GraphElementRef` in place.
    Element,
}

/// A kind's C# side.
struct CsType {
    /// The entity property and parameter type, before `?`.
    owned: &'static str,
    lend: Lend,
    /// The `OrmParam` factory and the `OrmKind` member.
    name: &'static str,
}

fn cs(kind: &Kind) -> CsType {
    let (owned, lend, name): (&'static str, Lend, &'static str) = match kind {
        Kind::Boolean => ("bool", Lend::Value, "Boolean"),
        Kind::Int8 => ("sbyte", Lend::Value, "Int8"),
        Kind::Int16 => ("short", Lend::Value, "Int16"),
        Kind::Int32 => ("int", Lend::Value, "Int32"),
        Kind::Int64 => ("long", Lend::Value, "Int64"),
        Kind::Int128 => ("global::System.Int128", Lend::Value, "Int128"),
        Kind::Int256 => ("_rt.Int256", Lend::Value, "Int256"),
        Kind::UInt8 => ("byte", Lend::Value, "UInt8"),
        Kind::UInt16 => ("ushort", Lend::Value, "UInt16"),
        Kind::UInt32 => ("uint", Lend::Value, "UInt32"),
        Kind::UInt64 => ("ulong", Lend::Value, "UInt64"),
        Kind::UInt128 => ("global::System.UInt128", Lend::Value, "UInt128"),
        Kind::UInt256 => ("_rt.UInt256", Lend::Value, "UInt256"),
        Kind::Decimal { .. } => ("_rt.Decimal128", Lend::Value, "Decimal"),
        Kind::Float16 => ("global::System.Half", Lend::Value, "Float16"),
        Kind::Float32 => ("float", Lend::Value, "Float32"),
        Kind::Float64 => ("double", Lend::Value, "Float64"),
        Kind::Float128 => ("_rt.Float128", Lend::Value, "Float128"),
        Kind::Float256 => ("_rt.Float256", Lend::Value, "Float256"),
        Kind::Text => ("string", Lend::Text, "Text"),
        Kind::Binary => ("byte[]", Lend::Bytes, "Binary"),
        Kind::Date => ("global::System.DateOnly", Lend::Value, "Date"),
        Kind::Time => ("global::System.TimeOnly", Lend::Value, "Time"),
        Kind::TimeTz => ("_rt.TimeTz", Lend::Value, "TimeTz"),
        Kind::Timestamp => ("global::System.DateTime", Lend::Value, "Timestamp"),
        Kind::TimestampTz => ("global::System.DateTimeOffset", Lend::Value, "TimestampTz"),
        Kind::IntervalYm => ("_rt.IntervalYm", Lend::Value, "IntervalYm"),
        Kind::IntervalDs => ("global::System.TimeSpan", Lend::Value, "IntervalDs"),
        Kind::Uuid => ("global::System.Guid", Lend::Value, "Uuid"),
        Kind::Json => ("string", Lend::Text, "Json"),
        Kind::Document => ("byte[]", Lend::Bytes, "Document"),
        Kind::Hierarchy => ("_rt.Hierarchy", Lend::Hierarchy, "Hierarchy"),
        Kind::Node => ("_rt.GraphElement", Lend::Element, "Node"),
        Kind::Edge => ("_rt.GraphElement", Lend::Element, "Edge"),
    };
    CsType { owned, lend, name }
}

/// The `_rt.ColumnKind` expression of `kind`.
fn kind_expr(kind: &Kind) -> String {
    match kind {
        Kind::Decimal { precision, scale } => {
            format!("new _rt.ColumnKind(_rt.OrmKind.Decimal, {precision}, {scale})")
        }
        k => format!("new _rt.ColumnKind(_rt.OrmKind.{})", cs(k).name),
    }
}

/// A column of a table or of a query's result.
struct Col {
    name: String,
    /// The PascalCase property or getter name.
    prop: String,
    kind: Kind,
    nullable: bool,
}

impl Col {
    fn ty(&self) -> CsType {
        cs(&self.kind)
    }

    /// The entity property type: `T`, or `T?` when nullable.
    fn owned(&self) -> String {
        let t = self.ty().owned;
        if self.nullable {
            format!("{t}?")
        } else {
            t.to_string()
        }
    }

    /// Whether the view has an `<Name>IsNull` property: a nullable column with a getter that returns a ref struct
    /// (decision 30).
    fn has_is_null(&self) -> bool {
        self.nullable && self.ty().lend != Lend::Value
    }
}

fn kind_of(ty: &crossdb_types::ty::Type, pos: Pos, what: &str) -> Result<Kind, Error> {
    Kind::of(ty).ok_or_else(|| {
        Error::csharp_name(
            pos,
            format!(
                "{what} has type {}, which generated C# can't hold",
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
                prop: pascal(&c.name),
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

/// A view query's result columns: each named, each name distinct.
fn result_cols(q: &QuerySig) -> Result<Vec<Col>, Error> {
    let mut names = Names::csharp(format!("the row type of query {}", q.name));
    let mut out = Vec::new();
    for (i, c) in q.columns.iter().enumerate() {
        let ColumnSig {
            name, ty, nullable, ..
        } = c;
        let Some(name) = name else {
            return Err(Error::csharp_name(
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
            prop: pascal(name),
            kind: kind_of(
                ty,
                q.pos,
                &format!("result column {name} of query {}", q.name),
            )?,
            nullable: *nullable,
        });
    }
    Ok(out)
}

/// The members of a view type: its own name, its fixed members, and each column's getters.
fn check_view_names(
    ty: &str,
    what: &str,
    entity: bool,
    cols: &[Col],
    pos: Pos,
) -> Result<(), Error> {
    let mut names = Names::csharp(what.to_string());
    names.claim(ty, "the type's own name", pos)?;
    names.claim("Columns", "the property Columns", pos)?;
    names.claim("Create", "the method Create", pos)?;
    if entity {
        names.claim("ToEntity", "the method ToEntity", pos)?;
    }
    for c in cols {
        names.claim(&c.prop, &format!("the getter of column {}", c.name), pos)?;
        match c.ty().lend {
            Lend::Text => names.claim(
                &format!("{}String", c.prop),
                &format!("the string method of column {}", c.name),
                pos,
            )?,
            Lend::Hierarchy => names.claim(
                &format!("{}Bytes", c.prop),
                &format!("the bytes getter of column {}", c.name),
                pos,
            )?,
            _ => {}
        }
        if c.has_is_null() {
            names.claim(
                &format!("{}IsNull", c.prop),
                &format!("the IsNull property of column {}", c.name),
                pos,
            )?;
        }
    }
    Ok(())
}

/// The dirty-bit words an entity keeps: those holding at least one non-key column (a word with none would never be
/// written).
fn dirty_words(t: &TableModel, cols: &[Col]) -> Vec<usize> {
    let mut words: Vec<usize> = (0..cols.len())
        .filter(|i| !t.primary_key.contains(i))
        .map(|i| i / 64)
        .collect();
    words.dedup();
    words
}

fn check_entity_names(t: &TableModel, cols: &[Col]) -> Result<(), Error> {
    let e = pascal(&t.name);
    let mut names = Names::csharp(format!("the entity of table {}", t.name));
    names.claim(&e, "the type's own name", t.pos)?;
    for fixed in ["State", "IsChanged", "Changed", "FromView", "Originals"] {
        names.claim(fixed, &format!("the member {fixed}"), t.pos)?;
    }
    for field in ["_rt", "_state", "_originals"] {
        names.claim(field, &format!("the name {field}"), t.pos)?;
    }
    for w in dirty_words(t, cols) {
        names.claim(&format!("_dirty{w}"), "a dirty-bit field", t.pos)?;
    }
    for (i, c) in cols.iter().enumerate() {
        names.claim(
            &c.prop,
            &format!("the property of column {}", c.name),
            t.pos,
        )?;
        names.claim(
            &format!("_{}", c.name),
            &format!("the field of column {}", c.name),
            t.pos,
        )?;
        if !t.primary_key.contains(&i) {
            names.claim(
                &format!("Original{}", c.prop),
                &format!("the original getter of column {}", c.name),
                t.pos,
            )?;
        }
    }
    let mut members = Names::csharp(format!("the column enum of table {}", t.name));
    members.claim(&format!("{e}Column"), "the type's own name", t.pos)?;
    for c in cols {
        members.claim(&c.prop, &format!("column {}", c.name), t.pos)?;
    }
    let mut handles = Names::csharp(format!("the handles of table {}", t.name));
    handles.claim(&format!("{e}Table"), "the type's own name", t.pos)?;
    handles.claim("Table", "the table handle", t.pos)?;
    for c in cols {
        handles.claim(&c.prop, &format!("the handle of column {}", c.name), t.pos)?;
    }
    for fk in &t.foreign_keys {
        handles.claim(
            &pascal(&fk.name),
            &format!("the handle of foreign key {}", fk.name),
            t.pos,
        )?;
    }
    Ok(())
}

/// The generated file, built line by line.
struct Out {
    text: String,
}

impl Out {
    fn line(&mut self, depth: usize, s: &str) {
        if !s.is_empty() {
            self.text.push_str(&"    ".repeat(depth));
            self.text.push_str(s);
        }
        self.text.push('\n');
    }

    fn blank(&mut self) {
        self.text.push('\n');
    }

    /// A one-line `<summary>`, or a multi-line one for several lines. `lines` are already XML.
    fn summary(&mut self, depth: usize, lines: &[String]) {
        if let [one] = lines {
            self.line(depth, &format!("/// <summary>{one}</summary>"));
            return;
        }
        self.line(depth, "/// <summary>");
        for l in lines {
            if l.is_empty() {
                self.line(depth, "///");
            } else {
                self.line(depth, &format!("/// {l}"));
            }
        }
        self.line(depth, "/// </summary>");
    }

    /// `head(params)` then `tail`, on one line when it fits in [`LINE`], else one parameter per line.
    fn sig(&mut self, depth: usize, head: &str, params: &[String], tail: &str) {
        let one = format!("{head}({}){tail}", params.join(", "));
        if depth * 4 + one.chars().count() <= LINE || params.is_empty() {
            self.line(depth, &one);
            return;
        }
        self.line(depth, &format!("{head}("));
        for (i, p) in params.iter().enumerate() {
            let end = if i + 1 == params.len() {
                format!("){tail}")
            } else {
                ",".to_string()
            };
            self.line(depth + 1, &format!("{p}{end}"));
        }
    }
}

/// The doc lines of each declared query, by name.
fn query_doc(checked: &Checked, name: &str) -> Vec<String> {
    checked
        .schema
        .decls
        .iter()
        .find_map(|d| match d {
            Decl::Query(q) if q.name.text == name => Some(q.lead.doc.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// Generates the C# for a checked schema file, in namespace `namespace`.
pub fn generate(checked: &Checked, namespace: &str) -> Result<String, Error> {
    let start = Pos::new(1, 1);
    if !valid_namespace(namespace) {
        return Err(Error::csharp_name(
            start,
            format!("`{namespace}` is not a C# namespace name"),
        ));
    }
    let model = &checked.model;
    let queries_class = format!("{}Queries", pascal(&model.schema));
    let mut top = Names::csharp(format!("namespace {namespace}"));
    // Claimed first, so a clash is located at the table or query that makes it.
    top.claim(&queries_class, "the queries class", start)?;
    let mut tables = Vec::new();
    for t in &model.tables {
        let cols = table_cols(t)?;
        let e = pascal(&t.name);
        let n = &t.name;
        top.claim(&e, &format!("the entity of table {n}"), t.pos)?;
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
        top.claim(
            &format!("{e}Table"),
            &format!("the handles of table {n}"),
            t.pos,
        )?;
        check_entity_names(t, &cols)?;
        check_view_names(
            &format!("{e}View"),
            &format!("the view of table {n}"),
            true,
            &cols,
            t.pos,
        )?;
        tables.push((t, cols));
    }
    let mut queries = Vec::new();
    let mut members = Names::csharp(format!("the class {queries_class}"));
    members.claim(&queries_class, "the type's own name", start)?;
    for q in checked.signatures.queries() {
        let p = pascal(&q.name);
        let rows = match (&q.statement, &q.rows) {
            (StatementKind::Query, Rows::View) => {
                let cols = result_cols(q)?;
                let row = format!("{p}Row");
                let what = format!("the row type of query {}", q.name);
                top.claim(&row, &what, q.pos)?;
                check_view_names(&row, &what, false, &cols, q.pos)?;
                Some(cols)
            }
            _ => None,
        };
        members.claim(
            &format!("{p}Text"),
            &format!("the run text of query {}", q.name),
            q.pos,
        )?;
        members.claim(
            &format!("{p}Async"),
            &format!("the method of query {}", q.name),
            q.pos,
        )?;
        if matches!(q.rows, Rows::Entity(_)) {
            let what = format!("the views method of query {}", q.name);
            members.claim(&format!("{p}ViewsAsync"), &what, q.pos)?;
        }
        let mut params = Names::csharp(format!("the parameters of query {}", q.name));
        params.claim("exec", "the executor parameter", q.pos)?;
        params.claim("ct", "the cancellation token parameter", q.pos)?;
        for prm in &q.params {
            params.claim(&camel(&prm.name), &format!("parameter {}", prm.name), q.pos)?;
        }
        queries.push((q, rows));
    }

    let mut out = Out {
        text: String::new(),
    };
    out.line(0, "// <auto-generated>");
    out.line(
        0,
        &format!(
            "// Generated by orm-codegen (ORM 6, JAM-963) from schema `{}`. Do not edit: change the schema file.",
            model.schema
        ),
    );
    out.line(0, "// </auto-generated>");
    out.blank();
    out.line(0, "#nullable enable");
    out.blank();
    out.line(0, &format!("namespace {namespace};"));
    out.blank();
    out.line(0, "using _rt = global::Crossdock.Orm;");
    for (t, cols) in &tables {
        out.blank();
        entity(&mut out, t, cols);
        out.blank();
        column_enum(&mut out, t, cols);
        out.blank();
        let e = pascal(&t.name);
        let doc = format!(
            "A read-only row of <c>{}</c>, read in place from a batch.",
            xml(&t.name)
        );
        view(
            &mut out,
            namespace,
            &doc,
            &format!("{e}View"),
            Some(&e),
            cols,
        );
        out.blank();
        handles(&mut out, t, cols);
    }
    for (q, rows) in &queries {
        if let Some(cols) = rows {
            out.blank();
            let doc = format!(
                "A row of query <c>{}</c>, read in place from a batch.",
                xml(&q.name)
            );
            view(
                &mut out,
                namespace,
                &doc,
                &format!("{}Row", pascal(&q.name)),
                None,
                cols,
            );
        }
    }
    out.blank();
    out.summary(
        0,
        &[
            "The declared queries, as typed methods over an <see cref=\"_rt.IOrmExecutor\"/>."
                .to_string(),
        ],
    );
    out.line(0, &format!("public static class {queries_class}"));
    out.line(0, "{");
    for (i, (q, _)) in queries.iter().enumerate() {
        if i > 0 {
            out.blank();
        }
        query(&mut out, q, &query_doc(checked, &q.name));
    }
    out.line(0, "}");
    Ok(out.text)
}

/// The doc lines of a table's entity: its `///` text, or a default.
fn table_doc(t: &TableModel) -> Vec<String> {
    if t.doc.is_empty() {
        vec![format!("A row of <c>{}</c>.", xml(&t.name))]
    } else {
        t.doc.lines().map(xml).collect()
    }
}

fn entity(out: &mut Out, t: &TableModel, cols: &[Col]) {
    let e = pascal(&t.name);
    let is_key = |i: usize| t.primary_key.contains(&i);
    let words = dirty_words(t, cols);
    let tracked = !words.is_empty();
    out.summary(0, &table_doc(t));
    out.line(0, &format!("public sealed partial class {e}"));
    out.line(0, "{");
    for (i, c) in cols.iter().enumerate() {
        let ro = if is_key(i) { "readonly " } else { "" };
        out.line(1, &format!("private {ro}{} _{};", c.owned(), c.name));
    }
    out.line(1, "private _rt.EntityState _state;");
    for w in &words {
        out.line(1, &format!("private ulong _dirty{w};"));
    }
    if tracked {
        out.line(1, "private Originals? _originals;");
    }
    out.blank();

    out.summary(1, &["A new row, to be inserted whole.".to_string()]);
    let params: Vec<String> = cols
        .iter()
        .map(|c| format!("{} {}", c.owned(), camel(&c.name)))
        .collect();
    out.sig(1, &format!("public {e}"), &params, "");
    out.line(1, "{");
    for c in cols {
        out.line(2, &format!("_{} = {};", c.name, camel(&c.name)));
    }
    out.line(2, "_state = _rt.EntityState.New;");
    out.line(1, "}");
    out.blank();

    out.summary(
        1,
        &["A loaded row, from a view. Its setters record changes.".to_string()],
    );
    out.line(1, &format!("public static {e} FromView({e}View view)"));
    out.line(1, "{");
    let args: Vec<String> = cols.iter().map(own_from_view).collect();
    out.sig(2, &format!("var entity = new {e}"), &args, ";");
    out.line(2, "entity._state = _rt.EntityState.Loaded;");
    out.line(2, "return entity;");
    out.line(1, "}");
    out.blank();

    out.summary(1, &["Whether the row is new or was loaded.".to_string()]);
    out.line(1, "public _rt.EntityState State => _state;");
    out.blank();

    out.summary(
        1,
        &["Whether a loaded row's column differs from its loaded value.".to_string()],
    );
    out.line(1, &format!("public bool IsChanged({e}Column column)"));
    out.line(1, "{");
    match words.as_slice() {
        [] => out.line(2, "return false;"),
        [0] if cols.len() <= 64 => out.line(2, "return ((_dirty0 >> (int)column) & 1) != 0;"),
        _ => {
            out.line(2, "return ((int)column >> 6) switch");
            out.line(2, "{");
            for w in &words {
                out.line(
                    3,
                    &format!("{w} => ((_dirty{w} >> ((int)column & 63)) & 1) != 0,"),
                );
            }
            out.line(3, "_ => false,");
            out.line(2, "};");
        }
    }
    out.line(1, "}");
    out.blank();

    out.summary(
        1,
        &["A loaded row's changed columns, in schema order.".to_string()],
    );
    out.line(1, &format!("public {LIST}<{e}Column> Changed()"));
    out.line(1, "{");
    out.line(2, &format!("var changed = new {LIST}<{e}Column>();"));
    if tracked {
        out.line(2, &format!("var bits = new {LIST}<int>();"));
        for w in &words {
            out.line(2, &format!("_rt.Track.Bits(_dirty{w}, {}, bits);", w * 64));
        }
        out.line(2, "foreach (var bit in bits)");
        out.line(2, "{");
        out.line(3, &format!("changed.Add(({e}Column)bit);"));
        out.line(2, "}");
    }
    out.line(2, "return changed;");
    out.line(1, "}");

    let all_clear = words
        .iter()
        .map(|w| format!("_dirty{w} == 0"))
        .collect::<Vec<_>>()
        .join(" && ");
    for (i, c) in cols.iter().enumerate() {
        out.blank();
        if is_key(i) {
            out.summary(1, &[format!("The key column <c>{}</c>.", xml(&c.name))]);
            out.line(
                1,
                &format!("public {} {} => _{};", c.owned(), c.prop, c.name),
            );
            continue;
        }
        out.summary(
            1,
            &[format!(
                "The column <c>{}</c>. On a loaded row, setting it records the change.",
                xml(&c.name)
            )],
        );
        out.line(1, &format!("public {} {}", c.owned(), c.prop));
        out.line(1, "{");
        out.line(2, &format!("get => _{};", c.name));
        out.line(2, "set");
        out.line(2, "{");
        out.line(3, "if (_state == _rt.EntityState.Loaded)");
        out.line(3, "{");
        out.line(4, "_originals ??= new Originals();");
        out.line(
            4,
            &format!(
                "_rt.Track.Change(ref _dirty{}, {}, ref _originals.{}, _{}, value);",
                i / 64,
                i % 64,
                c.prop,
                c.name
            ),
        );
        out.line(4, &format!("if ({all_clear})"));
        out.line(4, "{");
        out.line(5, "_originals = null;");
        out.line(4, "}");
        out.line(3, "}");
        out.line(3, &format!("_{} = value;", c.name));
        out.line(2, "}");
        out.line(1, "}");
        out.blank();
        out.summary(
            1,
            &[format!(
                "<c>{}</c> as loaded, when it has changed since; no value when it hasn't.",
                xml(&c.name)
            )],
        );
        out.line(
            1,
            &format!(
                "public _rt.Original<{}> Original{} => _originals is null ? default : _originals.{};",
                c.owned(),
                c.prop,
                c.prop
            ),
        );
    }
    if tracked {
        out.blank();
        out.line(1, "private sealed class Originals");
        out.line(1, "{");
        for (i, c) in cols.iter().enumerate() {
            if !is_key(i) {
                out.line(
                    2,
                    &format!("public _rt.Original<{}> {};", c.owned(), c.prop),
                );
            }
        }
        out.line(1, "}");
    }
    out.line(0, "}");
}

/// The constructor argument that makes a column's owned value from `view`.
fn own_from_view(c: &Col) -> String {
    let get = format!("view.{}", c.prop);
    match (c.ty().lend, c.nullable) {
        (Lend::Value | Lend::Hierarchy, _) => get,
        (Lend::Text, _) => format!("view.{}String()", c.prop),
        (Lend::Bytes, false) => format!("{get}.ToArray()"),
        (Lend::Bytes, true) => format!("view.{}IsNull ? null : {get}.ToArray()", c.prop),
        (Lend::Element, false) => format!("{get}.ToElement()"),
        (Lend::Element, true) => format!("view.{}IsNull ? null : {get}.ToElement()", c.prop),
    }
}

fn column_enum(out: &mut Out, t: &TableModel, cols: &[Col]) {
    let e = pascal(&t.name);
    out.summary(
        0,
        &[format!(
            "The columns of <c>{}</c>, in schema order.",
            xml(&t.name)
        )],
    );
    out.line(0, &format!("public enum {e}Column"));
    out.line(0, "{");
    for c in cols {
        out.summary(1, &[format!("The column <c>{}</c>.", xml(&c.name))]);
        out.line(1, &format!("{},", c.prop));
    }
    out.line(0, "}");
}

/// A view over a batch row: a table's view (with `entity`) or a query's row type.
fn view(out: &mut Out, namespace: &str, doc: &str, name: &str, entity: Option<&str>, cols: &[Col]) {
    out.summary(0, &[doc.to_string()]);
    let iface = match entity {
        Some(e) => format!("_rt.IEntityRow<{name}, {e}>"),
        None => format!("_rt.IRowKind<{name}>"),
    };
    out.line(0, &format!("public readonly ref struct {name} : {iface}"));
    out.line(0, "{");
    out.line(1, "private static readonly _rt.ColumnKind[] _kinds =");
    out.line(1, "[");
    for c in cols {
        out.line(2, &format!("{},", kind_expr(&c.kind)));
    }
    out.line(1, "];");
    out.blank();
    out.line(1, "private readonly _rt.BatchReader _batch;");
    out.line(1, "private readonly int _row;");
    out.blank();
    out.line(
        1,
        &format!("private {name}(_rt.BatchReader batch, int row)"),
    );
    out.line(1, "{");
    out.line(2, "_batch = batch;");
    out.line(2, "_row = row;");
    out.line(1, "}");
    out.blank();
    out.summary(1, &["The kinds of the columns, in order.".to_string()]);
    out.line(
        1,
        "public static global::System.ReadOnlySpan<_rt.ColumnKind> Columns => _kinds;",
    );
    out.blank();
    out.summary(
        1,
        &["The view of row <paramref name=\"row\"/> of <paramref name=\"batch\"/>.".to_string()],
    );
    out.line(
        1,
        &format!("public static {name} Create(_rt.BatchReader batch, int row) => new(batch, row);"),
    );
    if let Some(e) = entity {
        out.blank();
        out.summary(1, &["A loaded entity with the row's values.".to_string()]);
        out.line(
            1,
            &format!(
                "public static {e} ToEntity({name} row) => global::{namespace}.{e}.FromView(row);"
            ),
        );
    }
    for (i, c) in cols.iter().enumerate() {
        out.blank();
        getters(out, i, c);
    }
    out.line(0, "}");
}

/// A column's getters in a view.
fn getters(out: &mut Out, i: usize, c: &Col) {
    let ty = c.ty();
    let n = xml(&c.name);
    let null = format!("_batch.IsNull({i}, _row)");
    let p = &c.prop;
    if c.has_is_null() {
        out.summary(1, &[format!("Whether <c>{n}</c> is NULL.")]);
        out.line(1, &format!("public bool {p}IsNull => {null};"));
        out.blank();
    }
    // A getter returning a ref struct shows NULL as its default (decision 30); a value type as `T?`.
    let read = |expr: String, value: bool| -> String {
        match (c.nullable, value) {
            (false, _) => expr,
            (true, true) => format!("{null} ? null : {expr}"),
            (true, false) => format!("{null} ? default : {expr}"),
        }
    };
    let opt = if c.nullable { "?" } else { "" };
    match ty.lend {
        Lend::Value => {
            let expr = match c.kind {
                Kind::Decimal { scale, .. } => format!("_batch.Decimal({i}, _row, {scale})"),
                _ => format!("_batch.{}({i}, _row)", ty.name),
            };
            out.summary(1, &[format!("The column <c>{n}</c>.")]);
            out.line(
                1,
                &format!("public {}{opt} {p} => {};", ty.owned, read(expr, true)),
            );
        }
        Lend::Text => {
            out.summary(
                1,
                &[format!(
                    "The column <c>{n}</c>, as its UTF-8 bytes in place."
                )],
            );
            out.line(
                1,
                &format!(
                    "public {SPAN} {p} => {};",
                    read(format!("_batch.Bytes({i}, _row)"), false)
                ),
            );
            out.blank();
            out.summary(
                1,
                &[format!("The column <c>{n}</c>, decoded into a new string.")],
            );
            out.line(
                1,
                &format!(
                    "public string{opt} {p}String() => {};",
                    read(format!("_batch.String({i}, _row)"), true)
                ),
            );
        }
        Lend::Bytes => {
            out.summary(1, &[format!("The column <c>{n}</c>, its bytes in place.")]);
            out.line(
                1,
                &format!(
                    "public {SPAN} {p} => {};",
                    read(format!("_batch.Bytes({i}, _row)"), false)
                ),
            );
        }
        Lend::Hierarchy => {
            out.summary(1, &[format!("The column <c>{n}</c>, decoded.")]);
            out.line(
                1,
                &format!(
                    "public _rt.Hierarchy{opt} {p} => {};",
                    read(format!("_batch.Hierarchy({i}, _row)"), true)
                ),
            );
            out.blank();
            out.summary(
                1,
                &[format!(
                    "The column <c>{n}</c>, as its stored bytes in place, not decoded."
                )],
            );
            out.line(
                1,
                &format!(
                    "public {SPAN} {p}Bytes => {};",
                    read(format!("_batch.Bytes({i}, _row)"), false)
                ),
            );
        }
        Lend::Element => {
            out.summary(1, &[format!("The column <c>{n}</c>, in place.")]);
            out.line(
                1,
                &format!(
                    "public _rt.GraphElementRef {p} => {};",
                    read(format!("_batch.Element({i}, _row)"), false)
                ),
            );
        }
    }
}

/// A table's typed handles (decision 24).
fn handles(out: &mut Out, t: &TableModel, cols: &[Col]) {
    let e = pascal(&t.name);
    let n = literal(&t.name);
    out.summary(
        0,
        &[format!(
            "Typed handles to <c>{}</c>'s table, columns and foreign keys.",
            xml(&t.name)
        )],
    );
    out.line(0, &format!("public static class {e}Table"));
    out.line(0, "{");
    out.summary(1, &["The table.".to_string()]);
    out.line(
        1,
        &format!("public static readonly _rt.Table<{e}> Table = new({n});"),
    );
    for (i, c) in cols.iter().enumerate() {
        out.blank();
        out.summary(1, &[format!("The column <c>{}</c>.", xml(&c.name))]);
        out.line(
            1,
            &format!(
                "public static readonly _rt.Column<{e}, {}> {} =",
                c.owned(),
                c.prop
            ),
        );
        out.line(
            2,
            &format!(
                "new({n}, {}, {i}, {}, {});",
                literal(&c.name),
                kind_expr(&c.kind),
                c.nullable
            ),
        );
    }
    for fk in &t.foreign_keys {
        out.blank();
        out.summary(1, &[format!("The foreign key <c>{}</c>.", xml(&fk.name))]);
        out.line(
            1,
            &format!(
                "public static readonly _rt.ForeignKey<{e}, {}> {} =",
                pascal(&fk.table),
                pascal(&fk.name)
            ),
        );
        out.line(
            2,
            &format!("new({}, {n}, {});", literal(&fk.name), literal(&fk.table)),
        );
    }
    out.line(0, "}");
}

/// A parameter's C# type and its `OrmParam` expression.
fn param(p: &ParamSig) -> (String, String) {
    let kind = Kind::of(&p.ty).expect("orm-query checked the parameter type");
    let t = cs(&kind);
    let ty = if p.nullable {
        format!("{}?", t.owned)
    } else {
        t.owned.to_string()
    };
    let expr = format!("_rt.OrmParam.{}({})", t.name, camel(&p.name));
    (ty, expr)
}

fn query(out: &mut Out, q: &QuerySig, doc: &[String]) {
    let p = pascal(&q.name);
    let text = format!("{p}Text");
    out.summary(1, &[format!("The run text of <c>{}</c>.", xml(&q.name))]);
    out.line(
        1,
        &format!("public const string {text} = {};", literal(&q.run)),
    );
    out.blank();
    let mut sig = vec!["_rt.IOrmExecutor exec".to_string()];
    let mut sets = Vec::new();
    for (i, prm) in q.params.iter().enumerate() {
        let (ty, expr) = param(prm);
        sig.push(format!("{ty} {}", camel(&prm.name)));
        sets.push(format!("_p[{i}] = {expr};"));
    }
    sig.push(format!("{TOKEN} ct = default"));
    let doc: Vec<String> = if doc.is_empty() {
        vec![format!("Runs <c>{}</c>.", xml(&q.name))]
    } else {
        doc.iter().map(|d| xml(d)).collect()
    };
    let count = q.params.len();
    let emit = |out: &mut Out, name: &str, doc: &[String], ret: String, call: String| {
        out.summary(1, doc);
        out.sig(
            1,
            &format!("public static {VALUE_TASK}<{ret}> {name}"),
            &sig,
            "",
        );
        out.line(1, "{");
        out.line(2, &format!("var _p = _rt.OrmParam.Rent({count});"));
        for s in &sets {
            out.line(2, s);
        }
        out.line(2, &format!("return {call}(exec, {text}, _p, {count}, ct);"));
        out.line(1, "}");
    };
    match &q.rows {
        Rows::Entity(t) => {
            let e = pascal(t);
            emit(
                out,
                &format!("{p}Async"),
                &doc,
                format!("{LIST}<{e}>"),
                format!("_rt.Query.EntitiesAsync<{e}View, {e}>"),
            );
            out.blank();
            let views = [format!(
                "Runs <c>{}</c>, yielding read-only views instead of entities.",
                xml(&q.name)
            )];
            emit(
                out,
                &format!("{p}ViewsAsync"),
                &views,
                format!("_rt.Rows<{e}View>"),
                format!("_rt.Query.RowsAsync<{e}View>"),
            );
        }
        Rows::View => {
            let r = format!("{p}Row");
            emit(
                out,
                &format!("{p}Async"),
                &doc,
                format!("_rt.Rows<{r}>"),
                format!("_rt.Query.RowsAsync<{r}>"),
            );
        }
        Rows::None => {
            emit(
                out,
                &format!("{p}Async"),
                &doc,
                "long".to_string(),
                "_rt.Query.ChangeAsync".to_string(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(pascal("units_of_measure"), "UnitsOfMeasure");
        assert_eq!(camel("brand_id"), "brandId");
        assert_eq!(camel("class"), "@class");
        assert_eq!(camel("event"), "@event");
        assert_eq!(camel("value"), "value");
        assert!(valid_namespace("Crossdock.Pim.Orm"));
        assert!(!valid_namespace("Crossdock..Orm"));
        assert!(!valid_namespace("Crossdock.class"));
        assert!(!valid_namespace("1a"));
        assert_eq!(literal("a\"b\\c\nd\u{1}"), "\"a\\\"b\\\\c\\nd\\u0001\"");
        assert_eq!(xml("a < b & c"), "a &lt; b &amp; c");
    }
}
