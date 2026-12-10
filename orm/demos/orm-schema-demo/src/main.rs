//! The ORM 2 visual demo (JAM-959 decision 13): Crossdock's schema language, format 1 (wiki ORM-Schema-Format).
//!
//! ```text
//! cd orm && cargo run -q -p orm-schema-demo -- [all|parse|errors|round-trip]
//! cd orm && cargo run -q -p orm-schema-demo -- check <file.cxs>
//! ```
//!
//! - `parse` reads the wiki's example file and lists what it declares;
//! - `errors` feeds broken files and shows each error at its line and column;
//! - `round-trip` prints a messily written file in the canonical layout and proves `parse(print(x)) == x`;
//! - `check <file>` reads any `.cxs` file: it prints a summary and exits 0, or prints the located error and exits 1.
//!
//! A step passes when the parser did what it expects, and the demo exits 0 only if every step passed, so the
//! recording's exit code proves the demo.
#![forbid(unsafe_code)]

use orm_schema::Schema;
use orm_schema::ast::{Decl, Member};

const STEPS: [&str; 3] = ["parse", "errors", "round-trip"];

/// The wiki's example, which is also a golden file.
const EXAMPLE: &str =
    include_str!("../../../crates/orm-schema/golden/orm-schema/v1/pim-example.cxs");

/// Broken files: a title, the source, and the error code the parser must give.
const BROKEN: [(&str, &str, &str); 5] = [
    (
        "A nullable column with no reason (rule 5)",
        "format 1\nschema pim\ntable item {\n  id uuid key\n  discontinued_on date?\n}\n",
        "missing-reason",
    ),
    (
        "A type alias instead of DB 23's canonical name",
        "format 1\nschema pim\ntable item {\n  id uuid key\n  sku varchar(40)\n}\n",
        "unknown-type",
    ),
    (
        "A table with no primary key",
        "format 1\nschema pim\ntable brand {\n  id uuid\n  name text\n}\n",
        "key",
    ),
    (
        "A functional dependency on a column that does not exist",
        "format 1\nschema pim\ntable item {\n  id uuid key\n  sku text\n  fd sku -> name\n}\n",
        "unknown-column",
    ),
    (
        "A foreign key to a table in another module (rule 1)",
        "format 1\nschema pim\ntable item {\n  id uuid key\n  order_id uuid -> orders.id\n}\n",
        "unknown-table",
    ),
];

/// A valid file written carelessly: odd spacing, options out of order, a comment at the end of a line.
const MESSY: &str = "format 1 schema pim
table brand{id uuid key name text unique collate \"und\"}
/// A sellable item.
table item {   id uuid key
sku text unique   // the business key
  name text max 200   brand_id uuid -> brand.id
discontinued_on date? reason \"only discontinued items have a date\"
fd sku->name,brand_id path by_brand(brand_id) }
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("check") {
        let Some(path) = args.get(1) else {
            eprintln!("usage: orm-schema-demo check <file.cxs>");
            std::process::exit(2);
        };
        std::process::exit(check(path));
    }
    let arg = args.first().cloned().unwrap_or_else(|| "all".to_string());
    let steps: Vec<&str> = if arg == "all" {
        STEPS.to_vec()
    } else if let Some(s) = STEPS.iter().find(|s| **s == arg) {
        vec![*s]
    } else {
        eprintln!(
            "usage: orm-schema-demo [all|{}] | check <file.cxs>",
            STEPS.join("|")
        );
        std::process::exit(2);
    };
    let mut ok = true;
    for s in steps {
        ok &= step(s);
    }
    std::process::exit(if ok { 0 } else { 1 });
}

/// `check <file>`: 0 if the file reads, 1 if it doesn't, 2 if it can't be opened.
fn check(path: &str) -> i32 {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{path}: {e}");
            return 2;
        }
    };
    match orm_schema::read(&bytes) {
        Ok(s) => {
            println!("{path}: OK, format {}", s.format);
            summary(&s);
            0
        }
        Err(e) => {
            located(path, &String::from_utf8_lossy(&bytes), &e);
            1
        }
    }
}

