//! The arena's limits and checks, and the property derivation rules (DB 37 decisions 7, 8, 16, 25).

#![forbid(unsafe_code)]

use crossdb_ir::text;
use crossdb_ir::{Card, Column, Expr, Func, Ir, IrError};
use crossdb_types::ty::Type;

const H: &str = "crossdb-ir-text 1\n";

fn props_of(src: &str, node: usize) -> String {
    let ir = text::read(&format!("{H}{src}")).unwrap_or_else(|e| panic!("{e}"));
    let out = text::write(&ir, Default::default());
    let mut lines = out
        .lines()
        .skip_while(|l| !l.starts_with(&format!("%{node} = ")));
    lines.next().unwrap();
    lines.next().unwrap().trim().to_owned()
}

/// The `nonnull` field of a property line, or "" when absent.
fn nonnull(props: &str) -> String {
    props
        .trim_matches(['{', '}'])
        .split("; ")
        .find_map(|f| f.strip_prefix("nonnull: "))
        .unwrap_or("")
        .to_owned()
}

fn read_err(src: &str) -> String {
    text::read(&format!("{H}{src}"))
        .map(|_| ())
        .unwrap_err()
        .message
}

#[test]
fn expressions_deeper_than_the_limit_are_refused() {
    let mut ir = Ir::new();
    let c = ir
        .add_col(Column {
            name: "b".into(),
            ty: Type::Boolean,
            nullable: false,
            collation: None,
            base: None,
        })
        .unwrap();
    let mut e = ir.add_expr(Expr::Col(c)).unwrap();
    for _ in 1..crossdb_ir::ir::MAX_EXPR_DEPTH {
        e = ir
            .add_expr(Expr::Call {
                func: Func::Not,
                ty: Type::Boolean,
                args: vec![crossdb_ir::expr::Arg::Expr(e)],
            })
            .unwrap();
    }
    assert_eq!(
        ir.add_expr(Expr::Call {
            func: Func::Not,
            ty: Type::Boolean,
            args: vec![crossdb_ir::expr::Arg::Expr(e)]
        }),
        Err(IrError::TooDeep)
    );
}

#[test]
fn an_apply_must_list_exactly_the_inner_sides_outer_references() {
    let src = "col #1 \"a\" INT64 not-null\ncol #2 \"b\" INT64 not-null\n\
               %1 = Values cols(#1) rows((lit(INT64, 1)))\n%2 = Values cols(#2) rows((lit(INT64, 2)))\n\
               %3 = Apply %1 %2 kind(semi) params(#1)\nreturn %3\n";
    assert!(
        read_err(src).contains("Apply params must be"),
        "{}",
        read_err(src)
    );
}

#[test]
fn a_returned_node_has_no_outer_references() {
    let src = "col #1 \"a\" INT64 not-null\ncol #2 \"b\" INT64 not-null\n\
               %1 = Values cols(#1) rows((lit(INT64, 1)))\n%2 = Values cols(#2) rows((lit(INT64, 2)))\n\
               %3 = Filter %2 pred(eq(#2, #1))\nreturn %1, %3\n";
    let m = read_err(src);
    assert!(m.contains("no node provides"), "{m}");
}

#[test]
fn a_column_is_defined_once() {
    let src = "col #1 \"a\" INT64 not-null\n\
               %1 = Values cols(#1) rows((lit(INT64, 1)))\n%2 = Values cols(#1) rows((lit(INT64, 2)))\n\
               %3 = SetOp %1 %2 kind(union) all map((#1, #1) -> #1)\nreturn %3\n";
    assert!(read_err(src).contains("defined"), "{}", read_err(src));
}

#[test]
fn outer_joins_drop_the_padded_sides_nonnull_columns() {
    let src = "col #1 \"a\" INT64 not-null\ncol #2 \"b\" INT64 not-null\n\
               %1 = Values cols(#1) rows((lit(INT64, 1)))\n%2 = Values cols(#2) rows((lit(INT64, 2)))\n\
               %3 = Join %1 %2 kind(left) on(eq(#1, #2))\n%4 = Join %1 %2 kind(right) on(eq(#1, #2))\n\
               %5 = Join %1 %2 kind(full) on(eq(#1, #2))\n%6 = Filter %5 pred(is_not_null(#2))\n\
               return %3, %4, %6\n";
    assert_eq!(nonnull(&props_of(src, 3)), "#1");
    assert_eq!(nonnull(&props_of(src, 4)), "#2");
    assert_eq!(nonnull(&props_of(src, 5)), "");
    assert_eq!(nonnull(&props_of(src, 6)), "#2");
}

#[test]
fn an_equality_on_a_key_proves_at_most_one_row() {
    let src = "param $1 INT64 not-null\ncol #1 \"a\" INT64 not-null base t.a\n\
               %1 = Scan table(t) cols(#1) keys((#1))\n%2 = Filter %1 pred(eq(#1, $1))\nreturn %2\n";
    assert!(
        props_of(src, 2).starts_with("{keys: (); card: 0..1;"),
        "{}",
        props_of(src, 2)
    );
}

