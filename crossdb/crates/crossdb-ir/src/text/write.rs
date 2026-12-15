//! The canonical writer.

use super::{HEADER, WriteOptions};
use crate::expr::{Arg, Expr, PathStep};
use crate::graph::{
    GraphItem, InsertElement, LabelExpr, PathPattern, PathPrefix, PathTerm, Search,
};
use crate::id::{ColId, ColSet, ExprId, NodeId};
use crate::ir::Ir;
use crate::op::{
    AggCall, Behavior, Direction, FrameBound, Hop, HopCount, JtCol, MergeAction, Op, OutItem,
    PathSelect, QName, RepeatUnit, SetMap, SortKey, WinCall, write_dquoted, write_ident,
    write_squoted,
};
use crate::props::Props;
use crossdb_types::value::element_text;

/// Printed numbers for nodes and columns, indexed by arena id. Zero means "not numbered".
pub(crate) struct Numbering {
    pub node: Vec<u32>,
    pub col: Vec<u32>,
}

impl Numbering {
    /// The canonical numbering: nodes in post-order from the returned nodes, each input before its consumer,
    /// shared nodes at their first visit; columns in the order their defining nodes print them.
    pub fn canonical(ir: &Ir) -> (Numbering, Vec<NodeId>) {
        let mut n = Numbering {
            node: vec![0; ir.node_count()],
            col: vec![0; ir.col_count()],
        };
        let mut order = Vec::new();
        for root in ir.returns().unwrap_or(&[]) {
            // Iterative post-order, so deep plans can't exhaust the stack.
            let mut stack = vec![(*root, 0usize)];
            while let Some((id, next)) = stack.pop() {
                if n.node[id.index()] != 0 {
                    continue;
                }
                let inputs = &ir.node(id).inputs;
                if next < inputs.len() {
                    stack.push((id, next + 1));
                    let child = inputs[next];
                    if n.node[child.index()] == 0 {
                        stack.push((child, 0));
                    }
                } else {
                    order.push(id);
                    n.node[id.index()] = order.len() as u32;
                }
            }
        }
        let mut next_col = 0u32;
        for id in &order {
            for c in ir.defined_cols(*id) {
                next_col += 1;
                n.col[c.index()] = next_col;
            }
        }
        (n, order)
    }

    fn c(&self, c: ColId) -> u32 {
        self.col[c.index()]
    }
}

/// Prints one IR with a given numbering. The reader uses the same printer to check property lines.
pub(crate) struct Printer<'a> {
    pub ir: &'a Ir,
    pub num: &'a Numbering,
    pub names: bool,
    /// Print a stored column as `table.column` instead of `#n` (DB 46's plan predicates; never in IR text).
    pub base_names: bool,
}

pub(crate) fn write(ir: &Ir, opts: WriteOptions) -> String {
    let (num, order) = Numbering::canonical(ir);
    let p = Printer {
        ir,
        num: &num,
        names: opts.names,
        base_names: false,
    };
    let mut out = String::new();
    out.push_str(HEADER);
    out.push('\n');
    let mut params: Vec<_> = ir.params().collect();
    params.sort_by_key(|a| param_order(&a.1.marker));
    for (_, prm) in params {
        out.push_str("param ");
        write_marker(&mut out, &prm.marker);
        out.push_str(&format!(" {} {}\n", prm.ty, nullability(prm.nullable)));
    }
    let mut cols: Vec<ColId> = (0..ir.col_count() as u32)
        .map(ColId)
        .filter(|c| num.c(*c) != 0)
        .collect();
    cols.sort_by_key(|c| num.c(*c));
    for c in cols {
        out.push_str(&p.col_line(c));
        out.push('\n');
    }
    for id in &order {
        out.push_str(&p.node_line(*id));
        out.push('\n');
        if opts.props {
            out.push_str(&p.props_line(&ir.node(*id).props));
            out.push('\n');
        }
    }
    let rets: Vec<String> = ir
        .returns()
        .unwrap_or(&[])
        .iter()
        .map(|r| p.node_ref(*r))
        .collect();
    out.push_str(&format!("return {}\n", rets.join(", ")));
    out
}

/// Positional markers by number, then named ones by name.
fn param_order(m: &str) -> (u8, usize, String) {
    if super::read::is_number_marker(m) {
        (0, m.len(), m.to_owned())
    } else {
        (1, 0, m.to_owned())
    }
}

/// `$` and the marker: a number or plain name as is, any other name in double quotes.
pub(crate) fn write_marker(out: &mut String, m: &str) {
    out.push('$');
    if super::read::is_number_marker(m) {
        out.push_str(m);
    } else {
        crate::op::write_ident(out, m);
    }
}

fn nullability(nullable: bool) -> &'static str {
    if nullable { "null" } else { "not-null" }
}

