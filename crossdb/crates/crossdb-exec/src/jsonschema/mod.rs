//! JSON Schema 2020-12 validation (DB 18, JAM-745, decisions 210 to 217 and 224).
//!
//! The dialect is JSON Schema Draft 2020-12: Core (<https://json-schema.org/draft/2020-12/json-schema-core>) and
//! Validation (<https://json-schema.org/draft/2020-12/json-schema-validation>).
//!
//! - **References** (decision 211). `$ref` and `$dynamicRef` resolve against base URIs by RFC 3986 ([`uri`]). They
//!   may point inside the schema (JSON Pointer fragments, `$anchor`, `$dynamicAnchor`, embedded `$id` resources), to
//!   the bundled 2020-12 meta-schemas, or to any schema added to the [`Registry`] (the catalog's schemas, by `$id`).
//!   Nothing is ever fetched over a network.
//! - **Vocabularies.** A schema's dialect comes from `$schema` (the 2020-12 meta-schema by default). A custom
//!   meta-schema's `$vocabulary` turns the standard vocabularies on or off; an unknown vocabulary it requires is
//!   refused, and one it marks optional is ignored.
//! - **`format`** is an annotation only (decision 212): it never fails validation, as the format-annotation
//!   vocabulary specifies. The content and meta-data keywords are annotations too.
//! - **`pattern`** and **`patternProperties`** use ECMA-262 regular expressions ([`crate::regex::ecma`], decision
//!   213), which match anywhere in the string.
//! - **Numbers** are exact ([`number`]): `multipleOf`, the bounds and `type: integer` never round.
//! - **The result** (decision 216) is valid, or the first failure: the keyword's location through every `$ref`
//!   followed (`keywordLocation`), and the failing value's location (`instanceLocation`), both JSON Pointers, as in
//!   Core section 12.4's output units.
//!
//! A schema is checked against its meta-schema when it is compiled. A schema that isn't valid, uses an unknown
//! `$schema` or reference, or makes evaluation loop on the same value is refused with `CQ-DDL-0006` (42P17,
//! decision 225).

mod check;
pub mod number;
pub mod uri;

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use crossdb_types::document::{Document, JsonNumber};

use crate::error::{ExecError, Result};
use crate::regex::ecma::EcmaRegex;
use uri::{UriRef, percent_decode};

pub use check::{CatalogCompiler, SchemaCheck, registry_of};

/// The 2020-12 dialect's meta-schema.
pub const DIALECT: &str = "https://json-schema.org/draft/2020-12/schema";

/// The base URI of a schema that has no `$id` and no retrieval URI.
pub const DEFAULT_BASE: &str = "urn:crossdb:json-schema";

