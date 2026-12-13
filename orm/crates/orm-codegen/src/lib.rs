//! ORM 5 (JAM-962): generates Rust from a schema file checked by ORM 4 (wiki ORM-Rust-Output).
//!
//! [`generate_source`] checks a schema file with `orm-query` and emits one Rust file: per table an entity with dirty
//! bits, its originals, a column enum, a borrowed view and a handle module; per view query a row type; and a
//! `queries` module with a typed function per declared query. Generated code depends only on `orm-runtime`
//! (decision 2). [`build`] is what a crate's `build.rs` calls (decision 3).
//!
//! ORM 6 (JAM-963) adds the C# emitter ([`csharp`], wiki ORM-CSharp-Output): [`generate_csharp_source`] and
//! [`generate_csharp_file`], which the command-line tool `orm-codegen-cli` runs for the MSBuild target. Its errors
//! print in MSBuild's canonical format ([`Refusal::msbuild`]).
//!
//! The checker needs CrossDB's parser, which needs a 4 MiB stack (wiki CrossDB-CrossQL-Reference, "Stack"); [`build`]
//! and [`generate_file`] run it on a thread with [`STACK`] bytes.

#![forbid(unsafe_code)]

pub mod csharp;
pub mod names;
pub mod rust;
pub mod types;

use std::fmt;
use std::path::Path;

use orm_schema::Pos;

/// The stack the checker runs on.
pub const STACK: usize = 4 << 20;

/// The error code of a name the generated Rust can't hold (decisions 19 and 21).
pub const RUST_NAME: &str = "rust-name";

/// The error code of a name the generated C# can't hold (JAM-963 decision 9; wiki ORM-CSharp-Output, "Naming").
pub const CSHARP_NAME: &str = "csharp-name";

/// A file the generator refuses after it checked: a name collision, or a name or type Rust can't hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub code: &'static str,
    pub pos: Pos,
    pub message: String,
}

impl Error {
    pub fn rust_name(pos: Pos, message: impl Into<String>) -> Error {
        Error {
            code: RUST_NAME,
            pos,
            message: message.into(),
        }
    }

    pub fn csharp_name(pos: Pos, message: impl Into<String>) -> Error {
        Error {
            code: CSHARP_NAME,
            pos,
            message: message.into(),
        }
    }

    /// `file:line:column: error[code]: message`, as the other ORM tools print.
    pub fn located(&self, file: &str) -> String {
        format!(
            "{file}:{}:{}: error[{}]: {}",
            self.pos.line, self.pos.column, self.code, self.message
        )
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "error[{}]: {}", self.code, self.message)
    }
}

/// Why a schema file produced no Rust.
#[derive(Debug)]
pub enum Refusal {
    /// ORM 2 to ORM 4 refused it.
    Check(orm_query::Refusal),
    /// The generator refused it.
    Generate(Error),
}

impl Refusal {
    pub fn located(&self, file: &str) -> String {
        match self {
            Refusal::Check(r) => r.located(file),
            Refusal::Generate(e) => e.located(file),
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Refusal::Check(r) => r.code(),
            Refusal::Generate(e) => e.code,
        }
    }

    /// The error in MSBuild's canonical diagnostic format (JAM-963 decision 8), so `dotnet build` and IDEs locate it:
    /// `file(line,column): error ORM-<code>: <message>`. A CrossQL code leads the message (`CQ-NAME-0002: …`); a rule
    /// 5 or 6 refusal ends with its rule.
    pub fn msbuild(&self, file: &str) -> String {
        let (code, pos, message) = match self {
            Refusal::Check(orm_query::Refusal::Compile(orm_compile::Refusal::Parse(e))) => {
                (e.code, e.pos, e.message.clone())
            }
            Refusal::Check(orm_query::Refusal::Compile(orm_compile::Refusal::Compile(e))) => {
                (e.code, e.pos, format!("{} (rule {})", e.message, e.rule))
            }
            Refusal::Check(orm_query::Refusal::Check(e)) => match &e.crossql {
                Some(c) => (e.code, e.pos, format!("{c}: {}", e.message)),
                None => (e.code, e.pos, e.message.clone()),
            },
            Refusal::Generate(e) => (e.code, e.pos, e.message.clone()),
        };
        format!(
            "{file}({},{}): error ORM-{code}: {message}",
            pos.line, pos.column
        )
    }
}

/// Checks a schema file and generates its Rust. Run it on a thread with [`STACK`] bytes of stack.
pub fn generate_source(src: &[u8]) -> Result<String, Refusal> {
    let checked = orm_query::check_source(src).map_err(Refusal::Check)?;
    rust::generate(&checked).map_err(Refusal::Generate)
}

/// [`generate_source`] on a file, on its own thread with [`STACK`] bytes of stack.
pub fn generate_file(path: &Path) -> Result<String, String> {
    let src = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let shown = path.display().to_string();
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || generate_source(&src).map_err(|r| r.located(&shown)))
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "the generator panicked".to_string())?
}

/// Checks a schema file and generates its C# in namespace `namespace` (wiki ORM-CSharp-Output). Run it on a thread
/// with [`STACK`] bytes of stack.
pub fn generate_csharp_source(src: &[u8], namespace: &str) -> Result<String, Refusal> {
    let checked = orm_query::check_source(src).map_err(Refusal::Check)?;
    csharp::generate(&checked, namespace).map_err(Refusal::Generate)
}

/// [`generate_csharp_source`] on the bytes of a file, on its own thread with [`STACK`] bytes of stack. The outer
/// error is a failure to run the thread.
pub fn generate_csharp_file(
    src: Vec<u8>,
    namespace: &str,
) -> Result<Result<String, Refusal>, String> {
    let namespace = namespace.to_string();
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || generate_csharp_source(&src, &namespace))
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "the generator panicked".to_string())
}

/// For a crate's `build.rs` (decision 3): generates the Rust for `schema` (relative to the crate's directory) into
/// `$OUT_DIR/<file stem>.rs`, and tells cargo to rerun only when the schema file changes. A refused file fails the
/// build with its located error.
///
/// ```ignore
/// fn main() {
///     orm_codegen::build("pim.cxs");
/// }
/// // in the crate: pub mod pim { include!(concat!(env!("OUT_DIR"), "/pim.rs")); }
/// ```
pub fn build(schema: &str) {
    println!("cargo:rerun-if-changed={schema}");
    let dir = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    let out = std::env::var("OUT_DIR").expect("cargo sets OUT_DIR");
    let path = Path::new(&dir).join(schema);
    match generate_file(&path) {
        Ok(code) => {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .expect("a schema file name");
            let target = Path::new(&out).join(format!("{stem}.rs"));
            std::fs::write(&target, code).unwrap_or_else(|e| panic!("{}: {e}", target.display()));
        }
        Err(e) => {
            eprintln!("{e}");
            panic!("orm-codegen refused {schema}: {e}");
        }
    }
}
