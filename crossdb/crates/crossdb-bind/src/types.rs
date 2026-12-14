//! The binder's type rules (wiki: CrossDB-CrossQL-Reference, "Types and conversions"):
//!
//! - [`literal`]: the type of a numeric literal with no cast, PostgreSQL's rule (user decision 22).
//! - [`common`]: the common type of two operands (comparisons, set operations, `CASE`, `COALESCE`, `IN`). Implicit
//!   conversions stay within a type family. Numbers follow DuckDB's implicit casts (user decision 14), extended to
//!   128- and 256-bit integers and to `FLOAT16`, `FLOAT128` and `FLOAT256`.
//! - [`arithmetic`]: the result of `+ - * / %`; `DECIMAL` precision and scale follow SQL Server's rules with the
//!   38-digit cap (user decision 15).
//! - [`assignable`] and [`castable`]: what an `INSERT`, `UPDATE` or `CAST` may convert.
//!
//! An expression whose type comes from its context (an untyped string literal, `NULL`, or a parameter with no given
//! type) has [`Ty::Unknown`] until the context gives it one, as PostgreSQL's `unknown` placeholder type.

use crossdb_types::ty::Type;

/// An expression's type: known, or still to be taken from its context.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Ty {
    Known(Type),
    Unknown,
}

impl Ty {
    pub fn known(&self) -> Option<&Type> {
        match self {
            Ty::Known(t) => Some(t),
            Ty::Unknown => None,
        }
    }

    /// The type a result column gets: an unknown becomes `TEXT`, as PostgreSQL resolves `unknown` outputs.
    pub fn resolved(&self) -> Type {
        self.known().cloned().unwrap_or(Type::Text)
    }

    pub fn name(&self) -> String {
        match self {
            Ty::Known(t) => t.name(),
            Ty::Unknown => "unknown".into(),
        }
    }
}

/// A type family: implicit conversions stay within one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
    Boolean,
    Numeric,
    Text,
    Binary,
    Datetime,
    Time,
    IntervalYm,
    IntervalDs,
    Uuid,
    Json,
    Document,
    Hierarchy,
    Node,
    Edge,
    Path,
    Array,
    Multiset,
    Row,
    Record,
    Any,
}

pub fn family(t: &Type) -> Family {
    use Type::*;
    match t {
        Boolean => Family::Boolean,
        Int8
        | Int16
        | Int32
        | Int64
        | Int128
        | Int256
        | UInt8
        | UInt16
        | UInt32
        | UInt64
        | UInt128
        | UInt256
        | Decimal { .. }
        | Float16
        | Float32
        | Float64
        | Float128
        | Float256 => Family::Numeric,
        Text => Family::Text,
        Binary => Family::Binary,
        Date | Timestamp | TimestampTz => Family::Datetime,
        Time | TimeTz => Family::Time,
        IntervalYm => Family::IntervalYm,
        IntervalDs => Family::IntervalDs,
        Uuid => Family::Uuid,
        Json => Family::Json,
        Document => Family::Document,
        Hierarchy => Family::Hierarchy,
        Node => Family::Node,
        Edge => Family::Edge,
        Path => Family::Path,
        Array(_) => Family::Array,
        Multiset(_) => Family::Multiset,
        Row(_) => Family::Row,
        Record => Family::Record,
        Any => Family::Any,
    }
}

/// `(signed, bits)` for an integer type.
pub fn integer(t: &Type) -> Option<(bool, u16)> {
    use Type::*;
    Some(match t {
        Int8 => (true, 8),
        Int16 => (true, 16),
        Int32 => (true, 32),
        Int64 => (true, 64),
        Int128 => (true, 128),
        Int256 => (true, 256),
        UInt8 => (false, 8),
        UInt16 => (false, 16),
        UInt32 => (false, 32),
        UInt64 => (false, 64),
        UInt128 => (false, 128),
        UInt256 => (false, 256),
        _ => return None,
    })
}

