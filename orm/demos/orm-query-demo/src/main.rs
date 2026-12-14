//! The ORM 4 visual demo (JAM-961 decision 15): declared CrossQL queries checked at build time (wiki
//! ORM-Schema-Format, "Query checking").
//!
//! ```text
//! cd orm && cargo run -q -p orm-query-demo -- [all|signatures|errors|policies|modules|dynamic]
//! cd orm && cargo run -q -p orm-query-demo -- check <file.cxs>
//! ```
//!
//! - `signatures` checks a schema's declared queries and prints their typed signatures (`orm-query/1`);
//! - `errors` shows a misspelled column, a type mismatch and a full scan refused at their line and column;
//! - `policies` shows policy texts outside their restricted languages refused;
//! - `modules` checks every CrossQL text in PIM's and Messaging's schema files;
//! - `dynamic` builds a query at run time, prepares it to a signature, and has a full scan refused;
//! - `check <file>` checks any `.cxs` file: it prints the signatures and exits 0, or prints the located error and
//!   exits 1 (2 if the file can't be read).
//!
//! The demo exits 0 only if every step did what it expects, so the recording's exit code proves it. CrossDB's parser
//! needs up to 4 MiB of stack, so everything runs on a thread with that much.
#![forbid(unsafe_code)]

use orm_query::dynamic::{Cmp, Dir, Dynamic};
use orm_query::{Item, Refusal, code};

const STEPS: [&str; 5] = ["signatures", "errors", "policies", "modules", "dynamic"];

const PIM: &str = include_str!("../../../../src/Modules/Crossdock.Pim/pim.cxs");
const MESSAGING: &str = include_str!("../../../../src/Modules/Crossdock.Messaging/messaging.cxs");

/// The golden schema with a declared query of every statement kind.
const QUERIES: &str =
    include_str!("../../../crates/orm-query/golden/orm-query/v1/queries-pipe.cxs");

/// The tables every error example declares.
const TABLES: &str = "format 1

schema pim

table brand {
  id    uuid  key
  name  text  unique
}

table item {
  id        uuid  key
  sku       text  unique
  name      text
  brand_id  uuid  -> brand.id
}
";

/// One refused declared text per scene line: a title, the declaration added to [`TABLES`], and the code it must get.
pub const BROKEN: [(&str, &str, &str); 3] = [
    (
        "A misspelled column",
        "query items_by_brand(brand uuid) = `FROM item |> WHERE brnd_id = $brand |> SELECT name`",
        code::QUERY_BIND,
    ),
    (
        "A parameter compared with a column of another type",
        "query item_by_sku(sku int32) = `FROM item |> WHERE sku = $sku |> SELECT name`",
        code::QUERY_BIND,
    ),
    (
        "A filter no index serves: a full scan, which API queries may not do (rule 5)",
        "query items_named(name text) = `FROM item |> WHERE name = $name |> SELECT id`",
        code::QUERY_SCAN,
    ),
];

/// Policy texts outside their restricted languages (rule 6).
pub const POLICIES: [(&str, &str); 3] = [
    (
        "A row_security predicate with a subquery",
        "row_security own on item for read using `brand_id IN (FROM brand |> SELECT id)`",
    ),
    (
        "A row_security predicate that reads the clock",
        "row_security now on item for read using `CURRENT_DATE IS NOT NULL`",
    ),
    (
        "A projection joined on columns that are not a foreign key",
        "projection p = `FROM item i |> JOIN brand b ON b.name = i.name |> SELECT i.sku, b.name`",
    ),
];

fn main() {
    let code = std::thread::Builder::new()
        .stack_size(4 << 20)
        .spawn(run)
        .expect("a thread")
        .join()
        .unwrap_or(1);
    std::process::exit(code);
}

fn run() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("check") {
        let Some(path) = args.get(1) else {
            eprintln!("usage: orm-query-demo check <file.cxs>");
            return 2;
        };
        return check(path);
    }
    let arg = args.first().cloned().unwrap_or_else(|| "all".to_string());
    let steps: Vec<&str> = if arg == "all" {
        STEPS.to_vec()
    } else if let Some(s) = STEPS.iter().find(|s| **s == arg) {
        vec![*s]
    } else {
        eprintln!(
            "usage: orm-query-demo [all|{}] | check <file.cxs>",
            STEPS.join("|")
        );
        return 2;
    };
    let mut ok = true;
    for s in steps {
        ok &= step(s);
    }
    if ok { 0 } else { 1 }
}

