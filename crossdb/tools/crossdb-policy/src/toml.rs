//! A small TOML reader for Cargo manifests and Cargo.lock, written with the standard library only (rule 12).
//!
//! It reads the subset of TOML 1.0 (<https://toml.io/en/v1.0.0>) that Cargo files use: comments, `[table]` and
//! `[[array-of-tables]]` headers, bare, quoted and dotted keys, basic and literal strings (single- and multi-line),
//! integers, floats, booleans, arrays and inline tables. Anything else (dates and times, for example) is an error,
//! so the gates fail closed: a file the reader cannot fully understand is never treated as clean.

use std::collections::BTreeMap;
use std::fmt;

/// A TOML value. Every table entry remembers the 1-based line it was defined on, for error messages.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    String(String),
    Integer(i64),
    Float(f64),
    Boolean(bool),
    Array(Vec<Value>),
    Table(Table),
}

/// A table: keys in sorted order, each with its value and the line that defined it.
pub type Table = BTreeMap<String, Entry>;

/// One table entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub value: Value,
    pub line: usize,
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_table(&self) -> Option<&Table> {
        match self {
            Value::Table(t) => Some(t),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Boolean(b) => Some(*b),
            _ => None,
        }
    }

    /// The TOML type name, for error messages.
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::String(_) => "string",
            Value::Integer(_) => "integer",
            Value::Float(_) => "float",
            Value::Boolean(_) => "boolean",
            Value::Array(_) => "array",
            Value::Table(_) => "table",
        }
    }
}

/// Looks up a dotted path of keys, such as `["package", "metadata", "crossdb", "layer"]`.
pub fn lookup<'a>(table: &'a Table, path: &[&str]) -> Option<&'a Entry> {
    let (first, rest) = path.split_first()?;
    let entry = table.get(*first)?;
    if rest.is_empty() {
        Some(entry)
    } else {
        lookup(entry.value.as_table()?, rest)
    }
}

/// A parse error, with the 1-based line it was found on.
#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ParseError {}

/// Parses a whole TOML document into its root table.
pub fn parse(text: &str) -> Result<Table, ParseError> {
    let mut parser = Parser {
        chars: text.chars().collect(),
        pos: 0,
        line: 1,
    };
    parser.document()
}

/// How a table was created, which decides whether a later header may extend it (TOML 1.0, "Table").
#[derive(Clone, Copy, PartialEq)]
enum Origin {
    /// Created by a `[header]`; a second identical header is an error.
    Header,
    /// Created implicitly as the parent of a header or a dotted key; a later header may define it.
    Implicit,
    /// Created by a dotted key inside a table body (`a.b = 1`); a later `[a]` header may not reopen it.
    Dotted,
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    line: usize,
}

impl Parser {
    fn error<T>(&self, message: impl Into<String>) -> Result<T, ParseError> {
        Err(ParseError {
            line: self.line,
            message: message.into(),
        })
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.chars.get(self.pos).copied()?;
        self.pos += 1;
        if c == '\n' {
            self.line += 1;
        }
        Some(c)
    }

    fn starts_with(&self, s: &str) -> bool {
        s.chars()
            .enumerate()
            .all(|(i, c)| self.peek_at(i) == Some(c))
    }

    /// Skips spaces and tabs only.
    fn skip_inline_ws(&mut self) {
        while matches!(self.peek(), Some(' ') | Some('\t')) {
            self.pos += 1;
        }
    }

    /// Skips a comment, if one starts here.
    fn skip_comment(&mut self) {
        if self.peek() == Some('#') {
            while let Some(c) = self.peek() {
                if c == '\n' {
                    break;
                }
                self.pos += 1;
            }
        }
    }

    /// Skips whitespace, newlines and comments (inside arrays and between statements).
    fn skip_ws_comments_newlines(&mut self) {
        loop {
            match self.peek() {
                Some(' ') | Some('\t') | Some('\r') | Some('\n') => {
                    self.bump();
                }
                Some('#') => self.skip_comment(),
                _ => return,
            }
        }
    }

    /// After a statement: optional whitespace and comment, then a newline or the end of the file.
    fn end_of_line(&mut self) -> Result<(), ParseError> {
        self.skip_inline_ws();
        self.skip_comment();
        match self.peek() {
            None => Ok(()),
            Some('\n') => {
                self.bump();
                Ok(())
            }
            Some('\r') if self.peek_at(1) == Some('\n') => {
                self.bump();
                self.bump();
                Ok(())
            }
            Some(c) => self.error(format!(
                "unexpected '{c}' after a value; expected the end of the line"
            )),
        }
    }

