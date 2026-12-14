//! CHECK expressions' signatures and step 4, the policy texts (wiki ORM-Schema-Format, "Query checking",
//! "Restricted languages"; decisions 9 and 20).
//!
//! A `row_security` predicate is bound as the condition of `FROM t |> WHERE (<text>)`; a `projection`,
//! `duality` or `downsample` text binds as one query with no parameters. Each is then checked against its
//! restricted language, a whitelist over the bound tree. Policy texts are not planned.

use crossdb_bind::bound::{Expr, ExprKind, JoinKind, Op, RelId, RelOp, Statement, Tree};
use crossdb_bind::functions::Kind as FnKind;
use crossdb_bind::{Session, bind_statement};
use crossdb_catalog::Ident;
use crossdb_crossql::ast::Statement as Body;
use crossdb_crossql::parse::parse;
use crossdb_crossql::span::Span;
use crossdb_types::ty::Type;
use orm_compile::ddl::ident;
use orm_schema::ast::{Name, Policy, PolicyKind, QueryText, Table};

use crate::query::{Context, columns, markers, parse_one};
use crate::{CheckSig, Error, PolicySig, code, origin, text};

/// A text bound inside a wrapper: `prefix`, then the text, then `suffix`. Offsets in the wrapper map back to the
/// text, clamped to its ends.
struct Wrapped<'a> {
    qt: &'a QueryText,
    prefix: usize,
    full: String,
}

impl Wrapped<'_> {
    fn new<'a>(qt: &'a QueryText, prefix: &str, suffix: &str) -> Wrapped<'a> {
        Wrapped {
            qt,
            prefix: prefix.len(),
            full: format!("{prefix}{}{suffix}", qt.text),
        }
    }

    fn pos(&self, at: u32) -> orm_schema::Pos {
        text::pos(self.qt, (at as usize).saturating_sub(self.prefix))
    }

    /// Parses and binds the wrapper as one statement.
    fn bind(
        &self,
        cx: &Context,
        syntax: &'static str,
        bind: &'static str,
    ) -> Result<Statement, Error> {
        let script = parse(&self.full);
        if let Some(d) = script.primary() {
            return Err(Error::crossql(
                syntax,
                d.code.as_str(),
                self.pos(d.span.start),
                d.message.clone(),
            ));
        }
        if script.statements.len() != 1 {
            return Err(Error::new(
                code::POLICY_RESTRICTED,
                self.pos(0),
                "the text must be one condition",
            ));
        }
        let st = &script.statements[0];
        bind_statement(&self.full, st, cx.catalog, &mut Session::default(), &[]).map_err(|e| {
            Error::crossql(
                bind,
                e.code.as_str(),
                self.pos(e.span.start),
                e.message.clone(),
            )
        })
    }
}

/// A CHECK expression's signature: its type. The DDL step already bound it, so this can't fail on a file that got
/// that far; an error is still located in its text.
pub fn check_expr(cx: &Context, t: &Table, name: &Name, qt: &QueryText) -> Result<CheckSig, Error> {
    let w = Wrapped::new(
        qt,
        &format!("FROM {} |> SELECT (", ident(&t.name.text)),
        "\n)",
    );
    let st = w.bind(cx, code::CHECK_BIND, code::CHECK_BIND)?;
    let ty = st
        .results
        .first()
        .and_then(|r| st.tree.rels[r.0 as usize].columns.first())
        .map(|c| c.ty.clone())
        .unwrap_or(Type::Boolean);
    Ok(CheckSig {
        table: t.name.text.clone(),
        name: name.text.clone(),
        pos: name.loc.0,
        ty,
    })
}

/// Checks a policy's text, if its kind has one.
pub fn check(cx: &Context, p: &Policy) -> Result<Option<PolicySig>, Error> {
    match &p.kind {
        PolicyKind::RowSecurity { table, using, .. } => row_security(cx, p, table, using).map(Some),
        PolicyKind::Projection { text } | PolicyKind::Duality { text } => {
            declarative(cx, p, text).map(Some)
        }
        PolicyKind::Downsample { text, .. } => declarative(cx, p, text).map(Some),
        _ => Ok(None),
    }
}

fn row_security(
    cx: &Context,
    p: &Policy,
    table: &Name,
    qt: &QueryText,
) -> Result<PolicySig, Error> {
    let w = Wrapped::new(
        qt,
        &format!("FROM {} |> WHERE (", ident(&table.text)),
        "\n)",
    );
    let st = w.bind(cx, code::QUERY_SYNTAX, code::QUERY_BIND)?;
    let restricted =
        |at: u32, why: &str| Error::new(code::POLICY_RESTRICTED, w.pos(at), why.to_string());
    // The condition must be the whole text: a Filter over the pipe's `FROM t` (a Project of the table's columns),
    // nothing else.
    let tree = &st.tree;
    let shape = st.results.first().and_then(|&root| {
        let f = tree.rel(root);
        let p = tree.rel(*f.inputs.first()?);
        let t = tree.rel(*p.inputs.first()?);
        (matches!(f.op, RelOp::Filter)
            && matches!(p.op, RelOp::Project { distinct: false })
            && matches!(t.op, RelOp::Table(_))
            && tree.rels.len() == 3)
            .then(|| f.exprs[0])
    });
    let Some(cond) = shape else {
        return Err(restricted(
            w.prefix as u32,
            "a row_security predicate must be one condition on its table",
        ));
    };
    let mut walk = Walk {
        tree,
        aggregates: false,
    };
    walk.expr(cond)
        .map_err(|(span, why)| restricted(span.start, &why))?;
    Ok(PolicySig {
        kind: p.kind.word(),
        name: p.name.text.clone(),
        pos: p.name.loc.0,
        ty: Some(Type::Boolean),
        columns: Vec::new(),
    })
}

