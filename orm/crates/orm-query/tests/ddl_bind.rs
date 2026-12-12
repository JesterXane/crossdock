//! `ddl-bind`: the compiled DDL refused by CrossDB, which is a compiler bug (wiki ORM-Schema-Format, "Query
//! checking"). No file the compiler accepts reaches it, so this test alters a compiled model by hand, as a compiler
//! bug would: a boolean default on an integer column, which orm-schema's `bad-default` refuses in a file.
#![forbid(unsafe_code)]

use orm_query::{code, ddl};
use orm_schema::ast::Literal;

const FILE: &str = "format 1

schema s

table t {
  id  uuid   key
  n   int32  default 1
}
";

#[test]
fn a_ddl_refusal_is_ddl_bind_at_the_table() {
    std::thread::Builder::new()
        .stack_size(4 << 20)
        .spawn(|| {
            let schema = orm_schema::read(FILE.as_bytes()).unwrap();
            let mut model = orm_compile::compile(&schema).unwrap();
            assert!(ddl::bind(&schema, &model, false).is_ok());
            model.tables[0].columns[1].default = Some(Literal::Bool(true));
            for qualified in [false, true] {
                let e = ddl::bind(&schema, &model, qualified).unwrap_err();
                assert_eq!(e.code, code::DDL_BIND);
                assert_eq!(e.pos.to_string(), "5:7");
                assert_eq!(e.crossql.as_deref(), Some("CQ-TYPE-0001"));
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
