//! `crossdb-graph-demo [--work <dir>] [--scene <1-4>] | shell`: the DB 18 visual demo of graphs, key-value and
//! wide-column tables (JAM-745, decision 272). Four scenes, then, for trying it by hand, a CrossQL shell.
//!
//! 1. **MATCH, FOLLOW and REACH.** A property graph over two tables, `depot` and `lane` (DB 18 decision 234), queried
//!    with CrossQL's graph steps (JAM-1057 decisions 24 and 25 replaced GQL's `MATCH` and SQL/PGQ's path patterns):
//!    one hop, bounded repetition, the repetition rules REPEATS ALLOWED, NO REPEATED EDGES and NO REPEATED NODES,
//!    and SHORTEST PATH, run on DB 18's path search (decisions 240 to 249). Each path count is checked against the
//!    paths enumerated here, in the demo, from the same edge list.
//! 2. **The CSR adjacency index on disk.** On a real data directory under `<dir>`, a graph over `person` and `knows`
//!    packs each edge table's adjacency in `CSR` pages, one index per direction (decisions 49 and 237 to 239). A new
//!    edge is visible at once through the index's delta; the engine is dropped without closing (a crash) and
//!    reopened, and the edge is still there; a rebuild then merges the delta into new `CSR` pages.
//! 3. **Key-value tables.** `WITH (MODEL = KEY_VALUE)` (decision 236): point reads, writes and deletes by key and a
//!    key-range scan, each with its plan, and a read by a value column refused under `SCAN POLICY FORBID`.
//! 4. **Wide-column tables.** `WITH (MODEL = WIDE_COLUMN, MAX_VERSIONS = 3)` (decisions 257 to 268): each (row key,
//!    qualifier) keeps its newest three cells as more are written, and `|> VERSIONS n` reads the newest `n`.
//!
//! `shell` starts with scenes 1, 3 and 4's tables and graph in place (`SCAN POLICY ALLOW`); `\help` lists its
//! commands.
#![forbid(unsafe_code)]

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use crossdb_access::Pages;
use crossdb_demo_shell::{Db, Outcome, Shell, on_big_stack, plan_lines, table};
use crossdb_io::{Mode, Storage, StorageOptions};
use crossdb_page::csr::Direction;
use crossdb_sys::events::NoopSink;
use crossdb_table::{ColumnDef, EdgeSpec, Endpoint, Graph, KeyPart, Table, TableDef, TableStore};
use crossdb_txn::{Engine, EngineOptions};
use crossdb_types::ty::Type;
use crossdb_types::value::Value;
use crossdb_wal::WalOptions;
use crossdb_wal::format::MIN_SEGMENT_SIZE;

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

const USAGE: &str = "usage: crossdb-graph-demo [--work <dir>] [--scene <1-4>] | shell";

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    on_big_stack(move || run(args))
}