/// The bundled meta-schemas, pinned in `crossdb/data/json-schema/2020-12/` (decision 224).
const META_SCHEMAS: &[(&str, &str)] = &[
    (
        DIALECT,
        include_str!("../../../../data/json-schema/2020-12/schema.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/core",
        include_str!("../../../../data/json-schema/2020-12/meta/core.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/applicator",
        include_str!("../../../../data/json-schema/2020-12/meta/applicator.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/unevaluated",
        include_str!("../../../../data/json-schema/2020-12/meta/unevaluated.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/validation",
        include_str!("../../../../data/json-schema/2020-12/meta/validation.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/meta-data",
        include_str!("../../../../data/json-schema/2020-12/meta/meta-data.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/format-annotation",
        include_str!("../../../../data/json-schema/2020-12/meta/format-annotation.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/format-assertion",
        include_str!("../../../../data/json-schema/2020-12/meta/format-assertion.json"),
    ),
    (
        "https://json-schema.org/draft/2020-12/meta/content",
        include_str!("../../../../data/json-schema/2020-12/meta/content.json"),
    ),
];

/// The vocabularies, as bits.
const CORE: u8 = 1;
const APPLICATOR: u8 = 2;
const UNEVALUATED: u8 = 4;
const VALIDATION: u8 = 8;
/// The 2020-12 dialect's vocabularies; the annotation-only ones (meta-data, format-annotation, content) need no bit.
const ALL: u8 = CORE | APPLICATOR | UNEVALUATED | VALIDATION;

/// A vocabulary URI's bit, `Some(0)` for an annotation-only vocabulary, `None` if unknown.
fn vocabulary(uri: &str) -> Option<u8> {
    Some(match uri {
        "https://json-schema.org/draft/2020-12/vocab/core" => CORE,
        "https://json-schema.org/draft/2020-12/vocab/applicator" => APPLICATOR,
        "https://json-schema.org/draft/2020-12/vocab/unevaluated" => UNEVALUATED,
        "https://json-schema.org/draft/2020-12/vocab/validation" => VALIDATION,
        "https://json-schema.org/draft/2020-12/vocab/meta-data"
        | "https://json-schema.org/draft/2020-12/vocab/format-annotation"
        | "https://json-schema.org/draft/2020-12/vocab/content" => 0,
        _ => return None,
    })
}

fn invalid(what: impl std::fmt::Display) -> ExecError {
    ExecError::invalid_json_schema(format!("invalid JSON Schema: {what}"))
}

/// The schemas references can reach: the bundled meta-schemas and any schemas added, each under its retrieval URI.
#[derive(Clone, Debug)]
pub struct Registry {
    docs: Vec<(String, Arc<Document>)>,
}

impl Default for Registry {
    fn default() -> Self {
        Registry::new()
    }
}

impl Registry {
    /// A registry holding the bundled 2020-12 meta-schemas.
    pub fn new() -> Registry {
        let docs = META_SCHEMAS
            .iter()
            .map(|(uri, text)| {
                let doc = Document::parse(text).expect("a bundled meta-schema is valid JSON");
                (uri.to_string(), Arc::new(doc))
            })
            .collect();
        Registry { docs }
    }

    /// Whether a schema is held under `uri` (a bundled meta-schema or one added).
    pub fn contains(&self, uri: &str) -> bool {
        self.docs.iter().any(|(u, _)| u == uri)
    }

    /// The `$id` a schema registers under: its `$id` without an empty fragment, when it is an absolute URI without
    /// a fragment.
    pub fn id_of(schema: &Document) -> Result<String> {
        let id = match schema {
            Document::Object(m) => match m.iter().find(|(k, _)| k == "$id") {
                Some((_, Document::String(id))) => id.trim_end_matches('#').to_string(),
                _ => return Err(invalid("a registered schema needs an absolute $id")),
            },
            _ => return Err(invalid("a registered schema needs an absolute $id")),
        };
        let parsed = UriRef::parse(&id);
        if !parsed.is_absolute() || parsed.fragment.is_some() {
            return Err(invalid(format!(
                "'{id}' is not an absolute URI without a fragment"
            )));
        }
        Ok(id)
    }

    /// Adds a schema under `uri`, an absolute URI without a fragment; with `None`, under its own `$id`, which must then
    /// be absolute. The schema isn't compiled or checked here.
    pub fn add(&mut self, uri: Option<&str>, schema: Document) -> Result<()> {
        let uri = match uri {
            Some(u) => u.to_string(),
            None => Registry::id_of(&schema)?,
        };
        let parsed = UriRef::parse(&uri);
        if !parsed.is_absolute() || parsed.fragment.is_some() {
            return Err(invalid(format!(
                "'{uri}' is not an absolute URI without a fragment"
            )));
        }
        if let Some(entry) = self.docs.iter_mut().find(|(u, _)| *u == uri) {
            entry.1 = Arc::new(schema);
        } else {
            self.docs.push((uri, Arc::new(schema)));
        }
        Ok(())
    }
}

/// A step in a JSON Pointer.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Seg {
    Key(String),
    Index(usize),
}

fn pointer_text(path: &[Seg]) -> String {
    let mut s = String::new();
    for seg in path {
        s.push('/');
        match seg {
            Seg::Key(k) => s.push_str(&k.replace('~', "~0").replace('/', "~1")),
            Seg::Index(i) => s.push_str(&i.to_string()),
        }
    }
    s
}

fn member<'d>(doc: &'d Document, key: &str) -> Option<&'d Document> {
    match doc {
        Document::Object(m) => m
            .binary_search_by(|(k, _)| k.as_bytes().cmp(key.as_bytes()))
            .ok()
            .map(|i| &m[i].1),
        _ => None,
    }
}

fn walk<'d>(doc: &'d Document, path: &[Seg]) -> Option<&'d Document> {
    let mut v = doc;
    for seg in path {
        v = match (seg, v) {
            (Seg::Key(k), _) => member(v, k)?,
            (Seg::Index(i), Document::Array(a)) => a.get(*i)?,
            _ => return None,
        };
    }
    Some(v)
}

/// A JSON Pointer fragment (RFC 6901, section 6: percent-decoded first) as steps into `doc`; array indices are
/// numbers only where the value there is an array.
fn parse_pointer(doc: &Document, fragment: &str) -> Option<Vec<Seg>> {
    let text = percent_decode(fragment)?;
    if text.is_empty() {
        return Some(Vec::new());
    }
    let text = text.strip_prefix('/')?;
    let mut path = Vec::new();
    let mut v = doc;
    for raw in text.split('/') {
        let token = raw.replace("~1", "/").replace("~0", "~");
        let (seg, next) = match v {
            Document::Array(a) => {
                let i: usize = token.parse().ok()?;
                if token.len() > 1 && token.starts_with('0') {
                    return None;
                }
                (Seg::Index(i), a.get(i)?)
            }
            _ => {
                let next = member(v, &token)?;
                (Seg::Key(token), next)
            }
        };
        path.push(seg);
        v = next;
    }
    Some(path)
}

/// A schema resource: a document root or a subschema with `$id`.
#[derive(Debug)]
struct Resource {
    uri: String,
    doc: usize,
    path: Vec<Seg>,
    /// `$schema` here, resolved, if any.
    meta: Option<String>,
    /// `$anchor` and `$dynamicAnchor` names, with their locations.
    anchors: HashMap<String, Vec<Seg>>,
    dynamic: BTreeSet<String>,
}

/// The keywords whose values are subschemas, by shape.
const ONE: &[&str] = &[
    "additionalProperties",
    "contains",
    "else",
    "if",
    "items",
    "not",
    "propertyNames",
    "then",
    "unevaluatedItems",
    "unevaluatedProperties",
];
const LIST: &[&str] = &["allOf", "anyOf", "oneOf", "prefixItems"];
const MAP: &[&str] = &[
    "$defs",
    "dependentSchemas",
    "patternProperties",
    "properties",
];

struct Index {
    docs: Vec<Arc<Document>>,
    resources: Vec<Resource>,
    by_uri: HashMap<String, usize>,
}

impl Index {
    fn build(registry: &Registry, root: &Document) -> Result<(Index, usize)> {
        let mut ix = Index {
            docs: Vec::new(),
            resources: Vec::new(),
            by_uri: HashMap::new(),
        };
        for (uri, doc) in &registry.docs {
            ix.docs.push(doc.clone());
            let d = ix.docs.len() - 1;
            ix.add_doc(d, uri)?;
        }
        ix.docs.push(Arc::new(root.clone()));
        let d = ix.docs.len() - 1;
        let root_res = ix.add_doc(d, DEFAULT_BASE)?;
        Ok((ix, root_res))
    }

    /// Indexes a document retrieved from `uri`; returns its root resource.
    fn add_doc(&mut self, doc: usize, uri: &str) -> Result<usize> {
        let base = UriRef::parse(uri);
        let id = self.resources.len();
        self.resources.push(Resource {
            uri: uri.to_string(),
            doc,
            path: Vec::new(),
            meta: None,
            anchors: HashMap::new(),
            dynamic: BTreeSet::new(),
        });
        self.by_uri.insert(uri.to_string(), id);
        let d = self.docs[doc].clone();
        self.walk_schema(&d, Vec::new(), &base, id, true)?;
        Ok(id)
    }

    fn walk_schema(
        &mut self,
        v: &Document,
        path: Vec<Seg>,
        base: &UriRef,
        res: usize,
        is_root: bool,
    ) -> Result<()> {
        let Document::Object(_) = v else {
            return Ok(());
        };
        let (mut base, mut res) = (base.clone(), res);
        if let Some(Document::String(id)) = member(v, "$id") {
            let r = UriRef::parse(id);
            if r.fragment.as_deref().is_some_and(|f| !f.is_empty()) {
                return Err(invalid(format!("$id '{id}' has a fragment")));
            }
            let uri = r.resolve(&base).without_fragment();
            let text = uri.to_string();
            if is_root {
                // The document's root: its $id is its canonical URI; the retrieval URI stays an alias.
                self.resources[res].uri = text.clone();
                self.by_uri.insert(text, res);
            } else {
                let id = self.resources.len();
                self.resources.push(Resource {
                    uri: text.clone(),
                    doc: self.resources[res].doc,
                    path: path.clone(),
                    meta: None,
                    anchors: HashMap::new(),
                    dynamic: BTreeSet::new(),
                });
                self.by_uri.insert(text, id);
                res = id;
            }
            base = uri;
        }
        if let Some(Document::String(s)) = member(v, "$schema") {
            self.resources[res].meta = Some(
                UriRef::parse(s)
                    .resolve(&base)
                    .without_fragment()
                    .to_string(),
            );
        }
        for (key, dynamic) in [("$anchor", false), ("$dynamicAnchor", true)] {
            if let Some(Document::String(name)) = member(v, key) {
                self.resources[res]
                    .anchors
                    .insert(name.clone(), path.clone());
                if dynamic {
                    self.resources[res].dynamic.insert(name.clone());
                }
            }
        }
        let Document::Object(members) = v else {
            return Ok(());
        };
        for (k, child) in members {
            let mut p = path.clone();
            p.push(Seg::Key(k.clone()));
            let k = k.as_str();
            match child {
                _ if ONE.contains(&k) => self.walk_schema(child, p, &base, res, false)?,
                Document::Array(items) if LIST.contains(&k) => {
                    for (i, item) in items.iter().enumerate() {
                        let mut q = p.clone();
                        q.push(Seg::Index(i));
                        self.walk_schema(item, q, &base, res, false)?;
                    }
                }
                Document::Object(entries) if MAP.contains(&k) => {
                    for (name, item) in entries {
                        let mut q = p.clone();
                        q.push(Seg::Key(name.clone()));
                        self.walk_schema(item, q, &base, res, false)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The resource a location belongs to: the one in the same document with the longest path that prefixes it.
    fn resource_of(&self, doc: usize, path: &[Seg]) -> usize {
        let mut best: Option<usize> = None;
        for (i, r) in self.resources.iter().enumerate() {
            if r.doc == doc
                && path.starts_with(&r.path)
                && best.is_none_or(|b| self.resources[b].path.len() < r.path.len())
            {
                best = Some(i);
            }
        }
        best.expect("every document has a root resource")
    }

    /// The enclosing resource of resource `r`, if any.
    fn parent(&self, r: usize) -> Option<usize> {
        let res = &self.resources[r];
        if res.path.is_empty() {
            return None;
        }
        Some(self.resource_of(res.doc, &res.path[..res.path.len() - 1]))
    }

    /// The meta-schema that applies to resource `r`.
    fn meta_of(&self, r: usize) -> String {
        let mut at = Some(r);
        while let Some(i) = at {
            if let Some(m) = &self.resources[i].meta {
                return m.clone();
            }
            at = self.parent(i);
        }
        DIALECT.to_string()
    }

    /// The active vocabularies of meta-schema `meta`.
    fn vocabularies(&self, meta: &str) -> Result<u8> {
        if meta == DIALECT {
            return Ok(ALL);
        }
        let Some(&r) = self.by_uri.get(meta) else {
            return Err(invalid(format!("unknown $schema '{meta}'")));
        };
        let res = &self.resources[r];
        let node = walk(&self.docs[res.doc], &res.path).expect("indexed");
        let Some(Document::Object(vocab)) = member(node, "$vocabulary") else {
            return Ok(ALL);
        };
        let mut bits = 0;
        for (uri, required) in vocab {
            match vocabulary(uri) {
                Some(b) => bits |= b,
                None if *required == Document::Bool(true) => {
                    return Err(invalid(format!(
                        "the meta-schema requires the unknown vocabulary '{uri}'"
                    )));
                }
                None => {}
            }
        }
        Ok(bits)
    }

    /// Resolves a reference from resource `from`: the target's location.
    fn resolve(&self, from: usize, reference: &str) -> Result<(usize, Vec<Seg>)> {
        let base = UriRef::parse(&self.resources[from].uri);
        let target = UriRef::parse(reference).resolve(&base);
        let uri = target.without_fragment().to_string();
        let Some(&r) = self.by_uri.get(&uri) else {
            return Err(invalid(format!(
                "the reference '{reference}' names an unknown schema '{uri}'"
            )));
        };
        let res = &self.resources[r];
        let fragment = target.fragment.unwrap_or_default();
        if fragment.is_empty() || fragment.starts_with('/') {
            let root = walk(&self.docs[res.doc], &res.path).expect("indexed");
            let rel = parse_pointer(root, &fragment)
                .ok_or_else(|| invalid(format!("the reference '{reference}' points at nothing")))?;
            let mut path = res.path.clone();
            path.extend(rel);
            Ok((res.doc, path))
        } else {
            let name = percent_decode(&fragment).unwrap_or(fragment);
            match res.anchors.get(&name) {
                Some(p) => Ok((res.doc, p.clone())),
                None => Err(invalid(format!(
                    "the reference '{reference}' names an unknown anchor"
                ))),
            }
        }
    }
}

type NodeId = usize;

/// JSON types, as bits.
const T_NULL: u8 = 1;
const T_BOOLEAN: u8 = 2;
const T_INTEGER: u8 = 4;
const T_NUMBER: u8 = 8;
const T_STRING: u8 = 16;
const T_ARRAY: u8 = 32;
const T_OBJECT: u8 = 64;

fn type_bit(name: &str) -> Option<u8> {
    Some(match name {
        "null" => T_NULL,
        "boolean" => T_BOOLEAN,
        "integer" => T_INTEGER,
        "number" => T_NUMBER,
        "string" => T_STRING,
        "array" => T_ARRAY,
        "object" => T_OBJECT,
        _ => return None,
    })
}

fn type_name(v: &Document) -> &'static str {
    match v {
        Document::Null => "null",
        Document::Bool(_) => "boolean",
        Document::Number(n) if number::is_integer(n) => "integer",
        Document::Number(_) => "number",
        Document::String(_) => "string",
        Document::Array(_) => "array",
        Document::Object(_) => "object",
    }
}

#[derive(Debug)]
enum Kw {
    Ref(NodeId),
    DynamicRef {
        target: NodeId,
        anchor: Option<String>,
    },
    Type(u8),
    Const(Document),
    Enum(Vec<Document>),
    MultipleOf(JsonNumber),
    Maximum(JsonNumber),
    ExclusiveMaximum(JsonNumber),
    Minimum(JsonNumber),
    ExclusiveMinimum(JsonNumber),
    MaxLength(u64),
    MinLength(u64),
    Pattern(Arc<EcmaRegex>),
    MaxItems(u64),
    MinItems(u64),
    UniqueItems,
    MaxProperties(u64),
    MinProperties(u64),
    Required(Vec<String>),
    DependentRequired(Vec<(String, Vec<String>)>),
    AllOf(Vec<NodeId>),
    AnyOf(Vec<NodeId>),
    OneOf(Vec<NodeId>),
    Not(NodeId),
    If {
        cond: NodeId,
        then: Option<NodeId>,
        otherwise: Option<NodeId>,
    },
    DependentSchemas(Vec<(String, NodeId)>),
    PrefixItems(Vec<NodeId>),
    Items {
        node: NodeId,
        prefix: usize,
    },
    Contains {
        node: NodeId,
        min: u64,
        max: Option<u64>,
    },
    Properties(Vec<(String, NodeId)>),
    PatternProperties(Vec<(Arc<EcmaRegex>, NodeId)>),
    AdditionalProperties(NodeId),
    PropertyNames(NodeId),
    UnevaluatedItems(NodeId),
    UnevaluatedProperties(NodeId),
}

#[derive(Debug)]
struct Node {
    /// `Some` for a boolean schema.
    always: Option<bool>,
    /// Keywords in evaluation order, each with its name; the unevaluated keywords come last.
    kws: Vec<(&'static str, Kw)>,
    /// The resource this schema belongs to, for the dynamic scope.
    resource: usize,
}

/// A compiled schema, ready to validate documents. It is immutable and can be shared between threads.
#[derive(Debug)]
pub struct Schema {
    nodes: Vec<Node>,
    root: NodeId,
    /// For each resource, its dynamic anchors' compiled nodes.
    dynamic: HashMap<(usize, String), NodeId>,
    /// Each resource's dynamic anchor names.
    dynamic_names: Vec<BTreeSet<String>>,
}

/// Why a document isn't valid: the first failure (decision 216).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The failing keyword, as a JSON Pointer through the schema and every reference followed.
    pub keyword_location: String,
    /// The failing value, as a JSON Pointer into the document.
    pub instance_location: String,
    pub message: String,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} (keywordLocation '{}', instanceLocation '{}')",
            self.message, self.keyword_location, self.instance_location
        )
    }
}

struct Compiler<'i> {
    ix: &'i Index,
    nodes: Vec<Node>,
    memo: HashMap<(usize, Vec<Seg>), NodeId>,
    regexes: HashMap<String, Arc<EcmaRegex>>,
    dynamic: HashMap<(usize, String), NodeId>,
    /// Dynamic anchor names some `$dynamicRef` may jump to.
    wanted: BTreeSet<String>,
}

fn non_negative(v: &Document, key: &str) -> Result<u64> {
    match v {
        Document::Number(n)
            if number::is_integer(n) && number::cmp(n, &JsonNumber::Zero).is_ge() =>
        {
            Ok(n.to_text().parse::<u64>().unwrap_or(u64::MAX))
        }
        _ => Err(invalid(format!("'{key}' must be a non-negative integer"))),
    }
}

fn num(v: &Document, key: &str) -> Result<JsonNumber> {
    match v {
        Document::Number(n) => Ok(n.clone()),
        _ => Err(invalid(format!("'{key}' must be a number"))),
    }
}

impl Compiler<'_> {
    fn regex(&mut self, pattern: &str) -> Result<Arc<EcmaRegex>> {
        if let Some(r) = self.regexes.get(pattern) {
            return Ok(r.clone());
        }
        let r = Arc::new(
            EcmaRegex::new(pattern)
                .map_err(|e| invalid(format!("pattern '{pattern}': {}", e.message)))?,
        );
        self.regexes.insert(pattern.to_string(), r.clone());
        Ok(r)
    }

    fn node(&mut self, doc: usize, path: Vec<Seg>) -> Result<NodeId> {
        if let Some(&id) = self.memo.get(&(doc, path.clone())) {
            return Ok(id);
        }
        let ix = self.ix;
        let value =
            walk(&ix.docs[doc], &path).ok_or_else(|| invalid("a reference points at nothing"))?;
        let resource = ix.resource_of(doc, &path);
        let id = self.nodes.len();
        self.nodes.push(Node {
            always: None,
            kws: Vec::new(),
            resource,
        });
        self.memo.insert((doc, path.clone()), id);
        match value {
            Document::Bool(b) => {
                self.nodes[id].always = Some(*b);
                return Ok(id);
            }
            Document::Object(_) => {}
            _ => {
                return Err(invalid(format!(
                    "the schema at '{}' is not an object or a boolean",
                    pointer_text(&path)
                )));
            }
        }
        let vocab = ix.vocabularies(&ix.meta_of(resource))?;
        let child = |c: &mut Compiler, key: &str| -> Result<NodeId> {
            let mut p = path.clone();
            p.push(Seg::Key(key.to_string()));
            c.node(doc, p)
        };
        let list = |c: &mut Compiler, key: &str, v: &Document| -> Result<Vec<NodeId>> {
            let Document::Array(items) = v else {
                return Err(invalid(format!("'{key}' must be an array of schemas")));
            };
            (0..items.len())
                .map(|i| {
                    let mut p = path.clone();
                    p.push(Seg::Key(key.to_string()));
                    p.push(Seg::Index(i));
                    c.node(doc, p)
                })
                .collect()
        };
        let map = |c: &mut Compiler, key: &str, v: &Document| -> Result<Vec<(String, NodeId)>> {
            let Document::Object(entries) = v else {
                return Err(invalid(format!("'{key}' must be an object of schemas")));
            };
            entries
                .iter()
                .map(|(name, _)| {
                    let mut p = path.clone();
                    p.push(Seg::Key(key.to_string()));
                    p.push(Seg::Key(name.clone()));
                    Ok((name.clone(), c.node(doc, p)?))
                })
                .collect()
        };
        let mut kws: Vec<(u8, &'static str, Kw)> = Vec::new();
        let get = |k: &str| member(value, k);
        if vocab & CORE != 0 {
            if let Some(v) = get("$ref") {
                let Document::String(r) = v else {
                    return Err(invalid("'$ref' must be a string"));
                };
                let (d, p) = ix.resolve(resource, r)?;
                kws.push((0, "$ref", Kw::Ref(self.node(d, p)?)));
            }
            if let Some(v) = get("$dynamicRef") {
                let Document::String(r) = v else {
                    return Err(invalid("'$dynamicRef' must be a string"));
                };
                let (d, p) = ix.resolve(resource, r)?;
                let target = self.node(d, p)?;
                // Dynamic only when the fragment is a plain name that the static target's resource declares with
                // $dynamicAnchor (Core, section 8.2.3.2).
                let fragment = UriRef::parse(r).fragment.unwrap_or_default();
                let target_res = self.nodes[target].resource;
                let anchor = (!fragment.is_empty()
                    && !fragment.starts_with('/')
                    && ix.resources[target_res].dynamic.contains(&fragment))
                .then_some(fragment);
                if let Some(name) = &anchor
                    && self.wanted.insert(name.clone())
                {
                    self.compile_dynamic(name)?;
                }
                kws.push((0, "$dynamicRef", Kw::DynamicRef { target, anchor }));
            }
        }
        if vocab & APPLICATOR != 0 {
            if let Some(v) = get("allOf") {
                kws.push((1, "allOf", Kw::AllOf(list(self, "allOf", v)?)));
            }
            if let Some(v) = get("anyOf") {
                kws.push((1, "anyOf", Kw::AnyOf(list(self, "anyOf", v)?)));
            }
            if let Some(v) = get("oneOf") {
                kws.push((1, "oneOf", Kw::OneOf(list(self, "oneOf", v)?)));
            }
            if get("not").is_some() {
                kws.push((1, "not", Kw::Not(child(self, "not")?)));
            }
            if get("if").is_some() {
                let cond = child(self, "if")?;
                let then = get("then").map(|_| child(self, "then")).transpose()?;
                let otherwise = get("else").map(|_| child(self, "else")).transpose()?;
                kws.push((
                    1,
                    "if",
                    Kw::If {
                        cond,
                        then,
                        otherwise,
                    },
                ));
            }
            if let Some(v) = get("dependentSchemas") {
                kws.push((
                    1,
                    "dependentSchemas",
                    Kw::DependentSchemas(map(self, "dependentSchemas", v)?),
                ));
            }
            let mut prefix = 0;
            if let Some(v) = get("prefixItems") {
                let items = list(self, "prefixItems", v)?;
                prefix = items.len();
                kws.push((2, "prefixItems", Kw::PrefixItems(items)));
            }
            if get("items").is_some() {
                let node = child(self, "items")?;
                kws.push((3, "items", Kw::Items { node, prefix }));
            }
            if get("contains").is_some() {
                let node = child(self, "contains")?;
                let (min, max) = if vocab & VALIDATION != 0 {
                    (
                        get("minContains")
                            .map(|v| non_negative(v, "minContains"))
                            .transpose()?
                            .unwrap_or(1),
                        get("maxContains")
                            .map(|v| non_negative(v, "maxContains"))
                            .transpose()?,
                    )
                } else {
                    (1, None)
                };
                kws.push((2, "contains", Kw::Contains { node, min, max }));
            }
            if let Some(v) = get("properties") {
                kws.push((2, "properties", Kw::Properties(map(self, "properties", v)?)));
            }
            if let Some(v) = get("patternProperties") {
                let entries = map(self, "patternProperties", v)?;
                let mut compiled = Vec::new();
                for (pattern, node) in entries {
                    compiled.push((self.regex(&pattern)?, node));
                }
                kws.push((2, "patternProperties", Kw::PatternProperties(compiled)));
            }
            if get("additionalProperties").is_some() {
                kws.push((
                    3,
                    "additionalProperties",
                    Kw::AdditionalProperties(child(self, "additionalProperties")?),
                ));
            }
            if get("propertyNames").is_some() {
                kws.push((
                    1,
                    "propertyNames",
                    Kw::PropertyNames(child(self, "propertyNames")?),
                ));
            }
        }
        if vocab & VALIDATION != 0 {
            self.validation(&get, &mut kws)?;
        }
        if vocab & UNEVALUATED != 0 {
            if get("unevaluatedItems").is_some() {
                kws.push((
                    9,
                    "unevaluatedItems",
                    Kw::UnevaluatedItems(child(self, "unevaluatedItems")?),
                ));
            }
            if get("unevaluatedProperties").is_some() {
                kws.push((
                    9,
                    "unevaluatedProperties",
                    Kw::UnevaluatedProperties(child(self, "unevaluatedProperties")?),
                ));
            }
        }
        kws.sort_by_key(|k| k.0);
        self.nodes[id].kws = kws.into_iter().map(|(_, n, k)| (n, k)).collect();
        Ok(id)
    }

    fn validation<'v>(
        &mut self,
        get: &dyn Fn(&str) -> Option<&'v Document>,
        kws: &mut Vec<(u8, &'static str, Kw)>,
    ) -> Result<()> {
        if let Some(v) = get("type") {
            let bits = match v {
                Document::String(s) => {
                    type_bit(s).ok_or_else(|| invalid(format!("unknown type '{s}'")))?
                }
                Document::Array(a) => {
                    let mut bits = 0;
                    for t in a {
                        let Document::String(s) = t else {
                            return Err(invalid("'type' must name types"));
                        };
                        bits |=
                            type_bit(s).ok_or_else(|| invalid(format!("unknown type '{s}'")))?;
                    }
                    bits
                }
                _ => return Err(invalid("'type' must be a string or an array")),
            };
            kws.push((1, "type", Kw::Type(bits)));
        }
        if let Some(v) = get("const") {
            kws.push((1, "const", Kw::Const(v.clone())));
        }
        if let Some(v) = get("enum") {
            let Document::Array(a) = v else {
                return Err(invalid("'enum' must be an array"));
            };
            kws.push((1, "enum", Kw::Enum(a.clone())));
        }
        if let Some(v) = get("multipleOf") {
            let n = num(v, "multipleOf")?;
            if number::cmp(&n, &JsonNumber::Zero).is_le() {
                return Err(invalid("'multipleOf' must be greater than 0"));
            }
            kws.push((1, "multipleOf", Kw::MultipleOf(n)));
        }
        for (key, make) in [
            ("maximum", Kw::Maximum as fn(JsonNumber) -> Kw),
            ("exclusiveMaximum", Kw::ExclusiveMaximum),
            ("minimum", Kw::Minimum),
            ("exclusiveMinimum", Kw::ExclusiveMinimum),
        ] {
            if let Some(v) = get(key) {
                kws.push((1, key, make(num(v, key)?)));
            }
        }
        for (key, make) in [
            ("maxLength", Kw::MaxLength as fn(u64) -> Kw),
            ("minLength", Kw::MinLength),
            ("maxItems", Kw::MaxItems),
            ("minItems", Kw::MinItems),
            ("maxProperties", Kw::MaxProperties),
            ("minProperties", Kw::MinProperties),
        ] {
            if let Some(v) = get(key) {
                kws.push((1, key, make(non_negative(v, key)?)));
            }
        }
        if let Some(v) = get("pattern") {
            let Document::String(p) = v else {
                return Err(invalid("'pattern' must be a string"));
            };
            kws.push((1, "pattern", Kw::Pattern(self.regex(p)?)));
        }
        if let Some(Document::Bool(true)) = get("uniqueItems") {
            kws.push((1, "uniqueItems", Kw::UniqueItems));
        }
        let strings = |v: &Document, key: &str| -> Result<Vec<String>> {
            let Document::Array(a) = v else {
                return Err(invalid(format!("'{key}' must be an array of strings")));
            };
            a.iter()
                .map(|s| match s {
                    Document::String(s) => Ok(s.clone()),
                    _ => Err(invalid(format!("'{key}' must be an array of strings"))),
                })
                .collect()
        };
        if let Some(v) = get("required") {
            kws.push((1, "required", Kw::Required(strings(v, "required")?)));
        }
        if let Some(v) = get("dependentRequired") {
            let Document::Object(m) = v else {
                return Err(invalid("'dependentRequired' must be an object"));
            };
            let deps = m
                .iter()
                .map(|(k, list)| Ok((k.clone(), strings(list, "dependentRequired")?)))
                .collect::<Result<_>>()?;
            kws.push((1, "dependentRequired", Kw::DependentRequired(deps)));
        }
        Ok(())
    }

    /// Compiles every `$dynamicAnchor` named `name`, in every resource, so a `$dynamicRef` can jump to it.
    fn compile_dynamic(&mut self, name: &str) -> Result<()> {
        let ix = self.ix;
        for (r, res) in ix.resources.iter().enumerate() {
            if res.dynamic.contains(name) {
                let path = res.anchors[name].clone();
                let id = self.node(res.doc, path)?;
                self.dynamic.insert((r, name.to_string()), id);
            }
        }
        Ok(())
    }
}

/// What a successful evaluation annotates, for `unevaluatedProperties` and `unevaluatedItems` (Core, sections
/// 11.2 and 11.3).
#[derive(Default)]
struct Ann {
    props: BTreeSet<String>,
    items_all: bool,
    items_prefix: usize,
    items: BTreeSet<usize>,
}

impl Ann {
    fn merge(&mut self, o: Ann) {
        self.props.extend(o.props);
        self.items_all |= o.items_all;
        self.items_prefix = self.items_prefix.max(o.items_prefix);
        self.items.extend(o.items);
    }

    fn item_evaluated(&self, i: usize) -> bool {
        self.items_all || i < self.items_prefix || self.items.contains(&i)
    }
}

type Outcome = std::result::Result<Ann, Box<Failure>>;

/// How deep evaluation may nest through references and applicators.
const MAX_EVAL_DEPTH: usize = 512;

struct Eval<'s> {
    s: &'s Schema,
    kpath: Vec<String>,
    ipath: Vec<Seg>,
    /// The dynamic scope: the resources entered, outermost first.
    scope: Vec<usize>,
    /// The (schema, value) pairs being evaluated, to detect a loop that makes no progress.
    active: Vec<(NodeId, *const Document)>,
}

impl<'s> Eval<'s> {
    fn fail(&self, message: String) -> Outcome {
        let mut kl = String::new();
        for k in &self.kpath {
            kl.push('/');
            kl.push_str(&k.replace('~', "~0").replace('/', "~1"));
        }
        Err(Box::new(Failure {
            keyword_location: kl,
            instance_location: pointer_text(&self.ipath),
            message,
        }))
    }

    fn under<T>(&mut self, k: &[&str], f: impl FnOnce(&mut Self) -> T) -> T {
        let n = self.kpath.len();
        self.kpath.extend(k.iter().map(|s| s.to_string()));
        let r = f(self);
        self.kpath.truncate(n);
        r
    }

    fn at<T>(&mut self, seg: Seg, f: impl FnOnce(&mut Self) -> T) -> T {
        self.ipath.push(seg);
        let r = f(self);
        self.ipath.pop();
        r
    }

    fn node(&mut self, id: NodeId, v: &Document) -> Result<Outcome> {
        let node = &self.s.nodes[id];
        if let Some(b) = node.always {
            return Ok(if b {
                Ok(Ann::default())
            } else {
                self.fail("the schema is false".to_string())
            });
        }
        let key = (id, v as *const Document);
        if self.active.contains(&key) {
            return Err(invalid(
                "evaluation loops: a schema reaches itself on the same value",
            ));
        }
        if self.active.len() >= MAX_EVAL_DEPTH {
            return Err(invalid(format!(
                "evaluation nests deeper than {MAX_EVAL_DEPTH} schemas"
            )));
        }
        self.active.push(key);
        let pushed = self.scope.last() != Some(&node.resource);
        if pushed {
            self.scope.push(node.resource);
        }
        let r = self.keywords(id, v);
        if pushed {
            self.scope.pop();
        }
        self.active.pop();
        r
    }

    fn keywords(&mut self, id: NodeId, v: &Document) -> Result<Outcome> {
        let s = self.s;
        let mut ann = Ann::default();
        let mut local_props: BTreeSet<String> = BTreeSet::new();
        for (name, kw) in &s.nodes[id].kws {
            let r = self.under(&[name], |e| e.keyword(kw, v, &ann, &mut local_props))?;
            match r {
                Ok(a) => ann.merge(a),
                Err(f) => return Ok(Err(f)),
            }
        }
        Ok(Ok(ann))
    }

    fn all_pass(&mut self, nodes: &[NodeId], v: &Document) -> Result<Vec<Option<Ann>>> {
        let mut out = Vec::new();
        for (i, &n) in nodes.iter().enumerate() {
            let r = self.under(&[&i.to_string()], |e| e.node(n, v))?;
            out.push(r.ok());
        }
        Ok(out)
    }

    fn keyword(
        &mut self,
        kw: &Kw,
        v: &Document,
        so_far: &Ann,
        local: &mut BTreeSet<String>,
    ) -> Result<Outcome> {
        let ok = || Ok(Ok(Ann::default()));
        match kw {
            Kw::Ref(n) => self.node(*n, v),
            Kw::DynamicRef { target, anchor } => {
                let mut to = *target;
                if let Some(name) = anchor {
                    for &r in &self.scope {
                        if self.s.dynamic_names[r].contains(name)
                            && let Some(&n) = self.s.dynamic.get(&(r, name.clone()))
                        {
                            to = n;
                            break;
                        }
                    }
                }
                self.node(to, v)
            }
            Kw::Type(bits) => {
                let t = match v {
                    Document::Null => T_NULL,
                    Document::Bool(_) => T_BOOLEAN,
                    Document::Number(n) if number::is_integer(n) => T_INTEGER | T_NUMBER,
                    Document::Number(_) => T_NUMBER,
                    Document::String(_) => T_STRING,
                    Document::Array(_) => T_ARRAY,
                    Document::Object(_) => T_OBJECT,
                };
                if t & bits != 0 {
                    ok()
                } else {
                    Ok(self.fail(format!(
                        "the value is of type {}, not an allowed type",
                        type_name(v)
                    )))
                }
            }
            Kw::Const(c) => Ok(if c == v {
                Ok(Ann::default())
            } else {
                self.fail("the value is not the const value".into())
            }),
            Kw::Enum(list) => Ok(if list.contains(v) {
                Ok(Ann::default())
            } else {
                self.fail("the value is not one of the enum values".into())
            }),
            Kw::MultipleOf(m)
            | Kw::Maximum(m)
            | Kw::ExclusiveMaximum(m)
            | Kw::Minimum(m)
            | Kw::ExclusiveMinimum(m) => {
                let Document::Number(n) = v else { return ok() };
                let o = number::cmp(n, m);
                let (pass, what) = match kw {
                    Kw::MultipleOf(_) => (number::is_multiple(n, m), "is not a multiple of"),
                    Kw::Maximum(_) => (o.is_le(), "is greater than the maximum"),
                    Kw::ExclusiveMaximum(_) => {
                        (o.is_lt(), "is not less than the exclusive maximum")
                    }
                    Kw::Minimum(_) => (o.is_ge(), "is less than the minimum"),
                    _ => (o.is_gt(), "is not greater than the exclusive minimum"),
                };
                Ok(if pass {
                    Ok(Ann::default())
                } else {
                    self.fail(format!("{} {what} {}", n.to_text(), m.to_text()))
                })
            }
            Kw::MaxLength(k) | Kw::MinLength(k) => {
                let Document::String(s) = v else { return ok() };
                let len = s.chars().count() as u64;
                let (pass, what) = if matches!(kw, Kw::MaxLength(_)) {
                    (len <= *k, "longer")
                } else {
                    (len >= *k, "shorter")
                };
                Ok(if pass {
                    Ok(Ann::default())
                } else {
                    self.fail(format!("the string has {len} characters, {what} than {k}"))
                })
            }
            Kw::Pattern(re) => {
                let Document::String(s) = v else { return ok() };
                Ok(if re.is_match(s)? {
                    Ok(Ann::default())
                } else {
                    self.fail(format!(
                        "the string doesn't match the pattern '{}'",
                        re.source()
                    ))
                })
            }
            Kw::MaxItems(k) | Kw::MinItems(k) => {
                let Document::Array(a) = v else { return ok() };
                let n = a.len() as u64;
                let (pass, what) = if matches!(kw, Kw::MaxItems(_)) {
                    (n <= *k, "more")
                } else {
                    (n >= *k, "fewer")
                };
                Ok(if pass {
                    Ok(Ann::default())
                } else {
                    self.fail(format!("the array has {n} items, {what} than {k}"))
                })
            }
            Kw::UniqueItems => {
                let Document::Array(a) = v else { return ok() };
                for i in 0..a.len() {
                    for j in i + 1..a.len() {
                        if a[i] == a[j] {
                            return Ok(self.fail(format!("items {i} and {j} are equal")));
                        }
                    }
                }
                ok()
            }
            Kw::MaxProperties(k) | Kw::MinProperties(k) => {
                let Document::Object(m) = v else { return ok() };
                let n = m.len() as u64;
                let (pass, what) = if matches!(kw, Kw::MaxProperties(_)) {
                    (n <= *k, "more")
                } else {
                    (n >= *k, "fewer")
                };
                Ok(if pass {
                    Ok(Ann::default())
                } else {
                    self.fail(format!("the object has {n} properties, {what} than {k}"))
                })
            }
            Kw::Required(names) => {
                let Document::Object(_) = v else { return ok() };
                match names.iter().find(|n| member(v, n).is_none()) {
                    Some(n) => Ok(self.fail(format!("the required property '{n}' is missing"))),
                    None => ok(),
                }
            }
            Kw::DependentRequired(deps) => {
                let Document::Object(_) = v else { return ok() };
                for (k, names) in deps {
                    if member(v, k).is_some()
                        && let Some(n) = names.iter().find(|n| member(v, n).is_none())
                    {
                        return Ok(self.under(&[k], |e| {
                            e.fail(format!("'{k}' is present, so '{n}' is required"))
                        }));
                    }
                }
                ok()
            }
            Kw::AllOf(nodes) => {
                let mut ann = Ann::default();
                for (i, &n) in nodes.iter().enumerate() {
                    match self.under(&[&i.to_string()], |e| e.node(n, v))? {
                        Ok(a) => ann.merge(a),
                        Err(f) => return Ok(Err(f)),
                    }
                }
                Ok(Ok(ann))
            }
            Kw::AnyOf(nodes) => {
                let results = self.all_pass(nodes, v)?;
                let mut ann = Ann::default();
                let mut any = false;
                for a in results.into_iter().flatten() {
                    any = true;
                    ann.merge(a);
                }
                Ok(if any {
                    Ok(ann)
                } else {
                    self.fail("the value matches none of the anyOf subschemas".into())
                })
            }
            Kw::OneOf(nodes) => {
                let results = self.all_pass(nodes, v)?;
                let passing: Vec<usize> = results
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.is_some())
                    .map(|(i, _)| i)
                    .collect();
                match passing.len() {
                    1 => Ok(Ok(results.into_iter().flatten().next().unwrap_or_default())),
                    0 => Ok(self.fail("the value matches none of the oneOf subschemas".into())),
                    _ => Ok(self.fail(format!(
                        "the value matches more than one oneOf subschema ({} and {})",
                        passing[0], passing[1]
                    ))),
                }
            }
            Kw::Not(n) => {
                let r = self.node(*n, v)?;
                Ok(if r.is_ok() {
                    self.fail("the value matches the not subschema".into())
                } else {
                    Ok(Ann::default())
                })
            }
            Kw::If {
                cond,
                then,
                otherwise,
            } => {
                let c = self.node(*cond, v)?;
                let mut ann = Ann::default();
                let branch = match c {
                    Ok(a) => {
                        ann.merge(a);
                        then.map(|t| ("then", t))
                    }
                    Err(_) => otherwise.map(|t| ("else", t)),
                };
                if let Some((name, n)) = branch {
                    // The branch's location is a sibling of "if".
                    let saved = self.kpath.pop();
                    let r = self.under(&[name], |e| e.node(n, v));
                    if let Some(s) = saved {
                        self.kpath.push(s);
                    }
                    match r? {
                        Ok(a) => ann.merge(a),
                        Err(f) => return Ok(Err(f)),
                    }
                }
                Ok(Ok(ann))
            }
            Kw::DependentSchemas(deps) => {
                let mut ann = Ann::default();
                for (k, n) in deps {
                    if member(v, k).is_some() {
                        match self.under(&[k], |e| e.node(*n, v))? {
                            Ok(a) => ann.merge(a),
                            Err(f) => return Ok(Err(f)),
                        }
                    }
                }
                Ok(Ok(ann))
            }
            Kw::PrefixItems(nodes) => {
                let Document::Array(a) = v else { return ok() };
                for (i, (&n, item)) in nodes.iter().zip(a).enumerate() {
                    if let Err(f) = self.under(&[&i.to_string()], |e| {
                        e.at(Seg::Index(i), |e| e.node(n, item))
                    })? {
                        return Ok(Err(f));
                    }
                }
                Ok(Ok(Ann {
                    items_prefix: nodes.len().min(a.len()),
                    items_all: nodes.len() >= a.len(),
                    ..Ann::default()
                }))
            }
            Kw::Items { node, prefix } => {
                let Document::Array(a) = v else { return ok() };
                for (i, item) in a.iter().enumerate().skip(*prefix) {
                    if let Err(f) = self.at(Seg::Index(i), |e| e.node(*node, item))? {
                        return Ok(Err(f));
                    }
                }
                Ok(Ok(Ann {
                    items_all: true,
                    ..Ann::default()
                }))
            }
            Kw::Contains { node, min, max } => {
                let Document::Array(a) = v else { return ok() };
                let mut matched = BTreeSet::new();
                for (i, item) in a.iter().enumerate() {
                    if self.at(Seg::Index(i), |e| e.node(*node, item))?.is_ok() {
                        matched.insert(i);
                    }
                }
                let n = matched.len() as u64;
                if n < *min {
                    return Ok(self.fail(format!("{n} items match contains, fewer than {min}")));
                }
                if let Some(m) = max
                    && n > *m
                {
                    return Ok(self.fail(format!("{n} items match contains, more than {m}")));
                }
                Ok(Ok(Ann {
                    items: matched,
                    ..Ann::default()
                }))
            }
            Kw::Properties(props) => {
                let Document::Object(_) = v else { return ok() };
                let mut ann = Ann::default();
                for (k, n) in props {
                    if let Some(child) = member(v, k) {
                        if let Err(f) =
                            self.under(&[k], |e| e.at(Seg::Key(k.clone()), |e| e.node(*n, child)))?
                        {
                            return Ok(Err(f));
                        }
                        ann.props.insert(k.clone());
                        local.insert(k.clone());
                    }
                }
                Ok(Ok(ann))
            }
            Kw::PatternProperties(pats) => {
                let Document::Object(m) = v else { return ok() };
                let mut ann = Ann::default();
                for (re, n) in pats {
                    for (k, child) in m {
                        if re.is_match(k)? {
                            if let Err(f) = self.under(&[re.source()], |e| {
                                e.at(Seg::Key(k.clone()), |e| e.node(*n, child))
                            })? {
                                return Ok(Err(f));
                            }
                            ann.props.insert(k.clone());
                            local.insert(k.clone());
                        }
                    }
                }
                Ok(Ok(ann))
            }
            Kw::AdditionalProperties(n) => {
                let Document::Object(m) = v else { return ok() };
                let mut ann = Ann::default();
                for (k, child) in m {
                    if !local.contains(k) {
                        if let Err(f) = self.at(Seg::Key(k.clone()), |e| e.node(*n, child))? {
                            return Ok(Err(f));
                        }
                        ann.props.insert(k.clone());
                    }
                }
                Ok(Ok(ann))
            }
            Kw::PropertyNames(n) => {
                let Document::Object(m) = v else { return ok() };
                for (k, _) in m {
                    let name = Document::String(k.clone());
                    // The name is evaluated, not a value in the document, so it has no address to compare.
                    if let Err(f) = self.at(Seg::Key(k.clone()), |e| e.node(*n, &name))? {
                        return Ok(Err(f));
                    }
                }
                ok()
            }
            Kw::UnevaluatedItems(n) => {
                let Document::Array(a) = v else { return ok() };
                for (i, item) in a.iter().enumerate() {
                    if !so_far.item_evaluated(i)
                        && let Err(f) = self.at(Seg::Index(i), |e| e.node(*n, item))?
                    {
                        return Ok(Err(f));
                    }
                }
                Ok(Ok(Ann {
                    items_all: true,
                    ..Ann::default()
                }))
            }
            Kw::UnevaluatedProperties(n) => {
                let Document::Object(m) = v else { return ok() };
                let mut ann = Ann::default();
                for (k, child) in m {
                    if !so_far.props.contains(k)
                        && let Err(f) = self.at(Seg::Key(k.clone()), |e| e.node(*n, child))?
                    {
                        return Ok(Err(f));
                    }
                    ann.props.insert(k.clone());
                }
                Ok(Ok(ann))
            }
        }
    }
}

