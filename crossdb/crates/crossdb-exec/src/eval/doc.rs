//! Documents: SQL values to and from JSON, the JSON constructors (`JSON_OBJECT`, `JSON_ARRAY`, `JSON_SCALAR`),
//! `IS JSON`, and `doc_set`. JSON text follows RFC 8259; a `DOCUMENT` is DB 23's parsed form.

use crossdb_types::document::{Document, JsonNumber};
use crossdb_types::num::Ieee;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use super::cast;
use crate::error::{ExecError, Result};

/// A value read as a document: a `DOCUMENT` as it is, `JSON` or text parsed (`CQ-JSON-0002` if it isn't JSON).
pub fn as_doc(v: &Value) -> Result<Document> {
    match v {
        Value::Document(d) => Ok(d.clone()),
        Value::Json(s) | Value::Text(s) => {
            Document::parse(s).map_err(|e| ExecError::json_invalid(e.to_string()))
        }
        Value::Any(a) => as_doc(&a.value),
        _ => Err(ExecError::internal(format!(
            "a {} value is not a document",
            v.kind()
        ))),
    }
}

/// An object's member (members are sorted by name bytes, so a binary search finds it).
pub fn member<'a>(d: &'a Document, name: &str) -> Option<&'a Document> {
    match d {
        Document::Object(ms) => ms
            .binary_search_by(|(n, _)| n.as_bytes().cmp(name.as_bytes()))
            .ok()
            .map(|i| &ms[i].1),
        _ => None,
    }
}

/// Appends `s` as a JSON string (RFC 8259, section 7): `"` and `\` escaped, control characters as `\u00XX`
/// (or their short forms).
pub fn write_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Whether a float is finite, so it has a JSON number form.
fn finite(v: &Value) -> bool {
    match v {
        Value::Float16(x) => !x.is_nan() && x.to_f64().is_finite(),
        Value::Float32(x) => x.is_finite(),
        Value::Float64(x) => x.is_finite(),
        Value::Float128(x) => !x.is_nan() && x.to_f64().is_finite(),
        Value::Float256(x) => !x.is_nan() && x.to_f64().is_finite(),
        _ => true,
    }
}

/// Appends a SQL value as JSON: NULL as `null`, booleans and finite numbers as themselves, `JSON` and `DOCUMENT`
/// values as their JSON, arrays and multisets as arrays, records as objects, and every other value (text,
/// datetimes, non-finite floats, graph values) as a JSON string of its text, as PostgreSQL's `to_json` does
/// ([JSON Functions](https://www.postgresql.org/docs/current/functions-json.html)).
pub fn write_value(v: Option<&Value>, out: &mut String) {
    let Some(v) = v else {
        out.push_str("null");
        return;
    };
    match v {
        Value::Boolean(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Json(s) => out.push_str(s.trim()),
        Value::Document(d) => out.push_str(&d.to_text()),
        Value::Array(xs) | Value::Multiset(xs) | Value::Row(xs) => {
            out.push('[');
            for (i, x) in xs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_value(x.as_ref(), out);
            }
            out.push(']');
        }
        Value::Record(fields) => {
            out.push('{');
            for (i, (n, a)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(n, out);
                out.push(':');
                write_value(Some(&a.value), out);
            }
            out.push('}');
        }
        Value::Any(a) => write_value(Some(&a.value), out),
        Value::Text(s) => write_string(s, out),
        _ if super::num::is_numeric_value(v) && finite(v) => out.push_str(&v.to_text()),
        _ => write_string(&cast::text_of(v), out),
    }
}

/// A SQL value as a document ([`write_value`]'s JSON, parsed).
pub fn to_doc(v: Option<&Value>) -> Result<Document> {
    if let Some(Value::Document(d)) = v {
        return Ok(d.clone());
    }
    let mut s = String::new();
    write_value(v, &mut s);
    Document::parse(&s).map_err(|e| ExecError::json_invalid(e.to_string()))
}

/// A JSON result as the call's type: `DOCUMENT`, `JSON` or text.
pub fn json_result(text: String, ty: &Type) -> Result<Value> {
    Ok(match ty {
        Type::Document => Value::Document(
            Document::parse(&text).map_err(|e| ExecError::json_invalid(e.to_string()))?,
        ),
        Type::Text => Value::Text(text),
        _ => Value::Json(text),
    })
}

