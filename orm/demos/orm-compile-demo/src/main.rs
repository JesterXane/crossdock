//! The ORM 3 visual demo (JAM-960 decision 16): the schema compiler's rule 5 and rule 6 checks and its DDL (wiki
//! ORM-Schema-Format, "Compilation").
//!
//! ```text
//! cd orm && cargo run -q -p orm-compile-demo -- [all|modules|errors|ddl]
//! cd orm && cargo run -q -p orm-compile-demo -- check <file.cxs> [--ddl]
//! ```
//!
//! - `modules` compiles PIM's and Messaging's schema files and lists what the compiler derived;
//! - `errors` feeds one schema per check and shows each refusal at its line and column, with its rule;
//! - `ddl` prints the CrossQL DDL of the wiki's example table, with its rule 5 declarations;
//! - `check <file>` compiles any `.cxs` file: it prints a summary (and the DDL with `--ddl`) and exits 0, or prints
//!   the located error and exits 1 (2 if the file can't be read).
//!
//! The demo exits 0 only if every step did what it expects, so the recording's exit code proves it.
#![forbid(unsafe_code)]

use orm_compile::model::{IndexKind, Model};
use orm_compile::{Refusal, ddl, dump};

const STEPS: [&str; 3] = ["modules", "errors", "ddl"];

const PIM: &str = include_str!("../../../../src/Modules/Crossdock.Pim/pim.cxs");
const MESSAGING: &str = include_str!("../../../../src/Modules/Crossdock.Messaging/messaging.cxs");

/// The wiki's example schema file.
const EXAMPLE: &str =
    include_str!("../../../crates/orm-schema/golden/orm-schema/v1/pim-example.cxs");

/// One refused schema per check: a title, the source, and the code the compiler must give.
pub const BROKEN: [(&str, &str, &str); 12] = [
    (
        "A list in one column, with no reason it is one fact (1NF)",
        "format 1\nschema pim\ntable item {\n  id      uuid key\n  tag_ids text\n}\n",
        "delimited-list",
    ),
    (
        "A foreign key to a column that is not a key",
        "format 1\nschema pim\ntable brand {\n  id   uuid key\n  name text\n}\ntable item {\n  id         uuid key\n  brand_name text -> brand.name\n}\n",
        "bad-foreign-key",
    ),
    (
        "A functional dependency that says nothing",
        "format 1\nschema pim\ntable item {\n  id   uuid key\n  sku  text unique\n  fd sku -> sku\n}\n",
        "fd-trivial",
    ),
    (
        "A brand's name stored on every item (BCNF)",
        "format 1\nschema pim\ntable item {\n  id         uuid key\n  brand_id   uuid\n  brand_name text\n\n  fd brand_id -> brand_name\n}\n",
        "not-bcnf",
    ),
    (
        "A key that determines everything but has no unique index",
        "format 1\nschema pim\ntable item {\n  id   uuid key\n  sku  text\n  name text\n\n  fd sku -> id, name\n}\n",
        "undeclared-key",
    ),
    (
        "A multi-valued dependency that says nothing",
        "format 1\nschema school\ntable offer {\n  course  text\n  teacher text\n\n  key (course, teacher)\n  mvd course ->> teacher\n}\n",
        "mvd-trivial",
    ),
    (
        "Teachers and books of a course multiplied together (4NF)",
        "format 1\nschema school\ntable offer {\n  course  text\n  teacher text\n  book    text\n\n  key (course, teacher, book)\n  mvd course ->> teacher\n}\n",
        "not-4nf",
    ),
    (
        "A join dependency that leaves a column out",
        "format 1\nschema school\ntable offer {\n  course  text\n  teacher text\n  book    text\n\n  key (course, teacher, book)\n  jd (course, teacher), (teacher)\n}\n",
        "jd-cover",
    ),
    (
        "A join dependency with a component of every column",
        "format 1\nschema school\ntable offer {\n  course  text\n  teacher text\n\n  key (course, teacher)\n  jd (course, teacher), (course)\n}\n",
        "jd-trivial",
    ),
    (
        "Supplier, part and project in one table (5NF)",
        "format 1\nschema supply\ntable spj {\n  supplier text\n  part     text\n  project  text\n\n  key (supplier, part, project)\n  jd (supplier, part), (part, project), (supplier, project)\n}\n",
        "not-5nf",
    ),
    (
        "A derived index name taken by a table",
        "format 1\nschema pim\ntable ix_item_pk_id {\n  id uuid key\n}\ntable item {\n  id uuid key\n}\n",
        "index-name",
    ),
    (
        "Retention by a text column (rule 6)",
        "format 1\nschema pim\ntable item {\n  id   uuid key\n  note text\n}\n\nretain old_items on item by note for 1 years\n",
        "bad-policy",
    ),
];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("check") {
        let Some(path) = args.get(1) else {
            eprintln!("usage: orm-compile-demo check <file.cxs> [--ddl]");
            std::process::exit(2);
        };
        let with_ddl = args.get(2).map(String::as_str) == Some("--ddl");
        std::process::exit(check(path, with_ddl));
    }
    let arg = args.first().cloned().unwrap_or_else(|| "all".to_string());
    let steps: Vec<&str> = if arg == "all" {
        STEPS.to_vec()
    } else if let Some(s) = STEPS.iter().find(|s| **s == arg) {
        vec![*s]
    } else {
        eprintln!(
            "usage: orm-compile-demo [all|{}] | check <file.cxs> [--ddl]",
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

/// `check <file>`: 0 if it compiles, 1 if it is refused, 2 if it can't be read.
fn check(path: &str, with_ddl: bool) -> i32 {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{path}: {e}");
            return 2;
        }
    };
    match orm_compile::compile_source(&bytes) {
        Ok(m) => {
            println!("{path}: OK");
            summary(&m);
            if with_ddl {
                println!();
                print!("{}", ddl::emit(&m));
            }
            0
        }
        Err(r) => {
            located(path, &String::from_utf8_lossy(&bytes), &r);
            1
        }
    }
}

