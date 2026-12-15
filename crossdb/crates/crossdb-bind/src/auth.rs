//! Privileges (user decision 12): the binder lists the privileges a statement needs ([`Statement::privileges`]),
//! and an [`Authorizer`] decides whether the session holds them. A missing privilege is `CQ-AUTH-0001` (`42501`).
//! Until roles and grants exist (DB 103), sessions use [`AllowAll`].

use crossdb_crossql::span::Span;

use crate::bound::{Action, ObjectRef, Privilege, Statement};
use crate::error::{BindError, Code};

/// Decides whether a session may use a privilege.
pub trait Authorizer {
    fn allows(&self, privilege: &Privilege) -> bool;
}

/// Allows everything: the authorizer until DB 103.
#[derive(Debug, Clone, Copy, Default)]
pub struct AllowAll;

impl Authorizer for AllowAll {
    fn allows(&self, _: &Privilege) -> bool {
        true
    }
}

fn action(a: Action) -> &'static str {
    match a {
        Action::Select => "SELECT",
        Action::Insert => "INSERT",
        Action::Update => "UPDATE",
        Action::Delete => "DELETE",
        Action::Truncate => "TRUNCATE",
        Action::References => "REFERENCES",
        Action::Create => "CREATE",
        Action::Alter => "ALTER",
        Action::Drop => "DROP",
    }
}

fn object(o: &ObjectRef) -> String {
    match o {
        ObjectRef::Table(n) => format!("table {n}"),
        ObjectRef::Graph(n) => format!("graph {n}"),
        ObjectRef::Index(n) => format!("index {n}"),
        ObjectRef::Schema(n) if n.is_empty() => "the schema".to_string(),
        ObjectRef::Schema(n) => format!("schema {n}"),
        ObjectRef::JsonSchema(n) if n.is_empty() => "a JSON Schema".to_string(),
        ObjectRef::JsonSchema(n) => format!("JSON Schema '{n}'"),
    }
}

/// Checks every privilege `st` needs: the first one `auth` refuses is `CQ-AUTH-0001`, over the statement.
pub fn authorize(st: &Statement, auth: &dyn Authorizer) -> Result<(), BindError> {
    match st.privileges.iter().find(|p| !auth.allows(p)) {
        None => Ok(()),
        Some(p) => {
            let cols = if p.columns.is_empty() {
                String::new()
            } else {
                format!(" ({})", p.columns.join(", "))
            };
            Err(BindError::new(
                Code::Auth0001,
                span_of(st),
                format!(
                    "the session isn't allowed {}{cols} on {}",
                    action(p.action),
                    object(&p.object)
                ),
            ))
        }
    }
}

fn span_of(st: &Statement) -> Span {
    st.span
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoInsert;

    impl Authorizer for NoInsert {
        fn allows(&self, p: &Privilege) -> bool {
            p.action != Action::Insert
        }
    }

    #[test]
    fn a_refused_privilege_is_auth_0001() {
        let src = "CREATE TABLE t (k BIGINT PRIMARY KEY);\nINSERT INTO t VALUES (1)";
        let mut cat = crossdb_catalog::MemoryCatalog::new();
        let mut session = crate::Session::default();
        let script = crate::script::bind_script(
            src,
            crossdb_crossql::lex::Dialect::CrossQl1,
            &mut cat,
            &mut session,
            &[],
            &AllowAll,
        )
        .expect("the script binds");
        assert_eq!(script.len(), 2);
        let mut cat = crossdb_catalog::MemoryCatalog::new();
        let mut session = crate::Session::default();
        let err = crate::script::bind_script(
            src,
            crossdb_crossql::lex::Dialect::CrossQl1,
            &mut cat,
            &mut session,
            &[],
            &NoInsert,
        )
        .expect_err("INSERT is refused");
        let crate::script::ScriptError::Bind(err) = err else {
            panic!("expected a bind error, got {err:?}");
        };
        assert_eq!(err.code, Code::Auth0001);
        assert!(
            err.message.contains("INSERT (k) on table t"),
            "{}",
            err.message
        );
    }
}
