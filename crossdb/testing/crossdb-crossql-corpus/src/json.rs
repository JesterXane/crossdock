//! A validator for JSON texts as RFC 8259 defines them (<https://www.rfc-editor.org/rfc/rfc8259>), used for the
//! `DOCUMENT '...'` values of the corpus. It builds nothing: it only says whether the text is one JSON text, and
//! where it stops being one. Nesting is limited to [`MAX_DEPTH`] so hostile input can't overflow the stack.
#![forbid(unsafe_code)]

/// The deepest array or object nesting accepted.
pub const MAX_DEPTH: usize = 64;

/// Where and why a text is not JSON (`at` is a byte offset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonError {
    pub at: usize,
    pub message: &'static str,
}

struct P<'a> {
    b: &'a [u8],
    i: usize,
}

impl P<'_> {
    fn ws(&mut self) {
        // RFC 8259 section 2: ws = *( %x20 / %x09 / %x0A / %x0D )
        while matches!(self.b.get(self.i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn fail<T>(&self, message: &'static str) -> Result<T, JsonError> {
        Err(JsonError {
            at: self.i,
            message,
        })
    }

    fn lit(&mut self, word: &[u8]) -> Result<(), JsonError> {
        if self.b[self.i..].starts_with(word) {
            self.i += word.len();
            Ok(())
        } else {
            self.fail("bad literal")
        }
    }

    fn value(&mut self, depth: usize) -> Result<(), JsonError> {
        self.ws();
        match self.b.get(self.i) {
            Some(b'{') => {
                if depth >= MAX_DEPTH {
                    return self.fail("nested too deep");
                }
                self.i += 1;
                self.ws();
                if self.b.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(());
                }
                loop {
                    self.ws();
                    if self.b.get(self.i) != Some(&b'"') {
                        return self.fail("expected a member name");
                    }
                    self.string()?;
                    self.ws();
                    if self.b.get(self.i) != Some(&b':') {
                        return self.fail("expected ':'");
                    }
                    self.i += 1;
                    self.value(depth + 1)?;
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(());
                        }
                        _ => return self.fail("expected ',' or '}'"),
                    }
                }
            }
            Some(b'[') => {
                if depth >= MAX_DEPTH {
                    return self.fail("nested too deep");
                }
                self.i += 1;
                self.ws();
                if self.b.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(());
                }
                loop {
                    self.value(depth + 1)?;
                    self.ws();
                    match self.b.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(());
                        }
                        _ => return self.fail("expected ',' or ']'"),
                    }
                }
            }
            Some(b'"') => self.string(),
            Some(b't') => self.lit(b"true"),
            Some(b'f') => self.lit(b"false"),
            Some(b'n') => self.lit(b"null"),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => self.fail("expected a value"),
        }
    }

    fn digits(&mut self) -> usize {
        let s = self.i;
        while self.b.get(self.i).is_some_and(u8::is_ascii_digit) {
            self.i += 1;
        }
        self.i - s
    }

    // number = [ minus ] int [ frac ] [ exp ]; int = zero / ( digit1-9 *DIGIT )
    fn number(&mut self) -> Result<(), JsonError> {
        if self.b.get(self.i) == Some(&b'-') {
            self.i += 1;
        }
        match self.b.get(self.i) {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                self.digits();
            }
            _ => return self.fail("expected a digit"),
        }
        if self.b.get(self.i) == Some(&b'.') {
            self.i += 1;
            if self.digits() == 0 {
                return self.fail("expected a fraction digit");
            }
        }
        if matches!(self.b.get(self.i), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.b.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if self.digits() == 0 {
                return self.fail("expected an exponent digit");
            }
        }
        Ok(())
    }

    fn hex4(&mut self) -> Result<u32, JsonError> {
        let Some(h) = self.b.get(self.i..self.i + 4) else {
            return self.fail("short \\u escape");
        };
        let s = std::str::from_utf8(h).map_err(|_| JsonError {
            at: self.i,
            message: "bad \\u escape",
        })?;
        let v = u32::from_str_radix(s, 16).map_err(|_| JsonError {
            at: self.i,
            message: "bad \\u escape",
        })?;
        if !s.bytes().all(|c| c.is_ascii_hexdigit()) {
            return self.fail("bad \\u escape");
        }
        self.i += 4;
        Ok(v)
    }

    fn string(&mut self) -> Result<(), JsonError> {
        self.i += 1; // the opening quote
        loop {
            match self.b.get(self.i) {
                None => return self.fail("unterminated string"),
                Some(b'"') => {
                    self.i += 1;
                    return Ok(());
                }
                Some(b'\\') => {
                    self.i += 1;
                    match self.b.get(self.i) {
                        Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => self.i += 1,
                        Some(b'u') => {
                            self.i += 1;
                            let v = self.hex4()?;
                            // A high surrogate must be followed by a low one (RFC 8259 section 7 allows lone
                            // surrogates in the grammar, but they don't encode a character: we reject them).
                            if (0xD800..0xDC00).contains(&v) {
                                if self.b.get(self.i..self.i + 2) != Some(b"\\u") {
                                    return self.fail("lone high surrogate");
                                }
                                self.i += 2;
                                let w = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&w) {
                                    return self.fail("bad low surrogate");
                                }
                            } else if (0xDC00..0xE000).contains(&v) {
                                return self.fail("lone low surrogate");
                            }
                        }
                        _ => return self.fail("bad escape"),
                    }
                }
                Some(&c) if c < 0x20 => return self.fail("control character in string"),
                Some(_) => self.i += 1,
            }
        }
    }
}

/// Checks that `text` is exactly one JSON text (RFC 8259 section 2: `JSON-text = ws value ws`).
pub fn validate(text: &str) -> Result<(), JsonError> {
    let mut p = P {
        b: text.as_bytes(),
        i: 0,
    };
    p.value(0)?;
    p.ws();
    if p.i != p.b.len() {
        return p.fail("text after the value");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_json_texts() {
        for ok in [
            "null",
            " {\"a\" : [1, -0.5e+3, true, false, null, \"x\\u00e9\\ud83d\\ude00\"]} ",
            "[]",
            "{}",
            "\"\"",
            "0",
        ] {
            assert_eq!(validate(ok), Ok(()), "{ok}");
        }
    }

    #[test]
    fn rejects_everything_else_with_an_offset() {
        for (bad, at) in [
            ("", 0),
            ("01", 1),
            ("[1,]", 3),
            ("{\"a\" 1}", 5),
            ("tru", 0),
            ("\"\\x\"", 2),
            ("\"\\ud800\"", 7),
            ("\"a\nb\"", 2),
            ("1 2", 2),
            ("-", 1),
            ("1.", 2),
            ("1e", 2),
        ] {
            assert_eq!(validate(bad).map_err(|e| e.at), Err(at), "{bad:?}");
        }
    }

    #[test]
    fn depth_is_bounded() {
        let deep = "[".repeat(MAX_DEPTH + 1) + &"]".repeat(MAX_DEPTH + 1);
        assert_eq!(validate(&deep).unwrap_err().message, "nested too deep");
        let ok = "[".repeat(MAX_DEPTH) + &"]".repeat(MAX_DEPTH);
        assert_eq!(validate(&ok), Ok(()));
    }
}
