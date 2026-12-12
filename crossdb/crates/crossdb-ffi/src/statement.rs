//! Preparing and running a statement, in either language (wiki CrossDB-C-ABI, "Statements").

use std::collections::VecDeque;
use std::sync::Arc;

use crate::abi::{CROSSDB_LANG_COMMAND, CROSSDB_LANG_CROSSQL};
use crate::batch::{BatchData, Pool, build};
use crate::command::{self, Command, Produced};
use crate::crossql::{self, Outcome};
use crate::error::Failure;
use crate::handles::ConnShared;
use crate::value::Param;

/// A prepared statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prepared {
    Command(Command),
    CrossQl(crossql::Prepared),
}

/// The batches of an executed statement, made all at once or, for `generate`, a batch at a time.
pub enum Output {
    Ready(VecDeque<BatchData>),
    Generate { next: u64, rows: u64, batch: u32 },
}

impl Output {
    /// The next batch, or `None` when there are no more.
    pub fn next(&mut self, pool: &Arc<Pool>) -> Result<Option<BatchData>, Failure> {
        match self {
            Output::Ready(q) => Ok(q.pop_front()),
            Output::Generate { next, rows, batch } => {
                if *next >= *rows {
                    return Ok(None);
                }
                let to = (*next + u64::from(*batch)).min(*rows);
                let b = build(
                    &command::generate_columns(),
                    &command::generate_rows(*next, to),
                    Some(pool),
                )?;
                *next = to;
                Ok(Some(b))
            }
        }
    }

    /// Every remaining batch.
    pub fn all(mut self, pool: &Arc<Pool>) -> Result<Vec<Arc<BatchData>>, Failure> {
        let mut out = Vec::new();
        while let Some(b) = self.next(pool)? {
            out.push(Arc::new(b));
        }
        Ok(out)
    }
}

/// Prepares `text` in `language` on a connection.
pub fn prepare(language: u32, text: &str, conn: &ConnShared) -> Result<Prepared, Failure> {
    match language {
        CROSSDB_LANG_COMMAND => Ok(Prepared::Command(command::parse(text)?)),
        CROSSDB_LANG_CROSSQL => {
            let session = conn
                .session
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            let p = conn
                .db
                .shared(|catalog| crossql::prepare(text, catalog, &session))?;
            Ok(Prepared::CrossQl(p))
        }
        other => Err(Failure::invalid(format!(
            "language {other} is not CROSSDB_LANG_CROSSQL (1) or CROSSDB_LANG_COMMAND (2)"
        ))),
    }
}

/// Runs a prepared statement with its parameters, on the calling thread.
pub fn run(p: &Prepared, params: &[Option<Param>], conn: &ConnShared) -> Result<Output, Failure> {
    match p {
        Prepared::Command(c) => {
            let shared = |f: &dyn Fn()| conn.db.shared(|_| f());
            match c.run(params, &shared)? {
                Produced::Nothing => Ok(Output::Ready(VecDeque::new())),
                Produced::Rows(specs, rows) => Ok(Output::Ready(VecDeque::from([build(
                    &specs,
                    &rows,
                    Some(&conn.pool),
                )?]))),
                Produced::Generate { rows, batch } => Ok(Output::Generate {
                    next: 0,
                    rows,
                    batch,
                }),
            }
        }
        Prepared::CrossQl(q) => {
            let outcome = conn.db.shared(|catalog| {
                let mut session = conn.session.lock().unwrap_or_else(|p| p.into_inner());
                crossql::execute(q, catalog, &mut session)
            })?;
            match outcome {
                Outcome::Done => Ok(Output::Ready(VecDeque::new())),
                Outcome::Plan(rows) => Ok(Output::Ready(VecDeque::from([build(
                    &crossql::plan_columns(),
                    &crossql::plan_rows(&rows),
                    Some(&conn.pool),
                )?]))),
            }
        }
    }
}
