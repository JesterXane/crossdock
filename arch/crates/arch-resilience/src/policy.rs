//! A resilience policy's values (wiki ARCH-Resilience-Policy-Format, "The policy catalog, format 1"). The values
//! come from the generated [`crate::policies`] module; nothing reads the catalog at runtime (decision 13). The
//! catalog's reader, `arch-policy`, has the same shapes with source positions.

/// The bulkhead stage (Resilience4j's SemaphoreBulkhead).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bulkhead {
    pub max_concurrent: u32,
    pub max_wait_ms: u64,
}

/// The breaker's sliding window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Window {
    /// The last N recorded outcomes.
    Count(u32),
    /// The outcomes of the last N seconds, in one-second buckets.
    TimeSeconds(u32),
}

/// The circuit breaker stage (Resilience4j's CircuitBreaker).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Breaker {
    pub window: Window,
    pub minimum_calls: u32,
    /// Percent, 1 to 100.
    pub failure_rate: u32,
    /// Percent, 1 to 100.
    pub slow_call_rate: u32,
    pub slow_call_duration_ms: u64,
    pub open_wait_ms: u64,
    pub half_open_calls: u32,
}

/// The jitter kinds; format 1 has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Jitter {
    /// AWS's full jitter: uniform from 0 to the backoff, both included.
    Full,
}

/// The retry stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    /// Attempts in all, the first included: 2 to 10.
    pub max_attempts: u32,
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
    /// In hundredths: `2` is 200.
    pub multiplier_hundredths: u32,
    pub jitter: Jitter,
}

/// The retry budget (Finagle's RetryBudget, in integer arithmetic).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Percent, 0 to 100.
    pub percent: u32,
    pub min_per_second: u32,
    pub window_seconds: u32,
}

/// One policy. A stage that is `None` is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub name: &'static str,
    pub attempt_timeout_ms: Option<u64>,
    pub bulkhead: Option<Bulkhead>,
    pub breaker: Option<Breaker>,
    pub retry: Option<Retry>,
    pub budget: Option<Budget>,
}

/// The k-th backoff of a call (wiki "Backoff and jitter"): `min(max, floor(initial × m^k / 100^k))`, exact in
/// integers.
pub fn backoff_ms(retry: &Retry, k: u32) -> u64 {
    let max = u128::from(retry.max_backoff_ms);
    let mut num = u128::from(retry.initial_backoff_ms);
    let mut den: u128 = 1;
    for _ in 0..k {
        if num / den >= max {
            return retry.max_backoff_ms;
        }
        num *= u128::from(retry.multiplier_hundredths);
        den *= 100;
    }
    (num / den).min(max) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn retry(initial: u64, max: u64, m: u32) -> Retry {
        Retry {
            max_attempts: 10,
            initial_backoff_ms: initial,
            max_backoff_ms: max,
            multiplier_hundredths: m,
            jitter: Jitter::Full,
        }
    }

    #[test]
    fn backoff_is_exact_and_capped() {
        let r = retry(100, 1_000, 200);
        let got: Vec<u64> = (0..6).map(|k| backoff_ms(&r, k)).collect();
        assert_eq!(got, [100, 200, 400, 800, 1_000, 1_000]);
        // 100 × 1.5^k, floored once at the end: 100, 150, 225, 337 (337.5), 506 (506.25), 759 (759.375).
        let r = retry(100, 10_000, 150);
        let got: Vec<u64> = (0..6).map(|k| backoff_ms(&r, k)).collect();
        assert_eq!(got, [100, 150, 225, 337, 506, 759]);
        // The largest values the catalog allows do not overflow.
        let r = retry(3_600_000, 3_600_000, 1_000);
        assert_eq!(backoff_ms(&r, 9), 3_600_000);
        let r = retry(0, 0, 1_000);
        assert_eq!(backoff_ms(&r, 9), 0);
    }
}
