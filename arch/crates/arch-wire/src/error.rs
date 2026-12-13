//! Reader and writer errors: the stable codes of wiki ARCH-RPC-Format, "Reader errors".

use std::fmt;

/// A stable refusal code. The golden `bad-<name>.error` files hold [`Code::as_str`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Code {
    // cxw
    Truncated,
    BadVarint,
    BadWireType,
    BadTag,
    WrongWireType,
    MissingField,
    RepeatedField,
    OutOfRange,
    UnknownEnum,
    BadUtf8,
    BadUuid,
    BadDecimal,
    RepeatedKey,
    BadReply,
    TooDeep,
    TooManyItems,
    // The JSON debug mode's own codes (it also uses MissingField, OutOfRange, UnknownEnum, TooDeep and TooManyItems).
    BadJson,
    UnknownMember,
    WrongType,
    BadFormat,
}

impl Code {
    /// Every code, cxw's first.
    pub const ALL: [Code; 20] = [
        Code::Truncated,
        Code::BadVarint,
        Code::BadWireType,
        Code::BadTag,
        Code::WrongWireType,
        Code::MissingField,
        Code::RepeatedField,
        Code::OutOfRange,
        Code::UnknownEnum,
        Code::BadUtf8,
        Code::BadUuid,
        Code::BadDecimal,
        Code::RepeatedKey,
        Code::BadReply,
        Code::TooDeep,
        Code::TooManyItems,
        Code::BadJson,
        Code::UnknownMember,
        Code::WrongType,
        Code::BadFormat,
    ];

    /// The code's text, as the wiki and the golden files write it.
    pub fn as_str(self) -> &'static str {
        match self {
            Code::Truncated => "truncated",
            Code::BadVarint => "bad-varint",
            Code::BadWireType => "bad-wire-type",
            Code::BadTag => "bad-tag",
            Code::WrongWireType => "wrong-wire-type",
            Code::MissingField => "missing-field",
            Code::RepeatedField => "repeated-field",
            Code::OutOfRange => "out-of-range",
            Code::UnknownEnum => "unknown-enum",
            Code::BadUtf8 => "bad-utf8",
            Code::BadUuid => "bad-uuid",
            Code::BadDecimal => "bad-decimal",
            Code::RepeatedKey => "repeated-key",
            Code::BadReply => "bad-reply",
            Code::TooDeep => "too-deep",
            Code::TooManyItems => "too-many-items",
            Code::BadJson => "bad-json",
            Code::UnknownMember => "unknown-member",
            Code::WrongType => "wrong-type",
            Code::BadFormat => "bad-format",
        }
    }

    /// The code whose text is `s`.
    pub fn parse(s: &str) -> Option<Code> {
        Code::ALL.into_iter().find(|c| c.as_str() == s)
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A refused value: its code and a description for people. Only the code is stable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: Code,
    pub detail: String,
}

impl Error {
    pub fn new(code: Code, detail: impl Into<String>) -> Error {
        Error {
            code,
            detail: detail.into(),
        }
    }

    /// The same error, with `context` (a field or member name) put in front of its detail.
    pub fn within(mut self, context: &str) -> Error {
        self.detail = format!("{context}: {}", self.detail);
        self
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.detail)
    }
}

impl std::error::Error for Error {}
