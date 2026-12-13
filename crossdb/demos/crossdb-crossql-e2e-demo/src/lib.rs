//! JAM-1057's visual demo: CrossQL end to end through CrossDB's C ABI. Every statement goes through the library's
//! `extern "C"` exports (prepare, bind, execute, fetch), as a C or C# caller's would. `main.rs` runs the scenes and
//! the interactive REPL.

#![forbid(unsafe_code)]

pub use crossdb_ffi_demo::{Batch, Conn, Db, Failure, Param, table};

/// `CROSSDB_LANG_CROSSQL`.
pub const CROSSQL: u32 = crossdb::abi::CROSSDB_LANG_CROSSQL;

/// Runs one CrossQL statement with `params` (type name and canonical text each) and gives its rows, each value as
/// its canonical text.
pub fn query(conn: &Conn, text: &str, params: &[(&str, &str)]) -> Result<Rows, Box<Failure>> {
    let params: Vec<Param> = params
        .iter()
        .map(|(t, v)| Param::new(t, v).expect("a valid parameter"))
        .collect();
    let batches = conn.run(CROSSQL, text, &params)?;
    let columns = batches
        .first()
        .map(|b| b.columns.clone())
        .unwrap_or_default();
    let rows = batches.into_iter().flat_map(|b| b.rows).collect();
    Ok(Rows { columns, rows })
}

/// A statement's result: its columns (name and type) and its rows.
#[derive(Debug, Default, PartialEq)]
pub struct Rows {
    pub columns: Vec<(String, String)>,
    pub rows: Vec<Vec<Option<String>>>,
}

impl Rows {
    /// The rows as text, `NULL` for SQL NULL, values joined by `|`.
    pub fn lines(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|r| {
                r.iter()
                    .map(|v| v.clone().unwrap_or_else(|| "NULL".into()))
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect()
    }
}
