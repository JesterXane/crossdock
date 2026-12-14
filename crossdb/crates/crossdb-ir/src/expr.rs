//! Scalar expressions (DB 37 decision 6): the IR's own expression nodes, with column ids and explicit casts.
//! Subqueries never appear here; they lower to `Apply` (decision 9). The functions are first-class (decision 27).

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
        args: Vec<Arg>,
    },
    /// `cast(e, T)`.
    Cast { arg: ExprId, ty: Type },
    /// `collate(e, "name")`.
    Collate { arg: ExprId, collation: String },
    /// `navigate<T>(e, lax|strict, path)`: CrossQL's `NAVIGATE`; `T` is `DOCUMENT` without an `AS` type.
    Navigate {
        arg: ExprId,
        strict: bool,
        path: Vec<PathStep>,
        ty: Type,
    },
    /// `has(e, lax|strict, path)`: CrossQL's `HAS`.
    Has {
        arg: ExprId,
        strict: bool,
        path: Vec<PathStep>,
    },
    /// `@`: the current element inside a path filter. Its type is `DOCUMENT`.
    Current,
    /// `legacy('…')`: a `MatchRecognize` measure or condition kept as CrossQL text, read from a version 1 file
    /// (DB 41 decision 53). `ty` is its measure column's type, or `BOOLEAN` for a condition.
    Legacy { text: String, ty: Type },
}

/// One argument of a call: a value, or a modifier (wiki CrossDB-IR-Text-Format, "Expressions").
#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    Expr(ExprId),
    /// A bare lowercase word: `year`, `unique`.
    Word(String),
    /// A name in single quotes, which is not a value: a field, a property, a `PASSING` name.
    Name(String),
    Type(Type),
    /// `word(…)`: an option group.
    Group(String, Vec<Arg>),
}

impl Arg {
    pub fn expr(&self) -> Option<ExprId> {
        match self {
            Arg::Expr(e) => Some(*e),
            _ => None,
        }
    }

    pub fn word(&self) -> Option<&str> {
        match self {
            Arg::Word(w) => Some(w),
            _ => None,
        }
    }

    /// The expressions in this argument, groups included, in order.
    pub fn exprs(&self, out: &mut Vec<ExprId>) {
        match self {
            Arg::Expr(e) => out.push(*e),
            Arg::Group(_, xs) => xs.iter().for_each(|x| x.exprs(out)),
            _ => {}
        }
    }
}

/// The value arguments of a call: its top-level expressions, without modifiers.
pub fn values(args: &[Arg]) -> Vec<ExprId> {
    args.iter().filter_map(Arg::expr).collect()
}

/// One step of a document path (wiki CrossDB-IR-Text-Format, "Paths").
#[derive(Clone, Debug, PartialEq)]
pub enum PathStep {
    /// `.name`.
    Member(String),
    /// `.*`.
    AnyMember,
    /// `[*]` (`indexes` is `None`) or `[e, e to e]`, with an optional `where` filter.
    Elements {
        indexes: Option<Vec<(ExprId, Option<ExprId>)>>,
        filter: Option<ExprId>,
    },
}

impl PathStep {
    pub fn exprs(&self, out: &mut Vec<ExprId>) {
        if let PathStep::Elements { indexes, filter } = self {
            for (a, b) in indexes.iter().flatten() {
                out.push(*a);
                out.extend(b);
            }
            out.extend(filter);
        }
    }
}

/// What one argument slot of a function accepts (see [`Func::signature`]).
#[derive(Clone, Copy, Debug)]
pub enum Slot {
    /// One value.
    V,
    /// An optional value.
    OptV,
    /// Values, at least this many.
    Vs(usize),
    /// A word from the list.
    W(&'static [&'static str]),
    /// Any word.
    AnyW,
    /// An optional word from the list.
    OptW(&'static [&'static str]),
    /// A name.
    N,
    /// A type.
    T,
    /// The sequence, repeated zero or more times (pairs such as `record`'s name and value).
    Rep(&'static [Slot]),
    /// An option group `name(…)`, optional; `repeat` allows several. Its contents are one of `alts`.
    G {
        name: &'static str,
        repeat: bool,
        alts: &'static [&'static [Slot]],
    },
}

