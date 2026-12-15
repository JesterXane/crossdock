//! The ECMA-262 regular expression engine's own tests (DB 18, JAM-745, decisions 213 and 218 to 222): the parts of
//! section 22.2 that test262's text-only tests (`tests/test262.rs`) don't reach.

#![forbid(unsafe_code)]

use crossdb_exec::regex::ecma::{EcmaRegex, MAX_DEPTH, STEP_BUDGET};

fn m(pattern: &str, text: &str) -> bool {
    EcmaRegex::new(pattern)
        .unwrap_or_else(|e| panic!("/{pattern}/u: {e}"))
        .is_match(text)
        .unwrap_or_else(|e| panic!("/{pattern}/u on {text:?}: {e}"))
}

fn refused(pattern: &str) {
    match EcmaRegex::new(pattern) {
        Ok(re) => panic!("/{pattern}/u was accepted: {re:?}"),
        Err(e) => assert_eq!(
            (e.code, e.sqlstate),
            ("CQ-RUN-0006", "2201B"),
            "/{pattern}/u: {e}"
        ),
    }
}

#[test]
fn patterns_without_backreferences_or_lookaround_run_on_the_automaton() {
    for p in [
        r"^a+$",
        r"\bfoo\b",
        r"(?i:k)",
        r"(?m:^b$)",
        r"(a)|(?<n>b)",
        r"\p{Script=Greek}",
    ] {
        assert!(!EcmaRegex::new(p).unwrap().backtracks(), "{p}");
    }
    for p in [r"(a)\1", r"(?=a)", r"(?<!a)b", r"(?<n>a)\k<n>"] {
        assert!(EcmaRegex::new(p).unwrap().backtracks(), "{p}");
    }
}

#[test]
fn matching_is_unanchored_and_by_code_point() {
    assert!(m("b", "abc"));
    assert!(!m("^b", "abc"));
    assert!(m("^.$", "😀"));
    assert!(!m("^..$", "😀"));
    assert!(m(r"^\u{1F600}$", "😀"));
    assert!(m(r"^\uD83D\uDE00$", "😀"));
    assert!(!m(".", "\n"));
    assert!(!m(".", "\u{2028}"));
    assert!(m("^$", ""));
}

#[test]
fn flags_come_from_modifier_groups() {
    assert!(m("(?i:a)b", "Ab"));
    assert!(!m("(?i:a)b", "AB"));
    assert!(m("(?i:a(?-i:b))", "Ab"));
    assert!(!m("(?i:a(?-i:b))", "AB"));
    assert!(m("(?m:^b$)", "a\nb\nc"));
    assert!(!m("^b$", "a\nb\nc"));
    assert!(m("(?m:a$)", "a\r\n"));
    assert!(m("(?s:^.$)", "\n"));
    assert!(m("(?ms:^.$)", "a\n\n"));
}

#[test]
fn case_insensitive_matching_uses_simple_case_folding() {
    // Canonicalize in Unicode mode (section 22.2.2.7.3): K, k and KELVIN SIGN fold together; so do s, S and ſ.
    assert!(m(r"(?i:\u212A)", "k"));
    assert!(m(r"(?i:k)", "\u{212A}"));
    assert!(m(r"(?i:^\w$)", "\u{17F}"));
    assert!(!m(r"^\w$", "\u{17F}"));
    assert!(m(r"(?i:[a-z])", "\u{212A}"));
    assert!(!m(r"(?i:[^k])", "K"));
    // Case-insensitive back-references compare canonical forms.
    assert!(m(r"(?i:^(a)\1$)", "aA"));
    assert!(!m(r"^(a)\1$", "aA"));
    assert!(m(r"(?i:\b)", "\u{17F}"));
    assert!(!m(r"\b", "\u{17F}"));
}

#[test]
fn assertions() {
    assert!(m(r"\bfoo\b", "a foo."));
    assert!(!m(r"\bfoo\b", "afoo"));
    assert!(m(r"\Boo\B", "food"));
    assert!(m(r"(?<=\$)\d+", "cost $42"));
    assert!(!m(r"(?<=\$)\d+$", "cost 42"));
    assert!(m(r"^(?!ab)\w+$", "ba"));
    assert!(!m(r"^(?!ab)\w+$", "abc"));
    assert!(m(r"a(?=b)", "ab"));
    assert!(!m(r"a(?=b)", "ac"));
}