#[test]
fn limit_with_ties_only_bounds_the_minimum() {
    let src = "col #1 \"a\" INT64 not-null\n\
               %1 = Values cols(#1) rows((lit(INT64, 1)), (lit(INT64, 1)), (lit(INT64, 2)))\n\
               %2 = Limit %1 count(lit(INT64, 1)) ties\n%3 = Limit %1 count(lit(INT64, 1))\nreturn %2, %3\n";
    assert!(
        props_of(src, 2).contains("card: 1..3"),
        "{}",
        props_of(src, 2)
    );
    assert!(
        props_of(src, 3).contains("card: 1..1"),
        "{}",
        props_of(src, 3)
    );
}

#[test]
fn card_arithmetic() {
    let any = Card::ANY;
    let one = Card::exactly(1);
    assert_eq!(one.times(Card::exactly(3)), Card::exactly(3));
    assert_eq!(one.plus(Card::exactly(2)), Card::exactly(3));
    assert_eq!(
        any.cap(5),
        Card {
            min: 0,
            max: Some(5)
        }
    );
    assert_eq!(
        Card::exactly(4).at_most(),
        Card {
            min: 0,
            max: Some(4)
        }
    );
    assert_eq!(any.times(Card::NONE), Card::NONE);
}

#[test]
fn a_mark_apply_adds_a_nullable_boolean_and_keeps_the_outer_rows() {
    let base = "col #1 \"a\" INT64 not-null\ncol #2 \"b\" INT64 null\ncol #3 \"m\" BOOLEAN null\n\
                %1 = Values cols(#1) rows((lit(INT64, 1)))\n%2 = Values cols(#2) rows((lit(INT64, 2)))\n";
    let ok =
        format!("{base}%3 = Apply %1 %2 kind(mark) params() on(eq(#1, #2)) out(#3)\nreturn %3\n");
    let props = props_of(&ok, 3);
    assert_eq!(nonnull(&props), "#1", "{props}");
    assert!(props.contains("card: 1"), "{props}");

    let no_on = format!("{base}%3 = Apply %1 %2 kind(mark) params() out(#3)\nreturn %3\n");
    let m = read_err(&no_on);
    assert!(m.contains("on"), "{m}");

    let on_elsewhere =
        format!("{base}%3 = Apply %1 %2 kind(semi) params() on(eq(#1, #2))\nreturn %3\n");
    let m = read_err(&on_elsewhere);
    assert!(m.contains("on"), "{m}");

    let not_bool = "col #1 \"a\" INT64 not-null\ncol #2 \"b\" INT64 null\ncol #3 \"m\" INT64 null\n\
                    %1 = Values cols(#1) rows((lit(INT64, 1)))\n%2 = Values cols(#2) rows((lit(INT64, 2)))\n\
                    %3 = Apply %1 %2 kind(mark) params() on(eq(#1, #2)) out(#3)\nreturn %3\n";
    let m = read_err(not_bool);
    assert!(m.contains("BOOLEAN"), "{m}");
}

#[test]
fn an_unpivot_group_fills_every_value_column() {
    let base = "col #1 \"id\" INT64 not-null\ncol #2 \"jan_q\" INT64 null\ncol #3 \"jan_amt\" INT64 null\n\
                col #4 \"feb_q\" INT64 null\ncol #5 \"feb_amt\" INT64 null\n\
                col #6 \"q\" INT64 null\ncol #7 \"amt\" INT64 null\ncol #8 \"month\" TEXT not-null\n\
                %1 = Values cols(#1, #2, #3, #4, #5) rows((lit(INT64, 1), lit(INT64, 2), lit(INT64, 3), lit(INT64, 4), lit(INT64, 5)))\n";
    let ok = format!(
        "{base}%2 = Unpivot %1 groups((#2, #3) lit(TEXT, 'Jan'), (#4, #5) lit(TEXT, 'Feb')) values(#6, #7) name(#8) include-nulls\nreturn %2\n"
    );
    let props = props_of(&ok, 2);
    assert!(props.contains("card: 2..2"), "{props}");
    assert_eq!(nonnull(&props), "#1, #8");
    let short = format!(
        "{base}%2 = Unpivot %1 groups((#2) lit(TEXT, 'Jan'), (#4, #5) lit(TEXT, 'Feb')) values(#6, #7) name(#8)\nreturn %2\n"
    );
    let m = read_err(&short);
    assert!(m.contains("group has 1 columns"), "{m}");
    let label = format!(
        "{base}%2 = Unpivot %1 groups((#2, #3) lit(INT64, 1), (#4, #5) lit(INT64, 2)) values(#6, #7) name(#8)\nreturn %2\n"
    );
    let m = read_err(&label);
    assert!(m.contains("label is INT64"), "{m}");
}

#[test]
fn a_join_of_two_inputs_with_the_same_column_is_refused() {
    let shared = "col #1 \"id\" INT64 not-null base t.id\n\
                  %1 = Scan table(t) cols(#1)\n";
    let e = read_err(&format!("{shared}%2 = Join %1 %1 kind(cross)\nreturn %2\n"));
    assert!(e.contains("two inputs output column #1"), "{e}");
    // A set operation names its sources per input, so its inputs may share a column.
    let col2 = "col #2 \"id\" INT64 not-null\n";
    let src = format!(
        "{H}col #1 \"id\" INT64 not-null base t.id\n{col2}%1 = Scan table(t) cols(#1)\n%2 = SetOp %1 %1 kind(union) all map((#1, #1) -> #2)\nreturn %2\n"
    );
    text::read(&src).unwrap_or_else(|e| panic!("{e}"));
}
