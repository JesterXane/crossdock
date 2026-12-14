//! The built-in function list, `crates/crossdb-crossql/grammar/functions-1.txt` (DB 36, JAM-763; user decisions 11,
//! 19, 23 and 25): [`read`] checks it, [`rust`] writes the binder's overload table
//! (`crates/crossdb-bind/src/functions_table.rs`) and [`markdown`] the wiki's function table.

use crossdb_types::ty::Type;

/// The kinds a line may name.
pub const KINDS: [&str; 4] = ["scalar", "aggregate", "window", "rowpattern"];
/// The parameter classes.
pub const CLASSES: [&str; 5] = ["any", "T", "numeric", "integer", "element"];
/// The result rules.
pub const RULES: [&str; 2] = ["sum", "avg"];
/// The source ids the file's header lists.
pub const SOURCES: [&str; 9] = [
    "pg-agg", "pg-win", "pg-math", "pg-str", "pg-cond", "rpr", "gql", "crossdb", "jschema",
];

/// One overload, as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overload {
    pub name: String,
    pub kind: String,
    /// Each parameter: `*`, a class or a canonical type name.
    pub params: Vec<String>,
    pub variadic: bool,
    pub within: Option<String>,
    pub result: String,
    pub source: String,
    pub line: usize,
}

fn param_ok(p: &str) -> Result<(), String> {
    if CLASSES.contains(&p) {
        return Ok(());
    }
    let t = Type::parse(p).map_err(|e| format!("{p:?} is neither a class nor a type: {e}"))?;
    if t.name() != p {
        return Err(format!(
            "write the canonical type name {}, not {p:?}",
            t.name()
        ));
    }
    Ok(())
}

fn result_ok(r: &str) -> Result<(), String> {
    if r == "T" || r == "T ARRAY" || RULES.contains(&r) {
        return Ok(());
    }
    param_ok(r)
        .map_err(|_| format!("{r:?} is not a result: a type name, T, T ARRAY, sum or avg"))?;
    if CLASSES.contains(&r) {
        return Err(format!("{r:?} is a class, not a result"));
    }
    Ok(())
}

fn line(n: usize, text: &str) -> Result<Overload, String> {
    let err = |m: String| format!("functions-1.txt:{n}: {m}");
    let (name, rest) = text
        .split_once(' ')
        .ok_or_else(|| err("expected <name> <kind> (<params>) -> <result> <source>".into()))?;
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(err(format!(
            "the name {name:?} must be upper-case letters, digits and _"
        )));
    }
    let (kind, rest) = rest
        .split_once(' ')
        .ok_or_else(|| err("expected a kind".into()))?;
    if !KINDS.contains(&kind) {
        return Err(err(format!("unknown kind {kind:?}")));
    }
    let rest = rest
        .strip_prefix('(')
        .ok_or_else(|| err("expected ( after the kind".into()))?;
    let (params, rest) = rest
        .split_once(')')
        .ok_or_else(|| err("expected )".into()))?;
    let mut params: Vec<String> = if params.is_empty() {
        Vec::new()
    } else {
        params.split(", ").map(str::to_string).collect()
    };
    let mut variadic = false;
    if let Some(last) = params.last_mut()
        && let Some(base) = last.strip_suffix("...")
    {
        *last = base.to_string();
        variadic = true;
    }
    for p in &params {
        if p == "*" {
            if params.len() != 1 || name != "COUNT" {
                return Err(err("`*` is only COUNT's one parameter".into()));
            }
        } else {
            param_ok(p).map_err(&err)?;
        }
    }
    let mut rest = rest.trim_start();
    let mut within = None;
    if let Some(r) = rest.strip_prefix("within (") {
        let (w, r) = r
            .split_once(')')
            .ok_or_else(|| err("expected ) after within".into()))?;
        param_ok(w).map_err(&err)?;
        if kind != "aggregate" {
            return Err(err("only an aggregate takes within".into()));
        }
        within = Some(w.to_string());
        rest = r.trim_start();
    }
    let rest = rest
        .strip_prefix("-> ")
        .ok_or_else(|| err("expected -> before the result".into()))?;
    let (result, source) = rest
        .rsplit_once(' ')
        .ok_or_else(|| err("expected a result and a source".into()))?;
    result_ok(result).map_err(&err)?;
    if !SOURCES.contains(&source) {
        return Err(err(format!("unknown source {source:?}")));
    }
    let uses_t = params
        .iter()
        .chain(&within)
        .any(|p| matches!(p.trim_end_matches("..."), "T" | "numeric" | "integer"));
    if (result == "T" || result == "T ARRAY") && !uses_t {
        return Err(err(
            "the result is T but no parameter is T, numeric or integer".into(),
        ));
    }
    if RULES.contains(&result) && !(params.len() == 1 && params[0] == "numeric") {
        return Err(err(format!("{result} needs one numeric parameter")));
    }
    Ok(Overload {
        name: name.to_string(),
        kind: kind.to_string(),
        params,
        variadic,
        within,
        result: result.to_string(),
        source: source.to_string(),
        line: n,
    })
}

