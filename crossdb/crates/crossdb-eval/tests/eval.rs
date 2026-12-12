//! The evaluator's semantics (DB 18 decisions 112–116), on IR built expression by expression.
#![forbid(unsafe_code)]

use crossdb_diag::Code;
use crossdb_eval::{EvalError, Evaluator, NoBindings, RowBindings, Unsupported};
use crossdb_ir::expr::{Arg, Expr, Func};
use crossdb_ir::{Column, ExprId, Ir};
use crossdb_types::num::{Decimal, I256};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

/// IR under construction.
struct B {
    ir: Ir,
}

impl B {
    fn new() -> B {
        B { ir: Ir::new() }
    }

    fn lit(&mut self, ty: Type, v: Value) -> ExprId {
        self.ir.add_expr(Expr::Lit { ty, value: Some(v) }).unwrap()
    }

    fn null(&mut self, ty: Type) -> ExprId {
        self.ir.add_expr(Expr::Lit { ty, value: None }).unwrap()
    }

    fn i32(&mut self, v: i32) -> ExprId {
        self.lit(Type::Int32, Value::Int32(v))
    }

    fn f64(&mut self, v: f64) -> ExprId {
        self.lit(Type::Float64, Value::Float64(v))
    }

    fn text(&mut self, s: &str) -> ExprId {
        self.lit(Type::Text, Value::Text(s.into()))
    }

    fn boolean(&mut self, v: bool) -> ExprId {
        self.lit(Type::Boolean, Value::Boolean(v))
    }

    fn dec(&mut self, c: i128, p: u8, s: u8) -> ExprId {
        self.lit(
            Type::Decimal {
                precision: p,
                scale: s,
            },
            Value::Decimal(Decimal::new(c, s).unwrap()),
        )
    }

    fn col(&mut self, name: &str, ty: Type, collation: Option<&str>) -> ExprId {
        let c = self
            .ir
            .add_col(Column {
                name: name.into(),
                ty,
                nullable: true,
                collation: collation.map(str::to_string),
                base: None,
            })
            .unwrap();
        self.ir.add_expr(Expr::Col(c)).unwrap()
    }

    fn call(&mut self, func: Func, ty: Type, args: &[ExprId]) -> ExprId {
        let args = args.iter().map(|a| Arg::Expr(*a)).collect();
        self.ir.add_expr(Expr::Call { func, ty, args }).unwrap()
    }

    fn pred(&mut self, func: Func, args: &[ExprId]) -> ExprId {
        self.call(func, Type::Boolean, args)
    }

    fn named(&mut self, name: &str, ty: Type, args: &[ExprId]) -> ExprId {
        self.call(Func::Named(name.into()), ty, args)
    }

    fn cast(&mut self, arg: ExprId, ty: Type) -> ExprId {
        self.ir.add_expr(Expr::Cast { arg, ty }).unwrap()
    }

    fn collate(&mut self, arg: ExprId, name: &str) -> ExprId {
        self.ir
            .add_expr(Expr::Collate {
                arg,
                collation: name.into(),
            })
            .unwrap()
    }

    fn eval(&self, e: ExprId) -> Result<Option<Value>, EvalError> {
        Evaluator::new(&self.ir).unwrap().eval(e, &NoBindings)
    }

    fn val(&self, e: ExprId) -> Option<Value> {
        self.eval(e).unwrap()
    }

    fn err(&self, e: ExprId) -> EvalError {
        self.eval(e).unwrap_err()
    }
}

fn code(e: &EvalError) -> Code {
    e.to_diag().code()
}