impl Printer<'_> {
    pub fn node_ref(&self, n: NodeId) -> String {
        format!("%{}", self.num.node[n.index()])
    }

    pub fn col(&self, c: ColId) -> String {
        if self.base_names
            && let Some((t, col)) = &self.ir.column(c).base
        {
            let mut s = t.0.join(".");
            s.push('.');
            s.push_str(col);
            return s;
        }
        format!("#{}", self.num.c(c))
    }

    fn col_line(&self, c: ColId) -> String {
        let col = self.ir.column(c);
        let mut s = format!("col {} ", self.col(c));
        write_dquoted(&mut s, if self.names { &col.name } else { "" });
        s.push_str(&format!(" {} {}", col.ty, nullability(col.nullable)));
        if let Some(coll) = &col.collation {
            s.push_str(" collate ");
            write_dquoted(&mut s, coll);
        }
        if let Some((t, c)) = &col.base {
            s.push_str(&format!(" base {t}."));
            write_ident(&mut s, c);
        }
        s
    }

    fn cols(&self, cs: &[ColId]) -> String {
        cs.iter()
            .map(|c| self.col(*c))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// A set, sorted by printed number.
    fn set(&self, s: &ColSet) -> String {
        let mut v: Vec<u32> = s.iter().map(|c| self.num.c(c)).collect();
        v.sort_unstable();
        format!(
            "({})",
            v.iter()
                .map(|n| format!("#{n}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }

    fn sorted_sets(&self, sets: &[ColSet]) -> Vec<String> {
        let mut v: Vec<(Vec<u32>, String)> = sets
            .iter()
            .map(|s| {
                let mut k: Vec<u32> = s.iter().map(|c| self.num.c(c)).collect();
                k.sort_unstable();
                (k, self.set(s))
            })
            .collect();
        v.sort();
        v.into_iter().map(|x| x.1).collect()
    }

    fn sort_keys(&self, ks: &[SortKey]) -> String {
        ks.iter()
            .map(|k| {
                format!(
                    "{} {} {}",
                    self.col(k.col),
                    if k.desc { "desc" } else { "asc" },
                    if k.nulls_first {
                        "nulls-first"
                    } else {
                        "nulls-last"
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn expr(&self, e: ExprId) -> String {
        let mut s = String::new();
        self.expr_into(&mut s, e);
        s
    }

    fn expr_into(&self, s: &mut String, e: ExprId) {
        match self.ir.expr(e) {
            Expr::Col(c) => s.push_str(&self.col(*c)),
            Expr::Param(p) => write_marker(s, &self.ir.param(*p).marker),
            Expr::Lit { ty, value: Some(v) } => {
                s.push_str(&format!("lit({ty}, {})", element_text(Some(v))))
            }
            Expr::Lit { ty, value: None } => s.push_str(&format!("null({ty})")),
            Expr::Call { func, ty, args } => {
                s.push_str(&func.name());
                if !func.is_predicate() {
                    s.push_str(&format!("<{ty}>"));
                }
                self.args_into(s, args);
            }
            Expr::Cast { arg, ty } => {
                s.push_str("cast(");
                self.expr_into(s, *arg);
                s.push_str(&format!(", {ty})"));
            }
            Expr::Collate { arg, collation } => {
                s.push_str("collate(");
                self.expr_into(s, *arg);
                s.push_str(", ");
                write_dquoted(s, collation);
                s.push(')');
            }
            Expr::Navigate {
                arg,
                strict,
                path,
                ty,
            } => {
                s.push_str(&format!("navigate<{ty}>("));
                self.path_call_into(s, *arg, *strict, path);
            }
            Expr::Has { arg, strict, path } => {
                s.push_str("has(");
                self.path_call_into(s, *arg, *strict, path);
            }
            Expr::Current => s.push('@'),
            Expr::Legacy { text, .. } => {
                s.push_str("legacy(");
                write_squoted(s, text);
                s.push(')');
            }
        }
    }

    fn path_call_into(&self, s: &mut String, arg: ExprId, strict: bool, path: &[PathStep]) {
        self.expr_into(s, arg);
        s.push_str(if strict { ", strict, " } else { ", lax, " });
        self.path_into(s, path);
        s.push(')');
    }

    /// A document path: its steps with no spaces between them.
    pub fn path_into(&self, s: &mut String, path: &[PathStep]) {
        for step in path {
            match step {
                PathStep::Member(n) => {
                    s.push('.');
                    write_ident(s, n);
                }
                PathStep::AnyMember => s.push_str(".*"),
                PathStep::Elements { indexes, filter } => {
                    s.push('[');
                    match indexes {
                        None => s.push('*'),
                        Some(ix) => {
                            for (i, (a, b)) in ix.iter().enumerate() {
                                if i > 0 {
                                    s.push_str(", ");
                                }
                                self.expr_into(s, *a);
                                if let Some(b) = b {
                                    s.push_str(" to ");
                                    self.expr_into(s, *b);
                                }
                            }
                        }
                    }
                    if let Some(f) = filter {
                        s.push_str(" where ");
                        self.expr_into(s, *f);
                    }
                    s.push(']');
                }
            }
        }
    }

    fn arg_into(&self, s: &mut String, a: &Arg) {
        match a {
            Arg::Expr(e) => self.expr_into(s, *e),
            Arg::Word(w) => s.push_str(w),
            Arg::Name(n) => write_squoted(s, n),
            Arg::Type(t) => s.push_str(&t.to_string()),
            Arg::Group(n, xs) => {
                s.push_str(n);
                self.args_into(s, xs);
            }
        }
    }

    fn args_into(&self, s: &mut String, args: &[Arg]) {
        s.push('(');
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            self.arg_into(s, a);
        }
        s.push(')');
    }

    fn expr_args_into(&self, s: &mut String, args: &[ExprId]) {
        s.push('(');
        s.push_str(&self.exprs(args));
        s.push(')');
    }

    fn labels(l: &LabelExpr) -> String {
        let mut s = String::new();
        Self::labels_into(&mut s, l, 0);
        s
    }

    /// `<labels>, <direction>`: an `Expand` or `PathSearch` edge.
    fn edge(l: &LabelExpr, dir: Direction) -> String {
        format!("{}, {}", Self::labels(l), dir.word())
    }

    fn hop_count(&self, c: HopCount) -> String {
        match c {
            HopCount::Lit(n) => n.to_string(),
            HopCount::Expr(e) => self.expr(e),
        }
    }

    /// One `steps` hop.
    fn hop(&self, h: &Hop) -> String {
        let mut p = vec![
            format!("edge({})", Self::edge(&h.label, h.dir)),
            format!("to({})", self.col(h.to)),
        ];
        if let Some(v) = h.via {
            p.push(format!("via({})", self.col(v)));
        }
        if let Some(e) = h.edge_where {
            p.push(format!("edge-where({})", self.expr(e)));
        }
        if let Some(l) = &h.to_labels {
            p.push(format!("to-labels({})", Self::labels(l)));
        }
        if let Some(e) = h.to_where {
            p.push(format!("to-where({})", self.expr(e)));
        }
        format!("hop({})", p.join(", "))
    }

    fn labels_into(s: &mut String, l: &LabelExpr, ctx: u8) {
        let prec = match l {
            LabelExpr::Or(_) => 1,
            LabelExpr::And(_) => 2,
            LabelExpr::Not(_) => 3,
            _ => 4,
        };
        if prec < ctx {
            s.push('(');
        }
        match l {
            LabelExpr::Name(n) => write_ident(s, n),
            LabelExpr::Wildcard => s.push('%'),
            LabelExpr::Not(x) => {
                s.push('!');
                Self::labels_into(s, x, 3);
            }
            LabelExpr::And(xs) | LabelExpr::Or(xs) => {
                let sep = if prec == 1 { "|" } else { "&" };
                for (i, x) in xs.iter().enumerate() {
                    if i > 0 {
                        s.push_str(sep);
                    }
                    Self::labels_into(s, x, prec);
                }
            }
        }
        if prec < ctx {
            s.push(')');
        }
    }

    fn prefix(&self, p: &PathPrefix) -> String {
        let mut v = Vec::new();
        match p.search {
            None => {}
            Some(Search::All) => v.push("all".to_owned()),
            Some(Search::Any(None)) => v.push("any".to_owned()),
            Some(Search::Any(Some(k))) => v.push(format!("any {}", self.expr(k))),
            Some(Search::AllShortest) => v.push("all-shortest".to_owned()),
            Some(Search::AnyShortest) => v.push("any-shortest".to_owned()),
            Some(Search::Shortest(k)) => v.push(format!("shortest {}", self.expr(k))),
            Some(Search::ShortestGroups(k)) => v.push(format!("shortest {} groups", self.expr(k))),
        }
        if let Some(m) = p.mode {
            v.push(m.word().to_owned());
        }
        v.join(" ")
    }

    fn pattern(&self, p: &PathPattern) -> String {
        let mut s = String::new();
        if let Some(v) = p.var {
            s.push_str(&format!("{} = ", self.col(v)));
        }
        if let Some(x) = &p.prefix {
            s.push_str(&self.prefix(x));
            s.push(' ');
        }
        self.term_into(&mut s, &p.term);
        s
    }

    fn element_body(
        &self,
        s: &mut String,
        col: crate::id::ColId,
        labels: &Option<LabelExpr>,
        filter: Option<ExprId>,
    ) {
        s.push_str(&self.col(col));
        if let Some(l) = labels {
            s.push_str(" :");
            Self::labels_into(s, l, 0);
        }
        if let Some(f) = filter {
            s.push_str(" where(");
            self.expr_into(s, f);
            s.push(')');
        }
    }

    fn term_into(&self, s: &mut String, t: &PathTerm) {
        match t {
            PathTerm::Node(e) => {
                s.push('(');
                self.element_body(s, e.col, &e.labels, e.filter);
                s.push(')');
            }
            PathTerm::Edge(e, dir) => {
                let (a, b) = dir.delims();
                s.push_str(a);
                self.element_body(s, e.col, &e.labels, e.filter);
                s.push_str(b);
            }
            PathTerm::Concat(ts) => ts.iter().for_each(|x| self.term_into(s, x)),
            PathTerm::Union(ts) | PathTerm::Multiset(ts) => {
                let sep = if matches!(t, PathTerm::Union(_)) {
                    " | "
                } else {
                    " |+| "
                };
                for (i, x) in ts.iter().enumerate() {
                    if i > 0 {
                        s.push_str(sep);
                    }
                    self.term_into(s, x);
                }
            }
            PathTerm::Quantified { term, min, max } => {
                self.term_into(s, term);
                let max = max.map_or("inf".to_owned(), |m| m.to_string());
                s.push_str(&format!("{{{min},{max}}}"));
            }
            PathTerm::Paren {
                var,
                mode,
                term,
                filter,
            } => {
                if let Some(v) = var {
                    s.push_str(&format!("{} = ", self.col(*v)));
                }
                s.push('(');
                if let Some(m) = mode {
                    s.push_str(m.word());
                    s.push(' ');
                }
                self.term_into(s, term);
                if let Some(f) = filter {
                    s.push_str(" where(");
                    self.expr_into(s, *f);
                    s.push(')');
                }
                s.push(')');
            }
        }
    }

    fn prop_map(&self, props: &[(String, ExprId)]) -> String {
        format!("{{{}}}", self.named_exprs(props))
    }

    fn insert_element(&self, e: &InsertElement) -> String {
        let mut s = String::new();
        let (a, b) = match e.dir {
            None => ("(", ")"),
            Some(d) => d.delims(),
        };
        s.push_str(a);
        s.push_str(&self.col(e.col));
        if !e.labels.is_empty() {
            s.push_str(" :");
            let ls: Vec<String> = e.labels.iter().map(|l| Self::ident(l)).collect();
            s.push_str(&ls.join("&"));
        }
        if !e.props.is_empty() {
            s.push(' ');
            s.push_str(&self.prop_map(&e.props));
        }
        s.push_str(b);
        s
    }

    fn graph_item(&self, i: &GraphItem) -> String {
        match i {
            GraphItem::InsertPath(es) => es.iter().map(|e| self.insert_element(e)).collect(),
            GraphItem::SetProperty { var, prop, value } => {
                format!(
                    "{}.{} := {}",
                    self.col(*var),
                    Self::ident(prop),
                    self.expr(*value)
                )
            }
            GraphItem::SetAll { var, props } => {
                format!("{} := {}", self.col(*var), self.prop_map(props))
            }
            GraphItem::SetLabel { var, label } | GraphItem::RemoveLabel { var, label } => {
                format!("{} :{}", self.col(*var), Self::ident(label))
            }
            GraphItem::RemoveProperty { var, prop } => {
                format!("{}.{}", self.col(*var), Self::ident(prop))
            }
            GraphItem::Delete(e) => self.expr(*e),
        }
    }

    fn behavior(&self, b: &Behavior) -> String {
        match b {
            Behavior::Default(e) => format!("default, {}", self.expr(*e)),
            _ => b.word().to_owned(),
        }
    }

    fn jt_col(&self, c: &JtCol) -> String {
        match c {
            JtCol::Ordinality(c) => format!("{} ordinality", self.col(*c)),
            JtCol::Regular {
                col,
                path,
                exists,
                format_json,
                wrapper,
                quotes,
                on_empty,
                on_error,
            } => {
                let mut v = vec![self.col(*col)];
                if let Some(p) = path {
                    v.push(format!("path({})", self.expr(*p)));
                }
                if *exists {
                    v.push("exists".to_owned());
                }
                if *format_json {
                    v.push("format-json".to_owned());
                }
                if let Some(w) = wrapper {
                    v.push(format!("wrapper({})", w.word()));
                }
                if let Some(q) = quotes {
                    v.push(format!("quotes({})", q.word()));
                }
                if let Some(b) = on_empty {
                    v.push(format!("on-empty({})", self.behavior(b)));
                }
                if let Some(b) = on_error {
                    v.push(format!("on-error({})", self.behavior(b)));
                }
                v.join(" ")
            }
            JtCol::Nested { path, cols } => {
                format!(
                    "nested(path({}) cols({}))",
                    self.expr(*path),
                    self.jt_cols(cols)
                )
            }
        }
    }

    fn jt_cols(&self, cs: &[JtCol]) -> String {
        cs.iter()
            .map(|c| self.jt_col(c))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn exprs(&self, es: &[ExprId]) -> String {
        es.iter()
            .map(|e| self.expr(*e))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn out_items(&self, out: &[OutItem]) -> String {
        out.iter()
            .map(|o| match o.expr {
                None => self.col(o.col),
                Some(e) => format!("{} := {}", self.col(o.col), self.expr(e)),
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn agg(&self, a: &AggCall) -> String {
        let mut s = format!("{} := ", self.col(a.col));
        write_ident(&mut s, &a.func);
        self.args_into(&mut s, &a.args);
        if a.distinct {
            s.push_str(" distinct");
        }
        if let Some(f) = a.filter {
            s.push_str(&format!(" filter({})", self.expr(f)));
        }
        if !a.order.is_empty() {
            s.push_str(&format!(" order({})", self.sort_keys(&a.order)));
        }
        s
    }

    fn win(&self, w: &WinCall) -> String {
        let mut s = format!("{} := ", self.col(w.col));
        write_ident(&mut s, &w.func);
        self.expr_args_into(&mut s, &w.args);
        s.push_str(&format!(
            " over(partition({}) order({})",
            self.cols(&w.partition),
            self.sort_keys(&w.order)
        ));
        if let Some(f) = &w.frame {
            s.push_str(&format!(
                " frame({}, {}, {}",
                f.units.word(),
                self.bound(&f.start),
                self.bound(&f.end)
            ));
            if let Some(x) = f.exclude {
                s.push_str(&format!(", exclude({})", x.word()));
            }
            s.push(')');
        }
        s.push(')');
        s
    }

    fn bound(&self, b: &FrameBound) -> String {
        match b {
            FrameBound::UnboundedPreceding => "unbounded-preceding".to_owned(),
            FrameBound::Preceding(e) => format!("preceding({})", self.expr(*e)),
            FrameBound::CurrentRow => "current-row".to_owned(),
            FrameBound::Following(e) => format!("following({})", self.expr(*e)),
            FrameBound::UnboundedFollowing => "unbounded-following".to_owned(),
        }
    }

    fn map(&self, m: &[SetMap]) -> String {
        m.iter()
            .map(|x| format!("({}) -> {}", self.cols(&x.sources), self.col(x.target)))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn strings(&self, v: &[String]) -> String {
        let mut s = String::new();
        for (i, x) in v.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            write_squoted(&mut s, x);
        }
        s
    }

    fn named_exprs(&self, v: &[(String, ExprId)]) -> String {
        v.iter()
            .map(|(n, e)| {
                let mut s = String::new();
                write_ident(&mut s, n);
                format!("{s} := {}", self.expr(*e))
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn squote(s: &str) -> String {
        let mut o = String::new();
        write_squoted(&mut o, s);
        o
    }

    fn ident(s: &str) -> String {
        let mut o = String::new();
        write_ident(&mut o, s);
        o
    }

    /// A node's line: `%n = Op inputs fields`.
    pub fn node_line(&self, id: NodeId) -> String {
        let node = self.ir.node(id);
        let mut parts: Vec<String> = vec![format!("{} = {}", self.node_ref(id), node.op.name())];
        parts.extend(node.inputs.iter().map(|i| self.node_ref(*i)));
        let flag = |parts: &mut Vec<String>, on: bool, word: &str| {
            if on {
                parts.push(word.to_owned());
            }
        };
        match &node.op {
            Op::Scan {
                table,
                cols,
                rowid,
                keys,
                fds,
            } => {
                field(&mut parts, "table", table.to_string());
                field(&mut parts, "cols", self.cols(cols));
                if let Some(r) = rowid {
                    field(&mut parts, "rowid", self.col(*r));
                }
                if !keys.is_empty() {
                    field(&mut parts, "keys", self.sorted_sets(keys).join(", "));
                }
                if !fds.is_empty() {
                    let v: Vec<String> = fds
                        .iter()
                        .map(|(l, r)| format!("{} -> {}", self.set(l), self.set(r)))
                        .collect();
                    field(&mut parts, "fds", v.join(", "));
                }
            }
            Op::Values { cols, rows } => {
                field(&mut parts, "cols", self.cols(cols));
                let v: Vec<String> = rows
                    .iter()
                    .map(|r| format!("({})", self.exprs(r)))
                    .collect();
                field(&mut parts, "rows", v.join(", "));
            }
            Op::Filter { pred } => field(&mut parts, "pred", self.expr(*pred)),
            Op::Project { out } => field(&mut parts, "out", self.out_items(out)),
            Op::Join { kind, on } => {
                field(&mut parts, "kind", kind.word().to_owned());
                if let Some(e) = on {
                    field(&mut parts, "on", self.expr(*e));
                }
            }
            Op::Apply {
                kind,
                params,
                on,
                out,
            } => {
                field(&mut parts, "kind", kind.word().to_owned());
                field(&mut parts, "params", self.cols(params));
                if let Some(e) = on {
                    field(&mut parts, "on", self.expr(*e));
                }
                if let Some(o) = out {
                    field(&mut parts, "out", self.col(*o));
                }
            }
            Op::Aggregate {
                group,
                sets,
                grouping,
                aggs,
            } => {
                field(&mut parts, "group", self.cols(group));
                if let Some(sets) = sets {
                    let v: Vec<String> =
                        sets.iter().map(|s| format!("({})", self.cols(s))).collect();
                    field(&mut parts, "sets", v.join(", "));
                }
                if let Some(g) = grouping {
                    field(&mut parts, "grouping", self.col(*g));
                }
                field(
                    &mut parts,
                    "aggs",
                    aggs.iter()
                        .map(|a| self.agg(a))
                        .collect::<Vec<_>>()
                        .join(", "),
                );
            }
            Op::Window { funcs } => field(
                &mut parts,
                "funcs",
                funcs
                    .iter()
                    .map(|w| self.win(w))
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            Op::Sort { keys } => field(&mut parts, "keys", self.sort_keys(keys)),
            Op::Limit {
                count,
                offset,
                ties,
            } => {
                if let Some(c) = count {
                    field(&mut parts, "count", self.expr(*c));
                }
                if let Some(o) = offset {
                    field(&mut parts, "offset", self.expr(*o));
                }
                flag(&mut parts, *ties, "ties");
            }
            Op::Distinct { on } => {
                if let Some(on) = on {
                    field(&mut parts, "on", self.cols(on));
                }
            }
            Op::SetOp { kind, all, map } => {
                field(&mut parts, "kind", kind.word().to_owned());
                parts.push(if *all { "all" } else { "distinct" }.to_owned());
                parts.push(format!("map({})", self.map(map)));
            }
            Op::RecursiveUnion {
                all,
                work,
                map,
                search,
                cycle,
            } => {
                parts.push(if *all { "all" } else { "distinct" }.to_owned());
                parts.push(format!("work({})", self.cols(work)));
                parts.push(format!("map({})", self.map(map)));
                if let Some(s) = search {
                    parts.push(format!(
                        "search({}, by({}), set({}))",
                        if s.depth_first { "depth" } else { "breadth" },
                        self.cols(&s.by),
                        self.col(s.set)
                    ));
                }
                if let Some(c) = cycle {
                    let mark = match c.mark {
                        Some((v, d)) => format!(", mark({}, {})", self.expr(v), self.expr(d)),
                        None => String::new(),
                    };
                    parts.push(format!(
                        "cycle(by({}), set({}){mark}, using({}))",
                        self.cols(&c.by),
                        self.col(c.set),
                        self.col(c.using)
                    ));
                }
            }
            Op::WorkTable { cols } => field(&mut parts, "cols", self.cols(cols)),
            Op::Sample {
                method,
                percent,
                seed,
            } => {
                field(&mut parts, "method", method.word().to_owned());
                field(&mut parts, "percent", self.expr(*percent));
                if let Some(s) = seed {
                    field(&mut parts, "seed", self.expr(*s));
                }
            }
            Op::Pivot {
                group,
                pivot,
                cells,
            } => {
                field(&mut parts, "group", self.cols(group));
                field(&mut parts, "for", self.col(*pivot));
                let v: Vec<String> = cells
                    .iter()
                    .map(|c| format!("({}, {})", self.expr(c.value), self.agg(&c.agg)))
                    .collect();
                field(&mut parts, "cells", v.join(", "));
            }
            Op::Unpivot {
                groups,
                values,
                name,
                include_nulls,
            } => {
                let g: Vec<String> = groups
                    .iter()
                    .map(|g| format!("({}) {}", self.cols(&g.cols), self.expr(g.label)))
                    .collect();
                field(&mut parts, "groups", g.join(", "));
                field(&mut parts, "values", self.cols(values));
                field(&mut parts, "name", self.col(*name));
                flag(&mut parts, *include_nulls, "include-nulls");
            }
            Op::MatchRecognize {
                partition,
                order,
                measures,
                rows,
                skip,
                mode,
                pattern,
                subsets,
                define,
            } => {
                field(&mut parts, "partition", self.cols(partition));
                field(&mut parts, "order", self.sort_keys(order));
                let m: Vec<String> = measures
                    .iter()
                    .map(|(c, e)| format!("{} := {}", self.col(*c), self.expr(*e)))
                    .collect();
                field(&mut parts, "measures", m.join(", "));
                field(&mut parts, "rows", rows.word().to_owned());
                field(&mut parts, "skip", Self::squote(skip));
                if let Some(m) = mode {
                    field(&mut parts, "mode", m.word().to_owned());
                }
                field(&mut parts, "pattern", pattern.text());
                if !subsets.is_empty() {
                    let s: Vec<String> = subsets
                        .iter()
                        .map(|(n, vs)| {
                            let vs: Vec<String> = vs.iter().map(|v| Self::ident(v)).collect();
                            format!("{} := ({})", Self::ident(n), vs.join(", "))
                        })
                        .collect();
                    field(&mut parts, "subsets", s.join(", "));
                }
                let d: Vec<String> = define
                    .iter()
                    .map(|(n, e)| format!("{} := {}", Self::ident(n), self.expr(*e)))
                    .collect();
                field(&mut parts, "define", d.join(", "));
            }
            Op::Assert { cond, payload } => {
                field(&mut parts, "cond", self.expr(*cond));
                if !payload.is_empty() {
                    field(&mut parts, "payload", self.exprs(payload));
                }
            }
            Op::Choose { when, map } => {
                field(&mut parts, "when", self.exprs(when));
                field(&mut parts, "map", self.map(map));
            }
            Op::Match {
                graph,
                pattern,
                keep,
                match_mode,
                filter,
                optional,
            } => {
                field(&mut parts, "graph", graph.to_string());
                let v: Vec<String> = pattern.iter().map(|p| self.pattern(p)).collect();
                field(&mut parts, "pattern", v.join(", "));
                if let Some(k) = keep {
                    field(&mut parts, "keep", self.prefix(k));
                }
                if let Some(m) = match_mode {
                    field(&mut parts, "match-mode", m.word().to_owned());
                }
                if let Some(f) = filter {
                    field(&mut parts, "where", self.expr(*f));
                }
                flag(&mut parts, *optional, "optional");
            }
            Op::NodeScan {
                graph,
                node,
                labels,
                filter,
                optional,
            } => {
                field(&mut parts, "graph", graph.to_string());
                field(&mut parts, "node", self.col(*node));
                if let Some(l) = labels {
                    field(&mut parts, "labels", Self::labels(l));
                }
                if let Some(f) = filter {
                    field(&mut parts, "where", self.expr(*f));
                }
                flag(&mut parts, *optional, "optional");
            }
            Op::Expand {
                graph,
                from,
                label,
                dir,
                to,
                via,
                edge_where,
                to_labels,
                to_where,
                optional,
            } => {
                field(&mut parts, "graph", graph.to_string());
                field(&mut parts, "from", self.col(*from));
                field(&mut parts, "edge", Self::edge(label, *dir));
                field(&mut parts, "to", self.col(*to));
                if let Some(v) = via {
                    field(&mut parts, "via", self.col(*v));
                }
                if let Some(e) = edge_where {
                    field(&mut parts, "edge-where", self.expr(*e));
                }
                if let Some(l) = to_labels {
                    field(&mut parts, "to-labels", Self::labels(l));
                }
                if let Some(e) = to_where {
                    field(&mut parts, "to-where", self.expr(*e));
                }
                flag(&mut parts, *optional, "optional");
            }
            Op::PathSearch {
                graph,
                from,
                unit,
                min_hops,
                max_hops,
                mode,
                select,
                to,
                path,
                to_labels,
                filter,
                each_edge,
                each_node,
                optional,
            } => {
                field(&mut parts, "graph", graph.to_string());
                field(&mut parts, "from", self.col(*from));
                match unit {
                    RepeatUnit::Edge(label, dir) => {
                        field(&mut parts, "edge", Self::edge(label, *dir))
                    }
                    RepeatUnit::Steps(hops) => {
                        let hs: Vec<String> = hops.iter().map(|h| self.hop(h)).collect();
                        field(&mut parts, "steps", hs.join(", "));
                    }
                }
                let max = max_hops.map_or("inf".to_owned(), |m| self.hop_count(m));
                field(
                    &mut parts,
                    "hops",
                    format!("{}..{max}", self.hop_count(*min_hops)),
                );
                field(&mut parts, "mode", mode.word().to_owned());
                field(
                    &mut parts,
                    "select",
                    match select {
                        PathSelect::All => "all".to_owned(),
                        PathSelect::Any => "any".to_owned(),
                        PathSelect::AnyK(k) => format!("any {}", self.expr(*k)),
                        PathSelect::Shortest(k) => format!("shortest {}", self.expr(*k)),
                        PathSelect::AllShortest => "all-shortest".to_owned(),
                    },
                );
                field(&mut parts, "to", self.col(*to));
                field(&mut parts, "path", self.col(*path));
                if let Some(l) = to_labels {
                    field(&mut parts, "to-labels", Self::labels(l));
                }
                if let Some(f) = filter {
                    field(&mut parts, "where", self.expr(*f));
                }
                for (c, e) in each_edge {
                    field(
                        &mut parts,
                        "each-edge",
                        format!("{}, {}", self.col(*c), self.expr(*e)),
                    );
                }
                for (c, e) in each_node {
                    field(
                        &mut parts,
                        "each-node",
                        format!("{}, {}", self.col(*c), self.expr(*e)),
                    );
                }
                flag(&mut parts, *optional, "optional");
            }
            Op::WcojJoin { vars, order } => {
                field(&mut parts, "vars", self.cols(vars));
                field(&mut parts, "order", self.cols(order));
            }
            Op::DocNavigate {
                src,
                strict,
                path,
                out,
            } => {
                parts.push(format!("src({})", self.col(*src)));
                parts.push(if *strict { "strict" } else { "lax" }.to_owned());
                let mut p = String::new();
                self.path_into(&mut p, path);
                parts.push(format!("path({p})"));
                parts.push(format!("out({})", self.col(*out)));
            }
            Op::JsonTable {
                ctx,
                format_json,
                path,
                passing,
                cols,
                on_error,
            } => {
                field(&mut parts, "ctx", self.expr(*ctx));
                flag(&mut parts, *format_json, "format-json");
                field(&mut parts, "path", self.expr(*path));
                if !passing.is_empty() {
                    let v: Vec<String> = passing
                        .iter()
                        .map(|(n, e)| format!("{} := {}", Self::squote(n), self.expr(*e)))
                        .collect();
                    field(&mut parts, "passing", v.join(", "));
                }
                field(&mut parts, "cols", self.jt_cols(cols));
                if let Some(o) = on_error {
                    field(&mut parts, "on-error", o.word().to_owned());
                }
            }
            Op::Unnest {
                src,
                elem,
                ordinality,
                outer,
            } => {
                field(&mut parts, "src", self.expr(*src));
                field(&mut parts, "elem", self.col(*elem));
                if let Some(o) = ordinality {
                    field(&mut parts, "ordinality", self.col(*o));
                }
                flag(&mut parts, *outer, "outer");
            }
            Op::TreeDescendants {
                src,
                out,
                depth,
                max,
                inclusive,
            }
            | Op::TreeAncestors {
                src,
                out,
                depth,
                max,
                inclusive,
            } => {
                field(&mut parts, "src", self.col(*src));
                field(&mut parts, "out", self.col(*out));
                if let Some(d) = depth {
                    field(&mut parts, "depth", self.col(*d));
                }
                if let Some(m) = max {
                    field(&mut parts, "max", self.expr(*m));
                }
                flag(&mut parts, *inclusive, "inclusive");
            }
            Op::TopKByScore { score, k, out } => {
                field(&mut parts, "score", self.expr(*score));
                field(&mut parts, "k", self.expr(*k));
                field(&mut parts, "out", self.col(*out));
            }
            Op::AsOf { at } => field(&mut parts, "at", self.expr(*at)),
            Op::TimeBucket {
                src,
                width,
                origin,
                out,
            } => {
                field(&mut parts, "src", self.col(*src));
                field(&mut parts, "width", self.expr(*width));
                if let Some(o) = origin {
                    field(&mut parts, "origin", self.expr(*o));
                }
                field(&mut parts, "out", self.col(*out));
            }
            Op::GapFill {
                bucket,
                from,
                to,
                width,
                partition,
                fill,
            } => {
                field(&mut parts, "bucket", self.col(*bucket));
                field(&mut parts, "from", self.expr(*from));
                field(&mut parts, "to", self.expr(*to));
                field(&mut parts, "width", self.expr(*width));
                if !partition.is_empty() {
                    field(&mut parts, "partition", self.cols(partition));
                }
                let v: Vec<String> = fill
                    .iter()
                    .map(|(c, m)| format!("{} {}", self.col(*c), m.word()))
                    .collect();
                field(&mut parts, "fill", v.join(", "));
            }
            Op::Insert {
                table,
                map,
                returning,
            } => {
                field(&mut parts, "table", table.to_string());
                let v: Vec<String> = map
                    .iter()
                    .map(|(c, n)| format!("{} -> {}", self.col(*c), Self::ident(n)))
                    .collect();
                field(&mut parts, "map", v.join(", "));
                if !returning.is_empty() {
                    field(&mut parts, "returning", self.out_items(returning));
                }
            }
            Op::Update {
                table,
                rowid,
                set,
                returning,
            } => {
                field(&mut parts, "table", table.to_string());
                field(&mut parts, "rowid", self.col(*rowid));
                field(&mut parts, "set", self.named_exprs(set));
                if !returning.is_empty() {
                    field(&mut parts, "returning", self.out_items(returning));
                }
            }
            Op::Delete {
                table,
                rowid,
                returning,
            } => {
                field(&mut parts, "table", table.to_string());
                field(&mut parts, "rowid", self.col(*rowid));
                if !returning.is_empty() {
                    field(&mut parts, "returning", self.out_items(returning));
                }
            }
            Op::Merge {
                table,
                rowid,
                on,
                when,
                returning,
            } => {
                field(&mut parts, "table", table.to_string());
                field(&mut parts, "rowid", self.col(*rowid));
                field(&mut parts, "on", self.expr(*on));
                let v: Vec<String> = when
                    .iter()
                    .map(|w| {
                        let mut s = (if w.matched { "matched" } else { "not-matched" }).to_owned();
                        if let Some(c) = w.cond {
                            s.push_str(&format!(" if({})", self.expr(c)));
                        }
                        s.push_str(" then ");
                        match &w.action {
                            MergeAction::Update(x) => {
                                s.push_str(&format!("update({})", self.named_exprs(x)))
                            }
                            MergeAction::Delete => s.push_str("delete"),
                            MergeAction::Insert(x) => {
                                s.push_str(&format!("insert({})", self.named_exprs(x)))
                            }
                        }
                        s
                    })
                    .collect();
                field(&mut parts, "when", v.join(", "));
                if !returning.is_empty() {
                    field(&mut parts, "returning", self.out_items(returning));
                }
            }
            Op::GraphChange {
                graph,
                action,
                items,
                detach,
            } => {
                field(&mut parts, "graph", graph.to_string());
                field(&mut parts, "action", action.word().to_owned());
                let v: Vec<String> = items.iter().map(|i| self.graph_item(i)).collect();
                field(&mut parts, "items", v.join(", "));
                flag(&mut parts, *detach, "detach");
            }
            Op::Truncate { tables } => field(&mut parts, "tables", qnames(tables)),
            Op::Export {
                path,
                format,
                compression,
                overwrite,
            } => {
                field(&mut parts, "path", self.expr(*path));
                field(&mut parts, "format", Self::ident(format));
                if let Some(c) = compression {
                    field(&mut parts, "compression", Self::ident(c));
                }
                flag(&mut parts, *overwrite, "overwrite");
            }
            Op::CreateTable {
                table,
                temporary,
                replace,
                if_not_exists,
                on_commit,
                columns,
                constraints,
                model,
                max_versions,
            } => {
                parts.push(format!("table({table})"));
                flag(&mut parts, *temporary, "temporary");
                flag(&mut parts, *replace, "replace");
                flag(&mut parts, *if_not_exists, "if-not-exists");
                if let Some(o) = on_commit {
                    parts.push(format!("on-commit({})", o.word()));
                }
                parts.push(format!("columns({})", self.strings(columns)));
                parts.push(format!("constraints({})", self.strings(constraints)));
                if let Some(m) = model {
                    parts.push(format!("model({})", m.word()));
                }
                if let Some(n) = max_versions {
                    parts.push(format!("max-versions({n})"));
                }
            }
            Op::AlterTable { table, actions } => {
                field(&mut parts, "table", table.to_string());
                field(&mut parts, "actions", self.strings(actions));
            }
            Op::DropTable {
                name,
                if_exists,
                cascade,
            }
            | Op::DropIndex {
                name,
                if_exists,
                cascade,
            }
            | Op::DropPropertyGraph {
                name,
                if_exists,
                cascade,
            }
            | Op::DropSchema {
                name,
                if_exists,
                cascade,
            } => {
                parts.push(format!("name({name})"));
                flag(&mut parts, *if_exists, "if-exists");
                parts.push(if *cascade { "cascade" } else { "restrict" }.to_owned());
            }
            Op::CreateIndex {
                name,
                table,
                keys,
                unique,
                if_not_exists,
                include,
                filter,
                inverted,
            } => {
                parts.push(format!("name({name})"));
                parts.push(format!("table({table})"));
                parts.push(format!("keys({})", self.strings(keys)));
                flag(&mut parts, *unique, "unique");
                flag(&mut parts, *if_not_exists, "if-not-exists");
                if !include.is_empty() {
                    parts.push(format!("include({})", self.strings(include)));
                }
                if let Some(w) = filter {
                    parts.push(format!("where({})", Self::squote(w)));
                }
                flag(&mut parts, *inverted, "inverted");
            }
            Op::CreatePropertyGraph {
                name,
                if_not_exists,
                nodes,
                edges,
            } => {
                field(&mut parts, "name", name.to_string());
                flag(&mut parts, *if_not_exists, "if-not-exists");
                field(&mut parts, "nodes", self.strings(nodes));
                field(&mut parts, "edges", self.strings(edges));
            }
            Op::AlterPropertyGraph { name, actions } => {
                field(&mut parts, "name", name.to_string());
                field(&mut parts, "actions", self.strings(actions));
            }
            Op::CreateSchema {
                name,
                if_not_exists,
            } => {
                parts.push(format!("name({name})"));
                flag(&mut parts, *if_not_exists, "if-not-exists");
            }
            Op::CreateJsonSchema {
                text,
                if_not_exists,
            } => {
                parts.push(format!("text({})", Self::squote(text)));
                flag(&mut parts, *if_not_exists, "if-not-exists");
            }
            Op::DropJsonSchema { id, if_exists } => {
                parts.push(format!("id({})", Self::squote(id)));
                flag(&mut parts, *if_exists, "if-exists");
            }
            Op::Transaction {
                action,
                name,
                isolation,
                access,
                chain,
            } => {
                parts.push(format!("action({})", action.word()));
                if let Some(n) = name {
                    parts.push(format!("name({})", Self::ident(n)));
                }
                if let Some(i) = isolation {
                    parts.push(format!("isolation({})", Self::squote(i)));
                }
                if let Some(a) = access {
                    parts.push(format!("access({})", a.word()));
                }
                flag(&mut parts, *chain, "chain");
            }
            Op::Session {
                action,
                item,
                value,
            } => {
                field(&mut parts, "action", action.word().to_owned());
                if let Some(i) = item {
                    field(&mut parts, "item", Self::squote(i));
                }
                if let Some(v) = value {
                    field(&mut parts, "value", self.expr(*v));
                }
            }
        }
        parts.join(" ")
    }

    /// A node's property line.
    pub fn props_line(&self, p: &Props) -> String {
        let mut fields: Vec<String> = Vec::new();
        if !p.keys.is_empty() {
            fields.push(format!("keys: {}", self.sorted_sets(&p.keys).join(" ")));
        }
        if !p.fds.is_empty() {
            let mut v: Vec<(Vec<u32>, String)> = p
                .fds
                .iter()
                .map(|fd| {
                    let mut k: Vec<u32> = fd.lhs.iter().map(|c| self.num.c(c)).collect();
                    k.sort_unstable();
                    (k, format!("{} -> {}", self.set(&fd.lhs), self.set(&fd.rhs)))
                })
                .collect();
            v.sort();
            fields.push(format!(
                "fds: {}",
                v.into_iter().map(|x| x.1).collect::<Vec<_>>().join(", ")
            ));
        }
        if !p.order.is_empty() {
            fields.push(format!("order: {}", self.sort_keys(&p.order)));
        }
        let max = p.card.max.map_or("inf".to_owned(), |m| m.to_string());
        fields.push(format!("card: {}..{max}", p.card.min));
        if !p.nonnull.is_empty() {
            let mut v: Vec<u32> = p.nonnull.iter().map(|c| self.num.c(c)).collect();
            v.sort_unstable();
            fields.push(format!(
                "nonnull: {}",
                v.iter()
                    .map(|n| format!("#{n}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !p.prov.is_empty() {
            let mut v: Vec<(u32, String)> = p
                .prov
                .iter()
                .map(|(c, ts)| {
                    (
                        self.num.c(*c),
                        format!("{} {}", self.col(*c), qnames_bar(ts.iter())),
                    )
                })
                .collect();
            v.sort();
            fields.push(format!(
                "prov: {}",
                v.into_iter().map(|x| x.1).collect::<Vec<_>>().join(", ")
            ));
        }
        if !p.rowids.is_empty() {
            fields.push(format!("rowids: {}", qnames_bar(p.rowids.iter())));
        }
        if !p.outer.is_empty() {
            let mut v: Vec<u32> = p.outer.iter().map(|c| self.num.c(c)).collect();
            v.sort_unstable();
            fields.push(format!(
                "outer: {}",
                v.iter()
                    .map(|n| format!("#{n}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        format!("  {{{}}}", fields.join("; "))
    }
}

fn qnames(v: &[QName]) -> String {
    v.iter()
        .map(|q| q.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn qnames_bar<'a>(v: impl Iterator<Item = &'a QName>) -> String {
    v.map(|q| q.to_string()).collect::<Vec<_>>().join("|")
}

fn field(parts: &mut Vec<String>, name: &str, content: String) {
    parts.push(format!("{name}({content})"));
}
