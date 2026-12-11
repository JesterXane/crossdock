//! The reader: any well-formed file, any numbering; every property line is re-derived and checked.

use super::cursor::Cursor;
use super::write::{Numbering, Printer};
use super::{HEADER, ReadError};
use crate::expr::{Expr, Func};
use crate::id::{ColId, ColSet, ExprId, NodeId, ParamId};
use crate::ir::{Column, Ir, IrError, MAX_EXPR_DEPTH, Param};
use crate::op::{
    Access, AggCall, ApplyKind, Direction, FillMode, JoinKind, MergeAction, MergeWhen, OnCommit,
    Op, OutItem, PathMode, PathSelect, PivotCell, QName, SampleMethod, SessionAction, SetKind,
    SetMap, SortKey, TxnAction, VarKind, WinCall,
};
use crossdb_types::ty::Type;
use crossdb_types::value::parse_element;
use std::collections::HashMap;

#[derive(PartialEq, PartialOrd)]
enum Section {
    Params,
    Cols,
    Nodes,
    Done,
}

struct Reader {
    ir: Ir,
    params: HashMap<String, ParamId>,
    cols: HashMap<u64, ColId>,
    nodes: HashMap<u64, NodeId>,
    num: Numbering,
}

pub(crate) fn read(text: &str) -> Result<Ir, ReadError> {
    let top = |m: &str| ReadError {
        line: 1,
        col: 1,
        message: m.to_owned(),
    };
    if text.contains('\r') {
        let line = text[..text.find('\r').unwrap_or(0)].matches('\n').count() + 1;
        return Err(ReadError {
            line,
            col: 1,
            message: "a CR byte; lines end with LF only".into(),
        });
    }
    if !text.ends_with('\n') {
        return Err(top("the last line must end with LF"));
    }
    let mut lines = text[..text.len() - 1]
        .split('\n')
        .enumerate()
        .map(|(i, l)| (i + 1, l))
        .peekable();
    match lines.next() {
        Some((_, l)) if l == HEADER => {}
        _ => return Err(top(&format!("the first line must be `{HEADER}`"))),
    }
    let mut r = Reader {
        ir: Ir::new(),
        params: HashMap::new(),
        cols: HashMap::new(),
        nodes: HashMap::new(),
        num: Numbering {
            node: Vec::new(),
            col: Vec::new(),
        },
    };
    let mut section = Section::Params;
    let mut last_node: Option<(NodeId, usize)> = None;
    let mut end_line = 1;
    for (n, line) in lines.by_ref() {
        end_line = n;
        let mut c = Cursor::new(line, n, 1);
        if line.is_empty() || line == "#" || line.starts_with("# ") {
            continue;
        }
        if line.starts_with("  {") {
            let Some((node, _)) = last_node.take() else {
                return c.err("a property line must follow a node line");
            };
            let printer = Printer {
                ir: &r.ir,
                num: &r.num,
                names: true,
            };
            let want = printer.props_line(&r.ir.node(node).props);
            if line != want {
                return c.err(format!(
                    "the derived properties are `{}`",
                    want.trim_start()
                ));
            }
            continue;
        }
        last_node = None;
        let new_section = if line.starts_with('%') {
            Section::Nodes
        } else {
            match c.word() {
                Ok("param") => Section::Params,
                Ok("col") => Section::Cols,
                Ok("return") => Section::Done,
                _ => {
                    return Cursor::new(line, n, 1)
                        .err("expected `param`, `col`, a node line or `return`");
                }
            }
        };
        if new_section < section || section == Section::Done {
            return Cursor::new(line, n, 1)
                .err("lines are out of order: params, columns, nodes, then return");
        }
        section = new_section;
        match section {
            Section::Params => r.param_line(&mut c)?,
            Section::Cols => r.col_line(&mut c)?,
            Section::Nodes => {
                let id = r.node_line(&mut c)?;
                last_node = Some((id, n));
            }
            Section::Done => r.return_line(&mut c)?,
        }
    }
    if section != Section::Done {
        return Err(ReadError {
            line: end_line,
            col: 1,
            message: "missing `return` line".into(),
        });
    }
    // Every column is defined by a node, and every node is used.
    let (canon, order) = Numbering::canonical(&r.ir);
    for (file_num, id) in sorted(&r.cols) {
        if canon.col[id.index()] == 0 {
            return Err(ReadError {
                line: end_line,
                col: 1,
                message: format!("column #{file_num} is never defined"),
            });
        }
    }
    if order.len() != r.ir.node_count() {
        let unused = sorted(&r.nodes)
            .into_iter()
            .find(|(_, id)| canon.node[id.index()] == 0)
            .map(|x| x.0);
        return Err(ReadError {
            line: end_line,
            col: 1,
            message: format!(
                "node %{} is not used by the returned nodes",
                unused.unwrap_or(0)
            ),
        });
    }
    Ok(r.ir)
}

fn sorted<T: Copy>(m: &HashMap<u64, T>) -> Vec<(u64, T)> {
    let mut v: Vec<(u64, T)> = m.iter().map(|(k, v)| (*k, *v)).collect();
    v.sort_by_key(|x| x.0);
    v
}

