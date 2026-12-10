//! The limits of decision 15 and the lexical rules (wiki ORM-Schema-Format), at and just past each boundary.
#![forbid(unsafe_code)]

use orm_schema::{Pos, code, lex, read};

fn err(src: &[u8]) -> (&'static str, Pos) {
    let e = read(src).expect_err("should fail");
    (e.code, e.pos)
}

const HEAD: &str = "format 1\nschema s\n";

#[test]
fn a_file_of_exactly_1_mib_is_read_and_one_byte_more_is_too_large() {
    let mut src = HEAD.as_bytes().to_vec();
    src.extend_from_slice(b"// ");
    let fill = lex::MAX_FILE - src.len() - 1;
    src.extend(std::iter::repeat_n(b'x', fill));
    src.push(b'\n');
    assert_eq!(src.len(), lex::MAX_FILE);
    read(&src).expect("exactly 1 MiB");
    src.insert(src.len() - 1, b'x');
    assert_eq!(err(&src), (code::TOO_LARGE, Pos::new(1, 1)));
}

#[test]
fn identifiers_strings_and_query_text_stop_at_their_limits() {
    let ok = format!(
        "{HEAD}table {} {{\n  id uuid key\n}}\n",
        "a".repeat(lex::MAX_IDENT)
    );
    read(ok.as_bytes()).expect("63-byte identifier");
    let long = format!(
        "{HEAD}table {} {{\n  id uuid key\n}}\n",
        "a".repeat(lex::MAX_IDENT + 1)
    );
    assert_eq!(err(long.as_bytes()), (code::TOO_LARGE, Pos::new(3, 7)));

    let s = |n: usize| {
        format!(
            "{HEAD}table t {{\n  id uuid key\n  s text default \"{}\"\n}}\n",
            "x".repeat(n)
        )
    };
    read(s(lex::MAX_STRING).as_bytes()).expect("4096-byte string");
    assert_eq!(err(s(lex::MAX_STRING + 1).as_bytes()).0, code::TOO_LARGE);

    let q = |n: usize| format!("{HEAD}query q() = `{}`\n", "x".repeat(n));
    read(q(lex::MAX_QUERY).as_bytes()).expect("64 KiB query text");
    assert_eq!(err(q(lex::MAX_QUERY + 1).as_bytes()).0, code::TOO_LARGE);
}

#[test]
fn nesting_of_32_is_parsed_and_33_is_too_deep() {
    // Format 1's grammar never nests, so 32 levels parse into a syntax error, not a depth error.
    let at = |n: usize| {
        format!(
            "{HEAD}publication p tables {}t{}\n",
            "(".repeat(n),
            ")".repeat(n)
        )
    };
    assert_eq!(err(at(32).as_bytes()).0, code::SYNTAX);
    assert_eq!(err(at(33).as_bytes()), (code::DEPTH, Pos::new(3, 54)));
}

#[test]
fn the_largest_and_smallest_integers_are_read() {
    for n in [i64::MAX.to_string(), i64::MIN.to_string()] {
        let src = format!("{HEAD}table t {{\n  id uuid key\n  n int64 default {n}\n}}\n");
        read(src.as_bytes()).expect(&n);
    }
    let src =
        format!("{HEAD}table t {{\n  id uuid key\n  n int64 default -9223372036854775809\n}}\n");
    assert_eq!(err(src.as_bytes()).0, code::TOKEN);
}

#[test]
fn a_decimal_of_38_digits_is_read_and_39_is_not() {
    let d = |int: usize| {
        format!(
            "{HEAD}table t {{\n  id uuid key\n  n decimal(38, 1) default {}.5\n}}\n",
            "9".repeat(int)
        )
    };
    read(d(37).as_bytes()).expect("38 digits");
    assert_eq!(err(d(38).as_bytes()).0, code::TOKEN);
}

#[test]
fn errors_print_with_their_file_line_and_column() {
    let e = read(b"format 1\nschema s\ntable t {\n  id uuid\n}\n").unwrap_err();
    assert_eq!(
        e.located("pim.cxs"),
        "pim.cxs:3:7: key: table 't' has no primary key"
    );
}