    fn document(&mut self) -> Result<Table, ParseError> {
        let mut root = Table::new();
        let mut origins: BTreeMap<Vec<String>, Origin> = BTreeMap::new();
        // The path of the table that key/value lines currently go into. For an array of tables it points at the
        // last element, which `current_table` resolves.
        let mut current: Vec<String> = Vec::new();
        loop {
            self.skip_ws_comments_newlines();
            let Some(c) = self.peek() else { break };
            if c == '[' {
                let line = self.line;
                let is_array = self.peek_at(1) == Some('[');
                self.bump();
                if is_array {
                    self.bump();
                }
                self.skip_inline_ws();
                let path = self.key_path()?;
                self.skip_inline_ws();
                if is_array {
                    if !(self.peek() == Some(']') && self.peek_at(1) == Some(']')) {
                        return self.error("expected ']]' to close an array-of-tables header");
                    }
                    self.bump();
                    self.bump();
                } else {
                    if self.peek() != Some(']') {
                        return self.error("expected ']' to close a table header");
                    }
                    self.bump();
                }
                self.end_of_line()?;
                if is_array {
                    self.open_array_table(&mut root, &mut origins, &path, line)?;
                } else {
                    self.open_table(&mut root, &mut origins, &path, line)?;
                }
                current = path;
            } else {
                let line = self.line;
                let key = self.key_path()?;
                self.skip_inline_ws();
                if self.peek() != Some('=') {
                    return self.error(format!("expected '=' after the key '{}'", key.join(".")));
                }
                self.bump();
                self.skip_inline_ws();
                let value = self.value()?;
                self.end_of_line()?;
                let table = current_table(&mut root, &current)
                    .map_err(|m| ParseError { line, message: m })?;
                insert_dotted(table, &key, value, line, &mut origins, &current)
                    .map_err(|m| ParseError { line, message: m })?;
            }
        }
        Ok(root)
    }

    fn open_table(
        &self,
        root: &mut Table,
        origins: &mut BTreeMap<Vec<String>, Origin>,
        path: &[String],
        line: usize,
    ) -> Result<(), ParseError> {
        let fail = |message: String| ParseError { line, message };
        let mut table = root;
        for (i, key) in path.iter().enumerate() {
            let prefix = path[..=i].to_vec();
            let last = i + 1 == path.len();
            let entry = table.entry(key.clone()).or_insert_with(|| {
                origins.insert(prefix.clone(), Origin::Implicit);
                Entry {
                    value: Value::Table(Table::new()),
                    line,
                }
            });
            if last {
                if !matches!(entry.value, Value::Table(_)) {
                    return Err(fail(format!("'{key}' is already a value, not a table")));
                }
                match origins.get(&prefix) {
                    Some(Origin::Implicit) => {
                        origins.insert(prefix.clone(), Origin::Header);
                    }
                    _ => {
                        return Err(fail(format!(
                            "the table [{}] is defined twice",
                            path.join(".")
                        )));
                    }
                }
            }
            table = match &mut entry.value {
                Value::Table(t) => t,
                Value::Array(items) if !last => match items.last_mut() {
                    Some(Value::Table(t)) => t,
                    _ => return Err(fail(format!("'{key}' is not a table"))),
                },
                _ => return Err(fail(format!("'{key}' is already a value, not a table"))),
            };
        }
        Ok(())
    }

    fn open_array_table(
        &self,
        root: &mut Table,
        origins: &mut BTreeMap<Vec<String>, Origin>,
        path: &[String],
        line: usize,
    ) -> Result<(), ParseError> {
        let fail = |message: String| ParseError { line, message };
        let (last, parents) = path.split_last().expect("a header has at least one key");
        let mut table = root;
        for (i, key) in parents.iter().enumerate() {
            let prefix = path[..=i].to_vec();
            let entry = table.entry(key.clone()).or_insert_with(|| {
                origins.insert(prefix, Origin::Implicit);
                Entry {
                    value: Value::Table(Table::new()),
                    line,
                }
            });
            table = match &mut entry.value {
                Value::Table(t) => t,
                Value::Array(items) => match items.last_mut() {
                    Some(Value::Table(t)) => t,
                    _ => return Err(fail(format!("'{key}' is not a table"))),
                },
                _ => return Err(fail(format!("'{key}' is already a value, not a table"))),
            };
        }
        let entry = table.entry(last.clone()).or_insert_with(|| Entry {
            value: Value::Array(Vec::new()),
            line,
        });
        match &mut entry.value {
            Value::Array(items) if items.iter().all(|v| matches!(v, Value::Table(_))) => {
                items.push(Value::Table(Table::new()));
                // Sub-tables of the previous element no longer apply to the new one.
                origins.retain(|k, _| !(k.len() > path.len() && k.starts_with(path)));
                Ok(())
            }
            _ => Err(fail(format!(
                "'{}' is not an array of tables",
                path.join(".")
            ))),
        }
    }

