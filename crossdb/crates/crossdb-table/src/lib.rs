//! CrossDB tables (DB 18): rows of typed values in a primary B+tree clustered by primary key, with their secondary
//! indexes, behind the [`TableStore`] and [`Index`] traits (decision 56). Rows are named by UIDs, and each UID's
//! Locator entry finds its row's leaf (decision 84). Tables in a [`PlacementGroup`] share one co-access tree instead
//! (decisions 55 and 141 to 152).
#![forbid(unsafe_code)]

pub mod bisect;
pub mod def;
pub mod error;
pub mod forecast;
pub mod graph;
pub mod journal;
pub mod placement;
pub mod schedule;
pub mod stored;
pub mod table;
pub mod track;

pub use crossdb_access::Direction;
pub use def::{
    ColumnCheck, ColumnDef, IndexDef, KeyPart, KeyValues, PartOrder, PathKey, RowFilter, TableDef,
};
pub use error::TableError;
pub use forecast::{ForecastOptions, Forecaster, Holt, LeafForecast};
pub use graph::{AdjacencyIds, EdgeSpec, Endpoint, Graph, GraphEdge};
pub use journal::{Entry, EntryKind, Inverse, Journal, JournalOptions};
pub use placement::{PlaceOptions, PlacementGroup, PlacementParent, Replaced};
pub use schedule::{
    Done, Job, JobKind, Running, ScheduleOptions, Scheduler, Target, TokenBucket, UndoOutcome,
    Usage,
};
pub use table::online::{OnlineBuild, OnlineOptions};
pub use table::{
    Index, IndexEntry, IndexScan, KeyBound, Row, RowScan, SecondaryIndex, Table, TableStore,
};
pub use track::{PairCount, RecordCount, Tracker, TrackerOptions};
