//! Routes (decision 10): a method, a path template with `{name}` parameters, and a handler.

/// A parsed path template: `/items/{id}/parts` is `[Lit("items"), Param("id"), Lit("parts")]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Segment {
    Lit(String),
    Param(String),
}

/// Parses a template. Segments are separated by `/`; a parameter is a whole segment `{name}` with a name of
/// lowercase letters, digits and `_`; literal segments may not contain `{`, `}`, `%`, `?` or `#`.
pub(crate) fn parse_template(t: &str) -> Result<Vec<Segment>, String> {
    let rest = t
        .strip_prefix('/')
        .ok_or_else(|| format!("route {t:?} does not start with '/'"))?;
    if rest.is_empty() {
        return Ok(Vec::new());
    }
    let mut out: Vec<Segment> = Vec::new();
    for seg in rest.split('/') {
        if seg.is_empty() {
            return Err(format!("route {t:?} has an empty segment"));
        }
        if let Some(name) = seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            {
                return Err(format!(
                    "route {t:?} has an invalid parameter name {name:?}"
                ));
            }
            if out
                .iter()
                .any(|s| matches!(s, Segment::Param(n) if n == name))
            {
                return Err(format!("route {t:?} names parameter {name} twice"));
            }
            out.push(Segment::Param(name.into()));
        } else if seg.contains(['{', '}', '%', '?', '#'])
            || !seg.bytes().all(|b| (0x21..=0x7e).contains(&b))
        {
            return Err(format!(
                "route {t:?} has an invalid literal segment {seg:?}"
            ));
        } else {
            out.push(Segment::Lit(seg.into()));
        }
    }
    Ok(out)
}

/// Decodes `%XX` escapes (RFC 3986 §2.1) and checks the result is UTF-8.
pub(crate) fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = |c: u8| (c as char).to_digit(16);
            let hi = hex(*b.get(i + 1)?)?;
            let lo = hex(*b.get(i + 2)?)?;
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Splits a request path into decoded segments. `None` if an escape is invalid or a segment is not UTF-8.
pub(crate) fn path_segments(path: &str) -> Option<Vec<String>> {
    let rest = path.strip_prefix('/')?;
    if rest.is_empty() {
        return Some(Vec::new());
    }
    rest.split('/').map(percent_decode).collect()
}

/// Matches decoded segments against a template, returning the parameters.
pub(crate) fn matches(template: &[Segment], segs: &[String]) -> Option<Vec<(String, String)>> {
    if template.len() != segs.len() {
        return None;
    }
    let mut params = Vec::new();
    for (t, s) in template.iter().zip(segs) {
        match t {
            Segment::Lit(l) if l == s => {}
            Segment::Lit(_) => return None,
            Segment::Param(n) => {
                if s.is_empty() {
                    return None;
                }
                params.push((n.clone(), s.clone()));
            }
        }
    }
    Some(params)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates() {
        assert_eq!(parse_template("/").unwrap(), vec![]);
        assert_eq!(
            parse_template("/items/{id}/parts").unwrap(),
            vec![
                Segment::Lit("items".into()),
                Segment::Param("id".into()),
                Segment::Lit("parts".into())
            ]
        );
        for bad in [
            "items", "/a//b", "/{}", "/{Id}", "/{a}/{a}", "/a{b}", "/a%20", "/a/",
        ] {
            assert!(parse_template(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn matching_decodes_segments() {
        let t = parse_template("/items/{id}").unwrap();
        let segs = path_segments("/items/a%2Fb%20%C3%A9").unwrap();
        assert_eq!(
            matches(&t, &segs),
            Some(vec![("id".into(), "a/b é".into())])
        );
        assert_eq!(matches(&t, &path_segments("/items").unwrap()), None);
        assert_eq!(matches(&t, &path_segments("/items/").unwrap()), None);
        assert_eq!(matches(&t, &path_segments("/other/1").unwrap()), None);
        assert_eq!(path_segments("/a%zz"), None);
        assert_eq!(path_segments("/a%ff"), None, "not UTF-8");
        assert_eq!(path_segments("*"), None);
    }
}
