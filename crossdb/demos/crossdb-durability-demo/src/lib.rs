//! The DB 2 durability demo. Four parts, each a function the binary prints and the tests check:
//!
//! 1. [`self_test`] on a local directory: the durability self-test passes.
//! 2. [`self_test`] on a network share: refused.
//! 3. A flush fails: [`embedded_flush_failure`] poisons an embedded instance, and [`run_server_child`] runs a
//!    server child process that aborts; reopening recovers every acknowledged record and no torn one. Since DB 18
//!    (decisions 92 and 98) the same two scripts also run on the engine and a table of orders,
//!    [`embedded_table_flush_failure`] and [`run_server_table_child`]: every acknowledged commit's order is read back
//!    from the table after the restart.
//! 4. The event stream: every part's structured events, as `key=value` lines.
//!
//! The faults are injected with `crossdb-sys`'s `fault-injection` hook in the real `fdatasync` / `FlushFileBuffers`
//! path; the demo says so wherever it does it.
#![forbid(unsafe_code)]

use std::io;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use std::ops::Bound;

use crossdb_io::{Mode, OpenError, Storage, StorageOptions, is_poisoned};
use crossdb_probe::{Journal, Recovery, payload};
use crossdb_sys::events::{Event, EventSink, RecordingSink};
use crossdb_sys::fault::{self, Op, Rule};
use crossdb_sys::{Create, OpenOptions};
use crossdb_table::{ColumnDef, Direction, KeyPart, Table, TableDef, TableStore};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;

pub const JOURNAL: &str = "probe.journal";

/// The batches of two records appended before the failing flush.
pub const BATCHES: u64 = 2;

/// Sends events to a recorder and to a printer at the same time.
pub struct Tee {
    pub recording: Arc<RecordingSink>,
    pub print: Box<dyn Fn(&Event) + Send + Sync>,
}

impl EventSink for Tee {
    fn emit(&self, event: &Event) {
        self.recording.emit(event);
        (self.print)(event);
    }
}

/// Parts 1 and 2: open `dir` the way a server does (refuse on failure) and report what happened.
pub fn self_test(dir: &Path, sink: Arc<dyn EventSink>) -> Result<Storage, OpenError> {
    Storage::open(dir, StorageOptions::new(Mode::Server), sink)
}

/// A line of the embedded part's script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Acknowledged {
        first: u64,
        last: u64,
        committed: u64,
    },
    Injected,
    Failed {
        first: u64,
        last: u64,
        error: String,
        poisoned: bool,
    },
    Refused {
        call: &'static str,
        poisoned: bool,
    },
    Reopened {
        self_test_passed: bool,
    },
    Recovered(Recovery),
}

fn batch(first: u64) -> [crossdb_probe::Payload; 2] {
    [payload(first), payload(first + 1)]
}

/// Part 3a: an embedded instance appends [`BATCHES`] acknowledged batches, then the next data flush of its journal
/// fails. The instance is poisoned; reopening runs the self-test and recovery.
/// Each step is passed to `on_step` as it happens, so a caller can print it between the events.
pub fn embedded_flush_failure(
    dir: &Path,
    sink: Arc<dyn EventSink>,
    mut on_step: impl FnMut(&Step),
) -> io::Result<Vec<Step>> {
    std::fs::create_dir_all(dir)?;
    let mut steps = Steps {
        all: Vec::new(),
        on_step: &mut on_step,
    };
    let options = StorageOptions::new(Mode::Embedded);
    let storage = Storage::open(dir, options, sink.clone()).map_err(io::Error::other)?;
    let file = storage.open_file(JOURNAL, &OpenOptions::read_write().create(Create::Truncate))?;
    let mut journal = Journal::create(file)?;
    for b in 0..BATCHES {
        let committed = journal.append(&batch(b * 2))?;
        steps.push(Step::Acknowledged {
            first: b * 2,
            last: b * 2 + 1,
            committed,
        });
    }

    let fault = fault::inject(Rule::nth(Op::SyncData, 1).under(dir));
    steps.push(Step::Injected);
    let first = BATCHES * 2;
    let error = journal.append(&batch(first)).unwrap_err();
    steps.push(Step::Failed {
        first,
        last: first + 1,
        poisoned: is_poisoned(&error),
        error: error.to_string(),
    });
    let again = journal.append(&batch(first)).unwrap_err();
    steps.push(Step::Refused {
        call: "append",
        poisoned: is_poisoned(&again),
    });
    let read = storage
        .open_file(JOURNAL, &OpenOptions::read())
        .err()
        .unwrap_or_else(|| io::Error::other("unexpectedly opened"));
    steps.push(Step::Refused {
        call: "open",
        poisoned: is_poisoned(&read),
    });
    drop(journal);
    drop(storage);
    drop(fault);

    let storage = Storage::open(dir, options, sink).map_err(io::Error::other)?;
    steps.push(Step::Reopened {
        self_test_passed: storage.report().passed(),
    });
    let file = storage.open_file(JOURNAL, &OpenOptions::read_write())?;
    let (_, recovery) = Journal::recover(file).map_err(io::Error::other)?;
    steps.push(Step::Recovered(recovery));
    Ok(steps.all)
}

