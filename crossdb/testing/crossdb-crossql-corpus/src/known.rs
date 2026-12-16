//! The known list of `check-results` (JAM-1057 decisions 25ct, 25cw and 25cx): live version 1 cases whose
//! construct isn't built yet, each with the ticket that builds it and the outcome it must have until then. A listed
//! case that has any other outcome, including the corpus's own expectation, fails the check, so the list shrinks as
//! each ticket lands.

use crate::outcome::TCase;

/// What a known case must do until its ticket lands.
#[derive(Debug, Clone, Copy)]
pub enum Refusal {
    /// `CQ-EXEC-0006` (`0A000`) with exactly this message (decisions 9 and 25cx).
    Unbuilt(&'static str),
    /// The C ABI's `InvalidArgument` naming this parameter: the ABI binds by number only (decision 25cw).
    NamedParameter(&'static str),
}

/// One case on the known list.
#[derive(Debug, Clone, Copy)]
pub struct Known {
    pub case: &'static str,
    /// The ticket that makes the case pass.
    pub ticket: &'static str,
    pub refusal: Refusal,
}

const GRAPH_WRITE: Refusal =
    Refusal::Unbuilt("not yet supported: a graph write (planned in DB 18)");
const DESCENDANTS: Refusal =
    Refusal::Unbuilt("not yet supported: DESCENDANTS OF (planned in DB 69)");
const ANCESTORS: Refusal = Refusal::Unbuilt("not yet supported: ANCESTORS OF (planned in DB 69)");
const TABLESAMPLE: Refusal = Refusal::Unbuilt("not yet supported: TABLESAMPLE (planned in DB 86)");
const PIVOT: Refusal = Refusal::Unbuilt("not yet supported: PIVOT (planned in DB 86)");
const TRANSACTION: Refusal =
    Refusal::Unbuilt("not yet supported: transaction control (planned in DB 25)");

const fn k(case: &'static str, ticket: &'static str, refusal: Refusal) -> Known {
    Known {
        case,
        ticket,
        refusal,
    }
}

/// The known list, in corpus file order.
pub const KNOWN: &[Known] = &[
    k(
        "expr-missing-parameter-value",
        "C ABI named parameters (not planned)",
        Refusal::NamedParameter("$wanted"),
    ),
    k("gql-insert-set-remove-delete", "DB 18", GRAPH_WRITE),
    k("hierarchy-descendants-step", "DB 69", DESCENDANTS),
    k("hierarchy-ancestors-inclusive", "DB 69", ANCESTORS),
    k("hierarchy-negative-max-depth", "DB 69", DESCENDANTS),
    k(
        "lexical-parameters-named",
        "C ABI named parameters (not planned)",
        Refusal::NamedParameter("$status"),
    ),
    k(
        "match-path-count-parameter",
        "C ABI named parameters (not planned)",
        Refusal::NamedParameter("$k"),
    ),
    k(
        "pipe-if-parameter",
        "C ABI named parameters (not planned)",
        Refusal::NamedParameter("$only_late"),
    ),
    k("pipe-pivot-unpivot", "DB 86", PIVOT),
    k("pipe-tablesample-with", "DB 86", TABLESAMPLE),
    k("query-tablesample", "DB 86", TABLESAMPLE),
    k(
        "txn-set-transaction-and-characteristics",
        "DB 25",
        TRANSACTION,
    ),
    k("txn-already-active", "DB 25", TRANSACTION),
    k("txn-none-active", "DB 25", TRANSACTION),
    k("txn-unknown-savepoint", "DB 25", TRANSACTION),
    k("txn-start-commit", "DB 25", TRANSACTION),
    k("txn-savepoints", "DB 25", TRANSACTION),
    k("txn-read-only", "DB 25", TRANSACTION),
];

/// The known-list entry of `case`, if it has one.
pub fn find(case: &str) -> Option<&'static Known> {
    KNOWN.iter().find(|k| k.case == case)
}

impl Known {
    /// Whether `t` is the refusal this case must give.
    pub fn check(&self, t: &TCase) -> Result<(), String> {
        let ok = t.error.as_ref().is_some_and(|e| match self.refusal {
            Refusal::Unbuilt(m) => {
                e.sqlstate == "0A000"
                    && e.crossql_code.as_deref() == Some("CQ-EXEC-0006")
                    && e.message.as_deref() == Some(m)
            }
            Refusal::NamedParameter(p) => {
                e.code == "InvalidArgument"
                    && e.message
                        .as_deref()
                        .is_some_and(|m| m.contains(&format!("{p} ")) || m.ends_with(p))
            }
        });
        if ok {
            Ok(())
        } else {
            Err(format!(
                "on the known list ({}): expected {:?}, got {}",
                self.ticket,
                self.refusal,
                crate::run::describe(t)
            ))
        }
    }
}
