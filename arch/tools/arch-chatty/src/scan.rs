//! The two passes over one lexed file: the generated methods a wire crate declares, and the chatty calls a checked
//! file makes (wiki ARCH-Contract-IDL-Format, "Chatty-interface checks at build time").

use std::collections::BTreeSet;

use crate::lex::{Kind, Lexed, Token};

/// The doc line `arch-idlgen` writes on a `@batch` method of a generated client, `Local` and caller.
pub const BATCH_DOC: &str = "Batch API (`@batch`): exempt from the chatty-interface check.";

/// The start of an allow comment.
pub const ALLOW: &str = "arch-chatty: allow";

/// `Iterator`'s methods that take a closure (decision 35's list, on the wiki).
pub const ITERATOR_METHODS: [&str; 25] = [
    "all",
    "any",
    "filter",
    "filter_map",
    "find",
    "find_map",
    "flat_map",
    "fold",
    "for_each",
    "inspect",
    "map",
    "map_while",
    "max_by",
    "max_by_key",
    "min_by",
    "min_by_key",
    "partition",
    "position",
    "reduce",
    "rposition",
    "scan",
    "skip_while",
    "take_while",
    "try_fold",
    "try_for_each",
];

/// Calls that collect a future they are given.
pub const COLLECTORS: [&str; 4] = ["push", "push_back", "insert", "extend"];

/// The suffixes of the generated types whose methods are checked.
pub const GENERATED_TYPES: [&str; 3] = ["Client", "Local", "Caller"];

/// The generated methods of one wire crate source file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Methods {
    /// Methods that are not `@batch`.
    pub checked: BTreeSet<String>,
    /// `@batch` methods.
    pub batch: BTreeSet<String>,
}

/// One finding in a checked file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub line: usize,
    pub message: String,
}

/// The `pub async fn` methods of every `impl <Service>Client`, `Local` and `Caller` block in `lexed`.
pub fn generated_methods(lexed: &Lexed) -> Methods {
    let t = &lexed.tokens;
    let pair = pairs(t);
    let mut out = Methods::default();
    let mut i = 0;
    while i < t.len() {
        if !is_ident(t, i, "impl") {
            i += 1;
            continue;
        }
        let Some(open) = block_after(t, &pair, i + 1) else {
            i += 1;
            continue;
        };
        let mut j = i + 1;
        if is_punct(t, j, '<') {
            let mut depth = 0i32;
            while j < open {
                match t[j].kind {
                    Kind::Punct('<') => depth += 1,
                    Kind::Punct('>') if !is_punct(t, j.wrapping_sub(1), '-') => depth -= 1,
                    _ => {}
                }
                j += 1;
                if depth == 0 {
                    break;
                }
            }
        }
        let header = &t[j..open];
        let is_trait_impl = header.iter().any(|x| x.kind == Kind::Ident("for".into()));
        let name = header.iter().find_map(|x| match &x.kind {
            Kind::Ident(s) => Some(s.clone()),
            _ => None,
        });
        let close = pair[open].unwrap_or(t.len());
        if let Some(name) = name
            && !is_trait_impl
            && GENERATED_TYPES
                .iter()
                .any(|s| name.ends_with(s) && name.len() > s.len())
        {
            for k in open..close {
                if is_ident(t, k, "pub")
                    && is_ident(t, k + 1, "async")
                    && is_ident(t, k + 2, "fn")
                    && let Some(Kind::Ident(m)) = t.get(k + 3).map(|x| &x.kind)
                {
                    if is_batch(lexed, t[k].line) {
                        out.batch.insert(m.clone());
                    } else {
                        out.checked.insert(m.clone());
                    }
                }
            }
        }
        i = close.max(i + 1);
    }
    out
}

/// Whether the doc comment directly above `line` holds [`BATCH_DOC`].
fn is_batch(lexed: &Lexed, line: usize) -> bool {
    let mut l = line;
    while l > 1 {
        l -= 1;
        match lexed.comments.get(&l) {
            Some(c) if c.doc => {
                if c.text == BATCH_DOC {
                    return true;
                }
            }
            _ => return false,
        }
    }
    false
}