struct Steps<'a> {
    all: Vec<Step>,
    on_step: &'a mut dyn FnMut(&Step),
}

impl Steps<'_> {
    fn push(&mut self, step: Step) {
        (self.on_step)(&step);
        self.all.push(step);
    }
}

/// The child side of part 3b: a server appends [`BATCHES`] + 1 acknowledged batches, printing `acknowledged=<n>`
/// after each, then its next flush fails and the process aborts. Never returns normally.
pub fn server_child(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let sink = Arc::new(crossdb_sys::events::WriterSink::stderr());
    let storage =
        Storage::open(dir, StorageOptions::new(Mode::Server), sink).map_err(io::Error::other)?;
    let file = storage.open_file(JOURNAL, &OpenOptions::read_write().create(Create::Truncate))?;
    let mut journal = Journal::create(file)?;
    for b in 0..=BATCHES {
        let committed = journal.append(&batch(b * 2))?;
        eprintln!("acknowledged={committed}");
    }
    fault::inject(Rule::always(Op::SyncData).under(dir)).forever();
    let _ = journal.append(&batch((BATCHES + 1) * 2));
    Err(io::Error::other(
        "UNREACHABLE: the server kept running after a failed flush",
    ))
}

/// What the server child did.
#[derive(Debug)]
pub struct ChildOutcome {
    /// The child's stderr lines: `acknowledged=<n>` and its events.
    pub lines: Vec<String>,
    pub status: std::process::ExitStatus,
    pub acknowledged: u64,
}

impl ChildOutcome {
    /// The child died abnormally right after reporting `flush.failed` with `action=abort`.
    pub fn aborted(&self) -> bool {
        !self.status.success()
            && self
                .lines
                .iter()
                .any(|l| l.starts_with("event=flush.failed") && l.ends_with("action=abort"))
    }
}

/// Part 3b, first half: runs `exe --server-child <dir>` (this demo's own binary) and waits for it to abort.
pub fn run_server_child(exe: &Path, dir: &Path) -> io::Result<ChildOutcome> {
    run_child(exe, "--server-child", dir)
}

/// Part 3d, first half: runs `exe --server-table-child <dir>` and waits for it to abort.
pub fn run_server_table_child(exe: &Path, dir: &Path) -> io::Result<ChildOutcome> {
    run_child(exe, "--server-table-child", dir)
}

fn run_child(exe: &Path, flag: &str, dir: &Path) -> io::Result<ChildOutcome> {
    let output = Command::new(exe).arg(flag).arg(dir).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lines: Vec<String> = stderr.lines().map(str::to_string).collect();
    let acknowledged = lines
        .iter()
        .rev()
        .find_map(|l| l.strip_prefix("acknowledged="))
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    Ok(ChildOutcome {
        lines,
        status: output.status,
        acknowledged,
    })
}

/// Part 3b, second half, and the restart of any crashed server: open the directory (the self-test runs) and
/// recover the journal. Returns whether the self-test passed, and the recovery.
pub fn restart(dir: &Path, sink: Arc<dyn EventSink>) -> io::Result<(bool, Recovery)> {
    let storage =
        Storage::open(dir, StorageOptions::new(Mode::Server), sink).map_err(io::Error::other)?;
    let passed = storage.report().passed();
    let file = storage.open_file(JOURNAL, &OpenOptions::read_write())?;
    let (_, recovery) = Journal::recover(file).map_err(io::Error::other)?;
    Ok((passed, recovery))
}