/// Runs one step, prints it, and says whether the compiler did what the step expects.
pub fn step(name: &str) -> bool {
    match name {
        "modules" => {
            let mut all = true;
            for (file, src) in [("pim.cxs", PIM), ("messaging.cxs", MESSAGING)] {
                println!("== Compile {file}\n");
                match orm_compile::compile_source(src.as_bytes()) {
                    Ok(m) => {
                        summary(&m);
                        println!("-> compiled: rule 5 and rule 6 hold\n");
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
        "errors" => {
            let mut all = true;
            for (title, src, want) in BROKEN {
                println!("== {title}");
                match orm_compile::compile_source(src.as_bytes()) {
                    Err(r) => {
                        located("schema.cxs", src, &r);
                        let ok = matches!(&r, Refusal::Compile(e) if e.code == want);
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
                        println!("-> UNEXPECTED: it compiled\n");
                        all = false;
                    }
                }
            }
            all
        }
        "ddl" => {
            println!("== The wiki's example, compiled to CrossQL DDL\n");
            print!("{EXAMPLE}");
            match orm_compile::compile_source(EXAMPLE.as_bytes()) {
                Ok(m) => {
                    println!("\n== The model\n");
                    print!("{}", dump::dump(&m));
                    println!("\n== The DDL, with rule 5's declarations\n");
                    let text = ddl::emit(&m);
                    print!("{text}");
                    let ok = text.contains("BUSINESS KEY (sku)")
                        && text.contains("FUNCTIONAL DEPENDENCY (sku) -> (name, brand_id)")
                        && text.contains("NULLABLE REASON");
                    println!(
                        "\n-> {}\n",
                        if ok {
                            "emitted, with the declarations DB 57 stores"
                        } else {
                            "UNEXPECTED DDL"
                        }
                    );
                    ok
                }
                Err(r) => {
                    located("pim.cxs", EXAMPLE, &r);
                    println!("-> UNEXPECTED\n");
                    false
                }
            }
        }
        _ => unreachable!("main checks the step name"),
    }
}

fn summary(m: &Model) {
    let t = m.tables.len();
    let count = |f: &dyn Fn(&orm_compile::model::TableModel) -> usize| -> usize {
        m.tables.iter().map(f).sum()
    };
    let cols = count(&|t| t.columns.len());
    let fds = count(&|t| t.fds.len());
    let mvds = count(&|t| t.mvds.len());
    let jds = count(&|t| t.jds.len());
    let fks = count(&|t| t.foreign_keys.len());
    let bks = count(&|t| t.uniques.len());
    let paths = count(&|t| t.paths.len());
    let checks = count(&|t| t.checks.len());
    let explicit = count(&|t| {
        t.indexes
            .iter()
            .filter(|i| i.kind == IndexKind::Explicit)
            .count()
    });
    let derived = count(&|t| {
        t.indexes
            .iter()
            .filter(|i| i.kind != IndexKind::Explicit)
            .count()
    });
    let subtypes = m.tables.iter().filter(|t| t.subtype_of.is_some()).count();
    println!("schema {}: {t} tables, {cols} columns", m.schema);
    println!(
        "  keys:          {t} primary, {bks} business keys, {fks} foreign keys, {subtypes} subtype tables"
    );
    println!(
        "  dependencies:  {fds} written fds (each determinant a superkey: BCNF), {mvds} mvds (4NF), {jds} jds (5NF)"
    );
    println!("  query paths:   {paths}, CHECK constraints: {checks}");
    println!(
        "  indexes:       {derived} derived by the compiler, {explicit} declared; every key, foreign key and path is covered"
    );
}

/// Prints the refusal with its file, line, column and rule, then the line with a caret under the column.
fn located(file: &str, src: &str, r: &Refusal) {
    println!("{}", r.located(file));
    let pos = match r {
        Refusal::Parse(e) => e.pos,
        Refusal::Compile(e) => e.pos,
    };
    if let Some(line) = src.lines().nth(pos.line as usize - 1) {
        let n = pos.line.to_string();
        println!("  {n} | {line}");
        println!(
            "  {} | {}^",
            " ".repeat(n.len()),
            " ".repeat(pos.column as usize - 1)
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
    fn check_compiles_a_good_file_and_refuses_a_bad_one() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../crates/orm-compile/golden/orm-compile/v1");
        assert_eq!(
            super::check(dir.join("school.cxs").to_str().unwrap(), true),
            0
        );
        assert_eq!(
            super::check(dir.join("bad-not-bcnf.cxs").to_str().unwrap(), false),
            1
        );
        assert_eq!(
            super::check(dir.join("missing.cxs").to_str().unwrap(), false),
            2
        );
    }
}