#[test]
fn and_or_case_and_coalesce_stop_once_the_result_is_known() {
    let mut b = B::new();
    let (one, zero) = (b.i32(1), b.i32(0));
    let div = b.call(Func::Div, Type::Int32, &[one, zero]);
    let boom = b.pred(Func::Eq, &[div, one]);
    let (f, t) = (b.boolean(false), b.boolean(true));
    let and = b.pred(Func::And, &[f, boom]);
    assert_eq!(b.val(and), Some(Value::Boolean(false)));
    let or = b.pred(Func::Or, &[t, boom]);
    assert_eq!(b.val(or), Some(Value::Boolean(true)));
    let and_late = b.pred(Func::And, &[t, boom]);
    assert_eq!(b.err(and_late), EvalError::DivisionByZero);
    let case = b.call(Func::Case, Type::Int32, &[t, one, f, div]);
    assert_eq!(b.val(case), Some(Value::Int32(1)));
    let coalesce = b.call(Func::Coalesce, Type::Int32, &[one, div]);
    assert_eq!(b.val(coalesce), Some(Value::Int32(1)));
    // Three-valued logic.
    let n = b.null(Type::Boolean);
    let and_n = b.pred(Func::And, &[t, n]);
    assert_eq!(b.val(and_n), None);
    let and_nf = b.pred(Func::And, &[n, f]);
    assert_eq!(b.val(and_nf), Some(Value::Boolean(false)));
    let or_n = b.pred(Func::Or, &[n, f]);
    assert_eq!(b.val(or_n), None);
    let not_n = b.pred(Func::Not, &[n]);
    assert_eq!(b.val(not_n), None);
    let is_unknown = b.pred(Func::IsUnknown, &[n]);
    assert_eq!(b.val(is_unknown), Some(Value::Boolean(true)));
    let case_else = b.call(Func::Case, Type::Int32, &[f, one]);
    assert_eq!(b.val(case_else), None);
}

#[test]
fn comparisons_follow_row_key_order() {
    let mut b = B::new();
    let nan = b.f64(f64::NAN);
    let other_nan = b.f64(-f64::NAN);
    let inf = b.f64(f64::INFINITY);
    let (pz, nz) = (b.f64(0.0), b.f64(-0.0));
    let eq = b.pred(Func::Eq, &[nan, other_nan]);
    assert_eq!(b.val(eq), Some(Value::Boolean(true)));
    let gt = b.pred(Func::Gt, &[nan, inf]);
    assert_eq!(b.val(gt), Some(Value::Boolean(true)));
    let zeros = b.pred(Func::Eq, &[pz, nz]);
    assert_eq!(b.val(zeros), Some(Value::Boolean(true)));
    // TEXT in code point order by default: 'B' (U+0042) sorts before 'a' (U+0061).
    let (upper, lower) = (b.text("B"), b.text("a"));
    let lt = b.pred(Func::Lt, &[upper, lower]);
    assert_eq!(b.val(lt), Some(Value::Boolean(true)));
    // In a collation, case can be ignored.
    let (x, y) = (b.text("Apple"), b.text("apple"));
    let cx = b.collate(x, "und-u-ks-level2");
    let same = b.pred(Func::Eq, &[cx, y]);
    assert_eq!(b.val(same), Some(Value::Boolean(true)));
    let binary = b.pred(Func::Eq, &[x, y]);
    assert_eq!(b.val(binary), Some(Value::Boolean(false)));
    // NULL compares unknown; IS DISTINCT FROM treats NULLs as equal.
    let n = b.null(Type::Int32);
    let one = b.i32(1);
    let eq_null = b.pred(Func::Eq, &[n, one]);
    assert_eq!(b.val(eq_null), None);
    let distinct = b.pred(Func::IsDistinct, &[n, n]);
    assert_eq!(b.val(distinct), Some(Value::Boolean(false)));
    let distinct1 = b.pred(Func::IsDistinct, &[n, one]);
    assert_eq!(b.val(distinct1), Some(Value::Boolean(true)));
}