fn run(args: Vec<String>) -> ExitCode {
    let mut work = PathBuf::from("graph-demo");
    let mut scene: Option<u32> = None;
    let mut shell = false;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--work" => match it.next() {
                Some(d) => work = PathBuf::from(d),
                None => return usage(),
            },
            "--scene" => match it.next().and_then(|n| n.parse().ok()) {
                Some(n @ 1..=4) => scene = Some(n),
                _ => return usage(),
            },
            "shell" => shell = true,
            _ => return usage(),
        }
    }
    let result = if shell {
        run_shell(&work)
    } else {
        demo(&work, scene)
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("crossdb-graph-demo: {e}");
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn heading(s: &str) {
    println!();
    println!("{BOLD}{CYAN}{s}{RESET}");
}

fn note(s: &str) {
    println!("{DIM}{s}{RESET}");
}

fn check(ok: bool, what: &str) -> bool {
    if ok {
        println!("   {GREEN}OK{RESET}   {what}");
    } else {
        println!("   {RED}FAIL{RESET} {what}");
    }
    ok
}

fn demo(work: &Path, scene: Option<u32>) -> Result<bool> {
    let _ = std::fs::remove_dir_all(work);
    std::fs::create_dir_all(work)?;
    println!("{BOLD}CrossDB DB 18: graphs, key-value and wide-column tables{RESET}");
    let wanted = |n: u32| scene.is_none_or(|s| s == n);
    let mut db = Db::new(work.join("spill"), 2);
    db.run("SET SESSION SCAN POLICY ALLOW")?;
    let mut ok = true;
    if wanted(1) {
        ok &= scene_match(&mut db)?;
    }
    if wanted(2) {
        ok &= scene_csr(&work.join("data"))?;
    }
    if wanted(3) {
        ok &= scene_kv(&mut db)?;
    }
    if wanted(4) {
        ok &= scene_wide(&mut db)?;
    }
    println!();
    if ok {
        let what = if scene.is_some() {
            "The scene behaved as it should."
        } else {
            "All four scenes behaved as they should."
        };
        println!("{GREEN}{BOLD}{what}{RESET}");
    } else {
        println!("{RED}{BOLD}A scene did not behave as it should.{RESET}");
    }
    let _ = std::fs::remove_dir_all(work);
    Ok(ok)
}

/// Prints a statement, its rows and its plan.
fn show(db: &mut Db, title: &str, sql: &str, plan: bool) -> Result<Outcome> {
    println!("{BOLD}{title}{RESET}");
    println!("{DIM}{sql}{RESET}");
    let o = db.run(sql)?;
    if !o.names.is_empty() {
        print!("{}", table(&o.names, &o.rows, 10));
    } else if let Some(n) = o.affected {
        println!("{n} rows changed");
    }
    if plan {
        for l in plan_lines(&o.plan) {
            println!("  {DIM}{l}{RESET}");
        }
    }
    Ok(o)
}

fn single(o: &Outcome) -> String {
    o.rows
        .first()
        .and_then(|r| r.first())
        .cloned()
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------------------------
// Scene 1: MATCH, FOLLOW and REACH.

/// The depots.
const DEPOTS: [(&str, i64); 6] = [
    ("ATL", 40),
    ("BOS", 25),
    ("CHI", 60),
    ("DEN", 30),
    ("ELP", 15),
    ("FTW", 35),
];

/// The lanes: id, from, to, hours. Two cycles (ATL-BOS-CHI-ATL and CHI-DEN-CHI) and a self-loop at FTW.
const LANES: [(i64, &str, &str, i64); 9] = [
    (1, "ATL", "BOS", 6),
    (2, "BOS", "CHI", 9),
    (3, "CHI", "ATL", 8),
    (4, "CHI", "DEN", 11),
    (5, "DEN", "CHI", 11),
    (6, "DEN", "ELP", 7),
    (7, "ATL", "FTW", 10),
    (8, "FTW", "ELP", 9),
    (9, "FTW", "FTW", 1),
];

const GRAPH: &[&str] = &[
    "CREATE TABLE depot (code TEXT PRIMARY KEY, docks BIGINT NOT NULL)",
    "CREATE TABLE lane (id BIGINT PRIMARY KEY, src TEXT NOT NULL REFERENCES depot (code), \
     dst TEXT NOT NULL REFERENCES depot (code), hours BIGINT NOT NULL)",
    "CREATE INDEX lane_src ON lane (src)",
    "CREATE INDEX lane_dst ON lane (dst)",
    "CREATE PROPERTY GRAPH freight \
     NODE TABLES (depot KEY (code) LABEL Depot PROPERTIES (code, docks)) \
     EDGE TABLES (lane KEY (id) SOURCE KEY (src) REFERENCES depot (code) \
     DESTINATION KEY (dst) REFERENCES depot (code) LABEL LANE PROPERTIES (id, hours))",
];

fn load_graph(db: &mut Db) -> Result<()> {
    db.run_all(GRAPH)?;
    let depots: Vec<String> = DEPOTS
        .iter()
        .map(|(c, d)| format!("('{c}', {d})"))
        .collect();
    db.run(&format!(
        "VALUES {} |> INSERT INTO depot",
        depots.join(", ")
    ))?;
    let lanes: Vec<String> = LANES
        .iter()
        .map(|(i, s, d, h)| format!("({i}, '{s}', '{d}', {h})"))
        .collect();
    db.run(&format!("VALUES {} |> INSERT INTO lane", lanes.join(", ")))?;
    Ok(())
}

/// REACH's repetition rules (wiki CrossDB-CrossQL-Reference, "Path patterns"), as this demo enumerates them: a path
/// is its lane ids.
#[derive(Clone, Copy)]
enum Mode2 {
    /// REPEATS ALLOWED.
    Walk,
    /// NO REPEATED EDGES.
    Trail,
    /// NO REPEATED NODES, the start node included.
    Acyclic,
}

/// The paths of 1 to `max` lanes that start at `from`, kept by `mode`: REPEATS ALLOWED keeps all, NO REPEATED EDGES
/// those with no lane twice, NO REPEATED NODES those with no depot twice.
fn paths(from: &str, max: usize, mode: Mode2) -> usize {
    fn walk(
        at: &str,
        lanes: &mut Vec<usize>,
        nodes: &mut Vec<String>,
        max: usize,
        mode: Mode2,
    ) -> usize {
        let mut n = 0;
        for (i, (_, s, d, _)) in LANES.iter().enumerate() {
            if *s != at || lanes.len() == max {
                continue;
            }
            let keep = match mode {
                Mode2::Walk => true,
                Mode2::Trail => !lanes.contains(&i),
                Mode2::Acyclic => !nodes.iter().any(|x| x == d),
            };
            if !keep {
                continue;
            }
            lanes.push(i);
            nodes.push((*d).to_owned());
            n += 1 + walk(d, lanes, nodes, max, mode);
            lanes.pop();
            nodes.pop();
        }
        n
    }
    walk(from, &mut Vec::new(), &mut vec![from.to_owned()], max, mode)
}

fn scene_match(db: &mut Db) -> Result<bool> {
    heading("1. MATCH, FOLLOW and REACH over a property graph on tables");
    load_graph(db)?;
    note(
        "depot(code, docks) and lane(id, src, dst, hours) are the graph freight; lanes are directed.",
    );
    let mut ok = true;
    let o = show(
        db,
        "MATCH and FOLLOW: the lanes out of ATL",
        "MATCH ON freight NODE a IS Depot WHERE a.code = 'ATL' |> FOLLOW OUT LANE AS l TO b \
         |> SELECT b.code AS depot, l.hours AS hours |> ORDER BY depot",
        true,
    )?;
    ok &= check(
        o.rows
            == vec![
                vec!["BOS".to_owned(), "6".to_owned()],
                vec!["FTW".to_owned(), "10".to_owned()],
            ],
        "ATL's two lanes, expanded through the lane table's adjacency",
    );
    let o = show(
        db,
        "REACH with bounds: depots ELP can be reached from in 1 to 3 lanes",
        "MATCH ON freight NODE a |> REACH OUT LANE 1 TO 3 TIMES TO b WHERE b.code = 'ELP' \
         |> SELECT a.code AS start |> DISTINCT |> ORDER BY start",
        false,
    )?;
    let want: Vec<Vec<String>> = ["ATL", "BOS", "CHI", "DEN", "FTW"]
        .iter()
        .map(|s| vec![(*s).to_owned()])
        .collect();
    ok &= check(
        o.rows == want,
        "ATL, BOS, CHI, DEN and FTW reach ELP in 3 lanes or fewer",
    );
    println!();
    println!("{BOLD}Repetition rules: the paths out of ATL{RESET}");
    let modes = [
        (
            "REPEATS ALLOWED",
            "1 TO 4",
            4,
            Mode2::Walk,
            "REPEATS ALLOWED, 1 to 4 lanes",
        ),
        (
            "NO REPEATED EDGES",
            "1 TO 4",
            4,
            Mode2::Trail,
            "NO REPEATED EDGES, 1 to 4 lanes",
        ),
        (
            "NO REPEATED EDGES",
            "1 OR MORE",
            LANES.len(),
            Mode2::Trail,
            "NO REPEATED EDGES, any length",
        ),
        (
            "NO REPEATED NODES",
            "1 OR MORE",
            LANES.len(),
            Mode2::Acyclic,
            "NO REPEATED NODES, any length",
        ),
    ];
    for (mode, bounds, max, m, what) in modes {
        let sql = format!(
            "MATCH ON freight NODE a WHERE a.code = 'ATL' \
             |> REACH {mode} OUT LANE {bounds} TIMES TO b |> AGGREGATE count(*) AS n"
        );
        let n = single(&db.run(&sql)?);
        let want = paths("ATL", max, m);
        println!("{DIM}{sql}{RESET}");
        ok &= check(
            n == want.to_string(),
            &format!("{n:>3} paths: {what}, as enumerated here from the lane list"),
        );
    }
    let o = show(
        db,
        "SHORTEST PATH: the fewest lanes from ATL to each depot",
        "MATCH ON freight NODE a WHERE a.code = 'ATL' \
         |> REACH SHORTEST PATH REPEATS ALLOWED OUT LANE 1 OR MORE TIMES TO b AS p \
         |> SELECT b.code AS depot, PATH_LENGTH(p) AS lanes |> ORDER BY depot",
        false,
    )?;
    let lanes: Vec<(String, String)> = o
        .rows
        .iter()
        .map(|r| (r[0].clone(), r[1].clone()))
        .collect();
    ok &= check(
        lanes.contains(&("ELP".into(), "2".into()))
            && lanes.contains(&("DEN".into(), "3".into()))
            && lanes.contains(&("ATL".into(), "3".into())),
        "ELP in 2 lanes (through FTW), DEN in 3, and back to ATL in 3",
    );
    Ok(ok)
}

// ---------------------------------------------------------------------------------------------------------------
// Scene 2: the CSR adjacency index on a real data directory.

const PEOPLE: i64 = 200;

fn open(dir: &Path) -> Result<Engine> {
    std::fs::create_dir_all(dir)?;
    let storage = Storage::open(dir, StorageOptions::new(Mode::Embedded), Arc::new(NoopSink))?;
    let options = EngineOptions {
        wal: WalOptions {
            segment_size: MIN_SEGMENT_SIZE * 4,
            ..WalOptions::default()
        },
        ..EngineOptions::default()
    };
    Ok(Engine::open(storage, None, options)?)
}

fn person_def() -> TableDef {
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

fn knows_def() -> TableDef {
    TableDef {
        columns: vec![
            ColumnDef::new("id", Type::Int64),
            ColumnDef::new("src", Type::Int64),
            ColumnDef::new("dst", Type::Int64),
        ],
        primary_key: vec![KeyPart::asc(0)],
        schema_version: 1,
        node_class: 12,
    }
}

fn int(v: i64) -> Option<Value> {
    Some(Value::Int64(v))
}

fn spec(people: &Table, knows: &Table) -> EdgeSpec {
    EdgeSpec {
        edge: knows.clone(),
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

/// Person `id`'s out neighbours, as person ids, read through the graph's adjacency.
fn out_of<P: Pages>(p: &P, g: &Graph, people: &Table, id: i64) -> Result<Vec<i64>> {
    let uid = people
        .get_by_key(p, &[int(id)])?
        .ok_or("no such person")?
        .uid;
    let mut v: Vec<i64> = g
        .expand_rows(p, 0, Direction::Out, uid)?
        .into_iter()
        .filter_map(|(_, node)| match node.values[0] {
            Some(Value::Int64(x)) => Some(x),
            _ => None,
        })
        .collect();
    v.sort_unstable();
    Ok(v)
}

fn scene_csr(dir: &Path) -> Result<bool> {
    heading("2. The CSR adjacency index on disk: delta, crash, rebuild");
    note(&format!(
        "person(id, name) and knows(id, src, dst): {PEOPLE} people, each knowing two others, on a data directory."
    ));
    let mut ok = true;
    let (pid, kid, ids) = {
        let engine = open(dir)?;
        let mut w = engine.begin_write()?;
        let people = Table::create(&mut w, person_def(), vec![])?;
        let knows = Table::create(&mut w, knows_def(), vec![])?;
        for id in 0..PEOPLE {
            people.insert(&mut w, &[int(id), Some(Value::Text(format!("p{id}")))])?;
        }
        for id in 0..PEOPLE {
            knows.insert(&mut w, &[int(2 * id), int(id), int((id + 1) % PEOPLE)])?;
            knows.insert(
                &mut w,
                &[int(2 * id + 1), int(id), int((id * 7 + 3) % PEOPLE)],
            )?;
        }
        // Creating the graph packs the existing edges into CSR pages, one index per direction.
        let g = Graph::create(&mut w, vec![spec(&people, &knows)], 12)?;
        w.commit()?;
        let r = engine.begin_read();
        let p = r.pages()?;
        let e = &g.edges()[0];
        let (out_pages, in_pages) = (
            e.adjacency(Direction::Out).pages(&p)?.len(),
            e.adjacency(Direction::In).pages(&p)?.len(),
        );
        println!(
            "graph created over {} edges: {out_pages} out and {in_pages} in CSR pages; deltas {} and {}",
            2 * PEOPLE,
            e.adjacency(Direction::Out).delta_len(&p)?,
            e.adjacency(Direction::In).delta_len(&p)?
        );
        let before = out_of(&p, &g, &people, 5)?;
        println!("person 5 knows {before:?}");
        ok &= check(
            before == vec![6, 38],
            "person 5's two edges, read from the CSR pages",
        );
        drop(r);
        let mut w = engine.begin_write()?;
        g.insert_edge(&mut w, 0, &[int(10_000), int(5), int(150)])?;
        w.commit()?;
        let r = engine.begin_read();
        let p = r.pages()?;
        let now = out_of(&p, &g, &people, 5)?;
        println!(
            "after INSERT knows (10000, 5, 150): person 5 knows {now:?}; deltas {} and {}",
            e.adjacency(Direction::Out).delta_len(&p)?,
            e.adjacency(Direction::In).delta_len(&p)?
        );
        ok &= check(
            now == vec![6, 38, 150]
                && e.adjacency(Direction::Out).delta_len(&p)? == 1
                && e.adjacency(Direction::In).delta_len(&p)? == 1,
            "the new edge is visible at once, through one delta entry in each direction",
        );
        note("The engine is dropped without closing: a crash.");
        (people.id(), knows.id(), e.ids())
    };
    let engine = open(dir)?;
    let (people, g) = {
        let r = engine.begin_read();
        let p = r.pages()?;
        let people = Table::open(&p, pid, person_def(), vec![])?;
        let knows = Table::open(&p, kid, knows_def(), vec![])?;
        let g = Graph::open(&p, vec![(spec(&people, &knows), ids)])?;
        let after = out_of(&p, &g, &people, 5)?;
        ok &= check(
            after == vec![6, 38, 150],
            "reopened: recovery replayed the log, and the edge is still there",
        );
        (people, g)
    };
    let mut w = engine.begin_write()?;
    let [out, inn] = g.rebuild(&mut w, 0)?;
    w.commit()?;
    println!(
        "rebuild: out merged {} delta entries into {} new pages ({} neighbours); in merged {} into {} pages",
        out.delta_merged, out.pages_written, out.neighbours, inn.delta_merged, inn.pages_written
    );
    let r = engine.begin_read();
    let p = r.pages()?;
    let e = &g.edges()[0];
    ok &= check(
        out.delta_merged == 1
            && out.neighbours == 2 * PEOPLE as u64 + 1
            && e.adjacency(Direction::Out).delta_len(&p)? == 0
            && e.adjacency(Direction::In).delta_len(&p)? == 0
            && out_of(&p, &g, &people, 5)? == vec![6, 38, 150],
        "after the rebuild the deltas are empty and the CSR pages hold all 401 edges",
    );
    Ok(ok)
}

// ---------------------------------------------------------------------------------------------------------------
// Scene 3: key-value tables.

const KV: &str = "CREATE TABLE sessions (id TEXT PRIMARY KEY, state TEXT NOT NULL, hits BIGINT) WITH (MODEL = KEY_VALUE)";

fn load_kv(db: &mut Db) -> Result<()> {
    db.run(KV)?;
    let rows: Vec<String> = (1..=20)
        .map(|n| {
            format!(
                "('s{n:02}', '{}', {n})",
                if n % 4 == 0 { "closed" } else { "open" }
            )
        })
        .collect();
    db.run(&format!(
        "VALUES {} |> INSERT INTO sessions",
        rows.join(", ")
    ))?;
    Ok(())
}

fn access(o: &Outcome) -> String {
    o.reads()
        .next()
        .and_then(|r| r.access.clone())
        .unwrap_or_default()
}

fn scene_kv(db: &mut Db) -> Result<bool> {
    heading("3. Key-value tables");
    db.run("SET SESSION SCAN POLICY FORBID")?;
    note(KV);
    load_kv(db)?;
    note("20 sessions, s01 to s20. SCAN POLICY FORBID: every read goes through the key.");
    let mut ok = true;
    let o = show(
        db,
        "A get by key",
        "FROM sessions |> WHERE id = 's07' |> SELECT state, hits",
        true,
    )?;
    ok &= check(
        o.rows == vec![vec!["open".to_owned(), "7".to_owned()]] && access(&o) == "index-seek",
        "a primary-key seek",
    );
    let o = show(
        db,
        "A put: an UPDATE by key",
        "FROM sessions |> WHERE id = 's07' |> UPDATE SET hits = hits + 100, state = 'closed'",
        true,
    )?;
    ok &= check(o.affected == Some(1), "one row changed, found by its key");
    let o = show(
        db,
        "A delete by key",
        "FROM sessions |> WHERE id = 's08' |> DELETE",
        false,
    )?;
    ok &= check(o.affected == Some(1), "one row deleted");
    let o = show(
        db,
        "A key-range scan",
        "FROM sessions |> WHERE id >= 's05' AND id < 's10' |> SELECT id, state, hits |> ORDER BY id",
        true,
    )?;
    ok &= check(
        o.rows.len() == 4
            && o.rows[2] == vec!["s07".to_owned(), "closed".to_owned(), "107".to_owned()]
            && access(&o) == "index-range",
        "s05, s06, s07 and s09: s08 is gone and s07 holds the update, read by a primary-key range",
    );
    let q = "FROM sessions |> WHERE state = 'open' |> SELECT id";
    println!("{DIM}{q}{RESET}");
    match db.run(q) {
        Err(e) => {
            println!("{e}");
            ok &= check(
                e.code == "CQ-PLAN-0001",
                "a read by a value column is a refused full scan: a key-value table is read by key",
            );
        }
        Ok(_) => ok &= check(false, "the read by value is refused"),
    }
    db.run("SET SESSION SCAN POLICY ALLOW")?;
    Ok(ok)
}

// ---------------------------------------------------------------------------------------------------------------
// Scene 4: wide-column tables.

const WIDE: &str = "CREATE TABLE metrics (host TEXT, metric TEXT, taken TIMESTAMP, reading BIGINT, \
                    PRIMARY KEY (host, metric, taken DESC)) WITH (MODEL = WIDE_COLUMN, MAX_VERSIONS = 3)";

/// Writes readings `from..to` minutes of each (host, metric).
fn readings(db: &mut Db, from: i64, to: i64) -> Result<u64> {
    let mut values = Vec::new();
    for (host, metric) in [("h1", "cpu"), ("h1", "mem"), ("h2", "cpu")] {
        for minute in from..to {
            values.push(format!(
                "('{host}', '{metric}', TIMESTAMP '2026-12-15 10:{minute:02}:00', {})",
                minute * 10
            ));
        }
    }
    Ok(db
        .run(&format!(
            "VALUES {} |> INSERT INTO metrics",
            values.join(", ")
        ))?
        .affected
        .unwrap_or(0))
}

fn count(db: &mut Db) -> Result<String> {
    Ok(single(&db.run("FROM metrics |> AGGREGATE count(*) AS n")?))
}

fn scene_wide(db: &mut Db) -> Result<bool> {
    heading("4. Wide-column tables: MAX_VERSIONS and VERSIONS n");
    note(WIDE);
    db.run(WIDE)?;
    let mut ok = true;
    let n = readings(db, 0, 2)?;
    println!(
        "{n} cells written: minutes 0 and 1 for h1/cpu, h1/mem and h2/cpu; the table holds {}",
        count(db)?
    );
    let n = readings(db, 2, 6)?;
    let total = count(db)?;
    println!("{n} more cells written: minutes 2 to 5; the table holds {total}");
    ok &= check(
        total == "9",
        "MAX_VERSIONS = 3: each (row key, qualifier) keeps its newest 3 cells, the older ones are deleted on insert",
    );
    let o = show(
        db,
        "VERSIONS 1: the newest cell of each",
        "FROM metrics |> VERSIONS 1 |> SELECT host, metric, taken, reading |> ORDER BY host, metric",
        false,
    )?;
    ok &= check(
        o.rows.len() == 3 && o.rows.iter().all(|r| r[3] == "50"),
        "one cell per (host, metric), each minute 5's",
    );
    let o = show(
        db,
        "VERSIONS 2 for one row key, read through the primary key",
        "FROM metrics |> WHERE host = 'h1' |> VERSIONS 2 |> SELECT metric, reading |> ORDER BY metric, reading",
        true,
    )?;
    ok &= check(
        o.rows
            == vec![
                vec!["cpu".to_owned(), "40".to_owned()],
                vec!["cpu".to_owned(), "50".to_owned()],
                vec!["mem".to_owned(), "40".to_owned()],
                vec!["mem".to_owned(), "50".to_owned()],
            ]
            && access(&o).starts_with("index-"),
        "the two newest cells of h1's cpu and mem, from a primary-key read",
    );
    Ok(ok)
}

// ---------------------------------------------------------------------------------------------------------------
// The shell.

const SHELL_HELP: &str =
    "Tables: depot and lane, the property graph freight over them; sessions (KEY_VALUE);
metrics (WIDE_COLUMN, MAX_VERSIONS = 3). The session starts with SCAN POLICY ALLOW.
Try: MATCH ON freight NODE a WHERE a.code = 'ATL' |> REACH NO REPEATED EDGES OUT LANE 1 OR MORE TIMES TO b |> SELECT b.code;
     FROM metrics |> VERSIONS 1;";

fn run_shell(work: &Path) -> Result<bool> {
    std::fs::create_dir_all(work)?;
    let mut db = Db::new(work.join("spill"), 2);
    db.run("SET SESSION SCAN POLICY ALLOW")?;
    load_graph(&mut db)?;
    load_kv(&mut db)?;
    db.run(WIDE)?;
    readings(&mut db, 0, 6)?;
    let mut shell = Shell::new(db, "graph");
    shell.help = SHELL_HELP.to_owned();
    let tty = std::io::stdin().is_terminal();
    println!("{BOLD}CrossDB DB 18 graph, key-value and wide-column shell{RESET}");
    println!("{}", shell.help_text());
    shell.run(std::io::stdin().lock(), &mut std::io::stdout(), !tty)?;
    let _ = std::fs::remove_dir_all(work);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_enumerated_path_modes_follow_their_definitions() {
        // From FTW: the loop 9, then ELP. REPEATS ALLOWED, up to 2 lanes: 9, 8, 9-9, 9-8.
        assert_eq!(paths("FTW", 2, Mode2::Walk), 4);
        // NO REPEATED EDGES can't take the loop twice: 9, 8, 9-8.
        assert_eq!(paths("FTW", 9, Mode2::Trail), 3);
        // NO REPEATED NODES can't revisit FTW at all: 8.
        assert_eq!(paths("FTW", 9, Mode2::Acyclic), 1);
    }
}
