//! Online index builds (DB 18 decisions 25 and 122 to 124): a secondary index is built while writes go on.
//!
//! 1. **Start.** One short system transaction allocates the new index's first leaf and registers it in the object
//!    directory as kind Building (decision 124). The log is held from that point (hold `online-build-<id>`), and a
//!    read snapshot S is pinned. The table's rows as of S are scanned and their index entries sorted, without the
//!    writer.
//! 2. **Load.** The sorted entries are written as leaves in chunks, each chunk a short system transaction that takes
//!    the writer between user transactions (decision 123). The inner levels are built in one more short transaction.
//!    User writes never touch the new index: the table's other handles don't know it.
//! 3. **Catch up.** Each round pins a newer snapshot and diffs the primary tree between the two (decision 122): a
//!    leaf with the same page and page LSN in both is skipped, and each row that differs becomes index deletes and
//!    inserts, applied in a short system transaction. Rounds repeat until a round finds few changed leaves.
//! 4. **Finish.** The last round runs inside one write transaction against the latest commit, so no write can slip
//!    between it and the index becoming ready: that transaction marks the object Secondary.
//!
//! A failure frees the index's pages and removes it ([`OnlineBuild::abandon`]); a crash leaves a Building object,
//! which the engine frees when it opens.

use std::collections::BTreeSet;
use std::ops::Bound;
use std::time::Instant;

use crossdb_access::{
    Btree, BulkLoader, BulkOptions, Object, ObjectDirectory, ObjectKind, TreeDiff, Writer,
};
use crossdb_page::LeafKind;
use crossdb_sys::events::Event;
use crossdb_txn::{Engine, ReadTxn, TxnError};

use super::{Pair, SecondaryIndex, Table, TableStore, check_size};
use crate::Direction;
use crate::def::IndexDef;
use crate::error::TableError;

/// How an online build runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnlineOptions {
    /// How full the new index's leaves are made (`FILLFACTOR`, decision 29).
    pub fill: BulkOptions,
    /// How many index entries each load transaction writes.
    pub chunk_entries: usize,
    /// A catch-up round that finds at most this many changed leaves of the primary tree is followed by the final
    /// round, which holds the writer.
    pub final_round_leaves: u64,
    /// The most catch-up rounds before the final round, however many leaves keep changing.
    pub max_rounds: u32,
}

impl Default for OnlineOptions {
    fn default() -> OnlineOptions {
        OnlineOptions {
            fill: BulkOptions::default(),
            chunk_entries: 4096,
            final_round_leaves: 64,
            max_rounds: 8,
        }
    }
}

/// An online build in progress. [`Table::add_index_online`] runs every step; the steps are public so a caller (or a
/// test) can interleave writes between them. Dropping an unfinished build abandons it.
pub struct OnlineBuild<'e> {
    engine: &'e Engine,
    table: Table,
    index: SecondaryIndex,
    position: usize,
    options: OnlineOptions,
    entries: Vec<Pair>,
    loaded: usize,
    loader: Option<BulkLoader>,
    snapshot: Option<ReadTxn<'e>>,
    hold: String,
    rounds: u32,
    started: Instant,
    done: bool,
}