fn ir_err(c: &Cursor<'_>, e: IrError) -> ReadError {
    c.error(e.to_string())
}

/// Splits `<type> <null|not-null><tail>` where the type runs to the nullability word.
fn split_type<'a>(c: &mut Cursor<'a>) -> Result<(Type, bool), ReadError> {
    let r = c.rest();
    let mut best: Option<(usize, bool)> = None;
    for (word, nullable) in [(" not-null", false), (" null", true)] {
        let mut from = 0;
        while let Some(i) = r[from..].find(word) {
            let at = from + i;
            let after = &r[at + word.len()..];
            if after.is_empty() || after.starts_with(' ') {
                if best.is_none_or(|b| at < b.0) {
                    best = Some((at, nullable));
                }
                break;
            }
            from = at + 1;
        }
    }
    let Some((at, nullable)) = best else {
        return c.err("expected `null` or `not-null` after the type");
    };
    let ty_cur = c.slice(c.at, c.at + at);
    let ty = parse_type(&ty_cur)?;
    c.at += at + if nullable { 5 } else { 9 };
    Ok((ty, nullable))
}

fn parse_type(c: &Cursor<'_>) -> Result<Type, ReadError> {
    let t = c.rest();
    Type::parse(t).map_err(|e| c.error(format!("not a type: {e}")))
}

fn flag_word<T>(
    c: &Cursor<'_>,
    w: &str,
    f: impl Fn(&str) -> Option<T>,
    what: &str,
) -> Result<T, ReadError> {
    f(w).ok_or_else(|| c.error(format!("`{w}` is not a {what}")))
}

/// The items after a node's inputs: `name(content)` groups and bare words.
struct Fields<'a> {
    items: Vec<(&'a str, Option<Cursor<'a>>, Cursor<'a>)>,
    at: usize,
    end: Cursor<'a>,
}

impl<'a> Fields<'a> {
    fn next_is(&self, name: &str, group: bool) -> bool {
        self.items
            .get(self.at)
            .is_some_and(|i| i.0 == name && i.1.is_some() == group)
    }

    fn here(&self) -> Cursor<'a> {
        self.items.get(self.at).map_or(self.end, |i| i.2)
    }

    fn req(&mut self, name: &str) -> Result<Cursor<'a>, ReadError> {
        if self.next_is(name, true) {
            self.at += 1;
            Ok(self.items[self.at - 1].1.unwrap_or(self.end))
        } else {
            self.here().err(format!("expected `{name}(…)`"))
        }
    }

    fn opt(&mut self, name: &str) -> Option<Cursor<'a>> {
        if self.next_is(name, true) {
            self.at += 1;
            self.items[self.at - 1].1
        } else {
            None
        }
    }

    fn flag(&mut self, word: &str) -> bool {
        if self.next_is(word, false) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn choice(&mut self, a: &str, b: &str) -> Result<bool, ReadError> {
        if self.flag(a) {
            Ok(true)
        } else if self.flag(b) {
            Ok(false)
        } else {
            self.here().err(format!("expected `{a}` or `{b}`"))
        }
    }

    fn finish(&self) -> Result<(), ReadError> {
        if self.at < self.items.len() {
            return self.here().err(format!(
                "unexpected field `{}`, or a field out of order",
                self.items[self.at].0
            ));
        }
        Ok(())
    }
}

impl Reader {
    fn param_line(&mut self, c: &mut Cursor<'_>) -> Result<(), ReadError> {
        c.expect(" $")?;
        let r = c.rest();
        let end = r.find(' ').unwrap_or(r.len());
        let marker = &r[..end];
        let ok = marker.chars().all(|x| x.is_ascii_digit()) || crate::op::is_plain_ident(marker);
        if marker.is_empty() || !ok || (marker.len() > 1 && marker.starts_with('0')) {
            return c.err("expected a parameter marker: digits or a lowercase name");
        }
        c.at += end;
        c.expect(" ")?;
        let (ty, nullable) = split_type(c)?;
        c.end()?;
        let id = self
            .ir
            .add_param(Param {
                marker: marker.to_owned(),
                ty,
                nullable,
            })
            .map_err(|e| ir_err(c, e))?;
        self.params.insert(marker.to_owned(), id);
        Ok(())
    }

    fn col_line(&mut self, c: &mut Cursor<'_>) -> Result<(), ReadError> {
        c.expect(" ")?;
        let at = *c;
        let n = c.col_num()?;
        if self.cols.contains_key(&n) {
            return at.err(format!("column #{n} is declared twice"));
        }
        c.expect(" ")?;
        let name = c.dquoted()?;
        c.expect(" ")?;
        let (ty, nullable) = split_type(c)?;
        let mut collation = None;
        if c.eat(" collate ") {
            collation = Some(c.dquoted()?);
        }
        let mut base = None;
        if c.eat(" base ") {
            let mut q = qname(c)?;
            if q.0.len() < 2 {
                return c.err("`base` names a table and its column");
            }
            let col = q.0.pop().unwrap_or_default();
            base = Some((q, col));
        }
        c.end()?;
        let id = self
            .ir
            .add_col(Column {
                name,
                ty,
                nullable,
                collation,
                base,
            })
            .map_err(|e| ir_err(c, e))?;
        self.cols.insert(n, id);
        self.num.col.push(n as u32);
        Ok(())
    }

