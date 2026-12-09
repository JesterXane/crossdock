//! The ORM 1 visual demo (JAM-958 decision 5): `crossdb-policy`'s gates pass on the real `orm/` workspace, refuse a
//! crates.io dependency (rule 12) and an `unsafe` block without `// SAFETY:` (rule 15), and pass the same block once
//! it is justified.
//!
//! ```text
//! cd orm && cargo run -q -p orm-gates-demo -- [all|green|registry|unsafe|justified]
//! ```
//!
//! Each step prints what it checks, then the gates' report, the same lines `crossdb-policy check` prints. A step
//! passes when the gates did what it expects, and the demo exits 0 only if every step passed, so the recording's exit
//! code proves the demo. The breaches are made in throwaway workspaces in the temp folder; `orm/` is never changed.
#![forbid(unsafe_code)]

use crossdb_policy::report::Report;
use orm_gates::{
    CLEAN_LIB, JUSTIFIED_LIB, REGISTRY_DEPENDENCY, UNJUSTIFIED_LIB, orm_root, orm_with_probe,
};

const STEPS: [&str; 4] = ["green", "registry", "unsafe", "justified"];

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_else(|| "all".to_string());
    let steps: Vec<&str> = if arg == "all" {
        STEPS.to_vec()
    } else if let Some(s) = STEPS.iter().find(|s| **s == arg) {
        vec![*s]
    } else {
        eprintln!("usage: orm-gates-demo [all|{}]", STEPS.join("|"));
        std::process::exit(2);
    };
    let mut ok = true;
    for s in steps {
        ok &= step(s);
    }
    std::process::exit(if ok { 0 } else { 1 });
}

/// Runs one step, prints it, and says whether the gates did what the step expects.
pub fn step(name: &str) -> bool {
    let (title, report, want_clean) = match name {
        "green" => (
            "The real orm/ workspace",
            crossdb_policy::check(&orm_root()),
            true,
        ),
        "registry" => {
            let s = orm_with_probe("orm-demo-registry", REGISTRY_DEPENDENCY, CLEAN_LIB);
            (
                "A crates.io dependency: serde = \"1.0\" (rule 12)",
                crossdb_policy::check(&s.path("orm")),
                false,
            )
        }
        "unsafe" => {
            let s = orm_with_probe("orm-demo-unsafe", "", UNJUSTIFIED_LIB);
            (
                "An unsafe block with no // SAFETY: comment (rule 15)",
                crossdb_policy::check(&s.path("orm")),
                false,
            )
        }
        "justified" => {
            let s = orm_with_probe("orm-demo-justified", "", JUSTIFIED_LIB);
            (
                "The same block with its // SAFETY: comment",
                crossdb_policy::check(&s.path("orm")),
                true,
            )
        }
        _ => unreachable!("main checks the step name"),
    };
    println!("== {title}");
    print(&report);
    let passed = report.is_clean() == want_clean;
    println!(
        "-> {}\n",
        match (want_clean, passed) {
            (true, true) => "passes, as expected",
            (false, true) => "refused, as expected",
            _ => "UNEXPECTED",
        }
    );
    passed
}

fn print(report: &Report) {
    for f in &report.findings {
        println!("FAIL {f}");
    }
    if report.is_clean() {
        println!(
            "crossdb-policy: OK. {} crates and {} Rust source files pass the std-only (rule 12), crate-layering and unsafe (rule 15) gates.",
            report.crates, report.source_files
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
}
