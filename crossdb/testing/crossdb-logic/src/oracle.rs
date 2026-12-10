//! The logic oracles: the SQLancer methods, reimplemented, and the differential check.
//!
//! - **TLP** (ternary logic partitioning; Rigger and Su, OOPSLA 2020): a predicate `p` is true, false or unknown for
//!   every row, so `Q WHERE p`, `Q WHERE NOT p` and `Q WHERE p IS NULL` together return exactly the rows of `Q`. The
//!   same holds for `DISTINCT` (after removing duplicates from the union), for aggregates (combining the three
//!   partial aggregates) and for `HAVING`.
//! - **NoREC** (non-optimizing reference engine construction; Rigger and Su, ESEC/FSE 2020): `SELECT COUNT(*) FROM f
//!   WHERE p` may be optimized; `SELECT SUM(CASE WHEN p THEN 1 ELSE 0 END) FROM f` evaluates `p` on every row and
//!   cannot be. They must agree.
//! - **PQS** (pivoted query synthesis; Rigger and Su, OSDI 2020): pick one row per table (the pivot), draw a
//!   predicate, work out with our own evaluator whether it is true, false or unknown for the pivot, and turn it into
//!   one that is true (`p`, `NOT p` or `p IS NULL`). A query with that predicate must return the pivot.
//! - **Differential**: the same statements on two engines return the same rows (and the same order where `ORDER BY`
//!   decides it).
//!
//! Each oracle draws one test case from the choice stream and returns `Err` with the statements that show the
//! mismatch; [`check`] runs it as a property (so the case shrinks) and emits one `logic.mismatch` event (rule 8).

use std::cell::RefCell;
use std::fmt;

use crossdb_fuzz::Choices;
use crossdb_fuzz::prop::{self, Config};
use crossdb_prims::xxhash::xxh3_64;
use crossdb_sys::events::{Event, EventSink};

use crate::ast::{
    AggFn, Dialect, Expr, FromClause, Join, JoinKind, Printer, Select, Statement, TableRef,
};
use crate::engine::{Engine, EngineError};
use crate::generate::{self, Db, Gen};
use crate::tiny::{self, Bugs, Tiny, Truth};
use crate::value::{Row, Value, bag, same_bag, show};

/// Which oracle found a mismatch; the names are the `oracle` field of `logic.mismatch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Oracle {
    Tlp,
    Norec,
    Pqs,
    Diff,
}

impl Oracle {
    pub fn name(self) -> &'static str {
        match self {
            Oracle::Tlp => "tlp",
            Oracle::Norec => "norec",
            Oracle::Pqs => "pqs",
            Oracle::Diff => "diff",
        }
    }
}

/// A wrong result, with the statements that show it.
#[derive(Debug, Clone, PartialEq)]
pub struct Mismatch {
    pub oracle: Oracle,
    pub engine: String,
    /// The setup and the queries, in the engine's dialect.
    pub statements: Vec<String>,
    pub detail: String,
}

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "{} mismatch on {}: {}",
            self.oracle.name(),
            self.engine,
            self.detail.replace('\n', "\n    ")
        )?;
        for s in &self.statements {
            writeln!(f, "  {s};")?;
        }
        Ok(())
    }
}

/// An oracle's outcome for one case: a mismatch, or an engine error (which also fails the case).
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    Mismatch(Mismatch),
    Error {
        engine: String,
        statement: String,
        error: EngineError,
    },
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Mismatch(m) => m.fmt(f),
            Failure::Error {
                engine,
                statement,
                error,
            } => write!(f, "{engine} refused `{statement}`: {error}"),
        }
    }
}

/// Runs statements on an engine, keeping their text for reports.
struct Session<'e> {
    engine: &'e mut dyn Engine,
    log: Vec<String>,
}

