//! The fuzz targets: one module per format or parser under test (decision E: the policy check looks for
//! `src/targets/<name>.rs` and the target's entry in [`ALL`]).

pub mod bench_accepts;
pub mod bench_result;
pub mod bitpack;
pub mod hashes;
pub mod md5;
pub mod planted;
pub mod probe_journal;
pub mod runtime_trace;
pub mod selftest;
pub mod varint;

use crossdb_fuzz::Target;

/// Every target. `list` shows them in this order, except the self-test targets.
pub const ALL: &[Target] = &[
    hashes::TARGET,
    varint::TARGET,
    bitpack::TARGET,
    runtime_trace::TARGET,
    probe_journal::TARGET,
    md5::TARGET,
    bench_result::TARGET,
    bench_accepts::TARGET,
    planted::TARGET,
    selftest::HANG,
    selftest::OOM,
    selftest::ABORT,
];

/// Checks a target's layout against a valid input (decision D): the fields lie inside the input, in order, without
/// overlapping, and cover it; the fix-up leaves a valid input unchanged.
#[cfg(test)]
pub fn check_layout(target: &Target, valid: &[u8]) {
    let layout = target.layout.expect("the target has a layout");
    let fields = (layout.fields)(valid);
    let mut at = 0;
    for f in &fields {
        assert_eq!(
            f.start, at,
            "{}: fields must be contiguous: {f:?}",
            target.name
        );
        assert!(
            f.end > f.start && f.end <= valid.len(),
            "{}: {f:?}",
            target.name
        );
        at = f.end;
    }
    assert_eq!(
        at,
        valid.len(),
        "{}: the fields cover the input",
        target.name
    );
    let mut fixed = valid.to_vec();
    (layout.fix)(&mut fixed);
    assert_eq!(
        fixed, valid,
        "{}: the fix-up changes a valid input",
        target.name
    );
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crossdb_fuzz::cli::{HIDDEN_PREFIX, corpus_dir, regressions_root};
    use crossdb_fuzz::corpus;
    use crossdb_fuzz::prop::quietly;

    fn files(dir: &Path) -> Vec<std::path::PathBuf> {
        if dir.exists() {
            corpus::list(dir).unwrap()
        } else {
            Vec::new()
        }
    }

    /// Decision 10 and E: every committed corpus input and every regression runs clean on every OS.
    #[test]
    #[cfg_attr(miri, ignore = "Miri: it uses the file system")]
    fn every_target_runs_clean_over_its_corpus_and_regressions() {
        let mut failures = Vec::new();
        for t in ALL.iter().filter(|t| !t.name.starts_with(HIDDEN_PREFIX)) {
            let corpus = files(&corpus_dir(t.name));
            let regressions = files(&regressions_root().join(t.name));
            for f in corpus.iter().chain(&regressions) {
                let data = std::fs::read(f).unwrap();
                let name = f.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name != corpus::file_name(corpus::input_hash(&data)) {
                    failures.push(format!(
                        "{}: {} is not named by its hash",
                        t.name,
                        f.display()
                    ));
                }
                let run = t.run;
                // The planted bug is never fixed, so its regressions are expected to crash.
                let crashed = quietly(|| run(&data)).is_err();
                if crashed != (t.name == "planted" && regressions.contains(f)) {
                    failures.push(format!("{}: {} crashed={crashed}", t.name, f.display()));
                }
            }
            for s in (t.seeds)() {
                let run = t.run;
                if quietly(|| run(&s)).is_err() {
                    failures.push(format!("{}: a seed crashes", t.name));
                }
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri: it uses the file system")]
    fn names_are_unique_and_match_their_files() {
        let mut names: Vec<&str> = ALL.iter().map(|t| t.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), ALL.len());
        // Through crossdb-fuzz's own folder, so the path also holds where crossdb-bench compiles these files in.
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crossdb-fuzz/src/targets");
        for t in ALL.iter().filter(|t| !t.name.starts_with(HIDDEN_PREFIX)) {
            let file = dir.join(format!("{}.rs", t.name.replace('-', "_")));
            assert!(file.exists(), "{} has no {}", t.name, file.display());
        }
    }
}