#[test]
fn in_between_and_rows_use_three_valued_logic() {
    let mut b = B::new();
    let (one, two, three) = (b.i32(1), b.i32(2), b.i32(3));
    let n = b.null(Type::Int32);
    let in_null = b.pred(Func::InList, &[one, two, n]);
    assert_eq!(b.val(in_null), None);
    let in_hit = b.pred(Func::InList, &[one, n, one]);
    assert_eq!(b.val(in_hit), Some(Value::Boolean(true)));
    let between = b.pred(Func::Between, &[two, one, three]);
    assert_eq!(b.val(between), Some(Value::Boolean(true)));
    let backwards = b.pred(Func::Between, &[two, three, one]);
    assert_eq!(b.val(backwards), Some(Value::Boolean(false)));
    let symmetric = b.pred(Func::BetweenSymmetric, &[two, three, one]);
    assert_eq!(b.val(symmetric), Some(Value::Boolean(true)));
    let row_ty = Type::Row(vec![("a".into(), Type::Int32), ("b".into(), Type::Int32)]);
    let r1 = b.call(Func::Row, row_ty.clone(), &[one, n]);
    let r2 = b.call(Func::Row, row_ty.clone(), &[two, n]);
    let r3 = b.call(Func::Row, row_ty.clone(), &[n, n]);
    let ne_rows = b.pred(Func::Eq, &[r1, r2]);
    assert_eq!(b.val(ne_rows), Some(Value::Boolean(false)));
    let unknown_rows = b.pred(Func::Eq, &[r1, r1]);
    assert_eq!(b.val(unknown_rows), None);
    let lt_rows = b.pred(Func::Lt, &[r1, r2]);
    assert_eq!(b.val(lt_rows), Some(Value::Boolean(true)));
    let all_null = b.pred(Func::IsNull, &[r3]);
    assert_eq!(b.val(all_null), Some(Value::Boolean(true)));
    let some_null = b.pred(Func::IsNull, &[r1]);
    assert_eq!(b.val(some_null), Some(Value::Boolean(false)));
    let not_null = b.pred(Func::IsNotNull, &[r1]);
    assert_eq!(b.val(not_null), Some(Value::Boolean(false)));
}

#[test]
fn integer_arithmetic_is_checked() {
    let mut b = B::new();
    let max = b.i32(i32::MAX);
    let one = b.i32(1);
    let add = b.call(Func::Add, Type::Int32, &[max, one]);
    let e = b.err(add);
    assert_eq!(code(&e), Code::NumericValueOutOfRange);
    assert_eq!(e.cq_code(), Some("CQ-RUN-0002"));
    let wide = b.call(Func::Add, Type::Int64, &[max, one]);
    assert_eq!(b.val(wide), Some(Value::Int64(i64::from(i32::MAX) + 1)));
    let min8 = b.lit(Type::Int8, Value::Int8(i8::MIN));
    let m1 = b.lit(Type::Int8, Value::Int8(-1));
    let div = b.call(Func::Div, Type::Int8, &[min8, m1]);
    assert_eq!(code(&b.err(div)), Code::NumericValueOutOfRange);
    let (seven, neg7, two, neg2, zero) = (b.i32(7), b.i32(-7), b.i32(2), b.i32(-2), b.i32(0));
    let q = b.call(Func::Div, Type::Int32, &[seven, neg2]);
    assert_eq!(b.val(q), Some(Value::Int32(-3)));
    let r = b.call(Func::Mod, Type::Int32, &[neg7, two]);
    assert_eq!(b.val(r), Some(Value::Int32(-1)));
    let by_zero = b.call(Func::Mod, Type::Int32, &[seven, zero]);
    let e = b.err(by_zero);
    assert_eq!(e.to_diag().sqlstate(), "22012");
    let (u3, u5) = (
        b.lit(Type::UInt8, Value::UInt8(3)),
        b.lit(Type::UInt8, Value::UInt8(5)),
    );
    let under = b.call(Func::Sub, Type::UInt8, &[u3, u5]);
    assert_eq!(code(&b.err(under)), Code::NumericValueOutOfRange);
    let big = b.lit(Type::Int256, Value::Int256(I256::MAX));
    let big1 = b.lit(Type::Int256, Value::Int256(I256::ONE));
    let over = b.call(Func::Add, Type::Int256, &[big, big1]);
    assert_eq!(code(&b.err(over)), Code::NumericValueOutOfRange);
    let neg = b.call(Func::Neg, Type::Int8, &[min8]);
    assert_eq!(code(&b.err(neg)), Code::NumericValueOutOfRange);
}

fn dec(c: i128, s: u8) -> Option<Value> {
    Some(Value::Decimal(Decimal::new(c, s).unwrap()))
}

fn d(p: u8, s: u8) -> Type {
    Type::Decimal {
        precision: p,
        scale: s,
    }
}

