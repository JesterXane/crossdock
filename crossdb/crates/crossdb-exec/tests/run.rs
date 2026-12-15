//! CrossQL queries end to end: each binds a statement, lowers it to DB 37's IR, plans it with DB 46's planner and
//! runs it on in-memory tables, on several workers. The spill tests run with a small memory limit, so the hash
//! join, the hash aggregation and the sort spill, and compare with the same query run in memory.
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::script::bind_script;
use crossdb_catalog::{Catalog, MemoryCatalog};
use crossdb_exec::cancel::CancelToken;
use crossdb_exec::eval::expr::Env;
use crossdb_exec::exec::{Options, execute};
use crossdb_exec::grant::QueryMemory;
use crossdb_exec::metrics::{ExecMetrics, execute_observed};
use crossdb_exec::progress::{Progress, QueryStats};
use crossdb_exec::sched::{ThreadWorkers, Workers, block_on};
use crossdb_exec::source::{IndexRead, MemTable, MemTables, RowId, TableSource, Tables};
use crossdb_exec::spill::SpillDir;
use crossdb_exec::{Batch, ExecError};
use crossdb_ir::op::QName;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

type Row = Vec<Option<Value>>;

const SCHEMA: &str = "CREATE TABLE parts (id INT32 PRIMARY KEY, name TEXT, kind TEXT);
CREATE TABLE orders (id INT32 PRIMARY KEY, part INT32, qty INT32, note TEXT);
CREATE INDEX orders_part ON orders (part);
CREATE TABLE big (id INT32 PRIMARY KEY, grp INT32, val INT64, tag TEXT);
CREATE TABLE other (id INT32 PRIMARY KEY, grp INT32, w INT64);
CREATE TABLE empty (id INT32 PRIMARY KEY, v INT32)";

fn i(v: i32) -> Option<Value> {
    Some(Value::Int32(v))
}

fn l(v: i64) -> Option<Value> {
    Some(Value::Int64(v))
}

fn t(s: &str) -> Option<Value> {
    Some(Value::Text(s.into()))
}

struct Db {
    cat: MemoryCatalog,
    tables: Arc<MemTables>,
}

impl Db {
    fn new() -> Db {
        let mut cat = MemoryCatalog::new();
        let mut session = Session::default();
        bind_script(SCHEMA, &mut cat, &mut session, &[], &AllowAll).unwrap();
        let tables = Arc::new(MemTables::new());
        for tb in cat.tables() {
            let idx: Vec<crossdb_catalog::Index> = cat
                .indexes_on(&tb.name)
                .iter()
                .map(|x| (**x).clone())
                .collect();
            let m = MemTable::for_table(tb, &idx).unwrap();
            let q = QName(tb.name.parts.iter().map(|p| p.text.clone()).collect());
            tables.insert(q, Arc::new(m));
        }
        let db = Db { cat, tables };
        db.insert(
            "parts",
            vec![
                vec![i(1), t("bolt"), t("metal")],
                vec![i(2), t("nut"), t("metal")],
                vec![i(3), t("gear"), t("plastic")],
                vec![i(4), t("unused"), None],
            ],
        );
        db.insert(
            "orders",
            vec![
                vec![i(10), i(1), i(5), t("a")],
                vec![i(11), i(1), i(3), None],
                vec![i(12), i(2), i(7), t("b")],
                vec![i(13), i(3), i(1), t("c")],
                vec![i(14), None, i(2), t("d")],
                vec![i(15), i(9), i(4), t("e")],
            ],
        );
        let big: Vec<Row> = (0..60_000)
            .map(|k| {
                vec![
                    i(k),
                    i(k % 997),
                    l(i64::from(k) * 3),
                    t(&format!("label-{:05}", (k * 7919) % 60_000)),
                ]
            })
            .collect();
        db.insert("big", big);
        let other: Vec<Row> = (0..20_000)
            .map(|k| vec![i(k), i(k % 1500), l(i64::from(k))])
            .collect();
        db.insert("other", other);
        db
    }

    fn insert(&self, table: &str, rows: Vec<Row>) {
        self.tables
            .get(&QName(vec![table.into()]))
            .unwrap()
            .insert(rows)
            .unwrap();
    }

    fn run_with(
        &self,
        sql: &str,
        workers: &dyn Workers,
        opts: Options,
    ) -> Result<(Vec<Row>, Vec<String>), ExecError> {
        self.run_on(sql, workers, opts, self.tables.as_ref())
    }

    fn run_on(
        &self,
        sql: &str,
        workers: &dyn Workers,
        opts: Options,
        tables: &dyn Tables,
    ) -> Result<(Vec<Row>, Vec<String>), ExecError> {
        self.run_metered(sql, workers, opts, tables, None)
    }

    fn run_metered(
        &self,
        sql: &str,
        workers: &dyn Workers,
        opts: Options,
        tables: &dyn Tables,
        metrics: Option<&ExecMetrics>,
    ) -> Result<(Vec<Row>, Vec<String>), ExecError> {
        let mut cat = self.cat.clone();
        let mut session = Session::default();
        let st = bind_script(sql, &mut cat, &mut session, &[], &AllowAll)
            .map_err(|e| ExecError::internal(format!("{e:?}")))?
            .pop()
            .unwrap();
        let ir = crossdb_lower::lower(&st).map_err(|e| ExecError::internal(e.to_string()))?;
        let plan = crossdb_opt::plan(&ir, &cat).map_err(|e| ExecError::internal(e.to_string()))?;
        let mut res = match metrics {
            None => block_on(execute(&ir, &plan, tables, Env::default(), workers, opts))?,
            Some(m) => block_on(execute_observed(
                &ir,
                &plan,
                tables,
                Env::default(),
                workers,
                opts,
                m,
                0,
            ))?,
        };
        let r = res.pop().unwrap();
        let names = r.columns.iter().map(|c| c.name.clone()).collect();
        Ok((r.rows.values()?, names))
    }
}

/// Options with `memory` bytes and a fresh spill directory.
fn opts(memory: u64) -> (Options, SpillDir, Arc<QueryMemory>, Arc<QueryStats>) {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "crossdb-exec-run-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let spill = SpillDir::new(dir, 1);
    let memory = QueryMemory::fixed(memory);
    let stats = QueryStats::new();
    let o = Options {
        memory: Arc::clone(&memory),
        spill: spill.clone(),
        cancel: CancelToken::default(),
        progress: Progress::new(),
        stats: Arc::clone(&stats),
        forbid_scans: false,
        analyze: None,
    };
    (o, spill, memory, stats)
}

