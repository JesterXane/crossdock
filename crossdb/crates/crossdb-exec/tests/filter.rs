//! IR predicates as filtered-index filters (DB 18 decisions 103, 106, 107 and 196 to 198): what a stored filter may use, and a
//! filtered index on a real data directory kept by one.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_diag::Code;
use crossdb_diag::Diagnostic;
use crossdb_exec::filter::{FilterError, IrFilter, Refusal};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_ir::expr::{Arg, Expr, Func};
use crossdb_ir::{ColId, Column, ExprId, Ir, Param};
use crossdb_sys::events::RecordingSink;
use crossdb_table::{
    ColumnDef, Direction, Index, IndexDef, KeyPart, RowFilter, Table, TableDef, TableError,
    TableStore,
};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

/// The table `stock(id INT64, sku TEXT, qty INT64, per_box INT64 NULL)` as IR columns.
struct Stock {
    ir: Ir,
    id: ColId,
    sku: ColId,
    qty: ColId,
    per_box: ColId,
}

impl Stock {
    fn new(sku_collation: Option<&str>) -> Stock {
        let mut ir = Ir::new();
        let mut col = |name: &str, ty: Type, collation: Option<&str>| {
            ir.add_col(Column {
                name: name.into(),
                ty,
                nullable: true,
                collation: collation.map(str::to_string),
                base: None,
            })
            .unwrap()
        };
        let id = col("id", Type::Int64, None);
        let sku = col("sku", Type::Text, sku_collation);
        let qty = col("qty", Type::Int64, None);
        let per_box = col("per_box", Type::Int64, None);
        Stock {
            ir,
            id,
            sku,
            qty,
            per_box,
        }
    }

    fn columns(&self) -> Vec<(ColId, usize)> {
        vec![
            (self.id, 0),
            (self.sku, 1),
            (self.qty, 2),
            (self.per_box, 3),
        ]
    }

    fn col(&mut self, c: ColId) -> ExprId {
        self.ir.add_expr(Expr::Col(c)).unwrap()
    }

    fn i64(&mut self, v: i64) -> ExprId {
        self.ir
            .add_expr(Expr::Lit {
                ty: Type::Int64,
                value: Some(Value::Int64(v)),
            })
            .unwrap()
    }

    fn call(&mut self, func: Func, ty: Type, args: &[ExprId]) -> ExprId {
        let args = args.iter().map(|a| Arg::Expr(*a)).collect();
        self.ir.add_expr(Expr::Call { func, ty, args }).unwrap()
    }

    fn filter(self, e: ExprId) -> Result<IrFilter, FilterError> {
        let cols = self.columns();
        IrFilter::new(Arc::new(self.ir), e, &cols, "test filter")
    }

    /// `qty / per_box > 10`: rows with more than ten boxes. Divides by zero when `per_box` is 0.
    fn many_boxes() -> IrFilter {
        let mut s = Stock::new(None);
        let (qty, per_box) = (s.col(s.qty), s.col(s.per_box));
        let boxes = s.call(Func::Div, Type::Int64, &[qty, per_box]);
        let ten = s.i64(10);
        let gt = s.call(Func::Gt, Type::Boolean, &[boxes, ten]);
        s.filter(gt).unwrap()
    }
}

fn row(id: i64, sku: &str, qty: i64, per_box: Option<i64>) -> Vec<Option<Value>> {
    vec![
        Some(Value::Int64(id)),
        Some(Value::Text(sku.into())),
        Some(Value::Int64(qty)),
        per_box.map(Value::Int64),
    ]
}

fn refused(r: Result<IrFilter, FilterError>) -> FilterError {
    match r {
        Ok(_) => panic!("the filter was accepted"),
        Err(e) => e,
    }
}

#[test]
fn a_filter_matches_only_rows_where_it_is_true() {
    let f = Stock::many_boxes();
    assert_eq!(f.describe(), "test filter");
    assert!(f.matches(&row(1, "a", 120, Some(10))).unwrap());
    assert!(!f.matches(&row(2, "a", 100, Some(10))).unwrap());
    // Unknown (a NULL operand) leaves the row out, as WHERE does.
    assert!(!f.matches(&row(3, "a", 100, None)).unwrap());
    // An evaluation error carries its code and catalogue field to the write.
    let e = f.matches(&row(4, "a", 100, Some(0))).unwrap_err();
    assert_eq!(e.code(), Code::DivisionByZero);
    assert_eq!(e.sqlstate(), "22012");
    assert!(
        e.fields()
            .iter()
            .any(|x| x.key == "cq" && x.value.to_string() == "CQ-RUN-0001")
    );
}

