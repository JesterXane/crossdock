//! CrossDB query: physical planning. DB 46 (JAM-773) built the rule-based **access-path planner**: it takes a
//! statement's logical IR (DB 37) and the catalog, and decides how each table is read (a full scan, an index seek
//! or an index range), which joins become index nested-loop joins, and what `SCAN POLICY FORBID` refuses. DB 42
//! (JAM-769) added the order each node delivers, merge joins, sorted aggregation and index scans. Planned:
//! rewrites, statistics, the cost model and join enumeration (DB 38 to DB 40). Layer: query.
//!
//! - [`plan`]: the physical plan arena, a tree whose nodes point at the IR nodes they implement (decision 17);
//! - [`build`]: the planner, [`build::plan`], and [`build::PlanError`];
//! - [`rows`]: the plan as `crossdb-plan/3` rows and their text form (wiki CrossDB-Plan-Format);
//! - [`explain`]: planning one bound statement: `EXPLAIN` rows, or the scan policy's check;
//! - [`metrics`]: the planning metrics (rule 8).
//!
//! The rules are on the wiki page CrossDB-CrossQL-Reference, "Plans and EXPLAIN".
#![forbid(unsafe_code)]

mod access;
pub mod build;
pub mod docindex;
pub mod explain;
pub mod metrics;
pub mod plan;
pub mod rows;

pub use build::{MAX_PLAN_NODES, PlanError, plan};
pub use build::{OrdCol, Order};
pub use explain::{Planned, plan_statement};
pub use plan::{
    Access, DocSeek, DocValue, Method, Plan, PlanGraph, PlanId, PlanNode, PlanOp, ScanCheck,
};
pub use rows::{
    PlanRow, VERSION, check_version, read_rows, read_rows_version, write_rows, write_rows_version,
};
