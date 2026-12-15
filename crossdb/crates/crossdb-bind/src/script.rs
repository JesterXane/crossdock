//! Binding a whole script: parse it, then bind each statement in order against a [`MemoryCatalog`], applying each
//! schema statement before the next statement is bound and keeping the session between statements.

use crossdb_catalog::MemoryCatalog;
use crossdb_crossql::error::Diagnostic;
use crossdb_crossql::parse::parse;
use crossdb_types::ty::Type;

use crate::auth::{Authorizer, authorize};
use crate::binder::{Session, bind_statement};
use crate::bound::{Kind, Statement};
use crate::error::BindError;

/// The first error of a script: from the parser, or from the binder.
#[derive(Debug, Clone, PartialEq)]
pub enum ScriptError {
    Parse(Diagnostic),
    Bind(BindError),
}

impl ScriptError {
    /// The catalogue code, such as `CQ-NAME-0002`.
    pub fn code(&self) -> &'static str {
        match self {
            ScriptError::Parse(d) => d.code.as_str(),
            ScriptError::Bind(e) => e.code.as_str(),
        }
    }

    pub fn span(&self) -> crossdb_crossql::span::Span {
        match self {
            ScriptError::Parse(d) => d.span,
            ScriptError::Bind(e) => e.span,
        }
    }
}

impl From<BindError> for ScriptError {
    fn from(e: BindError) -> ScriptError {
        ScriptError::Bind(e)
    }
}

/// Parses `src` and binds its statements in order, applying schema statements to `catalog`.
pub fn bind_script(
    src: &str,
    catalog: &mut MemoryCatalog,
    session: &mut Session,
    given: &[(String, Type)],
    auth: &dyn Authorizer,
) -> Result<Vec<Statement>, ScriptError> {
    let script = parse(src);
    if let Some(d) = script.primary() {
        return Err(ScriptError::Parse(d.clone()));
    }
    let mut out = Vec::new();
    for st in &script.statements {
        let bound = bind_statement(src, st, catalog, session, given)?;
        authorize(&bound, auth)?;
        if let Kind::Ddl(ddl) = &bound.kind
            && bound.explain.is_none()
        {
            match crate::apply::apply(catalog, ddl) {
                Ok(()) => {}
                // A table others depend on is refused when the statement runs (`CQ-DDL-0003`, a run error), and
                // nothing changes; the statement itself binds, so later ones bind against the catalog as it was.
                Err(crossdb_catalog::CatalogError::Depended { .. }) => {}
                Err(e) => {
                    return Err(ScriptError::Bind(BindError::new(
                        crate::apply::code_of(&e),
                        bound.span,
                        format!("the catalog refused the change: {e}"),
                    )));
                }
            }
        }
        out.push(bound);
    }
    Ok(out)
}
