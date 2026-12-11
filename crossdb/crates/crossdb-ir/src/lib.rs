//! CrossDB query: the unified logical IR for all models (DB 37, JAM-764).
//!
//! Every CrossQL statement lowers into one [`Ir`]: an arena of operator nodes that refer to their inputs, their
//! expressions and their columns by 32-bit ids (decisions 4 and 5). Each node's logical properties (keys,
//! functional dependencies, ordering, proven cardinality bounds and row-id provenance) are derived when it is added
//! (decision 7). The [`text`] module reads and writes the test-only format `crossdb-ir-text/1` (wiki
//! CrossDB-IR-Text-Format). Layer: query.
#![forbid(unsafe_code)]

pub mod expr;
pub mod graph;
pub mod id;
pub mod ir;
pub mod op;
pub mod props;
pub mod text;

pub use expr::{Expr, Func};
pub use id::{ColId, ColSet, ExprId, NodeId, ParamId};
pub use ir::{Column, Ir, IrError, Node, Param};
pub use op::Op;
pub use props::{Card, Fd, Props};
