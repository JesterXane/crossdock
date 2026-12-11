//! DDL, transaction and session statements (wiki: CrossDB-IR-Text-Format, "Lowering", "Schema").

use crossdb_bind::bound::{Ddl, SessionItem, Transaction};
use crossdb_ir::NodeId;

use crate::{Lowerer, Result, internal};

impl Lowerer<'_> {
    pub fn ddl(&mut self, _d: &Ddl) -> Result<NodeId> {
        Err(internal(self.st.span, "lowering DDL isn't built yet"))
    }

    pub fn transaction(&mut self, _t: &Transaction) -> Result<NodeId> {
        Err(internal(
            self.st.span,
            "lowering transaction control isn't built yet",
        ))
    }

    pub fn session(&mut self, _items: &[SessionItem]) -> Result<Vec<NodeId>> {
        Err(internal(
            self.st.span,
            "lowering session settings isn't built yet",
        ))
    }
}
