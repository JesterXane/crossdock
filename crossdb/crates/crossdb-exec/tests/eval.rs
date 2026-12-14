//! The evaluator on real CrossQL: each case binds `FROM t |> SELECT <expr>`, lowers it to DB 37's IR, compiles the
//! projection and evaluates it on one row of `t`.
#![forbid(unsafe_code)]

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::script::bind_script;
use crossdb_catalog::MemoryCatalog;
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
            let src = format!("{SCHEMA};\nFROM t |> SELECT {expr}");
            let st = bind_script(&src, &mut cat, &mut session, &[], &AllowAll)
                .map_err(|e| format!("{e:?}"))?
                .pop()
                .unwrap();
            let ir = crossdb_lower::lower(&st).map_err(|e| e.to_string())?;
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

/// The scan of [`row`] in IR text (crossdb-ir-text 2), as lowering writes it for `FROM t`.
const IR_SCAN: &str = r#"crossdb-ir-text 2
col #1 "id" INT32 not-null base t.id
col #2 "n" INT32 null base t.n
col #3 "x" INT64 null base t.x
col #4 "d" DECIMAL(10, 2) null base t.d
col #5 "f" FLOAT64 null base t.f
col #6 "s" TEXT null base t.s
col #7 "ci" TEXT null collate "Latin1_General_CI_AS" base t.ci
col #8 "ts" TIMESTAMP null base t.ts
col #9 "dt" DATE null base t.dt
col #10 "doc" DOCUMENT null base t.doc
col #11 "arr" INT32 ARRAY null base t.arr
"#;

/// Evaluates one IR expression on [`row`]: `col` is the result column's declaration after `col #12`, and `expr` the
/// expression in IR text. The SQL/JSON functions are IR functions that CrossQL no longer writes (decision 25b), so
/// their executor kernels are tested from IR text; each case is the IR main's lowering gave for the SQL/JSON call.
fn ir_eval(col: &str, expr: &str) -> Result<Option<Value>, String> {
    let text = format!(
        "{IR_SCAN}col #12 {col}\n%1 = Scan table(t) cols(#1, #2, #3, #4, #5, #6, #7, #8, #9, #10, #11) keys((#1))\n\
         %2 = Project %1 out(#12 := {expr})\nreturn %2\n"
    );
    let ir = crossdb_ir::text::read(&text).map_err(|e| format!("{e:?}"))?;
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
    let p = compile(&ir, e, &|c| cols.iter().position(|x| *x == c)).map_err(|e| e.to_string())?;
    p.eval(&row(), &Env::default())
        .map_err(|e: ExecError| e.code.to_owned() + ": " + &e.message)
}

fn ir_ok(col: &str, expr: &str) -> Option<Value> {
    ir_eval(col, expr).unwrap_or_else(|e| panic!("{expr}: {e}"))
}

fn ir_code(col: &str, expr: &str) -> String {
    let e = ir_eval(col, expr).expect_err(expr);
    e.split(':').next().unwrap().to_owned()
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
    assert_eq!(ok("substring(s, 7, 5)"), text("World"));
    assert_eq!(ok("s || '!'"), text("Hello World!"));
    assert_eq!(ok("s LIKE 'Hello%'"), Some(Value::Boolean(true)));
    assert_eq!(ok("s NOT LIKE 'hello%'"), Some(Value::Boolean(true)));
    assert_eq!(ok("ci = 'mixed'"), Some(Value::Boolean(true)));
    assert_eq!(ok("ci LIKE 'mix%'"), Some(Value::Boolean(true)));
    assert_eq!(ok("trim('xxhiyy', 'xy')"), text("hi"));
    assert_eq!(ok("CHAR_LENGTH(s)"), Some(Value::Int64(11)));
    assert_eq!(ok("position('World', s)"), Some(Value::Int64(7)));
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
}