    fn return_line(&mut self, c: &mut Cursor<'_>) -> Result<(), ReadError> {
        c.expect(" ")?;
        let mut rest = c.raw_until(&[])?;
        let nodes = rest.list(|x| self.node_ref(x))?;
        if nodes.is_empty() {
            return c.err("`return` names at least one node");
        }
        self.ir.set_return(nodes).map_err(|e| ir_err(c, e))
    }

    fn node_ref(&self, c: &mut Cursor<'_>) -> Result<NodeId, ReadError> {
        let at = *c;
        let n = c.node_num()?;
        self.nodes
            .get(&n)
            .copied()
            .ok_or_else(|| at.error(format!("node %{n} is not defined above")))
    }

    fn col(&self, c: &mut Cursor<'_>) -> Result<ColId, ReadError> {
        let at = *c;
        let n = c.col_num()?;
        self.cols
            .get(&n)
            .copied()
            .ok_or_else(|| at.error(format!("column #{n} is not declared")))
    }

    fn col_whole(&self, mut c: Cursor<'_>) -> Result<ColId, ReadError> {
        let id = self.col(&mut c)?;
        c.end()?;
        Ok(id)
    }

    fn cols(&self, mut c: Cursor<'_>) -> Result<Vec<ColId>, ReadError> {
        c.list(|x| self.col(x))
    }

    fn set(&self, c: &mut Cursor<'_>) -> Result<ColSet, ReadError> {
        let inner = c.group()?;
        Ok(ColSet::from_cols(self.cols(inner)?))
    }

    fn sort_key(&self, c: &mut Cursor<'_>) -> Result<SortKey, ReadError> {
        let col = self.col(c)?;
        c.expect(" ")?;
        let desc = match c.word()? {
            "asc" => false,
            "desc" => true,
            _ => return c.err("expected `asc` or `desc`"),
        };
        c.expect(" ")?;
        let nulls_first = match c.word()? {
            "nulls-first" => true,
            "nulls-last" => false,
            _ => return c.err("expected `nulls-first` or `nulls-last`"),
        };
        Ok(SortKey {
            col,
            desc,
            nulls_first,
        })
    }

    fn sort_keys(&self, mut c: Cursor<'_>) -> Result<Vec<SortKey>, ReadError> {
        c.list(|x| self.sort_key(x))
    }

    fn expr_whole(&mut self, mut c: Cursor<'_>) -> Result<ExprId, ReadError> {
        let e = self.expr(&mut c, 0)?;
        c.end()?;
        Ok(e)
    }

    fn exprs(&mut self, mut c: Cursor<'_>) -> Result<Vec<ExprId>, ReadError> {
        c.list(|x| self.expr(x, 0))
    }

    fn expr(&mut self, c: &mut Cursor<'_>, depth: usize) -> Result<ExprId, ReadError> {
        if depth >= MAX_EXPR_DEPTH {
            return c.err(format!("expressions nest deeper than {MAX_EXPR_DEPTH}"));
        }
        let at = *c;
        let e = match c.peek() {
            Some('#') => Expr::Col(self.col(c)?),
            Some('$') => {
                c.at += 1;
                let r = c.rest();
                let end = r
                    .find(|x: char| !(x.is_ascii_alphanumeric() || x == '_'))
                    .unwrap_or(r.len());
                let m = &r[..end];
                let p = self
                    .params
                    .get(m)
                    .copied()
                    .ok_or_else(|| c.error(format!("parameter ${m} is not declared")))?;
                c.at += end;
                Expr::Param(p)
            }
            _ => {
                let w = c.word()?;
                match w {
                    "lit" => {
                        let mut g = c.group()?;
                        let ty_cur = g.raw_until(&[','])?;
                        let ty = parse_type(&ty_cur)?;
                        g.expect(", ")?;
                        let v = parse_element(&ty, g.rest())
                            .map_err(|e| g.error(format!("not a {ty} value: {e}")))?;
                        match v {
                            Some(v) => Expr::Lit { ty, value: Some(v) },
                            None => return g.err("a null literal is written `null(T)`"),
                        }
                    }
                    "null" => {
                        let g = c.group()?;
                        Expr::Lit {
                            ty: parse_type(&g)?,
                            value: None,
                        }
                    }
                    "cast" => {
                        let mut g = c.group()?;
                        let arg = self.expr(&mut g, depth + 1)?;
                        g.expect(", ")?;
                        Expr::Cast {
                            arg,
                            ty: parse_type(&g.slice(g.at, g.s.len()))?,
                        }
                    }
                    "collate" => {
                        let mut g = c.group()?;
                        let arg = self.expr(&mut g, depth + 1)?;
                        g.expect(", ")?;
                        let collation = g.dquoted()?;
                        g.end()?;
                        Expr::Collate { arg, collation }
                    }
                    "navigate" => {
                        let mut g = c.group()?;
                        let arg = self.expr(&mut g, depth + 1)?;
                        g.expect(", ")?;
                        let path = g.squoted()?;
                        g.expect(", ")?;
                        let strict = match g.word()? {
                            "lax" => false,
                            "strict" => true,
                            _ => return g.err("expected `lax` or `strict`"),
                        };
                        let ty = if g.eat(", ") {
                            Some(parse_type(&g.slice(g.at, g.s.len()))?)
                        } else {
                            None
                        };
                        if ty.is_none() {
                            g.end()?;
                        }
                        Expr::Navigate {
                            arg,
                            path,
                            strict,
                            ty,
                        }
                    }
                    "has" => {
                        let mut g = c.group()?;
                        let arg = self.expr(&mut g, depth + 1)?;
                        g.expect(", ")?;
                        let path = g.squoted()?;
                        g.end()?;
                        Expr::Has { arg, path }
                    }
                    _ => {
                        let func = Func::from_name(w)
                            .ok_or_else(|| at.error(format!("`{w}` is not a function")))?;
                        let ty = if func.is_predicate() {
                            Type::Boolean
                        } else {
                            c.expect("<")?;
                            let t = c.raw_until(&['>'])?;
                            c.expect(">")?;
                            parse_type(&t)?
                        };
                        let mut g = c.group()?;
                        let args = g.list(|x| self.expr(x, depth + 1))?;
                        Expr::Call { func, ty, args }
                    }
                }
            }
        };
        self.ir.add_expr(e).map_err(|err| ir_err(&at, err))
    }

