//! The chassis clock (decisions 6 and 13): monotonic time, wall time and sleeping, from the crossdb-rt runtime the
//! service runs on, so the same code runs on real time ([`crossdb_rt::RealRuntime`]) and on simulated time
//! ([`crossdb_rt::SimRuntime`], which jumps to the next timer instead of waiting).
//!
//! Wall time is the start time plus the runtime's monotonic time since the clock was made: it never goes back, and
//! under the simulator it is fully determined by the seeded start. There are no time zones (the Rust standard
//! library has none, and rule 19 would gate them). Rule 19 covers this code; its review is on ARCH 4m (JAM-1067).

use arch_http::LocalBoxFuture;
use crossdb_rt::Runtime;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Time for services. Object-safe, so handlers can hold `Rc<dyn Clock>`.
pub trait Clock {
    /// Time since the clock was made. Never goes back.
    fn elapsed(&self) -> Duration;
    /// The current wall time.
    fn wall(&self) -> SystemTime;
    /// Completes once `duration` has passed on this clock.
    fn sleep(&self, duration: Duration) -> LocalBoxFuture<'static, ()>;

    /// Whole seconds since the Unix epoch (0 before it).
    fn unix_secs(&self) -> u64 {
        self.wall()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }
}

/// The clock of a crossdb-rt runtime.
pub struct RuntimeClock<R: Runtime> {
    rt: R,
    start_wall: SystemTime,
    start_mono: Duration,
}

impl<R: Runtime> RuntimeClock<R> {
    /// A clock whose wall time is `start` now.
    pub fn new(rt: R, start: SystemTime) -> RuntimeClock<R> {
        let start_mono = rt.now();
        RuntimeClock {
            rt,
            start_wall: start,
            start_mono,
        }
    }
}

impl<R: Runtime> Clock for RuntimeClock<R> {
    fn elapsed(&self) -> Duration {
        self.rt.now().saturating_sub(self.start_mono)
    }

    fn wall(&self) -> SystemTime {
        self.start_wall
            .checked_add(self.elapsed())
            .unwrap_or(self.start_wall)
    }

    fn sleep(&self, duration: Duration) -> LocalBoxFuture<'static, ()> {
        Box::pin(self.rt.sleep(duration))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossdb_rt::{SimConfig, SimRuntime};

    #[test]
    fn simulated_time_jumps_and_wall_time_follows() {
        let start = UNIX_EPOCH + Duration::from_secs(784_111_777);
        let real = std::time::Instant::now();
        let (elapsed, secs) = SimRuntime::run(
            SimConfig {
                seed: 1,
                cores: 1,
                ..Default::default()
            },
            move |rt| async move {
                let clock = RuntimeClock::new(rt, start);
                assert_eq!(clock.unix_secs(), 784_111_777);
                clock.sleep(Duration::from_secs(3600)).await;
                (clock.elapsed(), clock.unix_secs())
            },
        )
        .output
        .unwrap();
        assert!(elapsed >= Duration::from_secs(3600));
        assert!(secs >= 784_111_777 + 3600);
        // An hour of simulated time takes far less than an hour.
        assert!(real.elapsed() < Duration::from_secs(60));
    }

    #[test]
    fn same_seed_same_times() {
        let run = || {
            SimRuntime::run(
                SimConfig {
                    seed: 9,
                    cores: 1,
                    ..Default::default()
                },
                |rt| async move {
                    let clock = RuntimeClock::new(rt, UNIX_EPOCH);
                    clock.sleep(Duration::from_millis(1500)).await;
                    clock.elapsed()
                },
            )
            .output
            .unwrap()
        };
        assert_eq!(run(), run());
    }
}
