//! A subset of XML 1.0 (<https://www.w3.org/TR/xml/>), enough for MSBuild project files, read with the standard
//! library only. It fails closed: input outside the subset is an error, never skipped.
//!
//! Accepted: an optional UTF-8 byte-order mark; an optional XML declaration (`<?xml ...?>`) at the very start;
//! comments; one root element; elements with attributes in single or double quotes; character data; and the five
//! predefined entities (`&lt;`, `&gt;`, `&amp;`, `&quot;`, `&apos;`). Names are ASCII: a letter or `_`, then letters,
//! digits, `_`, `-`, `.` and `:`.
//!
//! Rejected as `unsupported` (well-formed XML this reader does not evaluate): a document type declaration, any other
//! processing instruction, CDATA sections, character references (`&#...;`) and non-ASCII names. Rejected as
//! `syntax`: anything that is not well-formed in the subset, such as a mismatched end tag, a duplicate attribute,
//! `<` in an attribute value, `--` inside a comment or `]]>` in character data.

use decl_lex::{Error, Pos};

use crate::code;

/// The deepest element nesting accepted. MSBuild project files nest a few levels; the limit bounds recursion.
pub const MAX_DEPTH: usize = 64;

/// An element: its name, attributes in source order, child elements and where its start tag begins. Character data
/// is checked but not kept: MSBuild's project references live in attributes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    pub name: String,
    pub attrs: Vec<Attr>,
    pub children: Vec<Element>,
    pub pos: Pos,
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&Attr> {
        self.attrs.iter().find(|a| a.name == name)
    }
}

/// An attribute, with its value after entity replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    pub name: String,
    pub value: String,
    pub pos: Pos,
}

/// Parses a whole document into its root element.
pub fn parse(text: &str) -> Result<Element, Error> {
    let mut p = Parser {
        b: text.as_bytes(),
        i: 0,
    };
    if text.starts_with('\u{FEFF}') {
        p.i = 3;
    }
    if p.starts_with(b"<?xml") && p.b.get(p.i + 5).is_some_and(|c| is_space(*c)) {
        p.declaration()?;
    }
    p.misc()?;
    if !p.starts_with(b"<") {
        return Err(p.error(code::SYNTAX, "expected the root element"));
    }
    let root = p.element(1)?;
    p.misc()?;
    if p.i < p.b.len() {
        return Err(p.error(
            code::SYNTAX,
            "only comments and white space may follow the root element",
        ));
    }
    Ok(root)
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r' | b'\n')
}

fn is_name_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn is_name_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':')
}

impl<'a> Parser<'a> {
    fn pos_at(&self, at: usize) -> Pos {
        let before = &self.b[..at.min(self.b.len())];
        let line = before.iter().filter(|&&c| c == b'\n').count() + 1;
        let start = before
            .iter()
            .rposition(|&c| c == b'\n')
            .map_or(0, |p| p + 1);
        Pos::new(sat(line), sat(before.len() - start + 1))
    }

    fn error(&self, code: &'static str, message: impl Into<String>) -> Error {
        Error::new(code, self.pos_at(self.i), message)
    }

    fn error_at(&self, at: usize, code: &'static str, message: impl Into<String>) -> Error {
        Error::new(code, self.pos_at(at), message)
    }

