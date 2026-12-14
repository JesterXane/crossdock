//! The syntax tree of one `.cxi` file, with the position of everything an error can point at. After
//! [`crate::check`] has accepted a set of files, the accessors that read numbers and annotations cannot fail.

use crate::Pos;

/// A name and where it is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ident {
    pub text: String,
    pub pos: Pos,
}

/// A number as written. The checker reads it in its context (a field number, a version part, a precision).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumLit {
    pub text: String,
    pub pos: Pos,
}

impl NumLit {
    /// The value, if it has no leading zero and fits in a `u64`.
    pub fn value(&self) -> Option<u64> {
        if self.text.len() > 1 && self.text.starts_with('0') {
            return None;
        }
        self.text.parse().ok()
    }
}

/// An annotation argument's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnnoValue {
    Num(NumLit),
    /// The digits and the unit, as written: `60s` is `60` and `s`.
    Duration(NumLit, String),
    Str(String),
    Bool(bool),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnoArg {
    pub name: Ident,
    pub value: AnnoValue,
}

/// `@name(arg: value, ...)`. `pos` is the `@`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Annotation {
    pub name: Ident,
    pub args: Vec<AnnoArg>,
    pub pos: Pos,
}

/// One `.cxi` file: one package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub doc: Vec<String>,
    pub annotations: Vec<Annotation>,
    /// The `package` keyword.
    pub package_pos: Pos,
    pub name: Ident,
    /// Major, minor and patch.
    pub version: [NumLit; 3],
    pub uses: Vec<Use>,
    pub decls: Vec<Decl>,
    /// Package-level constants, in source order.
    pub consts: Vec<Const>,
}

