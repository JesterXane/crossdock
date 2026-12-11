//! Logical properties (DB 37 decisions 7, 8 and 16): derived once, when a node is added, from its operator and
//! its inputs' properties.

use crate::id::{ColId, ColSet};
use crate::op::{QName, SortKey};
use std::collections::BTreeSet;

/// Proven row-count bounds, from structure only (decision 8). `max` of `None` is unbounded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Card {
    pub min: u64,
    pub max: Option<u64>,
}

impl Card {
    /// `0..inf`.
    pub const ANY: Card = Card { min: 0, max: None };
    /// `0..0`.
    pub const NONE: Card = Card {
        min: 0,
        max: Some(0),
    };

    /// Exactly `n` rows.
    pub fn exactly(n: u64) -> Card {
        Card {
            min: n,
            max: Some(n),
        }
    }

    /// The bounds with the minimum dropped to 0 (a filter may remove every row).
    pub fn at_most(self) -> Card {
        Card {
            min: 0,
            max: self.max,
        }
    }

    /// The bounds of a product of two inputs.
    pub fn times(self, o: Card) -> Card {
        Card {
            min: self.min.saturating_mul(o.min),
            max: mul_max(self.max, o.max),
        }
    }

    /// The bounds of the sum of two inputs.
    pub fn plus(self, o: Card) -> Card {
        Card {
            min: self.min.saturating_add(o.min),
            max: match (self.max, o.max) {
                (Some(a), Some(b)) => a.checked_add(b),
                _ => None,
            },
        }
    }

    /// The bounds with the maximum lowered to `n`.
    pub fn cap(self, n: u64) -> Card {
        Card {
            min: self.min.min(n),
            max: Some(self.max.map_or(n, |m| m.min(n))),
        }
    }
}

fn mul_max(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(0), _) | (_, Some(0)) => Some(0),
        (Some(a), Some(b)) => a.checked_mul(b),
        _ => None,
    }
}

/// A functional dependency: equal `lhs` values come with equal `rhs` values.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Fd {
    pub lhs: ColSet,
    pub rhs: ColSet,
}

/// A node's logical properties.
#[derive(Clone, Debug, PartialEq)]
pub struct Props {
    /// The columns the node outputs, in order.
    pub outputs: Vec<ColId>,
    /// Minimal keys; `()` (the empty key) means at most one row.
    pub keys: Vec<ColSet>,
    /// Functional dependencies not implied by a key, one per left side.
    pub fds: Vec<Fd>,
    /// The output order the node guarantees.
    pub order: Vec<SortKey>,
    pub card: Card,
    /// Per output column, the base tables it may come from (decision 16). Columns from none are left out.
    pub prov: Vec<(ColId, BTreeSet<QName>)>,
    /// The base tables whose row ids the rows still carry.
    pub rowids: BTreeSet<QName>,
    /// Columns the node's subtree uses but no node in it produces: correlated references, which an enclosing
    /// `Apply` provides.
    pub outer: ColSet,
    /// Output columns proven never null at this node (decision 25). A column's declared nullability holds
    /// where it is defined; outer joins, grouping sets and gap filling can null it above that.
    pub nonnull: ColSet,
}

impl Props {
    /// The output columns as a set.
    pub fn output_set(&self) -> ColSet {
        ColSet::from_cols(self.outputs.iter().copied())
    }

    /// The provenance of one column.
    pub fn prov_of(&self, c: ColId) -> Option<&BTreeSet<QName>> {
        self.prov.iter().find(|p| p.0 == c).map(|p| &p.1)
    }
}

/// The closure of `cols` under `fds` (Armstrong's axioms).
pub fn closure(cols: &ColSet, fds: &[Fd]) -> ColSet {
    let mut c = cols.clone();
    loop {
        let mut grew = false;
        for fd in fds {
            if fd.lhs.is_subset(&c) && !fd.rhs.is_subset(&c) {
                c = c.union(&fd.rhs);
                grew = true;
            }
        }
        if !grew {
            return c;
        }
    }
}

/// Puts keys and dependencies into canonical form over `outputs`:
/// - every key is reduced to a minimal one, keys are deduplicated, and supersets of another key are dropped;
/// - every dependency is restricted to the outputs through the closure over `all_fds`, dependencies implied by a
///   key are dropped, and those with the same left side are merged.
pub fn normalize(outputs: &ColSet, keys: Vec<ColSet>, all_fds: &[Fd]) -> (Vec<ColSet>, Vec<Fd>) {
    // Keys: only those within the outputs, each minimized.
    let mut ks: Vec<ColSet> = Vec::new();
    for k in keys {
        if !k.is_subset(outputs) {
            continue;
        }
        let mut k = k;
        for c in k.clone().iter() {
            let mut without = k.clone();
            without = without.minus(&ColSet::from_cols([c]));
            if closure(&without, all_fds).contains(c) {
                k = without;
            }
        }
        ks.push(k);
    }
    ks.sort();
    ks.dedup();
    let minimal: Vec<ColSet> = ks
        .iter()
        .filter(|k| !ks.iter().any(|o| o != *k && o.is_subset(k)))
        .cloned()
        .collect();

    // Dependencies: every left side within the outputs, with its closure.
    let mut lhss: Vec<ColSet> = all_fds
        .iter()
        .map(|f| f.lhs.clone())
        .filter(|l| l.is_subset(outputs))
        .collect();
    lhss.sort();
    lhss.dedup();
    let mut fds = Vec::new();
    for lhs in lhss {
        if minimal.iter().any(|k| k.is_subset(&lhs)) {
            continue;
        }
        let rhs = closure(&lhs, all_fds).intersect(outputs).minus(&lhs);
        if !rhs.is_empty() {
            fds.push(Fd { lhs, rhs });
        }
    }
    (minimal, fds)
}
