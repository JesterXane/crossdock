//! The built-in functions (user decisions 11, 19 and 25): the overload table generated from `crossdb-crossql`'s
//! `grammar/functions-1.txt` ([`OVERLOADS`]), and [`resolve`], which picks the overload a call means.
//!
//! Resolution: the name is compared by default case folding; an overload fits when it takes that many arguments
//! and each argument's type fits its parameter (an unknown argument fits any parameter and takes its type). Among
//! the fitting overloads, the first one whose parameters the arguments match exactly (no conversion) is chosen,
//! else the first that fits. A `T` parameter takes the common type of every `T` argument.

use crossdb_types::ty::Type;

use crate::types::{self, Ty, family, is_numeric};

pub use crate::functions_table::OVERLOADS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Scalar,
    /// An aggregate; with `OVER`, a window function.
    Aggregate,
    /// Only with `OVER`.
    Window,
    /// Only in `MATCH_RECOGNIZE`'s `MEASURES` and `DEFINE`.
    RowPattern,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Param {
    /// `COUNT(*)`.
    Star,
    Any,
    T,
    Numeric,
    Integer,
    /// `NODE` or `EDGE`.
    Element,
    /// A canonical type name.
    Type(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ret {
    T,
    ArrayOfT,
    Sum,
    Avg,
    Type(&'static str),
}

/// One overload of a built-in function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Overload {
    pub name: &'static str,
    pub kind: Kind,
    pub params: &'static [Param],
    /// The last parameter may repeat.
    pub variadic: bool,
    /// The type of an ordered-set aggregate's `WITHIN GROUP (ORDER BY ...)` expression.
    pub within: Option<Param>,
    pub ret: Ret,
    /// The source id of `functions-1.txt`'s header.
    pub source: &'static str,
}

/// `GROUPING(e, …)` (ISO; DB 42 decision 14). Its argument list has its own grammar (`GROUPING` is reserved), so it
/// isn't in the generated table: the binder builds its calls directly, as an aggregate of the grouping it is in.
pub static GROUPING: Overload = Overload {
    name: "GROUPING",
    kind: Kind::Aggregate,
    params: &[Param::Any],
    variadic: true,
    within: None,
    ret: Ret::Type("INT32"),
    source: "iso-grouping",
};

fn named(n: &str) -> Type {
    Type::parse(n).expect("gen-functions checks every type name")
}

/// Whether an argument of type `arg` fits `p` with no conversion (`exact`) or with an implicit one.
fn fits(p: Param, arg: &Ty, exact: bool) -> bool {
    let Ty::Known(t) = arg else {
        return !exact || matches!(p, Param::Any | Param::T);
    };
    match p {
        Param::Star => false,
        Param::Any | Param::T => true,
        Param::Numeric => is_numeric(t),
        Param::Integer => types::integer(t).is_some(),
        Param::Element => matches!(t, Type::Node | Type::Edge),
        Param::Type(n) => {
            let want = named(n);
            if exact {
                *t == want
            } else {
                *t == want
                    || (family(t) == family(&want)
                        && types::common(t, &want).as_ref() == Some(&want))
            }
        }
    }
}

/// The overload a call resolves to, and each argument's type after conversion, and the result.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub overload: &'static Overload,
    /// The parameter type each argument (and then the `WITHIN GROUP` expression, if any) is converted to; `None`
    /// keeps the argument's own type.
    pub args: Vec<Option<Type>>,
    pub result: Ty,
}

fn param_at(o: &Overload, i: usize) -> Option<Param> {
    match o.params.get(i) {
        Some(p) => Some(*p),
        None if o.variadic => o.params.last().copied(),
        None => None,
    }
}

fn arity_ok(o: &Overload, n: usize) -> bool {
    if o.params == [Param::Star] {
        return false;
    }
    if o.variadic {
        n >= o.params.len()
    } else {
        n == o.params.len()
    }
}

fn try_overload(
    o: &'static Overload,
    args: &[Ty],
    within: Option<&Ty>,
    exact: bool,
) -> Option<Resolved> {
    if !arity_ok(o, args.len()) || o.within.is_some() != within.is_some() {
        return None;
    }
    let mut all: Vec<(Param, &Ty)> = (0..args.len())
        .map(|i| (param_at(o, i).expect("arity checked"), &args[i]))
        .collect();
    if let (Some(p), Some(w)) = (o.within, within) {
        all.push((p, w));
    }
    if !all.iter().all(|(p, a)| fits(*p, a, exact)) {
        return None;
    }
    // T: the common type of the T arguments.
    let mut t: Option<Ty> = None;
    for (p, a) in &all {
        if *p == Param::T {
            t = Some(match &t {
                None => (*a).clone(),
                Some(prev) => types::common_ty(prev, a)?,
            });
        }
    }
    let converted = all
        .iter()
        .map(|(p, a)| match p {
            Param::T => t.as_ref().and_then(Ty::known).cloned(),
            Param::Type(n) => Some(named(n)),
            _ => a.known().cloned(),
        })
        .collect();
    let first_numeric = all
        .iter()
        .find(|(p, _)| *p == Param::Numeric)
        .map(|(_, a)| (*a).clone());
    let result = match o.ret {
        Ret::Type(n) => Ty::Known(named(n)),
        Ret::T => t.clone().unwrap_or(Ty::Unknown),
        Ret::ArrayOfT => match t.as_ref().and_then(Ty::known) {
            Some(x) => Ty::Known(Type::Array(Box::new(x.clone()))),
            None => Ty::Known(Type::Array(Box::new(Type::Text))),
        },
        Ret::Sum | Ret::Avg => {
            let x = first_numeric?.known()?.clone();
            let r = if o.ret == Ret::Sum {
                types::sum(&x)
            } else {
                types::avg(&x)
            };
            Ty::Known(r?)
        }
    };
    // A numeric class parameter that is T-like: ABS(x) returns x's type.
    let result = match (o.ret, &result) {
        (Ret::T, Ty::Unknown) => all
            .iter()
            .find(|(p, _)| matches!(p, Param::Numeric | Param::Integer))
            .map(|(_, a)| (*a).clone())
            .unwrap_or(Ty::Unknown),
        _ => result,
    };
    Some(Resolved {
        overload: o,
        args: converted,
        result,
    })
}

/// The overloads named `name`, by default case folding.
pub fn named_overloads(name: &str) -> impl Iterator<Item = &'static Overload> {
    let upper = name.to_uppercase();
    OVERLOADS.iter().filter(move |o| o.name == upper)
}

