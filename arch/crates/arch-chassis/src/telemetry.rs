//! The telemetry registration point (decision 7): in-process counters and gauges, registered once per service.
//! There is no exporter yet; ARCH 4c (JAM-1066) sends them to OBS once OBS 3 exists.

use crate::wire::valid_name;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

/// A count that only goes up.
#[derive(Clone, Default)]
pub struct Counter(Rc<Cell<u64>>);

impl Counter {
    pub fn add(&self, n: u64) {
        self.0.set(self.0.get().saturating_add(n));
    }
    pub fn inc(&self) {
        self.add(1);
    }
    pub fn get(&self) -> u64 {
        self.0.get()
    }
}

/// A value that goes up and down.
#[derive(Clone, Default)]
pub struct Gauge(Rc<Cell<i64>>);

impl Gauge {
    pub fn set(&self, v: i64) {
        self.0.set(v);
    }
    pub fn add(&self, d: i64) {
        self.0.set(self.0.get().saturating_add(d));
    }
    pub fn get(&self) -> i64 {
        self.0.get()
    }
}

/// One metric's value in a [`Telemetry::snapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricValue {
    Counter(u64),
    Gauge(i64),
}

enum Metric {
    Counter(Counter),
    Gauge(Gauge),
}

/// Every metric of a service, by name.
#[derive(Default)]
pub struct Telemetry {
    metrics: BTreeMap<String, Metric>,
}

impl Telemetry {
    /// Registers a counter. Names are 1 to 64 lowercase letters, digits and `-`, unique per service.
    pub fn counter(&mut self, name: &str) -> Result<Counter, String> {
        self.check(name)?;
        let c = Counter::default();
        self.metrics.insert(name.into(), Metric::Counter(c.clone()));
        Ok(c)
    }

    pub fn gauge(&mut self, name: &str) -> Result<Gauge, String> {
        self.check(name)?;
        let g = Gauge::default();
        self.metrics.insert(name.into(), Metric::Gauge(g.clone()));
        Ok(g)
    }

    fn check(&self, name: &str) -> Result<(), String> {
        if !valid_name(name) {
            return Err(format!(
                "{name:?} is not a metric name: use 1 to 64 lowercase letters, digits and '-'"
            ));
        }
        if self.metrics.contains_key(name) {
            return Err(format!("the metric {name} is registered twice"));
        }
        Ok(())
    }

    /// Every metric's current value, by name.
    pub fn snapshot(&self) -> BTreeMap<String, MetricValue> {
        self.metrics
            .iter()
            .map(|(n, m)| {
                let v = match m {
                    Metric::Counter(c) => MetricValue::Counter(c.get()),
                    Metric::Gauge(g) => MetricValue::Gauge(g.get()),
                };
                (n.clone(), v)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_and_read() {
        let mut t = Telemetry::default();
        let c = t.counter("requests").unwrap();
        let g = t.gauge("in-flight").unwrap();
        c.inc();
        c.add(2);
        g.add(5);
        g.add(-1);
        assert_eq!(t.snapshot()["requests"], MetricValue::Counter(3));
        assert_eq!(t.snapshot()["in-flight"], MetricValue::Gauge(4));
        assert!(t.counter("requests").is_err());
        assert!(t.gauge("Bad Name").is_err());
    }
}