    fn out_items(&mut self, mut c: Cursor<'_>) -> Result<Vec<OutItem>, ReadError> {
        c.list(|x| {
            let col = self.col(x)?;
            let expr = if x.eat(" := ") {
                Some(self.expr(x, 0)?)
            } else {
                None
            };
            Ok(OutItem { col, expr })
        })
    }

    fn agg(&mut self, x: &mut Cursor<'_>) -> Result<AggCall, ReadError> {
        let col = self.col(x)?;
        x.expect(" := ")?;
        let func = x.ident()?;
        let mut g = x.group()?;
        let args = g.list(|y| self.expr(y, 0))?;
        let distinct = x.eat(" distinct");
        let filter = if x.eat(" filter") {
            let g = x.group()?;
            Some(self.expr_whole(g)?)
        } else {
            None
        };
        let order = if x.eat(" order") {
            self.sort_keys(x.group()?)?
        } else {
            Vec::new()
        };
        Ok(AggCall {
            col,
            func,
            args,
            distinct,
            filter,
            order,
        })
    }

    fn map(&self, mut c: Cursor<'_>) -> Result<Vec<SetMap>, ReadError> {
        c.list(|x| {
            let sources = self.cols(x.group()?)?;
            x.expect(" -> ")?;
            let target = self.col(x)?;
            Ok(SetMap { sources, target })
        })
    }

    fn strings(&self, mut c: Cursor<'_>) -> Result<Vec<String>, ReadError> {
        c.list(|x| x.squoted())
    }

    fn string(&self, mut c: Cursor<'_>) -> Result<String, ReadError> {
        let s = c.squoted()?;
        c.end()?;
        Ok(s)
    }

    fn named_exprs(&mut self, mut c: Cursor<'_>) -> Result<Vec<(String, ExprId)>, ReadError> {
        c.list(|x| {
            let n = x.ident()?;
            x.expect(" := ")?;
            Ok((n, self.expr(x, 0)?))
        })
    }

    fn word_of<T>(
        &self,
        mut c: Cursor<'_>,
        f: impl Fn(&str) -> Option<T>,
        what: &str,
    ) -> Result<T, ReadError> {
        let at = c;
        let w = c.word()?;
        c.end()?;
        flag_word(&at, w, f, what)
    }

    fn node_line(&mut self, c: &mut Cursor<'_>) -> Result<NodeId, ReadError> {
        let line_start = *c;
        let n = c.node_num()?;
        if self.nodes.contains_key(&n) {
            return line_start.err(format!("node %{n} is defined twice"));
        }
        c.expect(" = ")?;
        let op_at = *c;
        let name = c.word()?;
        if !Op::NAMES.contains(&name) {
            return op_at.err(format!("`{name}` is not an operator"));
        }
        let mut inputs = Vec::new();
        while c.rest().starts_with(" %") {
            c.at += 1;
            inputs.push(self.node_ref(c)?);
        }
        let mut items = Vec::new();
        while !c.at_end() {
            c.expect(" ")?;
            let at = *c;
            let w = c.word()?;
            let g = if c.peek() == Some('(') {
                Some(c.group()?)
            } else {
                None
            };
            items.push((w, g, at));
        }
        let mut f = Fields {
            items,
            at: 0,
            end: *c,
        };
        let op = self.op(name, &mut f)?;
        f.finish()?;
        let id = self
            .ir
            .add_node(op, inputs)
            .map_err(|e| ir_err(&line_start, e))?;
        self.nodes.insert(n, id);
        self.num.node.push(n as u32);
        Ok(id)
    }