#[test]
fn backtracking_follows_ecma_262_semantics() {
    // Each iteration of a quantifier resets the groups inside it (RepeatMatcher, step 4), so \1 is empty after a
    // last iteration that matched `b`.
    assert!(m(r"^(?:(a)|b){2}\1$", "ab"));
    assert!(!m(r"^(?:(a)|b){2}\1$", "aba"));
    // A back-reference to a group that took no part matches the empty string.
    assert!(m(r"^(a)?\1b$", "b"));
    // A forward reference, and one inside its own group, also match empty.
    assert!(m(r"^\1(a)$", "a"));
    assert!(m(r"^(a\1)$", "a"));
    // An optional iteration that matches empty fails, so these terminate.
    assert!(m(r"^(?:a*)*b(?=c)", "aabc"));
    assert!(m(r"^(a*)+\1$", "aa"));
    // A lookbehind runs right to left: (a) is matched before \1 is.
    assert!(m(r"(?<=\1(a))b", "aab"));
    assert!(!m(r"(?<=\1(a))b", "xab"));
    // Captures from a positive lookahead are kept; lookaheads are atomic.
    // At the start, (a+) takes "aaa" and no backtracking can shorten it (section 22.2.2.4's example).
    assert!(m(r"^(?=(a+))a*b\1$", "aaabaaa"));
    assert!(!m(r"^(?=(a+))a*b\1$", "aaaba"));
    assert!(m(r"(?=(a+))a*b\1", "baaabac"));
    // Captures from a negative lookaround are discarded.
    assert!(m(r"^(?!(a)b)\w\1$", "a"));
    assert!(!m(r"^(?!(a)b)\w\1$", "aa"));
    // Lazy quantifiers.
    assert!(m(r"^(a+?)\1$", "aaaa"));
}

#[test]
fn named_groups_and_duplicate_names() {
    assert!(m(r"^(?<year>\d{4})-\k<year>$", "2026-2026"));
    assert!(!m(r"^(?<year>\d{4})-\k<year>$", "2026-2027"));
    // A name may repeat in alternatives that can't both take part; \k refers to whichever did.
    assert!(m(r"^(?:(?<x>a)|(?<x>b))\k<x>$", "aa"));
    assert!(m(r"^(?:(?<x>a)|(?<x>b))\k<x>$", "bb"));
    assert!(!m(r"^(?:(?<x>a)|(?<x>b))\k<x>$", "ab"));
    assert!(m(r"^(?<\u{3C0}>a)\k<π>$", "aa"));
}

#[test]
fn syntax_errors_are_refused() {
    for p in [
        "(?ii:a)",
        "(?i-i:a)",
        "(?-:a)",
        "(?x:a)",
        "a{2,1}",
        "a{",
        "{",
        "}",
        "]",
        "*a",
        "a**",
        "^*",
        r"\b+",
        "(?=a)*",
        "(?<=a)?",
        "(",
        ")",
        "[a",
        "[b-a]",
        r"[\d-z]",
        r"[a-\d]",
        r"\1",
        r"(a)\2",
        r"\k<x>",
        r"(?<x>a)\k<y>",
        r"(?<x>a)(?<x>b)",
        r"(?:(?<x>a)|b)(?<x>c)",
        r"(?<>a)",
        r"(?<1a>a)",
        r"\c1",
        r"\00",
        r"\x4",
        r"\u12",
        r"\u{110000}",
        r"\a",
        r"\-",
        r"\p{Foo}",
        r"\p{Script=Foo}",
        r"\pL",
        r"\p{General_Category}",
        r"\p{ASCII=Y}",
        r"\p{Basic_Emoji}",
    ] {
        refused(p);
    }
}

#[test]
fn nesting_is_limited() {
    // The parser and compiler recurse once per level, so the deepest pattern needs more than a test thread's default
    // 2 MiB in a debug build (about 1.9 MiB on x86_64, more on aarch64). Patterns are compiled on the executor's
    // workers, which have 8 MiB (src/sched.rs), so the test runs on the same.
    std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(|| {
            let ok = format!("{}a{}", "(".repeat(MAX_DEPTH), ")".repeat(MAX_DEPTH));
            assert!(m(&ok, "a"));
            let deep = format!(
                "{}a{}",
                "(".repeat(MAX_DEPTH + 1),
                ")".repeat(MAX_DEPTH + 1)
            );
            refused(&deep);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn the_backtracker_stops_at_its_step_budget() {
    // (a+)+ followed by a back-reference backtracks exponentially on a failing text.
    let re = EcmaRegex::new(r"^(a+)+\1$").unwrap();
    let text = format!("{}b", "a".repeat(40));
    let e = re.is_match(&text).unwrap_err();
    assert_eq!((e.code, e.sqlstate), ("CQ-RUN-0021", "54001"), "{e}");
    assert!(e.message.contains(&STEP_BUDGET.to_string()), "{e}");
    // A text it can decide quickly is still answered.
    assert!(re.is_match("aaaa").unwrap());
}