/// `JSON_OBJECT(k: v, …)`. `absent` drops members whose value is NULL; `unique` makes a repeated key
/// `CQ-JSON-0001`. A NULL key is an error (`CQ-RUN-0011`), as PostgreSQL's `json_object` refuses one.
pub fn json_object(
    pairs: &[(Option<Value>, Option<Value>)],
    absent: bool,
    unique: bool,
    ty: &Type,
) -> Result<Value> {
    let mut out = String::from("{");
    let mut seen: Vec<String> = Vec::new();
    let mut first = true;
    for (k, v) in pairs {
        let key = match k {
            Some(k) => cast::text_of(k),
            None => return Err(ExecError::invalid_argument("JSON_OBJECT's key is NULL")),
        };
        if absent && v.is_none() {
            continue;
        }
        if unique {
            if seen.contains(&key) {
                return Err(ExecError::json_duplicate_key(format!(
                    "the key '{key}' is repeated"
                )));
            }
            seen.push(key.clone());
        }
        if !first {
            out.push(',');
        }
        first = false;
        write_string(&key, &mut out);
        out.push(':');
        write_value(v.as_ref(), &mut out);
    }
    out.push('}');
    json_result(out, ty)
}

/// `JSON_ARRAY(v, …)`. `absent` drops NULL elements.
pub fn json_array(items: &[Option<Value>], absent: bool, ty: &Type) -> Result<Value> {
    let mut out = String::from("[");
    let mut first = true;
    for v in items {
        if absent && v.is_none() {
            continue;
        }
        if !first {
            out.push(',');
        }
        first = false;
        write_value(v.as_ref(), &mut out);
    }
    out.push(']');
    json_result(out, ty)
}

/// `JSON_SCALAR(v)`: the JSON scalar of a SQL scalar.
pub fn json_scalar(v: &Value, ty: &Type) -> Result<Value> {
    let mut out = String::new();
    write_value(Some(v), &mut out);
    json_result(out, ty)
}

/// A document item as a SQL value of type `ty`, as `JSON_VALUE … RETURNING` converts it: JSON `null` is NULL, an
/// object or array is `CQ-DOC-0004` (unless `ty` is a document type), and a scalar that doesn't convert is
/// `CQ-DOC-0005`.
pub fn from_doc(d: &Document, ty: &Type) -> Result<Option<Value>> {
    match ty {
        Type::Document => return Ok(Some(Value::Document(d.clone()))),
        Type::Json => return Ok(Some(Value::Json(d.to_text()))),
        _ => {}
    }
    let conv = |e: ExecError| {
        ExecError::doc_convert(format!(
            "the item can't be converted to {}: {}",
            ty.name(),
            e.message
        ))
    };
    Ok(Some(match d {
        Document::Null => return Ok(None),
        Document::Object(_) | Document::Array(_) => {
            return Err(ExecError::doc_not_scalar(format!(
                "the path found an {} where {} needs a scalar",
                if matches!(d, Document::Object(_)) {
                    "object"
                } else {
                    "array"
                },
                ty.name()
            )));
        }
        Document::String(s) => match ty {
            Type::Text => Value::Text(s.clone()),
            _ => cast::parse(ty, s).map_err(conv)?,
        },
        Document::Number(n) => {
            let text = n.to_text();
            match ty {
                Type::Text => Value::Text(text),
                Type::Boolean => {
                    return Err(conv(ExecError::invalid_text("a number is not a boolean")));
                }
                _ if super::num::is_numeric(ty) => number(&text, ty).map_err(conv)?,
                _ => return Err(conv(ExecError::invalid_text("a number"))),
            }
        }
        Document::Bool(b) => match ty {
            Type::Boolean => Value::Boolean(*b),
            Type::Text => Value::Text(b.to_string()),
            _ => return Err(conv(ExecError::invalid_text("a boolean"))),
        },
    }))
}

/// A JSON number's text as a number of type `ty`: exactly where it can be, else through FLOAT256.
fn number(text: &str, ty: &Type) -> Result<Value> {
    match cast::parse(ty, text) {
        Ok(v) => Ok(v),
        Err(e) => {
            // An exponent form (`1e2`): through FLOAT256. An integer type takes only an integral value, as
            // PostgreSQL's integer input refuses a fraction.
            let f = cast::parse(&Type::Float256, text).map_err(|_| e.clone())?;
            if super::num::integer(ty).is_some() {
                let r = super::num::round(&f, 0, super::num::Rounding::Trunc, &Type::Float256)?;
                if super::num::cmp(&r, &f) != Some(std::cmp::Ordering::Equal) {
                    return Err(e);
                }
            }
            super::num::convert(&f, ty)
        }
    }
}

