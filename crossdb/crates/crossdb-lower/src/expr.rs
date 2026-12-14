//! Expressions (wiki: CrossDB-IR-Text-Format, "Expressions" and "Lowering"): literals with their escapes resolved
//! (DB 37 decisions 36, 37 and 46), operators as their functions, and subqueries as `Apply` nodes under the node
//! whose expression holds them (decisions 9 and 38).

use crossdb_bind::bound::{
    self, DocPath, DocStep, ExprId as BExpr, ExprKind, Op as BOp, SubqueryKind,
};
use crossdb_crossql::lex::lex_script;
use crossdb_crossql::literal;
use crossdb_crossql::token::Tok;
use crossdb_ir::expr::{Arg, PathStep};
use crossdb_ir::op::{AggCall, ApplyKind, OutItem, SortKey};
use crossdb_ir::{ColId, ColSet, Expr, ExprId, Func, NodeId, Op};
use crossdb_types::time::qualified::Qualifier;
use crossdb_types::time::{IntervalDs, IntervalYm};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::{Lowerer, Result, internal};

impl Lowerer<'_> {
    pub fn bexpr(&self, e: BExpr) -> &bound::Expr {
        self.st.tree.expr(e)
    }

    /// The bound expression's type (TEXT for a string or NULL with no type of its own).
    pub fn ty(&self, e: BExpr) -> Type {
        self.bexpr(e).ty.known().cloned().unwrap_or(Type::Text)
    }

    pub fn add(&mut self, e: Expr, at: BExpr) -> Result<ExprId> {
        let span = self.bexpr(at).span;
        let id = self.ir.add_expr(e).map_err(|x| self.ir_err(x, span))?;
        self.spans.exprs.entry(id).or_insert(span);
        Ok(id)
    }

    pub(crate) fn call(
        &mut self,
        func: Func,
        ty: Type,
        args: Vec<Arg>,
        at: BExpr,
    ) -> Result<ExprId> {
        self.add(Expr::Call { func, ty, args }, at)
    }

    pub fn lit(&mut self, ty: Type, value: Option<Value>, at: BExpr) -> Result<ExprId> {
        self.add(Expr::Lit { ty, value }, at)
    }

    /// Lowers `e`, an expression over `input`'s rows; see [`Lowerer::expr_opt`].
    pub fn expr(&mut self, e: BExpr, input: &mut NodeId) -> Result<ExprId> {
        let mut o = Some(*input);
        let r = self.expr_opt(e, &mut o);
        if let Some(n) = o {
            *input = n;
        }
        r
    }

    /// Lowers `e` where there are no input rows (a `VALUES` row): it may hold no subquery.
    pub fn free_expr(&mut self, e: BExpr) -> Result<ExprId> {
        self.expr_opt(e, &mut None)
    }

    /// Lowers `e`, an expression over `input`'s rows. A subquery inside it becomes an `Apply` over `input`, and
    /// `input` is that `Apply` afterwards.
    pub fn expr_opt(&mut self, e: BExpr, input: &mut Option<NodeId>) -> Result<ExprId> {
        if let Some(&(_, c)) = self.agg_cols.iter().find(|a| a.0 == e) {
            return self.add(Expr::Col(c), e);
        }
        let x = self.bexpr(e).clone();
        let ty = self.ty(e);
        match &x.kind {
            ExprKind::Literal(text) => self.literal(text, &x, e),
            ExprKind::Param(p) => {
                let id = *self
                    .params
                    .get(*p)
                    .ok_or_else(|| internal(x.span, "a parameter out of range"))?;
                self.add(Expr::Param(id), e)
            }
            ExprKind::Column { rel, index, .. } => {
                let c = self.rel_col(*rel, *index, x.span)?;
                self.add(Expr::Col(c), e)
            }
            ExprKind::Local { rel, index } => {
                let c = self.local_col(*rel, *index, x.span)?;
                self.add(Expr::Col(c), e)
            }
            ExprKind::Current => {
                // `@` is the current element, a DOCUMENT; where the binder gave it another type, a cast.
                let c = self.add(Expr::Current, e)?;
                if ty == Type::Document {
                    Ok(c)
                } else {
                    self.add(Expr::Cast { arg: c, ty }, e)
                }
            }
            ExprKind::Cast { expr, .. } => {
                let a = self.expr_opt(*expr, input)?;
                self.add(Expr::Cast { arg: a, ty }, e)
            }
            ExprKind::Collate(inner) => {
                let a = self.expr_opt(*inner, input)?;
                let collation = x
                    .collation
                    .as_ref()
                    .and_then(|c| c.name())
                    .ok_or_else(|| internal(x.span, "COLLATE without a collation"))?
                    .to_string();
                self.add(Expr::Collate { arg: a, collation }, e)
            }
            ExprKind::Op { op, args, negated } => self.op(op, args, *negated, ty, e, input),
            ExprKind::Call {
                function,
                args,
                over: None,
                ..
            } if function.kind == crossdb_bind::functions::Kind::Scalar => {
                let mut a = Vec::new();
                for x in args {
                    a.push(Arg::Expr(self.expr_opt(*x, input)?));
                }
                self.call(Func::Named(function.name.to_ascii_lowercase()), ty, a, e)
            }
            ExprKind::PatternColumn { var, rel, index } => {
                let c = self.rel_col(*rel, *index, x.span)?;
                let col = self.add(Expr::Col(c), e)?;
                self.call(
                    Func::PatternCol,
                    ty,
                    vec![Arg::Name(var.clone()), Arg::Expr(col)],
                    e,
                )
            }
            ExprKind::Call {
                function,
                args,
                over: None,
                ..
            } if function.kind == crossdb_bind::functions::Kind::RowPattern => {
                let func = match function.name {
                    "PREV" => Func::Prev,
                    "NEXT" => Func::Next,
                    "FIRST" => Func::First,
                    "LAST" => Func::Last,
                    "CLASSIFIER" => Func::Classifier,
                    "MATCH_NUMBER" => Func::MatchNumber,
                    other => {
                        return Err(internal(
                            x.span,
                            format!("{other} is not a row-pattern function"),
                        ));
                    }
                };
                let mut a = Vec::new();
                for y in args {
                    a.push(Arg::Expr(self.expr_opt(*y, input)?));
                }
                self.call(func, ty, a, e)
            }
            ExprKind::Call {
                function,
                args,
                over: None,
                distinct,
                filter,
                order_by,
                within,
            } if self.in_pattern && function.kind == crossdb_bind::functions::Kind::Aggregate => {
                if *distinct || filter.is_some() || !order_by.is_empty() || within.is_some() {
                    return Err(internal(
                        x.span,
                        "a MATCH_RECOGNIZE aggregate with DISTINCT, FILTER or ORDER BY",
                    ));
                }
                let mut vars = Vec::new();
                for y in args {
                    self.pattern_vars(*y, &mut vars);
                }
                if vars.len() > 1 {
                    return Err(internal(
                        x.span,
                        "a MATCH_RECOGNIZE aggregate over more than one pattern variable",
                    ));
                }
                let mut a = vec![Arg::Word(function.name.to_ascii_lowercase())];
                if let Some(v) = vars.pop() {
                    a.push(Arg::Group("var".into(), vec![Arg::Name(v)]));
                }
                // Inside the aggregate, a qualified column is the column at each aggregated row.
                for y in args {
                    let v = self.expr_opt(*y, input)?;
                    a.push(Arg::Expr(self.unqualify(v, x.span)?));
                }
                self.call(Func::PatternAgg, ty, a, e)
            }
            ExprKind::Call { over: Some(_), .. } => {
                let n = input.as_mut().ok_or_else(|| {
                    internal(x.span, "a window call where there are no input rows")
                })?;
                let c = self.window_call(e, n)?;
                self.add(Expr::Col(c), e)
            }
            ExprKind::Call { function, .. } => Err(internal(
                x.span,
                format!(
                    "{} is an aggregate or window call outside its node",
                    function.name
                ),
            )),
            ExprKind::Subquery { kind, rel, operand } => {
                self.subquery(kind, *rel, *operand, e, input)
            }
        }
    }

    /// The pattern variables a bound expression qualifies columns with.
    fn pattern_vars(&self, e: BExpr, out: &mut Vec<String>) {
        match &self.bexpr(e).kind {
            ExprKind::PatternColumn { var, .. } => {
                if !out.contains(var) {
                    out.push(var.clone());
                }
            }
            ExprKind::Op { args, .. } | ExprKind::Call { args, .. } => {
                for a in args {
                    self.pattern_vars(*a, out);
                }
            }
            ExprKind::Cast { expr, .. } | ExprKind::Collate(expr) => self.pattern_vars(*expr, out),
            _ => {}
        }
    }

    /// `e` with each `pattern_col('v', #c)` replaced by `#c`: an aggregate's argument over the rows mapped to `v`.
    fn unqualify(&mut self, e: ExprId, span: crate::Span) -> Result<ExprId> {
        let x = self.ir.expr(e).clone();
        let rebuilt = match x {
            Expr::Call {
                func: Func::PatternCol,
                args,
                ..
            } => {
                return match args.get(1) {
                    Some(Arg::Expr(c)) => Ok(*c),
                    _ => Ok(e),
                };
            }
            Expr::Call { func, ty, args } => {
                let mut v = Vec::new();
                for a in args {
                    v.push(match a {
                        Arg::Expr(y) => Arg::Expr(self.unqualify(y, span)?),
                        other => other,
                    });
                }
                Expr::Call { func, ty, args: v }
            }
            Expr::Cast { arg, ty } => Expr::Cast {
                arg: self.unqualify(arg, span)?,
                ty,
            },
            Expr::Collate { arg, collation } => Expr::Collate {
                arg: self.unqualify(arg, span)?,
                collation,
            },
            _ => return Ok(e),
        };
        self.ir
            .add_expr(rebuilt)
            .map_err(|err| self.ir_err(err, span))
    }

    /// The IR column of a bound relation's column; the relation must already be lowered.
    pub fn rel_col(&self, rel: bound::RelId, index: usize, span: crate::Span) -> Result<ColId> {
        self.cols[rel.0 as usize]
            .as_ref()
            .and_then(|c| c.get(index).copied())
            .ok_or_else(|| internal(span, "a column of a relation not lowered yet"))
    }

    fn exprs(&mut self, es: &[BExpr], input: &mut Option<NodeId>) -> Result<Vec<Arg>> {
        let mut out = Vec::new();
        for e in es {
            out.push(Arg::Expr(self.expr_opt(*e, input)?));
        }
        Ok(out)
    }

    fn op(
        &mut self,
        op: &BOp,
        args: &[BExpr],
        negated: bool,
        ty: Type,
        e: BExpr,
        input: &mut Option<NodeId>,
    ) -> Result<ExprId> {
        use Func as F;
        let span = self.bexpr(e).span;
        let simple = |f: Func| Some(f);
        let func = match op {
            BOp::Not => simple(F::Not),
            BOp::Neg => simple(F::Neg),
            BOp::And => simple(F::And),
            BOp::Or => simple(F::Or),
            BOp::Xor => simple(F::Xor),
            BOp::Eq => simple(F::Eq),
            BOp::NotEq => simple(F::Ne),
            BOp::Lt => simple(F::Lt),
            BOp::Gt => simple(F::Gt),
            BOp::LtEq => simple(F::Le),
            BOp::GtEq => simple(F::Ge),
            BOp::Add => simple(F::Add),
            BOp::Sub => simple(F::Sub),
            BOp::Mul => simple(F::Mul),
            BOp::Div => simple(F::Div),
            BOp::Mod => simple(F::Mod),
            BOp::Concat => simple(F::Concat),
            BOp::Overlaps => simple(F::Overlaps),
            BOp::IsTrue => simple(F::IsTrue),
            BOp::IsFalse => simple(F::IsFalse),
            BOp::IsUnknown => simple(F::IsUnknown),
            BOp::IsSourceOf => simple(F::IsSourceOf),
            BOp::IsDestinationOf => simple(F::IsDestinationOf),
            BOp::IsAncestorOf => simple(F::IsAncestor),
            BOp::IsDescendantOf => simple(F::IsDescendant),
            BOp::LevelOf => simple(F::Level),
            BOp::InList => simple(F::InList),
            BOp::Like => simple(F::Like),
            BOp::SimilarTo => simple(F::Similar),
            BOp::LikeRegex => simple(F::LikeRegex),
            BOp::Subscript => simple(F::Subscript),
            BOp::AtTimeZone => simple(F::AtTimeZone),
            BOp::AtLocal => simple(F::AtLocal),
            BOp::Substring => simple(F::Substring),
            BOp::Overlay => simple(F::Overlay),
            BOp::Row => simple(F::Row),
            BOp::Array => simple(F::Array),
            BOp::List => simple(F::List),
            BOp::Between { symmetric } => simple(if *symmetric {
                F::BetweenSymmetric
            } else {
                F::Between
            }),
            _ => None,
        };
        let positive = if let Some(f) = func {
            let a = self.exprs(args, input)?;
            self.call(f, ty.clone(), a, e)?
        } else {
            match op {
                BOp::IsNull => {
                    let a = self.exprs(args, input)?;
                    let f = if negated { F::IsNotNull } else { F::IsNull };
                    return self.call(f, Type::Boolean, a, e);
                }
                BOp::IsDistinctFrom => {
                    let a = self.exprs(args, input)?;
                    let f = if negated {
                        F::IsNotDistinct
                    } else {
                        F::IsDistinct
                    };
                    return self.call(f, Type::Boolean, a, e);
                }
                BOp::Labeled(tree) => {
                    let x = self.expr_opt(args[0], input)?;
                    self.labeled(x, tree, e)?
                }
                BOp::IsTyped(t) => {
                    let mut a = self.exprs(args, input)?;
                    a.push(Arg::Type(t.clone()));
                    self.call(F::IsTyped, Type::Boolean, a, e)?
                }
                BOp::Member(name) => {
                    let mut a = self.exprs(args, input)?;
                    a.push(Arg::Name(name.clone()));
                    self.call(F::Member, ty.clone(), a, e)?
                }
                BOp::Extract(field) => {
                    let mut a = vec![Arg::Word(field.to_ascii_lowercase())];
                    a.extend(self.exprs(args, input)?);
                    self.call(F::Extract, ty.clone(), a, e)?
                }
                BOp::Trim(side) => {
                    let mut a = vec![Arg::Word(
                        side.as_deref().unwrap_or("BOTH").to_ascii_lowercase(),
                    )];
                    a.extend(self.exprs(args, input)?);
                    self.call(F::Trim, ty.clone(), a, e)?
                }
                BOp::CurrentDatetime(word) => {
                    let f = match word.to_ascii_uppercase().as_str() {
                        "CURRENT_DATE" => F::CurrentDate,
                        "CURRENT_TIME" => F::CurrentTime,
                        "CURRENT_TIMESTAMP" => F::CurrentTimestamp,
                        "LOCALTIME" => F::LocalTime,
                        _ => F::LocalTimestamp,
                    };
                    self.call(f, ty.clone(), vec![], e)?
                }
                BOp::Record(names) => {
                    let mut a = Vec::new();
                    for (n, x) in names.iter().zip(args) {
                        a.push(Arg::Name(n.clone()));
                        a.push(Arg::Expr(self.expr_opt(*x, input)?));
                    }
                    self.call(F::Record, ty.clone(), a, e)?
                }
                BOp::Case { operand, else_ } => {
                    self.case(args, *operand, *else_, ty.clone(), e, input)?
                }
                BOp::Has(path) | BOp::Navigate(path) => {
                    let d = self.expr_opt(args[0], input)?;
                    let steps = self.path(path, input)?;
                    let x = if matches!(op, BOp::Has(_)) {
                        Expr::Has {
                            arg: d,
                            strict: path.strict,
                            path: steps,
                        }
                    } else {
                        Expr::Navigate {
                            arg: d,
                            strict: path.strict,
                            path: steps,
                            ty: ty.clone(),
                        }
                    };
                    self.add(x, e)?
                }
                BOp::Typed { value, .. } => {
                    let text = value
                        .as_deref()
                        .ok_or_else(|| internal(span, "a typed literal with no value"))?;
                    let s = self.string_value(text, span)?;
                    self.typed_value(&ty, &s, e)?
                }
                BOp::Interval { value, qualifier } => {
                    let s = self.string_value(value, span)?;
                    let q = Qualifier::parse(qualifier).map_err(|m| internal(span, m))?;
                    let v = if q.is_year_month() {
                        IntervalYm::parse_qualified(&s, &q)
                            .ok()
                            .map(Value::IntervalYm)
                    } else {
                        IntervalDs::parse_qualified(&s, &q)
                            .ok()
                            .map(Value::IntervalDs)
                    };
                    match v {
                        Some(v) => self.lit(ty.clone(), Some(v), e)?,
                        // DB 37 decision 37: a literal that isn't a value fails when it runs.
                        None => self.failing_cast(&s, ty.clone(), e)?,
                    }
                }
                BOp::Default => self.call(F::Default, ty.clone(), vec![], e)?,
                _ => return Err(internal(span, format!("no lowering for {op:?}"))),
            }
        };
        if negated {
            self.call(F::Not, Type::Boolean, vec![Arg::Expr(positive)], e)
        } else {
            Ok(positive)
        }
    }

    /// `CASE`: a simple CASE's conditions are `eq(operand, w)`.
    fn case(
        &mut self,
        args: &[BExpr],
        operand: bool,
        else_: bool,
        ty: Type,
        e: BExpr,
        input: &mut Option<NodeId>,
    ) -> Result<ExprId> {
        let mut rest = args;
        let op = if operand {
            let o = self.expr_opt(args[0], input)?;
            rest = &args[1..];
            Some(o)
        } else {
            None
        };
        let (pairs, last) = if else_ {
            (&rest[..rest.len() - 1], rest.last())
        } else {
            (rest, None)
        };
        let mut a = Vec::new();
        for p in pairs.chunks(2) {
            let w = self.expr_opt(p[0], input)?;
            let c = match op {
                Some(o) => self.call(
                    Func::Eq,
                    Type::Boolean,
                    vec![Arg::Expr(o), Arg::Expr(w)],
                    p[0],
                )?,
                None => w,
            };
            a.push(Arg::Expr(c));
            a.push(Arg::Expr(self.expr_opt(p[1], input)?));
        }
        if let Some(l) = last {
            a.push(Arg::Expr(self.expr_opt(*l, input)?));
        }
        self.call(Func::Case, ty, a, e)
    }

    /// A path index, as the IR's `INT64`.
    fn index(&mut self, x: BExpr, input: &mut Option<NodeId>) -> Result<ExprId> {
        let i = self.expr_opt(x, input)?;
        if self.ir.expr_type(i) == Type::Int64 {
            return Ok(i);
        }
        self.add(
            Expr::Cast {
                arg: i,
                ty: Type::Int64,
            },
            x,
        )
    }

    fn path(&mut self, p: &DocPath, input: &mut Option<NodeId>) -> Result<Vec<PathStep>> {
        let mut out = Vec::new();
        for s in &p.steps {
            out.push(match s {
                DocStep::Member(n) => PathStep::Member(n.clone()),
                DocStep::Wildcard => PathStep::AnyMember,
                DocStep::Elements { indexes, filter } => {
                    let indexes = match indexes {
                        None => None,
                        Some(v) => {
                            let mut xs = Vec::new();
                            for (a, b) in v {
                                let a = self.index(*a, input)?;
                                let b = match b {
                                    Some(b) => Some(self.index(*b, input)?),
                                    None => None,
                                };
                                xs.push((a, b));
                            }
                            Some(xs)
                        }
                    };
                    let filter = match filter {
                        Some(f) => Some(self.expr_opt(*f, input)?),
                        None => None,
                    };
                    PathStep::Elements { indexes, filter }
                }
            });
        }
        Ok(out)
    }

    /// An aggregate call as `Aggregate`'s `aggs` (or a `Pivot` cell) writes it, defining `col`.
    pub fn agg_call(&mut self, e: BExpr, col: ColId, input: &mut NodeId) -> Result<AggCall> {
        let x = self.bexpr(e).clone();
        match &x.kind {
            ExprKind::Call {
                function,
                args,
                distinct,
                filter,
                order_by,
                within,
                over: None,
            } => {
                let mut a = Vec::new();
                for x in args {
                    a.push(Arg::Expr(self.expr(*x, input)?));
                }
                let filter = match filter {
                    Some(f) => Some(self.expr(*f, input)?),
                    None => None,
                };
                let mut keys: Vec<&bound::SortKey> = order_by.iter().collect();
                keys.extend(within.iter());
                let order = self.sort_keys(&keys, input)?;
                self.spans.calls.entry(col).or_insert(x.span);
                Ok(AggCall {
                    col,
                    func: function.name.to_ascii_lowercase(),
                    args: a,
                    distinct: *distinct,
                    filter,
                    order,
                })
            }
            _ => Err(internal(x.span, "an aggregate that isn't a call")),
        }
    }

    /// Sort keys over `input`: a key that isn't a column is computed by a `Project` under them.
    pub fn sort_keys(
        &mut self,
        keys: &[&bound::SortKey],
        input: &mut NodeId,
    ) -> Result<Vec<SortKey>> {
        let mut out = Vec::new();
        for k in keys {
            let col = self.as_column(k.expr, input)?;
            out.push(SortKey {
                col,
                desc: !k.ascending,
                // SQL's default: NULLS LAST ascending, NULLS FIRST descending (nulls sort as the largest values).
                nulls_first: k.nulls_first.unwrap_or(!k.ascending),
            });
        }
        Ok(out)
    }

    /// The column holding `e` over `input`'s rows: its own column, or one a `Project` over `input` computes.
    pub fn as_column(&mut self, e: BExpr, input: &mut NodeId) -> Result<ColId> {
        let x = self.expr(e, input)?;
        if let Expr::Col(c) = self.ir.expr(x) {
            return Ok(*c);
        }
        let span = self.bexpr(e).span;
        let b = self.bexpr(e).clone();
        let col = self.temp_col(self.ty(e), b.nullable, span)?;
        let mut out: Vec<OutItem> = self
            .outputs(*input)
            .into_iter()
            .map(|c| OutItem { col: c, expr: None })
            .collect();
        out.push(OutItem { col, expr: Some(x) });
        *input = self.node(Op::Project { out }, vec![*input], span)?;
        Ok(col)
    }

    /// A literal: its value of the bound type, or a cast of its text that fails when it runs (decision 37).
    fn literal(&mut self, text: &str, x: &bound::Expr, e: BExpr) -> Result<ExprId> {
        let ty = self.ty(e);
        let first = text.trim_start();
        let upper = first.to_ascii_uppercase();
        if upper == "NULL" {
            return self.lit(ty, None, e);
        }
        if upper == "UNKNOWN" {
            return self.lit(Type::Boolean, None, e);
        }
        if upper == "TRUE" || upper == "FALSE" {
            return self.lit(Type::Boolean, Some(Value::Boolean(upper == "TRUE")), e);
        }
        let toks = self.tokens(text);
        match toks.first().map(|t| t.0) {
            Some(Tok::BinaryString) => {
                let bytes = literal::binary(first.trim_end())
                    .map_err(|_| internal(x.span, "a binary string the binder accepted"))?;
                if ty == Type::Binary {
                    self.lit(ty, Some(Value::Binary(bytes)), e)
                } else {
                    let b = self.lit(Type::Binary, Some(Value::Binary(bytes)), e)?;
                    self.add(Expr::Cast { arg: b, ty }, e)
                }
            }
            Some(Tok::String | Tok::UnicodeString) => {
                let s = self.string_value(text, x.span)?;
                self.typed_value(&ty, &s, e)
            }
            Some(Tok::Exact | Tok::Approx) => {
                let t = number_text(first.trim_end());
                match Value::parse(&ty, &t) {
                    Ok(v) => self.lit(ty, Some(v), e),
                    Err(_) => self.failing_cast(&t, ty, e),
                }
            }
            _ => match Value::parse(&ty, first.trim_end()) {
                Ok(v) => self.lit(ty, Some(v), e),
                Err(_) => self.failing_cast(first.trim_end(), ty, e),
            },
        }
    }

    /// The tokens of a literal's text, with their text.
    fn tokens<'t>(&self, text: &'t str) -> Vec<(Tok, &'t str)> {
        lex_script(text)
            .into_iter()
            .filter(|t| t.kind != Tok::Eof)
            .map(|t| (t.kind, t.span.text(text)))
            .collect()
    }

    /// The value of a string literal's text.
    pub fn string_value(&self, text: &str, span: crate::Span) -> Result<String> {
        literal::string(text.trim())
            .map_err(|_| internal(span, "a string the binder accepted doesn't decode"))
    }

    /// `s` as a value of `ty`.
    fn typed_value(&mut self, ty: &Type, s: &str, e: BExpr) -> Result<ExprId> {
        if *ty == Type::Text {
            return self.lit(Type::Text, Some(Value::Text(s.to_string())), e);
        }
        // A repeated member fails when the cast runs (CQ-JSON-0001, decision 25at), not folded into a literal.
        if *ty == Type::Document
            && matches!(
                crossdb_types::document::Document::parse_unique(s),
                Ok((_, Some(_)))
            )
        {
            return self.failing_cast(s, ty.clone(), e);
        }
        match Value::parse(ty, s) {
            Ok(v) => self.lit(ty.clone(), Some(v), e),
            Err(_) => self.failing_cast(s, ty.clone(), e),
        }
    }

    /// `cast(lit(TEXT, s), ty)`: fails when it runs (`CQ-RUN-0003`, DB 37 decision 37).
    fn failing_cast(&mut self, s: &str, ty: Type, e: BExpr) -> Result<ExprId> {
        let t = self.lit(Type::Text, Some(Value::Text(s.to_string())), e)?;
        self.add(Expr::Cast { arg: t, ty }, e)
    }

    /// A subquery: an `Apply` over `input` (decisions 9 and 38).
    fn subquery(
        &mut self,
        kind: &SubqueryKind,
        rel: bound::RelId,
        operand: Option<BExpr>,
        e: BExpr,
        input: &mut Option<NodeId>,
    ) -> Result<ExprId> {
        let span = self.bexpr(e).span;
        if input.is_none() {
            return Err(internal(span, "a subquery where there are no input rows"));
        }
        let mut inner = self.rel(rel)?;
        let inner_col = self.outputs(inner).first().copied();
        match kind {
            SubqueryKind::Scalar | SubqueryKind::Array => {
                if matches!(kind, SubqueryKind::Array) {
                    let c = inner_col.ok_or_else(|| internal(span, "ARRAY of no column"))?;
                    let t = self.ty(e);
                    let arr = self.temp_col(t, false, span)?;
                    let agg = AggCall {
                        col: arr,
                        func: "array_agg".into(),
                        args: vec![Arg::Expr(self.ir_col(c, e)?)],
                        distinct: false,
                        filter: None,
                        order: vec![],
                    };
                    inner = self.node(
                        Op::Aggregate {
                            group: vec![],
                            sets: None,
                            grouping: None,
                            aggs: vec![agg],
                        },
                        vec![inner],
                        span,
                    )?;
                }
                let out = self.temp_col(self.ty(e), true, span)?;
                self.apply(
                    ApplyKind::Scalar,
                    None,
                    Some(out),
                    inner,
                    input.as_mut().expect("checked"),
                    span,
                )?;
                self.add(Expr::Col(out), e)
            }
            SubqueryKind::Exists => {
                let on = self.lit(Type::Boolean, Some(Value::Boolean(true)), e)?;
                self.mark(on, inner, e, input)
            }
            SubqueryKind::In | SubqueryKind::Quantified(..) => {
                let c = inner_col.ok_or_else(|| internal(span, "IN over no column"))?;
                let x = operand.ok_or_else(|| internal(span, "IN with no operand"))?;
                let lhs = self.expr_opt(x, input)?;
                let rhs = self.ir_col(c, e)?;
                // The binder unified the operand with the subquery's column; cast the column to that type.
                let want = self.ir.expr_type(lhs);
                let rhs = if self.ir.column(c).ty == want {
                    rhs
                } else {
                    self.add(Expr::Cast { arg: rhs, ty: want }, e)?
                };
                let (f, all) = match kind {
                    SubqueryKind::Quantified(op, q) => {
                        (cmp(op, span)?, q.eq_ignore_ascii_case("ALL"))
                    }
                    _ => (Func::Eq, false),
                };
                let cond = self.call(f, Type::Boolean, vec![Arg::Expr(lhs), Arg::Expr(rhs)], e)?;
                if all {
                    // `x op ALL q` is not(mark(on(not(op(x, #c))))).
                    let neg = self.call(Func::Not, Type::Boolean, vec![Arg::Expr(cond)], e)?;
                    let m = self.mark(neg, inner, e, input)?;
                    self.call(Func::Not, Type::Boolean, vec![Arg::Expr(m)], e)
                } else {
                    self.mark(cond, inner, e, input)
                }
            }
        }
    }

    fn ir_col(&mut self, c: ColId, at: BExpr) -> Result<ExprId> {
        self.add(Expr::Col(c), at)
    }

    fn mark(
        &mut self,
        on: ExprId,
        inner: NodeId,
        e: BExpr,
        input: &mut Option<NodeId>,
    ) -> Result<ExprId> {
        let span = self.bexpr(e).span;
        let out = self.temp_col(Type::Boolean, true, span)?;
        let n = input.as_mut().expect("checked");
        self.apply(ApplyKind::Mark, Some(on), Some(out), inner, n, span)?;
        self.add(Expr::Col(out), e)
    }

    /// `Apply(kind) *input inner`, its params the inner side's references to `*input`'s columns (and to the
    /// condition's).
    pub fn apply(
        &mut self,
        kind: ApplyKind,
        on: Option<ExprId>,
        out: Option<ColId>,
        inner: NodeId,
        input: &mut NodeId,
        span: crate::Span,
    ) -> Result<()> {
        let outer = ColSet::from_cols(self.outputs(*input));
        let params: Vec<ColId> = self
            .ir
            .node(inner)
            .props
            .outer
            .intersect(&outer)
            .iter()
            .collect();
        *input = self.node(
            Op::Apply {
                kind,
                params,
                on,
                out,
            },
            vec![*input, inner],
            span,
        )?;
        Ok(())
    }
}

