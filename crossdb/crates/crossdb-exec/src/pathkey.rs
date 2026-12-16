//! Path indexes (DB 18, JAM-745, decisions 45 and 199 to 204; JAM-1057 decisions 250 and 25dh): a `NAVIGATE` path
//! over a document column as a `crossdb-table` [`KeyValues`], followed by `NAVIGATE`'s own code in lax mode.
//!
//! `CREATE INDEX … ON t (doc NAVIGATE lines[*].sku AS TEXT)` gives each row one entry per distinct item the path
//! finds, converted to the declared type as `NAVIGATE … AS type` converts one item. A NULL document, a path that
//! finds nothing, and a JSON `null` item give no value (decision 202). An item that can't be converted (an object, an
//! array, or a scalar the type can't hold) fails the write with the conversion's SQLSTATE (decisions 201 and 198).

use crossdb_catalog::IndexStep;
use crossdb_table::KeyValues;
use crossdb_types::document::Document;
use crossdb_types::ty::Type;
use crossdb_types::value::{AnyValue, Value};

use crate::error::ExecError;
use crate::eval::doc;
use crate::filter::FilterError;

/// A path key part's values: a `NAVIGATE` path over one document column, converted to a type.
pub struct PathValues {
    column: usize,
    steps: Vec<IndexStep>,
    ty: Type,
    text: String,
}

impl PathValues {
    /// The values of the path `steps` (whose canonical text is `text`) over the table's column `column`, of type
    /// `column_ty` (`DOCUMENT` or `JSON`), converted to `ty`. Refused when the column is not a document or `ty` has
    /// no key.
    pub fn new(
        column: usize,
        column_ty: &Type,
        text: &str,
        steps: Vec<IndexStep>,
        ty: Type,
    ) -> Result<PathValues, FilterError> {
        if !matches!(column_ty, Type::Document | Type::Json) {
            return Err(FilterError::Unbound {
                what: format!(
                    "a DOCUMENT or JSON column for the path (column {column} is {column_ty})"
                ),
            });
        }
        if !ty.is_keyable() {
            return Err(FilterError::Exec(ExecError::not_supported(format!(
                "a path key part of type {ty}, which has no key"
            ))));
        }
        Ok(PathValues {
            column,
            steps,
            ty,
            text: text.to_string(),
        })
    }

    /// The distinct-or-not values for `row`, in the order the path finds them.
    pub fn eval(&self, row: &[Option<Value>]) -> Result<Vec<Value>, FilterError> {
        let Some(ctx) = document_of(row, self.column)? else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        for d in crate::eval::expr::navigate_index(&ctx, &self.steps)? {
            if let Some(v) = doc::from_doc(&d, &self.ty)? {
                out.push(v);
            }
        }
        Ok(out)
    }
}

impl KeyValues for PathValues {
    fn values(
        &self,
        row: &[Option<Value>],
    ) -> Result<Vec<Vec<Option<Value>>>, crossdb_diag::Error> {
        let found = self.eval(row).map_err(|e| e.to_diag())?;
        Ok(found.into_iter().map(|v| vec![Some(v)]).collect())
    }

    fn types(&self) -> Vec<Type> {
        vec![self.ty.clone()]
    }

    fn describe(&self) -> String {
        self.text.clone()
    }
}

/// The document in `row`'s column `column`: `None` for NULL; a `DOCUMENT` as it is; any other value parsed as JSON
/// text.
fn document_of(row: &[Option<Value>], column: usize) -> Result<Option<Document>, FilterError> {
    Ok(match row.get(column) {
        None => {
            return Err(FilterError::Exec(ExecError::internal(format!(
                "the row has no column {column}"
            ))));
        }
        Some(None) => None,
        Some(Some(Value::Document(d))) => Some(d.clone()),
        Some(Some(Value::Any(a))) => Some(doc::as_doc(&a.value)?),
        Some(Some(v)) => Some(doc::parse(&crate::eval::cast::text_of(v), false)?),
    })
}

