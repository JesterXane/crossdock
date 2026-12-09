//! Lines into entries, and entries into a tree of mappings, lists and text.

use std::borrow::Cow;

use crate::{Error, Pos, code, saturate};

/// The deepest indentation level a line may have. Deeper nesting is an `indent` error, so the parser's recursion and
/// the tree's depth stay bounded whatever the input.
pub const MAX_DEPTH: usize = 16;

/// A text value: unquoted (the rest of the line, trimmed) or quoted (with `\"` and `\\` resolved).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text<'a> {
    pub value: Cow<'a, str>,
    pub quoted: bool,
    /// Where the value starts (its opening quote, if quoted).
    pub pos: Pos,
}

/// One `key: ...` entry of a mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field<'a> {
    pub key: &'a str,
    /// Where the key starts.
    pub pos: Pos,
    pub value: Node<'a>,
}

/// One `- ...` item of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item<'a> {
    /// Where the `-` is.
    pub pos: Pos,
    pub value: Node<'a>,
}

/// A parsed value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node<'a> {
    Text(Text<'a>),
    /// Fields in source order. Keys are unique.
    Map(Vec<Field<'a>>),
    List(Vec<Item<'a>>),
}

impl<'a> Node<'a> {
    pub fn as_map(&self) -> Option<&[Field<'a>]> {
        match self {
            Node::Map(f) => Some(f),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[Item<'a>]> {
        match self {
            Node::List(i) => Some(i),
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<&Text<'a>> {
        match self {
            Node::Text(t) => Some(t),
            _ => None,
        }
    }

    /// A short name for messages: `text`, `block of keys` or `list`.
    pub fn kind(&self) -> &'static str {
        match self {
            Node::Text(_) => "text",
            Node::Map(_) => "block of keys",
            Node::List(_) => "list",
        }
    }
}

/// The part of a line after its indentation (and after `- `, for a list item).
#[derive(Debug)]
enum Body<'a> {
    /// `key: value` (`Some`) or `key:` (`None`, which opens a block).
    Key(&'a str, Pos, Option<Text<'a>>),
    /// A bare value, only after `- `.
    Value(Text<'a>),
}

#[derive(Debug)]
struct Line<'a> {
    depth: usize,
    /// The position of the first character after the indentation.
    pos: Pos,
    dash: bool,
    body: Body<'a>,
}

/// Parses checked source text (see [`crate::check_source`]) into its root node: a mapping (empty for a file with
/// no entries) or, if the first entry is `- `, a list. Stops at the first error.
pub fn parse(text: &str) -> Result<Node<'_>, Error> {
    let lines = lex(text)?;
    let mut p = Parser { lines, at: 0 };
    let Some(first) = p.peek() else {
        return Ok(Node::Map(Vec::new()));
    };
    if first.depth != 0 {
        return Err(Error::new(
            code::INDENT,
            Pos::new(first.pos.line, 1),
            "the first entry must not be indented",
        ));
    }
    let root = p.block(0)?;
    if let Some(l) = p.peek() {
        // Only reachable for a line shallower than depth 0, which cannot exist; kept so no line is ever dropped.
        return Err(Error::new(code::SYNTAX, l.pos, "unexpected entry"));
    }
    Ok(root)
}

fn lex(text: &str) -> Result<Vec<Line<'_>>, Error> {
    let mut out = Vec::new();
    for (i, raw) in text.split('\n').enumerate() {
        let n = saturate(i + 1);
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let line = raw.trim_end_matches(' ');
        let spaces = line.len() - line.trim_start_matches(' ').len();
        let rest = &line[spaces..];
        let at = |offset: usize| Pos::new(n, saturate(offset + 1));
        if rest.is_empty() {
            continue;
        }
        if rest.starts_with('#') {
            no_tab(rest, spaces, n)?;
            continue;
        }
        if rest.starts_with('\t') {
            return Err(Error::new(
                code::TAB,
                at(spaces),
                "a tab in the indentation; indent with two spaces per level",
            ));
        }
        if !spaces.is_multiple_of(2) {
            return Err(Error::new(
                code::INDENT,
                at(0),
                format!("indented by {spaces} spaces; indent by two spaces per level"),
            ));
        }
        let depth = spaces / 2;
        if depth > MAX_DEPTH {
            return Err(Error::new(
                code::INDENT,
                at(0),
                format!("nested {depth} levels deep; the limit is {MAX_DEPTH}"),
            ));
        }
        let (dash, body_offset) = if let Some(after) = rest.strip_prefix('-') {
            if !after.starts_with(' ') || after.starts_with("  ") || after.len() == 1 {
                return Err(Error::new(
                    code::SYNTAX,
                    at(spaces),
                    "a list item is '-', one space, then its value",
                ));
            }
            (true, spaces + 2)
        } else {
            (false, spaces)
        };
        let body = lex_body(line, body_offset, dash, n)?;
        out.push(Line {
            depth,
            pos: at(spaces),
            dash,
            body,
        });
    }
    Ok(out)
}

/// A tab anywhere in `s` (which starts at byte `offset` of line `n`) is an error.
fn no_tab(s: &str, offset: usize, n: u32) -> Result<(), Error> {
    match s.find('\t') {
        Some(i) => Err(Error::new(
            code::TAB,
            Pos::new(n, saturate(offset + i + 1)),
            "a tab outside quoted text; use spaces",
        )),
        None => Ok(()),
    }
}

fn is_key_start(b: u8) -> bool {
    b.is_ascii_lowercase()
}

fn is_key_byte(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'
}

fn lex_body(line: &str, offset: usize, dash: bool, n: u32) -> Result<Body<'_>, Error> {
    let s = &line[offset..];
    let b = s.as_bytes();
    let at = |i: usize| Pos::new(n, saturate(offset + i + 1));
    let key_len = if b.first().copied().is_some_and(is_key_start) {
        b.iter().take_while(|&&c| is_key_byte(c)).count()
    } else {
        0
    };
    let is_key = key_len > 0
        && b.get(key_len) == Some(&b':')
        && matches!(b.get(key_len + 1), None | Some(b' '));
    if !is_key {
        if dash {
            return Ok(Body::Value(lex_value(line, offset, n)?));
        }
        // Outside a value nothing is quoted, so a tab anywhere here is reported as a tab.
        no_tab(s, offset, n)?;
        if key_len > 0 && b.get(key_len) == Some(&b':') {
            return Err(Error::new(
                code::SYNTAX,
                at(key_len + 1),
                "put exactly one space after the colon",
            ));
        }
        return Err(Error::new(
            code::SYNTAX,
            at(0),
            "expected 'key: value', 'key:' or '- ...'; a key is a lowercase letter, then lowercase letters, digits and '-'",
        ));
    }
    let key = &s[..key_len];
    let key_pos = at(0);
    let after = &s[key_len + 1..];
    if after.is_empty() {
        return Ok(Body::Key(key, key_pos, None));
    }
    // `after` starts with one space.
    let value = &after[1..];
    if value.starts_with('#') {
        no_tab(value, offset + key_len + 2, n)?;
        return Ok(Body::Key(key, key_pos, None));
    }
    if value.starts_with(' ') {
        let trimmed = value.trim_start_matches(' ');
        if trimmed.starts_with('#') {
            no_tab(
                trimmed,
                offset + key_len + 2 + (value.len() - trimmed.len()),
                n,
            )?;
            return Ok(Body::Key(key, key_pos, None));
        }
        return Err(Error::new(
            code::SYNTAX,
            at(key_len + 2),
            "put exactly one space after the colon",
        ));
    }
    let text = lex_value(line, offset + key_len + 2, n)?;
    Ok(Body::Key(key, key_pos, Some(text)))
}