fn integer_type(signed: bool, bits: u16) -> Option<Type> {
    use Type::*;
    Some(match (signed, bits) {
        (true, 8) => Int8,
        (true, 16) => Int16,
        (true, 32) => Int32,
        (true, 64) => Int64,
        (true, 128) => Int128,
        (true, 256) => Int256,
        (false, 8) => UInt8,
        (false, 16) => UInt16,
        (false, 32) => UInt32,
        (false, 64) => UInt64,
        (false, 128) => UInt128,
        (false, 256) => UInt256,
        _ => return None,
    })
}

/// The bits of a float type.
pub fn float(t: &Type) -> Option<u16> {
    use Type::*;
    Some(match t {
        Float16 => 16,
        Float32 => 32,
        Float64 => 64,
        Float128 => 128,
        Float256 => 256,
        _ => return None,
    })
}

fn float_type(bits: u16) -> Type {
    match bits {
        16 => Type::Float16,
        32 => Type::Float32,
        64 => Type::Float64,
        128 => Type::Float128,
        _ => Type::Float256,
    }
}

pub fn is_numeric(t: &Type) -> bool {
    family(t) == Family::Numeric
}

/// The `DECIMAL(p, 0)` that holds every value of an integer type: p is the number of decimal digits of its largest
/// magnitude. `None` when that is more than 38 digits (`INT128`, `UINT128` and the 256-bit types).
pub fn integer_as_decimal(t: &Type) -> Option<(u8, u8)> {
    let (_, bits) = integer(t)?;
    let digits = match bits {
        8 => 3,
        16 => 5,
        32 => 10,
        64 => match t {
            Type::Int64 => 19,
            _ => 20,
        },
        _ => return None,
    };
    Some((digits, 0))
}

/// `(precision, scale)` of an exact numeric: a `DECIMAL`, or an integer through [`integer_as_decimal`].
fn exact(t: &Type) -> Option<(u8, u8)> {
    match t {
        Type::Decimal { precision, scale } => Some((*precision, *scale)),
        _ => integer_as_decimal(t),
    }
}

fn decimal(p: u32, s: u32) -> Type {
    Type::Decimal {
        precision: p as u8,
        scale: s as u8,
    }
}

/// The common numeric type of two numeric types (DuckDB's implicit casts, extended):
/// - two signed or two unsigned integers: the wider;
/// - a signed and an unsigned integer: the narrowest signed integer wider than the unsigned one and at least as wide
///   as the signed one; `FLOAT64` when there is none (a `UINT256` with a signed integer), as DuckDB falls back to
///   `DOUBLE`;
/// - integers and decimals: the integer as [`integer_as_decimal`], then the decimal that holds both (the larger
///   scale and the larger integral part); `FLOAT64` when that needs more than 38 digits;
/// - with a float: the wider float, and at least `FLOAT32` when the other operand is exact (DuckDB has no 16-bit
///   float).
pub fn common_numeric(a: &Type, b: &Type) -> Option<Type> {
    if !is_numeric(a) || !is_numeric(b) {
        return None;
    }
    if a == b {
        return Some(a.clone());
    }
    match (float(a), float(b)) {
        (Some(x), Some(y)) => return Some(float_type(x.max(y))),
        (Some(x), None) | (None, Some(x)) => return Some(float_type(x.max(32))),
        (None, None) => {}
    }
    if let (Some((sa, ba)), Some((sb, bb))) = (integer(a), integer(b)) {
        if sa == sb {
            return integer_type(sa, ba.max(bb));
        }
        let (signed_bits, unsigned_bits) = if sa { (ba, bb) } else { (bb, ba) };
        let bits = (unsigned_bits * 2).max(signed_bits);
        return Some(integer_type(true, bits).unwrap_or(Type::Float64));
    }
    match (exact(a), exact(b)) {
        (Some((p1, s1)), Some((p2, s2))) => {
            let s = u32::from(s1.max(s2));
            let int = u32::from((p1 - s1).max(p2 - s2));
            if int + s > 38 {
                Some(Type::Float64)
            } else {
                Some(decimal(int + s, s))
            }
        }
        _ => Some(Type::Float64),
    }
}