/// A JSON number as a SQL number: an exact `DECIMAL` when it fits 38 digits, else `FLOAT64`.
pub fn number_value(n: &JsonNumber) -> Value {
    let text = n.to_text();
    match crossdb_types::num::Decimal::parse(&text) {
        Ok(d) => Value::Decimal(d),
        Err(_) => Value::Float64(text.parse::<f64>().unwrap_or(f64::NAN)),
    }
}

/// `doc_set(doc, names…, v)`: the document with the member at that path replaced, or added; missing objects on
/// the way are created, and a non-object on the way is replaced by one.
pub fn doc_set(doc: &Document, names: &[String], v: Document) -> Document {
    let Some((first, rest)) = names.split_first() else {
        return v;
    };
    let mut members = match doc {
        Document::Object(ms) => ms.clone(),
        _ => Vec::new(),
    };
    match members.binary_search_by(|(n, _)| n.as_bytes().cmp(first.as_bytes())) {
        Ok(i) => {
            let inner = doc_set(&members[i].1, rest, v);
            members[i].1 = inner;
        }
        Err(i) => members.insert(i, (first.clone(), doc_set(&Document::Null, rest, v))),
    }
    Document::Object(members)
}

/// `IS JSON [VALUE | OBJECT | ARRAY | SCALAR] [WITH UNIQUE KEYS]` of a text, `JSON` or `DOCUMENT` value.
pub fn is_json(v: &Value, kind: &str, unique: bool) -> bool {
    let (doc, text) = match v {
        Value::Document(d) => (d.clone(), None),
        Value::Json(s) | Value::Text(s) => match Document::parse(s) {
            Ok(d) => (d, Some(s.as_str())),
            Err(_) => return false,
        },
        _ => return false,
    };
    let ok = match kind {
        "object" => matches!(doc, Document::Object(_)),
        "array" => matches!(doc, Document::Array(_)),
        "scalar" => !matches!(doc, Document::Object(_) | Document::Array(_)),
        _ => true,
    };
    ok && !(unique && text.is_some_and(has_duplicate_keys))
}

/// `JSON_PARSE(text [WITH UNIQUE KEYS])` / `JSON(text)`: the document, `CQ-JSON-0001` for a repeated key when
/// `unique`.
pub fn parse(text: &str, unique: bool) -> Result<Document> {
    let d = Document::parse(text).map_err(|e| ExecError::json_invalid(e.to_string()))?;
    if unique && has_duplicate_keys(text) {
        return Err(ExecError::json_duplicate_key(
            "an object has a repeated key",
        ));
    }
    Ok(d)
}

/// Whether a valid JSON text has an object with a repeated member name (after unescaping).
pub fn has_duplicate_keys(text: &str) -> bool {
    let b = text.as_bytes();
    let mut i = 0;
    // A stack of open containers: Some(keys) for an object, None for an array.
    let mut stack: Vec<Option<Vec<String>>> = Vec::new();
    // Whether the next string in the current object is a key.
    let mut expect_key = false;
    while i < b.len() {
        match b[i] {
            b'{' => {
                stack.push(Some(Vec::new()));
                expect_key = true;
                i += 1;
            }
            b'[' => {
                stack.push(None);
                expect_key = false;
                i += 1;
            }
            b'}' | b']' => {
                stack.pop();
                expect_key = false;
                i += 1;
            }
            b',' => {
                expect_key = matches!(stack.last(), Some(Some(_)));
                i += 1;
            }
            b'"' => {
                let (s, end) = read_string(text, i);
                if expect_key {
                    if let Some(Some(keys)) = stack.last_mut() {
                        if keys.contains(&s) {
                            return true;
                        }
                        keys.push(s);
                    }
                    expect_key = false;
                }
                i = end;
            }
            _ => i += 1,
        }
    }
    false
}