/// A value starting at byte `offset` of `line`, which has no trailing spaces and is not empty there.
fn lex_value(line: &str, offset: usize, n: u32) -> Result<Text<'_>, Error> {
    let s = &line[offset..];
    let pos = Pos::new(n, saturate(offset + 1));
    if let Some(inner) = s.strip_prefix('"') {
        let mut value = String::new();
        let mut chars = inner.char_indices();
        let mut end = None;
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    end = Some(i);
                    break;
                }
                '\\' => match chars.next() {
                    Some((_, e @ ('"' | '\\'))) => value.push(e),
                    _ => {
                        return Err(Error::new(
                            code::SYNTAX,
                            Pos::new(n, saturate(offset + 1 + i + 1)),
                            "the only escapes in quoted text are \\\" and \\\\",
                        ));
                    }
                },
                c => value.push(c),
            }
        }
        let Some(end) = end else {
            return Err(Error::new(
                code::SYNTAX,
                pos,
                "quoted text has no closing quote on this line",
            ));
        };
        let tail_offset = offset + 1 + end + 1;
        let tail = &line[tail_offset..];
        let comment = tail.trim_start_matches(' ');
        if !(tail.is_empty() || (tail.len() > comment.len() && comment.starts_with('#'))) {
            return Err(Error::new(
                code::SYNTAX,
                Pos::new(n, saturate(tail_offset + 1)),
                "only a comment (spaces, then '#') may follow quoted text",
            ));
        }
        no_tab(tail, tail_offset, n)?;
        let value = if value.len() == end {
            // No escapes: borrow.
            Cow::Borrowed(&inner[..end])
        } else {
            Cow::Owned(value)
        };
        return Ok(Text {
            value,
            quoted: true,
            pos,
        });
    }
    no_tab(s, offset, n)?;
    let text = match s.find(" #") {
        Some(i) => s[..i].trim_end_matches(' '),
        None => s,
    };
    Ok(Text {
        value: Cow::Borrowed(text),
        quoted: false,
        pos,
    })
}

