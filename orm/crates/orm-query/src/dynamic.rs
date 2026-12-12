//! The typed builder for dynamic queries (wiki ORM-Schema-Format, "Dynamic queries"; decisions 11, 24 and 30).
//!
//! A query built at run time starts from a table of a [`Checked`] file. Each step is checked when it is called: a
//! table, column or foreign key the file doesn't have, or a table joined twice, is `query-bind`, with a message
//! naming the step and the position 0:0 (there is no text yet). [`Dynamic::prepare`] renders a pipe query and runs
//! it through the same steps as a declared query (`query::check_text`), so it gets the same signature, or the same
//! errors, located in the rendered text (line 1 is its first line).
//!
//! Each step names its table, column or foreign key by a [`DynamicName`]: a string, or one of ORM 5's typed handles
//! (`item::TABLE`, `item::NAME`, `item::FK_ITEM_BRAND_ID`; JAM-962 decision 11).

use orm_compile::ddl::ident;
use orm_compile::model::TableModel;
use orm_schema::Pos;
use orm_schema::ast::{Loc, QueryText};

use std::borrow::Cow;

use orm_runtime::{Column, ForeignKey, Table};

use crate::query::{Context, Header, crossql_type};
use crate::{Checked, Error, QuerySig, code};

/// A comparison a filter applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    IsNull,
    IsNotNull,
}

impl Cmp {
    /// The CrossQL text after the column: an operator before a parameter, or a null test.
    fn text(self) -> &'static str {
        match self {
            Cmp::Eq => "=",
            Cmp::NotEq => "<>",
            Cmp::Lt => "<",
            Cmp::LtEq => "<=",
            Cmp::Gt => ">",
            Cmp::GtEq => ">=",
            Cmp::IsNull => "IS NULL",
            Cmp::IsNotNull => "IS NOT NULL",
        }
    }

    fn takes_param(self) -> bool {
        !matches!(self, Cmp::IsNull | Cmp::IsNotNull)
    }
}

/// A sort direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Asc,
    Desc,
}

/// What a builder step names: a table (`"item"`, `item::TABLE`), a column as `table.column` (`"item.name"`,
/// `item::NAME`) or a foreign key (`"fk_item_brand_id"`, `item::FK_ITEM_BRAND_ID`).
pub trait DynamicName {
    fn dynamic_name(&self) -> Cow<'_, str>;
}

impl DynamicName for str {
    fn dynamic_name(&self) -> Cow<'_, str> {
        Cow::Borrowed(self)
    }
}

impl DynamicName for String {
    fn dynamic_name(&self) -> Cow<'_, str> {
        Cow::Borrowed(self)
    }
}

impl<N: DynamicName + ?Sized> DynamicName for &N {
    fn dynamic_name(&self) -> Cow<'_, str> {
        (**self).dynamic_name()
    }
}

impl<E> DynamicName for Table<E> {
    fn dynamic_name(&self) -> Cow<'_, str> {
        Cow::Borrowed(self.name)
    }
}

impl<E, T> DynamicName for Column<E, T> {
    fn dynamic_name(&self) -> Cow<'_, str> {
        Cow::Owned(self.qualified())
    }
}

impl<F, T> DynamicName for ForeignKey<F, T> {
    fn dynamic_name(&self) -> Cow<'_, str> {
        Cow::Borrowed(self.name)
    }
}

/// The name a prepared dynamic query's signature carries.
pub const NAME: &str = "dynamic";

/// A column of a table in the query: the table's index in the model and the column's index in the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Col {
    table: usize,
    column: usize,
}

#[derive(Debug, Clone)]
struct Join {
    /// The table joined in.
    table: usize,
    /// `ON` equalities: (joined table column, earlier table column).
    on: Vec<(Col, Col)>,
}

/// What the query returns.
#[derive(Debug, Clone)]
enum Output {
    /// No `SELECT`: every column of every table in the query.
    All,
    /// Every column of the start table, in schema order, with `returns`.
    Entity,
    /// The listed columns.
    Select(Vec<Col>),
}

/// A dynamic query being built.
#[derive(Debug, Clone)]
pub struct Dynamic<'a> {
    checked: &'a Checked,
    start: usize,
    joins: Vec<Join>,
    filters: Vec<(Col, Cmp)>,
    order: Vec<(Col, Dir)>,
    limit: Option<u64>,
    output: Output,
}