const PLENTY: u64 = 1 << 30;

/// Runs `sql` on 4 workers with plenty of memory, on a thread with room for the parser and evaluator.
fn q(db: &Arc<Db>, sql: &str) -> Vec<Row> {
    try_q(db, sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn try_q(db: &Arc<Db>, sql: &str) -> Result<Vec<Row>, ExecError> {
    let db = Arc::clone(db);
    let sql = sql.to_owned();
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            let (o, _, _, _) = opts(PLENTY);
            db.run_with(&sql, &ThreadWorkers(4), o).map(|r| r.0)
        })
        .unwrap()
        .join()
        .unwrap()
}

fn sorted(mut rows: Vec<Row>) -> Vec<Row> {
    rows.sort_by(|a, b| format!("{a:?}").cmp(&format!("{b:?}")));
    rows
}

fn db() -> Arc<Db> {
    Arc::new(Db::new())
}

#[test]
fn scan_filter_project_limit_and_order() {
    let db = db();
    assert_eq!(
        sorted(q(&db, "FROM orders |> WHERE qty > 3 |> SELECT id, qty * 2")),
        vec![vec![i(10), i(10)], vec![i(12), i(14)], vec![i(15), i(8)]]
    );
    assert_eq!(
        q(&db, "FROM orders |> ORDER BY qty DESC |> SELECT id"),
        vec![
            vec![i(12)],
            vec![i(10)],
            vec![i(15)],
            vec![i(11)],
            vec![i(14)],
            vec![i(13)]
        ]
    );
    assert_eq!(
        q(
            &db,
            "FROM orders |> ORDER BY qty |> LIMIT 2 OFFSET 1 |> SELECT id"
        ),
        vec![vec![i(14)], vec![i(11)]]
    );
    assert_eq!(q(&db, "FROM orders |> LIMIT 4 |> SELECT id").len(), 4);
    assert_eq!(
        q(&db, "FROM orders |> LIMIT 2 OFFSET 5 |> SELECT id").len(),
        1
    );
    assert_eq!(
        q(
            &db,
            "FROM orders |> ORDER BY note NULLS FIRST |> LIMIT 2 |> SELECT note"
        ),
        vec![vec![None], vec![t("a")]]
    );
    // Top-N over the big table, and a full sort of it.
    let top = q(
        &db,
        "FROM big |> ORDER BY tag DESC, id |> LIMIT 3 |> SELECT id",
    );
    assert_eq!(top.len(), 3);
    let all = q(&db, "FROM big |> ORDER BY tag DESC, id |> SELECT id, tag");
    assert_eq!(all.len(), 60_000);
    assert_eq!(
        top,
        all[..3]
            .iter()
            .map(|r| vec![r[0].clone()])
            .collect::<Vec<_>>()
    );
    assert!(all.windows(2).all(|w| w[0][1].as_ref().map(|v| v.to_text()) >= w[1][1].as_ref().map(|v| v.to_text())));
    assert_eq!(q(&db, "VALUES (1 + 2)"), vec![vec![i(3)]]);
    assert_eq!(
        sorted(q(
            &db,
            "VALUES (1 AS a, 'x' AS b), (2 AS a, 'y' AS b) |> WHERE a > 1"
        )),
        vec![vec![i(2), t("y")]]
    );
}

#[test]
fn hash_joins_of_every_kind() {
    let db = db();
    assert_eq!(
        sorted(q(
            &db,
            "FROM orders o |> JOIN parts p ON p.id = o.part AND o.qty > 2 |> SELECT o.id, p.name"
        )),
        vec![
            vec![i(10), t("bolt")],
            vec![i(11), t("bolt")],
            vec![i(12), t("nut")]
        ]
    );
    assert_eq!(
        sorted(q(
            &db,
            "FROM orders o |> LEFT JOIN parts p ON p.id = o.part |> SELECT o.id, p.name"
        ))
        .len(),
        6
    );
    let right = sorted(q(
        &db,
        "FROM orders o |> RIGHT JOIN parts p ON p.id = o.part |> SELECT o.id, p.id",
    ));
    assert!(right.contains(&vec![None, i(4)]));
    assert_eq!(right.len(), 5);
    let full = sorted(q(
        &db,
        "FROM orders o |> FULL JOIN parts p ON p.id = o.part |> SELECT o.id, p.id",
    ));
    assert_eq!(full.len(), 7);
    assert!(full.contains(&vec![i(14), None]) && full.contains(&vec![None, i(4)]));
    assert_eq!(
        sorted(q(
            &db,
            "FROM parts p |> WHERE EXISTS (FROM orders o |> WHERE o.part = p.id AND o.qty > 4 |> SELECT 1) |> SELECT p.id"
        )),
        vec![vec![i(1)], vec![i(2)]]
    );
    assert_eq!(
        sorted(q(
            &db,
            "FROM parts p |> WHERE NOT EXISTS (FROM orders o |> WHERE o.part = p.id |> SELECT 1) |> SELECT p.id"
        )),
        vec![vec![i(4)]]
    );
    assert_eq!(
        q(&db, "FROM parts |> CROSS JOIN orders |> AGGREGATE COUNT(*)"),
        vec![vec![l(24)]]
    );
    // A join of two large inputs.
    let n = q(
        &db,
        "FROM big b |> JOIN other o ON o.grp = b.grp |> AGGREGATE COUNT(*), SUM(b.val)",
    );
    let expect: i64 = (0..60_000i64)
        .map(|k| {
            let g = k % 997;
            (0..20_000i64).filter(|x| x % 1500 == g).count() as i64
        })
        .sum();
    assert_eq!(n[0][0], l(expect));
}

