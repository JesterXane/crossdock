//! Constructs that bind but can't run yet (JAM-1057 decisions 9, 25ch and 25ck): before a statement runs, the C ABI
//! asks [`first_unbuilt`] for the first one, by position in the text, and refuses it with `CQ-EXEC-0006`, "not yet
//! supported: <construct> (planned in DB N)", at its span. Plain `EXPLAIN` never asks, so any plan can be read.

use crossdb_crossql::span::Span;

use crate::bound::{RelOp, Statement};

/// A construct the executor can't run yet, the ticket that builds it and where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unbuilt {
    pub construct: &'static str,
    /// The planned ticket, as `DB N`: DB 18 is JAM-745, DB 69 JAM-796 and DB 86 JAM-813.
    pub planned: &'static str,
    pub span: Span,
}

impl Unbuilt {
    /// The refusal's message.
    pub fn message(&self) -> String {
        format!(
            "not yet supported: {} (planned in {})",
            self.construct, self.planned
        )
    }
}

const DB18: &str = "DB 18";
const DB69: &str = "DB 69";
const DB86: &str = "DB 86";

/// The construct `op` is, and its planned ticket, if the executor can't run it yet.
fn unbuilt(op: &RelOp) -> Option<(&'static str, &'static str)> {
    Some(match op {
        RelOp::NodeScan { .. } => ("the graph step MATCH", DB18),
        RelOp::Expand { .. } => ("the graph step FOLLOW", DB18),
        RelOp::PathSearch { .. } => ("the graph step REACH", DB18),
        RelOp::GraphWrite { .. } => ("a graph write", DB18),
        RelOp::Hierarchy {
            ancestors: true, ..
        } => ("ANCESTORS OF", DB69),
        RelOp::Hierarchy { .. } => ("DESCENDANTS OF", DB69),
        RelOp::Pivot { .. } => ("PIVOT", DB86),
        RelOp::Unpivot { .. } => ("UNPIVOT", DB86),
        RelOp::Sample { .. } => ("TABLESAMPLE", DB86),
        RelOp::MatchRecognize(d) if d.seek == Some(true) => ("SEEK in MATCH_RECOGNIZE", DB86),
        RelOp::MatchRecognize(d) if d.seek == Some(false) => ("INITIAL in MATCH_RECOGNIZE", DB86),
        _ => return None,
    })
}

/// The first construct of `st`, by position in the text, that the executor can't run yet.
pub fn first_unbuilt(st: &Statement) -> Option<Unbuilt> {
    st.tree
        .rels
        .iter()
        .filter_map(|r| {
            unbuilt(&r.op).map(|(construct, planned)| Unbuilt {
                construct,
                planned,
                span: r.span,
            })
        })
        .min_by_key(|u| (u.span.start, u.span.end))
}