impl<'e> OnlineBuild<'e> {
    /// Starts building index `def` on `table`: registers it as Building, holds the log, pins a snapshot and sorts
    /// the index entries of the table's rows as of that snapshot. A refused or failed start leaves nothing behind.
    pub fn start(
        engine: &'e Engine,
        table: &Table,
        def: IndexDef,
        options: OnlineOptions,
    ) -> Result<OnlineBuild<'e>, TableError> {
        table.def.check_index(&def)?;
        if options.chunk_entries == 0 {
            return Err(TableError::definition(
                "an online build writes at least one entry per chunk",
            ));
        }
        let mut w = engine.begin_write()?;
        let (id, loader) = {
            let mut p = w.pages();
            let mut loader =
                BulkLoader::new(&mut p, def.node_class, LeafKind::Secondary, options.fill)?;
            loader.push(&mut p, Vec::new())?;
            let id = ObjectDirectory::register(
                &mut p,
                Object {
                    root: loader.first_leaf(),
                    kind: ObjectKind::Building,
                },
            )?;
            (id, loader)
        };
        w.commit()?;
        let tree = Btree::open(loader.first_leaf(), LeafKind::Secondary);
        let mut build = OnlineBuild {
            engine,
            index: SecondaryIndex::new(&table.def, id, def, tree),
            position: table.indexes.len(),
            table: table.clone(),
            options,
            entries: Vec::new(),
            loaded: 0,
            loader: Some(loader),
            snapshot: None,
            hold: Engine::online_build_hold(id),
            rounds: 0,
            started: Instant::now(),
            done: false,
        };
        if let Err(e) = build.scan() {
            return build.abandon_after(e);
        }
        Ok(build)
    }

    /// Holds the log, pins snapshot S and sorts the index entries of its rows.
    fn scan(&mut self) -> Result<(), TableError> {
        let wal = self.engine.wal();
        wal.set_hold(&self.hold, wal.next_lsn())
            .map_err(TxnError::from)?;
        let s = self.engine.begin_read();
        let mut entries = Vec::new();
        {
            let p = s.pages()?;
            for r in self
                .table
                .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)?
            {
                let r = r?;
                if let Some((k, v)) = self.index.entry_if(self.position, r.uid, &r.values)? {
                    check_size(&self.index.tree, &k, &v)?;
                    entries.push((k, v));
                }
            }
        }
        entries.sort();
        if entries.windows(2).any(|w| w[0].0 == w[1].0) {
            return Err(TableError::Unique {
                index: Some(self.position),
            });
        }
        self.entries = entries;
        self.snapshot = Some(s);
        Ok(())
    }

    /// The new index's object ID.
    pub fn id(&self) -> u64 {
        self.index.id
    }

    /// How many catch-up rounds have run.
    pub fn rounds(&self) -> u32 {
        self.rounds
    }

    /// Writes the next chunk of leaves in a short system transaction. `true` once every entry is written.
    pub fn load_chunk(&mut self) -> Result<bool, TableError> {
        let r = self.try_load_chunk();
        self.or_abandon(r)
    }

    fn try_load_chunk(&mut self) -> Result<bool, TableError> {
        let Some(loader) = self.loader.as_mut() else {
            return Ok(true);
        };
        let end = (self.loaded + self.options.chunk_entries).min(self.entries.len());
        if self.loaded < end {
            let mut w = self.engine.begin_write()?;
            loader.push(
                &mut w.pages(),
                self.entries[self.loaded..end].iter().cloned(),
            )?;
            w.commit()?;
            self.loaded = end;
        }
        Ok(self.loaded == self.entries.len())
    }

    /// Builds the inner levels in a short system transaction once every leaf is written; the object stays Building
    /// with its new root.
    fn build_tree(&mut self) -> Result<(), TableError> {
        while !self.try_load_chunk()? {}
        let Some(loader) = self.loader.take() else {
            return Ok(());
        };
        let mut w = self.engine.begin_write()?;
        let tree = {
            let mut p = w.pages();
            let tree = loader.finish(&mut p)?;
            self.set_object(&mut p, tree, ObjectKind::Building)?;
            tree
        };
        w.commit()?;
        self.entries = Vec::new();
        self.index.tree = tree;
        Ok(())
    }

    fn set_object(
        &self,
        p: &mut Writer<'_>,
        tree: Btree,
        kind: ObjectKind,
    ) -> Result<(), TableError> {
        let object = Object {
            root: tree.root(),
            kind,
        };
        match ObjectDirectory::set(p, self.index.id, object)? {
            Some(_) => Ok(()),
            None => Err(TableError::definition(format!(
                "the object directory lost index {} during its online build",
                self.index.id
            ))),
        }
    }

    /// Runs one catch-up round: pins a newer snapshot, diffs the primary tree against the last one and applies the
    /// difference to the new index in a short system transaction. Writes any leaves not yet written first. Returns
    /// how many of the primary tree's leaves had changed.
    pub fn catch_up(&mut self) -> Result<u64, TableError> {
        let r = self.try_catch_up();
        self.or_abandon(r)
    }

    fn try_catch_up(&mut self) -> Result<u64, TableError> {
        self.build_tree()?;
        let next = self.engine.begin_read();
        let diff = {
            let old = self
                .snapshot
                .as_ref()
                .expect("a build holds a snapshot")
                .pages()?;
            self.table.tree.diff(&old, &next.pages()?)?
        };
        let mut w = self.engine.begin_write()?;
        self.apply(&mut w.pages(), &diff)?;
        w.commit()?;
        self.snapshot = Some(next);
        self.rounds += 1;
        Ok(diff.changed_leaves)
    }

    /// Applies a difference of the primary tree to the new index: the index entries of the old rows go, then those
    /// of the new rows come, so a key that moves between rows is not taken for a repeat.
    fn apply(&self, p: &mut Writer<'_>, diff: &TreeDiff) -> Result<(), TableError> {
        let entries = |rows: &[Pair]| -> Result<BTreeSet<Pair>, TableError> {
            let mut out = BTreeSet::new();
            for (k, v) in rows {
                let Some(row) = self.table.decode_entry(&*p, k, v)? else {
                    continue;
                };
                if let Some(e) = self.index.entry_if(self.position, row.uid, &row.values)? {
                    out.insert(e);
                }
            }
            Ok(out)
        };
        let old = entries(&diff.removed)?;
        let new = entries(&diff.added)?;
        let tree = self.index.tree;
        for (k, _) in old.difference(&new) {
            if tree.delete(p, k)?.is_none() {
                return Err(crossdb_access::AccessError::Corrupt {
                    page: tree.root(),
                    what: "an online build's index lacks an entry its snapshot's row has".into(),
                }
                .into());
            }
        }
        for (k, v) in new.difference(&old) {
            check_size(&tree, k, v)?;
            if tree.get(p, k)?.is_some() {
                return Err(TableError::Unique {
                    index: Some(self.position),
                });
            }
            tree.insert(p, k, v)?;
        }
        Ok(())
    }

    /// Runs the final round inside one write transaction against the latest commit and marks the index ready
    /// (Secondary) in it; adds the index to `table`, which must be the table the build started on with the same
    /// indexes, and returns its position.
    pub fn finish(mut self, table: &mut Table) -> Result<usize, TableError> {
        let r = self.try_finish(table);
        self.or_abandon(r)
    }

    fn try_finish(&mut self, table: &mut Table) -> Result<usize, TableError> {
        if table.id != self.table.id || table.indexes.len() != self.position {
            return Err(TableError::definition(
                "an online build finishes on the table it started on, with the same indexes",
            ));
        }
        self.build_tree()?;
        let mut w = self.engine.begin_write()?;
        let diff = {
            let old = self
                .snapshot
                .as_ref()
                .expect("a build holds a snapshot")
                .pages()?;
            self.table.tree.diff(&old, &w.pages())?
        };
        {
            let mut p = w.pages();
            self.apply(&mut p, &diff)?;
            self.set_object(&mut p, self.index.tree, ObjectKind::Secondary)?;
        }
        let entries = self.index.tree.check(&w.pages())?.entries;
        w.commit()?;
        self.done = true;
        self.snapshot = None;
        self.engine
            .wal()
            .release_hold(&self.hold)
            .map_err(TxnError::from)?;
        self.rounds += 1;
        self.engine.btree_stats().online_build(true);
        self.emit(&Event::OnlineBuildDone {
            index: self.index.id,
            entries,
            rounds: self.rounds,
            ms: self.started.elapsed().as_millis() as u64,
        });
        table.indexes.push(self.index.clone());
        Ok(self.position)
    }

    fn emit(&self, e: &Event) {
        self.engine.wal().storage().events().emit(e);
    }

    /// Passes `r` through; on an error, abandons the build first.
    fn or_abandon<T>(&mut self, r: Result<T, TableError>) -> Result<T, TableError> {
        match r {
            Ok(v) => Ok(v),
            Err(e) if self.done => Err(e),
            Err(e) => self.abandon_after(e),
        }
    }

    /// Abandons the build and returns `e`, or the abandon's own error.
    fn abandon_after<T>(&mut self, e: TableError) -> Result<T, TableError> {
        self.abandon()?;
        Err(e)
    }

    /// Stops the build: frees the new index's pages and removes it from the object directory in one system
    /// transaction, releases the log hold and emits `OnlineBuildAbandoned`. Does nothing once the build is finished
    /// or abandoned.
    pub fn abandon(&mut self) -> Result<(), TableError> {
        if self.done {
            return Ok(());
        }
        self.done = true;
        self.snapshot = None;
        let mut w = self.engine.begin_write()?;
        let pages = {
            let mut p = w.pages();
            match ObjectDirectory::remove(&mut p, self.index.id)? {
                Some(o) => o.tree().free_pages(&mut p)?,
                None => 0,
            }
        };
        w.commit()?;
        let wal = self.engine.wal();
        if wal.holds().iter().any(|h| h.name == self.hold) {
            wal.release_hold(&self.hold).map_err(TxnError::from)?;
        }
        self.engine.btree_stats().online_build(false);
        self.emit(&Event::OnlineBuildAbandoned {
            index: self.index.id,
            pages,
        });
        Ok(())
    }
}

impl Drop for OnlineBuild<'_> {
    fn drop(&mut self) {
        let _ = self.abandon();
    }
}

impl Table {
    /// Adds a secondary index built online (DB 18 decisions 25 and 122 to 124) while other handles of the table go on
    /// writing: every step of [`OnlineBuild`], with catch-up rounds until one finds at most
    /// [`OnlineOptions::final_round_leaves`] changed leaves or [`OnlineOptions::max_rounds`] have run. Ends with the
    /// same index an offline [`Table::add_index`] at the final commit would build. Refused with `UniqueViolation`
    /// when a unique index would repeat a key; a refused or failed build leaves nothing behind. Returns the index's
    /// position.
    pub fn add_index_online(
        &mut self,
        engine: &Engine,
        def: IndexDef,
        options: OnlineOptions,
    ) -> Result<usize, TableError> {
        let mut b = OnlineBuild::start(engine, self, def, options)?;
        while !b.load_chunk()? {}
        while b.catch_up()? > options.final_round_leaves && b.rounds() < options.max_rounds {}
        b.finish(self)
    }
}
