//! Property graphs over tables (DB 18 decisions 49, 234 and 237 to 239) on a real data directory: the adjacency
//! indexes built from existing edges and kept in step with edge writes, refused dangling and NULL endpoints, node
//! deletes and re-keys refused while edges name them, reopening, the scheduler's CSR rebuilds, and dropping.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use crossdb_access::Pages;
use crossdb_diag::Code;
use crossdb_diag::error::Diagnostic;
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::csr::{Direction, Neighbour};
use crossdb_sys::events::{Event, RecordingSink};
use crossdb_table::{
    ColumnDef, EdgeSpec, Endpoint, ForecastOptions, Forecaster, Graph, JobKind, KeyPart,
    ScheduleOptions, Scheduler, Table, TableDef, TableError, TableStore,
};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

fn scratch(name: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "crossdb-graph-{name}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn open(dir: &Path, sink: Arc<RecordingSink>) -> Arc<Engine> {
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), sink).unwrap();
    let options = EngineOptions {
        wal: WalOptions {
            segment_size: MIN_SEGMENT_SIZE * 4,
            ..WalOptions::default()
        },
        ..EngineOptions::default()
    };
    Arc::new(Engine::open(storage, None, options).unwrap())
}

/// `person(id INT64 PRIMARY KEY, name TEXT)`.
fn person() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("name", Type::Text),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 12,
    }
}

/// `knows(id INT64 PRIMARY KEY, src INT64 NULL, dst INT64, since INT64)`: a nullable endpoint column, so the graph's
/// own NULL check is what refuses it.
fn knows() -> TableDef {
    let mut src = ColumnDef::new("src", Type::Int64);
    src.nullable = true;
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            src,
            ColumnDef::new("dst", Type::Int64),
            ColumnDef::new("since", Type::Int64),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 12,
    }
}

fn person_row(id: i64) -> Vec<Option<Value>> {
    vec![Some(Value::Int64(id)), Some(Value::Text(format!("p{id}")))]
}

fn edge_row(id: i64, src: i64, dst: i64) -> Vec<Option<Value>> {
    vec![
        Some(Value::Int64(id)),
        Some(Value::Int64(src)),
        Some(Value::Int64(dst)),
        Some(Value::Int64(2020)),
    ]
}

fn spec(people: &Table, edges: &Table) -> EdgeSpec {
    EdgeSpec {
        edge: edges.clone(),
        source: Endpoint {
            node: people.clone(),
            columns: vec![1],
        },
        destination: Endpoint {
            node: people.clone(),
            columns: vec![2],
        },
    }
}

/// A database with people `0..n` and empty `knows`.
fn setup(name: &str, n: i64) -> (Arc<Engine>, Arc<RecordingSink>, Table, Table, PathBuf) {
    let dir = scratch(name);
    let sink = Arc::new(RecordingSink::new());
    let engine = open(&dir, sink.clone());
    let mut w = engine.begin_write().unwrap();
    let people = Table::create(&mut w, person(), vec![]).unwrap();
    let edges = Table::create(&mut w, knows(), vec![]).unwrap();
    for id in 0..n {
        people.insert(&mut w, &person_row(id)).unwrap();
    }
    w.commit().unwrap();
    (engine, sink, people, edges, dir)
}

fn uid_of<P: Pages>(p: &P, t: &Table, id: i64) -> u64 {
    t.get_by_key(p, &[Some(Value::Int64(id))])
        .unwrap()
        .unwrap()
        .uid
}

/// Each person's out neighbours as person IDs, as the graph sees them.
fn out_ids<P: Pages>(p: &P, g: &Graph, people: &Table, id: i64) -> Vec<i64> {
    let mut v: Vec<i64> = g
        .expand_rows(p, 0, Direction::Out, uid_of(p, people, id))
        .unwrap()
        .into_iter()
        .map(|(_, node)| match node.values[0] {
            Some(Value::Int64(x)) => x,
            _ => unreachable!(),
        })
        .collect();
    v.sort();
    v
}

fn code(e: TableError) -> Code {
    e.code()
}

