//! JSON Schemas through CrossQL (DB 18 decisions 226 to 230): `CREATE JSON SCHEMA` checked by the catalog's compiler,
//! a column's `JSON SCHEMA '<$id>'` enforced on INSERT and UPDATE, `DROP JSON SCHEMA` refused while a column uses
//! the schema, and `JSON_SCHEMA_VALID`, run through the parser, binder, lowering, planner and executor.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crossdb_bind::Session;
use crossdb_bind::auth::AllowAll;
use crossdb_bind::script::{ScriptError, bind_script};
use crossdb_catalog::{Catalog, MemoryCatalog};
use crossdb_crossql::lex::Dialect;
use crossdb_exec::ExecError;
use crossdb_exec::cancel::CancelToken;
use crossdb_exec::eval::expr::Env;
use crossdb_exec::exec::{Options, execute};
use crossdb_exec::grant::QueryMemory;
use crossdb_exec::jsonschema::CatalogCompiler;
use crossdb_exec::progress::{Progress, QueryStats};
use crossdb_exec::sched::{ThreadWorkers, block_on};
use crossdb_exec::source::{MemTable, MemTables};
use crossdb_exec::spill::SpillDir;
use crossdb_ir::op::QName;
use crossdb_types::value::Value;

type Row = Vec<Option<Value>>;

const ORDER: &str = r#"CREATE JSON SCHEMA '{
  "$id": "urn:acme:order:1",
  "type": "object",
  "required": ["lines"],
  "properties": {"lines": {"type": "array", "minItems": 1, "items": {"$ref": "urn:acme:line:1"}}}
}'"#;
const LINE: &str = r#"CREATE JSON SCHEMA '{
  "$id": "urn:acme:line:1",
  "type": "object",
  "required": ["sku", "qty"],
  "properties": {"sku": {"type": "string", "pattern": "^[A-Z]{3}-[0-9]+$"}, "qty": {"type": "integer", "minimum": 1}}
}'"#;

fn catalog() -> MemoryCatalog {
    MemoryCatalog::new().with_json_schema_compiler(CatalogCompiler::shared())
}

/// Runs a script against `cat`, returning the catalogue code of a refusal.
fn ddl(cat: &mut MemoryCatalog, sql: &str) -> Result<(), String> {
    let mut session = Session::default();
    bind_script(sql, Dialect::CrossQl1, cat, &mut session, &[], &AllowAll)
        .map(|_| ())
        .map_err(|e| match e {
            ScriptError::Bind(b) => b.code.as_str().to_owned(),
            other => format!("{other:?}"),
        })
}

struct Db {
    cat: MemoryCatalog,
    tables: Arc<MemTables>,
}

impl Db {
    fn new(cat: MemoryCatalog) -> Db {
        let tables = Arc::new(MemTables::new());
        for tb in cat.tables() {
            let m = MemTable::for_table(tb, &[]).unwrap();
            let q = QName(tb.name.parts.iter().map(|p| p.text.clone()).collect());
            tables.insert(q, Arc::new(m));
        }
        tables.set_json_schemas(cat.json_schemas().cloned().collect());
        Db { cat, tables }
    }

    fn run(&self, sql: &str) -> Result<(u64, Vec<Row>), ExecError> {
        let mut cat = self.cat.clone();
        let mut session = Session::default();
        let st = bind_script(
            sql,
            Dialect::CrossQl1,
            &mut cat,
            &mut session,
            &[],
            &AllowAll,
        )
        .map_err(|e| ExecError::internal(format!("{e:?}")))?
        .pop()
        .unwrap();
        let ir = crossdb_lower::lower(&st, Dialect::CrossQl1)
            .map_err(|e| ExecError::internal(e.to_string()))?;
        let plan =
            crossdb_opt::plan(&ir, &self.cat).map_err(|e| ExecError::internal(e.to_string()))?;
        let env = Env {
            json_schemas: self.cat.json_schemas().cloned().collect(),
            ..Env::default()
        };
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "crossdb-exec-jsonschema-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let options = Options {
            memory: QueryMemory::fixed(1 << 30),
            spill: SpillDir::new(dir, 1),
            cancel: CancelToken::default(),
            progress: Progress::new(),
            stats: QueryStats::new(),
            forbid_scans: false,
        };
        let mut res = block_on(execute(
            &ir,
            &plan,
            self.tables.as_ref(),
            env,
            &ThreadWorkers(2),
            options,
        ))?;
        let r = res.pop().unwrap();
        Ok((r.affected.unwrap_or(0), r.rows.values()?))
    }
}

