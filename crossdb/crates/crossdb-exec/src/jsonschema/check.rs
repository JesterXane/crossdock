//! A JSON Schema as a column constraint (DB 18 decision 210): every non-NULL value written to a `DOCUMENT` or `JSON`
//! column must match the schema, or the insert or update fails with `CQ-DML-0009` (`JsonSchemaViolation`) and
//! changes nothing. The table layer knows it only through `crossdb_table::ColumnCheck`.

use std::fmt;
use std::sync::Arc;

use crossdb_catalog::{JsonSchema, JsonSchemaCompiler};
use crossdb_diag::{Code, Diagnostic, Field};
use crossdb_table::ColumnCheck;
use crossdb_types::document::Document;
use crossdb_types::value::Value;

use super::{Registry, Schema};
use crate::error::{ExecError, Result};
use crate::filter::engine_code;

/// A compiled JSON Schema checking one column's values.
#[derive(Debug)]
pub struct SchemaCheck {
    schema: Schema,
    /// The schema's canonical text, for `describe`.
    text: String,
}

impl SchemaCheck {
    /// Compiles `schema` with references resolved through `registry`; an invalid schema is `CQ-DDL-0006`.
    pub fn new(schema: &Document, registry: &Registry) -> Result<SchemaCheck> {
        Ok(SchemaCheck {
            schema: Schema::compile(schema, registry)?,
            text: schema.to_text(),
        })
    }

    fn check_value(&self, value: &Value) -> Result<()> {
        match value {
            Value::Document(d) => self.schema.check(d),
            // A JSON value was checked as JSON when it was written, so it parses.
            Value::Json(text) => self.schema.check(&Document::parse(text)?),
            other => Err(ExecError::internal(format!(
                "a JSON Schema checks DOCUMENT and JSON values, not {}",
                other.kind()
            ))),
        }
    }
}

impl ColumnCheck for SchemaCheck {
    fn check(&self, value: &Value) -> std::result::Result<(), crossdb_diag::Error> {
        self.check_value(value)
            .map_err(|e| crossdb_diag::Error::from_diagnostic(CheckError(e)))
    }

    fn describe(&self) -> String {
        format!("JSON SCHEMA {}", self.text)
    }
}

/// The evaluator's error as a boundary error. A schema failure is `JsonSchemaViolation`, not the `CheckViolation`
/// its SQLSTATE (23514) would give; any other error takes the engine code of its SQLSTATE.
#[derive(Debug)]
struct CheckError(ExecError);

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.message)
    }
}

impl std::error::Error for CheckError {}

impl Diagnostic for CheckError {
    fn code(&self) -> Code {
        if self.0.code == "CQ-DML-0009" {
            Code::JsonSchemaViolation
        } else {
            engine_code(self.0.sqlstate).unwrap_or(Code::InternalError)
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        if self.0.code != "XX000" {
            out.push(Field::new("cq", self.0.code));
        }
    }
}

/// The catalog's JSON Schema compiler (DB 18 decision 229): `CREATE JSON SCHEMA` parses the text, takes its absolute
/// `$id` (without an empty fragment) as its name, and compiles it against its meta-schema with `$ref`s resolved
/// against the bundled meta-schemas and the schemas already registered. A schema can't take a bundled meta-schema's
/// URI. Every refusal is `CQ-DDL-0006`.
#[derive(Debug, Default, Clone, Copy)]
pub struct CatalogCompiler;

impl CatalogCompiler {
    /// The compiler as the catalog takes it.
    pub fn shared() -> Arc<dyn JsonSchemaCompiler> {
        Arc::new(CatalogCompiler)
    }
}

/// A registry with the bundled meta-schemas and every schema in `registered`.
pub fn registry_of(registered: &[Arc<JsonSchema>]) -> Result<Registry> {
    let mut r = Registry::new();
    for s in registered {
        r.add(Some(&s.id), Document::parse(&s.text)?)?;
    }
    Ok(r)
}

impl JsonSchemaCompiler for CatalogCompiler {
    fn compile(
        &self,
        text: &str,
        registered: &[Arc<JsonSchema>],
    ) -> std::result::Result<JsonSchema, String> {
        let doc =
            Document::parse(text).map_err(|e| format!("the JSON Schema isn't valid JSON: {e}"))?;
        let id = Registry::id_of(&doc).map_err(|e| e.message)?;
        let registry = registry_of(registered).map_err(|e| e.message)?;
        if Registry::new().contains(&id) {
            return Err(format!(
                "invalid JSON Schema: '{id}' is a bundled meta-schema's URI"
            ));
        }
        Schema::compile(&doc, &registry).map_err(|e| e.message)?;
        Ok(JsonSchema {
            id,
            text: text.to_owned(),
        })
    }
}