struct Parser<'a> {
    lines: Vec<Line<'a>>,
    at: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Line<'a>> {
        self.lines.get(self.at)
    }

    /// The block whose first line is the next one, at `depth`.
    fn block(&mut self, depth: usize) -> Result<Node<'a>, Error> {
        match self.peek() {
            Some(l) if l.dash => self.list(depth),
            _ => self.map(depth, Vec::new()),
        }
    }

    /// The value of a `key:` that opens a block, whose entries must be at `depth`.
    fn child(&mut self, depth: usize, key: &str, key_pos: Pos) -> Result<Node<'a>, Error> {
        match self.peek() {
            Some(l) if l.depth == depth => self.block(depth),
            Some(l) if l.depth > depth => Err(Error::new(
                code::INDENT,
                Pos::new(l.pos.line, 1),
                "indented more than one level deeper than the line that opens its block",
            )),
            _ => Err(Error::new(
                code::SYNTAX,
                key_pos,
                format!("'{key}:' opens a block, but the block is empty"),
            )),
        }
    }

    fn map(&mut self, depth: usize, mut fields: Vec<Field<'a>>) -> Result<Node<'a>, Error> {
        while let Some(l) = self.peek() {
            if l.depth < depth {
                break;
            }
            if l.depth > depth {
                return Err(Error::new(
                    code::INDENT,
                    Pos::new(l.pos.line, 1),
                    "indented deeper than the entries before it, but no 'key:' above opens a block",
                ));
            }
            if l.dash {
                return Err(Error::new(
                    code::SYNTAX,
                    l.pos,
                    "a list item among keys; a block holds either keys or '- ' items",
                ));
            }
            let line = self.take();
            let Body::Key(key, key_pos, value) = line.body else {
                unreachable!("a line without '- ' always lexes as a key");
            };
            let field = self.field(depth, key, key_pos, value)?;
            push_field(&mut fields, field)?;
        }
        Ok(Node::Map(fields))
    }

    fn list(&mut self, depth: usize) -> Result<Node<'a>, Error> {
        let mut items = Vec::new();
        while let Some(l) = self.peek() {
            if l.depth < depth {
                break;
            }
            if l.depth > depth {
                return Err(Error::new(
                    code::INDENT,
                    Pos::new(l.pos.line, 1),
                    "indented deeper than the list item before it; an item's other keys line up with its first key",
                ));
            }
            if !l.dash {
                return Err(Error::new(
                    code::SYNTAX,
                    l.pos,
                    "a key among list items; a block holds either keys or '- ' items",
                ));
            }
            let line = self.take();
            let value = match line.body {
                Body::Value(text) => Node::Text(text),
                Body::Key(key, key_pos, value) => {
                    // `- key: ...` starts a mapping whose keys sit one level deeper than the `-`.
                    let first = self.field(depth + 1, key, key_pos, value)?;
                    self.map(depth + 1, vec![first])?
                }
            };
            items.push(Item {
                pos: line.pos,
                value,
            });
        }
        Ok(Node::List(items))
    }

    fn field(
        &mut self,
        depth: usize,
        key: &'a str,
        key_pos: Pos,
        value: Option<Text<'a>>,
    ) -> Result<Field<'a>, Error> {
        let value = match value {
            Some(text) => Node::Text(text),
            None => self.child(depth + 1, key, key_pos)?,
        };
        Ok(Field {
            key,
            pos: key_pos,
            value,
        })
    }

    fn take(&mut self) -> Line<'a> {
        let i = self.at;
        self.at += 1;
        // Lines are taken in order and each once; replace with a cheap placeholder rather than shifting the vector.
        std::mem::replace(
            &mut self.lines[i],
            Line {
                depth: 0,
                pos: Pos::default(),
                dash: false,
                body: Body::Key("", Pos::default(), None),
            },
        )
    }
}