/// A loop: the token range it covers (exclusive at both ends) and what it is.
#[derive(Debug, Clone, Copy)]
struct Loop {
    start: usize,
    end: usize,
    what: &'static str,
    /// For an iterator closure: the token right after which a call is the closure's final expression.
    tail_ends: [Option<usize>; 2],
}

/// The chatty calls in `lexed`: calls to a method in `methods`, inside a loop, awaited or collected, and not allowed
/// by a comment; and every allow comment without a reason.
pub fn chatty_calls(lexed: &Lexed, methods: &BTreeSet<String>) -> Vec<Hit> {
    let t = &lexed.tokens;
    let pair = pairs(t);
    let loops = loops(t, &pair);
    let mut hits = Vec::new();
    for (&line, c) in &lexed.comments {
        if !c.doc
            && let Some(rest) = c.text.strip_prefix(ALLOW)
            && rest.trim().is_empty()
        {
            hits.push(Hit {
                line,
                message: format!(
                    "`// {ALLOW}` needs a reason: `// {ALLOW} <reason>` (decision 36)"
                ),
            });
        }
    }
    for i in 0..t.len() {
        let (Some(Kind::Ident(name)), true, true) = (
            t.get(i + 1).map(|x| &x.kind),
            is_punct(t, i, '.'),
            is_punct(t, i + 2, '('),
        ) else {
            continue;
        };
        if !methods.contains(name) {
            continue;
        }
        let Some(end) = pair[i + 2] else { continue };
        let inside: Vec<&Loop> = loops.iter().filter(|l| l.start < i && i < l.end).collect();
        let Some(innermost) = inside.iter().max_by_key(|l| l.start) else {
            continue;
        };
        let awaited = is_punct(t, end + 1, '.') && is_ident(t, end + 2, "await");
        let collected = enclosing_paren(t, &pair, i, end).is_some_and(|o| {
            o >= 2
                && is_punct(t, o - 2, '.')
                && matches!(&t[o - 1].kind, Kind::Ident(c) if COLLECTORS.contains(&c.as_str()))
        });
        let tail = inside.iter().any(|l| l.tail_ends.contains(&Some(end + 1)));
        if !(awaited || collected || tail) {
            continue;
        }
        let line = t[i + 1].line;
        if allowed(lexed, line) {
            continue;
        }
        let how = if awaited {
            "awaited"
        } else if collected {
            "collected"
        } else {
            "returned from the closure"
        };
        hits.push(Hit {
            line,
            message: format!(
                "chatty call: `{name}` (a generated client method, not @batch) is {how} inside {}; use a @batch method, or allow it with `// {ALLOW} <reason>`",
                innermost.what
            ),
        });
    }
    hits.sort_by(|a, b| a.line.cmp(&b.line).then(a.message.cmp(&b.message)));
    hits
}

/// Whether an allow comment with a reason sits above `line`, in the same statement: no `;`, `{` or `}` on the lines
/// between it and `line`.
fn allowed(lexed: &Lexed, line: usize) -> bool {
    let mut l = line;
    while l > 1 {
        l -= 1;
        if let Some(c) = lexed.comments.get(&l)
            && !c.doc
            && let Some(rest) = c.text.strip_prefix(ALLOW)
        {
            return !rest.trim().is_empty();
        }
        let breaks = lexed.tokens.iter().any(|x| {
            x.line == l
                && matches!(
                    x.kind,
                    Kind::Punct(';') | Kind::Punct('{') | Kind::Punct('}')
                )
        });
        if breaks {
            return false;
        }
    }
    false
}

