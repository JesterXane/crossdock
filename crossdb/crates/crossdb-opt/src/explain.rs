//! Planning one bound statement: `EXPLAIN` returns its rows, and any other statement is checked against the
//! session's scan policy (DB 46 decisions 6, 18 and 28; wiki CrossDB-CrossQL-Reference, "Plans and EXPLAIN").

use crossdb_bind::ScanPolicy;
use crossdb_bind::bound::Statement;
use crossdb_catalog::Catalog;
use crossdb_ir::Ir;

use crate::build::{PlanError, plan};
use crate::plan::Plan;
use crate::rows::PlanRow;

/// What planning a statement gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Planned {
    /// `EXPLAIN statement`: the plan's rows, whatever the scan policy (decision 28).
    Explain(Vec<PlanRow>),
    /// Any other statement, and `EXPLAIN ANALYZE statement` (DB 46b): the plan to run. For `EXPLAIN ANALYZE` the
    /// caller runs it counting each node's rows, and returns `Plan::analyzed_rows` instead of its result.
    Run(Plan),
}

/// Plans `st`, lowered to `ir`. Under [`ScanPolicy::Forbid`], a statement whose plan has a refused full scan is
/// `CQ-PLAN-0001`; `EXPLAIN` never is, but `EXPLAIN ANALYZE` runs the statement and is refused exactly when the
/// statement alone would be (DB 46b decision 3).
pub fn plan_statement(
    st: &Statement,
    ir: &Ir,
    catalog: &dyn Catalog,
    policy: ScanPolicy,
) -> Result<Planned, PlanError> {
    let p = plan(ir, catalog)?;
    if st.explain.as_ref().is_some_and(|e| !e.analyze) {
        return Ok(Planned::Explain(p.rows(ir)));
    }
    if policy == ScanPolicy::Forbid
        && let Some(e) = p.refusal()
    {
        return Err(e);
    }
    Ok(Planned::Run(p))
}