fn declarative(cx: &Context, p: &Policy, qt: &QueryText) -> Result<PolicySig, Error> {
    let at = |o: u32| text::pos(qt, o as usize);
    let parsed = parse_one(qt)?;
    if !matches!(parsed.ast[parsed.root], Body::Query(_)) {
        return Err(Error::new(
            code::QUERY_KIND,
            at(parsed.span.start),
            format!("a {} text is one query", p.kind.word()),
        ));
    }
    if let Some((_, o)) = markers(qt)?.first() {
        return Err(Error::new(
            code::POLICY_RESTRICTED,
            at(*o),
            "restricted declarative CrossQL has no parameters",
        ));
    }
    let st = bind_statement(&qt.text, &parsed, cx.catalog, &mut Session::default(), &[]).map_err(
        |e| {
            Error::crossql(
                code::QUERY_BIND,
                e.code.as_str(),
                at(e.span.start),
                e.message.clone(),
            )
        },
    )?;
    let restricted =
        |span: Span, why: String| Error::new(code::POLICY_RESTRICTED, at(span.start), why);
    if !matches!(st.kind, crossdb_bind::bound::Kind::Query)
        || st.results.len() != 1
        || st.explain.is_some()
    {
        return Err(restricted(
            st.span,
            format!("a {} text is one query", p.kind.word()),
        ));
    }
    let tree = &st.tree;
    let mut walk = Walk {
        tree,
        aggregates: true,
    };
    for (i, r) in tree.rels.iter().enumerate() {
        let what = match &r.op {
            RelOp::Table(_)
            | RelOp::Filter
            | RelOp::Project { .. }
            | RelOp::Extend
            | RelOp::Aggregate { .. } => None,
            RelOp::Join { kind, lateral } => {
                if *lateral || !matches!(kind, JoinKind::Inner | JoinKind::Left) {
                    Some("a join other than an inner or left join".to_string())
                } else if !joins_on_a_foreign_key(cx, tree, RelId(i as u32)) {
                    Some(
                        "a join whose condition isn't a declared foreign key's columns equal to the columns they reference"
                            .to_string(),
                    )
                } else {
                    None
                }
            }
            other => Some(rel_name(other).to_string()),
        };
        if let Some(why) = what {
            return Err(restricted(
                r.span,
                format!("restricted declarative CrossQL doesn't allow {why}"),
            ));
        }
        for &e in &r.exprs {
            walk.expr(e).map_err(|(span, why)| restricted(span, why))?;
        }
    }
    let root = st.results[0];
    Ok(PolicySig {
        kind: p.kind.word(),
        name: p.name.text.clone(),
        pos: p.name.loc.0,
        ty: None,
        columns: columns(&tree.rel(root).columns),
    })
}

/// Whether join `rel`'s condition is exactly a declared foreign key: its columns equal to the columns they
/// reference, joined by `AND`, in either direction.
fn joins_on_a_foreign_key(cx: &Context, tree: &Tree, rel: RelId) -> bool {
    let r = tree.rel(rel);
    let Some(&on) = r.exprs.first() else {
        return false;
    };
    let mut eqs = Vec::new();
    if !conjuncts(tree, on, &mut eqs) {
        return false;
    }
    // Each equality as ((table, column), (table, column)), traced to the tables the columns are read from.
    let mut pairs = Vec::new();
    for (a, b) in eqs {
        let (Some(a), Some(b)) = (column_origin(tree, a), column_origin(tree, b)) else {
            return false;
        };
        pairs.push((a, b));
    }
    let same = |t: &str, name: &str| Ident::new(name).matches(&Ident::new(t));
    cx.model.tables.iter().any(|child| {
        child.foreign_keys.iter().any(|fk| {
            fk.columns.len() == pairs.len()
                && fk.columns.iter().zip(&fk.targets).all(|(&c, &tc)| {
                    pairs.iter().any(|((ta, ca), (tb, cb))| {
                        (same(ta, &child.name) && *ca == c && same(tb, &fk.table) && *cb == tc)
                            || (same(tb, &child.name)
                                && *cb == c
                                && same(ta, &fk.table)
                                && *ca == tc)
                    })
                })
        })
    })
}