fn push_field<'a>(fields: &mut Vec<Field<'a>>, field: Field<'a>) -> Result<(), Error> {
    if let Some(first) = fields.iter().find(|f| f.key == field.key) {
        return Err(Error::new(
            code::DUPLICATE_KEY,
            field.pos,
            format!(
                "'{}' is already given at line {} in this block",
                field.key, first.pos.line
            ),
        ));
    }
    fields.push(field);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(v: &str, line: u32, col: u32) -> Node<'_> {
        Node::Text(Text {
            value: Cow::Borrowed(v),
            quoted: false,
            pos: Pos::new(line, col),
        })
    }

    fn err(src: &str) -> (&'static str, Pos) {
        let e = parse(src).unwrap_err();
        (e.code, e.pos)
    }

    #[test]
    fn parses_every_entry_form() {
        let src = "# head\nname: pim\nlibs:\n  - contracts\n  - infrastructure\nconsumes:\n  - from: partners # c\n    mode: sync\n    nested:\n      deep: \"a \\\"q\\\" \\\\\"\n\nslo:\n  latency: p99 50ms\n";
        let root = parse(src).unwrap();
        let fields = root.as_map().unwrap();
        assert_eq!(
            fields.iter().map(|f| f.key).collect::<Vec<_>>(),
            ["name", "libs", "consumes", "slo"]
        );
        assert_eq!(fields[0].value, text("pim", 2, 7));
        let libs = fields[1].value.as_list().unwrap();
        assert_eq!(libs.len(), 2);
        assert_eq!(libs[1].value, text("infrastructure", 5, 5));
        assert_eq!(libs[1].pos, Pos::new(5, 3));
        let item = libs_map(&fields[2].value);
        assert_eq!(item[0].key, "from");
        assert_eq!(item[0].value, text("partners", 7, 11));
        assert_eq!(item[1].pos, Pos::new(8, 5));
        let deep = item[2].value.as_map().unwrap()[0].value.as_text().unwrap();
        assert_eq!(deep.value, "a \"q\" \\");
        assert!(deep.quoted);
        assert_eq!(
            fields[3].value.as_map().unwrap()[0].value,
            text("p99 50ms", 13, 12)
        );
    }

    fn libs_map<'a>(n: &'a Node<'a>) -> &'a [Field<'a>] {
        n.as_list().unwrap()[0].value.as_map().unwrap()
    }

    #[test]
    fn crlf_comments_trailing_spaces_and_quoted_borrowing() {
        let root =
            parse("a: x y   \r\nb: \"plain\"  # c\r\nc: v#1 #c\r\nd:   # opens\r\n  e: 1\r\n")
                .unwrap();
        let f = root.as_map().unwrap();
        assert_eq!(f[0].value.as_text().unwrap().value, "x y");
        let b = f[1].value.as_text().unwrap();
        assert!(matches!(b.value, Cow::Borrowed("plain")));
        assert_eq!(f[2].value.as_text().unwrap().value, "v#1");
        assert_eq!(f[3].value.as_map().unwrap()[0].key, "e");
    }

    #[test]
    fn non_ascii_text_is_kept_byte_for_byte() {
        let root = parse("context: Caf\u{e9} \u{2014} \"x\"\nq: \"\u{e9}\t\"\n").unwrap();
        let f = root.as_map().unwrap();
        assert_eq!(
            f[0].value.as_text().unwrap().value,
            "Caf\u{e9} \u{2014} \"x\""
        );
        assert_eq!(f[1].value.as_text().unwrap().value, "\u{e9}\t");
    }

    #[test]
    fn empty_and_comment_only_files_are_empty_maps() {
        assert_eq!(parse("").unwrap(), Node::Map(Vec::new()));
        assert_eq!(parse("\n# x\n   \n").unwrap(), Node::Map(Vec::new()));
    }

    #[test]
    fn tabs_are_errors_outside_quoted_text() {
        assert_eq!(err("a:\n\tb: 1\n"), (code::TAB, Pos::new(2, 1)));
        assert_eq!(err("a: x\ty\n"), (code::TAB, Pos::new(1, 5)));
        assert_eq!(err("a: \"x\" #\tc\n"), (code::TAB, Pos::new(1, 9)));
        assert_eq!(err("# a\tb\n"), (code::TAB, Pos::new(1, 4)));
        assert_eq!(err("a: x\t\n"), (code::TAB, Pos::new(1, 5)));
    }

    #[test]
    fn indentation_errors() {
        assert_eq!(err("a:\n   b: 1\n"), (code::INDENT, Pos::new(2, 1)));
        assert_eq!(err("  a: 1\n"), (code::INDENT, Pos::new(1, 1)));
        assert_eq!(err("a:\n    b: 1\n"), (code::INDENT, Pos::new(2, 1)));
        assert_eq!(err("a: 1\n  b: 1\n"), (code::INDENT, Pos::new(2, 1)));
        assert_eq!(
            err("l:\n  - a: 1\n      b: 2\n"),
            (code::INDENT, Pos::new(3, 1))
        );
        let deep = (0..=MAX_DEPTH + 1)
            .map(|d| format!("{}k:\n", "  ".repeat(d)))
            .collect::<String>();
        assert_eq!(err(&deep).0, code::INDENT);
    }

    #[test]
    fn syntax_errors() {
        assert_eq!(err("a:  b\n"), (code::SYNTAX, Pos::new(1, 4)));
        assert_eq!(err("a:b\n"), (code::SYNTAX, Pos::new(1, 3)));
        assert_eq!(err("A: b\n"), (code::SYNTAX, Pos::new(1, 1)));
        assert_eq!(err("just text\n"), (code::SYNTAX, Pos::new(1, 1)));
        assert_eq!(err("l:\n  -x\n"), (code::SYNTAX, Pos::new(2, 3)));
        assert_eq!(err("l:\n  -\n"), (code::SYNTAX, Pos::new(2, 3)));
        assert_eq!(err("l:\n  -  x\n"), (code::SYNTAX, Pos::new(2, 3)));
        assert_eq!(err("a:\n"), (code::SYNTAX, Pos::new(1, 1)));
        assert_eq!(err("a:\nb: 1\n"), (code::SYNTAX, Pos::new(1, 1)));
        assert_eq!(err("a: \"x\n"), (code::SYNTAX, Pos::new(1, 4)));
        assert_eq!(err("a: \"x\\n\"\n"), (code::SYNTAX, Pos::new(1, 6)));
        assert_eq!(err("a: \"x\" y\n"), (code::SYNTAX, Pos::new(1, 7)));
        assert_eq!(err("a: \"x\"#c\n"), (code::SYNTAX, Pos::new(1, 7)));
        assert_eq!(err("l:\n  - a\n  b: 1\n"), (code::SYNTAX, Pos::new(3, 3)));
        assert_eq!(err("l:\n  b: 1\n  - a\n"), (code::SYNTAX, Pos::new(3, 3)));
        assert_eq!(
            err("l:\n  - from: x\n    - y\n"),
            (code::SYNTAX, Pos::new(3, 5))
        );
    }

    #[test]
    fn duplicate_keys_in_one_block() {
        assert_eq!(
            err("a: 1\nb: 2\na: 3\n"),
            (code::DUPLICATE_KEY, Pos::new(3, 1))
        );
        assert_eq!(
            err("l:\n  - a: 1\n    a: 2\n"),
            (code::DUPLICATE_KEY, Pos::new(3, 5))
        );
        // The same key in different blocks is fine.
        assert!(parse("l:\n  - a: 1\n  - a: 2\nm:\n  a: 1\n").is_ok());
    }

    #[test]
    fn a_root_list_parses_for_the_schema_to_reject() {
        assert!(parse("- a\n- b\n").unwrap().as_list().is_some());
    }
}