#[test]
fn a_stored_filter_refuses_what_it_cant_keep() {
    // Not a predicate.
    let mut s = Stock::new(None);
    let qty = s.col(s.qty);
    assert!(matches!(
        refused(s.filter(qty)),
        FilterError::NotBoolean { .. }
    ));

    // A parameter.
    let mut s = Stock::new(None);
    let p =
        s.ir.add_param(Param {
            marker: "1".into(),
            ty: Type::Int64,
            nullable: true,
        })
        .unwrap();
    let pe = s.ir.add_expr(Expr::Param(p)).unwrap();
    let qty = s.col(s.qty);
    let eq = s.call(Func::Eq, Type::Boolean, &[qty, pe]);
    assert!(matches!(refused(s.filter(eq)), FilterError::Unbound { .. }));

    // A column the table doesn't bind.
    let mut s = Stock::new(None);
    let other =
        s.ir.add_col(Column {
            name: "other".into(),
            ty: Type::Int64,
            nullable: true,
            collation: None,
            base: None,
        })
        .unwrap();
    let o = s.col(other);
    let qty = s.col(s.qty);
    let eq = s.call(Func::Eq, Type::Boolean, &[qty, o]);
    assert!(matches!(refused(s.filter(eq)), FilterError::Unbound { .. }));

    // Something non-deterministic.
    let mut s = Stock::new(None);
    let now = s.call(Func::CurrentTimestamp, Type::TimestampTz, &[]);
    let is_null = s.call(Func::IsNull, Type::Boolean, &[now]);
    let e = refused(s.filter(is_null));
    assert!(matches!(
        e,
        FilterError::Refused {
            why: Refusal::NotDeterministic,
            ..
        }
    ));
    assert_eq!(e.to_diag().code(), Code::FeatureNotSupported);

    // Rule 19 code: a comparison in a non-binary collation, LIKE, and dates.
    let mut s = Stock::new(Some("und-u-ks-level2"));
    let sku = s.col(s.sku);
    let a =
        s.ir.add_expr(Expr::Lit {
            ty: Type::Text,
            value: Some(Value::Text("A-1".into())),
        })
        .unwrap();
    let eq = s.call(Func::Eq, Type::Boolean, &[sku, a]);
    assert!(matches!(
        refused(s.filter(eq)),
        FilterError::Refused {
            why: Refusal::Rule19,
            ..
        }
    ));

    let mut s = Stock::new(None);
    let sku = s.col(s.sku);
    let pat =
        s.ir.add_expr(Expr::Lit {
            ty: Type::Text,
            value: Some(Value::Text("A%".into())),
        })
        .unwrap();
    let like = s.call(Func::Like, Type::Boolean, &[sku, pat]);
    assert!(matches!(
        refused(s.filter(like)),
        FilterError::Refused {
            why: Refusal::Rule19,
            ..
        }
    ));

    let mut s = Stock::new(None);
    let sku = s.col(s.sku);
    let date =
        s.ir.add_expr(Expr::Cast {
            arg: sku,
            ty: Type::Date,
        })
        .unwrap();
    let is_null = s.call(Func::IsNull, Type::Boolean, &[date]);
    assert!(matches!(
        refused(s.filter(is_null)),
        FilterError::Refused {
            why: Refusal::Rule19,
            ..
        }
    ));

    // What the evaluator doesn't run is refused with its own error.
    let mut s = Stock::new(None);
    let legacy =
        s.ir.add_expr(Expr::Legacy {
            text: "qty > 0".into(),
            ty: Type::Boolean,
        })
        .unwrap();
    let e = refused(s.filter(legacy));
    assert!(matches!(&e, FilterError::Exec(x) if x.code == "CQ-EXEC-0003"));
    assert_eq!(e.to_diag().code(), Code::FeatureNotSupported);

    // The binary collation is fine.
    let mut s = Stock::new(None);
    let sku = s.col(s.sku);
    let c =
        s.ir.add_expr(Expr::Collate {
            arg: sku,
            collation: "Latin1_General_BIN2".into(),
        })
        .unwrap();
    let is_null = s.call(Func::IsNotNull, Type::Boolean, &[c]);
    assert!(s.filter(is_null).is_ok());
}

