//! `arch-telemetry`: the telemetry registration point (ARCH 4, JAM-671 decision 7), in its own crate since ARCH 11
//! (JAM-678 decision 53) so that crates below the chassis, such as arch-resilience, can count without depending on
//! it. `arch-chassis` re-exports it as `arch_chassis::telemetry`.
//!
//! In-process counters and gauges, registered once per service.
//! There is no exporter yet; ARCH 4c (JAM-1066) sends them to OBS once OBS 3 exists.
//!
//! Since ARCH 13 (JAM-680, decision 28) a counter may carry tags, `name` plus `key=value` pairs, and a name may
//! contain `.`, so the resilience pipeline registers the same names and tags as C#'s `System.Diagnostics.Metrics`
//! (wiki ARCH-Resilience-Policy-Format, "Telemetry"). A tagged metric's key in [`Telemetry::snapshot`] is
//! `name{key=value,...}`, its tags in the order given.
#![forbid(unsafe_code)]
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
    /// Registers a counter. Names are 1 to 64 lowercase letters, digits, `-` and `.` ([`valid_metric_name`]),
    /// unique per service.
    pub fn counter(&mut self, name: &str) -> Result<Counter, String> {
        self.counter_with(name, &[])
    }

    /// Registers a counter with tags ([`valid_tag_key`], [`valid_tag_value`]); a name and tag set is registered at
    /// most once.
    pub fn counter_with(&mut self, name: &str, tags: &[(&str, &str)]) -> Result<Counter, String> {
        let key = metric_key(name, tags)?;
        self.check(&key)?;
        let c = Counter::default();
        self.metrics.insert(key, Metric::Counter(c.clone()));
        Ok(c)
    }

    pub fn gauge(&mut self, name: &str) -> Result<Gauge, String> {
        self.gauge_with(name, &[])
    }

    /// Registers a gauge with tags, as [`Telemetry::counter_with`] does a counter (JAM-678 decision 44).
    pub fn gauge_with(&mut self, name: &str, tags: &[(&str, &str)]) -> Result<Gauge, String> {
        let key = metric_key(name, tags)?;
        self.check(&key)?;
        let g = Gauge::default();
        self.metrics.insert(key, Metric::Gauge(g.clone()));
        Ok(g)
    }

    fn check(&self, name: &str) -> Result<(), String> {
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

/// A metric name: 1 to 64 lowercase ASCII letters, digits, `-` and `.`, starting with a letter, with no `.` at the
/// end and no `..`.
pub fn valid_metric_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        && !name.ends_with('.')
        && !name.contains("..")
}

/// A tag key: 1 to 64 lowercase ASCII letters, digits and `-`, starting with a letter.
pub fn valid_tag_key(key: &str) -> bool {
    (1..=64).contains(&key.len())
        && key.as_bytes()[0].is_ascii_lowercase()
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A tag value: 1 to 128 printable ASCII characters other than space, `{`, `}`, `=`, `,` and `"`.
pub fn valid_tag_value(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'{' | b'}' | b'=' | b',' | b'"'))
}

/// The snapshot key of a metric: its name, then `{key=value,...}` when it has tags.
fn metric_key(name: &str, tags: &[(&str, &str)]) -> Result<String, String> {
    if !valid_metric_name(name) {
        return Err(format!(
            "{name:?} is not a metric name: use 1 to 64 lowercase letters, digits, '-' and '.'"
        ));
    }
    if tags.is_empty() {
        return Ok(name.to_string());
    }
    let mut key = format!("{name}{{");
    for (i, (k, v)) in tags.iter().enumerate() {
        if !valid_tag_key(k) {
            return Err(format!(
                "{k:?} is not a tag key: use 1 to 64 lowercase letters, digits and '-'"
            ));
        }
        if !valid_tag_value(v) {
            return Err(format!(
                "{v:?} is not a tag value: use 1 to 128 printable characters, without space, braces, '=', ',' or '\"'"
            ));
        }
        if tags[..i].iter().any(|(e, _)| e == k) {
            return Err(format!("the tag {k} is given twice for {name}"));
        }
        if i > 0 {
            key.push(',');
        }
        key.push_str(&format!("{k}={v}"));
    }
    key.push('}');
    Ok(key)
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

    #[test]
    fn tagged_counters_have_their_own_keys() {
        let mut t = Telemetry::default();
        let a = t
            .counter_with("resilience.calls", &[("dependency", "pim")])
            .unwrap();
        let b = t
            .counter_with(
                "resilience.rejected",
                &[("dependency", "pim"), ("reason", "breaker-open")],
            )
            .unwrap();
        a.inc();
        b.add(2);
        assert_eq!(
            t.snapshot()["resilience.calls{dependency=pim}"],
            MetricValue::Counter(1)
        );
        assert_eq!(
            t.snapshot()["resilience.rejected{dependency=pim,reason=breaker-open}"],
            MetricValue::Counter(2)
        );
        assert!(
            t.counter_with("resilience.calls", &[("dependency", "pim")])
                .is_err()
        );
        assert!(
            t.counter_with("resilience.calls", &[("dependency", "billing")])
                .is_ok()
        );
        assert!(t.counter_with("x", &[("a", "1"), ("a", "2")]).is_err());
        assert!(t.counter_with("x", &[("Bad", "1")]).is_err());
        assert!(t.counter_with("x", &[("a", "has space")]).is_err());
        assert!(t.counter("a..b").is_err() && t.counter("a.").is_err() && t.counter(".a").is_err());
    }
}