/// The common type of two known types, for a comparison, a set operation or one of `CASE`'s results; `None` when
/// they are in different families or can't be unified.
pub fn common(a: &Type, b: &Type) -> Option<Type> {
    if a == b {
        return Some(a.clone());
    }
    use Type::*;
    match (a, b) {
        _ if is_numeric(a) && is_numeric(b) => common_numeric(a, b),
        (Date, Timestamp) | (Timestamp, Date) => Some(Timestamp),
        (Date | Timestamp, TimestampTz) | (TimestampTz, Date | Timestamp) => Some(TimestampTz),
        (Time, TimeTz) | (TimeTz, Time) => Some(TimeTz),
        (Array(x), Array(y)) => common(x, y).map(|t| Array(Box::new(t))),
        (Multiset(x), Multiset(y)) => common(x, y).map(|t| Multiset(Box::new(t))),
        (Row(x), Row(y)) if x.len() == y.len() => x
            .iter()
            .zip(y)
            .map(|((n, t), (_, u))| common(t, u).map(|c| (n.clone(), c)))
            .collect::<Option<Vec<_>>>()
            .map(Row),
        (Any, _) | (_, Any) => Some(Any),
        _ => None,
    }
}

/// The two operands' type after [`common`], when one is unknown: the known one.
pub fn common_ty(a: &Ty, b: &Ty) -> Option<Ty> {
    match (a, b) {
        (Ty::Known(x), Ty::Known(y)) => common(x, y).map(Ty::Known),
        (Ty::Known(x), Ty::Unknown) | (Ty::Unknown, Ty::Known(x)) => Some(Ty::Known(x.clone())),
        (Ty::Unknown, Ty::Unknown) => Some(Ty::Unknown),
    }
}

/// Whether values of the type can be ordered with `<`, `ORDER BY`, `MIN` and `MAX`. `DOCUMENT`, graph values,
/// `RECORD` and `ANY` can only be compared for equality (wiki: "Comparing model values").
pub fn orderable(t: &Type) -> bool {
    use Type::*;
    match t {
        Document | Node | Edge | Path | Record | Any => false,
        Array(e) | Multiset(e) => orderable(e),
        Row(f) => f.iter().all(|(_, t)| orderable(t)),
        _ => true,
    }
}

/// An arithmetic operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arith {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

fn cap_additive(p: u32, s: u32, int: u32) -> Type {
    if p <= 38 {
        decimal(p, s)
    } else {
        // SQL Server: the scale is reduced to min(precision, 38) - max(p1 - s1, p2 - s2).
        let s = 38u32.saturating_sub(int).min(s);
        decimal(38, s)
    }
}

fn cap_multiplicative(p: u32, s: u32) -> Type {
    if p <= 38 {
        return decimal(p, s);
    }
    let int = p - s;
    let s = if int < 32 {
        // The scale is reduced to min(scale, 38 - (precision - scale)).
        s.min(38 - int)
    } else if s <= 6 {
        s
    } else {
        6
    };
    decimal(38, s)
}

/// The result of an exact arithmetic on `DECIMAL(p1, s1)` and `DECIMAL(p2, s2)`, by SQL Server's rules
/// ([Precision, scale, and length](https://learn.microsoft.com/en-us/sql/t-sql/data-types/precision-scale-and-length-transact-sql)),
/// with their 38-digit cap.
pub fn decimal_arithmetic(op: Arith, (p1, s1): (u8, u8), (p2, s2): (u8, u8)) -> Type {
    let (p1, s1, p2, s2) = (u32::from(p1), u32::from(s1), u32::from(p2), u32::from(s2));
    match op {
        Arith::Add | Arith::Sub => {
            let s = s1.max(s2);
            let int = (p1 - s1).max(p2 - s2);
            cap_additive(int + s + 1, s, int + 1)
        }
        Arith::Mul => cap_multiplicative(p1 + p2 + 1, s1 + s2),
        Arith::Div => {
            let s = 6.max(s1 + p2 + 1);
            cap_multiplicative(p1 - s1 + s2 + s, s)
        }
        Arith::Mod => {
            let s = s1.max(s2);
            cap_additive((p1 - s1).min(p2 - s2) + s, s, (p1 - s1).min(p2 - s2))
        }
    }
}

