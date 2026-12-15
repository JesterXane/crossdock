//! The evaluator on real CrossQL: each case binds `SELECT <expr> FROM t`, lowers it to DB 37's IR, compiles the
//! projection and evaluates it on one row of `t`.
#![forbid(unsafe_code)]

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::script::bind_script;
use crossdb_catalog::MemoryCatalog;
use crossdb_crossql::lex::Dialect;
use crossdb_exec::eval::expr::{Env, compile};
use crossdb_exec::eval::time::TimeZone;
use crossdb_exec::{Batch, BatchBuilder, ExecError};
use crossdb_ir::Op;
use crossdb_types::document::Document;
use crossdb_types::num::Decimal;
use crossdb_types::time::{Date, Timestamp};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

const SCHEMA: &str =
    "CREATE TABLE t (id INT32 PRIMARY KEY, n INT32, x INT64, d DECIMAL(10, 2), f FLOAT64, s TEXT,
  ci TEXT COLLATE \"Latin1_General_CI_AS\", ts TIMESTAMP, dt DATE, doc DOCUMENT, arr INT32 ARRAY)";

fn row() -> Vec<Option<Value>> {
    vec![
        Some(Value::Int32(1)),
        Some(Value::Int32(7)),
        None,
        Some(Value::Decimal(Decimal::parse("12.50").unwrap())),
        Some(Value::Float64(2.5)),
        Some(Value::Text("Hello World".into())),
        Some(Value::Text("MiXeD".into())),
        Some(Value::Timestamp(Timestamp::parse("2024-01-31 10:30:00").unwrap())),
        Some(Value::Date(Date::from_ymd(2024, 2, 29).unwrap())),
        Some(Value::Document(
            Document::parse(r#"{"name":"bolt","price":1.25,"tags":["a","b","c"],"lines":[{"qty":1,"sku":"x"},{"qty":3,"sku":"y"}],"none":null}"#)
                .unwrap(),
        )),
        Some(Value::Array(vec![Some(Value::Int32(10)), None, Some(Value::Int32(30))])),
    ]
}

/// Evaluates `expr` on [`row`], on a thread with the 4 MiB stack the parser needs.
fn eval_with(expr: &str, env: Env) -> Result<Option<Value>, String> {
    let expr = expr.to_owned();
    std::thread::Builder::new()
        .stack_size(4 << 20)
        .spawn(move || {
            let mut cat = MemoryCatalog::new();
            let mut session = Session::default();
            let src = format!("{SCHEMA};\nSELECT {expr} FROM t");
            let st = bind_script(
                &src,
                Dialect::CrossQl1,
                &mut cat,
                &mut session,
                &[],
                &AllowAll,
            )
            .map_err(|e| format!("{e:?}"))?
            .pop()
            .unwrap();
            let ir = crossdb_lower::lower(&st, Dialect::CrossQl1).map_err(|e| e.to_string())?;
            let mut scan = None;
            let mut out = None;
            for (_, n) in ir.nodes() {
                match &n.op {
                    Op::Scan { cols, .. } => scan = Some(cols.clone()),
                    Op::Project { out: items } => out = items.first().and_then(|i| i.expr),
                    _ => {}
                }
            }
            let (cols, e) = (scan.ok_or("no scan")?, out.ok_or("no projection")?);
            let p = compile(&ir, e, &|c| cols.iter().position(|x| *x == c))
                .map_err(|e| e.to_string())?;
            p.eval(&row(), &env)
                .map_err(|e: ExecError| e.code.to_owned() + ": " + &e.message)
        })
        .unwrap()
        .join()
        .unwrap()
}

fn eval(expr: &str) -> Result<Option<Value>, String> {
    eval_with(expr, Env::default())
}

fn ok(expr: &str) -> Option<Value> {
    eval(expr).unwrap_or_else(|e| panic!("{expr}: {e}"))
}

fn code(expr: &str) -> String {
    let e = eval(expr).expect_err(expr);
    e.split(':').next().unwrap().to_owned()
}

fn text(s: &str) -> Option<Value> {
    Some(Value::Text(s.into()))
}

fn dec(s: &str) -> Option<Value> {
    Some(Value::Decimal(Decimal::parse(s).unwrap()))
}

#[test]
fn arithmetic_and_comparison() {
    assert_eq!(ok("n + 1"), Some(Value::Int32(8)));
    assert_eq!(ok("d * 2"), dec("25.00"));
    assert_eq!(ok("n / 2"), Some(Value::Int32(3)));
    assert_eq!(ok("-n % 4"), Some(Value::Int32(-3)));
    assert_eq!(ok("f + n"), Some(Value::Float64(9.5)));
    assert_eq!(ok("x + 1"), None);
    assert_eq!(code("n / 0"), "CQ-RUN-0001");
    assert_eq!(ok("n > 5 AND d < 13"), Some(Value::Boolean(true)));
    assert_eq!(ok("x > 5 OR n > 5"), Some(Value::Boolean(true)));
    assert_eq!(ok("x > 5 AND n > 5"), None);
    assert_eq!(ok("x > 5 AND n < 5"), Some(Value::Boolean(false)));
    assert_eq!(ok("n BETWEEN 10 AND 1"), Some(Value::Boolean(false)));
    assert_eq!(
        ok("n BETWEEN SYMMETRIC 10 AND 1"),
        Some(Value::Boolean(true))
    );
    assert_eq!(ok("n IN (1, 2, NULL)"), None);
    assert_eq!(ok("n IN (1, 7, NULL)"), Some(Value::Boolean(true)));
    assert_eq!(ok("x IS NULL"), Some(Value::Boolean(true)));
    assert_eq!(ok("x IS DISTINCT FROM NULL"), Some(Value::Boolean(false)));
    assert_eq!(ok("d = 12.5"), Some(Value::Boolean(true)));
}

#[test]
fn conditionals_and_casts() {
    assert_eq!(
        ok("CASE WHEN n > 10 THEN 'big' WHEN n > 5 THEN 'mid' ELSE 'small' END"),
        text("mid")
    );
    assert_eq!(ok("COALESCE(x, n)"), Some(Value::Int64(7)));
    assert_eq!(ok("NULLIF(n, 7)"), None);
    assert_eq!(ok("CAST(d AS INT32)"), Some(Value::Int32(13)));
    assert_eq!(ok("CAST('42' AS INT64)"), Some(Value::Int64(42)));
    assert_eq!(code("CAST('4x2' AS INT64)"), "CQ-RUN-0003");
    assert_eq!(ok("GREATEST(n, 3, NULL)"), Some(Value::Int32(7)));
    assert_eq!(ok("LEAST(n, 3)"), Some(Value::Int32(3)));
}

#[test]
fn text_functions_and_collation() {
    assert_eq!(ok("UPPER(s)"), text("HELLO WORLD"));
    assert_eq!(ok("SUBSTRING(s FROM 7 FOR 5)"), text("World"));
    assert_eq!(ok("s || '!'"), text("Hello World!"));
    assert_eq!(ok("s LIKE 'Hello%'"), Some(Value::Boolean(true)));
    assert_eq!(ok("s NOT LIKE 'hello%'"), Some(Value::Boolean(true)));
    assert_eq!(ok("ci = 'mixed'"), Some(Value::Boolean(true)));
    assert_eq!(ok("ci LIKE 'mix%'"), Some(Value::Boolean(true)));
    assert_eq!(ok("TRIM(BOTH 'xy' FROM 'xxhiyy')"), text("hi"));
    assert_eq!(ok("CHAR_LENGTH(s)"), Some(Value::Int64(11)));
    assert_eq!(ok("POSITION('World' IN s)"), Some(Value::Int64(7)));
    assert_eq!(ok("LPAD('7', 3, '0')"), text("007"));
    assert_eq!(ok("REPLACE(s, 'l', 'L')"), text("HeLLo WorLd"));
    assert_eq!(ok("CONCAT(s, NULL, '?')"), text("Hello World?"));
}

#[test]
fn regular_expressions() {
    let t = Some(Value::Boolean(true));
    let f = Some(Value::Boolean(false));
    assert_eq!(ok("s LIKE_REGEX 'W.r'"), t);
    assert_eq!(ok("s LIKE_REGEX '^World'"), f);
    assert_eq!(ok("s LIKE_REGEX '^hello' FLAG 'i'"), t);
    assert_eq!(ok("s LIKE_REGEX '^\\p{Lu}\\p{Ll}+ \\p{Lu}'"), t);
    assert_eq!(ok("s NOT LIKE_REGEX 'xyz'"), t);
    assert_eq!(ok("CAST(x AS TEXT) LIKE_REGEX 'a'"), None);
    // The collation is ignored: matching is by code point (decision 39).
    assert_eq!(ok("ci LIKE_REGEX '^mixed$'"), f);
    assert_eq!(ok("s SIMILAR TO 'Hello%'"), t);
    assert_eq!(ok("s SIMILAR TO 'Hello'"), f);
    assert_eq!(ok("s SIMILAR TO '(Hello|Bye) [[:upper:]]_{4}'"), t);
    assert_eq!(ok("'50%' SIMILAR TO '50!%' ESCAPE '!'"), t);
    // A pattern from a column is compiled per row.
    assert_eq!(ok("'Hello World' SIMILAR TO s"), t);
    assert_eq!(code("s LIKE_REGEX '('"), "CQ-RUN-0006");
    assert_eq!(code("s LIKE_REGEX 'a' FLAG 'g'"), "CQ-RUN-0006");
    assert_eq!(code("s LIKE_REGEX '(a)\\1'"), "CQ-EXEC-0005");
    assert_eq!(code("s SIMILAR TO 'a(b'"), "CQ-RUN-0006");
}

#[test]
fn math_functions() {
    assert_eq!(ok("ROUND(d, 0)"), dec("13.00"));
    assert_eq!(ok("TRUNC(d)"), dec("12.00"));
    assert_eq!(ok("ABS(-n)"), Some(Value::Int32(7)));
    assert_eq!(ok("SQRT(16.0)"), Some(Value::Float64(4.0)));
    assert_eq!(ok("POWER(2, 10)"), Some(Value::Float64(1024.0)));
    assert_eq!(code("LN(0)"), "CQ-RUN-0009");
    assert_eq!(code("SQRT(-1)"), "CQ-RUN-0011");
    assert_eq!(code("POWER(0, -1)"), "CQ-RUN-0010");
    assert_eq!(ok("MOD(n, 4)"), Some(Value::Int32(3)));
    // The elementary functions are DB 18's libm (DB 18 decision 195), so they give the same bits on every platform.
    use crossdb_prims::libm;
    let cases = [
        ("SIN(0.5)", libm::sin(0.5)),
        ("COS(0.5)", libm::cos(0.5)),
        ("TAN(0.5)", libm::tan(0.5)),
        ("ASIN(0.5)", libm::asin(0.5)),
        ("ACOS(0.5)", libm::acos(0.5)),
        ("ATAN(0.5)", libm::atan(0.5)),
        ("ATAN2(0.5, 2.0)", libm::atan2(0.5, 2.0)),
        ("EXP(0.5)", libm::exp(0.5)),
        ("LN(0.5)", libm::ln(0.5)),
        ("LOG10(0.5)", libm::log10(0.5)),
        ("LOG(2.0, 10.0)", libm::ln(10.0) / libm::ln(2.0)),
        ("POWER(0.5, 2.5)", libm::pow(0.5, 2.5)),
    ];
    for (expr, want) in cases {
        match ok(expr) {
            Some(Value::Float64(got)) => assert_eq!(got.to_bits(), want.to_bits(), "{expr}"),
            other => panic!("{expr} gave {other:?}"),
        }
    }
}

#[test]
fn dates_and_times() {
    assert_eq!(ok("EXTRACT(YEAR FROM ts)"), Some(Value::Int32(2024)));
    assert_eq!(
        ok("dt + INTERVAL '1' YEAR"),
        Some(Value::Date(Date::from_ymd(2025, 2, 28).unwrap()))
    );
    assert_eq!(
        ok("ts + INTERVAL '1' MONTH"),
        Some(Value::Timestamp(
            Timestamp::parse("2024-02-29 10:30:00").unwrap()
        ))
    );
    let env = Env {
        zone: TimeZone::parse("+02:00").unwrap(),
        ..Env::default()
    };
    let v = eval_with("EXTRACT(HOUR FROM (ts AT TIME ZONE 'UTC'))", env).unwrap();
    assert_eq!(v, Some(Value::Int32(8)));
    assert_eq!(code("ts AT TIME ZONE 'Nowhere/Land'"), "CQ-RUN-0011");
}

#[test]
fn documents_and_arrays() {
    assert_eq!(ok("doc NAVIGATE name AS TEXT"), text("bolt"));
    assert_eq!(ok("doc NAVIGATE price AS DECIMAL(5, 2)"), dec("1.25"));
    assert_eq!(ok("doc NAVIGATE tags[1] AS TEXT"), text("b"));
    assert_eq!(ok("doc NAVIGATE missing AS TEXT"), None);
    assert_eq!(code("doc NAVIGATE STRICT missing AS TEXT"), "CQ-DOC-0001");
    assert_eq!(code("doc NAVIGATE tags[*] AS TEXT"), "CQ-DOC-0003");
    assert_eq!(code("doc NAVIGATE lines AS TEXT"), "CQ-DOC-0004");
    assert_eq!(
        ok("doc NAVIGATE lines[* WHERE qty > 1].sku AS TEXT"),
        text("y")
    );
    assert_eq!(ok("doc NAVIGATE tags[* WHERE @ = 'c'] AS TEXT"), text("c"));
    assert_eq!(ok("doc HAS none"), Some(Value::Boolean(true)));
    assert_eq!(ok("doc HAS missing"), Some(Value::Boolean(false)));
    assert_eq!(ok("doc NAVIGATE none AS TEXT"), None);
    assert_eq!(ok("arr[1]"), Some(Value::Int32(10)));
    assert_eq!(ok("arr[2]"), None);
    assert_eq!(ok("arr[9]"), None);
    assert_eq!(
        ok("JSON_OBJECT('k': n, 'v': s)"),
        Some(Value::Document(
            Document::parse(r#"{"k":7,"v":"Hello World"}"#).unwrap()
        ))
    );
    assert_eq!(ok("s IS JSON"), Some(Value::Boolean(false)));
}

fn doc(s: &str) -> Option<Value> {
    Some(Value::Document(Document::parse(s).unwrap()))
}

#[test]
fn sql_json_query_functions() {
    // JSON_VALUE: one scalar, as the RETURNING type (TEXT by default); JSON null is NULL.
    assert_eq!(ok("JSON_VALUE(doc, '$.name')"), text("bolt"));
    assert_eq!(
        ok("JSON_VALUE(doc, '$.price' RETURNING DECIMAL(5, 2))"),
        dec("1.25")
    );
    assert_eq!(
        ok("JSON_VALUE(doc, '$.lines[last].qty' RETURNING INT32)"),
        Some(Value::Int32(3))
    );
    assert_eq!(ok("JSON_VALUE(doc, '$.none')"), None);
    assert_eq!(ok("JSON_VALUE(doc, '$.price * 2')"), text("2.5"));
    assert_eq!(
        ok("JSON_VALUE(doc, '$.lines[*] ? (@.qty > $q).sku' PASSING n - 5 AS q)"),
        text("y")
    );
    // Empty results and errors: NULL by default, or as ON EMPTY and ON ERROR say.
    assert_eq!(ok("JSON_VALUE(doc, '$.missing')"), None);
    assert_eq!(
        ok("JSON_VALUE(doc, '$.missing' DEFAULT 'none' ON EMPTY)"),
        text("none")
    );
    assert_eq!(
        code("JSON_VALUE(doc, '$.missing' ERROR ON EMPTY)"),
        "CQ-DOC-0008"
    );
    assert_eq!(ok("JSON_VALUE(doc, '$.tags[*]')"), None);
    assert_eq!(
        code("JSON_VALUE(doc, '$.tags[*]' ERROR ON ERROR)"),
        "CQ-DOC-0003"
    );
    assert_eq!(
        code("JSON_VALUE(doc, '$.lines' ERROR ON ERROR)"),
        "CQ-DOC-0004"
    );
    assert_eq!(
        code("JSON_VALUE(doc, 'strict $.missing' ERROR ON ERROR)"),
        "CQ-DOC-0001"
    );
    assert_eq!(
        ok("JSON_VALUE(doc, 'strict $.missing' DEFAULT 'oops' ON ERROR)"),
        text("oops")
    );
    assert_eq!(
        code("JSON_VALUE(doc, '$.name' RETURNING INT32 ERROR ON ERROR)"),
        "CQ-DOC-0005"
    );
    // A path that doesn't parse is an error whatever ON ERROR says.
    assert_eq!(code("JSON_VALUE(doc, '$.')"), "CQ-JSON-0003");
    // A text context item is read as JSON; NULL gives NULL.
    assert_eq!(
        ok("JSON_VALUE('{\"a\": [1, 2]}', '$.a.size()' RETURNING INT32)"),
        Some(Value::Int32(2))
    );
    assert_eq!(ok("JSON_VALUE(CAST(NULL AS TEXT), '$')"), None);
    // Datetimes: the item methods, a RETURNING datetime type and ISO 8601 text.
    assert_eq!(
        ok(
            "JSON_VALUE('\"2024-01-31 10:30:00\"', '$.timestamp()' RETURNING TIMESTAMP ERROR ON ERROR)"
        ),
        Some(Value::Timestamp(
            Timestamp::parse("2024-01-31 10:30:00").unwrap()
        ))
    );
    assert_eq!(
        ok("JSON_VALUE('\"2024-01-31 10:30:00\"', '$.timestamp()')"),
        text("2024-01-31T10:30:00")
    );
    assert_eq!(
        ok(
            "JSON_VALUE('[1]', '$[0] ? ($d == \"2024-02-29\".date())' PASSING dt AS d RETURNING INT32)"
        ),
        Some(Value::Int32(1))
    );

    // JSON_QUERY: a DOCUMENT by default, with the wrapper deciding on several items (decision 47).
    assert_eq!(
        ok("JSON_QUERY(doc, '$.lines[0]')"),
        doc(r#"{"qty":1,"sku":"x"}"#)
    );
    assert_eq!(ok("JSON_QUERY(doc, '$.name')"), doc(r#""bolt""#));
    assert_eq!(ok("JSON_QUERY(doc, '$.tags[*]')"), None);
    assert_eq!(
        code("JSON_QUERY(doc, '$.tags[*]' ERROR ON ERROR)"),
        "CQ-DOC-0003"
    );
    assert_eq!(
        ok("JSON_QUERY(doc, '$.tags[*]' WITH WRAPPER)"),
        doc(r#"["a","b","c"]"#)
    );
    assert_eq!(
        ok("JSON_QUERY(doc, '$.tags[0]' WITH CONDITIONAL WRAPPER)"),
        doc(r#""a""#)
    );
    assert_eq!(
        ok("JSON_QUERY(doc, '$.tags[0]' WITH UNCONDITIONAL WRAPPER)"),
        doc(r#"["a"]"#)
    );
    assert_eq!(
        ok("JSON_QUERY(doc, '$.tags[0 to 1]' WITH CONDITIONAL WRAPPER)"),
        doc(r#"["a","b"]"#)
    );
    assert_eq!(
        ok("JSON_QUERY(doc, '$.missing' WITH CONDITIONAL WRAPPER)"),
        None
    );
    assert_eq!(
        ok("JSON_QUERY(doc, '$.name' RETURNING TEXT OMIT QUOTES)"),
        text("bolt")
    );
    assert_eq!(
        ok("JSON_QUERY(doc, '$.name' RETURNING TEXT)"),
        text("\"bolt\"")
    );
    assert_eq!(
        ok("JSON_QUERY(doc, '$.missing' EMPTY ARRAY ON EMPTY)"),
        doc("[]")
    );
    assert_eq!(
        ok("JSON_QUERY(doc, 'strict $.missing' EMPTY OBJECT ON ERROR)"),
        doc("{}")
    );
    assert_eq!(
        ok("JSON_QUERY(doc, '$.lines.keyvalue() ? (@.key == \"sku\").value' WITH WRAPPER)"),
        doc(r#"["x","y"]"#)
    );

    // JSON_EXISTS: FALSE on an error by default.
    assert_eq!(
        ok("JSON_EXISTS(doc, '$.tags[2]')"),
        Some(Value::Boolean(true))
    );
    assert_eq!(
        ok("JSON_EXISTS(doc, '$.tags[3]')"),
        Some(Value::Boolean(false))
    );
    assert_eq!(
        ok("JSON_EXISTS(doc, '$.lines ? (@.qty > 2)')"),
        Some(Value::Boolean(true))
    );
    assert_eq!(
        ok("JSON_EXISTS(doc, 'strict $.tags[3]')"),
        Some(Value::Boolean(false))
    );
    assert_eq!(
        ok("JSON_EXISTS(doc, 'strict $.tags[3]' UNKNOWN ON ERROR)"),
        None
    );
    assert_eq!(
        ok("JSON_EXISTS(doc, 'strict $.tags[3]' TRUE ON ERROR)"),
        Some(Value::Boolean(true))
    );
    assert_eq!(
        code("JSON_EXISTS(doc, 'strict $.tags[3]' ERROR ON ERROR)"),
        "CQ-DOC-0002"
    );
    assert_eq!(
        code("JSON_EXISTS(doc, '$.name + 1' ERROR ON ERROR)"),
        "CQ-JSON-0004"
    );
}

#[test]
fn batches_keep_the_selection_vector() {
    // `n + 1` over a batch whose second row is filtered out: the typed loop, aligned with physical rows.
    let types = [Type::Int32];
    let mut b = BatchBuilder::new(&types);
    for v in [1, 2, 3] {
        b.push_values(&[Some(Value::Int32(v))]).unwrap();
    }
    let mut batch: Batch = b.finish();
    batch.select(|r| r != 1);
    let p = std::thread::Builder::new()
        .stack_size(4 << 20)
        .spawn(|| {
            let mut cat = MemoryCatalog::new();
            let mut session = Session::default();
            let src = "CREATE TABLE u (v INT32 PRIMARY KEY);\nSELECT v + 1 FROM u WHERE v > 1";
            let st = bind_script(
                src,
                Dialect::CrossQl1,
                &mut cat,
                &mut session,
                &[],
                &AllowAll,
            )
            .unwrap()
            .pop()
            .unwrap();
            let ir = crossdb_lower::lower(&st, Dialect::CrossQl1).unwrap();
            let (mut cols, mut proj, mut pred) = (vec![], None, None);
            for (_, n) in ir.nodes() {
                match &n.op {
                    Op::Scan { cols: c, .. } => cols = c.clone(),
                    Op::Project { out } => proj = out[0].expr,
                    Op::Filter { pred: p } => pred = Some(*p),
                    _ => {}
                }
            }
            let layout = |c| cols.iter().position(|x| *x == c);
            (
                compile(&ir, proj.unwrap(), &layout).unwrap(),
                compile(&ir, pred.unwrap(), &layout).unwrap(),
            )
        })
        .unwrap()
        .join()
        .unwrap();
    let env = Env::default();
    let mut elements = (*batch.elements).clone();
    let v = p.0.eval_batch(&batch, &env, &mut elements).unwrap();
    assert_eq!(v.len(), 3);
    assert_eq!(v.get(0, &elements).unwrap(), Some(Value::Int32(2)));
    assert_eq!(v.get(2, &elements).unwrap(), Some(Value::Int32(4)));
    assert_eq!(p.1.filter(&batch, &env).unwrap(), vec![2]);
}