/// Every loop and iterator closure in `t`.
fn loops(t: &[Token], pair: &[Option<usize>]) -> Vec<Loop> {
    let mut out = Vec::new();
    for i in 0..t.len() {
        match &t[i].kind {
            Kind::Ident(k) if k == "for" && !is_punct(t, i + 1, '<') => {
                // A `for` loop has `in` before its body; `impl Trait for Type {` has none.
                let mut j = i + 1;
                let mut seen_in = false;
                while j < t.len() {
                    match t[j].kind {
                        Kind::Punct('(') | Kind::Punct('[') => j = pair[j].unwrap_or(j),
                        Kind::Punct('{') | Kind::Punct(';') | Kind::Punct('}') => break,
                        Kind::Ident(ref s) if s == "in" => seen_in = true,
                        _ => {}
                    }
                    j += 1;
                }
                if seen_in
                    && is_punct(t, j, '{')
                    && let Some(e) = pair[j]
                {
                    out.push(Loop {
                        start: j,
                        end: e,
                        what: "a `for` loop",
                        tail_ends: [None, None],
                    });
                }
            }
            Kind::Ident(k) if k == "while" => {
                if let Some(open) = block_after(t, pair, i + 1)
                    && let Some(e) = pair[open]
                {
                    out.push(Loop {
                        start: i,
                        end: e,
                        what: "a `while` loop",
                        tail_ends: [None, None],
                    });
                }
            }
            Kind::Ident(k) if k == "loop" && is_punct(t, i + 1, '{') => {
                if let Some(e) = pair[i + 1] {
                    out.push(Loop {
                        start: i + 1,
                        end: e,
                        what: "a `loop`",
                        tail_ends: [None, None],
                    });
                }
            }
            Kind::Ident(m)
                if ITERATOR_METHODS.contains(&m.as_str())
                    && i >= 1
                    && is_punct(t, i - 1, '.')
                    && is_punct(t, i + 1, '(') =>
            {
                let open = i + 1;
                let Some(close) = pair[open] else { continue };
                let mut p = open + 1;
                if is_ident(t, p, "move") {
                    p += 1;
                }
                if !is_punct(t, p, '|') {
                    continue;
                }
                // The closure's parameters end at the next `|` outside brackets (`||` has none).
                let mut q = p + 1;
                while q < close && !is_punct(t, q, '|') {
                    if matches!(t[q].kind, Kind::Punct('(') | Kind::Punct('[')) {
                        q = pair[q].unwrap_or(q);
                    }
                    q += 1;
                }
                let body = q + 1;
                let block_close = if is_punct(t, body, '{') {
                    pair[body]
                } else {
                    None
                };
                out.push(Loop {
                    start: open,
                    end: close,
                    what: "an iterator closure",
                    tail_ends: [Some(close), block_close],
                });
            }
            _ => {}
        }
    }
    out
}

/// The `{` that opens the block after `from`, skipping `(…)` and `[…]`; `None` at a `;` or `}` first.
fn block_after(t: &[Token], pair: &[Option<usize>], from: usize) -> Option<usize> {
    let mut j = from;
    while j < t.len() {
        match t[j].kind {
            Kind::Punct('(') | Kind::Punct('[') => j = pair[j]?,
            Kind::Punct('{') => return Some(j),
            Kind::Punct(';') | Kind::Punct('}') => return None,
            _ => {}
        }
        j += 1;
    }
    None
}

/// The innermost `(` that encloses the call from `start` to `end`.
fn enclosing_paren(t: &[Token], pair: &[Option<usize>], start: usize, end: usize) -> Option<usize> {
    (0..start)
        .rev()
        .find(|&k| is_punct(t, k, '(') && pair[k].is_some_and(|c| c > end))
}