/// Splits an `AND` tree into column equalities; false if any conjunct is something else.
pub(crate) fn conjuncts<'t>(
    tree: &'t Tree,
    e: crossdb_bind::bound::ExprId,
    out: &mut Vec<(&'t Expr, &'t Expr)>,
) -> bool {
    let x = tree.expr(e);
    match &x.kind {
        ExprKind::Op {
            op: Op::And,
            args,
            negated: false,
        } => args.iter().all(|&a| conjuncts(tree, a, out)),
        ExprKind::Op {
            op: Op::Eq,
            args,
            negated: false,
        } if args.len() == 2 => {
            out.push((tree.expr(args[0]), tree.expr(args[1])));
            true
        }
        _ => false,
    }
}

/// The table name and column position a plain column reference reads.
fn column_origin(tree: &Tree, e: &Expr) -> Option<(String, usize)> {
    match e.kind {
        ExprKind::Column {
            levels: 0,
            rel,
            index,
        } => origin::origin(tree, rel, index).map(|(t, c)| (t.name.last().text.clone(), c)),
        _ => None,
    }
}

/// The whitelist walk over an expression tree (decision 9).
struct Walk<'a> {
    tree: &'a Tree,
    /// Restricted declarative CrossQL also allows aggregate calls without `OVER`.
    aggregates: bool,
}

impl Walk<'_> {
    fn expr(&mut self, id: crossdb_bind::bound::ExprId) -> Result<(), (Span, String)> {
        let e = self.tree.expr(id);
        let no = |what: &str| Err((e.span, format!("{what} isn't allowed here")));
        match &e.kind {
            ExprKind::Literal(_) => Ok(()),
            ExprKind::Column { levels: 0, .. } => Ok(()),
            ExprKind::Column { .. } => no("an outer column"),
            ExprKind::Param(_) => no("a parameter"),
            ExprKind::Current => no("`@`"),
            ExprKind::Subquery { .. } => no("a subquery"),
            ExprKind::PatternColumn { .. } => no("a pattern variable's column"),
            ExprKind::Local { .. } => no("a path's element"),
            ExprKind::Cast { expr, .. } => self.expr(*expr),
            ExprKind::Collate(x) => self.expr(*x),
            ExprKind::Op { op, args, .. } => {
                if let Some(what) = op_refused(op) {
                    return no(what);
                }
                args.iter().try_for_each(|&a| self.expr(a))
            }
            ExprKind::Call {
                function,
                args,
                filter,
                order_by,
                within,
                over,
                ..
            } => {
                let ok = match function.kind {
                    FnKind::Scalar => true,
                    FnKind::Aggregate => self.aggregates && over.is_none(),
                    _ => false,
                };
                if !ok {
                    return no(&format!("{}(…)", function.name));
                }
                if !order_by.is_empty() || within.is_some() {
                    return no(&format!("an ordered {}(…)", function.name));
                }
                args.iter()
                    .chain(filter.iter())
                    .try_for_each(|&a| self.expr(a))
            }
        }
    }
}

/// Why an operator is refused, or `None` when the restricted predicate language allows it.
fn op_refused(op: &Op) -> Option<&'static str> {
    match op {
        Op::Not
        | Op::And
        | Op::Or
        | Op::Eq
        | Op::NotEq
        | Op::Lt
        | Op::Gt
        | Op::LtEq
        | Op::GtEq
        | Op::IsNull
        | Op::IsTrue
        | Op::IsFalse
        | Op::IsUnknown
        | Op::IsDistinctFrom
        | Op::Between { .. }
        | Op::InList
        | Op::Like
        | Op::Add
        | Op::Sub
        | Op::Mul
        | Op::Div
        | Op::Mod
        | Op::Neg
        | Op::Concat
        | Op::Case { .. }
        | Op::Extract(_)
        | Op::Substring
        | Op::Trim(_)
        | Op::Typed { .. }
        | Op::Interval { .. } => None,
        Op::CurrentDatetime(_) => Some("the current date or time, which is not deterministic,"),
        _ => Some("this operator"),
    }
}

fn rel_name(op: &RelOp) -> &'static str {
    match op {
        RelOp::OneRow | RelOp::Values { .. } => "VALUES or a query with no table",
        RelOp::Sort(_) => "ORDER BY",
        RelOp::Limit { .. } => "LIMIT or OFFSET",
        RelOp::SetOp { .. } => "a set operation",
        RelOp::Cte { .. } | RelOp::CteRef => "WITH",
        RelOp::NodeScan { .. } | RelOp::Expand { .. } | RelOp::PathSearch { .. } => "MATCH",
        RelOp::MatchRecognize(_) => "MATCH_RECOGNIZE",
        RelOp::Sample { .. } => "sampling",
        RelOp::Insert { .. }
        | RelOp::Update { .. }
        | RelOp::Delete { .. }
        | RelOp::Truncate { .. }
        | RelOp::Upsert { .. }
        | RelOp::Merge { .. }
        | RelOp::GraphWrite { .. }
        | RelOp::CreateTableAs { .. } => "a data change",
        _ => "this operator",
    }
}
