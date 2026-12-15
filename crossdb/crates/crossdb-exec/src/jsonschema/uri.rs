//! URI references for `$id`, `$ref` and `$dynamicRef`: parsing into components and reference resolution by
//! [RFC 3986](https://www.rfc-editor.org/rfc/rfc3986), section 5 (JSON Schema 2020-12 Core, section 8.2: base URIs
//! are resolved per RFC 3986).

/// A URI reference split into its five components (RFC 3986, appendix B's regular expression).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UriRef {
    pub scheme: Option<String>,
    pub authority: Option<String>,
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
}

impl UriRef {
    /// Splits `s` as appendix B does: `^(([^:/?#]+):)?(//([^/?#]*))?([^?#]*)(\?([^#]*))?(#(.*))?`.
    pub fn parse(s: &str) -> UriRef {
        let (rest, fragment) = match s.find('#') {
            Some(i) => (&s[..i], Some(s[i + 1..].to_string())),
            None => (s, None),
        };
        let (rest, query) = match rest.find('?') {
            Some(i) => (&rest[..i], Some(rest[i + 1..].to_string())),
            None => (rest, None),
        };
        let (scheme, rest) = match rest.find([':', '/']) {
            Some(i) if rest.as_bytes()[i] == b':' && i > 0 => {
                (Some(rest[..i].to_string()), &rest[i + 1..])
            }
            _ => (None, rest),
        };
        let (authority, path) = match rest.strip_prefix("//") {
            Some(r) => {
                let end = r.find('/').unwrap_or(r.len());
                (Some(r[..end].to_string()), r[end..].to_string())
            }
            None => (None, rest.to_string()),
        };
        UriRef {
            scheme,
            authority,
            path,
            query,
            fragment,
        }
    }

    /// Whether it is an absolute URI (it has a scheme), ignoring any fragment.
    pub fn is_absolute(&self) -> bool {
        self.scheme.is_some()
    }

    /// Resolves `self`, a reference, against `base` (RFC 3986, section 5.2.2, strict).
    pub fn resolve(&self, base: &UriRef) -> UriRef {
        let r = self;
        let (scheme, authority, path, query);
        if r.scheme.is_some() {
            scheme = r.scheme.clone();
            authority = r.authority.clone();
            path = remove_dot_segments(&r.path);
            query = r.query.clone();
        } else {
            scheme = base.scheme.clone();
            if r.authority.is_some() {
                authority = r.authority.clone();
                path = remove_dot_segments(&r.path);
                query = r.query.clone();
            } else {
                authority = base.authority.clone();
                if r.path.is_empty() {
                    path = base.path.clone();
                    query = r.query.clone().or_else(|| base.query.clone());
                } else {
                    path = if r.path.starts_with('/') {
                        remove_dot_segments(&r.path)
                    } else {
                        remove_dot_segments(&merge(base, &r.path))
                    };
                    query = r.query.clone();
                }
            }
        }
        UriRef {
            scheme,
            authority,
            path,
            query,
            fragment: r.fragment.clone(),
        }
    }

    /// The same URI without its fragment.
    pub fn without_fragment(&self) -> UriRef {
        UriRef {
            fragment: None,
            ..self.clone()
        }
    }
}

impl std::fmt::Display for UriRef {
    /// Recomposition (RFC 3986, section 5.3).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(s) = &self.scheme {
            write!(f, "{s}:")?;
        }
        if let Some(a) = &self.authority {
            write!(f, "//{a}")?;
        }
        f.write_str(&self.path)?;
        if let Some(q) = &self.query {
            write!(f, "?{q}")?;
        }
        if let Some(fr) = &self.fragment {
            write!(f, "#{fr}")?;
        }
        Ok(())
    }
}

/// Section 5.2.3.
fn merge(base: &UriRef, path: &str) -> String {
    if base.authority.is_some() && base.path.is_empty() {
        format!("/{path}")
    } else {
        match base.path.rfind('/') {
            Some(i) => format!("{}{path}", &base.path[..=i]),
            None => path.to_string(),
        }
    }
}

