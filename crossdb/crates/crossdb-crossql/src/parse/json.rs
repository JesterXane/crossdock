//! SQL/JSON (grammar: "SQL/JSON"; ISO/IEC 9075-2 SQL/JSON functions and JSON_TABLE).

use super::{Exp, Parser, R};
use crate::ast::*;
use crate::keywords::Kw;
use crate::token::{P, Tok};

/// The keywords that start a `JsonFunction`.
pub(crate) fn is_json_function(k: Kw) -> bool {
    matches!(
        k,
        Kw::JsonValue
            | Kw::JsonQuery
            | Kw::JsonExists
            | Kw::JsonObject
            | Kw::JsonArray
            | Kw::JsonObjectagg
            | Kw::JsonArrayagg
            | Kw::JsonSerialize
            | Kw::JsonScalar
            | Kw::Json
    )
}

const BEHAVIOR_START: &[Kw] = &[
    Kw::Error,
    Kw::Null,
    Kw::True,
    Kw::False,
    Kw::Unknown,
    Kw::Empty,
    Kw::Default,
];

impl Parser<'_> {
    fn format_json(&mut self) -> R<bool> {
        if self.eat_kw(Kw::Format) {
            self.expect_kw(Kw::Json)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// `JsonContext ::= Additive ('FORMAT' 'JSON')?`.
    fn json_context(&mut self) -> R<JsonContext> {
        let expr = self.additive(false)?;
        Ok(JsonContext {
            expr,
            format_json: self.format_json()?,
        })
    }

    /// `JsonPassing?`.
    fn json_passing(&mut self) -> R<Vec<(Id<Expr>, Ident)>> {
        let mut v = Vec::new();
        if self.eat_kw(Kw::Passing) {
            loop {
                let e = self.additive(false)?;
                self.expect_kw(Kw::As)?;
                v.push((e, self.ident()?));
                if !self.eat_p(P::Comma) {
                    break;
                }
            }
        }
        Ok(v)
    }

    fn starts_json_behavior(&mut self) -> bool {
        let mut any = false;
        for &k in BEHAVIOR_START {
            any |= self.at_kw(k);
        }
        any
    }

    /// `JsonBehavior`.
    fn json_behavior(&mut self) -> R<JsonBehavior> {
        let kind = self.expect_one_of(BEHAVIOR_START)?;
        let mut b = JsonBehavior {
            kind,
            empty: None,
            default: None,
            on: Kw::Error,
        };
        match kind {
            Kw::Empty => b.empty = self.eat_one_of(&[Kw::Array, Kw::Object]),
            Kw::Default => b.default = Some(self.additive(false)?),
            _ => {}
        }
        self.expect_kw(Kw::On)?;
        b.on = self.expect_one_of(&[Kw::Empty, Kw::Error])?;
        Ok(b)
    }

    fn json_behaviors(&mut self) -> R<Vec<JsonBehavior>> {
        let mut v = Vec::new();
        while self.starts_json_behavior() {
            v.push(self.json_behavior()?);
        }
        Ok(v)
    }

    /// `JsonWrapper?`.
    fn json_wrapper_opt(&mut self) -> R<Option<JsonWrapper>> {
        if self.eat_kw(Kw::Without) {
            self.eat_kw(Kw::Array);
            self.expect_kw(Kw::Wrapper)?;
            return Ok(Some(JsonWrapper {
                with: false,
                condition: None,
            }));
        }
        if self.eat_kw(Kw::With) {
            let condition = self.eat_one_of(&[Kw::Conditional, Kw::Unconditional]);
            self.eat_kw(Kw::Array);
            self.expect_kw(Kw::Wrapper)?;
            return Ok(Some(JsonWrapper {
                with: true,
                condition,
            }));
        }
        Ok(None)
    }

    /// `JsonQuotes?`.
    fn json_quotes_opt(&mut self) -> R<Option<JsonQuotes>> {
        let Some(k) = self.eat_one_of(&[Kw::Keep, Kw::Omit]) else {
            return Ok(None);
        };
        self.expect_kw(Kw::Quotes)?;
        let on_scalar_string = if self.eat_kw(Kw::On) {
            self.expect_kw(Kw::Scalar)?;
            self.expect_kw(Kw::String)?;
            true
        } else {
            false
        };
        Ok(Some(JsonQuotes {
            keep: k == Kw::Keep,
            on_scalar_string,
        }))
    }

    /// `JsonOutputType`.
    fn json_output_type(&mut self) -> R<JsonOutputType> {
        let first = self.expect_one_of(&[
            Kw::Json,
            Kw::Document,
            Kw::Text,
            Kw::Varchar,
            Kw::Character,
            Kw::Char,
            Kw::Clob,
            Kw::Blob,
            Kw::Bytes,
        ])?;
        let mut words = vec![first];
        let mut length = None;
        match first {
            Kw::Varchar => {
                if self.eat_p(P::LParen) {
                    length = Some(self.exact_number()?);
                    self.expect_p(P::RParen)?;
                }
            }
            Kw::Character | Kw::Char if self.eat_kw(Kw::Varying) => {
                words.push(Kw::Varying);
                self.expect_p(P::LParen)?;
                length = Some(self.exact_number()?);
                self.expect_p(P::RParen)?;
            }
            _ => {}
        }
        Ok(JsonOutputType {
            words,
            length,
            format_json: self.format_json()?,
        })
    }

    fn returning_output(&mut self) -> R<Option<JsonOutputType>> {
        if self.eat_kw(Kw::Returning) {
            return Ok(Some(self.json_output_type()?));
        }
        Ok(None)
    }

    /// `JsonNullClause?` (ll2: `NULL ON` / `ABSENT ON`): `Some(true)` for NULL ON NULL.
    fn json_null_clause(&mut self) -> R<Option<bool>> {
        if matches!(self.peek(), Tok::Kw(Kw::Null | Kw::Absent)) && self.nth(1) == Tok::Kw(Kw::On) {
            let null = self.peek() == Tok::Kw(Kw::Null);
            self.bump();
            self.bump();
            self.expect_kw(Kw::Null)?;
            return Ok(Some(null));
        }
        self.note(Exp::Kw(Kw::Null));
        self.note(Exp::Kw(Kw::Absent));
        Ok(None)
    }

    /// `JsonUniqueKeys?`: `Some(true)` for WITH UNIQUE KEYS.
    fn json_unique_keys(&mut self) -> R<Option<bool>> {
        let Some(k) = self.eat_one_of(&[Kw::With, Kw::Without]) else {
            return Ok(None);
        };
        self.expect_kw(Kw::Unique)?;
        self.eat_kw(Kw::Keys);
        Ok(Some(k == Kw::With))
    }

    /// `JsonConstructorOptions`.
    fn json_constructor_options(&mut self) -> R<JsonOptions> {
        let null_on_null = self.json_null_clause()?;
        let unique_keys = self.json_unique_keys()?;
        let returning = self.returning_output()?;
        Ok(JsonOptions {
            null_on_null,
            unique_keys,
            returning,
        })
    }

    /// Whether only `JsonConstructorOptions` (or nothing) follows: `)`, `NULL ON`, `ABSENT ON`, `WITH`, `WITHOUT`
    /// or `RETURNING`.
    fn at_constructor_options(&self) -> bool {
        match self.peek() {
            Tok::Punct(P::RParen) | Tok::Kw(Kw::With | Kw::Without | Kw::Returning) => true,
            Tok::Kw(Kw::Null | Kw::Absent) => self.nth(1) == Tok::Kw(Kw::On),
            _ => false,
        }
    }

    /// `JsonKeyValue ::= 'KEY'? Additive ('VALUE' | ':') Additive ('FORMAT' 'JSON')?`.
    fn json_key_value(&mut self) -> R<JsonKeyValue> {
        let key_keyword = self.eat_kw(Kw::Key);
        let key = self.additive(false)?;
        let value_keyword = if self.eat_kw(Kw::Value) {
            true
        } else {
            self.expect_p(P::Colon)?;
            false
        };
        let value = self.additive(false)?;
        Ok(JsonKeyValue {
            key_keyword,
            key,
            value_keyword,
            value,
            format_json: self.format_json()?,
        })
    }

    /// The `( JsonContext , Additive JsonPassing?` common to JSON_VALUE, JSON_QUERY and JSON_EXISTS.
    #[allow(clippy::type_complexity)]
    fn json_query_head(&mut self) -> R<(JsonContext, Id<Expr>, Vec<(Id<Expr>, Ident)>)> {
        self.expect_p(P::LParen)?;
        let context = self.json_context()?;
        self.expect_p(P::Comma)?;
        let path = self.additive(false)?;
        let passing = self.json_passing()?;
        Ok((context, path, passing))
    }

    /// `JsonFunction`.
    pub(crate) fn json_function(&mut self) -> R<Id<JsonFunction>> {
        let start = self.span().start;
        let Tok::Kw(k) = self.peek() else {
            return Err(self.fail());
        };
        self.bump();
        let f = match k {
            Kw::JsonValue => {
                let (context, path, passing) = self.json_query_head()?;
                let returning = if self.eat_kw(Kw::Returning) {
                    Some(self.ty()?)
                } else {
                    None
                };
                let behaviors = self.json_behaviors()?;
                JsonFunction::Value {
                    context,
                    path,
                    passing,
                    returning,
                    behaviors,
                }
            }
            Kw::JsonQuery => {
                let (context, path, passing) = self.json_query_head()?;
                let returning = self.returning_output()?;
                let wrapper = self.json_wrapper_opt()?;
                let quotes = self.json_quotes_opt()?;
                let behaviors = self.json_behaviors()?;
                JsonFunction::Query {
                    context,
                    path,
                    passing,
                    returning,
                    wrapper,
                    quotes,
                    behaviors,
                }
            }
            Kw::JsonExists => {
                let (context, path, passing) = self.json_query_head()?;
                let behavior = if self.starts_json_behavior() {
                    Some(self.json_behavior()?)
                } else {
                    None
                };
                JsonFunction::Exists {
                    context,
                    path,
                    passing,
                    behavior,
                }
            }
            Kw::JsonObject => {
                self.expect_p(P::LParen)?;
                let mut members = Vec::new();
                if !self.at_constructor_options() {
                    loop {
                        members.push(self.json_key_value()?);
                        if !self.eat_p(P::Comma) {
                            break;
                        }
                    }
                }
                JsonFunction::Object {
                    members,
                    options: self.json_constructor_options()?,
                }
            }
            Kw::JsonArray => {
                self.expect_p(P::LParen)?;
                let qs = self.span().start;
                let mut is_query = false;
                for k in [Kw::Select, Kw::From, Kw::Values, Kw::Table] {
                    is_query |= self.at_kw(k);
                }
                if is_query {
                    let left = self.simple_query()?;
                    let query = self.query_rest(None, left, qs)?;
                    let returning = self.returning_output()?;
                    JsonFunction::ArrayQuery { query, returning }
                } else {
                    let mut elements = Vec::new();
                    if !self.at_constructor_options() {
                        loop {
                            let e = self.additive(false)?;
                            elements.push((e, self.format_json()?));
                            if !self.eat_p(P::Comma) {
                                break;
                            }
                        }
                    }
                    JsonFunction::Array {
                        elements,
                        options: self.json_constructor_options()?,
                    }
                }
            }
            Kw::JsonObjectagg => {
                self.expect_p(P::LParen)?;
                let member = self.json_key_value()?;
                JsonFunction::ObjectAgg {
                    member,
                    options: self.json_constructor_options()?,
                }
            }
            Kw::JsonArrayagg => {
                self.expect_p(P::LParen)?;
                let expr = self.additive(false)?;
                let format_json = self.format_json()?;
                let order_by = if self.at_kw(Kw::Order) {
                    self.order_by()?
                } else {
                    Vec::new()
                };
                let null_on_null = self.json_null_clause()?;
                let returning = self.returning_output()?;
                JsonFunction::ArrayAgg {
                    expr,
                    format_json,
                    order_by,
                    options: JsonOptions {
                        null_on_null,
                        unique_keys: None,
                        returning,
                    },
                }
            }
            Kw::JsonSerialize => {
                self.expect_p(P::LParen)?;
                let expr = self.additive(false)?;
                let format_json = self.format_json()?;
                JsonFunction::Serialize {
                    expr,
                    format_json,
                    returning: self.returning_output()?,
                }
            }
            Kw::JsonScalar => {
                self.expect_p(P::LParen)?;
                JsonFunction::Scalar(self.expr()?)
            }
            _ => {
                self.expect_p(P::LParen)?;
                let expr = self.additive(false)?;
                let format_json = self.format_json()?;
                JsonFunction::Parse {
                    expr,
                    format_json,
                    unique_keys: self.json_unique_keys()?,
                }
            }
        };
        self.expect_p(P::RParen)?;
        Ok(self.ast.push(f, self.since(start)))
    }

    /// `JsonTablePath ::= StringLiteral | PARAMETER | '?'`.
    fn json_table_path(&mut self) -> R<JsonTablePath> {
        match self.peek() {
            Tok::String => Ok(JsonTablePath::String(self.string_literal()?)),
            Tok::Param => Ok(JsonTablePath::Param(self.parameter()?)),
            Tok::Punct(P::Question) => {
                self.bump();
                Ok(JsonTablePath::Param(Param::Positional))
            }
            _ => {
                self.note(Exp::String);
                self.note(Exp::Param);
                self.note(Exp::P(P::Question));
                Err(self.fail())
            }
        }
    }

    fn json_table_columns(&mut self) -> R<Vec<JsonTableColumn>> {
        self.nest(|p| p.json_table_columns_inner())
    }

    fn json_table_columns_inner(&mut self) -> R<Vec<JsonTableColumn>> {
        self.expect_kw(Kw::Columns)?;
        self.expect_p(P::LParen)?;
        let mut v = vec![self.json_table_column()?];
        while self.eat_p(P::Comma) {
            v.push(self.json_table_column()?);
        }
        self.expect_p(P::RParen)?;
        Ok(v)
    }

    /// `JsonTableColumn`.
    fn json_table_column(&mut self) -> R<JsonTableColumn> {
        if self.eat_kw(Kw::Nested) {
            self.eat_kw(Kw::Path);
            let path = self.json_table_path()?;
            let name = if self.eat_kw(Kw::As) {
                Some(self.ident()?)
            } else {
                None
            };
            let columns = self.json_table_columns()?;
            return Ok(JsonTableColumn::Nested {
                path,
                name,
                columns,
            });
        }
        let name = self.ident()?;
        if self.eat_kw(Kw::For) {
            self.expect_kw(Kw::Ordinality)?;
            return Ok(JsonTableColumn::Ordinality(name));
        }
        let ty = self.ty()?;
        let format_json = self.format_json()?;
        let exists = self.eat_kw(Kw::Exists);
        let path = if self.eat_kw(Kw::Path) {
            Some(self.json_table_path()?)
        } else {
            None
        };
        let wrapper = self.json_wrapper_opt()?;
        let quotes = self.json_quotes_opt()?;
        let behaviors = self.json_behaviors()?;
        Ok(JsonTableColumn::Regular {
            name,
            ty,
            format_json,
            exists,
            path,
            wrapper,
            quotes,
            behaviors,
        })
    }

    /// `JsonTable`.
    pub(crate) fn json_table(&mut self) -> R<Id<JsonTable>> {
        let start = self.expect_kw(Kw::JsonTable)?.start;
        self.expect_p(P::LParen)?;
        let context = self.json_context()?;
        self.expect_p(P::Comma)?;
        let path = self.json_table_path()?;
        let path_name = if self.eat_kw(Kw::As) {
            Some(self.ident()?)
        } else {
            None
        };
        let passing = self.json_passing()?;
        let columns = self.json_table_columns()?;
        let on_error = if let Some(k) = self.eat_one_of(&[Kw::Error, Kw::Empty]) {
            if k == Kw::Empty {
                self.eat_kw(Kw::Array);
            }
            self.expect_kw(Kw::On)?;
            self.expect_kw(Kw::Error)?;
            Some(k)
        } else {
            None
        };
        self.expect_p(P::RParen)?;
        Ok(self.ast.push(
            JsonTable {
                context,
                path,
                path_name,
                passing,
                columns,
                on_error,
            },
            self.since(start),
        ))
    }
}