/// The result type of `a op b` on known types, or `None` when the operator doesn't apply to them.
///
/// Numbers: two integers give their common integer; with a `DECIMAL` (and no float), [`decimal_arithmetic`] on the
/// integers as decimals; with a float, the common float. Datetimes follow the SQL standard's datetime arithmetic
/// (ISO/IEC 9075-2, "datetime value expression"): a date or timestamp plus or minus an interval, a datetime minus a
/// datetime, and an interval times or divided by a number. `DATE ± INTERVAL DAY TO SECOND` is a `TIMESTAMP`, as in
/// PostgreSQL, since the interval may hold hours.
pub fn arithmetic(op: Arith, a: &Type, b: &Type) -> Option<Type> {
    use Type::*;
    if is_numeric(a) && is_numeric(b) {
        if float(a).is_some() || float(b).is_some() {
            return common_numeric(a, b);
        }
        if integer(a).is_some() && integer(b).is_some() {
            return common_numeric(a, b);
        }
        return match (exact(a), exact(b)) {
            (Some(x), Some(y)) => Some(decimal_arithmetic(op, x, y)),
            _ => Some(Float64),
        };
    }
    let additive = matches!(op, Arith::Add | Arith::Sub);
    match (a, b) {
        (Date, IntervalYm) if additive => Some(Date),
        (IntervalYm, Date) if op == Arith::Add => Some(Date),
        (Date, IntervalDs) if additive => Some(Timestamp),
        (IntervalDs, Date) if op == Arith::Add => Some(Timestamp),
        (Timestamp | TimestampTz | Time | TimeTz, IntervalYm | IntervalDs) if additive => {
            if matches!(a, Time | TimeTz) && *b == IntervalYm {
                None
            } else {
                Some(a.clone())
            }
        }
        (IntervalYm | IntervalDs, Timestamp | TimestampTz) if op == Arith::Add => Some(b.clone()),
        (Date | Timestamp | TimestampTz, Date | Timestamp | TimestampTz) if op == Arith::Sub => {
            Some(IntervalDs)
        }
        (Time | TimeTz, Time | TimeTz) if op == Arith::Sub => Some(IntervalDs),
        (IntervalYm, IntervalYm) | (IntervalDs, IntervalDs) if additive => Some(a.clone()),
        (IntervalYm | IntervalDs, n) if matches!(op, Arith::Mul | Arith::Div) && is_numeric(n) => {
            Some(a.clone())
        }
        (n, IntervalYm | IntervalDs) if op == Arith::Mul && is_numeric(n) => Some(b.clone()),
        _ => None,
    }
}

/// Whether a value of type `from` may be stored in a column of type `to` (`INSERT`, `UPDATE`, `MERGE`): within one
/// family, narrowing included (a value that doesn't fit is a run error).
pub fn assignable(from: &Type, to: &Type) -> bool {
    use Type::*;
    match (from, to) {
        _ if from == to => true,
        (Array(x), Array(y)) | (Multiset(x), Multiset(y)) => assignable(x, y),
        (Json, Document) | (Document, Json) => false,
        (_, Any) => true,
        _ => {
            let (f, t) = (family(from), family(to));
            f == t && !matches!(f, Family::Row) || (f == Family::Row && common(from, to).is_some())
        }
    }
}

/// Whether `CAST(x AS to)` is allowed from `from`: anything [`assignable`]; text to and from any value that has a
/// text form (not graph values); `JSON` and `DOCUMENT` to and from each other; numbers and `BOOLEAN`.
pub fn castable(from: &Type, to: &Type) -> bool {
    use Type::*;
    if assignable(from, to) || common(from, to).is_some() {
        return true;
    }
    let graph = |t: &Type| matches!(t, Node | Edge | Path);
    match (from, to) {
        (Text, t) | (t, Text) => !graph(t),
        (Json | Document, Json | Document) => true,
        // Records and arrays convert to documents (decision 25ar).
        (Record | Array(_) | Multiset(_), Document) => true,
        (Boolean, n) | (n, Boolean) => integer(n).is_some(),
        (Array(x), Array(y)) | (Multiset(x), Multiset(y)) => castable(x, y),
        _ => false,
    }
}

/// The largest INT256 value, 2^255 - 1, in decimal.
const INT256_MAX: &str =
    "57896044618658097711785492504343953926634992332820282019728792003956564819967";