/// Whether a recovery kept exactly a prefix of what was written, with every acknowledged record, and nothing torn.
pub fn recovery_is_sound(recovery: &Recovery, acknowledged: u64, attempted: u64) -> bool {
    let n = recovery.records.len() as u64;
    n >= acknowledged
        && n <= attempted
        && recovery
            .records
            .iter()
            .enumerate()
            .all(|(i, r)| r.seq == i as u64 && r.payload == payload(i as u64))
}

/// The orders committed and acknowledged, one per commit, before the failing flush (parts 3c and 3d).
pub const ORDERS: i64 = 4;

/// The first order's id.
pub const FIRST_ORDER: i64 = 1001;

/// A line of the embedded table part's script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TableStep {
    Created,
    Acknowledged {
        order: i64,
        txn: u64,
    },
    Injected,
    Failed {
        order: i64,
        error: String,
        poisoned: bool,
    },
    Refused {
        call: &'static str,
        error: String,
        poisoned: bool,
    },
    Reopened {
        self_test_passed: bool,
        losers: usize,
    },
    Recovered {
        orders: Vec<i64>,
    },
}

/// `orders(id INT64 PRIMARY KEY, status TEXT NOT NULL)` in 64 KiB B+tree nodes (DB 18 decision 96).
fn orders() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("status", Type::Text),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 16,
    }
}

fn order(id: i64) -> Vec<Option<Value>> {
    vec![Some(Value::Int64(id)), Some(Value::Text("placed".into()))]
}

fn engine(storage: Storage) -> io::Result<Engine> {
    Engine::open(storage, None, EngineOptions::default()).map_err(io::Error::other)
}

/// Creates the orders table (object 1) in a commit of its own.
fn create_table(engine: &Engine) -> io::Result<Table> {
    let mut w = engine.begin_write().map_err(io::Error::other)?;
    let t = Table::create(&mut w, orders(), vec![]).map_err(io::Error::other)?;
    w.commit().map_err(io::Error::other)?;
    Ok(t)
}

/// Commits order `id` in a transaction of its own, durably; returns the transaction.
fn commit_order(engine: &Engine, t: &Table, id: i64) -> io::Result<u64> {
    let mut w = engine.begin_write().map_err(io::Error::other)?;
    let txn = w.txn();
    t.insert(&mut w, &order(id)).map_err(io::Error::other)?;
    w.commit().map_err(io::Error::other)?;
    Ok(txn)
}

/// The ids of every order the latest commit holds, in key order.
fn order_ids(engine: &Engine) -> io::Result<Vec<i64>> {
    let r = engine.begin_read();
    let p = r.pages().map_err(io::Error::other)?;
    let t = Table::open(&p, 1, orders(), vec![]).map_err(io::Error::other)?;
    let mut ids = Vec::new();
    for row in t
        .scan(&p, Bound::Unbounded, Bound::Unbounded, Direction::Forward)
        .map_err(io::Error::other)?
    {
        match row.map_err(io::Error::other)?.values.first() {
            Some(Some(Value::Int64(id))) => ids.push(*id),
            _ => return Err(io::Error::other("an order row has no INT64 id")),
        }
    }
    Ok(ids)
}