#[test]
fn dates_and_times() {
    assert_eq!(ok("date_part('year', ts)"), Some(Value::Int32(2024)));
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
    let v = eval_with("date_part('hour', ts AT TIME ZONE 'UTC')", env).unwrap();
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
        ir_ok(
            "\"\" DOCUMENT null",
            "json_object<DOCUMENT>(lit(TEXT, 'k'), #2, lit(TEXT, 'v'), #6, null_on_null)"
        ),
        Some(Value::Document(
            Document::parse(r#"{"k":7,"v":"Hello World"}"#).unwrap()
        ))
    );
    assert_eq!(
        ir_ok("\"\" BOOLEAN not-null", "is_json(#6, value)"),
        Some(Value::Boolean(false))
    );
    // CrossQL builds documents from record and array literals (decision 25ar); a repeated key is an error
    // (decision 25at).
    assert_eq!(ok("CAST([n, n + 1] AS DOCUMENT)"), doc("[7,8]"));
    assert_eq!(code("CAST({k: n, k: s} AS DOCUMENT)"), "CQ-JSON-0001");
    assert_eq!(
        code("CAST('{\"a\": 1, \"a\": 2}' AS DOCUMENT)"),
        "CQ-JSON-0001"
    );
    assert_eq!(code("document('{\"a\": 1, \"a\": 2}')"), "CQ-JSON-0001");
    assert_eq!(code("document('{\"a\": ')"), "CQ-JSON-0002");
    assert_eq!(
        ok("CAST({k: n, v: s} AS DOCUMENT)"),
        Some(Value::Document(
            Document::parse(r#"{"k":7,"v":"Hello World"}"#).unwrap()
        ))
    );
}

fn doc(s: &str) -> Option<Value> {
    Some(Value::Document(Document::parse(s).unwrap()))
}

#[test]
fn sql_json_query_functions() {
    // JSON_VALUE: one scalar, as the RETURNING type (TEXT by default); JSON null is NULL.
    assert_eq!(
        ir_ok(
            "\"\" TEXT null",
            "json_value<TEXT>(#10, lit(TEXT, '$.name'))"
        ),
        text("bolt")
    );
    assert_eq!(
        ir_ok(
            "\"\" DECIMAL(5, 2) null",
            "json_value<DECIMAL(5, 2)>(#10, lit(TEXT, '$.price'))"
        ),
        dec("1.25")
    );
    assert_eq!(
        ir_ok(
            "\"\" INT32 null",
            "json_value<INT32>(#10, lit(TEXT, '$.lines[last].qty'))"
        ),
        Some(Value::Int32(3))
    );
    assert_eq!(
        ir_ok(
            "\"\" TEXT null",
            "json_value<TEXT>(#10, lit(TEXT, '$.none'))"
        ),
        None
    );
    assert_eq!(
        ir_ok(
            "\"\" TEXT null",
            "json_value<TEXT>(#10, lit(TEXT, '$.price * 2'))"
        ),
        text("2.5")
    );
    assert_eq!(
        ir_ok(
            "\"\" TEXT null",
            "json_value<TEXT>(#10, lit(TEXT, '$.lines[*] ? (@.qty > $q).sku'), passing('q', sub<INT32>(#2, lit(INT32, 5))))"
        ),
        text("y")
    );
    // Empty results and errors: NULL by default, or as ON EMPTY and ON ERROR say.
    assert_eq!(
        ir_ok(
            "\"\" TEXT null",
            "json_value<TEXT>(#10, lit(TEXT, '$.missing'))"
        ),
        None
    );
    assert_eq!(
        ir_ok(
            "\"\" TEXT null",
            "json_value<TEXT>(#10, lit(TEXT, '$.missing'), on_empty(default, lit(TEXT, 'none')))"
        ),
        text("none")
    );
    assert_eq!(
        ir_code(
            "\"\" TEXT null",
            "json_value<TEXT>(#10, lit(TEXT, '$.missing'), on_empty(error))"
        ),
        "CQ-DOC-0008"
    );
    assert_eq!(
        ir_ok(
            "\"\" TEXT null",
            "json_value<TEXT>(#10, lit(TEXT, '$.tags[*]'))"
        ),
        None
    );
    assert_eq!(
        ir_code(
            "\"\" TEXT null",
            "json_value<TEXT>(#10, lit(TEXT, '$.tags[*]'), on_error(error))"
        ),
        "CQ-DOC-0003"
    );
    assert_eq!(
        ir_code(
            "\"\" TEXT null",
            "json_value<TEXT>(#10, lit(TEXT, '$.lines'), on_error(error))"
        ),
        "CQ-DOC-0004"
    );
    assert_eq!(
        ir_code(
            "\"\" TEXT null",
            "json_value<TEXT>(#10, lit(TEXT, 'strict $.missing'), on_error(error))"
        ),
        "CQ-DOC-0001"
    );
    assert_eq!(
        ir_ok(
            "\"\" TEXT null",
            "json_value<TEXT>(#10, lit(TEXT, 'strict $.missing'), on_error(default, lit(TEXT, 'oops')))"
        ),
        text("oops")
    );
    assert_eq!(
        ir_code(
            "\"\" INT32 null",
            "json_value<INT32>(#10, lit(TEXT, '$.name'), on_error(error))"
        ),
        "CQ-DOC-0005"
    );
    // A path that doesn't parse is an error whatever ON ERROR says.
    assert_eq!(
        ir_code("\"\" TEXT null", "json_value<TEXT>(#10, lit(TEXT, '$.'))"),
        "CQ-JSON-0003"
    );
    // A text context item is read as JSON; NULL gives NULL.
    assert_eq!(
        ir_ok(
            "\"\" INT32 not-null",
            "json_value<INT32>(lit(TEXT, '{\"a\": [1, 2]}'), lit(TEXT, '$.a.size()'))"
        ),
        Some(Value::Int32(2))
    );
    assert_eq!(
        ir_ok(
            "\"\" TEXT null",
            "json_value<TEXT>(cast(null(TEXT), TEXT), lit(TEXT, '$'))"
        ),
        None
    );
    // Datetimes: the item methods, a RETURNING datetime type and ISO 8601 text.
    assert_eq!(
        ir_ok(
            "\"\" TIMESTAMP not-null",
            "json_value<TIMESTAMP>(lit(TEXT, '\"2024-01-31 10:30:00\"'), lit(TEXT, '$.timestamp()'), on_error(error))"
        ),
        Some(Value::Timestamp(
            Timestamp::parse("2024-01-31 10:30:00").unwrap()
        ))
    );
    assert_eq!(
        ir_ok(
            "\"\" TEXT not-null",
            "json_value<TEXT>(lit(TEXT, '\"2024-01-31 10:30:00\"'), lit(TEXT, '$.timestamp()'))"
        ),
        text("2024-01-31T10:30:00")
    );
    assert_eq!(
        ir_ok(
            "\"\" INT32 null",
            "json_value<INT32>(lit(TEXT, '[1]'), lit(TEXT, '$[0] ? ($d == \"2024-02-29\".date())'), passing('d', #9))"
        ),
        Some(Value::Int32(1))
    );

    // JSON_QUERY: a DOCUMENT by default, with the wrapper deciding on several items (decision 47).
    assert_eq!(
        ir_ok(
            "\"\" DOCUMENT null",
            "json_query<DOCUMENT>(#10, lit(TEXT, '$.lines[0]'))"
        ),
        doc(r#"{"qty":1,"sku":"x"}"#)
    );
    assert_eq!(
        ir_ok(
            "\"\" DOCUMENT null",
            "json_query<DOCUMENT>(#10, lit(TEXT, '$.name'))"
        ),
        doc(r#""bolt""#)
    );
    assert_eq!(
        ir_ok(
            "\"\" DOCUMENT null",
            "json_query<DOCUMENT>(#10, lit(TEXT, '$.tags[*]'))"
        ),
        None
    );
    assert_eq!(
        ir_code(
            "\"\" DOCUMENT null",
            "json_query<DOCUMENT>(#10, lit(TEXT, '$.tags[*]'), on_error(error))"
        ),
        "CQ-DOC-0003"
    );
    assert_eq!(
        ir_ok(
            "\"\" DOCUMENT null",
            "json_query<DOCUMENT>(#10, lit(TEXT, '$.tags[*]'), wrapper(unconditional))"
        ),
        doc(r#"["a","b","c"]"#)
    );
    assert_eq!(
        ir_ok(
            "\"\" DOCUMENT null",
            "json_query<DOCUMENT>(#10, lit(TEXT, '$.tags[0]'), wrapper(conditional))"
        ),
        doc(r#""a""#)
    );
    assert_eq!(
        ir_ok(
            "\"\" DOCUMENT null",
            "json_query<DOCUMENT>(#10, lit(TEXT, '$.tags[0]'), wrapper(unconditional))"
        ),
        doc(r#"["a"]"#)
    );
    assert_eq!(
        ir_ok(
            "\"\" DOCUMENT null",
            "json_query<DOCUMENT>(#10, lit(TEXT, '$.tags[0 to 1]'), wrapper(conditional))"
        ),
        doc(r#"["a","b"]"#)
    );
    assert_eq!(
        ir_ok(
            "\"\" DOCUMENT null",
            "json_query<DOCUMENT>(#10, lit(TEXT, '$.missing'), wrapper(conditional))"
        ),
        None
    );
    assert_eq!(
        ir_ok(
            "\"\" TEXT null",
            "json_query<TEXT>(#10, lit(TEXT, '$.name'), quotes(omit))"
        ),
        text("bolt")
    );
    assert_eq!(
        ir_ok(
            "\"\" TEXT null",
            "json_query<TEXT>(#10, lit(TEXT, '$.name'))"
        ),
        text("\"bolt\"")
    );
    assert_eq!(
        ir_ok(
            "\"\" DOCUMENT null",
            "json_query<DOCUMENT>(#10, lit(TEXT, '$.missing'), on_empty(empty_array))"
        ),
        doc("[]")
    );
    assert_eq!(
        ir_ok(
            "\"\" DOCUMENT null",
            "json_query<DOCUMENT>(#10, lit(TEXT, 'strict $.missing'), on_error(empty_object))"
        ),
        doc("{}")
    );
    assert_eq!(
        ir_ok(
            "\"\" DOCUMENT null",
            "json_query<DOCUMENT>(#10, lit(TEXT, '$.lines.keyvalue() ? (@.key == \"sku\").value'), wrapper(unconditional))"
        ),
        doc(r#"["x","y"]"#)
    );

    // JSON_EXISTS: FALSE on an error by default.
    assert_eq!(
        ir_ok(
            "\"\" BOOLEAN null",
            "json_exists(#10, lit(TEXT, '$.tags[2]'))"
        ),
        Some(Value::Boolean(true))
    );
    assert_eq!(
        ir_ok(
            "\"\" BOOLEAN null",
            "json_exists(#10, lit(TEXT, '$.tags[3]'))"
        ),
        Some(Value::Boolean(false))
    );
    assert_eq!(
        ir_ok(
            "\"\" BOOLEAN null",
            "json_exists(#10, lit(TEXT, '$.lines ? (@.qty > 2)'))"
        ),
        Some(Value::Boolean(true))
    );
    assert_eq!(
        ir_ok(
            "\"\" BOOLEAN null",
            "json_exists(#10, lit(TEXT, 'strict $.tags[3]'))"
        ),
        Some(Value::Boolean(false))
    );
    assert_eq!(
        ir_ok(
            "\"\" BOOLEAN null",
            "json_exists(#10, lit(TEXT, 'strict $.tags[3]'), on_error(unknown))"
        ),
        None
    );
    assert_eq!(
        ir_ok(
            "\"\" BOOLEAN null",
            "json_exists(#10, lit(TEXT, 'strict $.tags[3]'), on_error(true))"
        ),
        Some(Value::Boolean(true))
    );
    assert_eq!(
        ir_code(
            "\"\" BOOLEAN null",
            "json_exists(#10, lit(TEXT, 'strict $.tags[3]'), on_error(error))"
        ),
        "CQ-DOC-0002"
    );
    assert_eq!(
        ir_code(
            "\"\" BOOLEAN null",
            "json_exists(#10, lit(TEXT, '$.name + 1'), on_error(error))"
        ),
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
            let src =
                "CREATE TABLE u (v INT32 PRIMARY KEY);\nFROM u |> WHERE v > 1 |> SELECT v + 1";
            let st = bind_script(src, &mut cat, &mut session, &[], &AllowAll)
                .unwrap()
                .pop()
                .unwrap();
            let ir = crossdb_lower::lower(&st).unwrap();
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
