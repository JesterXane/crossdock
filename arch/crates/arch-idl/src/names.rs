//! Name conversions and the target languages' reserved words: wiki ARCH-Contract-IDL-Format, "Generated code" and
//! "Names the languages reserve". The checker and both generators use these, so a name the checker accepts is a name
//! the generators can write.

/// `base_unit_code` to `BaseUnitCode`: each `_`-separated part with its first letter upper-cased.
pub fn pascal(snake: &str) -> String {
    snake
        .split('_')
        .map(|part| {
            let mut c = part.chars();
            match c.next() {
                Some(f) => f.to_ascii_uppercase().to_string() + c.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

/// `max_age` to `maxAge`.
pub fn camel(snake: &str) -> String {
    let p = pascal(snake);
    let mut c = p.chars();
    match c.next() {
        Some(f) => f.to_ascii_lowercase().to_string() + c.as_str(),
        None => String::new(),
    }
}

/// `sample_base` to `sample-base`.
pub fn kebab(snake: &str) -> String {
    snake.replace('_', "-")
}

/// `ItemCatalog` to `ITEM_CATALOG` (an `_` before each upper-case letter but the first), and `get_by_sku` to
/// `GET_BY_SKU`.
pub fn screaming(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            out.push('_');
        }
        out.push(c.to_ascii_uppercase());
    }
    out
}

/// The Rust keywords, strict and reserved, in edition 2024: the Rust Reference, "Keywords"
/// (<https://doc.rust-lang.org/reference/keywords.html>).
pub const RUST_KEYWORDS: [&str; 52] = [
    "as", "break", "const", "continue", "crate", "else", "enum", "extern", "false", "fn", "for",
    "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return",
    "self", "Self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where",
    "while", "async", "await", "dyn", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "typeof", "unsized", "virtual", "yield", "try", "gen",
];

/// The Rust keywords that cannot be raw identifiers: the Rust Reference, "Raw identifiers".
pub const RUST_NOT_RAW: [&str; 4] = ["self", "Self", "super", "crate"];

/// The C# reserved keywords: C# language reference, "C# keywords"
/// (<https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/keywords/>).
pub const CS_KEYWORDS: [&str; 77] = [
    "abstract",
    "as",
    "base",
    "bool",
    "break",
    "byte",
    "case",
    "catch",
    "char",
    "checked",
    "class",
    "const",
    "continue",
    "decimal",
    "default",
    "delegate",
    "do",
    "double",
    "else",
    "enum",
    "event",
    "explicit",
    "extern",
    "false",
    "finally",
    "fixed",
    "float",
    "for",
    "foreach",
    "goto",
    "if",
    "implicit",
    "in",
    "int",
    "interface",
    "internal",
    "is",
    "lock",
    "long",
    "namespace",
    "new",
    "null",
    "object",
    "operator",
    "out",
    "override",
    "params",
    "private",
    "protected",
    "public",
    "readonly",
    "ref",
    "return",
    "sbyte",
    "sealed",
    "short",
    "sizeof",
    "stackalloc",
    "static",
    "string",
    "struct",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "uint",
    "ulong",
    "unchecked",
    "unsafe",
    "ushort",
    "using",
    "virtual",
    "void",
    "volatile",
    "while",
];

/// The members every C# record or object already has, which a record field's property may not hide.
pub const CS_RECORD_MEMBERS: [&str; 11] = [
    "EqualityContract",
    "Equals",
    "GetHashCode",
    "ToString",
    "PrintMembers",
    "Deconstruct",
    "Clone",
    "GetType",
    "MemberwiseClone",
    "Finalize",
    "ReferenceEquals",
];

/// A Rust identifier, raw (`r#type`) if it is a keyword. The checker has already refused the names in
/// [`RUST_NOT_RAW`].
pub fn rust_ident(name: &str) -> String {
    if RUST_KEYWORDS.contains(&name) {
        format!("r#{name}")
    } else {
        name.to_string()
    }
}

/// A C# identifier, verbatim (`@class`) if it is a keyword.
pub fn cs_ident(name: &str) -> String {
    if CS_KEYWORDS.contains(&name) {
        format!("@{name}")
    } else {
        name.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversions() {
        assert_eq!(pascal("base_unit_code"), "BaseUnitCode");
        assert_eq!(pascal("a_1"), "A1");
        assert_eq!(camel("max_age"), "maxAge");
        assert_eq!(kebab("sample_base"), "sample-base");
        assert_eq!(screaming("ItemCatalog"), "ITEM_CATALOG");
        assert_eq!(screaming("get_by_sku"), "GET_BY_SKU");
        assert_eq!(rust_ident("type"), "r#type");
        assert_eq!(rust_ident("sku"), "sku");
        assert_eq!(cs_ident("class"), "@class");
    }
}
