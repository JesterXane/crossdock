//! Scalar expressions (DB 37 decision 6): the IR's own expression nodes, with column ids and explicit casts.
//! Subqueries never appear here; they lower to `Apply` (decision 9).

use crate::id::{ColId, ExprId, ParamId};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

/// One expression node. Children are [`ExprId`]s in the same arena.
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    /// A column the expression's node can see: `#3`.
    Col(ColId),
    /// A statement parameter: `$1`, `$name`.
    Param(ParamId),
    /// A constant: `lit(INT32, 42)`, or `null(INT64)` when the value is `None`.
    Lit { ty: Type, value: Option<Value> },
    /// A built-in operator or function. `ty` is the result type: `BOOLEAN` for predicates.
    Call {
        func: Func,
        ty: Type,
        args: Vec<ExprId>,
    },
    /// `cast(e, T)`.
    Cast { arg: ExprId, ty: Type },
    /// `collate(e, "name")`.
    Collate { arg: ExprId, collation: String },
    /// `navigate(e, 'path', lax|strict[, T])`: CrossQL's `NAVIGATE`. Without a type the result is `DOCUMENT`.
    Navigate {
        arg: ExprId,
        path: String,
        strict: bool,
        ty: Option<Type>,
    },
    /// `has(e, 'path')`: CrossQL's `HAS`.
    Has { arg: ExprId, path: String },
}

/// The functions an expression can call.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Func {
    And,
    Or,
    Not,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    IsNull,
    IsNotNull,
    IsDistinct,
    IsNotDistinct,
    Like,
    Similar,
    InList,
    Between,
    IsDescendant,
    IsAncestor,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Neg,
    Concat,
    /// Searched `CASE`: `case<T>(c1, v1, c2, v2, …[, else])`.
    Case,
    Coalesce,
    NullIf,
    Level,
    /// A built-in function from `grammar/functions-1.txt` (DB 36 decision 11): `fn.<name><T>(…)`.
    Named(String),
}

impl Func {
    /// Every function except `Named`, in declaration order.
    pub const BUILT_IN: [Func; 30] = [
        Func::And,
        Func::Or,
        Func::Not,
        Func::Eq,
        Func::Ne,
        Func::Lt,
        Func::Le,
        Func::Gt,
        Func::Ge,
        Func::IsNull,
        Func::IsNotNull,
        Func::IsDistinct,
        Func::IsNotDistinct,
        Func::Like,
        Func::Similar,
        Func::InList,
        Func::Between,
        Func::IsDescendant,
        Func::IsAncestor,
        Func::Add,
        Func::Sub,
        Func::Mul,
        Func::Div,
        Func::Mod,
        Func::Neg,
        Func::Concat,
        Func::Case,
        Func::Coalesce,
        Func::NullIf,
        Func::Level,
    ];

    /// The printed name.
    pub fn name(&self) -> String {
        let s = match self {
            Func::And => "and",
            Func::Or => "or",
            Func::Not => "not",
            Func::Eq => "eq",
            Func::Ne => "ne",
            Func::Lt => "lt",
            Func::Le => "le",
            Func::Gt => "gt",
            Func::Ge => "ge",
            Func::IsNull => "is_null",
            Func::IsNotNull => "is_not_null",
            Func::IsDistinct => "is_distinct",
            Func::IsNotDistinct => "is_not_distinct",
            Func::Like => "like",
            Func::Similar => "similar",
            Func::InList => "in_list",
            Func::Between => "between",
            Func::IsDescendant => "is_descendant",
            Func::IsAncestor => "is_ancestor",
            Func::Add => "add",
            Func::Sub => "sub",
            Func::Mul => "mul",
            Func::Div => "div",
            Func::Mod => "mod",
            Func::Neg => "neg",
            Func::Concat => "concat",
            Func::Case => "case",
            Func::Coalesce => "coalesce",
            Func::NullIf => "nullif",
            Func::Level => "level",
            Func::Named(n) => return format!("fn.{n}"),
        };
        s.to_owned()
    }

    /// The function a printed name means, if any. `fn.` names are any lowercase identifier.
    pub fn from_name(name: &str) -> Option<Func> {
        Some(match name {
            "and" => Func::And,
            "or" => Func::Or,
            "not" => Func::Not,
            "eq" => Func::Eq,
            "ne" => Func::Ne,
            "lt" => Func::Lt,
            "le" => Func::Le,
            "gt" => Func::Gt,
            "ge" => Func::Ge,
            "is_null" => Func::IsNull,
            "is_not_null" => Func::IsNotNull,
            "is_distinct" => Func::IsDistinct,
            "is_not_distinct" => Func::IsNotDistinct,
            "like" => Func::Like,
            "similar" => Func::Similar,
            "in_list" => Func::InList,
            "between" => Func::Between,
            "is_descendant" => Func::IsDescendant,
            "is_ancestor" => Func::IsAncestor,
            "add" => Func::Add,
            "sub" => Func::Sub,
            "mul" => Func::Mul,
            "div" => Func::Div,
            "mod" => Func::Mod,
            "neg" => Func::Neg,
            "concat" => Func::Concat,
            "case" => Func::Case,
            "coalesce" => Func::Coalesce,
            "nullif" => Func::NullIf,
            "level" => Func::Level,
            _ => {
                let rest = name.strip_prefix("fn.")?;
                if rest.is_empty()
                    || !rest.starts_with(|c: char| c.is_ascii_lowercase())
                    || !rest
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
                {
                    return None;
                }
                Func::Named(rest.to_owned())
            }
        })
    }

    /// Whether the result is always `BOOLEAN`, so the text gives no `<T>`.
    pub fn is_predicate(&self) -> bool {
        matches!(
            self,
            Func::And
                | Func::Or
                | Func::Not
                | Func::Eq
                | Func::Ne
                | Func::Lt
                | Func::Le
                | Func::Gt
                | Func::Ge
                | Func::IsNull
                | Func::IsNotNull
                | Func::IsDistinct
                | Func::IsNotDistinct
                | Func::Like
                | Func::Similar
                | Func::InList
                | Func::Between
                | Func::IsDescendant
                | Func::IsAncestor
        )
    }

    /// The allowed argument counts, `(min, max)`; `max` of `None` means any number.
    pub fn arity(&self) -> (usize, Option<usize>) {
        match self {
            Func::Not | Func::IsNull | Func::IsNotNull | Func::Neg | Func::Level => (1, Some(1)),
            Func::Eq
            | Func::Ne
            | Func::Lt
            | Func::Le
            | Func::Gt
            | Func::Ge
            | Func::IsDistinct
            | Func::IsNotDistinct
            | Func::IsDescendant
            | Func::IsAncestor
            | Func::Add
            | Func::Sub
            | Func::Mul
            | Func::Div
            | Func::Mod
            | Func::NullIf => (2, Some(2)),
            Func::Like | Func::Similar => (2, Some(3)),
            Func::Between => (3, Some(3)),
            Func::And | Func::Or | Func::Concat | Func::InList | Func::Case => (2, None),
            Func::Coalesce => (1, None),
            Func::Named(_) => (0, None),
        }
    }
}