#[test]
fn decimal_arithmetic_rounds_a_half_away_from_zero() {
    let mut b = B::new();
    // 1 / 3 and 2 / 3 at scale 6.
    let (one, two, three) = (b.dec(1, 1, 0), b.dec(2, 1, 0), b.dec(3, 1, 0));
    let third = b.call(Func::Div, d(8, 6), &[one, three]);
    assert_eq!(b.val(third), dec(333_333, 6));
    let two_thirds = b.call(Func::Div, d(8, 6), &[two, three]);
    assert_eq!(b.val(two_thirds), dec(666_667, 6));
    // 1.25 × 0.1 = 0.125, rounded to scale 2: 0.13 (a half away from zero, not to even).
    let (x, y) = (b.dec(125, 3, 2), b.dec(1, 2, 1));
    let prod = b.call(Func::Mul, d(5, 2), &[x, y]);
    assert_eq!(b.val(prod), dec(13, 2));
    let nx = b.dec(-125, 3, 2);
    let nprod = b.call(Func::Mul, d(5, 2), &[nx, y]);
    assert_eq!(b.val(nprod), dec(-13, 2));
    // More digits than the precision.
    let big = b.dec(999, 3, 1);
    let ten = b.dec(10, 2, 0);
    let over = b.call(Func::Mul, d(3, 1), &[big, ten]);
    assert_eq!(code(&b.err(over)), Code::NumericValueOutOfRange);
    // An integer operand counts as a decimal at scale 0; the sum keeps the larger scale.
    let i = b.i32(2);
    let half = b.dec(5, 2, 1);
    let sum = b.call(Func::Add, d(12, 1), &[i, half]);
    assert_eq!(b.val(sum), dec(25, 1));
    let zero = b.dec(0, 1, 0);
    let by_zero = b.call(Func::Div, d(8, 6), &[one, zero]);
    assert_eq!(b.err(by_zero), EvalError::DivisionByZero);
    let m = b.dec(-75, 2, 1);
    let modulo = b.call(Func::Mod, d(2, 1), &[m, two]);
    assert_eq!(b.val(modulo), dec(-15, 1));
}

#[test]
fn float_arithmetic_errors_as_postgresql_does() {
    let mut b = B::new();
    let (one, zero, nan) = (b.f64(1.0), b.f64(0.0), b.f64(f64::NAN));
    let div = b.call(Func::Div, Type::Float64, &[one, zero]);
    assert_eq!(b.err(div), EvalError::DivisionByZero);
    let nan_div = b.call(Func::Div, Type::Float64, &[nan, zero]);
    assert!(matches!(b.val(nan_div), Some(Value::Float64(x)) if x.is_nan()));
    let (huge, ten) = (b.f64(1e308), b.f64(10.0));
    let over = b.call(Func::Mul, Type::Float64, &[huge, ten]);
    assert_eq!(code(&b.err(over)), Code::NumericValueOutOfRange);
    let tiny = b.f64(1e-308);
    let under = b.call(Func::Mul, Type::Float64, &[tiny, tiny]);
    assert_eq!(code(&b.err(under)), Code::NumericValueOutOfRange);
    let inf = b.f64(f64::INFINITY);
    let inf_inf = b.call(Func::Sub, Type::Float64, &[inf, inf]);
    assert!(matches!(b.val(inf_inf), Some(Value::Float64(x)) if x.is_nan()));
    let (a, two) = (b.f64(5.5), b.f64(2.0));
    let rem = b.call(Func::Mod, Type::Float64, &[a, two]);
    assert_eq!(b.val(rem), Some(Value::Float64(1.5)));
    // Mixed operands convert to the result type.
    let i = b.i32(3);
    let mixed = b.call(Func::Add, Type::Float64, &[i, a]);
    assert_eq!(b.val(mixed), Some(Value::Float64(8.5)));
    // Overflow to infinity when narrowing.
    let big32 = b.f64(1e39);
    let narrow = b.cast(big32, Type::Float32);
    assert_eq!(code(&b.err(narrow)), Code::NumericValueOutOfRange);
}

