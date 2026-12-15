//! The SQL/JSON path language (ISO/IEC 9075-2; DB 41 decisions 31 and 41–49): the standard's syntax and item
//! methods only, in lax and strict modes, over DOCUMENT values. The parser, numbers and datetime templates are in
//! `crossdb-jsonpath` (DB 18 decision 283); the evaluator is here.

pub mod eval;
pub use crossdb_jsonpath::{num, template};

/// The path parser, with `like_regex` patterns compiled by the executor's XQuery regex engine.
pub mod parse {
    use std::sync::Arc;

    pub use crossdb_jsonpath::parse::*;

    use crate::error::Result;
    use crate::regex::Regex;

    /// Parses path text, compiling each `like_regex` pattern: a pattern or flag the engine refuses is
    /// `CQ-RUN-0006`.
    pub fn parse(text: &str) -> Result<Path> {
        Ok(parse_with(text, &|pattern, flags| {
            let r = Regex::xquery(pattern, flags)
                .map_err(|e| crossdb_jsonpath::PathError::invalid_regex(e.message))?;
            Ok(Arc::new(r) as Arc<dyn std::any::Any + Send + Sync>)
        })?)
    }

    /// The compiled regex of a `like_regex` predicate parsed by [`parse`].
    pub fn regex(l: &LikeRegex) -> Option<&Regex> {
        l.compiled
            .as_deref()
            .and_then(|c| c.downcast_ref::<Regex>())
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn a_like_regex_the_engine_refuses_refuses_the_path() {
            for text in [
                "$ ? (@ like_regex \"(\")",
                "$ ? (@ like_regex \"a\" flag \"z\")",
            ] {
                let e = super::parse(text).unwrap_err();
                assert_eq!(
                    (e.code, e.sqlstate),
                    ("CQ-RUN-0006", "2201B"),
                    "{text}: {e}"
                );
            }
            assert!(
                super::regex(
                    match &super::parse("$ ? (@ like_regex \"a\")").unwrap().expr {
                        super::Expr::Filter(_, p) => match &**p {
                            super::Pred::LikeRegex(_, l) => l,
                            other => panic!("{other:?}"),
                        },
                        other => panic!("{other:?}"),
                    }
                )
                .is_some()
            );
        }
    }
}