#[test]
fn create_packs_the_existing_edges_and_refuses_dangling_ones() {
    let (engine, _, people, edges, _) = setup("create", 10);
    let mut w = engine.begin_write().unwrap();
    for (i, (s, d)) in [(0, 1), (0, 2), (1, 2), (3, 0), (0, 1)]
        .into_iter()
        .enumerate()
    {
        edges.insert(&mut w, &edge_row(i as i64, s, d)).unwrap();
    }
    w.commit().unwrap();

    let mut w = engine.begin_write().unwrap();
    let g = Graph::create(&mut w, vec![spec(&people, &edges)], 12).unwrap();
    w.commit().unwrap();
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let e = &g.edges()[0];
    assert_eq!(e.adjacency(Direction::Out).delta_len(&p).unwrap(), 0);
    assert_eq!(e.adjacency(Direction::In).delta_len(&p).unwrap(), 0);
    assert!(!e.adjacency(Direction::Out).pages(&p).unwrap().is_empty());
    // Two parallel edges 0 → 1 stay two neighbours, told apart by their edge UIDs.
    assert_eq!(out_ids(&p, &g, &people, 0), vec![1, 1, 2]);
    let into2 = g
        .expand(&p, 0, Direction::In, uid_of(&p, &people, 2))
        .unwrap();
    assert_eq!(into2.len(), 2);
    drop(r);

    // A dangling edge refuses the graph.
    let mut w = engine.begin_write().unwrap();
    edges.insert(&mut w, &edge_row(9, 4, 77)).unwrap();
    let err = Graph::create(&mut w, vec![spec(&people, &edges)], 12).unwrap_err();
    assert_eq!(code(err), Code::ForeignKeyViolation);
    w.rollback().unwrap();

    // So does a NULL endpoint.
    let mut w = engine.begin_write().unwrap();
    let mut row = edge_row(9, 4, 5);
    row[1] = None;
    edges.insert(&mut w, &row).unwrap();
    let err = Graph::create(&mut w, vec![spec(&people, &edges)], 12).unwrap_err();
    assert_eq!(code(err), Code::NotNullViolation);
    w.rollback().unwrap();

    // An endpoint that does not match its node's key is a definition error.
    let mut w = engine.begin_write().unwrap();
    let mut bad = spec(&people, &edges);
    bad.source.columns = vec![1, 2];
    assert_eq!(
        code(Graph::create(&mut w, vec![bad], 12).unwrap_err()),
        Code::InvalidArgument
    );
    w.rollback().unwrap();
}

#[test]
fn edge_writes_keep_both_indexes_and_refusals_change_nothing() {
    let (engine, _, people, edges, _) = setup("writes", 6);
    let mut w = engine.begin_write().unwrap();
    let g = Graph::create(&mut w, vec![spec(&people, &edges)], 12).unwrap();
    let a = g.insert_edge(&mut w, 0, &edge_row(1, 0, 1)).unwrap();
    let b = g.insert_edge(&mut w, 0, &edge_row(2, 0, 2)).unwrap();
    // Visible inside its own transaction.
    assert_eq!(out_ids(&w.pages(), &g, &people, 0), vec![1, 2]);
    w.commit().unwrap();

    let mut w = engine.begin_write().unwrap();
    // A missing node, then a NULL endpoint: refused, and nothing changed.
    let err = g.insert_edge(&mut w, 0, &edge_row(3, 0, 99)).unwrap_err();
    assert_eq!(code(err), Code::ForeignKeyViolation);
    let mut row = edge_row(3, 0, 1);
    row[1] = None;
    let err = g.insert_edge(&mut w, 0, &row).unwrap_err();
    assert_eq!(code(err), Code::NotNullViolation);
    assert!(
        edges
            .get_by_key(&w.pages(), &[Some(Value::Int64(3))])
            .unwrap()
            .is_none()
    );
    // Moving an edge's destination moves it in both indexes.
    assert!(g.update_edge(&mut w, 0, b, &edge_row(2, 0, 3)).unwrap());
    // Changing only a property keeps it where it is.
    let mut later = edge_row(1, 0, 1);
    later[3] = Some(Value::Int64(2024));
    assert!(g.update_edge(&mut w, 0, a, &later).unwrap());
    let p = w.pages();
    assert_eq!(out_ids(&p, &g, &people, 0), vec![1, 3]);
    assert!(
        g.expand(&p, 0, Direction::In, uid_of(&p, &people, 2))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        g.expand(&p, 0, Direction::In, uid_of(&p, &people, 3))
            .unwrap(),
        vec![Neighbour {
            target: uid_of(&p, &people, 0),
            edge: b
        }]
    );

    // A node an edge names can't be deleted or re-keyed; its other columns change freely.
    let p1 = uid_of(&w.pages(), &people, 1);
    let err = g.delete_node(&mut w, &people, p1).unwrap_err();
    assert_eq!(code(err), Code::ForeignKeyViolation);
    let err = g
        .update_node(&mut w, &people, p1, &person_row(40))
        .unwrap_err();
    assert_eq!(code(err), Code::ForeignKeyViolation);
    let mut renamed = person_row(1);
    renamed[1] = Some(Value::Text("renamed".into()));
    assert!(g.update_node(&mut w, &people, p1, &renamed).unwrap());
    // A node no edge names is deleted.
    let p5 = uid_of(&w.pages(), &people, 5);
    assert!(g.delete_node(&mut w, &people, p5).unwrap());
    // Once its edge is gone, so can node 1 be.
    assert!(g.delete_edge(&mut w, 0, a).unwrap());
    assert!(!g.delete_edge(&mut w, 0, a).unwrap());
    assert!(g.delete_node(&mut w, &people, p1).unwrap());
    w.commit().unwrap();

    let r = engine.begin_read();
    let p = r.pages().unwrap();
    assert_eq!(out_ids(&p, &g, &people, 0), vec![3]);
}