fn step_error(step: String, message: String) -> Error {
    Error::new(
        code::QUERY_BIND,
        Pos::default(),
        format!("{step}: {message}"),
    )
}

impl<'a> Dynamic<'a> {
    /// Starts a query that reads `table`.
    pub fn from(checked: &'a Checked, table: impl DynamicName) -> Result<Dynamic<'a>, Error> {
        let table = table.dynamic_name();
        let table = table.as_ref();
        let start = checked
            .model
            .tables
            .iter()
            .position(|t| t.name == table)
            .ok_or_else(|| {
                step_error(
                    format!("from({table:?})"),
                    format!("schema {} has no table {table}", checked.model.schema),
                )
            })?;
        Ok(Dynamic {
            checked,
            start,
            joins: Vec::new(),
            filters: Vec::new(),
            order: Vec::new(),
            limit: None,
            output: Output::All,
        })
    }

    fn table(&self, i: usize) -> &TableModel {
        &self.checked.model.tables[i]
    }

    /// The tables in the query, the start table first.
    fn tables(&self) -> impl Iterator<Item = usize> + '_ {
        std::iter::once(self.start).chain(self.joins.iter().map(|j| j.table))
    }

    /// Resolves `table.column` against the tables in the query.
    fn col(&self, step: &str, name: &str) -> Result<Col, Error> {
        let err = |m: String| step_error(format!("{step}({name:?})"), m);
        let (t, c) = name
            .split_once('.')
            .ok_or_else(|| err("name a column as table.column".into()))?;
        let table = self
            .tables()
            .find(|&i| self.table(i).name == t)
            .ok_or_else(|| err(format!("{t} is not a table of this query")))?;
        let column = self
            .table(table)
            .columns
            .iter()
            .position(|x| x.name == c)
            .ok_or_else(|| err(format!("{t} has no column {c}")))?;
        Ok(Col { table, column })
    }

