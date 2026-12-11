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
    /// Any other statement: the plan to run.
    Run(Plan),
}

/// Plans `st`, lowered to `ir`. Under [`ScanPolicy::Forbid`], a statement whose plan has a refused full scan is
/// `CQ-PLAN-0001`; `EXPLAIN` never is.
pub fn plan_statement(
    st: &Statement,
    ir: &Ir,
    catalog: &dyn Catalog,
    policy: ScanPolicy,
) -> Result<Planned, PlanError> {
    let p = plan(ir, catalog)?;
    if st.explain.is_some() {
        return Ok(Planned::Explain(p.rows(ir)));
    }
    if policy == ScanPolicy::Forbid
        && let Some(e) = p.refusal()
    {
        return Err(e);
    }
    Ok(Planned::Run(p))
}