/// A comparison operator's predicate.
fn cmp(op: &BOp, span: crate::Span) -> Result<Func> {
    Ok(match op {
        BOp::Eq => Func::Eq,
        BOp::NotEq => Func::Ne,
        BOp::Lt => Func::Lt,
        BOp::Gt => Func::Gt,
        BOp::LtEq => Func::Le,
        BOp::GtEq => Func::Ge,
        _ => return Err(internal(span, format!("{op:?} is not a comparison"))),
    })
}

/// A numeric literal's text in the canonical form values parse (wiki CrossDB-CrossQL-Reference, "Literals"): no
/// leading zeros, a `0` before a leading point and no trailing point, so `.5` is `0.5`, `1.` is `1` and `007` is
/// `7`. An exponent is kept as written.
fn number_text(text: &str) -> String {
    let (mantissa, exponent) = match text.find(['e', 'E']) {
        Some(i) => text.split_at(i),
        None => (text, ""),
    };
    let (int, frac) = match mantissa.split_once('.') {
        Some((i, f)) => (i, f),
        None => (mantissa, ""),
    };
    let int = int.trim_start_matches('0');
    let mut out = String::with_capacity(text.len() + 1);
    out.push_str(if int.is_empty() { "0" } else { int });
    if !frac.is_empty() {
        out.push('.');
        out.push_str(frac);
    }
    out.push_str(exponent);
    out
}

#[cfg(test)]
mod number_tests {
    use super::number_text;

    #[test]
    fn numbers_are_made_canonical() {
        for (given, canonical) in [
            ("12", "12"),
            ("12.5", "12.5"),
            (".5", "0.5"),
            ("1.", "1"),
            ("007", "7"),
            ("0", "0"),
            ("0.50", "0.50"),
            ("1.5E3", "1.5E3"),
            (".5e-2", "0.5e-2"),
        ] {
            assert_eq!(number_text(given), canonical, "{given}");
        }
    }
}