/// Whether the decimal digits `d` (no sign, no leading zeros) are at most `max`.
fn fits(d: &str, max: &str) -> bool {
    d.len() < max.len() || (d.len() == max.len() && d <= max)
}

/// The type of a numeric literal with no cast (user decision 22, PostgreSQL's rule: [Numeric
/// Constants](https://www.postgresql.org/docs/current/sql-syntax-lexical.html#SQL-SYNTAX-CONSTANTS-NUMERIC)):
/// an integer is `INT32` when it fits, else `INT64`, `INT128`, `INT256`; a number with a point is `DECIMAL` with
/// its own digits (`12.5` is `DECIMAL(3, 1)`); a number with an exponent is `FLOAT64`. GQL's forms are read too:
/// `_` between digits, `0x`, `0o` and `0b` integers, and the `f` (`FLOAT32`) and `d` (`FLOAT64`) suffixes. `None`
/// for an integer larger than `INT256` can hold, or a decimal of more than 38 digits.
pub fn literal(text: &str) -> Option<Type> {
    let t: String = text.chars().filter(|&c| c != '_').collect();
    let lower = t.to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = lower.strip_prefix(prefix) {
            let bits = digits.trim_start_matches('0').len() as u32
                * match radix {
                    16 => 4,
                    8 => 3,
                    _ => 1,
                };
            return Some(match bits {
                0..=31 => Type::Int32,
                32..=63 => Type::Int64,
                64..=127 => Type::Int128,
                128..=255 => Type::Int256,
                _ => return None,
            });
        }
    }
    if lower.ends_with('f') {
        return Some(Type::Float32);
    }
    if lower.ends_with('d') || lower.contains('e') {
        return Some(Type::Float64);
    }
    if let Some((int, frac)) = lower.split_once('.') {
        let int = int.trim_start_matches('0');
        let digits = (int.len() + frac.len()).max(1);
        if digits > 38 {
            return None;
        }
        return Some(decimal(digits.max(frac.len()) as u32, frac.len() as u32));
    }
    let d = lower.trim_start_matches('0');
    Some(if fits(d, "2147483647") {
        Type::Int32
    } else if fits(d, "9223372036854775807") {
        Type::Int64
    } else if fits(d, "170141183460469231731687303715884105727") {
        Type::Int128
    } else if fits(d, INT256_MAX) {
        Type::Int256
    } else {
        return None;
    })
}

/// The result of `SUM` (user decision 25).
pub fn sum(t: &Type) -> Option<Type> {
    match t {
        Type::Decimal { scale, .. } => Some(decimal(38, u32::from(*scale))),
        _ => match (integer(t), float(t)) {
            (Some((_, bits)), _) if bits <= 64 => Some(Type::Int128),
            (Some(_), _) => Some(Type::Int256),
            (_, Some(_)) => Some(Type::Float64),
            _ => None,
        },
    }
}