/// The matching bracket of every `(`, `[` and `{` (and back). Unbalanced brackets are left unmatched.
fn pairs(t: &[Token]) -> Vec<Option<usize>> {
    let mut pair = vec![None; t.len()];
    let mut stack: Vec<(char, usize)> = Vec::new();
    for (i, tok) in t.iter().enumerate() {
        match tok.kind {
            Kind::Punct(c @ ('(' | '[' | '{')) => stack.push((c, i)),
            Kind::Punct(c @ (')' | ']' | '}')) => {
                let want = match c {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                if let Some(pos) = stack.iter().rposition(|&(o, _)| o == want) {
                    let (_, o) = stack[pos];
                    stack.truncate(pos);
                    pair[o] = Some(i);
                    pair[i] = Some(o);
                }
            }
            _ => {}
        }
    }
    pair
}

fn is_ident(t: &[Token], i: usize, s: &str) -> bool {
    matches!(t.get(i).map(|x| &x.kind), Some(Kind::Ident(x)) if x == s)
}

fn is_punct(t: &[Token], i: usize, c: char) -> bool {
    t.get(i).map(|x| &x.kind) == Some(&Kind::Punct(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lex::lex;

    fn methods() -> BTreeSet<String> {
        ["get_by_sku", "get"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    fn lines(src: &str) -> Vec<usize> {
        chatty_calls(&lex(src), &methods())
            .iter()
            .map(|h| h.line)
            .collect()
    }

    #[test]
    fn reads_generated_methods() {
        let src = "pub struct XClient<C> { c: C }\nimpl<C: ::arch_wire::Channel> XClient<C> {\n    pub fn new(c: C) -> XClient<C> { XClient { c } }\n    pub async fn get_by_sku(&self) {}\n    /// Batch API (`@batch`): exempt from the chatty-interface check.\n    pub async fn get_many_by_sku(&self) {}\n}\nimpl<S: XServer> ::arch_wire::Service for XService<S> {\n    pub async fn call(&self) {}\n}\nimpl XCodec {\n    pub async fn decode(&self) {}\n}\n";
        let m = generated_methods(&lex(src));
        assert_eq!(m.checked, ["get_by_sku".to_string()].into());
        assert_eq!(m.batch, ["get_many_by_sku".to_string()].into());
    }

    #[test]
    fn loops_that_count() {
        assert_eq!(lines("for s in skus { c.get_by_sku(&ctx, s).await; }"), [1]);
        assert_eq!(
            lines("while let Some(s) = it.next() {\n c.get_by_sku(&ctx, s).await?;\n}"),
            [2]
        );
        assert_eq!(
            lines("loop {\n let x = c\n   .get_by_sku(&ctx, s)\n   .await;\n}"),
            [3]
        );
        assert_eq!(
            lines("let f: Vec<_> = skus.iter().map(|s| c.get_by_sku(&ctx, s)).collect();"),
            [1]
        );
        assert_eq!(
            lines("skus.iter().map(move |s| { c.get_by_sku(&ctx, s) });"),
            [1]
        );
        assert_eq!(
            lines("for s in skus { futs.push(c.get_by_sku(&ctx, s)); }"),
            [1]
        );
    }

    #[test]
    fn not_flagged() {
        // Outside a loop, a sync method of the same name, an @batch-only name, a trait impl's for.
        assert!(lines("c.get_by_sku(&ctx, s).await;").is_empty());
        assert!(lines("for k in keys { let v = map.get(k); }").is_empty());
        assert!(lines("for s in skus { c.get_many_by_sku(&ctx, s).await; }").is_empty());
        assert!(lines("impl X for Y { fn f() { c.get(&ctx).await; } }").is_empty());
        assert!(lines("let v = skus.iter().map(|s| map.get(s).cloned());").is_empty());
        // A loop's own head is not its body.
        assert!(lines("for x in c.get_by_sku(&ctx, s).await?.items { use_it(x); }").is_empty());
    }

    #[test]
    fn allow_comments() {
        assert!(lines("for p in pages {\n    // arch-chatty: allow paging until the last page\n    c.get(&ctx, p).await;\n}").is_empty());
        assert!(lines("loop {\n    // arch-chatty: allow cursor paging\n    let page = c\n        .get(&ctx, p)\n        .await;\n}").is_empty());
        // Without a reason: the call is not allowed and the comment is a finding.
        assert_eq!(
            lines("for p in pages {\n    // arch-chatty: allow\n    c.get(&ctx, p).await;\n}"),
            [2, 3]
        );
        // An allow comment ends at a statement boundary.
        assert_eq!(
            lines(
                "for p in pages {\n    // arch-chatty: allow reason\n    a();\n    c.get(&ctx, p).await;\n}"
            ),
            [4]
        );
    }
}
