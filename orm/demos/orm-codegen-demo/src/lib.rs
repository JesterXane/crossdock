//! The ORM 5 visual demo (JAM-962 decision 14): Rust generated from a schema file (wiki ORM-Rust-Output).
//!
//! ```text
//! cd orm && cargo run -q -p orm-codegen-demo -- [all|generate|dirty|views|queries|modules]
//! cd orm && cargo run -q -p orm-codegen-demo -- generate <file.cxs>
//! ```
//!
//! - `generate` shows a schema's table and declared queries, then the Rust generated from them;
//! - `dirty` loads entities through a generated query function and shows the dirty bits: a change, its original, a
//!   revert;
//! - `views` reads a view query's rows straight from batches: a NULL, a string longer than a view's 12 inline bytes,
//!   and a selection vector that skips a row;
//! - `queries` shows the typed query functions' calls, a data change's row count and a batch of the wrong shape
//!   refused;
//! - `modules` generates PIM's and Messaging's schema files; the demo itself is compiled with that code;
//! - `generate <file>` prints the Rust for any `.cxs` file and exits 0, or prints the located error and exits 1 (2 if
//!   the file can't be read).
//!
//! The demo exits 0 only if every scene did what it expects, so the recording's exit code proves it. The `scenes`
//! test runs every scene, so CI runs the demo.

#![forbid(unsafe_code)]

use std::ops::ControlFlow;

use orm_runtime::mem::{MemBatch, MemExecutor};
use orm_runtime::types::{Date, Uuid, Value};
use orm_runtime::{Kind, QueryError, RowKind};

/// The code generated from the golden `queries-pipe.cxs` (schema `pim`).
pub mod pim {
    include!(concat!(env!("OUT_DIR"), "/queries-pipe.rs"));
}

/// The code generated from PIM's schema file.
pub mod pim_module {
    include!(concat!(env!("OUT_DIR"), "/pim.rs"));
}

/// The code generated from Messaging's schema file.
pub mod messaging_module {
    include!(concat!(env!("OUT_DIR"), "/messaging.rs"));
}

pub const SCENES: [&str; 5] = ["generate", "dirty", "views", "queries", "modules"];

const QUERIES: &str =
    include_str!("../../../crates/orm-query/golden/orm-query/v1/queries-pipe.cxs");
const PIM: &str = include_str!("../../../../src/Modules/Crossdock.Pim/pim.cxs");
const MESSAGING: &str = include_str!("../../../../src/Modules/Crossdock.Messaging/messaging.cxs");

/// Generates the Rust for a schema text, on a thread with the stack CrossDB's parser needs.
pub fn generate(name: &str, src: &str) -> Result<String, String> {
    let (name, src) = (name.to_string(), src.as_bytes().to_vec());
    std::thread::Builder::new()
        .stack_size(orm_codegen::STACK)
        .spawn(move || orm_codegen::generate_source(&src).map_err(|r| r.located(&name)))
        .expect("a thread")
        .join()
        .unwrap_or_else(|_| Err("the generator panicked".to_string()))
}

/// `generate <file>`: 0 if it generates, 1 if it is refused, 2 if it can't be read.
pub fn generate_file(path: &str) -> i32 {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{path}: {e}");
            return 2;
        }
    };
    match generate(path, &src) {
        Ok(code) => {
            print!("{code}");
            0
        }
        Err(e) => {
            println!("{e}");
            1
        }
    }
}

/// Runs one scene, prints it, and says whether it did what it expects.
pub fn scene(name: &str) -> bool {
    let ok = match name {
        "generate" => scene_generate(),
        "dirty" => scene_dirty(),
        "views" => scene_views(),
        "queries" => scene_queries(),
        "modules" => scene_modules(),
        _ => false,
    };
    println!("-> {}\n", if ok { "OK" } else { "UNEXPECTED" });
    ok
}

/// The lines of `code` from the first line starting with `start` to the next line that is exactly `end`.
fn excerpt(code: &str, start: &str, end: &str) -> String {
    let mut out = String::new();
    let mut on = false;
    for line in code.lines() {
        if !on && line.starts_with(start) {
            on = true;
        }
        if on {
            out.push_str(line);
            out.push('\n');
            if line == end {
                break;
            }
        }
    }
    out
}

