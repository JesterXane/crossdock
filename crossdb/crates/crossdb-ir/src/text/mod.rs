//! The test-only text format `crossdb-ir-text/2` (wiki CrossDB-IR-Text-Format, DB 37 decisions 3, 11 and 21; DB 41
//! decisions 50 to 54). The writer prints version 2; the reader reads versions 1 and 2.
//!
//! [`write`] prints an [`Ir`] in canonical form; [`read`] reads any well-formed file back into an arena,
//! re-deriving and checking every property line. For every canonical file, `write(read(file)) == file`.

mod cursor;
mod read;
mod write;

use crate::ir::Ir;
use std::fmt;

/// The first line of every file the writer prints.
pub const HEADER: &str = "crossdb-ir-text 2";

/// The first line of a version 1 file, which the reader still reads (wiki "Reading version 1").
pub const HEADER_V1: &str = "crossdb-ir-text 1";

/// How [`write`] prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteOptions {
    /// Print column names as `""` (`--no-names`), so aliases don't count when two IRs are compared.
    pub names: bool,
    /// Print each node's property line.
    pub props: bool,
}

impl Default for WriteOptions {
    fn default() -> WriteOptions {
        WriteOptions {
            names: true,
            props: true,
        }
    }
}

/// A read error, located by line and column (both from 1; columns count Unicode scalar values).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadError {
    pub line: usize,
    pub col: usize,
    pub message: String,
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.col, self.message)
    }
}

impl std::error::Error for ReadError {}

/// Prints expressions of one IR in the text format's expression syntax, except that a stored column is printed as
/// its base table and column (`stock.item_id`) and every other column as its canonical `#n`. DB 46's plan rows use
/// it for their `predicate` column (wiki CrossDB-Plan-Format, "Predicates"). The IR must have its return set.
pub struct NamedExprWriter<'a> {
    ir: &'a Ir,
    num: write::Numbering,
}

impl<'a> NamedExprWriter<'a> {
    pub fn new(ir: &'a Ir) -> NamedExprWriter<'a> {
        let (num, _) = write::Numbering::canonical(ir);
        NamedExprWriter { ir, num }
    }

    /// One expression.
    pub fn expr(&self, e: crate::id::ExprId) -> String {
        write::Printer {
            ir: self.ir,
            num: &self.num,
            names: true,
            base_names: true,
        }
        .expr(e)
    }
}

/// Prints the IR in canonical form. The IR must have its return set.
pub fn write(ir: &Ir, opts: WriteOptions) -> String {
    write::write(ir, opts)
}

/// Reads a file into an arena.
pub fn read(text: &str) -> Result<Ir, ReadError> {
    read::read(text)
}

/// Reads a file and checks that it is in canonical form (golden files always are).
pub fn read_canonical(text: &str) -> Result<Ir, ReadError> {
    let ir = read::read(text)?;
    let again = write::write(&ir, WriteOptions::default());
    if again != text {
        let (line, a, b) = first_difference(text, &again);
        return Err(ReadError {
            line,
            col: 1,
            message: format!("not in canonical form: the line should read `{b}`, not `{a}`"),
        });
    }
    Ok(ir)
}

fn first_difference(a: &str, b: &str) -> (usize, String, String) {
    let mut al = a.lines();
    let mut bl = b.lines();
    let mut n = 0;
    loop {
        n += 1;
        match (al.next(), bl.next()) {
            (Some(x), Some(y)) if x == y => continue,
            (x, y) => return (n, x.unwrap_or("").to_owned(), y.unwrap_or("").to_owned()),
        }
    }
}
