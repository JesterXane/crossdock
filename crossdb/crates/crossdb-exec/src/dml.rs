//! Data changes (DB 42 decisions 8, 9 and 18 to 20): what a table's definition adds to the rows a statement writes.
//!
//! [`TableRules`] compiles a table's `DEFAULT`, `GENERATED ALWAYS AS (…)` and `CHECK` texts once per statement
//! (decision 18): they are bound as the select list of `SELECT … FROM <table>` by DB 36's binder, lowered by DB 37
//! and compiled by the expression compiler over the table's row, column by column in table order. It completes
//! each new row (identity values, defaults, generated columns; decision 19) and checks it (`NOT NULL`, `CHECK`,
//! and a column's `JSON SCHEMA`, DB 18 decision 227); the [`crate::source::TableSink`] checks the keys.

use std::sync::Arc;

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::script::bind_script;
use crossdb_catalog::{Generated, JsonSchema, MemoryCatalog, Table};
use crossdb_ir::op::{Op, QName};
use crossdb_ir::{ColId, Ir};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::error::{ExecError, Result};
use crate::eval::cast::cast;
use crate::eval::expr::{self, Env, Program};
use crate::jsonschema::{Schema, registry_of};
use crate::pipeline::{Part, Rows};
use crate::source::{Row, TableSink};
use crate::vector::BatchBuilder;

/// One compiled text: a column of the row as it is, or an expression over the row.
enum Calc {
    Col(usize),
    Expr(Program),
}

impl Calc {
    fn eval(&self, row: &Row, env: &Env) -> Result<Option<Value>> {
        match self {
            Calc::Col(p) => Ok(row[*p].clone()),
            Calc::Expr(p) => p.eval(row, env),
        }
    }

    fn ty<'a>(&'a self, types: &'a [Type]) -> &'a Type {
        match self {
            Calc::Col(p) => &types[*p],
            Calc::Expr(p) => p.ty(),
        }
    }
}

/// How one column gets its value when a statement doesn't give one, and whether it may be given one.
enum Fill {
    /// `NULL`, unless the statement gives a value.
    Null,
    Default(Calc),
    /// An identity column; `GENERATED ALWAYS` refuses a given value.
    Identity {
        always: bool,
    },
    /// A generated column: always computed, never given.
    Generated(Calc),
}

/// A table's rules, compiled for one statement.
pub struct TableRules {
    table: QName,
    def: Table,
    types: Vec<Type>,
    fills: Vec<Fill>,
    checks: Vec<(String, Calc)>,
    /// Each column with a `JSON SCHEMA`: its position and the compiled schema.
    json: Vec<(usize, Schema)>,
}

impl TableRules {
    /// Compiles the definition's `DEFAULT`, `GENERATED` and `CHECK` texts, and its columns' JSON Schemas, found
    /// among `schemas` (the registered ones).
    pub fn compile(table: &QName, def: &Table, schemas: &[Arc<JsonSchema>]) -> Result<TableRules> {
        enum What {
            Default(usize),
            Generated(usize),
            Check(usize),
        }
        let mut texts = Vec::new();
        for (i, c) in def.columns.iter().enumerate() {
            match (&c.generated, &c.default) {
                (Generated::Expression { text }, _) => {
                    texts.push((text.clone(), What::Generated(i)))
                }
                (Generated::No, Some(d)) => texts.push((d.clone(), What::Default(i))),
                _ => {}
            }
        }
        for (i, ch) in def.checks.iter().enumerate() {
            texts.push((ch.text.clone(), What::Check(i)));
        }
        let types: Vec<Type> = def.columns.iter().map(|c| c.ty.clone()).collect();
        let mut fills: Vec<Fill> = def
            .columns
            .iter()
            .map(|c| match c.generated {
                Generated::Identity { always } => Fill::Identity { always },
                _ => Fill::Null,
            })
            .collect();
        let mut checks = Vec::new();
        if !texts.is_empty() {
            let list: Vec<&str> = texts.iter().map(|(t, _)| t.as_str()).collect();
            let (calcs, _) = compile_list(def, &list)?;
            for ((_, what), calc) in texts.into_iter().zip(calcs) {
                match what {
                    What::Default(i) => fills[i] = Fill::Default(calc),
                    What::Generated(i) => fills[i] = Fill::Generated(calc),
                    What::Check(i) => {
                        let ch = &def.checks[i];
                        let name = match &ch.name {
                            Some(n) => format!("CHECK constraint {n} of {}", def.name.last()),
                            None => format!("CHECK ({}) of {}", ch.text, def.name.last()),
                        };
                        checks.push((name, calc));
                    }
                }
            }
        }
        let mut json = Vec::new();
        if def.columns.iter().any(|c| c.json_schema.is_some()) {
            let registry = registry_of(schemas)?;
            for (p, c) in def.columns.iter().enumerate() {
                let Some(id) = &c.json_schema else { continue };
                let s = schemas.iter().find(|s| &s.id == id).ok_or_else(|| {
                    ExecError::internal(format!(
                        "column {} of {} declares the JSON Schema '{id}', which isn't registered",
                        c.name,
                        def.name.last()
                    ))
                })?;
                let doc = crossdb_types::document::Document::parse(&s.text)?;
                json.push((p, Schema::compile(&doc, &registry)?));
            }
        }
        Ok(TableRules {
            table: table.clone(),
            def: def.clone(),
            types,
            fills,
            checks,
            json,
        })
    }

