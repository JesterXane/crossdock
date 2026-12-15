//! The DB 1 gates demo: copies the CrossDB workspace to a scratch folder, breaks one gate at a time, and shows
//! `crossdb-policy` failing with its message; then shows the clean workspace, and a justified `unsafe` block,
//! passing.
#![forbid(unsafe_code)]

use std::path::Path;

use crossdb_policy::scratch::Scratch;
use crossdb_policy::{Report, Rule};

/// One step of the demo.
pub struct Scenario {
    pub title: &'static str,
    /// What the change does, shown before the result.
    pub change: &'static [&'static str],
    /// Applies the change to a fresh copy of the workspace.
    pub apply: fn(&Scratch),
    /// The rule that must fail, or `None` if the gates must pass.
    pub expect: Option<Rule>,
}

const SERDE_LOCK: &str = "\n[[package]]\nname = \"serde\"\nversion = \"1.0.219\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";

pub const SCENARIOS: [Scenario; 5] = [
    Scenario {
        title: "1. The committed workspace",
        change: &["(no change)"],
        apply: |_| {},
        expect: None,
    },
    Scenario {
        title: "2. A PR adds an external crate",
        change: &[
            "crates/crossdb-diag/Cargo.toml + [dependencies] serde = \"1.0\"",
            "Cargo.lock                     + [[package]] serde 1.0.219 from crates.io",
        ],
        apply: |s| {
            s.append(
                "crates/crossdb-diag/Cargo.toml",
                "\n[dependencies]\nserde = \"1.0\"\n",
            );
            s.append("Cargo.lock", SERDE_LOCK);
        },
        expect: Some(Rule::StdOnly),
    },
    Scenario {
        title: "3. A PR adds a layer violation",
        change: &[
            "crates/crossdb-access/Cargo.toml  + [dependencies] crossdb-exec (storage -> query)",
        ],
        apply: |s| {
            s.replace(
                "crates/crossdb-access/Cargo.toml",
                "\n[dependencies]\n",
                "\n[dependencies]\ncrossdb-exec = { path = \"../crossdb-exec\" }\n",
            );
        },
        expect: Some(Rule::Layering),
    },
    Scenario {
        title: "4. A PR adds an unsafe block without a SAFETY comment",
        change: &["crates/crossdb-page/src/lib.rs  + unsafe { *v.as_ptr() }"],
        apply: |s| s.write("crates/crossdb-page/src/lib.rs", PAGE_UNSAFE),
        expect: Some(Rule::Safety),
    },
    Scenario {
        title: "5. The same block, justified",
        change: &["crates/crossdb-page/src/lib.rs  + // SAFETY: `v` is not empty, so ..."],
        apply: |s| s.write("crates/crossdb-page/src/lib.rs", PAGE_JUSTIFIED),
        expect: None,
    },
];

const PAGE_UNSAFE: &str = "//! Page.\n\npub fn first(v: &[u8]) -> u8 {\n    assert!(!v.is_empty());\n    unsafe { *v.as_ptr() }\n}\n";

const PAGE_JUSTIFIED: &str = "//! Page.\n\npub fn first(v: &[u8]) -> u8 {\n    assert!(!v.is_empty());\n    // SAFETY: `v` is not empty, so its pointer is valid for one read.\n    unsafe { *v.as_ptr() }\n}\n";

/// The result of one scenario.
pub struct Outcome {
    pub report: Report,
    /// The crates the nightly Miri run would test.
    pub miri_crates: Vec<String>,
    /// Whether the result matched `expect`: the gates passed, or every finding was of the expected rule.
    pub as_expected: bool,
}

/// Runs a scenario on a fresh scratch copy of the workspace at `root`.
pub fn run(root: &Path, scenario: &Scenario) -> std::io::Result<Outcome> {
    let scratch = Scratch::copy_of(root, "gates-demo")?;
    (scenario.apply)(&scratch);
    let report = crossdb_policy::check(&scratch.root);
    let miri_crates = crossdb_policy::unsafe_crates(&scratch.root).unwrap_or_default();
    let as_expected = match scenario.expect {
        None => report.is_clean(),
        Some(rule) => !report.is_clean() && report.findings.iter().all(|f| f.rule == rule),
    };
    Ok(Outcome {
        report,
        miri_crates,
        as_expected,
    })
}