impl File {
    /// The `@owner(team: "...")` team. Only for a checked file.
    pub fn owner(&self) -> &str {
        self.annotations
            .iter()
            .filter(|a| a.name.text == "owner")
            .flat_map(|a| &a.args)
            .find_map(|a| match &a.value {
                AnnoValue::Str(s) => Some(s.as_str()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// `major.minor.patch`. Only for a checked file.
    pub fn version_text(&self) -> String {
        let [a, b, c] = &self.version;
        format!("{}.{}.{}", a.text, b.text, c.text)
    }

    /// The lowest format that reads this file: 2 if a method streams, else 1. Generated headers name it, so a
    /// format-1 file's generated code is unchanged.
    pub fn format(&self) -> u32 {
        let any = |f: &dyn Fn(&Method) -> bool| {
            self.decls.iter().any(|d| match &d.kind {
                DeclKind::Service(s) => s.methods.iter().any(f),
                _ => false,
            })
        };
        if any(&|m| m.is_batch()) {
            3
        } else if any(&|m| m.result_stream || m.client_streams()) {
            2
        } else {
            1
        }
    }

    /// The declaration called `name` in this file.
    pub fn decl(&self, name: &str) -> Option<&Decl> {
        self.decls.iter().find(|d| d.name.text == name)
    }
}

/// `use package.{A, B};`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    pub package: Ident,
    pub names: Vec<Ident>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decl {
    pub doc: Vec<String>,
    pub annotations: Vec<Annotation>,
    pub name: Ident,
    pub kind: DeclKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclKind {
    Record(Record),
    Enum(Enum),
    Service(Service),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Type parameters, in order.
    pub params: Vec<Ident>,
    /// In source order; generators sort them by number.
    pub fields: Vec<Field>,
    pub reserved: Vec<NumLit>,
}

/// A record field or a method parameter: `n: name: type`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub doc: Vec<String>,
    pub number: NumLit,
    pub name: Ident,
    pub ty: Type,
    /// Format 2: a client-streaming parameter, `n: name: stream T`. Always false for a record field.
    pub stream: bool,
}

impl Field {
    /// The field number. Only for a checked file.
    pub fn number(&self) -> u32 {
        self.number
            .value()
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enum {
    pub values: Vec<EnumValue>,
    pub reserved: Vec<NumLit>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumValue {
    pub doc: Vec<String>,
    pub number: NumLit,
    pub name: Ident,
}

impl EnumValue {
    /// The value's number. Only for a checked file.
    pub fn number(&self) -> u32 {
        self.number
            .value()
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub methods: Vec<Method>,
    /// The service's constants, in source order.
    pub consts: Vec<Const>,
}

/// `const name: type = value;` (added to format 1 by ARCH 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Const {
    pub doc: Vec<String>,
    pub name: Ident,
    pub ty: Type,
    pub value: ConstValue,
    /// The value's first token.
    pub value_pos: Pos,
}

/// A constant's value as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConstValue {
    /// A number, negative if written with `-`.
    Int {
        negative: bool,
        digits: NumLit,
    },
    Str(String),
    Bool(bool),
}

impl ConstValue {
    /// The value in the canonical spelling: `-12`, `true`, or a quoted string.
    pub fn text(&self) -> String {
        match self {
            ConstValue::Int { negative, digits } => {
                format!("{}{}", if *negative { "-" } else { "" }, digits.text)
            }
            ConstValue::Str(s) => crate::canonical::quote(s),
            ConstValue::Bool(b) => b.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Method {
    pub doc: Vec<String>,
    pub annotations: Vec<Annotation>,
    pub name: Ident,
    pub params: Vec<Field>,
    pub result: Type,
    /// Format 2: a server-streaming result, `-> stream T`.
    pub result_stream: bool,
    /// The type after `!`.
    pub error: Option<Type>,
}

impl Method {
    /// Whether the method's single parameter is a stream (format 2, client streaming).
    pub fn client_streams(&self) -> bool {
        self.params.iter().any(|p| p.stream)
    }

    /// Whether the method has `@command`.
    pub fn is_command(&self) -> bool {
        self.annotations.iter().any(|a| a.name.text == "command")
    }

    /// Whether the method has `@batch` (format 3, ARCH 8): it takes many inputs in one call, so the chatty-interface
    /// checks exempt it.
    pub fn is_batch(&self) -> bool {
        self.annotations.iter().any(|a| a.name.text == "batch")
    }

    /// The `@cache(max_age: ...)` hint in seconds. Only for a checked file.
    pub fn cache_max_age_seconds(&self) -> Option<u32> {
        let a = self.annotations.iter().find(|a| a.name.text == "cache")?;
        match &a.args.first()?.value {
            AnnoValue::Duration(n, unit) => crate::check::duration_seconds(n, unit),
            _ => None,
        }
    }
}

/// A type as written, with `?` if it is optional. `pos` is its first token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Type {
    pub base: Base,
    pub optional: bool,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Base {
    Scalar(Scalar),
    /// `decimal(p, s)`.
    Decimal(NumLit, NumLit),
    List(Box<Type>),
    Map(Box<Type>, Box<Type>),
    /// A record, enum or type parameter, with its type arguments.
    Named(Ident, Vec<Type>),
}

/// The scalar types other than `decimal(p, s)`: wiki ARCH-Contract-IDL-Format, "Scalars".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scalar {
    Boolean,
    Int8,
    Int16,
    Int32,
    Int64,
    UInt8,
    UInt16,
    UInt32,
    UInt64,
    Float32,
    Float64,
    Text,
    Binary,
    Uuid,
    Date,
    Time,
    Instant,
    Duration,
}

impl Scalar {
    /// Every scalar and its IDL name.
    pub const ALL: [(Scalar, &'static str); 18] = [
        (Scalar::Boolean, "boolean"),
        (Scalar::Int8, "int8"),
        (Scalar::Int16, "int16"),
        (Scalar::Int32, "int32"),
        (Scalar::Int64, "int64"),
        (Scalar::UInt8, "uint8"),
        (Scalar::UInt16, "uint16"),
        (Scalar::UInt32, "uint32"),
        (Scalar::UInt64, "uint64"),
        (Scalar::Float32, "float32"),
        (Scalar::Float64, "float64"),
        (Scalar::Text, "text"),
        (Scalar::Binary, "binary"),
        (Scalar::Uuid, "uuid"),
        (Scalar::Date, "date"),
        (Scalar::Time, "time"),
        (Scalar::Instant, "instant"),
        (Scalar::Duration, "duration"),
    ];

    pub fn name(self) -> &'static str {
        Scalar::ALL
            .iter()
            .find(|(s, _)| *s == self)
            .map_or("", |(_, n)| n)
    }

    pub fn from_name(name: &str) -> Option<Scalar> {
        Scalar::ALL
            .iter()
            .find(|(_, n)| *n == name)
            .map(|(s, _)| *s)
    }

    /// Whether a map may use it as its key: boolean, an integer type, text, uuid or date.
    pub fn is_key(self) -> bool {
        !matches!(
            self,
            Scalar::Float32
                | Scalar::Float64
                | Scalar::Binary
                | Scalar::Time
                | Scalar::Instant
                | Scalar::Duration
        )
    }
}