    /// The table position of the column named `name` (as the binder resolved it).
    pub fn position(&self, name: &str) -> Result<usize> {
        self.def
            .columns
            .iter()
            .position(|c| c.name.text == name)
            .or_else(|| {
                let id = crossdb_catalog::Ident::new(name);
                self.def.columns.iter().position(|c| c.name.matches(&id))
            })
            .ok_or_else(|| {
                ExecError::internal(format!("{} has no column {name}", self.def.name.last()))
            })
    }

    /// The column types, in table order.
    pub fn types(&self) -> &[Type] {
        &self.types
    }

    /// Casts a value of static type `from` to column `p`'s type.
    pub fn to_column(
        &self,
        p: usize,
        v: Option<Value>,
        from: &Type,
        env: &Env,
    ) -> Result<Option<Value>> {
        match v {
            Some(v) if from != &self.types[p] => {
                Ok(Some(cast(&v, from, &self.types[p], &env.cast_env())?))
            }
            v => Ok(v),
        }
    }

    fn refuse_given(&self, p: usize) -> Result<()> {
        let col = &self.def.columns[p].name;
        match &self.fills[p] {
            Fill::Identity { always: true } => Err(ExecError::generated_assigned(format!(
                "{col} is an identity column GENERATED ALWAYS and can't be given a value"
            ))),
            Fill::Generated(_) => Err(ExecError::generated_assigned(format!(
                "{col} is a generated column and can't be given a value"
            ))),
            _ => Ok(()),
        }
    }

    /// A new row from the values a statement gives (by table position, already of the column's type): identity
    /// values and defaults for the others, then the generated columns, then the checks.
    pub fn insert(
        &self,
        sink: &dyn TableSink,
        given: Vec<Option<Option<Value>>>,
        env: &Env,
    ) -> Result<Row> {
        let mut row: Row = vec![None; self.types.len()];
        for (p, g) in given.into_iter().enumerate() {
            match g {
                Some(v) => {
                    self.refuse_given(p)?;
                    row[p] = v;
                }
                None => row[p] = self.fill(sink, p, &row, env)?,
            }
        }
        self.finish(row, env)
    }

    /// Column `p`'s value when a row doesn't give one: its default, its next identity value, or NULL (a generated
    /// column is computed afterwards).
    fn fill(&self, sink: &dyn TableSink, p: usize, row: &Row, env: &Env) -> Result<Option<Value>> {
        match &self.fills[p] {
            Fill::Null | Fill::Generated(_) => Ok(None),
            Fill::Default(c) => {
                let v = c.eval(row, env)?;
                let ty = c.ty(&self.types).clone();
                self.to_column(p, v, &ty, env)
            }
            Fill::Identity { .. } => {
                let n = sink.next_identity(&self.table, p)?;
                self.to_column(p, Some(Value::Int64(n)), &Type::Int64, env)
            }
        }
    }

    /// The first table position, in table order, whose given value is NULL and whose column is NOT NULL: the
    /// column [`TableRules::insert`] refuses first for `given`, if it refuses one (JAM-1057 decision 25dc).
    pub fn first_null_violation(&self, given: &[Option<Option<Value>>]) -> Option<usize> {
        self.def
            .columns
            .iter()
            .zip(given)
            .position(|(c, g)| !c.nullable && matches!(g, Some(None)))
    }

    /// An updated row: the old row with the columns `set` (by table position, already of the column's type)
    /// replaced, then the generated columns, then the checks. A `None` value is `SET col = DEFAULT` (JAM-1057
    /// decision 25cz): the column takes the value a new row would.
    pub fn update(
        &self,
        sink: &dyn TableSink,
        mut row: Row,
        set: Vec<(usize, Option<Option<Value>>)>,
        env: &Env,
    ) -> Result<Row> {
        for (p, v) in set {
            row[p] = match v {
                Some(v) => {
                    self.refuse_given(p)?;
                    v
                }
                None => self.fill(sink, p, &row, env)?,
            };
        }
        self.finish(row, env)
    }