/// An inverted index's key part (DB 18 decisions 58 and 205 to 209): every leaf of a document column as a
/// `(path TEXT, value ANY)` pair.
///
/// - The path is a SQL/JSON path with array positions collapsed to `[*]` (decision 205): `$`, then `.name` for a
///   member whose name is an identifier (an ASCII letter, `_` or `$`, then ASCII letters, digits, `_` or `$`), else
///   `."name"` with the name as a JSON string, and `[*]` for an array element.
/// - The leaves are the scalars, empty arrays and empty objects (decision 206).
/// - The value is `ANY` (decision 207): a string is `TEXT`, a number `DECIMAL` (or `FLOAT64` past 38 digits, as
///   SQL/JSON converts it), `true` and `false` are `BOOLEAN`, `null` is NULL, an empty array is an empty `INT64
///   ARRAY` and an empty object an empty `ROW`. `row-key/2` sorts every `DECIMAL` by value (decision 209).
pub struct InvertedValues {
    column: usize,
}

impl InvertedValues {
    /// The leaves of the table's column `column`, of type `column_ty` (`DOCUMENT` or `JSON`).
    pub fn new(column: usize, column_ty: &Type) -> Result<InvertedValues, FilterError> {
        if !matches!(column_ty, Type::Document | Type::Json) {
            return Err(FilterError::Unbound {
                what: format!(
                    "a DOCUMENT or JSON column for the inverted index (column {column} is {column_ty})"
                ),
            });
        }
        Ok(InvertedValues { column })
    }

    /// The `(path, value)` pairs of `row`'s document, in document order, possibly repeated.
    pub fn eval(&self, row: &[Option<Value>]) -> Result<Vec<(String, Option<Value>)>, FilterError> {
        let mut out = Vec::new();
        if let Some(d) = document_of(row, self.column)? {
            leaves(&d, &mut String::from("$"), &mut out)?;
        }
        Ok(out)
    }
}

fn leaves(
    d: &Document,
    path: &mut String,
    out: &mut Vec<(String, Option<Value>)>,
) -> Result<(), FilterError> {
    let value = match d {
        Document::Array(items) if !items.is_empty() => {
            let len = path.len();
            path.push_str("[*]");
            for item in items {
                leaves(item, path, out)?;
            }
            path.truncate(len);
            return Ok(());
        }
        Document::Object(members) if !members.is_empty() => {
            let len = path.len();
            for (name, item) in members {
                crossdb_opt::docindex::push_member(path, name);
                leaves(item, path, out)?;
                path.truncate(len);
            }
            return Ok(());
        }
        Document::Null | Document::Bool(_) | Document::Number(_) | Document::String(_) => {
            leaf_value(d)?
        }
        Document::Array(_) => Some(any(
            Type::Array(Box::new(Type::Int64)),
            Value::Array(Vec::new()),
        )?),
        Document::Object(_) => Some(any(Type::Row(Vec::new()), Value::Row(Vec::new()))?),
    };
    out.push((path.clone(), value));
    Ok(())
}

/// A scalar leaf's value as the inverted index stores it (decision 207): a string as `TEXT`, a number as
/// `DECIMAL(38, s)` or, past 38 digits, `FLOAT64`, a boolean as `BOOLEAN`, all as `ANY`; JSON `null` as NULL. The
/// planner's seeks use it for their literals, so a literal and an equal leaf have one key.
pub(crate) fn leaf_value(d: &Document) -> Result<Option<Value>, FilterError> {
    Ok(match d {
        Document::Bool(b) => Some(any(Type::Boolean, Value::Boolean(*b))?),
        Document::Number(n) => {
            let v = doc::number_value(n);
            let ty = match &v {
                Value::Decimal(d) => Type::Decimal {
                    precision: crossdb_types::num::decimal::MAX_PRECISION,
                    scale: d.scale(),
                },
                _ => Type::Float64,
            };
            Some(any(ty, v)?)
        }
        Document::String(s) => Some(any(Type::Text, Value::Text(s.clone()))?),
        _ => None,
    })
}

/// A value as `ANY` of type `ty`.
pub(crate) fn any(ty: Type, v: Value) -> Result<Value, FilterError> {
    AnyValue::new(ty, v)
        .map(Value::Any)
        .map_err(|e| FilterError::Exec(ExecError::internal(e.to_string())))
}

impl KeyValues for InvertedValues {
    fn values(
        &self,
        row: &[Option<Value>],
    ) -> Result<Vec<Vec<Option<Value>>>, crossdb_diag::Error> {
        let found = self.eval(row).map_err(|e| e.to_diag())?;
        Ok(found
            .into_iter()
            .map(|(p, v)| vec![Some(Value::Text(p)), v])
            .collect())
    }

    fn types(&self) -> Vec<Type> {
        vec![Type::Text, Type::Any]
    }

    fn describe(&self) -> String {
        format!("INVERTED (column {})", self.column)
    }
}
