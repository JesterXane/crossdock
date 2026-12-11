//! The canonical writer.

use super::{HEADER, WriteOptions};
use crate::expr::Expr;
use crate::id::{ColId, ColSet, ExprId, NodeId};
use crate::ir::Ir;
use crate::op::{
    AggCall, MergeAction, Op, OutItem, PathSelect, QName, SetMap, SortKey, WinCall, write_dquoted,
    write_ident, write_squoted,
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
            for c in ir.node(*id).op.defined_cols() {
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
}

pub(crate) fn write(ir: &Ir, opts: WriteOptions) -> String {
    let (num, order) = Numbering::canonical(ir);
    let p = Printer {
        ir,
        num: &num,
        names: opts.names,
    };
    let mut out = String::new();
    out.push_str(HEADER);
    out.push('\n');
    let mut params: Vec<_> = ir.params().collect();
    params.sort_by_key(|a| param_order(&a.1.marker));
    for (_, prm) in params {
        out.push_str(&format!(
            "param ${} {} {}\n",
            prm.marker,
            prm.ty,
            nullability(prm.nullable)
        ));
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
fn param_order(m: &str) -> (u8, u64, String) {
    match m.parse::<u64>() {
        Ok(n) => (0, n, String::new()),
        Err(_) => (1, 0, m.to_owned()),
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
            Expr::Param(p) => {
                s.push('$');
                s.push_str(&self.ir.param(*p).marker);
            }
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
                path,
                strict,
                ty,
            } => {
                s.push_str("navigate(");
                self.expr_into(s, *arg);
                s.push_str(", ");
                write_squoted(s, path);
                s.push_str(if *strict { ", strict" } else { ", lax" });
                if let Some(t) = ty {
                    s.push_str(&format!(", {t}"));
                }
                s.push(')');
            }
            Expr::Has { arg, path } => {
                s.push_str("has(");
                self.expr_into(s, *arg);
                s.push_str(", ");
                write_squoted(s, path);
                s.push(')');
            }
        }
    }

    fn args_into(&self, s: &mut String, args: &[ExprId]) {
        s.push('(');
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            self.expr_into(s, *a);
        }
        s.push(')');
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
        self.args_into(&mut s, &w.args);
        s.push_str(&format!(
            " over(partition({}) order({})",
            self.cols(&w.partition),
            self.sort_keys(&w.order)
        ));
        if let Some(f) = &w.frame {
            s.push_str(" frame(");
            write_squoted(&mut s, f);
            s.push(')');
        }
        s.push(')');
        s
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
            Op::Apply { kind, params, out } => {
                field(&mut parts, "kind", kind.word().to_owned());
                field(&mut parts, "params", self.cols(params));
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
                    parts.push(format!("search({})", Self::squote(s)));
                }
                if let Some(c) = cycle {
                    parts.push(format!("cycle({})", Self::squote(c)));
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
                cols,
                value,
                name,
                include_nulls,
            } => {
                field(&mut parts, "cols", self.cols(cols));
                field(&mut parts, "value", self.col(*value));
                field(&mut parts, "name", self.col(*name));
                flag(&mut parts, *include_nulls, "include-nulls");
            }
            Op::MatchRecognize {
                partition,
                order,
                measures,
                all_rows,
                skip,
                pattern,
                define,
            } => {
                field(&mut parts, "partition", self.cols(partition));
                field(&mut parts, "order", self.sort_keys(order));
                let m: Vec<String> = measures
                    .iter()
                    .map(|(c, t)| format!("{} := {}", self.col(*c), Self::squote(t)))
                    .collect();
                field(&mut parts, "measures", m.join(", "));
                field(
                    &mut parts,
                    "rows",
                    if *all_rows { "all" } else { "one" }.to_owned(),
                );
                field(&mut parts, "skip", Self::squote(skip));
                field(&mut parts, "pattern", Self::squote(pattern));
                let d: Vec<String> = define
                    .iter()
                    .map(|(n, t)| format!("{} := {}", Self::ident(n), Self::squote(t)))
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
                vars,
                mode,
                optional,
            } => {
                field(&mut parts, "graph", graph.to_string());
                field(&mut parts, "pattern", Self::squote(pattern));
                let v: Vec<String> = vars
                    .iter()
                    .map(|(c, k)| format!("{} := {}", self.col(*c), k.word()))
                    .collect();
                field(&mut parts, "vars", v.join(", "));
                if let Some(m) = mode {
                    field(&mut parts, "mode", m.word().to_owned());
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
            } => {
                field(&mut parts, "graph", graph.to_string());
                field(&mut parts, "from", self.col(*from));
                field(
                    &mut parts,
                    "edge",
                    format!("{}, {}", Self::ident(label), dir.word()),
                );
                field(&mut parts, "to", self.col(*to));
                if let Some(v) = via {
                    field(&mut parts, "via", self.col(*v));
                }
            }
            Op::PathSearch {
                graph,
                from,
                label,
                dir,
                min_hops,
                max_hops,
                mode,
                select,
                to,
                path,
            } => {
                field(&mut parts, "graph", graph.to_string());
                field(&mut parts, "from", self.col(*from));
                field(
                    &mut parts,
                    "edge",
                    format!("{}, {}", Self::ident(label), dir.word()),
                );
                let max = max_hops.map_or("inf".to_owned(), |m| m.to_string());
                field(&mut parts, "hops", format!("{min_hops}..{max}"));
                field(&mut parts, "mode", mode.word().to_owned());
                field(
                    &mut parts,
                    "select",
                    match select {
                        PathSelect::All => "all".to_owned(),
                        PathSelect::Any => "any".to_owned(),
                        PathSelect::Shortest(k) => format!("shortest {k}"),
                    },
                );
                field(&mut parts, "to", self.col(*to));
                field(&mut parts, "path", self.col(*path));
            }
            Op::WcojJoin { vars, order } => {
                field(&mut parts, "vars", self.cols(vars));
                field(&mut parts, "order", self.cols(order));
            }
            Op::DocNavigate {
                src,
                path,
                strict,
                ty,
                out,
            } => {
                parts.push(format!("src({})", self.col(*src)));
                parts.push(format!("path({})", Self::squote(path)));
                parts.push(if *strict { "strict" } else { "lax" }.to_owned());
                if let Some(t) = ty {
                    parts.push(format!("as({t})"));
                }
                parts.push(format!("out({})", self.col(*out)));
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
                include,
                filter,
            } => {
                parts.push(format!("name({name})"));
                parts.push(format!("table({table})"));
                parts.push(format!("keys({})", self.strings(keys)));
                flag(&mut parts, *unique, "unique");
                if !include.is_empty() {
                    parts.push(format!("include({})", self.strings(include)));
                }
                if let Some(w) = filter {
                    parts.push(format!("where({})", Self::squote(w)));
                }
            }
            Op::CreatePropertyGraph { name, nodes, edges } => {
                field(&mut parts, "name", name.to_string());
                field(&mut parts, "nodes", self.strings(nodes));
                field(&mut parts, "edges", self.strings(edges));
            }
            Op::CreateSchema {
                name,
                if_not_exists,
            } => {
                parts.push(format!("name({name})"));
                flag(&mut parts, *if_not_exists, "if-not-exists");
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