/// Runs one step, prints it, and says whether the parser did what the step expects.
pub fn step(name: &str) -> bool {
    match name {
        "parse" => {
            println!("== Parse the wiki's example, pim.cxs\n");
            print!("{EXAMPLE}");
            println!();
            match orm_schema::read(EXAMPLE.as_bytes()) {
                Ok(s) => {
                    summary(&s);
                    println!("-> read, as expected\n");
                    true
                }
                Err(e) => {
                    println!("-> UNEXPECTED: {e}\n");
                    false
                }
            }
        }
        "errors" => {
            let mut all = true;
            for (title, src, want) in BROKEN {
                println!("== {title}");
                match orm_schema::read(src.as_bytes()) {
                    Err(e) => {
                        located("pim.cxs", src, &e);
                        let ok = e.code == want;
                        println!(
                            "-> {}\n",
                            if ok {
                                "refused, as expected"
                            } else {
                                "UNEXPECTED code"
                            }
                        );
                        all &= ok;
                    }
                    Ok(_) => {
                        println!("-> UNEXPECTED: it was read\n");
                        all = false;
                    }
                }
            }
            all
        }
        "round-trip" => {
            println!("== A valid file, written carelessly\n");
            print!("{MESSY}");
            let x = match orm_schema::read(MESSY.as_bytes()) {
                Ok(x) => x,
                Err(e) => {
                    println!("-> UNEXPECTED: {e}\n");
                    return false;
                }
            };
            let printed = orm_schema::print(&x);
            println!("\n== print(x): the canonical layout\n");
            print!("{printed}");
            let again = orm_schema::read(printed.as_bytes());
            let same_tree = again.as_ref().is_ok_and(|y| *y == x);
            let fixed = again
                .as_ref()
                .is_ok_and(|y| orm_schema::print(y) == printed);
            println!();
            println!(
                "parse(print(x)) == x                {}",
                if same_tree { "yes" } else { "NO" }
            );
            println!(
                "print(parse(print(x))) == print(x)  {}",
                if fixed { "yes" } else { "NO" }
            );
            println!(
                "-> {}\n",
                if same_tree && fixed {
                    "round trip holds"
                } else {
                    "UNEXPECTED"
                }
            );
            same_tree && fixed
        }
        _ => unreachable!("main checks the step name"),
    }
}

fn summary(s: &Schema) {
    println!("schema {}", s.name.text);
    for d in &s.decls {
        match d {
            Decl::Table(t) => {
                let count = |f: fn(&Member) -> bool| t.members.iter().filter(|m| f(m)).count();
                let cols = count(|m| matches!(m, Member::Column(_)));
                let nullable = t.columns().filter(|c| c.nullable).count();
                let fds = count(|m| matches!(m, Member::Fd { .. }));
                let paths = count(|m| matches!(m, Member::Path { .. }));
                let fks = t.columns().filter(|c| c.references.is_some()).count()
                    + count(|m| matches!(m, Member::ForeignKey { .. }));
                println!(
                    "  table {:<6} {cols} columns, {nullable} nullable with a reason, {fks} foreign keys, {fds} fds, {paths} query paths",
                    t.name.text
                );
            }
            Decl::Query(q) => {
                let lines = q.text.text.lines().filter(|l| !l.trim().is_empty()).count();
                println!(
                    "  query {}({} params): {lines} lines of CrossQL kept verbatim, from line {}",
                    q.name.text,
                    q.params.len(),
                    q.text.loc.0.line
                );
            }
            Decl::Policy(p) => println!("  policy {} {}", p.kind.word(), p.name.text),
        }
    }
}

/// Prints the error with its file, line and column, then the line with a caret under the column.
fn located(file: &str, src: &str, e: &orm_schema::Error) {
    println!("{}", e.located(file));
    if let Some(line) = src.lines().nth(e.pos.line as usize - 1) {
        let n = e.pos.line.to_string();
        println!("  {n} | {line}");
        println!(
            "  {} | {}^",
            " ".repeat(n.len()),
            " ".repeat(e.pos.column as usize - 1)
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_step_behaves_as_shown() {
        for s in super::STEPS {
            assert!(super::step(s), "step {s}");
        }
    }

    #[test]
    fn check_reads_a_good_file_and_refuses_a_bad_one() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../crates/orm-schema/golden/orm-schema/v1");
        assert_eq!(
            super::check(dir.join("every-policy.cxs").to_str().unwrap()),
            0
        );
        assert_eq!(
            super::check(dir.join("bad-key-none.cxs").to_str().unwrap()),
            1
        );
        assert_eq!(super::check(dir.join("missing.cxs").to_str().unwrap()), 2);
    }
}
