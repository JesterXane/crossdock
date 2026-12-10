//! crossdb-io on DB 11's error model (JAM-738): `OpenError` implements `Diagnostic`.

use crossdb_diag::Code;
use crossdb_diag::error::{Diagnostic, Field, io_code};

use crate::storage::OpenError;

impl Diagnostic for OpenError {
    /// A directory error keeps its OS meaning (disk full, out of memory, otherwise I/O); a refused self-test takes
    /// the code of its first problem, or `StorageRefused` if it lists none.
    fn code(&self) -> Code {
        match self {
            OpenError::Directory(e) => io_code(e),
            OpenError::Refused(report) => report
                .problems
                .first()
                .map_or(Code::StorageRefused, Diagnostic::code),
            OpenError::InUse { .. } => Code::DirectoryInUse,
        }
    }

    fn fields(&self, out: &mut Vec<Field>) {
        match self {
            OpenError::Directory(e) => Diagnostic::fields(e, out),
            // The holder record as the storage.in_use event shows it, or `unreadable`.
            OpenError::InUse { holder } => out.push(Field::new(
                "holder",
                holder
                    .as_ref()
                    .map_or_else(|| "unreadable".to_string(), |h| h.to_string()),
            )),
            OpenError::Refused(report) => {
                out.push(Field::new("dir", report.dir.display().to_string()));
                for p in &report.problems {
                    Diagnostic::fields(p, out);
                }
            }
        }
    }
}