impl Schema {
    /// Compiles `schema` with references resolved through `registry`, and checks it against its meta-schema.
    pub fn compile(schema: &Document, registry: &Registry) -> Result<Schema> {
        let (ix, root_res) = Index::build(registry, schema)?;
        let mut c = Compiler {
            ix: &ix,
            nodes: Vec::new(),
            memo: HashMap::new(),
            regexes: HashMap::new(),
            dynamic: HashMap::new(),
            wanted: BTreeSet::new(),
        };
        let root_doc = ix.resources[root_res].doc;
        let root = c.node(root_doc, Vec::new())?;
        // The meta-schema check, in the same compiled set so it shares the meta-schemas' nodes.
        let meta_uri = ix.meta_of(root_res);
        let (md, mp) = ix.resolve(root_res, &meta_uri)?;
        let meta = c.node(md, mp)?;
        let dynamic_names = ix.resources.iter().map(|r| r.dynamic.clone()).collect();
        let s = Schema {
            nodes: c.nodes,
            root,
            dynamic: c.dynamic,
            dynamic_names,
        };
        if let Some(f) = s.validate_at(meta, schema)? {
            return Err(invalid(format!(
                "the schema doesn't match its meta-schema '{meta_uri}': {f}"
            )));
        }
        Ok(s)
    }