#[test]
fn a_graph_reopens_after_a_restart_and_a_rollback_leaves_no_trace() {
    let (engine, sink, people, edges, dir) = setup("reopen", 20);
    let mut w = engine.begin_write().unwrap();
    let g = Graph::create(&mut w, vec![spec(&people, &edges)], 12).unwrap();
    for i in 0..19 {
        g.insert_edge(&mut w, 0, &edge_row(i, i, i + 1)).unwrap();
    }
    w.commit().unwrap();
    let mut w = engine.begin_write().unwrap();
    g.insert_edge(&mut w, 0, &edge_row(100, 0, 5)).unwrap();
    w.rollback().unwrap();
    let ids = g.edges()[0].ids();
    let (pid, eid) = (people.id(), edges.id());
    drop(g);
    drop(engine);

    let engine = open(&dir, sink);
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    let people = Table::open(&p, pid, person(), vec![]).unwrap();
    let edges = Table::open(&p, eid, knows(), vec![]).unwrap();
    let g = Graph::open(&p, vec![(spec(&people, &edges), ids)]).unwrap();
    for i in 0..19 {
        assert_eq!(out_ids(&p, &g, &people, i), vec![i + 1], "person {i}");
    }
    assert!(out_ids(&p, &g, &people, 19).is_empty());
}

#[test]
fn the_scheduler_rebuilds_a_region_whose_delta_has_grown() {
    let (engine, sink, people, edges, _) = setup("rebuild", 200);
    let mut w = engine.begin_write().unwrap();
    let g = Graph::create(&mut w, vec![spec(&people, &edges)], 12).unwrap();
    w.commit().unwrap();
    let s = Scheduler::new(
        engine.clone(),
        Arc::new(Forecaster::new(ForecastOptions::default())),
        None,
        ScheduleOptions {
            cpu_share: 1.0,
            burst: std::time::Duration::from_secs(10),
            ..ScheduleOptions::default()
        },
    );
    s.add_adjacency(g.edges()[0].adjacency(Direction::Out));
    s.add_adjacency(g.edges()[0].adjacency(Direction::In));

    // 63 edges: under the floor of 64, so nothing is due.
    let mut w = engine.begin_write().unwrap();
    for i in 0..63 {
        g.insert_edge(&mut w, 0, &edge_row(i, i % 50, (i * 7) % 200))
            .unwrap();
    }
    w.commit().unwrap();
    assert!(
        s.plan()
            .unwrap()
            .iter()
            .all(|j| j.kind != JobKind::RebuildCsr)
    );
    let mut w = engine.begin_write().unwrap();
    g.insert_edge(&mut w, 0, &edge_row(63, 1, 199)).unwrap();
    w.commit().unwrap();
    let due: Vec<_> = s
        .plan()
        .unwrap()
        .into_iter()
        .filter(|j| j.kind == JobKind::RebuildCsr)
        .collect();
    assert_eq!(due.len(), 2, "one region in each direction");

    let before: Vec<Vec<i64>> = {
        let r = engine.begin_read();
        let p = r.pages().unwrap();
        (0..200).map(|i| out_ids(&p, &g, &people, i)).collect()
    };
    for j in &due {
        assert!(s.run(j).unwrap().changed);
    }
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    for d in [Direction::Out, Direction::In] {
        assert_eq!(g.edges()[0].adjacency(d).delta_len(&p).unwrap(), 0);
    }
    let after: Vec<Vec<i64>> = (0..200).map(|i| out_ids(&p, &g, &people, i)).collect();
    assert_eq!(before, after);
    let rebuilt: Vec<_> = sink
        .events()
        .into_iter()
        .filter_map(|e| match e {
            Event::CsrRebuilt {
                direction,
                delta_merged,
                ..
            } => Some((direction, delta_merged)),
            _ => None,
        })
        .collect();
    assert_eq!(rebuilt, vec![("out", 64), ("in", 64)]);
    assert!(
        s.journal()
            .entries()
            .iter()
            .any(|e| e.reason == "csr-delta")
    );

    // Past the floor, a region needs 1/8 of its neighbours: 64 more over 64 held is due, 7 more is not.
    drop(r);
    let mut w = engine.begin_write().unwrap();
    for i in 64..71 {
        g.insert_edge(&mut w, 0, &edge_row(i, 2, 3)).unwrap();
    }
    w.commit().unwrap();
    assert!(
        s.plan()
            .unwrap()
            .iter()
            .all(|j| j.kind != JobKind::RebuildCsr)
    );
}

