//! The typed 32-bit ids that IR nodes, expressions, columns and parameters are referred to by (DB 37 decisions 4
//! and 5).

use std::fmt;

/// An operator node in an [`crate::Ir`] arena. Printed `%<n>`, numbered from 1 in canonical order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub(crate) u32);

/// A scalar expression in an [`crate::Ir`] arena.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExprId(pub(crate) u32);

/// A column, unique in its statement. Printed `#<n>`, numbered from 1 in canonical order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ColId(pub(crate) u32);

/// A statement parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ParamId(pub(crate) u32);

impl NodeId {
    /// The arena index.
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

impl ExprId {
    /// The arena index.
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

impl ColId {
    /// The arena index.
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

impl ParamId {
    /// The arena index.
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "%{}", self.0 + 1)
    }
}

impl fmt::Display for ColId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0 + 1)
    }
}

/// A set of columns, kept sorted and without duplicates: keys, functional dependency sides, provenance.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ColSet(Vec<ColId>);

impl ColSet {
    /// The empty set.
    pub fn new() -> ColSet {
        ColSet(Vec::new())
    }

    /// A set from any columns, sorted and deduplicated.
    pub fn from_cols(cols: impl IntoIterator<Item = ColId>) -> ColSet {
        let mut v: Vec<ColId> = cols.into_iter().collect();
        v.sort_unstable();
        v.dedup();
        ColSet(v)
    }

    /// Adds a column.
    pub fn insert(&mut self, c: ColId) {
        if let Err(at) = self.0.binary_search(&c) {
            self.0.insert(at, c);
        }
    }

    /// Whether the set holds `c`.
    pub fn contains(&self, c: ColId) -> bool {
        self.0.binary_search(&c).is_ok()
    }

    /// Whether every column of `self` is in `other`.
    pub fn is_subset(&self, other: &ColSet) -> bool {
        self.0.iter().all(|c| other.contains(*c))
    }

    /// The union.
    pub fn union(&self, other: &ColSet) -> ColSet {
        ColSet::from_cols(self.0.iter().chain(other.0.iter()).copied())
    }

    /// The columns of `self` that are not in `other`.
    pub fn minus(&self, other: &ColSet) -> ColSet {
        ColSet(
            self.0
                .iter()
                .copied()
                .filter(|c| !other.contains(*c))
                .collect(),
        )
    }

    /// The columns of `self` that are also in `other`.
    pub fn intersect(&self, other: &ColSet) -> ColSet {
        ColSet(
            self.0
                .iter()
                .copied()
                .filter(|c| other.contains(*c))
                .collect(),
        )
    }

    /// The columns, ascending.
    pub fn iter(&self) -> impl Iterator<Item = ColId> + '_ {
        self.0.iter().copied()
    }

    /// The number of columns.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the set is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Maps every column through `f`, for renumbering.
    pub fn map(&self, f: impl Fn(ColId) -> ColId) -> ColSet {
        ColSet::from_cols(self.0.iter().map(|c| f(*c)))
    }
}
