//! Cancellation (DB 41 decision 9): one token per query, checked before each morsel and every vector inside long
//! loops (hash build, sort merge). A deadline (rule 10) sets the same token when it passes.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::error::{ExecError, Result};

/// Why a query stops early.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Cancelled,
    Deadline,
}

#[derive(Debug)]
struct Inner {
    cancelled: AtomicBool,
    deadline_hit: AtomicBool,
    deadline: Option<Instant>,
}

/// A query's cancel token. Clones share the token.
#[derive(Clone, Debug)]
pub struct CancelToken(Arc<Inner>);

impl Default for CancelToken {
    fn default() -> CancelToken {
        CancelToken::new(None)
    }
}

impl CancelToken {
    /// A token, cancelled by [`CancelToken::cancel`] or once `deadline` passes.
    pub fn new(deadline: Option<Instant>) -> CancelToken {
        CancelToken(Arc::new(Inner {
            cancelled: AtomicBool::new(false),
            deadline_hit: AtomicBool::new(false),
            deadline,
        }))
    }

    /// Cancels the query: every worker stops at its next check.
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
    }

    /// Why the query must stop, if it must.
    pub fn reason(&self) -> Option<Reason> {
        if self.0.cancelled.load(Ordering::Relaxed) {
            return Some(Reason::Cancelled);
        }
        if self.0.deadline_hit.load(Ordering::Relaxed) {
            return Some(Reason::Deadline);
        }
        if let Some(d) = self.0.deadline
            && Instant::now() >= d
        {
            self.0.deadline_hit.store(true, Ordering::Relaxed);
            return Some(Reason::Deadline);
        }
        None
    }

    pub fn is_cancelled(&self) -> bool {
        self.reason().is_some()
    }

    /// `CQ-EXEC-0001` when the query must stop.
    pub fn check(&self) -> Result<()> {
        match self.reason() {
            None => Ok(()),
            Some(Reason::Cancelled) => Err(ExecError::cancelled("the query was cancelled")),
            Some(Reason::Deadline) => Err(ExecError::cancelled("the query's deadline passed")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn cancel_and_deadline() {
        let t = CancelToken::default();
        assert!(t.check().is_ok());
        let c = t.clone();
        c.cancel();
        assert_eq!(t.check().unwrap_err().code, "CQ-EXEC-0001");
        let d = CancelToken::new(Some(Instant::now() - Duration::from_millis(1)));
        assert_eq!(d.reason(), Some(Reason::Deadline));
        assert!(d.check().unwrap_err().message.contains("deadline"));
    }
}
