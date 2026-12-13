//! The in-process adapter's runtime (ARCH 8, decision 2; wiki ARCH-Contract-IDL-Format, "Location transparency").
//! A generated `<Service>Local` calls the implementation directly, but runs what a remote call runs around it: the
//! cancellation and minimum budget checks, strict mode's call counter, the metadata a remote reader would see, the
//! command key, and in strict mode a cxw round trip of the request and the reply.

use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use crossdb_types::uuid::Uuid;

use crate::call::{CallContext, Clock, check_budget};
use crate::codec::{RecordCodec, decode, encode};
use crate::frame::{Failure, Status};

/// How a generated `<Service>Local` runs (decisions 6, 20 and 21).
#[derive(Clone)]
pub struct LocalOptions {
    /// The clock deadlines are on.
    pub clock: Rc<dyn Clock>,
    /// The minimum remaining budget; 0 by default (decision 20).
    pub min_budget: Duration,
    /// Strict mode: off by default, on in test hosts (decision 21).
    pub strict: bool,
}

impl LocalOptions {
    /// No minimum budget and strict mode off.
    pub fn new(clock: Rc<dyn Clock>) -> LocalOptions {
        LocalOptions {
            clock,
            min_budget: Duration::ZERO,
            strict: false,
        }
    }

    pub fn with_min_budget(mut self, min_budget: Duration) -> LocalOptions {
        self.min_budget = min_budget;
        self
    }

    pub fn with_strict(mut self, strict: bool) -> LocalOptions {
        self.strict = strict;
        self
    }
}

impl fmt::Debug for LocalOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalOptions")
            .field("min_budget", &self.min_budget)
            .field("strict", &self.strict)
            .finish_non_exhaustive()
    }
}

/// What a generated `Local` method runs before it calls the implementation. Returns the callee's context: the
/// caller's deadline and cancellation, the metadata a remote server would read (with `idempotency_key` set from a
/// command's parameter 1), and in strict mode a fresh call count (decision 25).
pub fn enter(
    ctx: &CallContext,
    options: &LocalOptions,
    path: &'static str,
    batch: bool,
    idempotency_key: Option<&Uuid>,
) -> Result<CallContext, Failure> {
    if ctx.cancel().is_cancelled() {
        return Err(Failure::new(Status::CANCELLED, "the call was cancelled"));
    }
    check_budget(ctx, options.clock.now(), options.min_budget)?;
    ctx.count_call(path, batch)?;
    let callee = ctx
        .clone()
        .with_metadata(ctx.metadata().as_sent(idempotency_key));
    Ok(if options.strict || ctx.is_strict() {
        callee.with_strict_scope()
    } else {
        callee.without_strict_scope()
    })
}

/// Strict mode's round trip of a request: written as cxw and read back, so a value the wire would refuse fails here
/// too, with the status a remote call would give (`INVALID_ARGUMENT`).
pub fn strict_request<Q>(codec: &dyn RecordCodec<Q>, request: Q) -> Result<Q, Failure> {
    round_trip(codec, &request, Status::INVALID_ARGUMENT, "the request")
}

/// Strict mode's round trip of a reply (`INTERNAL`, as a reply a remote server can't write).
pub fn strict_reply<R>(codec: &dyn RecordCodec<R>, reply: R) -> Result<R, Failure> {
    round_trip(codec, &reply, Status::INTERNAL, "the reply")
}

fn round_trip<T>(
    codec: &dyn RecordCodec<T>,
    v: &T,
    status: Status,
    what: &str,
) -> Result<T, Failure> {
    let bytes = encode(codec, v).map_err(|e| Failure::new(status, format!("{what}: {e}")))?;
    decode(codec, &bytes).map_err(|e| Failure::new(status, format!("{what}: {e}")))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::meta::Metadata;

    struct Fixed(Cell<Duration>);

    impl Clock for Fixed {
        fn now(&self) -> Duration {
            self.0.get()
        }
    }

    fn options(now_ms: u64) -> LocalOptions {
        LocalOptions::new(Rc::new(Fixed(Cell::new(Duration::from_millis(now_ms)))))
    }

    #[test]
    fn the_minimum_budget_refuses_a_call_with_too_little_time_left() {
        let o = options(1000).with_min_budget(Duration::from_millis(10));
        let ctx = CallContext::new().with_deadline(Duration::from_millis(1005));
        let e = enter(&ctx, &o, "/p.S/m", false, None).unwrap_err();
        assert_eq!(e.status, Status::DEADLINE_EXCEEDED);
        assert!(e.message.contains("5 ms left"), "{}", e.message);
        let ctx = CallContext::new().with_deadline(Duration::from_millis(1010));
        assert!(enter(&ctx, &o, "/p.S/m", false, None).is_ok());
        let late = CallContext::new().with_deadline(Duration::from_millis(999));
        assert_eq!(
            enter(&late, &options(1000), "/p.S/m", false, None)
                .unwrap_err()
                .status,
            Status::DEADLINE_EXCEEDED
        );
        // No deadline: always sent.
        assert!(enter(&CallContext::new(), &o, "/p.S/m", false, None).is_ok());
    }

    #[test]
    fn a_cancelled_call_is_not_made() {
        let ctx = CallContext::new();
        ctx.cancel().fire();
        assert_eq!(
            enter(&ctx, &options(0), "/p.S/m", false, None)
                .unwrap_err()
                .status,
            Status::CANCELLED
        );
    }

    #[test]
    fn strict_mode_counts_calls_per_method_and_allows_batch_methods() {
        let ctx = CallContext::new().with_strict_scope();
        let o = options(0).with_strict(true);
        let callee = enter(&ctx, &o, "/p.S/get", false, None).unwrap();
        let e = enter(&ctx, &o, "/p.S/get", false, None).unwrap_err();
        assert_eq!(e.status, Status::FAILED_PRECONDITION);
        assert_eq!(
            e.message,
            "chatty call: /p.S/get called twice in one call context"
        );
        assert!(enter(&ctx, &o, "/p.S/other", false, None).is_ok());
        for _ in 0..3 {
            assert!(enter(&ctx, &o, "/p.S/get_many", true, None).is_ok());
        }
        // The callee has its own count (decision 25).
        assert!(callee.is_strict());
        assert!(enter(&callee, &o, "/p.S/get", false, None).is_ok());
        // Strict mode off: no count.
        let off = CallContext::new();
        for _ in 0..2 {
            assert!(enter(&off, &options(0), "/p.S/get", false, None).is_ok());
        }
    }

    #[test]
    fn the_callee_sees_what_a_remote_server_would_read() {
        let key = Uuid([7; 16]);
        let ctx = CallContext::new().with_metadata(Metadata {
            actor: Some("ops@example".into()),
            correlation_id: Some("   ".into()),
            idempotency_key: Some(Uuid([1; 16])),
            ..Metadata::default()
        });
        let callee = enter(&ctx, &options(0), "/p.S/put", false, Some(&key)).unwrap();
        let m = callee.metadata();
        assert_eq!(m.actor.as_deref(), Some("ops@example"));
        assert_eq!(m.correlation_id, None);
        assert_eq!(m.idempotency_key, Some(key));
        let query = enter(&ctx, &options(0), "/p.S/get", false, None).unwrap();
        assert_eq!(query.metadata().idempotency_key, None);
    }
}