/// The unescaped JSON string starting at the quote at `start`, and the index after its closing quote.
fn read_string(text: &str, start: usize) -> (String, usize) {
    let b = text.as_bytes();
    let mut out = String::new();
    let mut i = start + 1;
    let mut pending_high: Option<u32> = None;
    while i < b.len() {
        match b[i] {
            b'"' => return (out, i + 1),
            b'\\' if i + 1 < b.len() => {
                let c = b[i + 1];
                i += 2;
                let ch = match c {
                    b'n' => Some('\n'),
                    b't' => Some('\t'),
                    b'r' => Some('\r'),
                    b'b' => Some('\u{8}'),
                    b'f' => Some('\u{c}'),
                    b'u' => {
                        let code = text
                            .get(i..i + 4)
                            .and_then(|h| u32::from_str_radix(h, 16).ok())
                            .unwrap_or(0xfffd);
                        i += 4;
                        if (0xd800..0xdc00).contains(&code) {
                            pending_high = Some(code);
                            None
                        } else if let (Some(h), true) =
                            (pending_high.take(), (0xdc00..0xe000).contains(&code))
                        {
                            char::from_u32(0x10000 + ((h - 0xd800) << 10) + (code - 0xdc00))
                        } else {
                            char::from_u32(code)
                        }
                    }
                    other => Some(other as char),
                };
                out.extend(ch);
            }
            _ => {
                let ch = text[i..].chars().next().expect("a char");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    (out, i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructors_write_json() {
        let r = json_object(
            &[
                (Some(Value::Text("b".into())), Some(Value::Int32(1))),
                (Some(Value::Text("a".into())), None),
                (
                    Some(Value::Text("q".into())),
                    Some(Value::Text("say \"hi\"".into())),
                ),
            ],
            false,
            true,
            &Type::Json,
        )
        .unwrap();
        assert_eq!(
            r,
            Value::Json("{\"b\":1,\"a\":null,\"q\":\"say \\\"hi\\\"\"}".into())
        );
        let r = json_object(
            &[(Some(Value::Text("a".into())), None)],
            true,
            false,
            &Type::Json,
        )
        .unwrap();
        assert_eq!(r, Value::Json("{}".into()));
        let e = json_object(
            &[
                (Some(Value::Text("a".into())), Some(Value::Int32(1))),
                (Some(Value::Text("a".into())), None),
            ],
            false,
            true,
            &Type::Json,
        )
        .unwrap_err();
        assert_eq!(e.code, "CQ-JSON-0001");
        let r = json_array(
            &[
                Some(Value::Boolean(true)),
                None,
                Some(Value::Float64(f64::NAN)),
            ],
            true,
            &Type::Json,
        )
        .unwrap();
        assert_eq!(r, Value::Json("[true,\"NaN\"]".into()));
    }

    #[test]
    fn conversion_from_documents() {
        let d = Document::parse("{\"n\": 12.5, \"s\": \"2024-01-02\", \"o\": {}, \"z\": null}")
            .unwrap();
        let n = member(&d, "n").unwrap();
        assert_eq!(
            from_doc(
                n,
                &Type::Decimal {
                    precision: 4,
                    scale: 1
                }
            )
            .unwrap(),
            Some(Value::Decimal(
                crossdb_types::num::Decimal::parse("12.5").unwrap()
            ))
        );
        assert_eq!(from_doc(n, &Type::Int32).unwrap_err().code, "CQ-DOC-0005");
        let s = member(&d, "s").unwrap();
        assert!(matches!(
            from_doc(s, &Type::Date).unwrap(),
            Some(Value::Date(_))
        ));
        assert_eq!(
            from_doc(member(&d, "o").unwrap(), &Type::Text)
                .unwrap_err()
                .code,
            "CQ-DOC-0004"
        );
        assert_eq!(
            from_doc(member(&d, "z").unwrap(), &Type::Text).unwrap(),
            None
        );
        assert!(member(&d, "missing").is_none());
    }

    #[test]
    fn doc_set_and_is_json() {
        let d = Document::parse("{\"a\": {\"b\": 1}, \"c\": 2}").unwrap();
        let r = doc_set(&d, &["a".into(), "x".into()], Document::Bool(true));
        assert_eq!(r.to_text(), "{\"a\":{\"b\":1,\"x\":true},\"c\":2}");
        let r = doc_set(&d, &["c".into(), "y".into()], Document::Null);
        assert_eq!(r.to_text(), "{\"a\":{\"b\":1},\"c\":{\"y\":null}}");
        assert!(is_json(&Value::Text("{\"a\":1}".into()), "object", true));
        assert!(!is_json(
            &Value::Text("{\"a\":1,\"a\":2}".into()),
            "value",
            true
        ));
        assert!(is_json(
            &Value::Text("{\"a\":1,\"a\":2}".into()),
            "value",
            false
        ));
        assert!(!is_json(
            &Value::Text("{\"a\":[{\"k\":1},{\"k\":2}],\"\\u0061\":0}".into()),
            "value",
            true
        ));
        assert!(is_json(
            &Value::Text("[{\"k\":1},{\"k\":2}]".into()),
            "array",
            true
        ));
        assert!(!is_json(&Value::Text("nope".into()), "value", false));
        assert_eq!(
            parse("{\"a\":1,\"a\":2}", true).unwrap_err().code,
            "CQ-JSON-0001"
        );
    }
}