/// Part 3c: an embedded engine commits [`ORDERS`] acknowledged orders, one per commit, then the next commit's data
/// flush fails. The instance is poisoned and refuses the next write and every read (decision 99); reopening runs the
/// self-test and recovery, and the table is read back. Each step is passed to `on_step` as it happens.
pub fn embedded_table_flush_failure(
    dir: &Path,
    sink: Arc<dyn EventSink>,
    mut on_step: impl FnMut(&TableStep),
) -> io::Result<Vec<TableStep>> {
    std::fs::create_dir_all(dir)?;
    let mut all = Vec::new();
    let mut push = |step: TableStep| {
        on_step(&step);
        all.push(step);
    };
    let options = StorageOptions::new(Mode::Embedded);
    let storage = Storage::open(dir, options, sink.clone()).map_err(io::Error::other)?;
    let e = engine(storage.clone())?;
    let t = create_table(&e)?;
    push(TableStep::Created);
    for order in FIRST_ORDER..FIRST_ORDER + ORDERS {
        let txn = commit_order(&e, &t, order)?;
        push(TableStep::Acknowledged { order, txn });
    }

    let fault = fault::inject(Rule::nth(Op::SyncData, 1).under(dir));
    push(TableStep::Injected);
    let next = FIRST_ORDER + ORDERS;
    let error = commit_order(&e, &t, next)
        .err()
        .unwrap_or_else(|| io::Error::other("unexpectedly committed"));
    push(TableStep::Failed {
        order: next,
        error: error.to_string(),
        poisoned: storage.is_poisoned(),
    });
    let again = commit_order(&e, &t, next)
        .err()
        .unwrap_or_else(|| io::Error::other("unexpectedly committed"));
    push(TableStep::Refused {
        call: "commit",
        error: again.to_string(),
        poisoned: storage.is_poisoned(),
    });
    let read = e
        .begin_read()
        .pages()
        .err()
        .map_or("unexpectedly read".to_string(), |e| e.to_string());
    push(TableStep::Refused {
        call: "read",
        error: read,
        poisoned: storage.is_poisoned(),
    });
    drop(e);
    drop(storage);
    drop(fault);

    let storage = Storage::open(dir, options, sink).map_err(io::Error::other)?;
    let self_test_passed = storage.report().passed();
    let e = engine(storage)?;
    push(TableStep::Reopened {
        self_test_passed,
        losers: e.recovery().losers.len(),
    });
    let orders = order_ids(&e)?;
    push(TableStep::Recovered { orders });
    e.close().map_err(io::Error::other)?;
    Ok(all)
}

/// The child side of part 3d: a server engine commits [`ORDERS`] acknowledged orders, printing
/// `acknowledged=<n>` after each, then its next commit's flush fails and the process aborts. Never returns normally.
pub fn server_table_child(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let sink = Arc::new(crossdb_sys::events::WriterSink::stderr());
    let storage =
        Storage::open(dir, StorageOptions::new(Mode::Server), sink).map_err(io::Error::other)?;
    let e = engine(storage)?;
    let t = create_table(&e)?;
    for (n, order) in (FIRST_ORDER..FIRST_ORDER + ORDERS).enumerate() {
        commit_order(&e, &t, order)?;
        eprintln!("acknowledged={}", n + 1);
    }
    fault::inject(Rule::always(Op::SyncData).under(dir)).forever();
    let _ = commit_order(&e, &t, FIRST_ORDER + ORDERS);
    Err(io::Error::other(
        "UNREACHABLE: the server kept running after a failed flush",
    ))
}

/// Part 3d, second half: open the directory in server mode (the self-test runs), recover through the engine, and
/// read the orders back. Returns whether the self-test passed, and the order ids.
pub fn restart_table(dir: &Path, sink: Arc<dyn EventSink>) -> io::Result<(bool, Vec<i64>)> {
    let storage =
        Storage::open(dir, StorageOptions::new(Mode::Server), sink).map_err(io::Error::other)?;
    let passed = storage.report().passed();
    let e = engine(storage)?;
    let ids = order_ids(&e)?;
    e.close().map_err(io::Error::other)?;
    Ok((passed, ids))
}

/// Whether the table kept exactly a prefix of the orders written, with every acknowledged one: ids
/// `FIRST_ORDER..FIRST_ORDER + n` for some `n` from `acknowledged` to `attempted`.
pub fn orders_are_sound(ids: &[i64], acknowledged: i64, attempted: i64) -> bool {
    let n = ids.len() as i64;
    n >= acknowledged
        && n <= attempted
        && ids
            .iter()
            .zip(FIRST_ORDER..)
            .all(|(id, expected)| *id == expected)
}

/// Replaces `from` with `to` in a displayed value (shortens a long path).
pub fn alias(from: &Path, to: &str) -> impl Fn(String) -> String + Send + Sync + 'static {
    let from = from.display().to_string();
    let to = to.to_string();
    move |value: String| {
        if from.is_empty() {
            value
        } else {
            value.replace(&from, &to)
        }
    }
}