/// Reads and checks the file: every line well formed, names sorted, no overload twice.
pub fn read(text: &str) -> Result<Vec<Overload>, Vec<String>> {
    let mut out: Vec<Overload> = Vec::new();
    let mut problems = Vec::new();
    for (i, l) in text.lines().enumerate() {
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        match line(i + 1, l) {
            Err(e) => problems.push(e),
            Ok(o) => {
                if let Some(prev) = out.last() {
                    if prev.name > o.name {
                        problems.push(format!(
                            "functions-1.txt:{}: {} comes after {}: sort by name",
                            o.line, o.name, prev.name
                        ));
                    }
                    if out
                        .iter()
                        .any(|p| p.name == o.name && p.params == o.params && p.within == o.within)
                    {
                        problems.push(format!(
                            "functions-1.txt:{}: {} has this overload already",
                            o.line, o.name
                        ));
                    }
                }
                out.push(o);
            }
        }
    }
    if problems.is_empty() {
        Ok(out)
    } else {
        Err(problems)
    }
}

fn param_rust(p: &str) -> String {
    match p {
        "*" => "Param::Star".into(),
        "any" => "Param::Any".into(),
        "T" => "Param::T".into(),
        "numeric" => "Param::Numeric".into(),
        "integer" => "Param::Integer".into(),
        "element" => "Param::Element".into(),
        t => format!("Param::Type({t:?})"),
    }
}

/// The binder's overload table.
pub fn rust(overloads: &[Overload]) -> String {
    let mut out = String::from(
        "// @generated by `crossdb-crossql-corpus gen-functions` from `crates/crossdb-crossql/grammar/functions-1.txt`.\n// Edit that file, then run `cargo run -p crossdb-crossql-corpus -- gen-functions`.\n\nuse crate::functions::{Kind, Overload, Param, Ret};\n\n/// Every built-in overload, sorted by name.\npub static OVERLOADS: &[Overload] = &[\n",
    );
    for o in overloads {
        let kind = match o.kind.as_str() {
            "scalar" => "Kind::Scalar",
            "aggregate" => "Kind::Aggregate",
            "window" => "Kind::Window",
            _ => "Kind::RowPattern",
        };
        let params: Vec<String> = o.params.iter().map(|p| param_rust(p)).collect();
        let within = match &o.within {
            Some(w) => format!("Some({})", param_rust(w)),
            None => "None".into(),
        };
        let result = match o.result.as_str() {
            "T" => "Ret::T".to_string(),
            "T ARRAY" => "Ret::ArrayOfT".to_string(),
            "sum" => "Ret::Sum".to_string(),
            "avg" => "Ret::Avg".to_string(),
            t => format!("Ret::Type({t:?})"),
        };
        // rustfmt's layout: an array literal wider than `array_width` (60 of the default 100 columns) goes
        // one element per line.
        let inline = format!("&[{}]", params.join(", "));
        let params = if inline.len() > 60 {
            let lines: String = params
                .iter()
                .map(|p| format!("            {p},\n"))
                .collect();
            format!("&[\n{lines}        ]")
        } else {
            inline
        };
        out.push_str(&format!(
            "    Overload {{\n        name: {:?},\n        kind: {kind},\n        params: {},\n        variadic: {},\n        within: {within},\n        ret: {result},\n        source: {:?},\n    }},\n",
            o.name,
            params,
            o.variadic,
            o.source
        ));
    }
    out.push_str("];\n");
    out
}

/// The wiki's function table (the `functions` region of CrossDB-CrossQL-Reference).
pub fn markdown(overloads: &[Overload]) -> String {
    let mut out = String::from(
        "| Function | Kind | Arguments | Result | Source |\n| -- | -- | -- | -- | -- |\n",
    );
    for o in overloads {
        let mut args = o.params.join(", ");
        if o.variadic {
            args.push_str(", …");
        }
        if let Some(w) = &o.within {
            args.push_str(&format!(") WITHIN GROUP (ORDER BY {w}"));
        }
        out.push_str(&format!(
            "| `{}` | {} | `({args})` | `{}` | {} |\n",
            o.name, o.kind, o.result, o.source
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_reads() {
        let text = std::fs::read_to_string(crate::functions_path()).unwrap();
        let o = read(&text).unwrap();
        assert!(o.iter().any(|f| f.name == "COUNT" && f.params == ["*"]));
        assert!(o.iter().any(|f| f.name == "COALESCE" && f.variadic));
    }

    #[test]
    fn mistakes_are_named() {
        let bad = |t: &str| read(t).unwrap_err().join("\n");
        assert!(bad("abs scalar (numeric) -> T pg-math").contains("upper-case"));
        assert!(bad("ABS pure (numeric) -> T pg-math").contains("unknown kind"));
        assert!(bad("ABS scalar (INTEGER) -> INT32 pg-math").contains("canonical type name INT32"));
        assert!(bad("ABS scalar (numeric) -> T web").contains("unknown source"));
        assert!(bad("PI scalar () -> T pg-math").contains("no parameter is"));
        assert!(
            bad("B scalar () -> INT32 pg-math\nA scalar () -> INT32 pg-math")
                .contains("sort by name")
        );
        assert!(
            bad("A scalar () -> INT32 pg-math\nA scalar () -> INT64 pg-math").contains("already")
        );
    }

    #[test]
    fn rust_and_markdown() {
        let o =
            read("COUNT aggregate (*) -> INT64 pg-agg\nMODE aggregate () within (T) -> T pg-agg\n")
                .unwrap();
        let r = rust(&o);
        assert!(r.contains("params: &[Param::Star]"));
        assert!(r.contains("within: Some(Param::T)"));
        let m = markdown(&o);
        assert!(
            m.contains("| `MODE` | aggregate | `() WITHIN GROUP (ORDER BY T)` | `T` | pg-agg |")
        );
    }
}