#[test]
fn aggregates_distinct_and_set_operations() {
    let db = db();
    assert_eq!(
        sorted(q(
            &db,
            "FROM orders |> AGGREGATE COUNT(*), SUM(qty), MIN(note) GROUP BY part"
        )),
        sorted(vec![
            vec![i(1), l(2), Some(Value::Int128(8)), t("a")],
            vec![i(2), l(1), Some(Value::Int128(7)), t("b")],
            vec![i(3), l(1), Some(Value::Int128(1)), t("c")],
            vec![None, l(1), Some(Value::Int128(2)), t("d")],
            vec![i(9), l(1), Some(Value::Int128(4)), t("e")],
        ])
    );
    // ORDER BY an aggregate's alias or position reads the aggregate's output.
    let by_units = vec![
        vec![i(1), Some(Value::Int128(8))],
        vec![i(2), Some(Value::Int128(7))],
        vec![i(9), Some(Value::Int128(4))],
        vec![None, Some(Value::Int128(2))],
        vec![i(3), Some(Value::Int128(1))],
    ];
    assert_eq!(
        q(
            &db,
            "FROM orders |> AGGREGATE SUM(qty) AS units GROUP BY part |> ORDER BY units DESC"
        ),
        by_units
    );
    assert_eq!(
        q(
            &db,
            "FROM orders |> AGGREGATE SUM(qty) AS units GROUP BY part |> ORDER BY units DESC"
        ),
        by_units
    );
    assert_eq!(
        q(
            &db,
            "FROM orders |> AGGREGATE COUNT(*) AS n GROUP BY part |> ORDER BY n DESC, part |> LIMIT 1"
        ),
        vec![vec![i(1), l(2)]]
    );
    assert_eq!(
        q(&db, "FROM empty |> AGGREGATE COUNT(*), SUM(v)"),
        vec![vec![l(0), None]]
    );
    assert_eq!(
        q(
            &db,
            "FROM orders |> AGGREGATE STRING_AGG(note, ',' ORDER BY qty DESC) FILTER (WHERE qty > 2)"
        ),
        vec![vec![t("b,a,e")]]
    );
    assert_eq!(
        q(
            &db,
            "FROM orders |> AGGREGATE PERCENTILE_DISC(0.5) WITHIN GROUP (ORDER BY qty)"
        ),
        vec![vec![i(3)]]
    );
    assert_eq!(
        sorted(q(&db, "FROM parts |> SELECT DISTINCT kind")),
        vec![vec![None], vec![t("metal")], vec![t("plastic")]]
    );
    assert_eq!(
        sorted(q(
            &db,
            "FROM orders |> SELECT part |> UNION (FROM parts |> SELECT id)"
        )),
        sorted(vec![
            vec![None],
            vec![i(1)],
            vec![i(2)],
            vec![i(3)],
            vec![i(4)],
            vec![i(9)]
        ])
    );
    assert_eq!(
        q(
            &db,
            "FROM (FROM orders |> SELECT part |> UNION ALL (FROM parts |> SELECT id)) AS u |> AGGREGATE COUNT(*)"
        ),
        vec![vec![l(10)]]
    );
    assert_eq!(
        sorted(q(
            &db,
            "FROM orders |> SELECT part |> INTERSECT (FROM parts |> SELECT id)"
        )),
        vec![vec![i(1)], vec![i(2)], vec![i(3)]]
    );
    assert_eq!(
        sorted(q(
            &db,
            "FROM orders |> SELECT part |> INTERSECT ALL (FROM orders |> WHERE qty > 2 |> SELECT part)"
        )),
        sorted(vec![vec![i(1)], vec![i(1)], vec![i(2)], vec![i(9)]])
    );
    assert_eq!(
        sorted(q(
            &db,
            "FROM parts |> SELECT id |> EXCEPT (FROM orders |> SELECT part)"
        )),
        vec![vec![i(4)]]
    );
    assert_eq!(
        sorted(q(
            &db,
            "FROM orders |> SELECT part |> EXCEPT ALL (FROM parts |> SELECT id)"
        )),
        sorted(vec![vec![None], vec![i(1)], vec![i(9)]])
    );
    let groups = q(&db, "FROM big |> AGGREGATE COUNT(*), SUM(val) GROUP BY grp");
    assert_eq!(groups.len(), 997);
    let total: i64 = groups
        .iter()
        .map(|r| match &r[1] {
            Some(Value::Int64(x)) => *x,
            _ => 0,
        })
        .sum();
    assert_eq!(total, 60_000);
}

#[test]
fn index_seeks_ranges_and_nested_loop_joins() {
    let db = db();
    assert_eq!(
        q(&db, "FROM orders |> WHERE id = 12 |> SELECT qty"),
        vec![vec![i(7)]]
    );
    assert_eq!(
        sorted(q(
            &db,
            "FROM orders |> WHERE id > 12 AND id <= 14 |> SELECT id"
        )),
        vec![vec![i(13)], vec![i(14)]]
    );
    assert_eq!(
        sorted(q(
            &db,
            "FROM big |> WHERE id BETWEEN 100 AND 103 |> SELECT id"
        )),
        vec![vec![i(100)], vec![i(101)], vec![i(102)], vec![i(103)]]
    );
    assert_eq!(
        q(&db, "FROM orders |> WHERE id = NULL |> SELECT id"),
        Vec::<Row>::new()
    );
    assert_eq!(
        sorted(q(&db, "FROM orders |> WHERE part = 1 |> SELECT id")),
        vec![vec![i(10)], vec![i(11)]]
    );
    // An index nested-loop join: the parts side is read by its primary key for each order.
    assert_eq!(
        sorted(q(
            &db,
            "FROM orders o |> JOIN parts p ON p.id = o.part |> WHERE o.id < 13 |> SELECT o.id, p.name"
        )),
        vec![
            vec![i(10), t("bolt")],
            vec![i(11), t("bolt")],
            vec![i(12), t("nut")]
        ]
    );
    assert_eq!(
        sorted(q(
            &db,
            "FROM orders o |> LEFT JOIN parts p ON p.id = o.part |> WHERE o.id >= 14 |> SELECT o.id, p.name"
        )),
        vec![vec![i(14), None], vec![i(15), None]]
    );
}