#[test]
fn casts_convert_between_numbers_booleans_and_text() {
    let mut b = B::new();
    let padded = b.text("  42 ");
    let to_int = b.cast(padded, Type::Int32);
    assert_eq!(b.val(to_int), Some(Value::Int32(42)));
    let bad = b.text("x");
    let bad_int = b.cast(bad, Type::Int32);
    let e = b.err(bad_int);
    assert_eq!(code(&e), Code::InvalidTextRepresentation);
    assert_eq!(e.cq_code(), Some("CQ-RUN-0003"));
    let big = b.i32(300);
    let narrow = b.cast(big, Type::Int8);
    assert_eq!(code(&b.err(narrow)), Code::NumericValueOutOfRange);
    // Floats round to even, decimals a half away from zero.
    let (f25, f35) = (b.f64(2.5), b.f64(3.5));
    let (i25, i35) = (b.cast(f25, Type::Int32), b.cast(f35, Type::Int32));
    assert_eq!(b.val(i25), Some(Value::Int32(2)));
    assert_eq!(b.val(i35), Some(Value::Int32(4)));
    let (d25, dn25) = (b.dec(25, 2, 1), b.dec(-25, 2, 1));
    let (j25, jn25) = (b.cast(d25, Type::Int32), b.cast(dn25, Type::Int32));
    assert_eq!(b.val(j25), Some(Value::Int32(3)));
    assert_eq!(b.val(jn25), Some(Value::Int32(-3)));
    // 1.005 is 1.00499999999999989… in binary: it rounds down at scale 2.
    let f = b.f64(1.005);
    let fd = b.cast(f, d(4, 2));
    assert_eq!(b.val(fd), dec(100, 2));
    let t = b.boolean(true);
    let ti = b.cast(t, Type::Int32);
    assert_eq!(b.val(ti), Some(Value::Int32(1)));
    let seven = b.i32(7);
    let st = b.cast(seven, Type::Text);
    assert_eq!(b.val(st), Some(Value::Text("7".into())));
    let zero = b.i32(0);
    let zb = b.cast(zero, Type::Boolean);
    assert_eq!(b.val(zb), Some(Value::Boolean(false)));
    let n = b.null(Type::Text);
    let nn = b.cast(n, Type::Int32);
    assert_eq!(b.val(nn), None);
}

#[test]
fn rounding_functions_use_each_types_rule() {
    let mut b = B::new();
    let x = b.dec(25, 2, 1);
    let r = b.named("round", d(2, 1), &[x]);
    assert_eq!(b.val(r), dec(30, 1));
    let f = b.f64(2.5);
    let rf = b.named("round", Type::Float64, &[f]);
    assert_eq!(b.val(rf), Some(Value::Float64(2.0)));
    let g = b.f64(2.675);
    let two = b.i32(2);
    let rg = b.named("round", Type::Float64, &[g, two]);
    assert_eq!(b.val(rg), Some(Value::Float64(2.67)));
    let i = b.i32(1250);
    let m2 = b.i32(-2);
    let ri = b.named("round", Type::Int32, &[i, m2]);
    assert_eq!(b.val(ri), Some(Value::Int32(1300)));
    let fi = b.f64(1250.0);
    let rfi = b.named("round", Type::Float64, &[fi, m2]);
    assert_eq!(b.val(rfi), Some(Value::Float64(1200.0)));
    let neg = b.f64(-2.7);
    let t = b.named("trunc", Type::Float64, &[neg]);
    assert_eq!(b.val(t), Some(Value::Float64(-2.0)));
    let nd = b.dec(-25, 2, 1);
    let c = b.named("ceil", d(2, 1), &[nd]);
    assert_eq!(b.val(c), dec(-20, 1));
    let fl = b.named("floor", d(2, 1), &[nd]);
    assert_eq!(b.val(fl), dec(-30, 1));
    let top = b.dec(999, 3, 1);
    let up = b.named("round", d(3, 1), &[top]);
    assert_eq!(code(&b.err(up)), Code::NumericValueOutOfRange);
    // Exact binary ties round to even at the place asked for: 0.125 to 0.12, 0.375 to 0.38.
    let (t1, t2) = (b.f64(0.125), b.f64(0.375));
    let (r1, r2) = (
        b.named("round", Type::Float64, &[t1, two]),
        b.named("round", Type::Float64, &[t2, two]),
    );
    assert_eq!(b.val(r1), Some(Value::Float64(0.12)));
    assert_eq!(b.val(r2), Some(Value::Float64(0.38)));
    let tiny = b.f64(0.004);
    let rt = b.named("round", Type::Float64, &[tiny, two]);
    assert_eq!(b.val(rt), Some(Value::Float64(0.0)));
    let i8v = b.lit(Type::Int8, Value::Int8(125));
    let m1 = b.i32(-1);
    let ro = b.named("round", Type::Int8, &[i8v, m1]);
    assert_eq!(code(&b.err(ro)), Code::NumericValueOutOfRange);
}