#[test]
fn random_edge_writes_match_a_model() {
    let (engine, _, people, edges, _) = setup("model", 40);
    let mut w = engine.begin_write().unwrap();
    let g = Graph::create(&mut w, vec![spec(&people, &edges)], 12).unwrap();
    w.commit().unwrap();
    // The model: edge ID → (src, dst).
    let mut model: BTreeMap<i64, (i64, i64, u64)> = BTreeMap::new();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut id = 0;
    for round in 0..30 {
        let mut w = engine.begin_write().unwrap();
        let mut trial = model.clone();
        for _ in 0..40 {
            match next(3) {
                0 | 1 => {
                    let (s, d) = (next(40) as i64, next(40) as i64);
                    let uid = g.insert_edge(&mut w, 0, &edge_row(id, s, d)).unwrap();
                    trial.insert(id, (s, d, uid));
                    id += 1;
                }
                _ => {
                    if let Some((&k, &(_, _, uid))) =
                        trial.iter().nth(next(trial.len().max(1) as u64) as usize)
                    {
                        if next(2) == 0 {
                            assert!(g.delete_edge(&mut w, 0, uid).unwrap());
                            trial.remove(&k);
                        } else {
                            let d = next(40) as i64;
                            let s = trial[&k].0;
                            assert!(g.update_edge(&mut w, 0, uid, &edge_row(k, s, d)).unwrap());
                            trial.insert(k, (s, d, uid));
                        }
                    }
                }
            }
        }
        if round % 4 == 3 {
            w.rollback().unwrap();
        } else {
            if round % 5 == 4 {
                g.rebuild(&mut w, 0).unwrap();
            }
            w.commit().unwrap();
            model = trial;
        }
        let r = engine.begin_read();
        let p = r.pages().unwrap();
        for person in 0..40 {
            let mut want: Vec<i64> = model
                .values()
                .filter(|v| v.0 == person)
                .map(|v| v.1)
                .collect();
            want.sort();
            assert_eq!(
                out_ids(&p, &g, &people, person),
                want,
                "round {round}, person {person}"
            );
            let into: BTreeSet<u64> = g
                .expand(&p, 0, Direction::In, uid_of(&p, &people, person))
                .unwrap()
                .into_iter()
                .map(|n| n.edge)
                .collect();
            let want_in: BTreeSet<u64> = model
                .values()
                .filter(|v| v.1 == person)
                .map(|v| v.2)
                .collect();
            assert_eq!(into, want_in, "round {round}, into person {person}");
        }
    }
}

#[test]
fn dropping_a_graph_frees_its_indexes_and_keeps_the_tables() {
    let (engine, _, people, edges, _) = setup("drop", 10);
    let mut w = engine.begin_write().unwrap();
    let g = Graph::create(&mut w, vec![spec(&people, &edges)], 12).unwrap();
    for i in 0..9 {
        g.insert_edge(&mut w, 0, &edge_row(i, i, i + 1)).unwrap();
    }
    g.rebuild(&mut w, 0).unwrap();
    w.commit().unwrap();
    let ids = g.edges()[0].ids();
    let mut w = engine.begin_write().unwrap();
    assert!(g.drop(&mut w).unwrap() >= 4);
    w.commit().unwrap();
    let r = engine.begin_read();
    let p = r.pages().unwrap();
    for id in [
        ids.out_directory,
        ids.out_delta,
        ids.in_directory,
        ids.in_delta,
    ] {
        assert!(
            crossdb_access::ObjectDirectory::get(&p, id)
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(
        edges
            .scan(
                &p,
                std::ops::Bound::Unbounded,
                std::ops::Bound::Unbounded,
                crossdb_table::Direction::Forward
            )
            .unwrap()
            .count(),
        9
    );
    // With the graph gone, nodes are deleted freely.
    drop(r);
    let mut w = engine.begin_write().unwrap();
    let u = uid_of(&w.pages(), &people, 1);
    assert!(people.delete(&mut w, u).unwrap());
    w.commit().unwrap();
}