/// Section 5.2.4.
fn remove_dot_segments(path: &str) -> String {
    let mut input = path.to_string();
    let mut output = String::new();
    while !input.is_empty() {
        if let Some(r) = input.strip_prefix("../") {
            input = r.to_string();
        } else if let Some(r) = input.strip_prefix("./") {
            input = r.to_string();
        } else if input.starts_with("/./") {
            input = input[2..].to_string();
        } else if input == "/." {
            input = "/".to_string();
        } else if input.starts_with("/../") || input == "/.." {
            input = if input == "/.." {
                "/".to_string()
            } else {
                input[3..].to_string()
            };
            match output.rfind('/') {
                Some(i) => output.truncate(i),
                None => output.clear(),
            }
        } else if input == "." || input == ".." {
            input.clear();
        } else {
            let start = usize::from(input.starts_with('/'));
            let end = input[start..].find('/').map_or(input.len(), |i| i + start);
            output.push_str(&input[..end]);
            input = input[end..].to_string();
        }
    }
    output
}

/// Decodes `%XX` escapes (RFC 3986, section 2.1) in a fragment; `None` if an escape is malformed or the bytes aren't
/// UTF-8.
pub fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 3986, section 5.4: the normal and abnormal examples against `http://a/b/c/d;p?q`.
    #[test]
    fn rfc3986_examples() {
        let base = UriRef::parse("http://a/b/c/d;p?q");
        for (r, want) in [
            ("g:h", "g:h"),
            ("g", "http://a/b/c/g"),
            ("./g", "http://a/b/c/g"),
            ("g/", "http://a/b/c/g/"),
            ("/g", "http://a/g"),
            ("//g", "http://g"),
            ("?y", "http://a/b/c/d;p?y"),
            ("g?y", "http://a/b/c/g?y"),
            ("#s", "http://a/b/c/d;p?q#s"),
            ("g#s", "http://a/b/c/g#s"),
            ("g?y#s", "http://a/b/c/g?y#s"),
            (";x", "http://a/b/c/;x"),
            ("g;x", "http://a/b/c/g;x"),
            ("g;x?y#s", "http://a/b/c/g;x?y#s"),
            ("", "http://a/b/c/d;p?q"),
            (".", "http://a/b/c/"),
            ("./", "http://a/b/c/"),
            ("..", "http://a/b/"),
            ("../", "http://a/b/"),
            ("../g", "http://a/b/g"),
            ("../..", "http://a/"),
            ("../../", "http://a/"),
            ("../../g", "http://a/g"),
            ("../../../g", "http://a/g"),
            ("../../../../g", "http://a/g"),
            ("/./g", "http://a/g"),
            ("/../g", "http://a/g"),
            ("g.", "http://a/b/c/g."),
            (".g", "http://a/b/c/.g"),
            ("g..", "http://a/b/c/g.."),
            ("..g", "http://a/b/c/..g"),
            ("./../g", "http://a/b/g"),
            ("./g/.", "http://a/b/c/g/"),
            ("g/./h", "http://a/b/c/g/h"),
            ("g/../h", "http://a/b/c/h"),
            ("g;x=1/./y", "http://a/b/c/g;x=1/y"),
            ("g;x=1/../y", "http://a/b/c/y"),
            ("g?y/./x", "http://a/b/c/g?y/./x"),
            ("g?y/../x", "http://a/b/c/g?y/../x"),
            ("g#s/./x", "http://a/b/c/g#s/./x"),
            ("g#s/../x", "http://a/b/c/g#s/../x"),
            ("http:g", "http:g"),
        ] {
            assert_eq!(UriRef::parse(r).resolve(&base).to_string(), want, "{r}");
        }
    }

    #[test]
    fn urns_and_fragments() {
        let base = UriRef::parse("urn:uuid:deadbeef-1234-ffff-ffff-4321feebdaed");
        assert_eq!(
            UriRef::parse("#/$defs/bar").resolve(&base).to_string(),
            "urn:uuid:deadbeef-1234-ffff-ffff-4321feebdaed#/$defs/bar"
        );
        assert_eq!(percent_decode("/a%25b%22").as_deref(), Some("/a%b\""));
        assert_eq!(percent_decode("%2"), None);
    }
}
