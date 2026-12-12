//! Running declared queries (decisions 6, 9 and 18; wiki ORM-Rust-Output, "Queries").
//!
//! A generated query function sends its run text and typed parameters to an [`Execute`]. A view query wraps the
//! executor's [`ResultSet`] in [`Rows`], which checks every batch against the row type once; a `returns t` query
//! materializes entities from the table's view; a data change returns the affected-row count.

use std::marker::PhantomData;
use std::ops::ControlFlow;

use crossdb_types::document::Document;
use crossdb_types::hierarchy::Hierarchy;
use crossdb_types::num::{Decimal, F16, F128, F256, I256, U256};
use crossdb_types::time::{Date, IntervalDs, IntervalYm, Time, TimeTz, Timestamp, TimestampTz};
use crossdb_types::uuid::Uuid;
use crossdb_types::value::GraphElement;

use crate::batch::{BatchRef, ShapeError};
use crate::kind::Kind;

/// One parameter value, borrowed (decision 6).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Param<'a> {
    Null,
    Boolean(bool),
    Int8(i8),
    Int16(i16),
    Int32(i32),
    Int64(i64),
    Int128(i128),
    Int256(I256),
    UInt8(u8),
    UInt16(u16),
    UInt32(u32),
    UInt64(u64),
    UInt128(u128),
    UInt256(U256),
    Decimal(Decimal),
    Float16(F16),
    Float32(f32),
    Float64(f64),
    Float128(F128),
    Float256(F256),
    Text(&'a str),
    Binary(&'a [u8]),
    Date(Date),
    Time(Time),
    TimeTz(TimeTz),
    Timestamp(Timestamp),
    TimestampTz(TimestampTz),
    IntervalYm(IntervalYm),
    IntervalDs(IntervalDs),
    Uuid(Uuid),
    Json(&'a str),
    Document(&'a Document),
    Hierarchy(&'a Hierarchy),
    Node(&'a GraphElement),
    Edge(&'a GraphElement),
}

/// Runs prepared CrossQL texts (decision 6). ORM 8 implements it on CrossDB; [`crate::mem::MemExecutor`] is the
/// in-memory one for tests and the demo.
pub trait Execute {
    type Error;
    type Result: ResultSet;

    /// Runs a query and returns its result batches.
    fn query(
        &mut self,
        text: &'static str,
        params: &[Param<'_>],
    ) -> Result<Self::Result, Self::Error>;

    /// Runs a data change and returns the number of rows it affected.
    fn change(&mut self, text: &'static str, params: &[Param<'_>]) -> Result<u64, Self::Error>;
}

/// A query's result: batches, each lent out as a [`BatchRef`].
pub trait ResultSet {
    fn batch_count(&self) -> usize;
    fn batch(&self, i: usize) -> BatchRef<'_>;
}

/// A generated row type: the kinds it reads, and how it is made from a checked batch and a physical row.
///
/// Generated code implements it on the row type at `'static` (`impl RowKind for ItemView<'static>`), and names
/// that type in `Rows<ItemView<'static>, _>`; [`RowKind::Row`] gives the row at any lifetime.
pub trait RowKind {
    const KINDS: &'static [Kind];
    type Row<'b>;
    fn row<'b>(batch: &'b BatchRef<'b>, physical: usize) -> Self::Row<'b>;
}

/// A query failed in the executor, or its result didn't fit its row type.
#[derive(Debug)]
pub enum QueryError<E> {
    Execute(E),
    Shape(ShapeError),
}

impl<E: std::fmt::Display> std::fmt::Display for QueryError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            QueryError::Execute(e) => write!(f, "{e}"),
            QueryError::Shape(e) => write!(f, "{e}"),
        }
    }
}

impl<E: std::fmt::Debug + std::fmt::Display> std::error::Error for QueryError<E> {}

/// A view query's rows (decision 18). It owns the executor's result; rows borrow it, batch by batch.
pub struct Rows<K: RowKind, S: ResultSet> {
    result: S,
    kind: PhantomData<fn() -> K>,
}

impl<K: RowKind, S: ResultSet> Rows<K, S> {
    /// Wraps a result after checking every batch against `K` ([`BatchRef::check`]).
    pub fn new(result: S) -> Result<Self, ShapeError> {
        for i in 0..result.batch_count() {
            result.batch(i).check(K::KINDS)?;
        }
        Ok(Rows {
            result,
            kind: PhantomData,
        })
    }

    /// The batches, each owning its [`BatchRef`]; walk a batch's rows with [`Batch::rows`].
    pub fn batches(&self) -> impl Iterator<Item = Batch<'_, K>> + '_ {
        (0..self.result.batch_count()).map(|i| Batch {
            batch: self.result.batch(i),
            kind: PhantomData,
        })
    }

    /// The live rows in every batch.
    pub fn len(&self) -> usize {
        (0..self.result.batch_count())
            .map(|i| self.result.batch(i).live_len())
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Calls `f` on every row, in order, until it returns `Break`.
    pub fn try_for_each<B>(
        &self,
        mut f: impl FnMut(K::Row<'_>) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        for batch in self.batches() {
            for row in batch.rows() {
                f(row)?;
            }
        }
        ControlFlow::Continue(())
    }

    /// The executor's result.
    pub fn into_result(self) -> S {
        self.result
    }
}

impl<K: RowKind, S: ResultSet> std::fmt::Debug for Rows<K, S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rows")
            .field("batches", &self.result.batch_count())
            .field("rows", &self.len())
            .finish()
    }
}

/// One checked batch of a [`Rows`].
pub struct Batch<'s, K: RowKind> {
    batch: BatchRef<'s>,
    kind: PhantomData<fn() -> K>,
}

impl<'s, K: RowKind> Batch<'s, K> {
    /// The batch's live rows, each borrowing the batch.
    pub fn rows(&self) -> impl Iterator<Item = K::Row<'_>> + '_ {
        let b: &BatchRef<'_> = &self.batch;
        (0..b.live_len()).map(move |i| K::row(b, b.row(i)))
    }

    pub fn len(&self) -> usize {
        self.batch.live_len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The borrowed batch itself.
    pub fn batch(&self) -> &BatchRef<'s> {
        &self.batch
    }
}

/// Runs a view query (generated query functions call it).
pub fn query_rows<K: RowKind, E: Execute>(
    exec: &mut E,
    text: &'static str,
    params: &[Param<'_>],
) -> Result<Rows<K, E::Result>, QueryError<E::Error>> {
    let result = exec.query(text, params).map_err(QueryError::Execute)?;
    Rows::new(result).map_err(QueryError::Shape)
}

/// Runs a `returns t` query and materializes every row with `make` (generated query functions call it).
pub fn query_entities<K: RowKind, E: Execute, T>(
    exec: &mut E,
    text: &'static str,
    params: &[Param<'_>],
    make: impl Fn(K::Row<'_>) -> T,
) -> Result<Vec<T>, QueryError<E::Error>> {
    let rows = query_rows::<K, E>(exec, text, params)?;
    let mut out = Vec::with_capacity(rows.len());
    for batch in rows.batches() {
        out.extend(batch.rows().map(&make));
    }
    Ok(out)
}

/// Runs a data change (generated query functions call it).
pub fn change<E: Execute>(
    exec: &mut E,
    text: &'static str,
    params: &[Param<'_>],
) -> Result<u64, QueryError<E::Error>> {
    exec.change(text, params).map_err(QueryError::Execute)
}