#[test]
fn subqueries_through_apply() {
    let db = db();
    assert_eq!(
        sorted(q(
            &db,
            "FROM orders |> WHERE part IN (FROM parts |> WHERE kind = 'metal' |> SELECT id) |> SELECT id"
        )),
        vec![vec![i(10)], vec![i(11)], vec![i(12)]]
    );
    assert_eq!(
        sorted(q(
            &db,
            "FROM orders o |> WHERE id < 13 |> SELECT id, (FROM orders o2 |> WHERE o2.part = o.part |> AGGREGATE MAX(qty))"
        )),
        vec![vec![i(10), i(5)], vec![i(11), i(5)], vec![i(12), i(7)]]
    );
    let e = try_q(&db, "FROM parts |> SELECT id, (FROM orders |> SELECT qty)").unwrap_err();
    assert_eq!(e.code, "CQ-RUN-0008");
}

/// Runs `sql` in plenty of memory and in `small`, and checks the results agree and that `op` spilled.
fn spills(db: &Arc<Db>, sql: &str, small: u64, op: &str, ordered: bool) {
    let db = Arc::clone(db);
    let sql = sql.to_owned();
    let op = op.to_owned();
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            let (o, _, _, _) = opts(PLENTY);
            let (want, _) = db.run_with(&sql, &ThreadWorkers(4), o).unwrap();
            let (o, spill, memory, stats) = opts(small);
            let (got, _) = db.run_with(&sql, &ThreadWorkers(4), o).unwrap();
            if ordered {
                assert_eq!(got, want, "{sql}");
            } else {
                assert_eq!(sorted(got), sorted(want), "{sql}");
            }
            let s = stats.ops();
            let st = s.get(&op).cloned().unwrap_or_default();
            assert!(
                st.spill_files > 0 && st.spill_bytes > 0,
                "{op} didn't spill: {s:?}"
            );
            // Every spill file is deleted and every grant released once the query is done.
            assert!(spill.live_files().is_empty(), "{:?}", spill.live_files());
            assert_eq!(memory.held(), 0);
        })
        .unwrap()
        .join()
        .unwrap();
}