#[test]
fn math_functions_check_their_domains() {
    let mut b = B::new();
    let min = b.i32(i32::MIN);
    let abs = b.named("abs", Type::Int32, &[min]);
    assert_eq!(code(&b.err(abs)), Code::NumericValueOutOfRange);
    let m5 = b.dec(-5, 2, 1);
    let sign = b.named("sign", d(2, 1), &[m5]);
    assert_eq!(b.val(sign), dec(-10, 1));
    let (m1, zero, one, two, ten) = (b.f64(-1.0), b.f64(0.0), b.f64(1.0), b.f64(2.0), b.f64(10.0));
    let sqrt = b.named("sqrt", Type::Float64, &[m1]);
    let e = b.err(sqrt);
    assert_eq!(code(&e), Code::InvalidArgumentForPowerFunction);
    assert_eq!(e.to_diag().sqlstate(), "2201F");
    let ln0 = b.named("ln", Type::Float64, &[zero]);
    let e = b.err(ln0);
    assert_eq!(code(&e), Code::InvalidArgumentForLogarithm);
    assert_eq!(e.cq_code(), Some("CQ-RUN-0009"));
    let log1 = b.named("log", Type::Float64, &[one, ten]);
    assert_eq!(b.err(log1), EvalError::DivisionByZero);
    let log2 = b.named("log", Type::Float64, &[two, ten]);
    assert!(
        matches!(b.val(log2), Some(Value::Float64(x)) if (x - std::f64::consts::LOG2_10).abs() < 1e-15)
    );
    let pz = b.named("power", Type::Float64, &[zero, m1]);
    assert_eq!(code(&b.err(pz)), Code::InvalidArgumentForPowerFunction);
    let (m8, third) = (b.f64(-8.0), b.f64(1.0 / 3.0));
    let pc = b.named("power", Type::Float64, &[m8, third]);
    assert_eq!(code(&b.err(pc)), Code::InvalidArgumentForPowerFunction);
    let three = b.f64(3.0);
    let cube = b.named("power", Type::Float64, &[m8, three]);
    assert_eq!(b.val(cube), Some(Value::Float64(-512.0)));
    let k = b.f64(2000.0);
    let po = b.named("power", Type::Float64, &[two, k]);
    assert_eq!(code(&b.err(po)), Code::NumericValueOutOfRange);
    let thousand = b.f64(1000.0);
    let ex = b.named("exp", Type::Float64, &[thousand]);
    assert_eq!(code(&b.err(ex)), Code::NumericValueOutOfRange);
    let inf = b.f64(f64::INFINITY);
    let sin = b.named("sin", Type::Float64, &[inf]);
    assert_eq!(code(&b.err(sin)), Code::NumericValueOutOfRange);
    let asin = b.named("asin", Type::Float64, &[two]);
    assert_eq!(code(&b.err(asin)), Code::NumericValueOutOfRange);
    let pi = b.named("pi", Type::Float64, &[]);
    assert_eq!(b.val(pi), Some(Value::Float64(std::f64::consts::PI)));
    let (i1, i3) = (b.i32(1), b.i32(3));
    let n = b.null(Type::Int32);
    let g = b.named("greatest", Type::Int32, &[i1, n, i3]);
    assert_eq!(b.val(g), Some(Value::Int32(3)));
    let l = b.named("least", Type::Int32, &[n, n]);
    assert_eq!(b.val(l), None);
    let md = b.named("mod", Type::Int32, &[i3, i1]);
    assert_eq!(b.val(md), Some(Value::Int32(0)));
    let strict = b.named("abs", Type::Int32, &[n]);
    assert_eq!(b.val(strict), None);
}