fn big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn json_schema_ddl_is_checked_by_the_catalog_and_the_binder() {
    big_stack(|| {
        let mut cat = catalog();
        // A $ref to a schema not registered yet fails the meta-schema compile.
        assert_eq!(ddl(&mut cat, ORDER), Err("CQ-DDL-0006".into()));
        ddl(&mut cat, LINE).unwrap();
        ddl(&mut cat, ORDER).unwrap();
        assert_eq!(cat.json_schemas().count(), 2);
        // The same $id twice; IF NOT EXISTS makes it a no-op.
        assert_eq!(ddl(&mut cat, LINE), Err("CQ-DDL-0007".into()));
        ddl(
            &mut cat,
            &LINE.replace("SCHEMA '", "SCHEMA IF NOT EXISTS '"),
        )
        .unwrap();
        // Not JSON, no absolute $id, a meta-schema failure, a bundled meta-schema's URI.
        for bad in [
            "CREATE JSON SCHEMA 'not json'",
            r#"CREATE JSON SCHEMA '{"type":"object"}'"#,
            r#"CREATE JSON SCHEMA '{"$id":"relative/x","type":"object"}'"#,
            r#"CREATE JSON SCHEMA '{"$id":"urn:x","type":"objekt"}'"#,
            r#"CREATE JSON SCHEMA '{"$id":"https://json-schema.org/draft/2020-12/schema"}'"#,
        ] {
            assert_eq!(ddl(&mut cat, bad), Err("CQ-DDL-0006".into()), "{bad}");
        }
        // A catalog without a compiler refuses every schema.
        assert_eq!(
            ddl(&mut MemoryCatalog::new(), LINE),
            Err("CQ-DDL-0006".into())
        );

        // The column constraint: only on DOCUMENT or JSON, and only naming a registered $id.
        assert_eq!(
            ddl(
                &mut cat,
                "CREATE TABLE t (id INT64 PRIMARY KEY, doc TEXT JSON SCHEMA 'urn:acme:order:1')"
            ),
            Err("CQ-DDL-0009".into())
        );
        assert_eq!(
            ddl(
                &mut cat,
                "CREATE TABLE t (id INT64 PRIMARY KEY, doc DOCUMENT JSON SCHEMA 'urn:nope')"
            ),
            Err("CQ-NAME-0006".into())
        );
        ddl(
            &mut cat,
            "CREATE TABLE orders (id INT64 PRIMARY KEY, doc DOCUMENT NULL JSON SCHEMA 'urn:acme:order:1')",
        )
        .unwrap();
        let t = cat.table(&crossdb_catalog::Name::simple("orders")).unwrap();
        assert_eq!(
            t.columns[1].json_schema.as_deref(),
            Some("urn:acme:order:1")
        );

        // DROP: unknown $id, in use, IF EXISTS, and after the table is gone.
        assert_eq!(
            ddl(&mut cat, "DROP JSON SCHEMA 'urn:nope'"),
            Err("CQ-NAME-0006".into())
        );
        ddl(&mut cat, "DROP JSON SCHEMA IF EXISTS 'urn:nope'").unwrap();
        assert_eq!(
            ddl(&mut cat, "DROP JSON SCHEMA 'urn:acme:order:1'"),
            Err("CQ-DDL-0008".into())
        );
        ddl(&mut cat, "DROP TABLE orders").unwrap();
        ddl(&mut cat, "DROP JSON SCHEMA 'urn:acme:order:1'").unwrap();
        assert_eq!(cat.json_schemas().count(), 1);
    });
}