    fn validate_at(&self, root: NodeId, doc: &Document) -> Result<Option<Failure>> {
        let mut e = Eval {
            s: self,
            kpath: Vec::new(),
            ipath: Vec::new(),
            scope: Vec::new(),
            active: Vec::new(),
        };
        Ok(e.node(root, doc)?.err().map(|f| *f))
    }

    /// Validates `doc`: `None` if it is valid, else its first failure. An error is an engine error, such as a
    /// pattern using up its step budget (`CQ-RUN-0021`).
    pub fn validate(&self, doc: &Document) -> Result<Option<Failure>> {
        self.validate_at(self.root, doc)
    }

    /// Validates `doc`, turning a failure into `CQ-DML-0009` (decision 223).
    pub fn check(&self, doc: &Document) -> Result<()> {
        match self.validate(doc)? {
            None => Ok(()),
            Some(f) => Err(ExecError::json_schema_violation(format!(
                "the document doesn't match its JSON Schema: {f}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema(text: &str) -> Schema {
        Schema::compile(&Document::parse(text).unwrap(), &Registry::new()).unwrap()
    }

    #[test]
    fn first_failure_has_both_locations() {
        let s = schema(
            r##"{"properties":{"a":{"$ref":"#/$defs/n"}},"$defs":{"n":{"type":"integer","minimum":3}}}"##,
        );
        assert_eq!(
            s.validate(&Document::parse(r#"{"a":4}"#).unwrap()).unwrap(),
            None
        );
        let f = s
            .validate(&Document::parse(r#"{"a":2}"#).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(f.keyword_location, "/properties/a/$ref/minimum");
        assert_eq!(f.instance_location, "/a");
        let e = s
            .check(&Document::parse(r#"{"a":"x"}"#).unwrap())
            .unwrap_err();
        assert_eq!((e.code, e.sqlstate), ("CQ-DML-0009", "23514"));
    }

    #[test]
    fn invalid_schemas_are_refused() {
        for text in [
            r#"{"type":"integr"}"#,
            r#"{"minLength":-1}"#,
            r##"{"$ref":"#/nope"}"##,
            r#"{"pattern":"("}"#,
        ] {
            let e = Schema::compile(&Document::parse(text).unwrap(), &Registry::new()).unwrap_err();
            assert_eq!(
                (e.code, e.sqlstate),
                ("CQ-DDL-0006", "42P17"),
                "{text}: {e}"
            );
        }
    }
}