    /// Joins the table at the other end of the foreign key `fk`, declared on a table of the query or on the table it
    /// brings in. The join is an inner join on the key's columns.
    pub fn join(mut self, fk: impl DynamicName) -> Result<Dynamic<'a>, Error> {
        let fk = fk.dynamic_name();
        let fk = fk.as_ref();
        let err = |m: String| step_error(format!("join({fk:?})"), m);
        let tables = &self.checked.model.tables;
        let (owner, key) = tables
            .iter()
            .enumerate()
            .find_map(|(i, t)| t.foreign_keys.iter().find(|k| k.name == fk).map(|k| (i, k)))
            .ok_or_else(|| {
                err(format!(
                    "schema {} has no foreign key {fk}",
                    self.checked.model.schema
                ))
            })?;
        let target = tables
            .iter()
            .position(|t| t.name == key.table)
            .expect("a foreign key's table is in the model");
        let in_query = |i: usize| self.tables().any(|x| x == i);
        let pairs = key.columns.iter().zip(&key.targets);
        let join = match (in_query(owner), in_query(target)) {
            (true, false) => Join {
                table: target,
                on: pairs
                    .map(|(&c, &t)| {
                        (
                            Col {
                                table: target,
                                column: t,
                            },
                            Col {
                                table: owner,
                                column: c,
                            },
                        )
                    })
                    .collect(),
            },
            (false, true) => Join {
                table: owner,
                on: pairs
                    .map(|(&c, &t)| {
                        (
                            Col {
                                table: owner,
                                column: c,
                            },
                            Col {
                                table: target,
                                column: t,
                            },
                        )
                    })
                    .collect(),
            },
            (true, true) => {
                return Err(err(format!(
                    "{} and {} are both in the query already",
                    tables[owner].name, tables[target].name
                )));
            }
            (false, false) => {
                return Err(err(format!(
                    "neither {} nor {} is in the query yet",
                    tables[owner].name, tables[target].name
                )));
            }
        };
        self.joins.push(join);
        Ok(self)
    }

    /// Adds `column <cmp> $pN` (or a null test), joined to the other filters by `AND`.
    pub fn filter(mut self, column: impl DynamicName, cmp: Cmp) -> Result<Dynamic<'a>, Error> {
        let c = self.col("filter", &column.dynamic_name())?;
        self.filters.push((c, cmp));
        Ok(self)
    }

    /// Sorts by `column`; later calls break ties of earlier ones.
    pub fn order_by(mut self, column: impl DynamicName, dir: Dir) -> Result<Dynamic<'a>, Error> {
        let c = self.col("order_by", &column.dynamic_name())?;
        self.order.push((c, dir));
        Ok(self)
    }

    /// Returns at most `n` rows.
    pub fn limit(mut self, n: u64) -> Dynamic<'a> {
        self.limit = Some(n);
        self
    }

    /// Returns every column of the start table, in schema order, checked as `returns <start table>`.
    pub fn returns_entity(mut self) -> Dynamic<'a> {
        self.output = Output::Entity;
        self
    }

    /// Returns the listed columns, in this order. Columns of different types mix: `&[&item::SKU, &"brand.name"]`.
    pub fn select(mut self, columns: &[&dyn DynamicName]) -> Result<Dynamic<'a>, Error> {
        let cols = columns
            .iter()
            .map(|c| self.col("select", &c.dynamic_name()))
            .collect::<Result<Vec<_>, _>>()?;
        self.output = Output::Select(cols);
        Ok(self)
    }

    fn name(&self, c: Col) -> String {
        let t = self.table(c.table);
        format!("{}.{}", ident(&t.name), ident(&t.columns[c.column].name))
    }

    /// The pipe query `prepare` checks, with its parameters `$p1`, `$p2`, … in filter order.
    pub fn text(&self) -> String {
        let mut out = format!("FROM {}", ident(&self.table(self.start).name));
        for j in &self.joins {
            let on: Vec<String> =
                j.on.iter()
                    .map(|(a, b)| format!("{} = {}", self.name(*a), self.name(*b)))
                    .collect();
            out.push_str(&format!(
                "\n|> JOIN {} ON {}",
                ident(&self.table(j.table).name),
                on.join(" AND ")
            ));
        }
        if !self.filters.is_empty() {
            let mut n = 0;
            let conds: Vec<String> = self
                .filters
                .iter()
                .map(|(c, cmp)| {
                    if cmp.takes_param() {
                        n += 1;
                        format!("{} {} $p{n}", self.name(*c), cmp.text())
                    } else {
                        format!("{} {}", self.name(*c), cmp.text())
                    }
                })
                .collect();
            out.push_str(&format!("\n|> WHERE {}", conds.join(" AND ")));
        }
        if !self.order.is_empty() {
            let keys: Vec<String> = self
                .order
                .iter()
                .map(|(c, d)| {
                    let dir = match d {
                        Dir::Asc => "ASC",
                        Dir::Desc => "DESC",
                    };
                    format!("{} {dir}", self.name(*c))
                })
                .collect();
            out.push_str(&format!("\n|> ORDER BY {}", keys.join(", ")));
        }
        if let Some(n) = self.limit {
            out.push_str(&format!("\n|> LIMIT {n}"));
        }
        let select = match &self.output {
            Output::All => None,
            Output::Entity => Some(
                (0..self.table(self.start).columns.len())
                    .map(|column| {
                        self.name(Col {
                            table: self.start,
                            column,
                        })
                    })
                    .collect::<Vec<_>>(),
            ),
            Output::Select(cols) => Some(cols.iter().map(|c| self.name(*c)).collect()),
        };
        if let Some(cols) = select {
            out.push_str(&format!("\n|> SELECT {}", cols.join(", ")));
        }
        out
    }

    /// Checks the query as a declared one: parse, bind, `returns` (after [`Dynamic::returns_entity`]), plan under
    /// `SCAN POLICY FORBID`, signature. Each parameter is typed from its column and is not nullable.
    pub fn prepare(&self) -> Result<QuerySig, Error> {
        let header: Vec<Header> = self
            .filters
            .iter()
            .filter(|(_, cmp)| cmp.takes_param())
            .enumerate()
            .map(|(i, (c, _))| Header {
                name: format!("p{}", i + 1),
                ty: crossql_type(&self.table(c.table).columns[c.column].ty),
                nullable: false,
                pos: Pos::default(),
            })
            .collect();
        let qt = QueryText {
            text: self.text(),
            // Positions in the rendered text: line 1, column 1 is its first byte.
            loc: Loc(Pos::new(1, 0)),
        };
        let returns = match self.output {
            Output::Entity => Some(self.table(self.start).name.as_str()),
            _ => None,
        };
        let cx = Context {
            schema: &self.checked.schema,
            model: &self.checked.model,
            catalog: &self.checked.catalog,
        };
        crate::query::check_text(&cx, NAME, Pos::new(1, 1), &header, returns, &qt)
    }
}
