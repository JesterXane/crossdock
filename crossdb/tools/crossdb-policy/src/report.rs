//! Findings and how they are printed.

use std::fmt;

/// Which gate a finding comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    /// A manifest, lock file or source file that is missing, unreadable or not understood.
    Manifest,
    /// Rule 12: the Rust standard library only.
    StdOnly,
    /// A dependency on a crate in a higher layer.
    Layering,
    /// Rule 15: `unsafe` without its `SAFETY:` justification.
    Safety,
    /// Rule 14: the format registry, golden files and format-change checklist.
    Format,
    /// Rule 13: every registered format names a fuzz target that exists (DB 6).
    Fuzz,
}

impl Rule {
    pub fn tag(self) -> &'static str {
        match self {
            Rule::Manifest => "manifest",
            Rule::StdOnly => "std-only",
            Rule::Layering => "layering",
            Rule::Safety => "unsafe",
            Rule::Format => "format",
            Rule::Fuzz => "fuzz",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Rule::Manifest => "CrossDB manifest",
            Rule::StdOnly => "CrossDB rule 12: std-only",
            Rule::Layering => "CrossDB crate layering",
            Rule::Safety => "CrossDB rule 15: unsafe needs SAFETY",
            Rule::Format => "CrossDB rule 14: formats are forever",
            Rule::Fuzz => "CrossDB rule 13: every format is fuzzed",
        }
    }
}

/// One problem, at a file and (when known) a 1-based line. `file` is relative to the workspace root, with `/`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub rule: Rule,
    pub file: String,
    pub line: Option<usize>,
    pub message: String,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(
                f,
                "[{}] {}:{}: {}",
                self.rule.tag(),
                self.file,
                line,
                self.message
            ),
            None => write!(f, "[{}] {}: {}", self.rule.tag(), self.file, self.message),
        }
    }
}

/// The result of a policy run.
#[derive(Debug, Default)]
pub struct Report {
    pub findings: Vec<Finding>,
    /// Workspace members checked.
    pub crates: usize,
    /// Rust source files scanned for `unsafe`.
    pub source_files: usize,
    /// Format versions in `formats.txt` (the format gate).
    pub formats: usize,
    /// Formats whose fuzz target is `pending:JAM-N` (decision AL): accepted per PR, a finding in the release run.
    pub pending: Vec<Pending>,
}

/// A format whose fuzz target is pending, and the ticket that will add it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// `<id>/<version>`.
    pub format: String,
    /// `JAM-<digits>`.
    pub ticket: String,
    /// 1-based line in `formats.txt`.
    pub line: usize,
}

impl Report {
    pub fn add(
        &mut self,
        rule: Rule,
        file: impl Into<String>,
        line: Option<usize>,
        message: impl Into<String>,
    ) {
        self.findings.push(Finding {
            rule,
            file: file.into(),
            line,
            message: message.into(),
        });
    }

    pub fn is_clean(&self) -> bool {
        self.findings.is_empty()
    }

    /// The findings of one rule.
    pub fn of(&self, rule: Rule) -> Vec<&Finding> {
        self.findings.iter().filter(|f| f.rule == rule).collect()
    }

    /// A GitHub Actions warning annotation for each pending fuzz target, so the run's summary lists them.
    pub fn github_pending_annotations(&self, prefix: &str) -> String {
        self.pending
            .iter()
            .map(|p| {
                format!(
                    "::warning file={prefix}{},line={},title={}::{}
",
                    crate::formats::REGISTRY,
                    p.line,
                    escape_property("CrossDB rule 13: fuzz target pending"),
                    escape_data(&format!(
                        "{}: fuzz target pending ({}); `crossdb-policy formats --release` fails until it is added",
                        p.format, p.ticket
                    ))
                )
            })
            .collect()
    }

    /// A GitHub Actions error annotation for each finding
    /// (<https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-commands>).
    /// `prefix` is the workspace's path from the repository root, such as `crossdb/`.
    pub fn github_annotations(&self, prefix: &str) -> String {
        let mut out = String::new();
        for f in &self.findings {
            let line = f.line.map(|l| format!(",line={l}")).unwrap_or_default();
            out.push_str(&format!(
                "::error file={}{}{},title={}::{}\n",
                prefix,
                f.file,
                line,
                escape_property(f.rule.title()),
                escape_data(&f.message)
            ));
        }
        out
    }
}

/// Escapes a workflow command's message (`%`, CR and LF).
fn escape_data(s: &str) -> String {
    s.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

/// Escapes a workflow command property value (also `:` and `,`).
fn escape_property(s: &str) -> String {
    escape_data(s).replace(':', "%3A").replace(',', "%2C")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_findings_and_annotations() {
        let mut r = Report::default();
        r.add(
            Rule::StdOnly,
            "crates/a/Cargo.toml",
            Some(12),
            "no, 100%\nreally",
        );
        r.add(Rule::Manifest, "Cargo.lock", None, "missing");
        assert_eq!(
            r.findings[0].to_string(),
            "[std-only] crates/a/Cargo.toml:12: no, 100%\nreally"
        );
        assert_eq!(r.findings[1].to_string(), "[manifest] Cargo.lock: missing");
        assert_eq!(
            r.github_annotations("crossdb/"),
            "::error file=crossdb/crates/a/Cargo.toml,line=12,title=CrossDB rule 12%3A std-only::no, 100%25%0Areally\n\
             ::error file=crossdb/Cargo.lock,title=CrossDB manifest::missing\n"
        );
        assert!(!r.is_clean());
        assert_eq!(r.of(Rule::StdOnly).len(), 1);
    }
}