#[test]
fn a_filter_may_parse_json_and_its_errors_keep_their_sqlstate() {
    // `CAST(sku AS JSON) IS NOT NULL` (decision 197): JSON parsing is allowed.
    let mut s = Stock::new(None);
    let sku = s.col(s.sku);
    let json =
        s.ir.add_expr(Expr::Cast {
            arg: sku,
            ty: Type::Json,
        })
        .unwrap();
    let not_null = s.call(Func::IsNotNull, Type::Boolean, &[json]);
    let f = s.filter(not_null).unwrap();
    assert!(f.matches(&row(1, r#"{"box": 12}"#, 1, None)).unwrap());
    // Text that isn't JSON fails the write with 22032 (decision 198), and the catalogue code rides along.
    let e = f.matches(&row(2, "{box", 1, None)).unwrap_err();
    assert_eq!(e.code(), Code::InvalidJsonText);
    assert_eq!(e.sqlstate(), "22032");
    assert!(
        e.fields()
            .iter()
            .any(|x| x.key == "cq" && x.value.to_string() == "CQ-JSON-0002")
    );
}

#[test]
fn every_sqlstate_a_row_can_raise_has_its_own_engine_code() {
    // The evaluator's codes that a scalar expression can raise on a row (not the operators' or the DML's).
    let scalar = [
        "CQ-DOC-0001",
        "CQ-DOC-0002",
        "CQ-DOC-0003",
        "CQ-DOC-0004",
        "CQ-DOC-0005",
        "CQ-DOC-0008",
        "CQ-HIER-0002",
        "CQ-JSON-0001",
        "CQ-JSON-0002",
        "CQ-JSON-0004",
        "CQ-RUN-0001",
        "CQ-RUN-0002",
        "CQ-RUN-0003",
        "CQ-RUN-0004",
        "CQ-RUN-0005",
        "CQ-RUN-0006",
        "CQ-RUN-0007",
        "CQ-RUN-0009",
        "CQ-RUN-0010",
        "CQ-RUN-0011",
        "CQ-RUN-0015",
    ];
    for (code, state) in crossdb_exec::error::CODES {
        if !scalar.contains(code) {
            continue;
        }
        let e = FilterError::Exec(crossdb_exec::ExecError {
            code,
            sqlstate: state,
            message: String::new(),
            at: None,
        });
        assert_eq!(e.code().sqlstate(), *state, "{code}");
    }
}

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-exec-filter-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn open(dir: &Path) -> Engine {
    let storage = Storage::open(
        dir,
        StorageOptions::new(Mode::Embedded),
        Arc::new(RecordingSink::new()),
    )
    .unwrap();
    let options = EngineOptions {
        wal: WalOptions {
            segment_size: MIN_SEGMENT_SIZE,
            ..WalOptions::default()
        },
        ..EngineOptions::default()
    };
    Engine::open(storage, None, options).unwrap()
}

fn index_ids(engine: &Engine, t: &Table) -> Vec<i64> {
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let mut out = Vec::new();
    for e in t
        .index(0)
        .unwrap()
        .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .unwrap()
    {
        let row = t.get(&p, e.unwrap().uid).unwrap().unwrap();
        match row.values[0] {
            Some(Value::Int64(v)) => out.push(v),
            _ => panic!("not an INT64 id"),
        }
    }
    out
}

#[test]
fn a_filtered_index_is_kept_by_an_ir_predicate() {
    let dir = scratch("filtered");
    let engine = open(&dir);
    let def = TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("sku", Type::Text),
            ColumnDef::new("qty", Type::Int64),
            ColumnDef::nullable("per_box", Type::Int64),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 12,
    };
    let index = IndexDef {
        key: vec![KeyPart::asc(1)],
        unique: false,
        include: vec![],
        node_class: 12,
        filter: Some(Arc::new(Stock::many_boxes())),
        path: None,
    };
    let mut w = engine.begin_write().unwrap();
    let t = Table::create(&mut w, def, vec![index]).unwrap();
    t.insert(&mut w, &row(1, "a", 120, Some(10))).unwrap();
    t.insert(&mut w, &row(2, "b", 50, Some(10))).unwrap();
    t.insert(&mut w, &row(3, "c", 500, None)).unwrap();
    t.insert(&mut w, &row(4, "d", 99, Some(1))).unwrap();
    // A row whose filter fails is refused with the filter's code, and the table is unchanged.
    let e = t.insert(&mut w, &row(5, "e", 10, Some(0))).unwrap_err();
    assert!(matches!(&e, TableError::Filter { index: 0, .. }));
    assert_eq!(
        crossdb_diag::Error::from_diagnostic(e).code(),
        Code::DivisionByZero
    );
    w.commit().unwrap();
    assert_eq!(index_ids(&engine, &t), vec![1, 4]);

    // An update moves a row into the index.
    let mut w = engine.begin_write().unwrap();
    let uid = t
        .get_by_key(&w.pages(), &[Some(Value::Int64(2))])
        .unwrap()
        .unwrap()
        .uid;
    assert!(t.update(&mut w, uid, &row(2, "b", 500, Some(10))).unwrap());
    w.commit().unwrap();
    assert_eq!(index_ids(&engine, &t), vec![1, 2, 4]);
}