    /// Reads `a.b."c d".'e'`.
    fn key_path(&mut self) -> Result<Vec<String>, ParseError> {
        let mut keys = vec![self.simple_key()?];
        loop {
            self.skip_inline_ws();
            if self.peek() == Some('.') {
                self.bump();
                self.skip_inline_ws();
                keys.push(self.simple_key()?);
            } else {
                return Ok(keys);
            }
        }
    }

    fn simple_key(&mut self) -> Result<String, ParseError> {
        match self.peek() {
            Some('"') => {
                if self.starts_with("\"\"\"") {
                    return self.error("a multi-line string cannot be a key");
                }
                self.basic_string()
            }
            Some('\'') => {
                if self.starts_with("'''") {
                    return self.error("a multi-line string cannot be a key");
                }
                self.literal_string()
            }
            _ => {
                let start = self.pos;
                while let Some(c) = self.peek() {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                if self.pos == start {
                    return match self.peek() {
                        Some(c) => self.error(format!("expected a key, found '{c}'")),
                        None => self.error("expected a key, found the end of the file"),
                    };
                }
                Ok(self.chars[start..self.pos].iter().collect())
            }
        }
    }

    fn value(&mut self) -> Result<Value, ParseError> {
        match self.peek() {
            Some('"') => {
                if self.starts_with("\"\"\"") {
                    self.multiline_basic_string().map(Value::String)
                } else {
                    self.basic_string().map(Value::String)
                }
            }
            Some('\'') => {
                if self.starts_with("'''") {
                    self.multiline_literal_string().map(Value::String)
                } else {
                    self.literal_string().map(Value::String)
                }
            }
            Some('[') => self.array(),
            Some('{') => self.inline_table(),
            Some('t') if self.starts_with("true") => {
                self.pos += 4;
                Ok(Value::Boolean(true))
            }
            Some('f') if self.starts_with("false") => {
                self.pos += 5;
                Ok(Value::Boolean(false))
            }
            Some(c) if c.is_ascii_digit() || c == '+' || c == '-' || c == 'i' || c == 'n' => {
                self.number()
            }
            Some(c) => self.error(format!("unexpected '{c}' where a value was expected")),
            None => self.error("expected a value, found the end of the file"),
        }
    }

    fn number(&mut self) -> Result<Value, ParseError> {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.' | '_' | ':') {
                self.pos += 1;
            } else {
                break;
            }
        }
        let token: String = self.chars[start..self.pos].iter().collect();
        if token.contains(':') || (token.len() >= 10 && token.as_bytes().get(4) == Some(&b'-')) {
            return self.error(format!(
                "dates and times are not supported by this reader: '{token}'"
            ));
        }
        let digits: String = token.chars().filter(|&c| c != '_').collect();
        if let Some(hex) = digits.strip_prefix("0x") {
            return i64::from_str_radix(hex, 16)
                .map(Value::Integer)
                .or_else(|_| self.error(format!("invalid hexadecimal integer '{token}'")));
        }
        if let Some(oct) = digits.strip_prefix("0o") {
            return i64::from_str_radix(oct, 8)
                .map(Value::Integer)
                .or_else(|_| self.error(format!("invalid octal integer '{token}'")));
        }
        if let Some(bin) = digits.strip_prefix("0b") {
            return i64::from_str_radix(bin, 2)
                .map(Value::Integer)
                .or_else(|_| self.error(format!("invalid binary integer '{token}'")));
        }
        if let Ok(i) = digits.parse::<i64>() {
            return Ok(Value::Integer(i));
        }
        let float = match digits.as_str() {
            "inf" | "+inf" => Some(f64::INFINITY),
            "-inf" => Some(f64::NEG_INFINITY),
            "nan" | "+nan" | "-nan" => Some(f64::NAN),
            _ => digits.parse::<f64>().ok(),
        };
        match float {
            Some(f) => Ok(Value::Float(f)),
            None => self.error(format!("invalid number '{token}'")),
        }
    }

    fn array(&mut self) -> Result<Value, ParseError> {
        self.bump(); // [
        let mut items = Vec::new();
        loop {
            self.skip_ws_comments_newlines();
            if self.peek() == Some(']') {
                self.bump();
                return Ok(Value::Array(items));
            }
            items.push(self.value()?);
            self.skip_ws_comments_newlines();
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some(']') => {
                    self.bump();
                    return Ok(Value::Array(items));
                }
                Some(c) => {
                    return self.error(format!("expected ',' or ']' in an array, found '{c}'"));
                }
                None => return self.error("unterminated array"),
            }
        }
    }

    fn inline_table(&mut self) -> Result<Value, ParseError> {
        self.bump(); // {
        let mut table = Table::new();
        let mut origins = BTreeMap::new();
        self.skip_inline_ws();
        if self.peek() == Some('}') {
            self.bump();
            return Ok(Value::Table(table));
        }
        loop {
            self.skip_inline_ws();
            let line = self.line;
            let key = self.key_path()?;
            self.skip_inline_ws();
            if self.peek() != Some('=') {
                return self.error(format!("expected '=' after the key '{}'", key.join(".")));
            }
            self.bump();
            self.skip_inline_ws();
            let value = self.value()?;
            insert_dotted(&mut table, &key, value, line, &mut origins, &[])
                .map_err(|m| ParseError { line, message: m })?;
            self.skip_inline_ws();
            match self.peek() {
                Some(',') => {
                    self.bump();
                }
                Some('}') => {
                    self.bump();
                    return Ok(Value::Table(table));
                }
                Some(c) => {
                    return self.error(format!(
                        "expected ',' or '}}' in an inline table, found '{c}'"
                    ));
                }
                None => return self.error("unterminated inline table"),
            }
        }
    }

    fn escape(&mut self, out: &mut String) -> Result<(), ParseError> {
        match self.bump() {
            Some('b') => out.push('\u{8}'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('f') => out.push('\u{c}'),
            Some('r') => out.push('\r'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some(u @ ('u' | 'U')) => {
                let len = if u == 'u' { 4 } else { 8 };
                let mut hex = String::new();
                for _ in 0..len {
                    match self.bump() {
                        Some(c) if c.is_ascii_hexdigit() => hex.push(c),
                        _ => return self.error("invalid unicode escape"),
                    }
                }
                let code = u32::from_str_radix(&hex, 16).expect("hex digits");
                match char::from_u32(code) {
                    Some(c) => out.push(c),
                    None => return self.error(format!("invalid unicode scalar value U+{hex}")),
                }
            }
            Some(c) => return self.error(format!("invalid escape '\\{c}'")),
            None => return self.error("unterminated string"),
        }
        Ok(())
    }

    fn basic_string(&mut self) -> Result<String, ParseError> {
        self.bump(); // "
        let mut out = String::new();
        loop {
            match self.bump() {
                Some('"') => return Ok(out),
                Some('\\') => self.escape(&mut out)?,
                Some('\n') | None => return self.error("unterminated string"),
                Some(c) => out.push(c),
            }
        }
    }

    fn literal_string(&mut self) -> Result<String, ParseError> {
        self.bump(); // '
        let mut out = String::new();
        loop {
            match self.bump() {
                Some('\'') => return Ok(out),
                Some('\n') | None => return self.error("unterminated literal string"),
                Some(c) => out.push(c),
            }
        }
    }

    fn multiline_basic_string(&mut self) -> Result<String, ParseError> {
        self.pos += 3;
        self.skip_first_newline();
        let mut out = String::new();
        loop {
            if self.starts_with("\"\"\"") {
                self.close_multiline('"', &mut out)?;
                return Ok(out);
            }
            match self.bump() {
                Some('\\') => {
                    // A line-ending backslash trims the newline and the whitespace that follows.
                    let mut look = self.pos;
                    while matches!(self.chars.get(look), Some(' ') | Some('\t')) {
                        look += 1;
                    }
                    if matches!(self.chars.get(look), Some('\n') | Some('\r')) {
                        while matches!(
                            self.peek(),
                            Some(' ') | Some('\t') | Some('\r') | Some('\n')
                        ) {
                            self.bump();
                        }
                    } else {
                        self.escape(&mut out)?;
                    }
                }
                Some(c) => out.push(c),
                None => return self.error("unterminated multi-line string"),
            }
        }
    }

    fn multiline_literal_string(&mut self) -> Result<String, ParseError> {
        self.pos += 3;
        self.skip_first_newline();
        let mut out = String::new();
        loop {
            if self.starts_with("'''") {
                self.close_multiline('\'', &mut out)?;
                return Ok(out);
            }
            match self.bump() {
                Some(c) => out.push(c),
                None => return self.error("unterminated multi-line literal string"),
            }
        }
    }

    /// Consumes the run of 3 to 5 quotes that closes a multi-line string. Up to two quotes directly before the
    /// closing delimiter belong to the content (TOML 1.0, "String").
    fn close_multiline(&mut self, quote: char, out: &mut String) -> Result<(), ParseError> {
        let mut run = 0;
        while self.peek() == Some(quote) {
            self.pos += 1;
            run += 1;
        }
        if run > 5 {
            return self.error("too many quotes at the end of a multi-line string");
        }
        for _ in 3..run {
            out.push(quote);
        }
        Ok(())
    }

    fn skip_first_newline(&mut self) {
        if self.peek() == Some('\n') {
            self.bump();
        } else if self.peek() == Some('\r') && self.peek_at(1) == Some('\n') {
            self.bump();
            self.bump();
        }
    }
}

/// Resolves the table that key/value lines go into after a header. For an array of tables, that is its last element.
fn current_table<'a>(root: &'a mut Table, path: &[String]) -> Result<&'a mut Table, String> {
    let mut table = root;
    for key in path {
        let entry = table
            .get_mut(key)
            .ok_or_else(|| format!("internal: missing table '{key}'"))?;
        table = match &mut entry.value {
            Value::Table(t) => t,
            Value::Array(items) => match items.last_mut() {
                Some(Value::Table(t)) => t,
                _ => return Err(format!("'{key}' is not a table")),
            },
            _ => return Err(format!("'{key}' is not a table")),
        };
    }
    Ok(table)
}