use Slot::{AnyW, G, N, OptV, OptW, Rep, T, V, Vs, W};

const BEHAVIOR_VALUE: &[&[Slot]] = &[&[W(&["error", "null"])], &[W(&["default"]), V]];
const BEHAVIOR_QUERY: &[&[Slot]] = &[&[W(&["error", "null", "empty_array", "empty_object"])]];
const PASSING: Slot = G {
    name: "passing",
    repeat: true,
    alts: &[&[N, V]],
};
const NULLS: &[&str] = &["null_on_null", "absent_on_null"];

macro_rules! funcs {
    ($( $(#[$m:meta])* $variant:ident = $name:literal, $pred:literal, [$($slot:expr),*]; )+) => {
        /// The functions an expression can call.
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        pub enum Func {
            $( $(#[$m])* $variant, )+
            /// A built-in function from `grammar/functions-1.txt` (DB 36 decision 11): `fn.<name><T>(…)`.
            Named(String),
        }

        impl Func {
            /// Every function except `Named`, in declaration order.
            pub const BUILT_IN: &'static [Func] = &[$(Func::$variant),+];

            /// The printed name.
            pub fn name(&self) -> String {
                match self {
                    $(Func::$variant => $name.to_owned(),)+
                    Func::Named(n) => format!("fn.{n}"),
                }
            }

            /// Whether the function is a predicate: it returns `BOOLEAN` and is printed without a type.
            pub fn is_predicate(&self) -> bool {
                match self {
                    $(Func::$variant => $pred,)+
                    Func::Named(_) => false,
                }
            }

            /// The arguments the function takes, in order.
            pub fn signature(&self) -> &'static [Slot] {
                match self {
                    $(Func::$variant => &[$($slot),*],)+
                    Func::Named(_) => &[Vs(0)],
                }
            }

            fn built_in(name: &str) -> Option<Func> {
                match name {
                    $($name => Some(Func::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

funcs! {
    And = "and", true, [V, Vs(1)];
    Or = "or", true, [V, Vs(1)];
    Xor = "xor", true, [V, V];
    Not = "not", true, [V];
    IsTrue = "is_true", true, [V];
    IsFalse = "is_false", true, [V];
    IsUnknown = "is_unknown", true, [V];
    Eq = "eq", true, [V, V];
    Ne = "ne", true, [V, V];
    Lt = "lt", true, [V, V];
    Le = "le", true, [V, V];
    Gt = "gt", true, [V, V];
    Ge = "ge", true, [V, V];
    IsNull = "is_null", true, [V];
    IsNotNull = "is_not_null", true, [V];
    IsDistinct = "is_distinct", true, [V, V];
    IsNotDistinct = "is_not_distinct", true, [V, V];
    Like = "like", true, [V, V, OptV];
    Similar = "similar", true, [V, V, OptV];
    LikeRegex = "like_regex", true, [V, V, OptV];
    InList = "in_list", true, [V, V, Vs(0)];
    Between = "between", true, [V, V, V];
    BetweenSymmetric = "between_symmetric", true, [V, V, V];
    Overlaps = "overlaps", true, [V, V];
    IsDescendant = "is_descendant", true, [V, V];
    IsAncestor = "is_ancestor", true, [V, V];
    IsJson = "is_json", true, [V, W(&["value", "object", "array", "scalar"]), OptW(&["unique"])];
    IsLabeled = "is_labeled", true, [V, N];
    IsDirected = "is_directed", true, [V];
    IsTyped = "is_typed", true, [V, T];
    IsSourceOf = "is_source_of", true, [V, V];
    IsDestinationOf = "is_destination_of", true, [V, V];
    JsonExists = "json_exists", true, [V, V, OptW(&["format_json"]), PASSING,
        G { name: "on_error", repeat: false, alts: &[&[W(&["error", "true", "false", "unknown"])]] }];
    Add = "add", false, [V, V];
    Sub = "sub", false, [V, V];
    Mul = "mul", false, [V, V];
    Div = "div", false, [V, V];
    Mod = "mod", false, [V, V];
    Neg = "neg", false, [V];
    Concat = "concat", false, [V, V];
    /// Searched `CASE`: `case<T>(c1, v1, c2, v2, …[, else])`.
    Case = "case", false, [V, Vs(1)];
    Coalesce = "coalesce", false, [Vs(1)];
    NullIf = "nullif", false, [V, V];
    Level = "level", false, [V];
    Member = "member", false, [V, N];
    /// A graph element from its element table's key columns (JAM-1057, decision 25bn):
    /// `element<NODE>('graph', 'table', k1, …)`.
    Element = "element", false, [N, N, Vs(1)];
    /// One key column of a graph element of the named element table (decision 25bn):
    /// `element_key<T>(x, 'table', 'column')`; null when the element is from another table.
    ElementKey = "element_key", false, [V, N, N];
    Subscript = "subscript", false, [V, V];
    AtTimeZone = "at_time_zone", false, [V, V];
    AtLocal = "at_local", false, [V];
    Extract = "extract", false, [W(&["year", "month", "day", "hour", "minute", "second", "timezone_hour",
        "timezone_minute"]), V];
    Substring = "substring", false, [V, V, OptV];
    Trim = "trim", false, [W(&["both", "leading", "trailing"]), V, OptV];
    Overlay = "overlay", false, [V, V, V, OptV];
    CurrentDate = "current_date", false, [];
    CurrentTime = "current_time", false, [];
    CurrentTimestamp = "current_timestamp", false, [];
    LocalTime = "local_time", false, [];
    LocalTimestamp = "local_timestamp", false, [];
    Row = "row", false, [Vs(0)];
    Array = "array", false, [Vs(0)];
    List = "list", false, [Vs(0)];
    Path = "path", false, [Vs(0)];
    Record = "record", false, [Rep(&[N, V])];
    FormatJson = "format_json", false, [V];
    JsonValue = "json_value", false, [V, V, OptW(&["format_json"]), PASSING,
        G { name: "on_empty", repeat: false, alts: BEHAVIOR_VALUE },
        G { name: "on_error", repeat: false, alts: BEHAVIOR_VALUE }];
    JsonQuery = "json_query", false, [V, V, OptW(&["format_json"]), PASSING,
        G { name: "wrapper", repeat: false, alts: &[&[W(&["without", "conditional", "unconditional"])]] },
        G { name: "quotes", repeat: false, alts: &[&[W(&["keep", "omit"])]] },
        G { name: "on_empty", repeat: false, alts: BEHAVIOR_QUERY },
        G { name: "on_error", repeat: false, alts: BEHAVIOR_QUERY }];
    JsonObject = "json_object", false, [Rep(&[V, V]), W(NULLS), OptW(&["unique"])];
    JsonArray = "json_array", false, [Vs(0), W(NULLS)];
    JsonSerialize = "json_serialize", false, [V];
    JsonScalar = "json_scalar", false, [V];
    JsonParse = "json_parse", false, [V, OptW(&["unique"])];
    /// A column's default in `Insert`, `Update` and `Merge`.
    Default = "default", false, [];
    /// The document with the member at the names replaced by the value (DB 37 decision 52).
    DocSet = "doc_set", false, [V, N, Rep(&[N]), V];
    /// A column at the last row mapped to a pattern variable: CrossQL's `d.qty` in `MATCH_RECOGNIZE`.
    PatternCol = "pattern_col", false, [N, V];
    /// `PREV(e[, n])`, in `MatchRecognize`.
    Prev = "prev", false, [V, OptV];
    /// `NEXT(e[, n])`, in `MatchRecognize`.
    Next = "next", false, [V, OptV];
    /// `FIRST(e)`, in `MatchRecognize`.
    First = "first", false, [V];
    /// `LAST(e)`, in `MatchRecognize`.
    Last = "last", false, [V];
    /// `CLASSIFIER()`, in `MatchRecognize`.
    Classifier = "classifier", false, [];
    /// `MATCH_NUMBER()`, in `MatchRecognize`.
    MatchNumber = "match_number", false, [];
    /// An aggregate over the rows mapped to a pattern variable: `pattern_agg<T>(sum, var('d'), #3)`.
    PatternAgg = "pattern_agg", false, [AnyW, G { name: "var", repeat: false, alts: &[&[N]] }, Vs(0)];
}

impl Func {
    /// The function a printed name means, if any. `fn.` names are any lowercase identifier.
    pub fn from_name(name: &str) -> Option<Func> {
        if let Some(f) = Func::built_in(name) {
            return Some(f);
        }
        let rest = name.strip_prefix("fn.")?;
        if rest.is_empty()
            || !rest.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
            || !rest
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            return None;
        }
        Some(Func::Named(rest.to_owned()))
    }

    /// The option-group names the function's signature uses.
    pub fn group_names(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        for s in self.signature() {
            if let G { name, .. } = s {
                out.push(*name);
            }
        }
        out
    }

    /// Checks `args` against the signature; the error says what is wrong.
    pub fn check_args(&self, args: &[Arg]) -> Result<(), String> {
        let mut i = 0;
        match_slots(self.signature(), args, &mut i)?;
        if i < args.len() {
            return Err(format!(
                "{} has an unexpected argument {}",
                self.name(),
                i + 1
            ));
        }
        Ok(())
    }
}

fn is_word(a: Option<&Arg>, words: &[&str]) -> bool {
    a.and_then(Arg::word).is_some_and(|w| words.contains(&w))
}

fn starts(slot: &Slot, a: Option<&Arg>) -> bool {
    match slot {
        V | OptV | Vs(_) => matches!(a, Some(Arg::Expr(_))),
        W(ws) | OptW(ws) => is_word(a, ws),
        AnyW => matches!(a, Some(Arg::Word(_))),
        N => matches!(a, Some(Arg::Name(_))),
        T => matches!(a, Some(Arg::Type(_))),
        Rep(seq) => seq.first().is_some_and(|s| starts(s, a)),
        G { name, .. } => matches!(a, Some(Arg::Group(n, _)) if n == name),
    }
}

fn match_slots(slots: &[Slot], args: &[Arg], i: &mut usize) -> Result<(), String> {
    for slot in slots {
        let at = |i: usize| format!("argument {}", i + 1);
        match slot {
            V | N | T | W(_) | AnyW => {
                if !starts(slot, args.get(*i)) {
                    let want = match slot {
                        V => "a value".to_owned(),
                        N => "a name in single quotes".to_owned(),
                        T => "a type".to_owned(),
                        W(ws) => format!("one of the words {}", ws.join(", ")),
                        AnyW => "a word".to_owned(),
                        _ => unreachable!(),
                    };
                    return Err(format!("{} should be {want}", at(*i)));
                }
                *i += 1;
            }
            OptV | OptW(_) => {
                if starts(slot, args.get(*i)) {
                    *i += 1;
                }
            }
            Vs(min) => {
                let start = *i;
                while starts(slot, args.get(*i)) {
                    *i += 1;
                }
                if *i - start < *min {
                    return Err(format!("{} should be a value", at(*i)));
                }
            }
            Rep(seq) => {
                while starts(slot, args.get(*i)) {
                    match_slots(seq, args, i)?;
                }
            }
            G { repeat, alts, .. } => {
                let mut n = 0;
                while starts(slot, args.get(*i)) && (n == 0 || *repeat) {
                    let Arg::Group(name, inner) = &args[*i] else {
                        unreachable!()
                    };
                    let ok = alts.iter().any(|alt| {
                        let mut j = 0;
                        match_slots(alt, inner, &mut j).is_ok() && j == inner.len()
                    });
                    if !ok {
                        return Err(format!("{} has the wrong contents for `{name}(…)`", at(*i)));
                    }
                    *i += 1;
                    n += 1;
                }
            }
        }
    }
    Ok(())
}