    fn finish(&self, mut row: Row, env: &Env) -> Result<Row> {
        for (p, f) in self.fills.iter().enumerate() {
            if let Fill::Generated(c) = f {
                let v = c.eval(&row, env)?;
                let ty = c.ty(&self.types).clone();
                row[p] = self.to_column(p, v, &ty, env)?;
            }
        }
        for (c, v) in self.def.columns.iter().zip(&row) {
            if !c.nullable && v.is_none() {
                return Err(ExecError::not_null_violation(format!(
                    "the NOT NULL column {} of {} would be null",
                    c.name,
                    self.def.name.last()
                )));
            }
        }
        for (name, c) in &self.checks {
            if c.eval(&row, env)? == Some(Value::Boolean(false)) {
                return Err(ExecError::check_violation(format!("{name} would be false")));
            }
        }
        for (p, schema) in &self.json {
            let doc = match &row[*p] {
                None => continue,
                Some(Value::Document(d)) => schema.validate(d)?,
                Some(Value::Json(t)) => {
                    schema.validate(&crossdb_types::document::Document::parse(t)?)?
                }
                Some(v) => {
                    return Err(ExecError::internal(format!(
                        "a JSON Schema checks DOCUMENT and JSON values, not {}",
                        v.kind()
                    )));
                }
            };
            if let Some(f) = doc {
                return Err(ExecError::json_schema_violation(format!(
                    "the value of column {} of {} doesn't match its JSON Schema '{}': {f}",
                    self.def.columns[*p].name,
                    self.def.name.last(),
                    self.def.columns[*p]
                        .json_schema
                        .as_deref()
                        .unwrap_or_default()
                )));
            }
        }
        Ok(row)
    }
}

/// Binds, lowers and compiles expression texts over a table's row: `FROM <table> |> SELECT <texts>`.
fn compile_list(def: &Table, texts: &[&str]) -> Result<(Vec<Calc>, Vec<ColId>)> {
    let sql = format!("FROM {} |> SELECT {}", def.name, texts.join(", "));
    let mut table = def.clone();
    table.temporary = false;
    table.foreign_keys.clear();
    // CrossDB's recursive-descent parser needs more stack than a test thread's default.
    let ir: Result<Ir> = std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(8 << 20)
            .spawn_scoped(s, move || {
                let mut cat = MemoryCatalog::new();
                cat.create_table(table)
                    .map_err(|e| ExecError::internal(format!("{e:?}")))?;
                let st = bind_script(&sql, &mut cat, &mut Session::default(), &[], &AllowAll)
                    .map_err(|e| ExecError::internal(format!("{sql}: {e:?}")))?
                    .pop()
                    .ok_or_else(|| ExecError::internal("no statement"))?;
                crossdb_lower::lower(&st).map_err(|e| ExecError::internal(format!("{sql}: {e}")))
            })
            .map_err(|e| ExecError::internal(e.to_string()))?
            .join()
            .map_err(|_| ExecError::internal("compiling a table's rules panicked"))?
    });
    let ir = ir?;
    let root = ir
        .returns()
        .and_then(|r| r.first().copied())
        .ok_or_else(|| ExecError::internal("the rules query returns nothing"))?;
    let node = ir.node(root);
    let Op::Project { out } = &node.op else {
        return Err(ExecError::internal("the rules query isn't a projection"));
    };
    let Op::Scan { cols, .. } = &ir.node(node.inputs[0]).op else {
        return Err(ExecError::internal(
            "the rules query doesn't read its table",
        ));
    };
    let mut calcs = Vec::with_capacity(out.len());
    for o in out {
        calcs.push(match o.expr {
            None => Calc::Col(
                cols.iter()
                    .position(|c| *c == o.col)
                    .ok_or_else(|| ExecError::internal("a rule reads an unknown column"))?,
            ),
            Some(e) => Calc::Expr(expr::compile(&ir, e, &|c| {
                cols.iter().position(|x| *x == c)
            })?),
        });
    }
    Ok((calcs, cols.clone()))
}

/// Rows of these types, materialized in memory.
pub fn rows_of(types: Vec<Type>, rows: &[Row]) -> Result<Rows> {
    let mut parts = Vec::new();
    if types.is_empty() {
        if !rows.is_empty() {
            parts.push(Part::Mem(crate::vector::Batch::rows_only(rows.len())));
        }
        return Ok(Rows::new(types, parts, Vec::new()));
    }
    let mut b = BatchBuilder::new(&types);
    for r in rows {
        b.push_values(r)?;
        if b.is_full() {
            parts.push(Part::Mem(b.finish()));
        }
    }
    if let Some(last) = b.take() {
        parts.push(Part::Mem(last));
    }
    Ok(Rows::new(types, parts, Vec::new()))
}
