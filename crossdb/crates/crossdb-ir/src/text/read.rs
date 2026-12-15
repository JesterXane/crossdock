//! The reader: any well-formed file, any numbering; every property line is re-derived and checked.

use super::cursor::Cursor;
use super::write::{Numbering, Printer};
use super::{HEADER, HEADER_V1, ReadError};
use crate::expr::{Arg, Expr, Func, PathStep};
use crate::graph::{
    EdgeDir, Element, GraphAction, GraphItem, InsertElement, LabelExpr, PathMode, PathPattern,
    PathPrefix, PathTerm, Search,
};
use crate::id::{ColId, ColSet, ExprId, NodeId, ParamId};
use crate::ir::{Column, Ir, IrError, MAX_EXPR_DEPTH, Param};
use crate::op::{
    Access, AggCall, ApplyKind, Behavior, Direction, FillMode, Frame, FrameBound, FrameExclude,
    FrameUnits, Hop, HopCount, JoinKind, JtCol, MatchMode, MergeAction, MergeWhen, OnCommit, Op,
    OutItem, PathSelect, PatternMode, PivotCell, QName, Quotes, RecCycle, RecSearch, RepeatUnit,
    RowPattern, RowsPerMatch, SampleMethod, SessionAction, SetKind, SetMap, SortKey, TableModel,
    TableOnError,
    TxnAction, UnpivotGroup, WinCall, Wrapper,
};
use crossdb_types::ty::Type;
use crossdb_types::value::{Value, parse_element};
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
    /// How many path filters enclose the expression being read: `@` is allowed only inside one.
    in_filter: usize,
    /// A version 1 file (wiki "Reading version 1").
    v1: bool,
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
    let v1 = match lines.next() {
        Some((_, l)) if l == HEADER => false,
        Some((_, l)) if l == HEADER_V1 => true,
        _ => {
            return Err(top(&format!(
                "the first line must be `{HEADER}` (or `{HEADER_V1}`)"
            )));
        }
    };
    let mut r = Reader {
        ir: Ir::new(),
        params: HashMap::new(),
        cols: HashMap::new(),
        nodes: HashMap::new(),
        num: Numbering {
            node: Vec::new(),
            col: Vec::new(),
        },
        in_filter: 0,
        v1,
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
                base_names: false,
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
        let marker = read_marker(c)?;
        c.expect(" ")?;
        let (ty, nullable) = split_type(c)?;
        c.end()?;
        let id = self
            .ir
            .add_param(Param {
                marker: marker.clone(),
                ty,
                nullable,
            })
            .map_err(|e| ir_err(c, e))?;
        self.params.insert(marker, id);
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
            Some('@') => {
                if self.in_filter == 0 {
                    return c.err("`@` is the current element, only inside a path filter");
                }
                c.at += 1;
                Expr::Current
            }
            Some('$') => {
                c.at += 1;
                let at = *c;
                let m = read_marker(c)?;
                let p = self.params.get(&m).copied().ok_or_else(|| {
                    at.error(format!("parameter ${} is not declared", marker_text(&m)))
                })?;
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
                        c.expect("<")?;
                        let t = c.raw_until(&['>'])?;
                        c.expect(">")?;
                        let ty = parse_type(&t)?;
                        let mut g = c.group()?;
                        let (arg, strict, path) = self.path_args(&mut g, depth)?;
                        Expr::Navigate {
                            arg,
                            strict,
                            path,
                            ty,
                        }
                    }
                    "has" => {
                        let mut g = c.group()?;
                        let (arg, strict, path) = self.path_args(&mut g, depth)?;
                        Expr::Has { arg, strict, path }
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
                        let groups = func.group_names();
                        let args = g.list(|x| self.arg(x, &groups, depth + 1))?;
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
        let args = g.list(|y| self.arg(y, &[], 0))?;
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

    /// A `MatchRecognize` measure or condition: CrossQL text in a version 1 file, else an expression, where
    /// `legacy('…')` is version 1 text again. `ty` is a legacy item's type.
    fn pattern_expr(&mut self, x: &mut Cursor<'_>, ty: Type) -> Result<ExprId, ReadError> {
        let at = *x;
        let text = if self.v1 {
            x.squoted()?
        } else if x.eat("legacy(") {
            let t = x.squoted()?;
            x.expect(")")?;
            t
        } else {
            return self.expr(x, 0);
        };
        self.ir
            .add_expr(Expr::Legacy { text, ty })
            .map_err(|err| ir_err(&at, err))
    }

    /// A window frame: `rows, preceding(e), current-row[, exclude(ties)]`, or CrossQL's text in a version 1 file.
    fn frame(&mut self, mut g: Cursor<'_>) -> Result<Frame, ReadError> {
        if self.v1 {
            let at = g;
            let text = self.string(g)?;
            let (units, start, end, exclude) = v1_frame(&text).map_err(|e| at.error(e))?;
            let mut bound = |b: V1Bound| -> Result<FrameBound, ReadError> {
                let lit = |r: &mut Self, n: i64| {
                    r.ir.add_expr(Expr::Lit {
                        ty: Type::Int64,
                        value: Some(Value::Int64(n)),
                    })
                    .map_err(|err| ir_err(&at, err))
                };
                Ok(match b {
                    V1Bound::UnboundedPreceding => FrameBound::UnboundedPreceding,
                    V1Bound::Preceding(n) => FrameBound::Preceding(lit(self, n)?),
                    V1Bound::CurrentRow => FrameBound::CurrentRow,
                    V1Bound::Following(n) => FrameBound::Following(lit(self, n)?),
                    V1Bound::UnboundedFollowing => FrameBound::UnboundedFollowing,
                })
            };
            let start = bound(start)?;
            let end = bound(end)?;
            return Ok(Frame {
                units,
                start,
                end,
                exclude,
            });
        }
        let units = {
            let at = g;
            let w = g.word()?;
            FrameUnits::from_word(w)
                .ok_or_else(|| at.error("expected `rows`, `range` or `groups`"))?
        };
        g.expect(", ")?;
        let start = self.bound(&mut g)?;
        g.expect(", ")?;
        let end = self.bound(&mut g)?;
        let exclude = if g.eat(", exclude") {
            let mut x = g.group()?;
            let at = x;
            let w = x.word()?;
            x.end()?;
            Some(
                FrameExclude::from_word(w)
                    .ok_or_else(|| at.error("expected `current-row`, `group` or `ties`"))?,
            )
        } else {
            None
        };
        g.end()?;
        Ok(Frame {
            units,
            start,
            end,
            exclude,
        })
    }

    fn bound(&mut self, g: &mut Cursor<'_>) -> Result<FrameBound, ReadError> {
        let at = *g;
        Ok(match g.word()? {
            "unbounded-preceding" => FrameBound::UnboundedPreceding,
            "current-row" => FrameBound::CurrentRow,
            "unbounded-following" => FrameBound::UnboundedFollowing,
            w @ ("preceding" | "following") => {
                let e = self.expr_whole(g.group()?)?;
                if w == "preceding" {
                    FrameBound::Preceding(e)
                } else {
                    FrameBound::Following(e)
                }
            }
            _ => return at.err("expected a frame bound"),
        })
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

    /// A `PathSearch` hop count: a number, or a parameter.
    fn hop_count(&mut self, c: &mut Cursor<'_>) -> Result<HopCount, ReadError> {
        if c.peek().is_some_and(|x| x.is_ascii_digit()) {
            let at = *c;
            let n = c.number()?;
            return u32::try_from(n)
                .map(HopCount::Lit)
                .map_err(|_| at.error("hop count out of range"));
        }
        let mut e = c.raw_until(&['.'])?;
        let x = self.expr(&mut e, 0)?;
        e.end()?;
        Ok(HopCount::Expr(x))
    }

    /// `#v, e`: an `each-edge` or `each-node` variable and its condition.
    fn each(&mut self, mut c: Cursor<'_>) -> Result<(ColId, ExprId), ReadError> {
        let v = c.raw_until(&[','])?;
        let col = self.col_whole(v)?;
        c.expect(", ")?;
        let e = self.expr(&mut c, 0)?;
        c.end()?;
        Ok((col, e))
    }

    /// `hop(edge(<labels>, <dir>), to(#x)[, via(#e)][, edge-where(e)][, to-labels(<labels>)][, to-where(e)])`.
    fn hop(&mut self, c: &mut Cursor<'_>) -> Result<Hop, ReadError> {
        c.expect("hop")?;
        let mut g = c.group()?;
        let parts = g.list(|x| {
            let at = *x;
            let w = x.word()?;
            let inner = x.group()?;
            Ok((w, inner, at))
        })?;
        let mut it = parts.into_iter().peekable();
        fn field<'b, I: Iterator<Item = (&'b str, Cursor<'b>, Cursor<'b>)>>(
            it: &mut std::iter::Peekable<I>,
            name: &str,
        ) -> Option<Cursor<'b>> {
            it.next_if(|p| p.0 == name).map(|p| p.1)
        }
        let Some(e) = field(&mut it, "edge") else {
            return g.err("expected `edge(…)`");
        };
        let (label, dir) = edge(e)?;
        let Some(t) = field(&mut it, "to") else {
            return g.err("expected `to(…)`");
        };
        let to = self.col_whole(t)?;
        let via = field(&mut it, "via")
            .map(|c| self.col_whole(c))
            .transpose()?;
        let edge_where = field(&mut it, "edge-where")
            .map(|c| self.expr_whole(c))
            .transpose()?;
        let to_labels = field(&mut it, "to-labels").map(labels_whole).transpose()?;
        let to_where = field(&mut it, "to-where")
            .map(|c| self.expr_whole(c))
            .transpose()?;
        if let Some(p) = it.next() {
            return p.2.err(format!("`{}` is not a hop field here", p.0));
        }
        Ok(Hop {
            label,
            dir,
            to,
            via,
            edge_where,
            to_labels,
            to_where,
        })
    }

    /// `depth|breadth, by(#a, …), set(#s)`.
    fn rec_search(&mut self, mut c: Cursor<'_>) -> Result<RecSearch, ReadError> {
        let at = c;
        let depth_first = match c.word()? {
            "depth" => true,
            "breadth" => false,
            w => return at.err(format!("expected `depth` or `breadth`, not `{w}`")),
        };
        c.expect(", by")?;
        let by = self.cols(c.group()?)?;
        c.expect(", set")?;
        let set = self.col_whole(c.group()?)?;
        c.end()?;
        Ok(RecSearch {
            depth_first,
            by,
            set,
        })
    }

    /// `by(#a, …), set(#c), mark(v, d)?, using(#p)`.
    fn rec_cycle(&mut self, mut c: Cursor<'_>) -> Result<RecCycle, ReadError> {
        c.expect("by")?;
        let by = self.cols(c.group()?)?;
        c.expect(", set")?;
        let set = self.col_whole(c.group()?)?;
        let mark = if c.eat(", mark") {
            let mut g = c.group()?;
            let v = self.expr(&mut g, 0)?;
            g.expect(", ")?;
            let d = self.expr(&mut g, 0)?;
            g.end()?;
            Some((v, d))
        } else {
            None
        };
        c.expect(", using")?;
        let using = self.col_whole(c.group()?)?;
        c.end()?;
        Ok(RecCycle {
            by,
            set,
            mark,
            using,
        })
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
                let on = f.opt("on").map(|c| self.expr_whole(c)).transpose()?;
                let out = f.opt("out").map(|c| self.col_whole(c)).transpose()?;
                Op::Apply {
                    kind,
                    params,
                    on,
                    out,
                }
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
                        Some(self.frame(over.group()?)?)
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
                let search = f.opt("search").map(|c| self.rec_search(c)).transpose()?;
                let cycle = f.opt("cycle").map(|c| self.rec_cycle(c)).transpose()?;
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
                let mut gc = f.req("groups")?;
                let groups = gc.list(|x| {
                    let inner = x.group()?;
                    let cols = self.cols(inner)?;
                    x.expect(" ")?;
                    let label = self.expr(x, 0)?;
                    Ok(UnpivotGroup { cols, label })
                })?;
                let values = self.cols(f.req("values")?)?;
                let name = self.col_whole(f.req("name")?)?;
                Op::Unpivot {
                    groups,
                    values,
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
                    let ty = self.ir.column(c).ty.clone();
                    Ok((c, self.pattern_expr(x, ty)?))
                })?;
                let rows = self.word_of(f.req("rows")?, RowsPerMatch::from_word, "rows mode")?;
                let skip = self.string(f.req("skip")?)?;
                let mode = f
                    .opt("mode")
                    .map(|c| self.word_of(c, PatternMode::from_word, "pattern mode"))
                    .transpose()?;
                let pc = f.req("pattern")?;
                let text = if self.v1 {
                    self.string(pc)?
                } else {
                    pc.rest().to_owned()
                };
                let pattern = RowPattern::parse(&text, self.v1).map_err(|e| pc.error(e))?;
                let subsets = match f.opt("subsets") {
                    None => Vec::new(),
                    Some(mut sc) => sc.list(|x| {
                        let n = x.ident()?;
                        x.expect(" := ")?;
                        let mut g = x.group()?;
                        let vars = g.list(|y| y.ident())?;
                        Ok((n, vars))
                    })?,
                };
                let mut dc = f.req("define")?;
                let define = dc.list(|x| {
                    let n = x.ident()?;
                    x.expect(" := ")?;
                    Ok((n, self.pattern_expr(x, Type::Boolean)?))
                })?;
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
                let mut pc = f.req("pattern")?;
                let pattern = pc.list(|x| self.path_pattern(x))?;
                let keep = f
                    .opt("keep")
                    .map(|mut c| {
                        let p = self
                            .path_prefix(&mut c)?
                            .ok_or_else(|| c.error("expected a path prefix"))?;
                        c.end()?;
                        Ok(p)
                    })
                    .transpose()?;
                let match_mode = f
                    .opt("match-mode")
                    .map(|c| self.word_of(c, MatchMode::from_word, "match mode"))
                    .transpose()?;
                let filter = f.opt("where").map(|c| self.expr_whole(c)).transpose()?;
                Op::Match {
                    graph,
                    pattern,
                    keep,
                    match_mode,
                    filter,
                    optional: f.flag("optional"),
                }
            }
            "NodeScan" => {
                let graph = qname_whole(f.req("graph")?)?;
                let node = self.col_whole(f.req("node")?)?;
                let labels = f.opt("labels").map(labels_whole).transpose()?;
                let filter = f.opt("where").map(|c| self.expr_whole(c)).transpose()?;
                Op::NodeScan {
                    graph,
                    node,
                    labels,
                    filter,
                    optional: f.flag("optional"),
                }
            }
            "Expand" => {
                let graph = qname_whole(f.req("graph")?)?;
                let from = self.col_whole(f.req("from")?)?;
                let (label, dir) = edge(f.req("edge")?)?;
                let to = self.col_whole(f.req("to")?)?;
                let via = f.opt("via").map(|c| self.col_whole(c)).transpose()?;
                let edge_where = f
                    .opt("edge-where")
                    .map(|c| self.expr_whole(c))
                    .transpose()?;
                let to_labels = f.opt("to-labels").map(labels_whole).transpose()?;
                let to_where = f.opt("to-where").map(|c| self.expr_whole(c)).transpose()?;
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
                    optional: f.flag("optional"),
                }
            }
            "PathSearch" => {
                let graph = qname_whole(f.req("graph")?)?;
                let from = self.col_whole(f.req("from")?)?;
                let unit = match f.opt("edge") {
                    Some(c) => {
                        let (label, dir) = edge(c)?;
                        RepeatUnit::Edge(label, dir)
                    }
                    None => {
                        let mut c = f.req("steps")?;
                        let hops = c.list(|x| self.hop(x))?;
                        if hops.is_empty() {
                            return c.err("expected at least one `hop(…)`");
                        }
                        RepeatUnit::Steps(hops)
                    }
                };
                let mut h = f.req("hops")?;
                let min_hops = self.hop_count(&mut h)?;
                h.expect("..")?;
                let max_hops = if h.eat("inf") {
                    None
                } else {
                    Some(self.hop_count(&mut h)?)
                };
                h.end()?;
                let mode = self.word_of(f.req("mode")?, PathMode::from_word, "path mode")?;
                let mut s = f.req("select")?;
                let select = match s.word()? {
                    "all" => PathSelect::All,
                    "all-shortest" => PathSelect::AllShortest,
                    "any" if s.at_end() => PathSelect::Any,
                    "any" => {
                        s.expect(" ")?;
                        PathSelect::AnyK(self.expr(&mut s, 0)?)
                    }
                    "shortest" => {
                        s.expect(" ")?;
                        PathSelect::Shortest(self.expr(&mut s, 0)?)
                    }
                    _ => {
                        return s
                            .err("expected `all`, `any`, `any k`, `shortest k` or `all-shortest`");
                    }
                };
                s.end()?;
                let to = self.col_whole(f.req("to")?)?;
                let path = self.col_whole(f.req("path")?)?;
                let to_labels = f.opt("to-labels").map(labels_whole).transpose()?;
                let filter = f.opt("where").map(|c| self.expr_whole(c)).transpose()?;
                let mut each_edge = Vec::new();
                while let Some(c) = f.opt("each-edge") {
                    each_edge.push(self.each(c)?);
                }
                let mut each_node = Vec::new();
                while let Some(c) = f.opt("each-node") {
                    each_node.push(self.each(c)?);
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
                    optional: f.flag("optional"),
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
                let strict = f.choice("strict", "lax")?;
                let mut pc = f.req("path")?;
                let path = self.path(&mut pc, 0)?;
                pc.end()?;
                let out = self.col_whole(f.req("out")?)?;
                Op::DocNavigate {
                    src,
                    strict,
                    path,
                    out,
                }
            }
            "JsonTable" => {
                let ctx = self.expr_whole(f.req("ctx")?)?;
                let format_json = f.flag("format-json");
                let path = self.expr_whole(f.req("path")?)?;
                let passing = match f.opt("passing") {
                    Some(mut c) => c.list(|x| {
                        let n = x.squoted()?;
                        x.expect(" := ")?;
                        Ok((n, self.expr(x, 0)?))
                    })?,
                    None => Vec::new(),
                };
                let mut cc = f.req("cols")?;
                let cols = cc.list(|x| self.jt_col(x, 0))?;
                let on_error = f
                    .opt("on-error")
                    .map(|c| self.word_of(c, TableOnError::from_word, "JsonTable on-error"))
                    .transpose()?;
                Op::JsonTable {
                    ctx,
                    format_json,
                    path,
                    passing,
                    cols,
                    on_error,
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
            "GraphChange" => {
                let graph = qname_whole(f.req("graph")?)?;
                let action =
                    self.word_of(f.req("action")?, GraphAction::from_word, "graph action")?;
                let mut ic = f.req("items")?;
                let items = ic.list(|x| self.graph_item(x, action))?;
                Op::GraphChange {
                    graph,
                    action,
                    items,
                    detach: f.flag("detach"),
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
                let model = f
                    .opt("model")
                    .map(|c| self.word_of(c, TableModel::from_word, "table model"))
                    .transpose()?;
                let max_versions = f
                    .opt("max-versions")
                    .map(|mut c| -> Result<u32, ReadError> {
                        let n = c.number()?;
                        c.end()?;
                        u32::try_from(n)
                            .ok()
                            .filter(|n| *n > 0)
                            .ok_or_else(|| c.error("max-versions is from 1 to 4294967295"))
                    })
                    .transpose()?;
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
                let if_not_exists = f.flag("if-not-exists");
                let include = f
                    .opt("include")
                    .map(|c| self.strings(c))
                    .transpose()?
                    .unwrap_or_default();
                let filter = f.opt("where").map(|c| self.string(c)).transpose()?;
                let inverted = f.flag("inverted");
                Op::CreateIndex {
                    name: name_q,
                    table,
                    keys,
                    unique,
                    if_not_exists,
                    include,
                    filter,
                    inverted,
                }
            }
            "CreatePropertyGraph" => {
                let name_q = qname_whole(f.req("name")?)?;
                let if_not_exists = f.flag("if-not-exists");
                let nodes = self.strings(f.req("nodes")?)?;
                Op::CreatePropertyGraph {
                    name: name_q,
                    if_not_exists,
                    nodes,
                    edges: self.strings(f.req("edges")?)?,
                }
            }
            "AlterPropertyGraph" => {
                let name_q = qname_whole(f.req("name")?)?;
                Op::AlterPropertyGraph {
                    name: name_q,
                    actions: self.strings(f.req("actions")?)?,
                }
            }
            "CreateSchema" => {
                let name_q = qname_whole(f.req("name")?)?;
                Op::CreateSchema {
                    name: name_q,
                    if_not_exists: f.flag("if-not-exists"),
                }
            }
            "CreateJsonSchema" => Op::CreateJsonSchema {
                text: self.string(f.req("text")?)?,
                if_not_exists: f.flag("if-not-exists"),
            },
            "DropJsonSchema" => Op::DropJsonSchema {
                id: self.string(f.req("id")?)?,
                if_exists: f.flag("if-exists"),
            },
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

fn edge(mut c: Cursor<'_>) -> Result<(LabelExpr, Direction), ReadError> {
    let mut l = c.raw_until(&[','])?;
    let label = label_expr(&mut l, 0)?;
    l.end()?;
    c.expect(", ")?;
    let at = c;
    let w = c.word()?;
    c.end()?;
    Ok((label, flag_word(&at, w, Direction::from_word, "direction")?))
}

/// A whole field that holds a label expression.
fn labels_whole(mut c: Cursor<'_>) -> Result<LabelExpr, ReadError> {
    let l = label_expr(&mut c, 0)?;
    c.end()?;
    Ok(l)
}

/// The deepest nesting of path patterns, label expressions and `JsonTable` columns the reader accepts.
const MAX_NEST: usize = 64;

impl Reader {
    /// One argument of a call: an expression, a word, a name, a type or an option group.
    fn arg(&mut self, x: &mut Cursor<'_>, groups: &[&str], depth: usize) -> Result<Arg, ReadError> {
        match x.peek() {
            Some('\'') => return Ok(Arg::Name(x.squoted()?)),
            Some(c) if c.is_ascii_uppercase() => {
                let t = parse_type(x)?;
                x.at = x.s.len();
                return Ok(Arg::Type(t));
            }
            Some(c) if c.is_ascii_lowercase() || c == '_' => {
                let mut probe = *x;
                let w = probe.word()?;
                match probe.peek() {
                    Some('(') if groups.contains(&w) => {
                        let mut g = probe.group()?;
                        let items = g.list(|y| self.arg(y, &[], depth))?;
                        *x = probe;
                        return Ok(Arg::Group(w.to_owned(), items));
                    }
                    Some('(' | '<') => {}
                    _ if w.contains('.') => {}
                    _ => {
                        *x = probe;
                        return Ok(Arg::Word(w.to_owned()));
                    }
                }
            }
            _ => {}
        }
        Ok(Arg::Expr(self.expr(x, depth)?))
    }

    /// `d, lax|strict, <path>` inside `navigate<T>(…)` and `has(…)`.
    fn path_args(
        &mut self,
        g: &mut Cursor<'_>,
        depth: usize,
    ) -> Result<(ExprId, bool, Vec<PathStep>), ReadError> {
        let arg = self.expr(g, depth + 1)?;
        g.expect(", ")?;
        let strict = match g.word()? {
            "lax" => false,
            "strict" => true,
            _ => return g.err("expected `lax` or `strict`"),
        };
        g.expect(", ")?;
        let path = self.path(g, depth + 1)?;
        g.end()?;
        Ok((arg, strict, path))
    }

    /// A document path: steps with no spaces between them, at least one.
    fn path(&mut self, c: &mut Cursor<'_>, depth: usize) -> Result<Vec<PathStep>, ReadError> {
        let mut steps = Vec::new();
        while let Some(ch) = c.peek() {
            match ch {
                '.' => {
                    c.at += 1;
                    if c.eat("*") {
                        steps.push(PathStep::AnyMember);
                    } else {
                        steps.push(PathStep::Member(c.ident()?));
                    }
                }
                '[' => {
                    c.at += 1;
                    let mut b = c.raw_until(&[']'])?;
                    c.expect("]")?;
                    let indexes = if b.eat("*") {
                        None
                    } else {
                        let mut v = Vec::new();
                        loop {
                            let a = self.expr(&mut b, depth + 1)?;
                            let to = if b.eat(" to ") {
                                Some(self.expr(&mut b, depth + 1)?)
                            } else {
                                None
                            };
                            v.push((a, to));
                            if !b.eat(", ") {
                                break;
                            }
                        }
                        Some(v)
                    };
                    let filter = if b.eat(" where ") {
                        self.in_filter += 1;
                        let e = self.expr(&mut b, depth + 1);
                        self.in_filter -= 1;
                        Some(e?)
                    } else {
                        None
                    };
                    b.end()?;
                    steps.push(PathStep::Elements { indexes, filter });
                }
                _ => break,
            }
        }
        if steps.is_empty() {
            return c.err("expected a path: `.name`, `.*` or `[…]`");
        }
        Ok(steps)
    }

    /// `[#p = ][prefix ]term`.
    /// A path prefix, or `None` when the next word isn't one.
    fn path_prefix(&mut self, c: &mut Cursor<'_>) -> Result<Option<PathPrefix>, ReadError> {
        let mut probe = *c;
        let Ok(w) = probe.word() else {
            return Ok(None);
        };
        let search = match w {
            "all" => Some(Search::All),
            "any" => {
                let mut q = probe;
                if q.eat(" ") && (q.rest().starts_with('$') || q.rest().starts_with("lit(")) {
                    probe = q;
                    Some(Search::Any(Some(self.expr(&mut probe, 0)?)))
                } else {
                    Some(Search::Any(None))
                }
            }
            "all-shortest" => Some(Search::AllShortest),
            "any-shortest" => Some(Search::AnyShortest),
            "shortest" => {
                probe.expect(" ")?;
                let k = self.expr(&mut probe, 0)?;
                if probe.eat(" groups") {
                    Some(Search::ShortestGroups(k))
                } else {
                    Some(Search::Shortest(k))
                }
            }
            _ => None,
        };
        let mode = match search {
            None => match PathMode::from_word(w) {
                Some(m) => Some(m),
                None => return Ok(None),
            },
            Some(_) => {
                let mut q = probe;
                if q.eat(" ")
                    && let Ok(m) = q.word()
                    && let Some(m) = PathMode::from_word(m)
                {
                    probe = q;
                    Some(m)
                } else {
                    None
                }
            }
        };
        *c = probe;
        Ok(Some(PathPrefix { search, mode }))
    }

    fn path_pattern(&mut self, c: &mut Cursor<'_>) -> Result<PathPattern, ReadError> {
        let mut var = None;
        let mut probe = *c;
        if probe.peek() == Some('#') {
            let v = self.col(&mut probe)?;
            if probe.eat(" = ") {
                var = Some(v);
                *c = probe;
            }
        }
        let prefix = if c.peek().is_some_and(|x| x.is_ascii_lowercase()) {
            let p = self.path_prefix(c)?;
            c.expect(" ")?;
            p
        } else {
            None
        };
        let term = self.term(c, 0)?;
        Ok(PathPattern { var, prefix, term })
    }

    /// Alternation: `a | b` or `a |+| b`.
    fn term(&mut self, c: &mut Cursor<'_>, depth: usize) -> Result<PathTerm, ReadError> {
        if depth >= MAX_NEST {
            return c.err("path patterns nest too deep");
        }
        let first = self.concat(c, depth)?;
        let mut items = vec![first];
        let mut multiset = None;
        loop {
            let at = *c;
            let m = if c.eat(" |+| ") {
                true
            } else if c.eat(" | ") {
                false
            } else {
                break;
            };
            if multiset.is_some_and(|x| x != m) {
                return at.err("`|` and `|+|` don't mix without parentheses");
            }
            multiset = Some(m);
            items.push(self.concat(c, depth)?);
        }
        Ok(match multiset {
            None => items.pop().unwrap_or(PathTerm::Concat(Vec::new())),
            Some(false) => PathTerm::Union(items),
            Some(true) => PathTerm::Multiset(items),
        })
    }

    fn concat(&mut self, c: &mut Cursor<'_>, depth: usize) -> Result<PathTerm, ReadError> {
        let mut items = vec![self.quantified(c, depth)?];
        while matches!(c.peek(), Some('(' | '-' | '<' | '~' | '#')) {
            items.push(self.quantified(c, depth)?);
        }
        Ok(if items.len() == 1 {
            items.pop().unwrap_or(PathTerm::Concat(Vec::new()))
        } else {
            PathTerm::Concat(items)
        })
    }

    fn quantified(&mut self, c: &mut Cursor<'_>, depth: usize) -> Result<PathTerm, ReadError> {
        let t = self.primary(c, depth)?;
        if !c.eat("{") {
            return Ok(t);
        }
        let min = c.number()?;
        c.expect(",")?;
        let max = if c.eat("inf") {
            None
        } else {
            Some(c.number()?)
        };
        c.expect("}")?;
        Ok(PathTerm::Quantified {
            term: Box::new(t),
            min,
            max,
        })
    }

    fn primary(&mut self, c: &mut Cursor<'_>, depth: usize) -> Result<PathTerm, ReadError> {
        if c.peek() == Some('#') {
            let var = self.col(c)?;
            c.expect(" = ")?;
            return self.paren(c, Some(var), depth);
        }
        if c.rest().starts_with("(#") {
            let mut probe = *c;
            probe.at += 1;
            self.col(&mut probe)?;
            if probe.rest().starts_with(" = ") {
                return self.paren(c, None, depth);
            }
            c.at += 1;
            let mut inner = c.raw_until(&[')'])?;
            c.expect(")")?;
            let e = self.element(&mut inner, depth)?;
            return Ok(PathTerm::Node(e));
        }
        if c.peek() == Some('(') {
            return self.paren(c, None, depth);
        }
        let (mut inner, dir) = edge_parts(c)?;
        let e = self.element(&mut inner, depth)?;
        Ok(PathTerm::Edge(e, dir))
    }

    /// `([mode ]term[ where(e)])`, after any `#p = `.
    fn paren(
        &mut self,
        c: &mut Cursor<'_>,
        var: Option<ColId>,
        depth: usize,
    ) -> Result<PathTerm, ReadError> {
        let mut g = c.group()?;
        let mut mode = None;
        let mut probe = g;
        if let Ok(w) = probe.word()
            && let Some(m) = PathMode::from_word(w)
            && probe.eat(" ")
        {
            mode = Some(m);
            g = probe;
        }
        let term = self.term(&mut g, depth + 1)?;
        let filter = if g.eat(" where") {
            let w = g.group()?;
            Some(self.expr_whole(w)?)
        } else {
            None
        };
        g.end()?;
        Ok(PathTerm::Paren {
            var,
            mode,
            term: Box::new(term),
            filter,
        })
    }

    /// `#v[ :labels][ where(e)]`, the inside of a node or edge.
    fn element(&mut self, c: &mut Cursor<'_>, depth: usize) -> Result<Element, ReadError> {
        let col = self.col(c)?;
        let labels = if c.eat(" :") {
            Some(label_expr(c, depth)?)
        } else {
            None
        };
        let filter = if c.eat(" where") {
            let w = c.group()?;
            Some(self.expr_whole(w)?)
        } else {
            None
        };
        c.end()?;
        Ok(Element {
            col,
            labels,
            filter,
        })
    }

    fn jt_col(&mut self, x: &mut Cursor<'_>, depth: usize) -> Result<JtCol, ReadError> {
        if depth >= MAX_NEST {
            return x.err("JsonTable columns nest too deep");
        }
        if x.eat("nested") {
            let mut g = x.group()?;
            g.expect("path")?;
            let pg = g.group()?;
            let path = self.expr_whole(pg)?;
            g.expect(" cols")?;
            let mut cg = g.group()?;
            let cols = cg.list(|y| self.jt_col(y, depth + 1))?;
            g.end()?;
            return Ok(JtCol::Nested { path, cols });
        }
        let col = self.col(x)?;
        if x.eat(" ordinality") {
            return Ok(JtCol::Ordinality(col));
        }
        let path = if x.eat(" path") {
            let g = x.group()?;
            Some(self.expr_whole(g)?)
        } else {
            None
        };
        let exists = x.eat(" exists");
        let format_json = x.eat(" format-json");
        let wrapper = if x.eat(" wrapper") {
            Some(self.word_of(x.group()?, Wrapper::from_word, "wrapper")?)
        } else {
            None
        };
        let quotes = if x.eat(" quotes") {
            Some(self.word_of(x.group()?, Quotes::from_word, "quotes behavior")?)
        } else {
            None
        };
        let on_empty = if x.eat(" on-empty") {
            Some(self.behavior(x.group()?)?)
        } else {
            None
        };
        let on_error = if x.eat(" on-error") {
            Some(self.behavior(x.group()?)?)
        } else {
            None
        };
        Ok(JtCol::Regular {
            col,
            path,
            exists,
            format_json,
            wrapper,
            quotes,
            on_empty,
            on_error,
        })
    }

    fn behavior(&mut self, mut c: Cursor<'_>) -> Result<Behavior, ReadError> {
        let at = c;
        let w = c.word()?;
        if w == "default" {
            c.expect(", ")?;
            let e = self.expr(&mut c, 0)?;
            c.end()?;
            return Ok(Behavior::Default(e));
        }
        c.end()?;
        flag_word(&at, w, Behavior::from_word, "behavior")
    }

    fn prop_map(&mut self, c: &mut Cursor<'_>) -> Result<Vec<(String, ExprId)>, ReadError> {
        c.expect("{")?;
        let inner = c.raw_until(&['}'])?;
        c.expect("}")?;
        self.named_exprs(inner)
    }

    fn insert_element(
        &mut self,
        c: &mut Cursor<'_>,
        edge: bool,
    ) -> Result<InsertElement, ReadError> {
        let (mut inner, dir) = if edge {
            let (inner, dir) = edge_parts(c)?;
            (inner, Some(dir))
        } else {
            c.expect("(")?;
            let inner = c.raw_until(&[')'])?;
            c.expect(")")?;
            (inner, None)
        };
        let col = self.col(&mut inner)?;
        let mut labels = Vec::new();
        if inner.eat(" :") {
            labels.push(inner.ident()?);
            while inner.eat("&") {
                labels.push(inner.ident()?);
            }
        }
        let props = if inner.eat(" ") {
            self.prop_map(&mut inner)?
        } else {
            Vec::new()
        };
        inner.end()?;
        Ok(InsertElement {
            col,
            dir,
            labels,
            props,
        })
    }

    fn graph_item(
        &mut self,
        x: &mut Cursor<'_>,
        action: GraphAction,
    ) -> Result<GraphItem, ReadError> {
        Ok(match action {
            GraphAction::Insert => {
                let mut es = vec![self.insert_element(x, false)?];
                while !x.at_end() {
                    es.push(self.insert_element(x, true)?);
                    es.push(self.insert_element(x, false)?);
                }
                GraphItem::InsertPath(es)
            }
            GraphAction::Delete => GraphItem::Delete(self.expr(x, 0)?),
            GraphAction::Set | GraphAction::Remove => {
                let var = self.col(x)?;
                let set = action == GraphAction::Set;
                if x.rest().starts_with(" := ") && !set {
                    return x.err("expected `.property` or ` :Label`");
                } else if x.eat(" := ") {
                    GraphItem::SetAll {
                        var,
                        props: self.prop_map(x)?,
                    }
                } else if x.eat(" :") {
                    let label = x.ident()?;
                    if set {
                        GraphItem::SetLabel { var, label }
                    } else {
                        GraphItem::RemoveLabel { var, label }
                    }
                } else if x.eat(".") {
                    let prop = x.ident()?;
                    if set {
                        x.expect(" := ")?;
                        GraphItem::SetProperty {
                            var,
                            prop,
                            value: self.expr(x, 0)?,
                        }
                    } else {
                        GraphItem::RemoveProperty { var, prop }
                    }
                } else {
                    return x.err("expected `.property`, ` :Label` or ` := {…}`");
                }
            }
        })
    }
}

/// A label expression: `|` binds loosest, then `&`, then `!`.
fn label_expr(c: &mut Cursor<'_>, depth: usize) -> Result<LabelExpr, ReadError> {
    if depth >= MAX_NEST {
        return c.err("label expressions nest too deep");
    }
    let mut items = Vec::new();
    loop {
        match label_and(c, depth)? {
            LabelExpr::Or(xs) => items.extend(xs),
            x => items.push(x),
        }
        if !c.eat("|") {
            break;
        }
    }
    Ok(if items.len() == 1 {
        items.pop().unwrap_or(LabelExpr::Wildcard)
    } else {
        LabelExpr::Or(items)
    })
}

fn label_and(c: &mut Cursor<'_>, depth: usize) -> Result<LabelExpr, ReadError> {
    let mut items = Vec::new();
    loop {
        match label_not(c, depth)? {
            LabelExpr::And(xs) => items.extend(xs),
            x => items.push(x),
        }
        if !c.eat("&") {
            break;
        }
    }
    Ok(if items.len() == 1 {
        items.pop().unwrap_or(LabelExpr::Wildcard)
    } else {
        LabelExpr::And(items)
    })
}

fn label_not(c: &mut Cursor<'_>, depth: usize) -> Result<LabelExpr, ReadError> {
    if depth >= MAX_NEST {
        return c.err("label expressions nest too deep");
    }
    if c.eat("!") {
        return Ok(LabelExpr::Not(Box::new(label_not(c, depth + 1)?)));
    }
    if c.eat("%") {
        return Ok(LabelExpr::Wildcard);
    }
    if c.eat("(") {
        let mut inner = c.raw_until(&[')'])?;
        c.expect(")")?;
        let e = label_expr(&mut inner, depth + 1)?;
        inner.end()?;
        return Ok(e);
    }
    Ok(LabelExpr::Name(c.ident()?))
}

/// An edge's delimiters, longest closing first: the cursor over its filler, and its direction.
fn edge_parts<'a>(c: &mut Cursor<'a>) -> Result<(Cursor<'a>, EdgeDir), ReadError> {
    let at = *c;
    let opening = ["<-[", "<~[", "-[", "~["];
    let Some(open) = opening.into_iter().find(|o| c.rest().starts_with(o)) else {
        return at.err("expected a node `(…)`, an edge or a parenthesized pattern");
    };
    c.at += open.len();
    let inner = c.raw_until(&[']'])?;
    let close_at = *c;
    let dir = EdgeDir::ALL
        .into_iter()
        .filter(|d| d.delims().0 == open)
        .filter(|d| c.rest().starts_with(d.delims().1))
        .max_by_key(|d| d.delims().1.len())
        .ok_or_else(|| close_at.error("expected the end of the edge, such as `]->`"))?;
    c.at += dir.delims().1.len();
    Ok((inner, dir))
}

/// A positional marker: decimal digits with no leading zero.
pub(crate) fn is_number_marker(m: &str) -> bool {
    !m.is_empty() && m.bytes().all(|b| b.is_ascii_digit()) && (m.len() == 1 || !m.starts_with('0'))
}

/// A marker after `$`: a number, a plain name, or a double-quoted name that needs the quotes.
fn read_marker(c: &mut Cursor<'_>) -> Result<String, ReadError> {
    if c.peek() == Some('"') {
        let m = c.dquoted()?;
        if is_number_marker(&m) || crate::op::is_plain_ident(&m) {
            return c.err("a parameter marker that needs no quotes is written without them");
        }
        return Ok(m);
    }
    let r = c.rest();
    let end = r
        .find(|x: char| !(x.is_ascii_lowercase() || x.is_ascii_digit() || x == '_'))
        .unwrap_or(r.len());
    let m = &r[..end];
    if !(is_number_marker(m) || crate::op::is_plain_ident(m)) {
        return c.err("expected a parameter marker: a number, a name, or a double-quoted name");
    }
    c.at += end;
    Ok(m.to_owned())
}

fn marker_text(m: &str) -> String {
    let mut s = String::new();
    super::write::write_marker(&mut s, m);
    s.split_off(1)
}

/// A version 1 frame bound, offsets as written.
enum V1Bound {
    UnboundedPreceding,
    Preceding(i64),
    CurrentRow,
    Following(i64),
    UnboundedFollowing,
}

/// CrossQL's `FrameClause` text, from a version 1 file: an offset must be an unsigned integer.
fn v1_frame(text: &str) -> Result<(FrameUnits, V1Bound, V1Bound, Option<FrameExclude>), String> {
    let words: Vec<String> = text
        .split_ascii_whitespace()
        .map(|w| w.to_ascii_uppercase())
        .collect();
    let mut i = 0;
    let bad = || format!("`{text}` is not a frame clause this reader understands");
    let units = match words.first().map(String::as_str) {
        Some("ROWS") => FrameUnits::Rows,
        Some("RANGE") => FrameUnits::Range,
        Some("GROUPS") => FrameUnits::Groups,
        _ => return Err(bad()),
    };
    i += 1;
    let bound = |i: &mut usize| -> Result<V1Bound, String> {
        let w = |k: usize| words.get(k).map(String::as_str);
        let b = match (w(*i), w(*i + 1)) {
            (Some("UNBOUNDED"), Some("PRECEDING")) => V1Bound::UnboundedPreceding,
            (Some("UNBOUNDED"), Some("FOLLOWING")) => V1Bound::UnboundedFollowing,
            (Some("CURRENT"), Some("ROW")) => V1Bound::CurrentRow,
            (Some(n), Some(d @ ("PRECEDING" | "FOLLOWING")))
                if !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) =>
            {
                let n: i64 = n.parse().map_err(|_| bad())?;
                if d == "PRECEDING" {
                    V1Bound::Preceding(n)
                } else {
                    V1Bound::Following(n)
                }
            }
            _ => return Err(bad()),
        };
        *i += 2;
        Ok(b)
    };
    let (start, end) = if words.get(i).map(String::as_str) == Some("BETWEEN") {
        i += 1;
        let s = bound(&mut i)?;
        if words.get(i).map(String::as_str) != Some("AND") {
            return Err(bad());
        }
        i += 1;
        (s, bound(&mut i)?)
    } else {
        (bound(&mut i)?, V1Bound::CurrentRow)
    };
    let rest: Vec<&str> = words[i..].iter().map(String::as_str).collect();
    let exclude = match rest.as_slice() {
        [] | ["EXCLUDE", "NO", "OTHERS"] => None,
        ["EXCLUDE", "CURRENT", "ROW"] => Some(FrameExclude::CurrentRow),
        ["EXCLUDE", "GROUP"] => Some(FrameExclude::Group),
        ["EXCLUDE", "TIES"] => Some(FrameExclude::Ties),
        _ => return Err(bad()),
    };
    Ok((units, start, end, exclude))
}
