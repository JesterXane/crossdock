//! Values, their SQL comparison, and how results from different engines are compared.

use std::cmp::Ordering;
use std::fmt;

/// A column or expression type in the subset (decision 8). Booleans are never stored or selected: they only appear
/// in `WHERE`, `ON`, `HAVING` and `CASE WHEN`, because engines print them differently (`1` in SQLite, `t` in PostgreSQL).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ty {
    Int,
    Real,
    Text,
}

impl Ty {
    pub const ALL: [Ty; 3] = [Ty::Int, Ty::Real, Ty::Text];

    /// Whether values of the two types may be compared: numbers with numbers, text with text.
    pub fn comparable(self, other: Ty) -> bool {
        self.is_numeric() == other.is_numeric()
    }

    pub fn is_numeric(self) -> bool {
        matches!(self, Ty::Int | Ty::Real)
    }
}

/// One SQL value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// The value as a number, for numeric comparison. `None` for NULL and text.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Real(r) => Some(*r),
            _ => None,
        }
    }

    /// SQL comparison of two non-NULL values: `None` when either is NULL (the comparison is unknown).
    ///
    /// Numbers compare by value whatever their type (`1 = 1.0`), text compares byte by byte (the `C` collation that
    /// every oracle is configured with), and numbers sort before text, as in SQLite. The generator only compares
    /// comparable types, so the last rule never decides a result that PostgreSQL would reject.
    pub fn sql_cmp(&self, other: &Value) -> Option<Ordering> {
        match (self, other) {
            (Value::Null, _) | (_, Value::Null) => None,
            (Value::Int(a), Value::Int(b)) => Some(a.cmp(b)),
            (Value::Text(a), Value::Text(b)) => Some(a.as_bytes().cmp(b.as_bytes())),
            (Value::Text(_), _) => Some(Ordering::Greater),
            (_, Value::Text(_)) => Some(Ordering::Less),
            (a, b) => {
                let (x, y) = (a.as_f64()?, b.as_f64()?);
                x.partial_cmp(&y)
            }
        }
    }

    /// The canonical form used to compare results across engines: numbers by value (so SQLite's `1` and
    /// PostgreSQL's `1.0` for the same `SUM` agree), `-0.0` as `0`, text exactly.
    pub fn canonical(&self) -> Canon {
        match self {
            Value::Null => Canon::Null,
            Value::Int(i) => Canon::Int(*i),
            Value::Real(r) => {
                let r = if *r == 0.0 { 0.0 } else { *r };
                if r.fract() == 0.0 && r.abs() < 9.007_199_254_740_992e15 {
                    Canon::Int(r as i64)
                } else {
                    Canon::Real(r.to_bits())
                }
            }
            Value::Text(s) => Canon::Text(s.clone()),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => f.write_str("NULL"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Real(r) => write!(f, "{r:?}"),
            Value::Text(s) => write!(f, "'{}'", s.replace('\'', "''")),
        }
    }
}

/// A value's canonical form: equal canonical forms are the same result.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Canon {
    Null,
    Int(i64),
    /// The bits of a non-integral `f64`.
    Real(u64),
    Text(String),
}

pub type Row = Vec<Value>;

/// The rows as a sorted list of canonical rows: two results are the same bag of rows when these are equal.
pub fn bag(rows: &[Row]) -> Vec<Vec<Canon>> {
    let mut b: Vec<Vec<Canon>> = rows
        .iter()
        .map(|r| r.iter().map(Value::canonical).collect())
        .collect();
    b.sort();
    b
}

/// Whether two results hold the same rows, ignoring order.
pub fn same_bag(a: &[Row], b: &[Row]) -> bool {
    a.len() == b.len() && bag(a) == bag(b)
}

/// Prints rows one per line, for reports.
pub fn show(rows: &[Row]) -> String {
    if rows.is_empty() {
        return "(no rows)".into();
    }
    rows.iter()
        .map(|r| {
            r.iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_compare_by_value_and_null_is_unknown() {
        assert_eq!(
            Value::Int(1).sql_cmp(&Value::Real(1.0)),
            Some(Ordering::Equal)
        );
        assert_eq!(
            Value::Real(-0.5).sql_cmp(&Value::Int(0)),
            Some(Ordering::Less)
        );
        assert_eq!(Value::Null.sql_cmp(&Value::Int(0)), None);
        assert_eq!(
            Value::Text("B".into()).sql_cmp(&Value::Text("a".into())),
            Some(Ordering::Less),
            "byte order, as the C collation"
        );
    }

    #[test]
    fn bags_ignore_order_and_number_spelling() {
        let a = vec![
            vec![Value::Int(2)],
            vec![Value::Real(1.0)],
            vec![Value::Null],
        ];
        let b = vec![
            vec![Value::Null],
            vec![Value::Int(1)],
            vec![Value::Real(2.0)],
        ];
        assert!(same_bag(&a, &b));
        assert!(!same_bag(&a, &b[..2]));
        assert!(!same_bag(
            &[vec![Value::Real(0.5)]],
            &[vec![Value::Real(0.25)]]
        ));
        assert_eq!(Value::Real(-0.0).canonical(), Value::Int(0).canonical());
    }
}