/// The result of `AVG` (user decision 25).
pub fn avg(t: &Type) -> Option<Type> {
    match t {
        Type::Decimal { scale, .. } => Some(decimal(38, u32::from(*scale).max(6))),
        _ if is_numeric(t) => Some(Type::Float64),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Type::*;

    fn dec(p: u8, s: u8) -> Type {
        Decimal {
            precision: p,
            scale: s,
        }
    }

    #[test]
    fn literals() {
        assert_eq!(literal("1"), Some(Int32));
        assert_eq!(literal("2147483648"), Some(Int64));
        assert_eq!(literal("9223372036854775808"), Some(Int128));
        assert_eq!(
            literal("170141183460469231731687303715884105728"),
            Some(Int256)
        );
        assert_eq!(literal(INT256_MAX), Some(Int256));
        assert_eq!(literal(&format!("{INT256_MAX}0")), None);
        assert_eq!(literal("12.5"), Some(dec(3, 1)));
        assert_eq!(literal(".5"), Some(dec(1, 1)));
        assert_eq!(literal("0.05"), Some(dec(2, 2)));
        assert_eq!(literal("1.5E3"), Some(Float64));
        assert_eq!(literal("1_000"), Some(Int32));
        assert_eq!(literal("0x1F"), Some(Int32));
        assert_eq!(literal("1.5e3f"), Some(Float32));
    }

    #[test]
    fn duckdb_integer_promotion() {
        assert_eq!(common(&Int16, &Int64), Some(Int64));
        assert_eq!(common(&Int8, &UInt8), Some(Int16));
        assert_eq!(common(&Int64, &UInt64), Some(Int128));
        assert_eq!(common(&Int8, &UInt128), Some(Int256));
        assert_eq!(common(&Int8, &UInt256), Some(Float64));
        assert_eq!(common(&UInt32, &UInt64), Some(UInt64));
    }

    #[test]
    fn integers_with_decimals_and_floats() {
        assert_eq!(common(&Int32, &dec(5, 2)), Some(dec(12, 2)));
        assert_eq!(common(&Int128, &dec(5, 2)), Some(Float64));
        assert_eq!(common(&Int32, &Float64), Some(Float64));
        assert_eq!(common(&Int32, &Float16), Some(Float32));
        assert_eq!(common(&Float16, &Float16), Some(Float16));
        assert_eq!(common(&Float32, &Float128), Some(Float128));
        assert_eq!(common(&Text, &Int32), None);
    }

    /// SQL Server's formulas, and each of its three rules for a result over 38 digits.
    #[test]
    fn sql_server_decimal_rules() {
        // p = max(s1, s2) + max(p1 - s1, p2 - s2) + 1 = 2 + 8 + 1.
        assert_eq!(decimal_arithmetic(Arith::Add, (10, 2), (5, 0)), dec(11, 2));
        assert_eq!(decimal_arithmetic(Arith::Mul, (10, 2), (5, 1)), dec(16, 3));
        assert_eq!(decimal_arithmetic(Arith::Div, (10, 2), (5, 1)), dec(17, 8));
        assert_eq!(decimal_arithmetic(Arith::Mod, (10, 2), (5, 1)), dec(6, 2));
        // decimal(18,8) / decimal(18,8): p = 45, s = 27; the integral part 18 is under 32, so s = 38 - 18.
        assert_eq!(
            decimal_arithmetic(Arith::Div, (18, 8), (18, 8)),
            dec(38, 20)
        );
        // decimal(38,10) * decimal(38,10): integral part 57 >= 32 and scale 20 > 6: decimal(38, 6).
        assert_eq!(
            decimal_arithmetic(Arith::Mul, (38, 10), (38, 10)),
            dec(38, 6)
        );
        // An addition that overflows keeps the integral part.
        assert_eq!(
            decimal_arithmetic(Arith::Add, (38, 10), (38, 0)),
            dec(38, 0)
        );
    }

    #[test]
    fn arithmetic_results() {
        assert_eq!(arithmetic(Arith::Add, &Int16, &Int64), Some(Int64));
        assert_eq!(arithmetic(Arith::Mul, &Int32, &Float64), Some(Float64));
        assert_eq!(
            arithmetic(Arith::Add, &Int64, &dec(10, 2)),
            Some(dec(22, 2))
        );
        assert_eq!(arithmetic(Arith::Add, &Date, &IntervalDs), Some(Timestamp));
        assert_eq!(arithmetic(Arith::Sub, &Date, &Date), Some(IntervalDs));
        assert_eq!(arithmetic(Arith::Add, &Text, &Int32), None);
    }

    #[test]
    fn aggregates() {
        assert_eq!(sum(&Int32), Some(Int128));
        assert_eq!(sum(&Int128), Some(Int256));
        assert_eq!(sum(&dec(10, 2)), Some(dec(38, 2)));
        assert_eq!(avg(&dec(10, 2)), Some(dec(38, 6)));
        assert_eq!(avg(&dec(10, 8)), Some(dec(38, 8)));
        assert_eq!(avg(&Int64), Some(Float64));
    }

    #[test]
    fn casts() {
        assert!(castable(&Text, &Int32));
        assert!(castable(&Json, &Document));
        assert!(!castable(&Node, &Text));
        assert!(!castable(&Date, &Int32));
        assert!(assignable(&Int64, &Int16));
        assert!(!assignable(&Text, &Int16));
    }
}
