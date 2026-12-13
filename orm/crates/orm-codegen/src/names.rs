//! Rust names for schema names (decision 4) and the collision check (decisions 19 and 21).

use std::collections::HashMap;

use orm_schema::Pos;

use crate::Error;

/// Rust's keywords, strict and reserved, in edition 2024 (The Rust Reference, "Keywords").
const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
    "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true", "type", "unsafe",
    "use", "where", "while", "abstract", "become", "box", "do", "final", "macro", "override",
    "priv", "try", "typeof", "unsized", "virtual", "yield",
];

/// A snake_case schema name as a Rust identifier: a keyword becomes a raw identifier (`r#type`); `self`, `super` and
/// `crate`, which can't be raw, get a trailing `_`.
pub fn ident(name: &str) -> String {
    match name {
        "self" | "super" | "crate" => format!("{name}_"),
        n if KEYWORDS.contains(&n) => format!("r#{n}"),
        n => n.to_string(),
    }
}

/// A snake_case schema name in UpperCamelCase (`units_of_measure` → `UnitsOfMeasure`); `Self` gets a trailing `_`.
pub fn camel(name: &str) -> String {
    let mut out = String::new();
    for part in name.split('_').filter(|p| !p.is_empty()) {
        let mut cs = part.chars();
        if let Some(c) = cs.next() {
            out.push(c.to_ascii_uppercase());
            out.extend(cs);
        }
    }
    if out == "Self" {
        out.push('_');
    }
    out
}

/// A snake_case schema name in SCREAMING_SNAKE_CASE, for constants.
pub fn upper(name: &str) -> String {
    name.to_ascii_uppercase()
}

/// The names generated in one Rust namespace, each with what made it, so a second claim is a located error.
pub struct Names {
    scope: String,
    code: &'static str,
    seen: HashMap<String, String>,
}

impl Names {
    /// The names of one Rust namespace; a collision is a `rust-name` error.
    pub fn new(scope: impl Into<String>) -> Names {
        Names {
            scope: scope.into(),
            code: crate::RUST_NAME,
            seen: HashMap::new(),
        }
    }

    /// The names of one C# declaration space; a collision is a `csharp-name` error.
    pub fn csharp(scope: impl Into<String>) -> Names {
        Names {
            scope: scope.into(),
            code: crate::CSHARP_NAME,
            seen: HashMap::new(),
        }
    }

    /// Claims `name` for `what`, or fails with this namespace's code at `pos`.
    pub fn claim(&mut self, name: &str, what: &str, pos: Pos) -> Result<(), Error> {
        if let Some(first) = self.seen.get(name) {
            return Err(Error {
                code: self.code,
                pos,
                message: format!("{what} and {first} both become `{name}` in {}", self.scope),
            });
        }
        self.seen.insert(name.to_string(), what.to_string());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(camel("units_of_measure"), "UnitsOfMeasure");
        assert_eq!(camel("a1_b"), "A1B");
        assert_eq!(camel("self"), "Self_");
        assert_eq!(ident("type"), "r#type");
        assert_eq!(ident("crate"), "crate_");
        assert_eq!(ident("sku"), "sku");
        assert_eq!(upper("brand_id"), "BRAND_ID");
    }
}