fn scene_generate() -> bool {
    println!("== A table and two declared queries (orm-query's golden queries-pipe.cxs)\n");
    let table = excerpt(QUERIES, "/// A sellable item.", "}");
    let query = excerpt(QUERIES, "/// Items of one brand", "`");
    let names = excerpt(QUERIES, "/// An item's name and its brand's", "`");
    print!("{table}\n{query}\n{names}");
    let code = match generate("queries-pipe.cxs", QUERIES) {
        Ok(c) => c,
        Err(e) => {
            println!("{e}");
            return false;
        }
    };
    println!(
        "\n== The Rust orm-codegen generates from them (excerpts; build.rs writes it to OUT_DIR)\n"
    );
    let parts = [
        excerpt(&code, "/// A sellable item.", "}"),
        excerpt(&code, "    pub fn set_name(", "    }"),
        excerpt(&code, "    pub fn original_name(", "    }"),
        excerpt(&code, "impl<'b> NamesRow<'b> {", "    }"),
        excerpt(&code, "    /// Items of one brand", "    }"),
    ];
    for p in &parts {
        println!("{p}");
    }
    println!("    ... {} lines in all", code.lines().count());
    parts.iter().all(|p| !p.is_empty())
}

fn parse(kind: Kind, text: &str) -> Value {
    Value::parse(&kind.ty(), text).expect("a valid literal")
}

fn uuid(text: &str) -> Uuid {
    match parse(Kind::Uuid, text) {
        Value::Uuid(u) => u,
        _ => unreachable!(),
    }
}

fn date(text: &str) -> Date {
    match parse(Kind::Date, text) {
        Value::Date(d) => d,
        _ => unreachable!(),
    }
}

const BRAND: &str = "0190a1b2-0000-7000-8000-000000000001";

/// The batch an executor would return for `items_by_brand`.
fn item_batch() -> MemBatch {
    let mut b = MemBatch::new(pim::ItemView::KINDS);
    b.push(&[
        Some(parse(Kind::Uuid, "0190a1b2-0000-7000-8000-00000000000a")),
        Some(Value::Text("SKU-1".into())),
        Some(Value::Text("Bolt".into())),
        Some(parse(Kind::Uuid, BRAND)),
        None,
    ]);
    b
}

fn scene_dirty() -> bool {
    println!(
        "== Load items through the generated query function (an in-memory executor answers)\n"
    );
    let mut exec = MemExecutor::new();
    exec.answer(pim::queries::ITEMS_BY_BRAND, vec![item_batch()]);
    println!("let mut items = queries::items_by_brand(&mut exec, brand)?;");
    let mut items = match pim::queries::items_by_brand(&mut exec, uuid(BRAND)) {
        Ok(i) => i,
        Err(e) => {
            println!("{e}");
            return false;
        }
    };
    let item = &mut items[0];
    println!(
        "  -> {:?}, name {:?}, changed {:?}\n",
        item.state(),
        item.name(),
        item.changed().collect::<Vec<_>>()
    );
    println!("item.set_name(\"Hex bolt\".into());");
    item.set_name("Hex bolt".into());
    println!("item.set_discontinued_on(Some(2026-11-30));");
    item.set_discontinued_on(Some(date("2026-11-30")));
    let changed: Vec<_> = item.changed().collect();
    println!(
        "  -> changed {:?}; original_name {:?}; original_discontinued_on {:?}\n",
        changed,
        item.original_name(),
        item.original_discontinued_on()
    );
    println!("item.set_name(\"Bolt\".into());   // back to the loaded value");
    item.set_name("Bolt".into());
    let after: Vec<_> = item.changed().collect();
    println!(
        "  -> changed {:?}; original_name {:?}\n",
        after,
        item.original_name()
    );
    changed == [pim::ItemColumn::Name, pim::ItemColumn::DiscontinuedOn]
        && after == [pim::ItemColumn::DiscontinuedOn]
        && item.original_name().is_none()
}