    fn starts_with(&self, s: &[u8]) -> bool {
        self.b[self.i..].starts_with(s)
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn skip_space(&mut self) -> bool {
        let start = self.i;
        while self.peek().is_some_and(is_space) {
            self.i += 1;
        }
        self.i > start
    }

    /// `<?xml ...?>`: checked for its closing `?>` only; its version and encoding are not evaluated (the file is
    /// read as UTF-8 in every case).
    fn declaration(&mut self) -> Result<(), Error> {
        let start = self.i;
        self.i += 2;
        match find(&self.b[self.i..], b"?>") {
            Some(n) => {
                let body = &self.b[self.i..self.i + n];
                if body.contains(&b'<') {
                    return Err(self.error_at(
                        start,
                        code::SYNTAX,
                        "the XML declaration is not closed with ?>",
                    ));
                }
                self.i += n + 2;
                Ok(())
            }
            None => Err(self.error_at(
                start,
                code::SYNTAX,
                "the XML declaration is not closed with ?>",
            )),
        }
    }

    /// White space, comments, and the constructs this reader rejects, between top-level items.
    fn misc(&mut self) -> Result<(), Error> {
        loop {
            self.skip_space();
            if self.starts_with(b"<!--") {
                self.comment()?;
            } else if self.starts_with(b"<!DOCTYPE") {
                return Err(self.error(
                    code::UNSUPPORTED,
                    "a document type declaration is not supported",
                ));
            } else if self.starts_with(b"<?") {
                return Err(self.error(
                    code::UNSUPPORTED,
                    "a processing instruction is not supported (only the XML declaration, at the very start)",
                ));
            } else {
                return Ok(());
            }
        }
    }

    /// `<!-- ... -->`, which may not contain `--` (XML 1.0, section 2.5).
    fn comment(&mut self) -> Result<(), Error> {
        let start = self.i;
        self.i += 4;
        match find(&self.b[self.i..], b"--") {
            Some(n) if self.b[self.i + n..].starts_with(b"-->") => {
                self.i += n + 3;
                Ok(())
            }
            Some(n) => Err(self.error_at(self.i + n, code::SYNTAX, "a comment may not contain --")),
            None => Err(self.error_at(start, code::SYNTAX, "the comment is not closed with -->")),
        }
    }

    fn name(&mut self) -> Result<String, Error> {
        let start = self.i;
        match self.peek() {
            Some(c) if is_name_start(c) => self.i += 1,
            Some(c) if c >= 0x80 => {
                return Err(self.error(code::UNSUPPORTED, "non-ASCII names are not supported"));
            }
            _ => return Err(self.error(code::SYNTAX, "expected a name")),
        }
        while let Some(c) = self.peek() {
            if is_name_char(c) {
                self.i += 1;
            } else if c >= 0x80 {
                return Err(self.error(code::UNSUPPORTED, "non-ASCII names are not supported"));
            } else {
                break;
            }
        }
        Ok(String::from_utf8_lossy(&self.b[start..self.i]).into_owned())
    }

    /// One element, starting at its `<`.
    fn element(&mut self, depth: usize) -> Result<Element, Error> {
        let start = self.i;
        if depth > MAX_DEPTH {
            return Err(self.error(
                code::SYNTAX,
                format!("elements are nested more than {MAX_DEPTH} deep"),
            ));
        }
        self.i += 1;
        let name = self.name()?;
        let mut el = Element {
            name,
            attrs: Vec::new(),
            children: Vec::new(),
            pos: self.pos_at(start),
        };
        loop {
            let spaced = self.skip_space();
            match self.peek() {
                Some(b'/') => {
                    if self.b.get(self.i + 1) != Some(&b'>') {
                        return Err(
                            self.error(code::SYNTAX, "expected /> to close the empty element")
                        );
                    }
                    self.i += 2;
                    return Ok(el);
                }
                Some(b'>') => {
                    self.i += 1;
                    break;
                }
                Some(_) if spaced => {
                    let attr = self.attribute()?;
                    if el.attrs.iter().any(|a| a.name == attr.name) {
                        return Err(Error::new(
                            code::SYNTAX,
                            attr.pos,
                            format!("the attribute {} is given twice", attr.name),
                        ));
                    }
                    el.attrs.push(attr);
                }
                Some(_) => return Err(self.error(code::SYNTAX, "expected white space, > or />")),
                None => return Err(self.error(code::SYNTAX, "the start tag is not closed")),
            }
        }
        self.content(&mut el, depth)?;
        Ok(el)
    }

    fn attribute(&mut self) -> Result<Attr, Error> {
        let pos = self.pos_at(self.i);
        let name = self.name()?;
        self.skip_space();
        if self.peek() != Some(b'=') {
            return Err(self.error(
                code::SYNTAX,
                format!("expected = after the attribute name {name}"),
            ));
        }
        self.i += 1;
        self.skip_space();
        let quote = match self.peek() {
            Some(q @ (b'"' | b'\'')) => q,
            _ => return Err(self.error(code::SYNTAX, "expected a quoted attribute value")),
        };
        self.i += 1;
        let mut value = String::new();
        loop {
            match self.peek() {
                None => return Err(self.error(code::SYNTAX, "the attribute value is not closed")),
                Some(c) if c == quote => {
                    self.i += 1;
                    break;
                }
                Some(b'<') => {
                    return Err(self.error(code::SYNTAX, "an attribute value may not contain <"));
                }
                Some(b'&') => value.push(self.entity()?),
                Some(_) => {
                    let run = self.b[self.i..]
                        .iter()
                        .position(|&c| c == quote || c == b'<' || c == b'&')
                        .unwrap_or(self.b.len() - self.i);
                    value.push_str(&String::from_utf8_lossy(&self.b[self.i..self.i + run]));
                    self.i += run;
                }
            }
        }
        Ok(Attr { name, value, pos })
    }

    /// One of the five predefined entities. Character references are not supported.
    fn entity(&mut self) -> Result<char, Error> {
        const ENTITIES: [(&[u8], char); 5] = [
            (b"&lt;", '<'),
            (b"&gt;", '>'),
            (b"&amp;", '&'),
            (b"&quot;", '"'),
            (b"&apos;", '\''),
        ];
        for (text, c) in ENTITIES {
            if self.starts_with(text) {
                self.i += text.len();
                return Ok(c);
            }
        }
        if self.starts_with(b"&#") {
            return Err(self.error(
                code::UNSUPPORTED,
                "character references (&#...;) are not supported",
            ));
        }
        Err(self.error(
            code::SYNTAX,
            "& must start one of the entities &lt; &gt; &amp; &quot; &apos;",
        ))
    }

    /// Character data, comments and child elements, up to the matching end tag.
    fn content(&mut self, el: &mut Element, depth: usize) -> Result<(), Error> {
        loop {
            match self.peek() {
                None => {
                    return Err(Error::new(
                        code::SYNTAX,
                        el.pos,
                        format!("the element {} is not closed", el.name),
                    ));
                }
                Some(b'<') => {
                    if self.starts_with(b"</") {
                        let at = self.i;
                        self.i += 2;
                        let name = self.name()?;
                        self.skip_space();
                        if self.peek() != Some(b'>') {
                            return Err(self.error(code::SYNTAX, "expected > to close the end tag"));
                        }
                        self.i += 1;
                        if name != el.name {
                            return Err(self.error_at(
                                at,
                                code::SYNTAX,
                                format!(
                                    "the end tag {name} does not match the start tag {}",
                                    el.name
                                ),
                            ));
                        }
                        return Ok(());
                    } else if self.starts_with(b"<!--") {
                        self.comment()?;
                    } else if self.starts_with(b"<![CDATA[") {
                        return Err(
                            self.error(code::UNSUPPORTED, "CDATA sections are not supported")
                        );
                    } else if self.starts_with(b"<!") {
                        return Err(self.error(
                            code::UNSUPPORTED,
                            "declarations inside elements are not supported",
                        ));
                    } else if self.starts_with(b"<?") {
                        return Err(self.error(
                            code::UNSUPPORTED,
                            "a processing instruction is not supported",
                        ));
                    } else {
                        let child = self.element(depth + 1)?;
                        el.children.push(child);
                    }
                }
                Some(b'&') => {
                    self.entity()?;
                }
                Some(_) => {
                    if self.starts_with(b"]]>") {
                        return Err(
                            self.error(code::SYNTAX, "]]> may not appear in character data")
                        );
                    }
                    self.i += 1;
                }
            }
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn sat(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err(text: &str) -> (&'static str, Pos) {
        let e = parse(text).unwrap_err();
        (e.code, e.pos)
    }

    #[test]
    fn reads_elements_attributes_and_entities() {
        let root = parse(
            "\u{FEFF}<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<!-- c -->\n<Project Sdk='A.B'>\n  <ItemGroup>\n    <R Include=\"a&amp;b &lt;&gt;&quot;&apos;\" X = 'y' />\n  </ItemGroup>\n  <P>text &amp; more</P>\n</Project>\n<!-- after -->\n",
        )
        .unwrap();
        assert_eq!(root.name, "Project");
        assert_eq!(root.attr("Sdk").unwrap().value, "A.B");
        assert_eq!(root.pos, Pos::new(3, 1));
        let r = &root.children[0].children[0];
        assert_eq!(r.attr("Include").unwrap().value, "a&b <>\"'");
        assert_eq!(r.attr("Include").unwrap().pos, Pos::new(5, 8));
        assert_eq!(r.attr("X").unwrap().value, "y");
        assert_eq!(root.children[1].name, "P");
    }

    #[test]
    fn rejects_malformed_input() {
        assert_eq!(err("<a></b>"), (code::SYNTAX, Pos::new(1, 4)));
        assert_eq!(err("<a x='1' x='2'/>").0, code::SYNTAX);
        assert_eq!(err("<a x='<'/>").0, code::SYNTAX);
        assert_eq!(err("<a><!-- a -- b --></a>").0, code::SYNTAX);
        assert_eq!(err("<a>]]></a>").0, code::SYNTAX);
        assert_eq!(err("<a>&nbsp;</a>").0, code::SYNTAX);
        assert_eq!(err("<a x='1'y='2'/>").0, code::SYNTAX);
        assert_eq!(err("<a/><b/>").0, code::SYNTAX);
        assert_eq!(err("<a>").0, code::SYNTAX);
        assert_eq!(err("").0, code::SYNTAX);
        assert_eq!(err("<a x=1/>").0, code::SYNTAX);
    }

    #[test]
    fn rejects_what_it_does_not_evaluate() {
        assert_eq!(err("<!DOCTYPE a><a/>").0, code::UNSUPPORTED);
        assert_eq!(err("<a/><?pi x?>").0, code::UNSUPPORTED);
        assert_eq!(err("<a><![CDATA[x]]></a>").0, code::UNSUPPORTED);
        assert_eq!(err("<a x='&#65;'/>").0, code::UNSUPPORTED);
        assert_eq!(err("<caf\u{e9}/>").0, code::UNSUPPORTED);
    }

    #[test]
    fn limits_depth() {
        let deep = "<a>".repeat(MAX_DEPTH) + &"</a>".repeat(MAX_DEPTH);
        assert!(parse(&deep).is_ok());
        let deeper = "<a>".repeat(MAX_DEPTH + 1) + &"</a>".repeat(MAX_DEPTH + 1);
        assert_eq!(err(&deeper).0, code::SYNTAX);
    }
}