/// `check <file>`: 0 if it checks, 1 if it is refused, 2 if it can't be read.
fn check(path: &str) -> i32 {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{path}: {e}");
            return 2;
        }
    };
    match orm_query::check_source(&bytes) {
        Ok(c) => {
            println!("{path}: OK\n");
            print!("{}", orm_query::dump(&c.signatures));
            0
        }
        Err(r) => {
            located(path, &String::from_utf8_lossy(&bytes), &r);
            1
        }
    }
}

/// Runs one step, prints it, and says whether the checker did what the step expects.
pub fn step(name: &str) -> bool {
    match name {
        "signatures" => {
            println!("== Declared queries, checked against the DDL the compiler emits\n");
            print!(
                "{}",
                &QUERIES[QUERIES.find("/// Items of one brand").unwrap_or(0)..]
            );
            match orm_query::check_source(QUERIES.as_bytes()) {
                Ok(c) => {
                    println!(
                        "\n== Their typed signatures (orm-query/1), which ORM 5 generates code from\n"
                    );
                    let text = orm_query::dump(&orm_query::Signatures {
                        schema: c.signatures.schema.clone(),
                        items: c
                            .signatures
                            .items
                            .iter()
                            .filter(|i| matches!(i, Item::Query(_)))
                            .cloned()
                            .collect(),
                    });
                    print!("{text}");
                    let ok = c.signatures.queries().count() == 7
                        && text.contains("read item index-seek ix_item_fk_brand_id (brand_id)");
                    println!(
                        "\n-> {}\n",
                        if ok {
                            "7 queries checked: each bound, typed and planned with index reads only"
                        } else {
                            "UNEXPECTED signatures"
                        }
                    );
                    ok
                }
                Err(r) => {
                    located("queries-pipe.cxs", QUERIES, &r);
                    println!("-> UNEXPECTED\n");
                    false
                }
            }
        }
        "errors" => refusals(BROKEN.iter().map(|(t, d, c)| (*t, *d, *c))),
        "policies" => refusals(
            POLICIES
                .iter()
                .map(|(t, d)| (*t, *d, code::POLICY_RESTRICTED)),
        ),
        "modules" => {
            let mut all = true;
            for (file, src) in [("pim.cxs", PIM), ("messaging.cxs", MESSAGING)] {
                println!("== Check every CrossQL text in {file}\n");
                match orm_query::check_source(src.as_bytes()) {
                    Ok(c) => {
                        let count = |f: fn(&Item) -> bool| {
                            c.signatures.items.iter().filter(|i| f(i)).count()
                        };
                        println!(
                            "schema {}: {} CHECK constraints, {} declared queries, {} policy texts",
                            c.signatures.schema,
                            count(|i| matches!(i, Item::Check(_))),
                            count(|i| matches!(i, Item::Query(_))),
                            count(|i| matches!(i, Item::Policy(_))),
                        );
                        println!("-> checked: every text binds against the compiled DDL\n");
                    }
                    Err(r) => {
                        located(file, src, &r);
                        println!("-> UNEXPECTED\n");
                        all = false;
                    }
                }
            }
            all
        }
        "dynamic" => dynamic(),
        _ => unreachable!("run checks the step name"),
    }
}

/// Checks each declaration added to [`TABLES`], expecting the given code.
fn refusals<'a>(cases: impl Iterator<Item = (&'a str, &'a str, &'a str)>) -> bool {
    let mut all = true;
    for (title, decl, want) in cases {
        println!("== {title}");
        let src = format!("{TABLES}\n{decl}\n");
        match orm_query::check_source(src.as_bytes()) {
            Err(r) => {
                located("pim.cxs", &src, &r);
                let ok = r.code() == want;
                println!(
                    "-> {}\n",
                    if ok {
                        "refused at build time, as expected"
                    } else {
                        "UNEXPECTED code"
                    }
                );
                all &= ok;
            }
            Ok(_) => {
                println!("-> UNEXPECTED: it checked\n");
                all = false;
            }
        }
    }
    all
}

