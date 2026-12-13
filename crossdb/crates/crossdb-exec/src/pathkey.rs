//! Path indexes (DB 18, JAM-745, decisions 45 and 199 to 204): a SQL/JSON path over a document column as a
//! `crossdb-table` [`KeyValues`], evaluated by this crate's path evaluator ([`crate::jsonpath`]).
//!
//! `CREATE INDEX … ON t (doc PATH '$.lines[*].sku' AS TEXT)` gives each row one entry per distinct item the path
//! finds, converted to the declared type as `JSON_VALUE … RETURNING` converts a scalar item. The path's mode is the
//! one its text gives, lax by default (ISO/IEC 9075-2, SQL/JSON path language). A NULL document, a path that finds
//! nothing, and a JSON `null` item give no value (decision 202). An item that can't be converted (an object, an
//! array, or a scalar the type can't hold) fails the write with the conversion's SQLSTATE (decisions 201 and 198).

use crossdb_table::KeyValues;
use crossdb_types::document::Document;
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

use crate::error::ExecError;
use crate::eval::doc;
use crate::eval::time::TimeZone;
use crate::filter::FilterError;
use crate::jsonpath::eval::{self as jsonpath, Out};
use crate::jsonpath::parse::{self as path_parse, Path};

/// A path key part's values: a SQL/JSON path over one document column, converted to a type.
pub struct PathValues {
    column: usize,
    path: Path,
    ty: Type,
    text: String,
}

impl PathValues {
    /// The values of `path_text` over the table's column `column`, of type `column_ty` (`DOCUMENT` or `JSON`),
    /// converted to `ty`. Refused when the column is not a document, `ty` has no key, or the path doesn't parse.
    pub fn new(
        column: usize,
        column_ty: &Type,
        path_text: &str,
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
        let path = path_parse::parse(path_text)?;
        Ok(PathValues {
            column,
            path,
            ty,
            text: path_text.to_string(),
        })
    }

    /// The distinct-or-not values for `row`, in the order the path finds them.
    pub fn eval(&self, row: &[Option<Value>]) -> Result<Vec<Value>, FilterError> {
        let ctx = match row.get(self.column) {
            None => {
                return Err(FilterError::Exec(ExecError::internal(format!(
                    "the row has no column {}",
                    self.column
                ))));
            }
            Some(None) => return Ok(Vec::new()),
            Some(Some(Value::Document(d))) => d.clone(),
            Some(Some(Value::Any(a))) => doc::as_doc(&a.value)?,
            Some(Some(v)) => doc::parse(&crate::eval::cast::text_of(v), false)?,
        };
        let zone = TimeZone::default();
        let env = jsonpath::Env {
            zone: &zone,
            now: 0,
        };
        let mut out = Vec::new();
        for item in jsonpath::query(&self.path, &ctx, &[], env)? {
            let d = match item {
                Out::Doc(d) => d,
                Out::Dt(v) => Document::String(jsonpath::encode_datetime(&v)),
            };
            if let Some(v) = doc::from_doc(&d, &self.ty)? {
                out.push(v);
            }
        }
        Ok(out)
    }
}

impl KeyValues for PathValues {
    fn values(&self, row: &[Option<Value>]) -> Result<Vec<Value>, crossdb_diag::Error> {
        self.eval(row).map_err(|e| e.to_diag())
    }

    fn ty(&self) -> Type {
        self.ty.clone()
    }

    fn describe(&self) -> String {
        self.text.clone()
    }
}