/// An index nested-loop join under a small grant: its outer side and output may spill, but the inner rows read for
/// each outer row stay in memory (they are read at once), so it doesn't write a file per outer row.
#[test]
fn the_nested_loop_join_reads_its_inner_rows_in_memory() {
    let db = db();
    let sql = "FROM other o |> JOIN big b ON b.id = o.id |> SELECT o.id, b.val";
    let want = sorted(q(&db, sql));
    assert_eq!(want.len(), 20_000);
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            let (o, spill, memory, stats) = opts(256 * 1024);
            let (rows, _) = db.run_with(sql, &ThreadWorkers(4), o).unwrap();
            assert_eq!(sorted(rows), want);
            let ops = stats.ops();
            assert!(
                ops.contains_key("index nested-loop join"),
                "the plan is an index nested-loop join: {ops:?}"
            );
            assert_eq!(
                ops.get("nested side").map_or(0, |s| s.spill_files),
                0,
                "{ops:?}"
            );
            assert!(spill.live_files().is_empty());
            assert_eq!(memory.held(), 0);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn the_hash_join_spills_partitions() {
    let db = db();
    spills(
        &db,
        "FROM big b |> JOIN other o ON o.w = b.val |> SELECT b.id, o.id",
        512 * 1024,
        "hash join",
        false,
    );
    // Too little memory for any partition: they are split again.
    spills(
        &db,
        "FROM big b |> LEFT JOIN other o ON o.w = b.val AND o.grp > 5 |> SELECT b.id, o.id",
        96 * 1024,
        "hash join",
        false,
    );
}

#[test]
fn the_hash_aggregation_spills_states() {
    let db = db();
    spills(
        &db,
        "FROM big |> AGGREGATE COUNT(*), SUM(val), MAX(id) GROUP BY tag",
        512 * 1024,
        "hash aggregate",
        false,
    );
    spills(
        &db,
        "FROM big |> AGGREGATE STRING_AGG(tag, ',' ORDER BY id) GROUP BY grp",
        512 * 1024,
        "hash aggregate",
        false,
    );
}

#[test]
fn the_sort_spills_runs() {
    let db = db();
    spills(
        &db,
        "FROM big |> ORDER BY tag, id |> SELECT id, tag",
        512 * 1024,
        "sort",
        true,
    );
}

/// A table that cancels a token once `after` morsels were read.
struct Cancelling {
    inner: Arc<dyn TableSource>,
    token: CancelToken,
    after: usize,
    reads: AtomicUsize,
}

impl TableSource for Cancelling {
    fn types(&self) -> Vec<Type> {
        self.inner.types()
    }
    fn row_count(&self) -> usize {
        self.inner.row_count()
    }
    fn scan(&self, m: usize, cols: &[usize]) -> Result<Vec<Batch>, ExecError> {
        if self.reads.fetch_add(1, Ordering::Relaxed) + 1 >= self.after {
            self.token.cancel();
        }
        self.inner.scan(m, cols)
    }
    fn read(&self, read: &IndexRead, cols: &[usize]) -> Result<Vec<Batch>, ExecError> {
        self.inner.read(read, cols)
    }
    fn rows(&self, ids: &[RowId], cols: &[usize]) -> Result<Vec<Batch>, ExecError> {
        self.inner.rows(ids, cols)
    }
}

struct Wrapped {
    base: Arc<MemTables>,
    big: Arc<Cancelling>,
}

impl Tables for Wrapped {
    fn source(&self, name: &QName) -> Option<Arc<dyn TableSource>> {
        if name.0 == ["big"] {
            return Some(Arc::clone(&self.big) as Arc<dyn TableSource>);
        }
        self.base.source(name)
    }
}

#[test]
fn cancellation_frees_grants_and_spill_files() {
    let db = db();
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            // Cancelled midway through a spilling sort: the error, no files left, every grant released.
            let (mut o, spill, memory, stats) = opts(256 * 1024);
            let token = CancelToken::default();
            o.cancel = token.clone();
            let wrapped = Wrapped {
                base: Arc::clone(&db.tables),
                big: Arc::new(Cancelling {
                    inner: db.tables.source(&QName(vec!["big".into()])).unwrap(),
                    token,
                    after: 2,
                    reads: AtomicUsize::new(0),
                }),
            };
            let e = db
                .run_on(
                    "FROM big |> ORDER BY tag |> SELECT id, tag",
                    &ThreadWorkers(2),
                    o,
                    &wrapped,
                )
                .unwrap_err();
            assert_eq!((e.code, e.sqlstate), ("CQ-EXEC-0001", "57014"));
            assert!(spill.live_files().is_empty(), "{:?}", spill.live_files());
            assert_eq!(memory.held(), 0);
            let _ = stats;
            // A deadline that already passed.
            let (mut o, _, _, _) = opts(PLENTY);
            o.cancel = CancelToken::new(Some(std::time::Instant::now()));
            let e = db
                .run_with("FROM big |> AGGREGATE COUNT(*)", &ThreadWorkers(2), o)
                .unwrap_err();
            assert_eq!(e.code, "CQ-EXEC-0001");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn runs_on_the_runtime_cores_with_progress() {
    let db = db();
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            let config = crossdb_rt::RuntimeConfig {
                cores: 3,
                pin_threads: false,
                ..crossdb_rt::RuntimeConfig::default()
            };
            let (o, _, _, stats) = opts(PLENTY);
            let progress = Arc::clone(&o.progress);
            let db2 = Arc::clone(&db);
            let rows = crossdb_rt::RealRuntime::block_on(config, move |rt| async move {
                let w = crossdb_exec::sched::RtWorkers(rt);
                let mut cat = db2.cat.clone();
                let mut session = Session::default();
                let st = bind_script(
                    "FROM big |> WHERE val > 30 |> AGGREGATE COUNT(*) GROUP BY grp",
                    &mut cat,
                    &mut session,
                    &[],
                    &AllowAll,
                )
                .unwrap()
                .pop()
                .unwrap();
                let ir = crossdb_lower::lower(&st).unwrap();
                let plan = crossdb_opt::plan(&ir, &cat).unwrap();
                let mut r = execute(&ir, &plan, db2.tables.as_ref(), Env::default(), &w, o)
                    .await
                    .unwrap();
                r.pop().unwrap().rows.values().unwrap()
            });
            let rows = rows.unwrap();
            assert_eq!(rows.len(), 997);
            let ps = progress.pipelines();
            let scan = ps.iter().find(|p| p.name == "hash aggregate").unwrap();
            assert_eq!(scan.morsels_done(), scan.morsels);
            assert!(scan.morsels >= 2);
            assert_eq!(scan.per_worker().iter().sum::<u64>(), scan.morsels);
            assert!(stats.total().rows > 0);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn refused_scans_and_unsupported_operators() {
    let db = db();
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            let (mut o, _, _, _) = opts(PLENTY);
            o.forbid_scans = true;
            let e = db
                .run_with("FROM orders |> WHERE qty = 3 |> SELECT id", &ThreadWorkers(1), o)
                .unwrap_err();
            assert_eq!(e.code, "CQ-PLAN-0001");
            let (mut o, _, _, _) = opts(PLENTY);
            o.forbid_scans = true;
            let (rows, names) = db
                .run_with(
                    "FROM orders |> WHERE id = 13 |> SELECT id, qty",
                    &ThreadWorkers(1),
                    o,
                )
                .unwrap();
            assert_eq!(rows, vec![vec![i(13), i(1)]]);
            assert_eq!(names, vec!["id".to_owned(), "qty".to_owned()]);
            let (o, _, _, _) = opts(PLENTY);
            let e = db
                .run_with(
                    "FROM orders |> MATCH_RECOGNIZE (ORDER BY id MEASURES COUNT(*) AS n ONE ROW PER MATCH \
                     SEEK PATTERN (a b) DEFINE b AS b.qty > PREV(b.qty))",
                    &ThreadWorkers(1),
                    o,
                )
                .unwrap_err();
            assert_eq!(e.code, "CQ-EXEC-0003");
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn window_functions_and_frames() {
    let db = db();
    let col = |rows: &[Row], k: usize| -> Vec<Option<Value>> {
        rows.iter().map(|r| r[k].clone()).collect()
    };
    let n = |v: &[i64]| -> Vec<Option<Value>> { v.iter().map(|x| l(*x)).collect() };
    // SUM of INT32 is INT128.
    let h = |v: &[i64]| -> Vec<Option<Value>> {
        v.iter()
            .map(|x| Some(Value::Int128(i128::from(*x))))
            .collect()
    };
    // qty by id: 10:5, 11:3, 12:7, 13:1, 14:2, 15:4.
    let r = q(
        &db,
        "FROM orders |> ORDER BY id |> SELECT id, ROW_NUMBER() OVER (ORDER BY id), SUM(qty) OVER (ORDER BY id), \
         LAG(qty) OVER (ORDER BY id), LEAD(qty, 2, 0) OVER (ORDER BY id), NTILE(4) OVER (ORDER BY id), \
         LAST_VALUE(qty) OVER (ORDER BY id), \
         NTH_VALUE(qty, 2) OVER (ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) \
         |> ORDER BY id",
    );
    assert_eq!(col(&r, 1), n(&[1, 2, 3, 4, 5, 6]));
    assert_eq!(col(&r, 2), h(&[5, 8, 15, 16, 18, 22]), "{r:?}");
    assert_eq!(col(&r, 3), vec![None, i(5), i(3), i(7), i(1), i(2)]);
    assert_eq!(col(&r, 4), vec![i(7), i(1), i(2), i(4), i(0), i(0)]);
    assert_eq!(col(&r, 5), n(&[1, 1, 2, 2, 3, 4]));
    assert_eq!(col(&r, 6), vec![i(5), i(3), i(7), i(1), i(2), i(4)]);
    assert_eq!(col(&r, 7), vec![i(3); 6]);
    let r = q(
        &db,
        "FROM (FROM orders |> SELECT id, part, qty, CASE WHEN qty > 3 THEN 1 ELSE 2 END AS kind_rank) AS o \
         |> SELECT id, COUNT(*) OVER (PARTITION BY part), FIRST_VALUE(qty) OVER (PARTITION BY part ORDER BY id), \
         RANK() OVER (ORDER BY kind_rank), DENSE_RANK() OVER (ORDER BY kind_rank), \
         PERCENT_RANK() OVER (ORDER BY id), CUME_DIST() OVER (ORDER BY id) |> ORDER BY id",
    );
    assert_eq!(col(&r, 1), n(&[2, 2, 1, 1, 1, 1]));
    assert_eq!(col(&r, 2), vec![i(5), i(5), i(7), i(1), i(2), i(4)]);
    // kind_rank by id: 1, 2, 1, 2, 2, 1.
    assert_eq!(col(&r, 3), n(&[1, 4, 1, 4, 4, 1]));
    assert_eq!(col(&r, 4), n(&[1, 2, 1, 2, 2, 1]));
    let f =
        |v: &[f64]| -> Vec<Option<Value>> { v.iter().map(|x| Some(Value::Float64(*x))).collect() };
    assert_eq!(col(&r, 5), f(&[0.0, 0.2, 0.4, 0.6, 0.8, 1.0]));
    assert_eq!(
        col(&r, 6),
        f(&[1.0 / 6.0, 2.0 / 6.0, 0.5, 4.0 / 6.0, 5.0 / 6.0, 1.0])
    );
    // Frames: ROWS with EXCLUDE, RANGE with offsets in both directions, GROUPS.
    let r = q(
        &db,
        "FROM orders |> SELECT id, SUM(qty) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING), \
         SUM(qty) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING EXCLUDE CURRENT ROW), \
         COUNT(*) OVER (ORDER BY qty RANGE BETWEEN 1 PRECEDING AND 1 FOLLOWING), \
         SUM(qty) OVER (ORDER BY qty GROUPS BETWEEN 1 PRECEDING AND CURRENT ROW), \
         SUM(qty) OVER (ORDER BY qty DESC RANGE BETWEEN 2 PRECEDING AND CURRENT ROW), \
         COUNT(*) OVER (ORDER BY id ROWS BETWEEN 3 FOLLOWING AND 5 FOLLOWING) |> ORDER BY id",
    );
    assert_eq!(col(&r, 1), h(&[8, 15, 11, 10, 7, 6]), "{r:?}");
    assert_eq!(col(&r, 2), h(&[3, 12, 4, 9, 5, 2]));
    assert_eq!(col(&r, 3), n(&[2, 3, 1, 2, 3, 3]));
    assert_eq!(col(&r, 4), h(&[9, 5, 12, 1, 3, 7]));
    assert_eq!(col(&r, 5), h(&[12, 12, 7, 6, 9, 9]));
    assert_eq!(col(&r, 6), n(&[3, 2, 1, 0, 0, 0]));
    // EXCLUDE GROUP and TIES over peers: kind_rank 1 for ids 10, 12, 15 and 2 for 11, 13, 14.
    let r = q(
        &db,
        "FROM (FROM orders |> SELECT id, qty, CASE WHEN qty > 3 THEN 1 ELSE 2 END AS k) AS o \
         |> SELECT id, COUNT(*) OVER (ORDER BY k ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING EXCLUDE GROUP), \
         COUNT(*) OVER (ORDER BY k ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING EXCLUDE TIES), \
         SUM(qty) OVER (ORDER BY k) |> ORDER BY id",
    );
    assert_eq!(col(&r, 1), n(&[3; 6]));
    assert_eq!(col(&r, 2), n(&[4; 6]));
    assert_eq!(col(&r, 3), h(&[16, 22, 16, 22, 22, 16]));
    // RANGE over a date key with an interval offset.
    let r = q(
        &db,
        "VALUES (DATE '2026-01-01' AS d), (DATE '2026-01-02' AS d), (DATE '2026-01-04' AS d) \
         |> SELECT d, COUNT(*) OVER (ORDER BY d RANGE BETWEEN INTERVAL '1' DAY PRECEDING AND CURRENT ROW) |> ORDER BY d",
    );
    assert_eq!(col(&r, 1), n(&[1, 2, 1]), "{r:?}");
    // Run-time errors.
    let code = |sql: &str| try_q(&db, sql).unwrap_err().code;
    assert_eq!(
        code("FROM orders |> SELECT NTILE(0) OVER (ORDER BY id)"),
        "CQ-RUN-0012"
    );
    assert_eq!(
        code("FROM orders |> SELECT NTH_VALUE(qty, 0) OVER (ORDER BY id)"),
        "CQ-RUN-0013"
    );
    assert_eq!(
        code(
            "FROM orders |> SELECT SUM(qty) OVER (ORDER BY id ROWS CAST(NULL AS BIGINT) PRECEDING)"
        ),
        "CQ-RUN-0019"
    );
    assert_eq!(
        code("FROM orders |> SELECT SUM(qty) OVER (ORDER BY id ROWS 0 - 1 PRECEDING)"),
        "CQ-RUN-0018"
    );
}

#[test]
fn the_window_sort_spills() {
    let db = db();
    spills(
        &db,
        "FROM big |> SELECT id, SUM(val) OVER (PARTITION BY grp ORDER BY id), ROW_NUMBER() OVER (PARTITION BY grp ORDER BY id)",
        1 << 20,
        "sort",
        false,
    );
}

#[test]
fn match_recognize_finds_the_preferred_matches() {
    let db = db();
    let mr = |body: &str, tail: &str| {
        q(
            &db,
            &format!("FROM orders |> MATCH_RECOGNIZE ({body}){tail}"),
        )
    };
    let h = |x: i64| Some(Value::Int128(i128::from(x)));
    // A fall then a rise; SKIP TO LAST c starts the next match on the rise's last row.
    let r = mr(
        "ORDER BY id MEASURES FIRST(a.id) AS s, LAST(b.id) AS bot, LAST(c.id) AS e, COUNT(*) AS n, \
         CLASSIFIER() AS cl, MATCH_NUMBER() AS m ONE ROW PER MATCH AFTER MATCH SKIP TO LAST c \
         PATTERN (a b+ c+) DEFINE b AS b.qty < PREV(b.qty), c AS c.qty > PREV(c.qty)",
        "",
    );
    assert_eq!(
        r,
        vec![
            vec![i(10), i(11), i(12), l(3), t("c"), l(1)],
            vec![i(12), i(13), i(15), l(4), t("c"), l(2)],
        ]
    );
    // ALL ROWS PER MATCH: running measures; WITH UNMATCHED ROWS adds the other rows with NULL measures.
    let r = mr(
        "ORDER BY id MEASURES CLASSIFIER() AS cl, COUNT(*) AS n, SUM(b.qty) AS sb ALL ROWS PER MATCH \
         PATTERN (a b+ c+) DEFINE b AS b.qty < PREV(b.qty), c AS c.qty > PREV(c.qty)",
        " |> SELECT id, cl, n, sb |> ORDER BY id",
    );
    assert_eq!(
        r,
        vec![
            vec![i(10), t("a"), l(1), None],
            vec![i(11), t("b"), l(2), h(3)],
            vec![i(12), t("c"), l(3), h(3)],
        ]
    );
    let r = mr(
        "ORDER BY id MEASURES CLASSIFIER() AS cl ALL ROWS PER MATCH WITH UNMATCHED ROWS \
         PATTERN (a b+ c+) DEFINE b AS b.qty < PREV(b.qty), c AS c.qty > PREV(c.qty)",
        " |> SELECT id, cl |> ORDER BY id",
    );
    assert_eq!(
        r,
        vec![
            vec![i(10), t("a")],
            vec![i(11), t("b")],
            vec![i(12), t("c")],
            vec![i(13), None],
            vec![i(14), None],
            vec![i(15), None],
        ]
    );
    // A condition that reads an earlier variable's rows (threads then merge only on equal mappings).
    let r = mr(
        "ORDER BY id MEASURES LAST(id) AS e PATTERN (a b+) DEFINE b AS b.qty < FIRST(a.qty)",
        "",
    );
    assert_eq!(r, vec![vec![i(11)], vec![i(15)]]);
    // PERMUTE prefers its items' order; FIRST over every row of the match.
    let r = mr(
        "ORDER BY id MEASURES FIRST(CLASSIFIER()) AS f, CLASSIFIER() AS cl, LAST(id) AS e \
         PATTERN (PERMUTE(p, q)) DEFINE p AS TRUE, q AS TRUE",
        "",
    );
    assert_eq!(
        r,
        vec![
            vec![t("p"), t("q"), i(11)],
            vec![t("p"), t("q"), i(13)],
            vec![t("p"), t("q"), i(15)],
        ]
    );
    // Reluctant against greedy.
    let last = |pat: &str| {
        mr(
            &format!(
                "ORDER BY id MEASURES LAST(id) AS e PATTERN ({pat}) DEFINE a AS TRUE, b AS qty < 3"
            ),
            "",
        )[0][0]
            .clone()
    };
    assert_eq!(last("a+? b"), i(13));
    assert_eq!(last("a+ b"), i(14));
    // Anchors, per partition: part 1 holds ids 10 and 11, every other part one row.
    let ids = |pat: &str| -> Vec<Option<Value>> {
        mr(
            &format!(
                "PARTITION BY part ORDER BY id ALL ROWS PER MATCH PATTERN ({pat}) DEFINE a AS TRUE"
            ),
            " |> SELECT id |> ORDER BY id",
        )
        .into_iter()
        .map(|r| r[0].clone())
        .collect()
    };
    assert_eq!(ids("^ a"), vec![i(10), i(12), i(13), i(14), i(15)]);
    assert_eq!(ids("a $"), vec![i(11), i(12), i(13), i(14), i(15)]);
    // Excluded rows are matched but not output; bounded quantifiers; NEXT.
    let r = mr(
        "ORDER BY id ALL ROWS PER MATCH PATTERN (a {- b -} c) DEFINE a AS TRUE, b AS TRUE, c AS TRUE",
        " |> SELECT id |> ORDER BY id",
    );
    assert_eq!(r, vec![vec![i(10)], vec![i(12)], vec![i(13)], vec![i(15)]]);
    let r = mr(
        "ORDER BY id MEASURES COUNT(*) AS n PATTERN (a{2,3}) DEFINE a AS TRUE",
        "",
    );
    assert_eq!(r, vec![vec![l(3)], vec![l(3)]]);
    let r = mr(
        "ORDER BY id ALL ROWS PER MATCH PATTERN (a) DEFINE a AS NEXT(qty) > qty",
        " |> SELECT id |> ORDER BY id",
    );
    assert_eq!(r, vec![vec![i(11)], vec![i(13)], vec![i(14)]]);
    // Empty matches: shown, omitted, and one row each.
    let empty = "ORDER BY id MEASURES MATCH_NUMBER() AS m, COUNT(*) AS n";
    let r = mr(
        &format!(
            "{empty} ALL ROWS PER MATCH SHOW EMPTY MATCHES PATTERN (a*) DEFINE a AS qty > 100"
        ),
        " |> SELECT id, m |> ORDER BY id",
    );
    assert_eq!(r.len(), 6);
    assert_eq!(r[5], vec![i(15), l(6)]);
    let r = mr(
        &format!(
            "{empty} ALL ROWS PER MATCH OMIT EMPTY MATCHES PATTERN (a*) DEFINE a AS qty > 100"
        ),
        "",
    );
    assert!(r.is_empty());
    let r = mr(
        &format!("{empty} ONE ROW PER MATCH PATTERN (a*) DEFINE a AS qty > 100"),
        "",
    );
    assert_eq!(r.len(), 6);
    assert_eq!(r[0], vec![l(1), l(0)]);
    // Failures.
    let code = |body: &str| {
        try_q(&db, &format!("FROM orders |> MATCH_RECOGNIZE ({body})"))
            .unwrap_err()
            .code
    };
    assert_eq!(
        code("ORDER BY id AFTER MATCH SKIP TO FIRST a PATTERN (a b) DEFINE a AS TRUE, b AS TRUE"),
        "CQ-RUN-0020"
    );
    assert_eq!(
        code("ORDER BY id AFTER MATCH SKIP TO a PATTERN (b a?) DEFINE a AS qty > 100, b AS TRUE"),
        "CQ-RUN-0020"
    );
    assert_eq!(
        code("ORDER BY id AFTER MATCH SKIP PAST LAST ROW SEEK PATTERN (a) DEFINE a AS TRUE"),
        "CQ-EXEC-0003"
    );
}

#[test]
fn the_match_recognize_sort_spills() {
    let db = db();
    spills(
        &db,
        "FROM big |> MATCH_RECOGNIZE (PARTITION BY grp ORDER BY id MEASURES COUNT(*) AS n, LAST(id) AS e \
         PATTERN (a b+) DEFINE b AS b.val > PREV(b.val))",
        1 << 20,
        "sort",
        false,
    );
}

#[test]
fn operator_metrics_count_rows_out_hash_tables_runs_trees_and_writes() {
    use crossdb_diag::error::Field;
    use crossdb_diag::metrics::{MetricValue, MetricsRegistry};
    let db = db();
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            let registry = MetricsRegistry::new(1, 0);
            let m = ExecMetrics::new(&registry);
            let run = |sql: &str| {
                let (o, _, _, _) = opts(PLENTY);
                db.run_metered(sql, &ThreadWorkers(4), o, db.tables.as_ref(), Some(&m))
            };
            // A hash join (orders.note has no index), a merge join, a sort, a framed window and a hash aggregate.
            run("FROM orders o |> JOIN parts p ON p.name = o.note |> SELECT o.id, p.name").unwrap();
            run("FROM (FROM parts |> ORDER BY id |> SELECT id) s \
                 |> JOIN (FROM orders |> ORDER BY part |> SELECT id, part) t ON s.id = t.part |> SELECT s.id, t.id")
            .unwrap();
            run("FROM orders |> SELECT id, SUM(qty) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING)")
                .unwrap();
            run("FROM parts |> AGGREGATE COUNT(*) GROUP BY kind").unwrap();
            // Writes, and a statement that fails on the primary key.
            run("VALUES (1, 10), (2, 20), (3, 30) |> INSERT INTO empty").unwrap();
            run("FROM empty |> WHERE id >= 2 |> UPDATE SET v = v + 1").unwrap();
            run("FROM empty |> WHERE id = 1 |> DELETE").unwrap();
            assert_eq!(
                run("VALUES (2, 0) |> INSERT INTO empty").unwrap_err().sqlstate,
                "23505"
            );
            let snap = registry.snapshot(1).points;
            let find = |name: &str, attrs: &[Field]| {
                snap.iter()
                    .find(|p| p.descriptor.name == name && p.attributes.as_slice() == attrs)
                    .map(|p| p.value.clone())
            };
            let op = |o: &str| [Field::new("operator", o)];
            let positive = |name: &str, o: &str| {
                assert!(
                    matches!(find(name, &op(o)), Some(MetricValue::Counter(n)) if n > 0),
                    "{name} {o}: {:?}",
                    find(name, &op(o))
                );
            };
            positive("crossql.exec.hash.entries", "hash join");
            positive("crossql.exec.build.time", "hash join");
            positive("crossql.exec.probe.time", "hash join");
            positive("crossql.exec.sort.runs", "sort");
            positive("crossql.exec.hash.entries", "hash aggregate");
            // Parts 1, 2 and 3 have orders (4 of them); no order note names a part.
            assert_eq!(
                find("crossql.exec.rows.out", &op("hash join")),
                None,
                "no note names a part, so the hash join produced nothing"
            );
            assert_eq!(
                find("crossql.exec.merge.runs", &op("merge join")),
                Some(MetricValue::Counter(3))
            );
            assert_eq!(
                find("crossql.exec.rows.out", &op("merge join")),
                Some(MetricValue::Counter(4))
            );
            assert_eq!(
                find("crossql.exec.segment_trees", &op("window")),
                Some(MetricValue::Counter(1))
            );
            assert_eq!(
                find("crossql.exec.rows.out", &op("window")),
                Some(MetricValue::Counter(6))
            );
            assert_eq!(
                find("crossql.exec.rows.out", &op("hash aggregate")),
                Some(MetricValue::Counter(3))
            );
            for (change, n) in [("insert", 3), ("update", 2), ("delete", 1)] {
                assert_eq!(
                    find("crossql.exec.written", &[Field::new("change", change)]),
                    Some(MetricValue::Counter(n)),
                    "{change}"
                );
            }
            assert_eq!(
                find("crossql.exec.violations", &[Field::new("sqlstate", "23505")]),
                Some(MetricValue::Counter(1))
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn execution_metrics_count_operators_spills_errors_and_cancels() {
    use crossdb_diag::error::Field;
    use crossdb_diag::metrics::{MetricValue, MetricsRegistry};
    let db = db();
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            let registry = MetricsRegistry::new(1, 0);
            let m = ExecMetrics::new(&registry);
            let run = |sql: &str, memory: u64, cancel: bool| {
                let (o, _, _, _) = opts(memory);
                if cancel {
                    o.cancel.cancel();
                }
                db.run_metered(sql, &ThreadWorkers(4), o, db.tables.as_ref(), Some(&m))
            };
            run("FROM big |> ORDER BY tag |> SELECT id, tag", 1 << 20, false).unwrap();
            assert_eq!(
                run("FROM orders |> SELECT qty / (qty - qty)", PLENTY, false)
                    .unwrap_err()
                    .code,
                "CQ-RUN-0001"
            );
            run("FROM big |> SELECT id", PLENTY, true).unwrap_err();
            let snap = registry.snapshot(1).points;
            let find = |name: &str, attrs: &[Field]| {
                snap.iter()
                    .find(|p| p.descriptor.name == name && p.attributes.as_slice() == attrs)
                    .map(|p| p.value.clone())
            };
            let sort = [Field::new("operator", "sort")];
            assert_eq!(
                find("crossql.exec.rows", &sort),
                Some(MetricValue::Counter(60_000))
            );
            assert!(matches!(
                find("crossql.exec.spill.files", &sort),
                Some(MetricValue::Counter(n)) if n > 0
            ));
            assert!(matches!(
                find("crossql.exec.spill.bytes", &sort),
                Some(MetricValue::Counter(n)) if n > 0
            ));
            assert_eq!(
                find(
                    "crossql.exec.errors",
                    &[
                        Field::new("code", "CQ-RUN-0001"),
                        Field::new("sqlstate", "22012")
                    ]
                ),
                Some(MetricValue::Counter(1))
            );
            assert_eq!(
                find("crossql.exec.cancelled", &[]),
                Some(MetricValue::Counter(1))
            );
            match find("crossql.exec.duration", &[]) {
                Some(MetricValue::Histogram(h)) => assert_eq!(h.count, 3),
                other => panic!("{other:?}"),
            }
            assert!(matches!(
                find("crossql.exec.grant.bytes", &[]),
                Some(MetricValue::Histogram(_))
            ));
        })
        .unwrap()
        .join()
        .unwrap();
}