    fn op(&mut self, name: &str, f: &mut Fields<'_>) -> Result<Op, ReadError> {
        Ok(match name {
            "Scan" => {
                let table = qname_whole(f.req("table")?)?;
                let cols = self.cols(f.req("cols")?)?;
                let rowid = f.opt("rowid").map(|c| self.col_whole(c)).transpose()?;
                let keys = match f.opt("keys") {
                    Some(mut c) => c.list(|x| self.set(x))?,
                    None => Vec::new(),
                };
                let fds = match f.opt("fds") {
                    Some(mut c) => c.list(|x| {
                        let l = self.set(x)?;
                        x.expect(" -> ")?;
                        Ok((l, self.set(x)?))
                    })?,
                    None => Vec::new(),
                };
                Op::Scan {
                    table,
                    cols,
                    rowid,
                    keys,
                    fds,
                }
            }
            "Values" => {
                let cols = self.cols(f.req("cols")?)?;
                let mut rc = f.req("rows")?;
                let rows = rc.list(|x| {
                    let g = x.group()?;
                    self.exprs(g)
                })?;
                Op::Values { cols, rows }
            }
            "Filter" => Op::Filter {
                pred: self.expr_whole(f.req("pred")?)?,
            },
            "Project" => Op::Project {
                out: self.out_items(f.req("out")?)?,
            },
            "Join" => {
                let kind = self.word_of(f.req("kind")?, JoinKind::from_word, "join kind")?;
                let on = f.opt("on").map(|c| self.expr_whole(c)).transpose()?;
                Op::Join { kind, on }
            }
            "Apply" => {
                let kind = self.word_of(f.req("kind")?, ApplyKind::from_word, "apply kind")?;
                let params = self.cols(f.req("params")?)?;
                let out = f.opt("out").map(|c| self.col_whole(c)).transpose()?;
                Op::Apply { kind, params, out }
            }
            "Aggregate" => {
                let group = self.cols(f.req("group")?)?;
                let sets = match f.opt("sets") {
                    Some(mut c) => Some(c.list(|x| self.cols(x.group()?))?),
                    None => None,
                };
                let grouping = f.opt("grouping").map(|c| self.col_whole(c)).transpose()?;
                let mut ac = f.req("aggs")?;
                let aggs = ac.list(|x| self.agg(x))?;
                Op::Aggregate {
                    group,
                    sets,
                    grouping,
                    aggs,
                }
            }
            "Window" => {
                let mut fc = f.req("funcs")?;
                let funcs = fc.list(|x| {
                    let col = self.col(x)?;
                    x.expect(" := ")?;
                    let func = x.ident()?;
                    let mut g = x.group()?;
                    let args = g.list(|y| self.expr(y, 0))?;
                    x.expect(" over")?;
                    let mut over = x.group()?;
                    over.expect("partition")?;
                    let partition = self.cols(over.group()?)?;
                    over.expect(" order")?;
                    let order = self.sort_keys(over.group()?)?;
                    let frame = if over.eat(" frame") {
                        Some(self.string(over.group()?)?)
                    } else {
                        None
                    };
                    over.end()?;
                    Ok(WinCall {
                        col,
                        func,
                        args,
                        partition,
                        order,
                        frame,
                    })
                })?;
                Op::Window { funcs }
            }
            "Sort" => Op::Sort {
                keys: self.sort_keys(f.req("keys")?)?,
            },
            "Limit" => {
                let count = f.opt("count").map(|c| self.expr_whole(c)).transpose()?;
                let offset = f.opt("offset").map(|c| self.expr_whole(c)).transpose()?;
                Op::Limit {
                    count,
                    offset,
                    ties: f.flag("ties"),
                }
            }
            "Distinct" => Op::Distinct {
                on: f.opt("on").map(|c| self.cols(c)).transpose()?,
            },
            "SetOp" => {
                let kind = self.word_of(f.req("kind")?, SetKind::from_word, "set operation")?;
                let all = f.choice("all", "distinct")?;
                Op::SetOp {
                    kind,
                    all,
                    map: self.map(f.req("map")?)?,
                }
            }
            "RecursiveUnion" => {
                let all = f.choice("all", "distinct")?;
                let work = self.cols(f.req("work")?)?;
                let map = self.map(f.req("map")?)?;
                let search = f.opt("search").map(|c| self.string(c)).transpose()?;
                let cycle = f.opt("cycle").map(|c| self.string(c)).transpose()?;
                Op::RecursiveUnion {
                    all,
                    work,
                    map,
                    search,
                    cycle,
                }
            }
            "WorkTable" => Op::WorkTable {
                cols: self.cols(f.req("cols")?)?,
            },
            "Sample" => {
                let method =
                    self.word_of(f.req("method")?, SampleMethod::from_word, "sample method")?;
                let percent = self.expr_whole(f.req("percent")?)?;
                let seed = f.opt("seed").map(|c| self.expr_whole(c)).transpose()?;
                Op::Sample {
                    method,
                    percent,
                    seed,
                }
            }
            "Pivot" => {
                let group = self.cols(f.req("group")?)?;
                let pivot = self.col_whole(f.req("for")?)?;
                let mut cc = f.req("cells")?;
                let cells = cc.list(|x| {
                    let mut g = x.group()?;
                    let value = self.expr(&mut g, 0)?;
                    g.expect(", ")?;
                    let agg = self.agg(&mut g)?;
                    g.end()?;
                    Ok(PivotCell { value, agg })
                })?;
                Op::Pivot {
                    group,
                    pivot,
                    cells,
                }
            }
            "Unpivot" => {
                let cols = self.cols(f.req("cols")?)?;
                let value = self.col_whole(f.req("value")?)?;
                let name = self.col_whole(f.req("name")?)?;
                Op::Unpivot {
                    cols,
                    value,
                    name,
                    include_nulls: f.flag("include-nulls"),
                }
            }
            "MatchRecognize" => {
                let partition = self.cols(f.req("partition")?)?;
                let order = self.sort_keys(f.req("order")?)?;
                let mut mc = f.req("measures")?;
                let measures = mc.list(|x| {
                    let c = self.col(x)?;
                    x.expect(" := ")?;
                    Ok((c, x.squoted()?))
                })?;
                let rows = f.req("rows")?;
                let all_rows = self.word_of(
                    rows,
                    |w| match w {
                        "all" => Some(true),
                        "one" => Some(false),
                        _ => None,
                    },
                    "rows mode",
                )?;
                let skip = self.string(f.req("skip")?)?;
                let pattern = self.string(f.req("pattern")?)?;
                let mut dc = f.req("define")?;
                let define = dc.list(|x| {
                    let n = x.ident()?;
                    x.expect(" := ")?;
                    Ok((n, x.squoted()?))
                })?;
                Op::MatchRecognize {
                    partition,
                    order,
                    measures,
                    all_rows,
                    skip,
                    pattern,
                    define,
                }
            }
            "Assert" => {
                let cond = self.expr_whole(f.req("cond")?)?;
                let payload = f
                    .opt("payload")
                    .map(|c| self.exprs(c))
                    .transpose()?
                    .unwrap_or_default();
                Op::Assert { cond, payload }
            }
            "Choose" => {
                let when = self.exprs(f.req("when")?)?;
                Op::Choose {
                    when,
                    map: self.map(f.req("map")?)?,
                }
            }
            "Match" => {
                let graph = qname_whole(f.req("graph")?)?;
                let pattern = self.string(f.req("pattern")?)?;
                let mut vc = f.req("vars")?;
                let vars = vc.list(|x| {
                    let c = self.col(x)?;
                    x.expect(" := ")?;
                    let at = *x;
                    let w = x.word()?;
                    Ok((c, flag_word(&at, w, VarKind::from_word, "variable kind")?))
                })?;
                let mode = f
                    .opt("mode")
                    .map(|c| self.word_of(c, PathMode::from_word, "path mode"))
                    .transpose()?;
                Op::Match {
                    graph,
                    pattern,
                    vars,
                    mode,
                    optional: f.flag("optional"),
                }
            }
            "Expand" => {
                let graph = qname_whole(f.req("graph")?)?;
                let from = self.col_whole(f.req("from")?)?;
                let (label, dir) = edge(f.req("edge")?)?;
                let to = self.col_whole(f.req("to")?)?;
                let via = f.opt("via").map(|c| self.col_whole(c)).transpose()?;
                Op::Expand {
                    graph,
                    from,
                    label,
                    dir,
                    to,
                    via,
                }
            }
            "PathSearch" => {
                let graph = qname_whole(f.req("graph")?)?;
                let from = self.col_whole(f.req("from")?)?;
                let (label, dir) = edge(f.req("edge")?)?;
                let mut h = f.req("hops")?;
                let min = h.number()?;
                h.expect("..")?;
                let max = if h.eat("inf") {
                    None
                } else {
                    Some(h.number()?)
                };
                h.end()?;
                let to_u32 =
                    |v: u64| u32::try_from(v).map_err(|_| h.error("hop count out of range"));
                let (min_hops, max_hops) = (to_u32(min)?, max.map(to_u32).transpose()?);
                let mode = self.word_of(f.req("mode")?, PathMode::from_word, "path mode")?;
                let mut s = f.req("select")?;
                let select = match s.word()? {
                    "all" => PathSelect::All,
                    "any" => PathSelect::Any,
                    "shortest" => {
                        s.expect(" ")?;
                        let k = s.number()?;
                        PathSelect::Shortest(u32::try_from(k).map_err(|_| s.error("out of range"))?)
                    }
                    _ => return s.err("expected `all`, `any` or `shortest k`"),
                };
                s.end()?;
                let to = self.col_whole(f.req("to")?)?;
                let path = self.col_whole(f.req("path")?)?;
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
                }
            }
            "WcojJoin" => {
                let vars = self.cols(f.req("vars")?)?;
                Op::WcojJoin {
                    vars,
                    order: self.cols(f.req("order")?)?,
                }
            }
            "DocNavigate" => {
                let src = self.col_whole(f.req("src")?)?;
                let path = self.string(f.req("path")?)?;
                let strict = f.choice("strict", "lax")?;
                let ty = f.opt("as").map(|c| parse_type(&c)).transpose()?;
                let out = self.col_whole(f.req("out")?)?;
                Op::DocNavigate {
                    src,
                    path,
                    strict,
                    ty,
                    out,
                }
            }
            "Unnest" => {
                let src = self.expr_whole(f.req("src")?)?;
                let elem = self.col_whole(f.req("elem")?)?;
                let ordinality = f.opt("ordinality").map(|c| self.col_whole(c)).transpose()?;
                Op::Unnest {
                    src,
                    elem,
                    ordinality,
                    outer: f.flag("outer"),
                }
            }
            "TreeDescendants" | "TreeAncestors" => {
                let src = self.col_whole(f.req("src")?)?;
                let out = self.col_whole(f.req("out")?)?;
                let depth = f.opt("depth").map(|c| self.col_whole(c)).transpose()?;
                let max = f.opt("max").map(|c| self.expr_whole(c)).transpose()?;
                let inclusive = f.flag("inclusive");
                if name == "TreeDescendants" {
                    Op::TreeDescendants {
                        src,
                        out,
                        depth,
                        max,
                        inclusive,
                    }
                } else {
                    Op::TreeAncestors {
                        src,
                        out,
                        depth,
                        max,
                        inclusive,
                    }
                }
            }
            "TopKByScore" => {
                let score = self.expr_whole(f.req("score")?)?;
                let k = self.expr_whole(f.req("k")?)?;
                Op::TopKByScore {
                    score,
                    k,
                    out: self.col_whole(f.req("out")?)?,
                }
            }
            "AsOf" => Op::AsOf {
                at: self.expr_whole(f.req("at")?)?,
            },
            "TimeBucket" => {
                let src = self.col_whole(f.req("src")?)?;
                let width = self.expr_whole(f.req("width")?)?;
                let origin = f.opt("origin").map(|c| self.expr_whole(c)).transpose()?;
                Op::TimeBucket {
                    src,
                    width,
                    origin,
                    out: self.col_whole(f.req("out")?)?,
                }
            }
            "GapFill" => {
                let bucket = self.col_whole(f.req("bucket")?)?;
                let from = self.expr_whole(f.req("from")?)?;
                let to = self.expr_whole(f.req("to")?)?;
                let width = self.expr_whole(f.req("width")?)?;
                let partition = f
                    .opt("partition")
                    .map(|c| self.cols(c))
                    .transpose()?
                    .unwrap_or_default();
                let mut fc = f.req("fill")?;
                let fill = fc.list(|x| {
                    let c = self.col(x)?;
                    x.expect(" ")?;
                    let at = *x;
                    let w = x.word()?;
                    Ok((c, flag_word(&at, w, FillMode::from_word, "fill mode")?))
                })?;
                Op::GapFill {
                    bucket,
                    from,
                    to,
                    width,
                    partition,
                    fill,
                }
            }
            "Insert" => {
                let table = qname_whole(f.req("table")?)?;
                let mut mc = f.req("map")?;
                let map = mc.list(|x| {
                    let c = self.col(x)?;
                    x.expect(" -> ")?;
                    Ok((c, x.ident()?))
                })?;
                let returning = f
                    .opt("returning")
                    .map(|c| self.out_items(c))
                    .transpose()?
                    .unwrap_or_default();
                Op::Insert {
                    table,
                    map,
                    returning,
                }
            }
            "Update" => {
                let table = qname_whole(f.req("table")?)?;
                let rowid = self.col_whole(f.req("rowid")?)?;
                let set = self.named_exprs(f.req("set")?)?;
                let returning = f
                    .opt("returning")
                    .map(|c| self.out_items(c))
                    .transpose()?
                    .unwrap_or_default();
                Op::Update {
                    table,
                    rowid,
                    set,
                    returning,
                }
            }
            "Delete" => {
                let table = qname_whole(f.req("table")?)?;
                let rowid = self.col_whole(f.req("rowid")?)?;
                let returning = f
                    .opt("returning")
                    .map(|c| self.out_items(c))
                    .transpose()?
                    .unwrap_or_default();
                Op::Delete {
                    table,
                    rowid,
                    returning,
                }
            }
            "Merge" => {
                let table = qname_whole(f.req("table")?)?;
                let rowid = self.col_whole(f.req("rowid")?)?;
                let on = self.expr_whole(f.req("on")?)?;
                let mut wc = f.req("when")?;
                let when = wc.list(|x| {
                    let matched = match x.word()? {
                        "matched" => true,
                        "not-matched" => false,
                        _ => return x.err("expected `matched` or `not-matched`"),
                    };
                    let cond = if x.eat(" if") {
                        let g = x.group()?;
                        Some(self.expr_whole(g)?)
                    } else {
                        None
                    };
                    x.expect(" then ")?;
                    let action = match x.word()? {
                        "update" => MergeAction::Update(self.named_exprs(x.group()?)?),
                        "insert" => MergeAction::Insert(self.named_exprs(x.group()?)?),
                        "delete" => MergeAction::Delete,
                        _ => return x.err("expected `update(…)`, `insert(…)` or `delete`"),
                    };
                    Ok(MergeWhen {
                        matched,
                        cond,
                        action,
                    })
                })?;
                let returning = f
                    .opt("returning")
                    .map(|c| self.out_items(c))
                    .transpose()?
                    .unwrap_or_default();
                Op::Merge {
                    table,
                    rowid,
                    on,
                    when,
                    returning,
                }
            }
            "Truncate" => {
                let mut c = f.req("tables")?;
                Op::Truncate {
                    tables: c.list(qname)?,
                }
            }
            "Export" => {
                let path = self.expr_whole(f.req("path")?)?;
                let format = ident_whole(f.req("format")?)?;
                let compression = f.opt("compression").map(ident_whole).transpose()?;
                Op::Export {
                    path,
                    format,
                    compression,
                    overwrite: f.flag("overwrite"),
                }
            }
            "CreateTable" => {
                let table = qname_whole(f.req("table")?)?;
                let temporary = f.flag("temporary");
                let replace = f.flag("replace");
                let if_not_exists = f.flag("if-not-exists");
                let on_commit = f
                    .opt("on-commit")
                    .map(|c| self.word_of(c, OnCommit::from_word, "on-commit action"))
                    .transpose()?;
                let columns = self.strings(f.req("columns")?)?;
                let constraints = self.strings(f.req("constraints")?)?;
                Op::CreateTable {
                    table,
                    temporary,
                    replace,
                    if_not_exists,
                    on_commit,
                    columns,
                    constraints,
                }
            }
            "AlterTable" => {
                let table = qname_whole(f.req("table")?)?;
                Op::AlterTable {
                    table,
                    actions: self.strings(f.req("actions")?)?,
                }
            }
            "DropTable" | "DropIndex" | "DropPropertyGraph" | "DropSchema" => {
                let name_q = qname_whole(f.req("name")?)?;
                let if_exists = f.flag("if-exists");
                let cascade = f.choice("cascade", "restrict")?;
                match name {
                    "DropTable" => Op::DropTable {
                        name: name_q,
                        if_exists,
                        cascade,
                    },
                    "DropIndex" => Op::DropIndex {
                        name: name_q,
                        if_exists,
                        cascade,
                    },
                    "DropPropertyGraph" => Op::DropPropertyGraph {
                        name: name_q,
                        if_exists,
                        cascade,
                    },
                    _ => Op::DropSchema {
                        name: name_q,
                        if_exists,
                        cascade,
                    },
                }
            }
            "CreateIndex" => {
                let name_q = qname_whole(f.req("name")?)?;
                let table = qname_whole(f.req("table")?)?;
                let keys = self.strings(f.req("keys")?)?;
                let unique = f.flag("unique");
                let include = f
                    .opt("include")
                    .map(|c| self.strings(c))
                    .transpose()?
                    .unwrap_or_default();
                let filter = f.opt("where").map(|c| self.string(c)).transpose()?;
                Op::CreateIndex {
                    name: name_q,
                    table,
                    keys,
                    unique,
                    include,
                    filter,
                }
            }
            "CreatePropertyGraph" => {
                let name_q = qname_whole(f.req("name")?)?;
                let nodes = self.strings(f.req("nodes")?)?;
                Op::CreatePropertyGraph {
                    name: name_q,
                    nodes,
                    edges: self.strings(f.req("edges")?)?,
                }
            }
            "CreateSchema" => {
                let name_q = qname_whole(f.req("name")?)?;
                Op::CreateSchema {
                    name: name_q,
                    if_not_exists: f.flag("if-not-exists"),
                }
            }
            "Transaction" => {
                let action =
                    self.word_of(f.req("action")?, TxnAction::from_word, "transaction action")?;
                let tname = f.opt("name").map(ident_whole).transpose()?;
                let isolation = f.opt("isolation").map(|c| self.string(c)).transpose()?;
                let access = f
                    .opt("access")
                    .map(|c| self.word_of(c, Access::from_word, "access mode"))
                    .transpose()?;
                Op::Transaction {
                    action,
                    name: tname,
                    isolation,
                    access,
                    chain: f.flag("chain"),
                }
            }
            "Session" => {
                let action =
                    self.word_of(f.req("action")?, SessionAction::from_word, "session action")?;
                let item = f.opt("item").map(|c| self.string(c)).transpose()?;
                let value = f.opt("value").map(|c| self.expr_whole(c)).transpose()?;
                Op::Session {
                    action,
                    item,
                    value,
                }
            }
            _ => return f.here().err(format!("`{name}` is not an operator")),
        })
    }
}

fn qname(c: &mut Cursor<'_>) -> Result<QName, ReadError> {
    let mut parts = vec![c.ident()?];
    while c.eat(".") {
        parts.push(c.ident()?);
    }
    Ok(QName(parts))
}

fn qname_whole(mut c: Cursor<'_>) -> Result<QName, ReadError> {
    let q = qname(&mut c)?;
    c.end()?;
    Ok(q)
}

fn ident_whole(mut c: Cursor<'_>) -> Result<String, ReadError> {
    let s = c.ident()?;
    c.end()?;
    Ok(s)
}

fn edge(mut c: Cursor<'_>) -> Result<(String, Direction), ReadError> {
    let label = c.ident()?;
    c.expect(", ")?;
    let at = c;
    let w = c.word()?;
    c.end()?;
    Ok((label, flag_word(&at, w, Direction::from_word, "direction")?))
}