impl<'e> Session<'e> {
    fn new(engine: &'e mut dyn Engine) -> Session<'e> {
        Session {
            engine,
            log: Vec::new(),
        }
    }

    fn run(&mut self, s: &Statement) -> Result<Vec<Row>, Failure> {
        let text = self.engine.text(s);
        self.log.push(text.clone());
        self.engine.execute(s).map_err(|error| Failure::Error {
            engine: self.engine.name().to_string(),
            statement: text,
            error,
        })
    }

    fn query(&mut self, q: &Select) -> Result<Vec<Row>, Failure> {
        self.run(&Statement::Query(Box::new(q.clone())))
    }

    fn setup(&mut self, db: &Db) -> Result<(), Failure> {
        self.engine.reset().map_err(|error| Failure::Error {
            engine: self.engine.name().to_string(),
            statement: "(reset)".into(),
            error,
        })?;
        for s in db.statements() {
            self.run(&s)?;
        }
        Ok(())
    }

    fn mismatch(&self, oracle: Oracle, detail: String) -> Failure {
        Failure::Mismatch(Mismatch {
            oracle,
            engine: self.engine.name().to_string(),
            statements: self.log.clone(),
            detail,
        })
    }
}

fn with_filter(q: &Select, p: Expr) -> Select {
    let mut q = q.clone();
    q.filter = Some(p);
    q
}

fn with_having(q: &Select, p: Expr) -> Select {
    let mut q = q.clone();
    q.having = Some(p);
    q
}

/// The three TLP partitions of a predicate.
fn partitions(p: &Expr) -> [Expr; 3] {
    [p.clone(), p.clone().negated(), p.clone().is_null()]
}

/// TLP on `WHERE`, `DISTINCT`, an aggregate or `HAVING`, chosen by the stream.
pub fn tlp(engine: &mut dyn Engine, c: &mut Choices) -> Result<(), Failure> {
    let db = generate::db(c);
    let mut s = Session::new(engine);
    s.setup(&db)?;
    let (from, scope) = generate::from(c, &db);
    let g = Gen {
        scope: scope.clone(),
        db: Some(&db),
    };
    match c.int_in(0, 3) {
        // DISTINCT: the union of the partitions, without duplicates, is the distinct result.
        1 => {
            let items = (0..c.int_in(1, 2)).map(|_| g.item(c, 1)).collect();
            let mut q = Select::new(items, from);
            q.distinct = true;
            let p = g.cond(c, 2);
            let all = s.query(&q)?;
            let mut union = Vec::new();
            for part in partitions(&p) {
                union.extend(s.query(&with_filter(&q, part))?);
            }
            let mut seen = std::collections::BTreeSet::new();
            union.retain(|r| seen.insert(r.iter().map(Value::canonical).collect::<Vec<_>>()));
            if !same_bag(&all, &union) {
                return Err(s.mismatch(
                    Oracle::Tlp,
                    format!(
                        "DISTINCT: the query returned\n{}\nbut its partitions together returned\n{}",
                        show(&all),
                        show(&union)
                    ),
                ));
            }
        }
        // An aggregate: combining the partial aggregates gives the whole one.
        2 => {
            let agg = g.aggregate(c);
            let Expr::Agg(f, _) = &agg else {
                unreachable!("aggregate() returns an aggregate")
            };
            let f = *f;
            let q = Select::new(vec![agg], from);
            let p = g.cond(c, 2);
            let whole = s.query(&q)?;
            let mut parts = Vec::new();
            for part in partitions(&p) {
                let r = s.query(&with_filter(&q, part))?;
                parts.push(
                    r.first()
                        .and_then(|r| r.first())
                        .cloned()
                        .unwrap_or(Value::Null),
                );
            }
            let combined = combine(f, &parts);
            let whole = whole
                .first()
                .and_then(|r| r.first())
                .cloned()
                .unwrap_or(Value::Null);
            if whole.canonical() != combined.canonical() {
                return Err(s.mismatch(
                    Oracle::Tlp,
                    format!(
                        "aggregate: the query returned {whole}, but its partitions {} combine to {combined}",
                        parts.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(", ")
                    ),
                ));
            }
        }
        // HAVING: the partitions of a HAVING predicate together return every group.
        3 => {
            let by = vec![c.pick(&scope).expr()];
            let mut items = by.clone();
            items.push(g.aggregate(c));
            let mut q = Select::new(items, from);
            q.group_by = by;
            let p = generate::having(c, &g, &q.group_by);
            let all = s.query(&q)?;
            let mut union = Vec::new();
            for part in partitions(&p) {
                union.extend(s.query(&with_having(&q, part))?);
            }
            if !same_bag(&all, &union) {
                return Err(s.mismatch(
                    Oracle::Tlp,
                    format!(
                        "HAVING: the query returned\n{}\nbut its partitions together returned\n{}",
                        show(&all),
                        show(&union)
                    ),
                ));
            }
        }
        // WHERE.
        _ => {
            let items = (0..c.int_in(1, 2)).map(|_| g.item(c, 1)).collect();
            let q = Select::new(items, from);
            let p = g.cond(c, 2);
            let all = s.query(&q)?;
            let mut union = Vec::new();
            for part in partitions(&p) {
                union.extend(s.query(&with_filter(&q, part))?);
            }
            if !same_bag(&all, &union) {
                return Err(s.mismatch(
                    Oracle::Tlp,
                    format!(
                        "WHERE: the query returned {} rows\n{}\nbut its partitions together returned {}\n{}",
                        all.len(),
                        show(&all),
                        union.len(),
                        show(&union)
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Combines the aggregates of the three partitions.
fn combine(f: AggFn, parts: &[Value]) -> Value {
    let present: Vec<&Value> = parts.iter().filter(|v| !v.is_null()).collect();
    match f {
        AggFn::CountStar | AggFn::Count | AggFn::Sum => {
            if present.is_empty() {
                return if f == AggFn::Sum {
                    Value::Null
                } else {
                    Value::Int(0)
                };
            }
            let mut sum = 0f64;
            let mut int = true;
            for v in &present {
                match v {
                    Value::Int(i) => sum += *i as f64,
                    other => {
                        int = false;
                        sum += other.as_f64().unwrap_or(0.0)
                    }
                }
            }
            if int {
                Value::Int(sum as i64)
            } else {
                Value::Real(sum)
            }
        }
        AggFn::Min | AggFn::Max => {
            let mut best: Option<&Value> = None;
            for v in present {
                let better = match best {
                    None => true,
                    Some(b) => match v.sql_cmp(b) {
                        Some(std::cmp::Ordering::Less) => f == AggFn::Min,
                        Some(std::cmp::Ordering::Greater) => f == AggFn::Max,
                        _ => false,
                    },
                };
                if better {
                    best = Some(v);
                }
            }
            best.cloned().unwrap_or(Value::Null)
        }
    }
}

/// NoREC: the count of rows `WHERE p` keeps equals the count of rows for which `p` is true.
pub fn norec(engine: &mut dyn Engine, c: &mut Choices) -> Result<(), Failure> {
    let db = generate::db(c);
    let mut s = Session::new(engine);
    s.setup(&db)?;
    let (from, scope) = generate::from(c, &db);
    let g = Gen {
        scope,
        db: Some(&db),
    };
    let p = g.cond(c, 2);
    let mut optimized = Select::new(vec![Expr::Agg(AggFn::CountStar, None)], from.clone());
    optimized.filter = Some(p.clone());
    let flag = Expr::Case {
        when: Box::new(p),
        then: Box::new(Expr::Lit(Value::Int(1), crate::value::Ty::Int)),
        otherwise: Box::new(Expr::Lit(Value::Int(0), crate::value::Ty::Int)),
        ty: crate::value::Ty::Int,
    };
    let reference = Select::new(vec![Expr::Agg(AggFn::Sum, Some(Box::new(flag)))], from);
    let count = |rows: Vec<Row>| -> i64 {
        match rows.first().and_then(|r| r.first()) {
            Some(Value::Int(i)) => *i,
            Some(Value::Real(r)) => *r as i64,
            _ => 0,
        }
    };
    let a = count(s.query(&optimized)?);
    let b = count(s.query(&reference)?);
    if a != b {
        return Err(s.mismatch(
            Oracle::Norec,
            format!("WHERE kept {a} rows, but the predicate is true for {b}"),
        ));
    }
    Ok(())
}

/// PQS: a query whose predicate is true for the pivot rows returns them.
pub fn pqs(engine: &mut dyn Engine, c: &mut Choices) -> Result<(), Failure> {
    let db = generate::db(c);
    let mut reference = Tiny::new(Bugs::NONE);
    for st in db.statements() {
        reference.execute(&st).map_err(|error| Failure::Error {
            engine: "tiny (reference)".into(),
            statement: Printer::new(Dialect::Sqlite).statement(&st),
            error,
        })?;
    }
    let mut s = Session::new(engine);
    s.setup(&db)?;

    // One or two tables, inner joined; each must have a row to pivot on.
    let n = c.int_in(1, 2) as usize;
    let mut refs = Vec::new();
    let mut aliases = Vec::new();
    let mut pivot: Vec<Option<Row>> = Vec::new();
    for i in 0..n {
        let ti = c.index(db.tables.len());
        let t = &db.tables[ti];
        let rows = &db.rows[ti];
        if rows.is_empty() {
            return Ok(());
        }
        // The reference engine's copy, after column affinity (an integer in a REAL column is a real).
        let stored = reference.rows(&t.name).expect("created above");
        let r = stored[c.index(stored.len())].clone();
        let alias = format!("a{i}");
        refs.push(TableRef {
            table: t.name.clone(),
            alias: alias.clone(),
        });
        aliases.push((alias, t.clone()));
        pivot.push(Some(r));
    }

    // A predicate true for the pivot, over the first `k` table references.
    let rectify = |c: &mut Choices, k: usize| -> Result<Expr, Failure> {
        let scope = aliases[..k]
            .iter()
            .flat_map(|(a, t)| generate::scope_of(t, a))
            .collect();
        let g = Gen {
            scope,
            db: Some(&db),
        };
        let p = g.cond(c, 2);
        let truth = Tiny::truth_of(Bugs::NONE, &reference, &aliases[..k], &pivot[..k], &p)
            .map_err(|error| Failure::Error {
                engine: "tiny (reference)".into(),
                statement: Printer::new(Dialect::Sqlite).expr(&p),
                error,
            })?;
        Ok(match truth {
            Truth::True => p,
            Truth::False => p.negated(),
            Truth::Unknown => p.is_null(),
        })
    };

    let mut joins = Vec::new();
    for (k, r) in refs.iter().enumerate().skip(1) {
        joins.push(Join {
            kind: JoinKind::Inner,
            table: r.clone(),
            on: rectify(c, k + 1)?,
        });
    }
    let items: Vec<Expr> = aliases
        .iter()
        .flat_map(|(a, t)| generate::scope_of(t, a))
        .map(|sc| sc.expr())
        .collect();
    let mut q = Select::new(
        items,
        FromClause {
            base: refs[0].clone(),
            joins,
        },
    );
    q.filter = Some(rectify(c, n)?);
    let expected: Row = pivot.iter().flatten().flatten().cloned().collect();
    let rows = s.query(&q)?;
    let want = bag(std::slice::from_ref(&expected));
    if !bag(&rows).contains(&want[0]) {
        return Err(s.mismatch(
            Oracle::Pqs,
            format!(
                "the pivot row ({}) is missing; the query returned\n{}",
                expected
                    .iter()
                    .map(|v| v.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                show(&rows)
            ),
        ));
    }
    Ok(())
}

/// Differential: the same database and query on two engines give the same rows, in the same order where the
/// query's `ORDER BY` decides it.
pub fn differential(
    a: &mut dyn Engine,
    b: &mut dyn Engine,
    c: &mut Choices,
) -> Result<(), Failure> {
    let db = generate::db(c);
    let q = generate::query(c, &db);
    let mut sa = Session::new(a);
    sa.setup(&db)?;
    let ra = sa.query(&q)?;
    let mut sb = Session::new(b);
    sb.setup(&db)?;
    let rb = sb.query(&q)?;
    let keys = |rows: &[Row]| -> Vec<Vec<crate::value::Canon>> {
        rows.iter()
            .map(|r| q.order_by.iter().map(|&i| r[i].canonical()).collect())
            .collect()
    };
    if !same_bag(&ra, &rb) || keys(&ra) != keys(&rb) {
        let mut m = sb.mismatch(
            Oracle::Diff,
            format!(
                "{} returned\n{}\nbut {} returned\n{}",
                sa.engine.name(),
                show(&ra),
                sb.engine.name(),
                show(&rb)
            ),
        );
        if let Failure::Mismatch(m) = &mut m {
            m.statements = sb.log.clone();
            m.statements.push(format!(
                "-- {}: {}",
                sa.engine.name(),
                sa.log.last().cloned().unwrap_or_default()
            ));
        }
        return Err(m);
    }
    // Rows must come out in ORDER BY order (ties in any order).
    for (name, rows) in [
        (sa.engine.name().to_string(), &ra),
        (sb.engine.name().to_string(), &rb),
    ] {
        let sorted = rows.windows(2).all(|w| {
            for &i in &q.order_by {
                match tiny::order_key(&w[0][i], &w[1][i]) {
                    std::cmp::Ordering::Less => return true,
                    std::cmp::Ordering::Greater => return false,
                    std::cmp::Ordering::Equal => {}
                }
            }
            true
        });
        if !sorted {
            return Err(sb.mismatch(
                Oracle::Diff,
                format!("{name} did not follow ORDER BY:\n{}", show(rows)),
            ));
        }
    }
    Ok(())
}

/// The query text of a failure, for the `logic.mismatch` event's hash: the last statement run.
fn query_of(f: &Failure) -> String {
    match f {
        Failure::Mismatch(m) => m.statements.last().cloned().unwrap_or_default(),
        Failure::Error { statement, .. } => statement.clone(),
    }
}

/// Runs an oracle as a property over `config.cases` cases. On a mismatch the case is shrunk, one `logic.mismatch`
/// event (for the shrunk case) and one `prop.failed` event go to `sink`, and the report is returned as `Err`.
pub fn check<F>(name: &str, config: Config, sink: &dyn EventSink, oracle: F) -> Result<(), String>
where
    F: Fn(&mut Choices) -> Result<(), Failure>,
{
    let last: RefCell<Option<Failure>> = RefCell::new(None);
    let property = |c: &mut Choices| -> Result<(), String> {
        match oracle(c) {
            Ok(()) => Ok(()),
            Err(f) => {
                let text = f.to_string();
                c.note(|| text.clone());
                *last.borrow_mut() = Some(f);
                Err("mismatch".into())
            }
        }
    };
    let result = prop::find_failure(name, config, sink, &property);
    if result.is_err()
        && let Some(f) = last.borrow().as_ref()
    {
        let (oracle, engine) = match f {
            Failure::Mismatch(m) => (m.oracle.name(), m.engine.clone()),
            Failure::Error { engine, .. } => ("error", engine.clone()),
        };
        sink.emit(&Event::LogicMismatch {
            oracle,
            engine,
            query_hash: xxh3_64(query_of(f).as_bytes(), 0),
        });
    }
    result
}