fn scene_views() -> bool {
    println!("== A view query's rows, read in place from two batches\n");
    let mut first = MemBatch::new(pim::NamesRow::KINDS);
    first.push(&[
        Some(Value::Text("Bolt".into())),
        Some(Value::Text("Acme".into())),
    ]);
    let mut second = MemBatch::new(pim::NamesRow::KINDS);
    second
        .push(&[
            Some(Value::Text("a row the selection vector skips".into())),
            Some(Value::Text("-".into())),
        ])
        .push(&[
            Some(Value::Text("Stainless hex bolt, M8 × 40".into())),
            Some(Value::Text("Acme Fasteners International".into())),
        ])
        .select(&[1]);
    println!("batch 1: 1 row; batch 2: 2 rows, selection vector [1]");
    let mut exec = MemExecutor::new();
    exec.answer(pim::queries::NAMES, vec![first, second]);
    let rows = match pim::queries::names(&mut exec, "SKU-1", None) {
        Ok(r) => r,
        Err(e) => {
            println!("{e}");
            return false;
        }
    };
    println!(
        "let rows = queries::names(&mut exec, \"SKU-1\", None)?;   // every batch checked once"
    );
    println!("for batch in rows.batches() {{ for row in batch.rows() {{ ... }} }}\n");
    let mut seen = 0;
    for (b, batch) in rows.batches().enumerate() {
        for row in batch.rows() {
            seen += 1;
            println!(
                "  batch {}: name {:?} ({} bytes{}), brand {:?}",
                b + 1,
                row.name(),
                row.name().len(),
                if row.name().len() > 12 {
                    ", out of line"
                } else {
                    ", inline"
                },
                row.brand()
            );
        }
    }
    println!("\n== A NULL through a table view: discontinued_on is nullable\n");
    let mut exec = MemExecutor::new();
    exec.answer(pim::queries::ITEMS_BY_BRAND, vec![item_batch()]);
    let mut nulls = 0;
    if let Ok(views) = pim::queries::items_by_brand_views(&mut exec, uuid(BRAND)) {
        let _ = views.try_for_each(|v| {
            println!("  {} -> discontinued_on {:?}", v.sku(), v.discontinued_on());
            nulls += usize::from(v.discontinued_on().is_none());
            ControlFlow::<()>::Continue(())
        });
    }
    println!();
    seen == 2 && nulls == 1
}

fn scene_queries() -> bool {
    println!(
        "== Typed query functions: each call's run text and parameters, as the executor received them\n"
    );
    let mut exec = MemExecutor::new();
    exec.answer(pim::queries::NAMES, vec![]);
    exec.answer_change(pim::queries::RENAME, 1);
    let a = pim::queries::names(&mut exec, "SKU-1", None).is_ok();
    let b = pim::queries::names(&mut exec, "SKU-2", Some(date("2026-01-01"))).is_ok();
    let renamed = pim::queries::rename(
        &mut exec,
        uuid("0190a1b2-0000-7000-8000-00000000000a"),
        "Hex bolt",
    );
    for (text, params) in &exec.calls {
        println!("  {}", text.trim().replace('\n', " "));
        println!("    params {params:?}");
    }
    println!("\nqueries::rename(...) -> {renamed:?} row(s)\n");
    println!("== A batch of the wrong shape: one TEXT column where items_by_brand reads five\n");
    let mut wrong = MemBatch::new(&[Kind::Text]);
    wrong.push(&[Some(Value::Text("Bolt".into()))]);
    let mut exec = MemExecutor::new();
    exec.answer(pim::queries::ITEMS_BY_BRAND, vec![wrong]);
    let refused = pim::queries::items_by_brand(&mut exec, uuid(BRAND));
    match &refused {
        Err(e) => println!("  refused: {e}"),
        Ok(_) => println!("  accepted"),
    }
    println!();
    a && b && matches!(renamed, Ok(1)) && matches!(refused, Err(QueryError::Shape(_)))
}

fn scene_modules() -> bool {
    let mut ok = true;
    for (file, src) in [("pim.cxs", PIM), ("messaging.cxs", MESSAGING)] {
        println!("== Generate {file}\n");
        match generate(file, src) {
            Ok(code) => {
                let structs: Vec<&str> = code
                    .lines()
                    .filter(|l| l.starts_with("pub struct "))
                    .collect();
                let entities = structs
                    .iter()
                    .filter(|l| !l.contains("<'b>") && !l.contains("Originals"))
                    .count();
                let views = structs.iter().filter(|l| l.contains("View<'b>")).count();
                let rows = structs.iter().filter(|l| l.contains("Row<'b>")).count();
                let functions = code
                    .lines()
                    .filter(|l| l.contains("<E: _rt::Execute>"))
                    .count();
                println!(
                    "  {entities} entities, {views} table views, {rows} query row types, {functions} query functions; {} lines",
                    code.lines().count()
                );
                ok &= entities > 0 && entities == views;
            }
            Err(e) => {
                println!("  {e}");
                ok = false;
            }
        }
        println!();
    }
    println!("== This demo binary is compiled with that code (build.rs, include!):\n");
    println!(
        "  pim_module::units_of_measure::TABLE = {:?}",
        pim_module::units_of_measure::TABLE.name
    );
    println!(
        "  messaging_module::topics::TABLE = {:?}\n",
        messaging_module::topics::TABLE.name
    );
    ok
}