#[test]
fn unbuilt_functions_say_so() {
    let mut b = B::new();
    let s = b.text("a");
    let upper = b.named("upper", Type::Text, &[s]);
    let e = b.err(upper);
    assert!(matches!(
        e,
        EvalError::Unsupported {
            why: Unsupported::NotBuilt,
            ..
        }
    ));
    assert_eq!(code(&e), Code::FeatureNotSupported);
}

#[test]
fn columns_and_parameters_come_from_the_bindings() {
    let mut b = B::new();
    let qty = b.col("qty", Type::Int64, None);
    let ten = b.lit(Type::Int64, Value::Int64(10));
    let gt = b.pred(Func::Gt, &[qty, ten]);
    let ev = Evaluator::new(&b.ir).unwrap();
    let positions = [Some(1)];
    let row = [Some(Value::Text("x".into())), Some(Value::Int64(12))];
    let bind = RowBindings {
        positions: &positions,
        row: &row,
        params: &[],
    };
    assert_eq!(ev.eval_bool(gt, &bind).unwrap(), Some(true));
    let none = RowBindings {
        positions: &[],
        row: &row,
        params: &[],
    };
    assert!(matches!(
        ev.eval(gt, &none).unwrap_err(),
        EvalError::Unbound { .. }
    ));
}

/// A small deterministic generator (SplitMix64), so the differential tests are repeatable.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A finite float with a random sign, exponent and significand: subnormals and huge values included.
    fn float(&mut self) -> f64 {
        loop {
            let x = f64::from_bits(self.next());
            if x.is_finite() {
                return x;
            }
        }
    }
}

#[test]
fn float_mod_matches_the_hardware_remainder_on_random_inputs() {
    let mut rng = Rng(0x5EED_0001);
    for _ in 0..20_000 {
        let (x, y) = (rng.float(), rng.float());
        if y == 0.0 {
            continue;
        }
        let mut b = B::new();
        let (a, c) = (b.f64(x), b.f64(y));
        let m = b.call(Func::Mod, Type::Float64, &[a, c]);
        match b.eval(m) {
            Ok(Some(Value::Float64(r))) => {
                assert_eq!(r.to_bits(), (x % y).to_bits(), "{x:e} % {y:e}")
            }
            other => panic!("{x:e} % {y:e}: {other:?}"),
        }
    }
}

#[test]
fn rounding_floats_to_places_matches_crossdb_types_exact_decimals() {
    use crossdb_types::num::{Ieee, RoundingMode};
    let mut rng = Rng(0x5EED_0002);
    for _ in 0..20_000 {
        // Values whose rounded form fits 38 digits, so `Ieee::to_decimal` (an independent implementation) applies.
        // A 53-bit fraction scaled to magnitudes from 1e-18 to 1e20, either sign.
        let frac = (rng.next() >> 11) as f64 / (1u64 << 53) as f64;
        let scale = 10f64.powi((rng.next() % 38) as i32 - 18);
        let x = frac * scale * if rng.next() & 1 == 0 { 1.0 } else { -1.0 };
        let places = (rng.next() % 18) as u8;
        let mut b = B::new();
        let (a, p) = (b.f64(x), b.i32(i32::from(places)));
        let r = b.named("round", Type::Float64, &[a, p]);
        let ours = match b.val(r) {
            Some(Value::Float64(v)) => v,
            other => panic!("{other:?}"),
        };
        let want = x.to_decimal(places, RoundingMode::ToEven).unwrap();
        let want: f64 = Ieee::from_decimal(want, RoundingMode::ToEven);
        // A rounded zero keeps the argument's sign; the decimal has none.
        assert_eq!(
            ours.abs().to_bits(),
            want.abs().to_bits(),
            "round({x:e}, {places})"
        );
    }
}