fn dynamic() -> bool {
    println!("== A query built at run time goes through the same checks\n");
    let c = match orm_query::check_source(QUERIES.as_bytes()) {
        Ok(c) => c,
        Err(r) => {
            located("queries-pipe.cxs", QUERIES, &r);
            return false;
        }
    };
    let built = Dynamic::from(&c, "item")
        .and_then(|q| q.join("fk_item_brand_id"))
        .and_then(|q| q.filter("brand.name", Cmp::Eq))
        .and_then(|q| q.filter("item.discontinued_on", Cmp::IsNull))
        .and_then(|q| q.order_by("item.sku", Dir::Asc))
        .map(|q| q.limit(50).returns_entity());
    println!(
        "Dynamic::from(&checked, \"item\")?.join(\"fk_item_brand_id\")?\n  \
         .filter(\"brand.name\", Cmp::Eq)?.filter(\"item.discontinued_on\", Cmp::IsNull)?\n  \
         .order_by(\"item.sku\", Dir::Asc)?.limit(50).returns_entity().prepare()?\n"
    );
    let first = match built {
        Ok(q) => {
            println!("renders:\n{}\n", q.text());
            match q.prepare() {
                Ok(sig) => {
                    print!(
                        "{}",
                        orm_query::dump(&orm_query::Signatures {
                            schema: c.signatures.schema.clone(),
                            items: vec![Item::Query(sig)],
                        })
                    );
                    println!("-> prepared: the same signature a declared query gets\n");
                    true
                }
                Err(e) => {
                    println!("{}\n-> UNEXPECTED\n", e.located("dynamic"));
                    false
                }
            }
        }
        Err(e) => {
            println!("{}\n-> UNEXPECTED\n", e.located("dynamic"));
            false
        }
    };
    println!("== A filter no index serves, built at run time\n");
    println!("Dynamic::from(&checked, \"item\")?.filter(\"item.name\", Cmp::Eq)?.prepare()\n");
    let second = match Dynamic::from(&c, "item")
        .and_then(|q| q.filter("item.name", Cmp::Eq))
        .and_then(|q| q.prepare())
    {
        Err(e) if e.code == code::QUERY_SCAN => {
            println!(
                "{}\n-> refused before it runs, as expected\n",
                e.located("dynamic")
            );
            true
        }
        Err(e) => {
            println!("{}\n-> UNEXPECTED code\n", e.located("dynamic"));
            false
        }
        Ok(_) => {
            println!("-> UNEXPECTED: it prepared\n");
            false
        }
    };
    first && second
}

/// Prints the refusal with its file, line and column, then the line with a caret under the column.
fn located(file: &str, src: &str, r: &Refusal) {
    println!("{}", r.located(file));
    let pos = r.pos();
    if pos.line == 0 {
        return;
    }
    if let Some(line) = src.lines().nth(pos.line as usize - 1) {
        let n = pos.line.to_string();
        println!("  {n} | {line}");
        println!(
            "  {} | {}^",
            " ".repeat(n.len()),
            " ".repeat((pos.column as usize).saturating_sub(1))
        );
    }
}

#[cfg(test)]
mod tests {
    fn on_big_stack(f: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(4 << 20)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn every_step_behaves_as_shown() {
        on_big_stack(|| {
            for s in super::STEPS {
                assert!(super::step(s), "step {s}");
            }
        });
    }

    #[test]
    fn check_passes_a_good_file_and_refuses_a_bad_one() {
        on_big_stack(|| {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../crates/orm-query/golden/orm-query/v1");
            assert_eq!(
                super::check(dir.join("queries-pipe.cxs").to_str().unwrap()),
                0
            );
            assert_eq!(
                super::check(dir.join("bad-query-scan.cxs").to_str().unwrap()),
                1
            );
            assert_eq!(super::check(dir.join("missing.cxs").to_str().unwrap()), 2);
        });
    }
}