/// Whether some built-in has this name.
pub fn exists(name: &str) -> bool {
    named_overloads(name).next().is_some()
}

/// Resolves `name(args)` (and its `WITHIN GROUP` expression), or `None` when no overload fits. `star` is `f(*)`.
pub fn resolve(name: &str, args: &[Ty], within: Option<&Ty>, star: bool) -> Option<Resolved> {
    if star {
        return named_overloads(name)
            .find(|o| o.params == [Param::Star])
            .map(|o| Resolved {
                overload: o,
                args: Vec::new(),
                result: match o.ret {
                    Ret::Type(n) => Ty::Known(named(n)),
                    _ => Ty::Unknown,
                },
            });
    }
    for exact in [true, false] {
        for o in named_overloads(name) {
            if let Some(r) = try_overload(o, args, within, exact) {
                return Some(r);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(t: Type) -> Ty {
        Ty::Known(t)
    }

    #[test]
    fn the_table_is_sorted_and_types_parse() {
        for w in OVERLOADS.windows(2) {
            assert!(w[0].name <= w[1].name);
        }
        for o in OVERLOADS {
            for p in o.params.iter().chain(&o.within) {
                if let Param::Type(n) = p {
                    named(n);
                }
            }
        }
    }

    #[test]
    fn aggregates_and_windows() {
        assert_eq!(
            resolve("count", &[], None, true).unwrap().result,
            k(Type::Int64)
        );
        let dec = Type::Decimal {
            precision: 10,
            scale: 2,
        };
        assert_eq!(
            resolve("sum", &[k(dec.clone())], None, false)
                .unwrap()
                .result,
            k(Type::Decimal {
                precision: 38,
                scale: 2
            })
        );
        assert_eq!(
            resolve("Max", &[k(Type::Text)], None, false)
                .unwrap()
                .result,
            k(Type::Text)
        );
        assert_eq!(
            resolve(
                "percentile_cont",
                &[k(Type::Decimal {
                    precision: 2,
                    scale: 1
                })],
                Some(&k(dec)),
                false
            )
            .unwrap()
            .args[0],
            Some(Type::Float64)
        );
        assert_eq!(
            resolve("row_number", &[], None, false).unwrap().result,
            k(Type::Int64)
        );
    }

    #[test]
    fn t_unifies_and_unknowns_take_types() {
        let r = resolve(
            "coalesce",
            &[Ty::Unknown, k(Type::Int16), k(Type::Int64)],
            None,
            false,
        )
        .unwrap();
        assert_eq!(r.result, k(Type::Int64));
        assert_eq!(r.args, vec![Some(Type::Int64); 3]);
        assert!(resolve("coalesce", &[k(Type::Text), k(Type::Int64)], None, false).is_none());
        let r = resolve("abs", &[k(Type::Int16)], None, false).unwrap();
        assert_eq!(r.result, k(Type::Int16));
        let r = resolve("string_agg", &[k(Type::Text), Ty::Unknown], None, false).unwrap();
        assert_eq!(r.result, k(Type::Text));
    }

    #[test]
    fn no_overload() {
        assert!(resolve("no_such_fn", &[k(Type::Int32)], None, false).is_none());
        assert!(resolve("upper", &[k(Type::Int32)], None, false).is_none());
        assert!(resolve("count", &[k(Type::Int32), k(Type::Int32)], None, false).is_none());
    }
}
