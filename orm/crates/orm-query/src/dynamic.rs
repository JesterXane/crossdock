//! The typed builder for dynamic queries (decisions 11 and 24). Built in a later step of this ticket.

/// A comparison a filter applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    IsNull,
    IsNotNull,
}

/// A sort direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Asc,
    Desc,
}

/// A dynamic query being built.
#[derive(Debug, Clone)]
pub struct Dynamic;