/// Inserts `a.b.c = value` into `table`, creating the intermediate tables (TOML 1.0, "Keys", dotted keys).
fn insert_dotted(
    table: &mut Table,
    key: &[String],
    value: Value,
    line: usize,
    origins: &mut BTreeMap<Vec<String>, Origin>,
    base: &[String],
) -> Result<(), String> {
    let (last, parents) = key.split_last().expect("a key has at least one part");
    let mut table = table;
    let mut prefix = base.to_vec();
    for part in parents {
        prefix.push(part.clone());
        let entry = table.entry(part.clone()).or_insert_with(|| {
            origins.insert(prefix.clone(), Origin::Dotted);
            Entry {
                value: Value::Table(Table::new()),
                line,
            }
        });
        if origins.get(&prefix) == Some(&Origin::Header) {
            return Err(format!(
                "the key '{}' extends the table [{}], which has its own header",
                key.join("."),
                prefix.join(".")
            ));
        }
        table = match &mut entry.value {
            Value::Table(t) => t,
            _ => return Err(format!("'{part}' is already a value, not a table")),
        };
    }
    if table.contains_key(last) {
        return Err(format!("the key '{}' is defined twice", key.join(".")));
    }
    table.insert(last.clone(), Entry { value, line });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &Entry) -> &str {
        v.value.as_str().unwrap()
    }

    #[test]
    fn reads_a_cargo_manifest() {
        let text = r#"
# comment
[package]
name = "crossdb-sys" # trailing comment
version.workspace = true

[package.metadata.crossdb]
layer = 'platform'

[dependencies]
crossdb-prims = { path = "../crossdb-prims" }
other.path = "../other"

[target.'cfg(windows)'.dependencies]
crossdb-io = { path = "../crossdb-io", features = ["a", "b",] }
"#;
        let t = parse(text).unwrap();
        assert_eq!(s(lookup(&t, &["package", "name"]).unwrap()), "crossdb-sys");
        assert_eq!(lookup(&t, &["package", "name"]).unwrap().line, 4);
        assert_eq!(
            lookup(&t, &["package", "version", "workspace"])
                .unwrap()
                .value,
            Value::Boolean(true)
        );
        assert_eq!(
            s(lookup(&t, &["package", "metadata", "crossdb", "layer"]).unwrap()),
            "platform"
        );
        assert_eq!(
            s(lookup(&t, &["dependencies", "crossdb-prims", "path"]).unwrap()),
            "../crossdb-prims"
        );
        assert_eq!(
            s(lookup(&t, &["dependencies", "other", "path"]).unwrap()),
            "../other"
        );
        let io = lookup(
            &t,
            &["target", "cfg(windows)", "dependencies", "crossdb-io"],
        )
        .unwrap();
        assert_eq!(io.line, 15);
        assert_eq!(
            lookup(io.value.as_table().unwrap(), &["features"])
                .unwrap()
                .value,
            Value::Array(vec![Value::String("a".into()), Value::String("b".into())])
        );
    }

    #[test]
    fn reads_a_lock_file_with_arrays_of_tables() {
        let text = r#"
version = 4

[[package]]
name = "a"
version = "0.1.0"

[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "abc"
dependencies = [
 "a",
]
"#;
        let t = parse(text).unwrap();
        assert_eq!(t["version"].value, Value::Integer(4));
        let packages = t["package"].value.as_array().unwrap();
        assert_eq!(packages.len(), 2);
        let serde = packages[1].as_table().unwrap();
        assert_eq!(serde["source"].line, 11);
        assert!(packages[0].as_table().unwrap().get("source").is_none());
    }

    #[test]
    fn reads_strings_numbers_and_escapes() {
        let text = "a = \"x\\ty\\u00e9\"\nb = 'C:\\path'\nc = -1_000\nd = 0x1F\ne = 1.5e3\nf = \"\"\"\nline1\nline2\"\"\"\ng = '''\nraw\\n'''\n";
        let t = parse(text).unwrap();
        assert_eq!(s(&t["a"]), "x\ty\u{e9}");
        assert_eq!(s(&t["b"]), "C:\\path");
        assert_eq!(t["c"].value, Value::Integer(-1000));
        assert_eq!(t["d"].value, Value::Integer(31));
        assert_eq!(t["e"].value, Value::Float(1500.0));
        assert_eq!(s(&t["f"]), "line1\nline2");
        assert_eq!(s(&t["g"]), "raw\\n");
        assert_eq!(t["g"].line, 9);
    }

    #[test]
    fn reads_crlf_line_endings() {
        let t = parse("[a]\r\nb = 1\r\n\r\n[c]\r\nd = \"e\"\r\n").unwrap();
        assert_eq!(lookup(&t, &["c", "d"]).unwrap().line, 5);
    }

    #[test]
    fn rejects_what_it_does_not_understand() {
        for (text, needle) in [
            ("a = 1979-05-27", "dates and times"),
            ("a = 07:32:00", "dates and times"),
            ("a = 1\na = 2", "defined twice"),
            ("[a]\n[a]", "defined twice"),
            ("a = \"open", "unterminated"),
            ("a = [1, 2", "unterminated array"),
            ("a 1", "expected '='"),
            ("a = 1 b", "end of the line"),
            ("[a]\nb = 1\n[a.b]", "already a value"),
            ("a = @", "unexpected '@'"),
        ] {
            let err = parse(text).expect_err(text);
            assert!(err.message.contains(needle), "{text:?}: {err}");
        }
    }

    #[test]
    fn a_header_may_define_an_implicit_parent_once() {
        let t = parse("[a.b]\nx = 1\n[a]\ny = 2\n").unwrap();
        assert_eq!(lookup(&t, &["a", "y"]).unwrap().value, Value::Integer(2));
        assert!(parse("[a.b]\n[a]\n[a]\n").is_err());
    }

    #[test]
    fn dotted_keys_cannot_reopen_a_header_table() {
        let err = parse("[a.b]\nx = 1\n[a]\nb.y = 2\n").unwrap_err();
        assert!(err.message.contains("has its own header"), "{err}");
    }

    #[test]
    fn each_array_table_element_starts_fresh() {
        let t = parse("[[p]]\n[p.q]\nx = 1\n[[p]]\n[p.q]\nx = 2\n").unwrap();
        let p = t["p"].value.as_array().unwrap();
        assert_eq!(p.len(), 2);
        let second = p[1].as_table().unwrap();
        assert_eq!(
            lookup(second, &["q", "x"]).unwrap().value,
            Value::Integer(2)
        );
    }
}