#[test]
fn a_column_schema_checks_inserts_and_updates() {
    big_stack(|| {
        let mut cat = catalog();
        ddl(&mut cat, LINE).unwrap();
        ddl(&mut cat, ORDER).unwrap();
        ddl(
            &mut cat,
            "CREATE TABLE orders (id INT64 PRIMARY KEY, doc DOCUMENT NULL JSON SCHEMA 'urn:acme:order:1')",
        )
        .unwrap();
        let db = Db::new(cat);
        let good = r#"CAST('{"lines":[{"sku":"ABC-1","qty":2}]}' AS DOCUMENT)"#;
        assert_eq!(
            db.run(&format!("INSERT INTO orders VALUES (1, {good})"))
                .unwrap()
                .0,
            1
        );
        // NULL isn't checked.
        db.run("INSERT INTO orders VALUES (2, NULL)").unwrap();
        // A line with a lower-case SKU fails the pattern reached through the $ref.
        let e = db
            .run(r#"INSERT INTO orders VALUES (3, CAST('{"lines":[{"sku":"abc-1","qty":2}]}' AS DOCUMENT))"#)
            .unwrap_err();
        assert_eq!(e.code, "CQ-DML-0009", "{e}");
        assert!(e.message.contains("pattern"), "{e}");
        let e = db
            .run(r#"UPDATE orders SET doc = CAST('{"lines":[]}' AS DOCUMENT) WHERE id = 1"#)
            .unwrap_err();
        assert_eq!(e.code, "CQ-DML-0009", "{e}");
        assert!(e.message.contains("minItems"), "{e}");
        // Nothing the refused statements touched changed.
        let rows = db.run("SELECT id FROM orders ORDER BY id").unwrap().1;
        assert_eq!(
            rows,
            vec![vec![Some(Value::Int64(1))], vec![Some(Value::Int64(2))]]
        );
        let n = db
            .run(r#"UPDATE orders SET doc = CAST('{"lines":[{"sku":"XYZ-9","qty":1}]}' AS DOCUMENT) WHERE id = 2"#)
            .unwrap()
            .0;
        assert_eq!(n, 1);
    });
}

#[test]
fn json_schema_valid_takes_an_id_or_a_schema_text() {
    big_stack(|| {
        let mut cat = catalog();
        ddl(&mut cat, LINE).unwrap();
        ddl(
            &mut cat,
            "CREATE TABLE d (id INT64 PRIMARY KEY, j JSON NULL)",
        )
        .unwrap();
        let db = Db::new(cat);
        db.run(
            r#"INSERT INTO d VALUES (1, CAST('{"sku":"ABC-1","qty":1}' AS JSON)), (2, CAST('{"sku":"ABC-1","qty":0}' AS JSON)), (3, NULL)"#,
        )
        .unwrap();
        let rows = db
            .run("SELECT id, JSON_SCHEMA_VALID('urn:acme:line:1', j) FROM d ORDER BY id")
            .unwrap()
            .1;
        let b = |v: bool| Some(Value::Boolean(v));
        assert_eq!(
            rows,
            vec![
                vec![Some(Value::Int64(1)), b(true)],
                vec![Some(Value::Int64(2)), b(false)],
                vec![Some(Value::Int64(3)), None],
            ]
        );
        // Inline text, with a $ref to the registered schema.
        let rows = db
            .run(
                r#"SELECT JSON_SCHEMA_VALID('{"type":"array","items":{"$ref":"urn:acme:line:1"}}', CAST('[{"sku":"QQQ-2","qty":3}]' AS DOCUMENT))"#,
            )
            .unwrap()
            .1;
        assert_eq!(rows, vec![vec![b(true)]]);
        let e = db
            .run("SELECT JSON_SCHEMA_VALID('urn:nope', j) FROM d")
            .unwrap_err();
        assert_eq!(e.code, "CQ-DDL-0006", "{e}");
    });
}
