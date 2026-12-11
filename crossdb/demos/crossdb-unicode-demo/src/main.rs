//! `crossdb-unicode-demo`: the DB 24a, DB 24b and DB 24 visual demo. See the library documentation.
//! `--scene N` prints only scene N. `--repl` reads words and collation names from standard input instead of printing the scenes.
#![forbid(unsafe_code)]

use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use crossdb_diag::console::{ConsoleExporter, Style};
use crossdb_diag::telemetry::{Config, Severity, Telemetry};
use crossdb_sys::diag::TelemetrySink;
use crossdb_sys::events::EventSink;
use crossdb_unicode::collation::telemetry::version_text;
use crossdb_unicode::collation::version::Change;
use crossdb_unicode::{UNICODE_VERSION, collation::CLDR_VERSION, segment};
use crossdb_unicode_demo::db24::{
    COLLATION_TESTS, Repl, collation_test, equality, language_order, normalization_test, row_keys,
    sort_keys, telemetry_events,
};
use crossdb_unicode_demo::{
    SEGMENT_TEXT, break_test, case_rules, identifiers, names, property_counts, segmentation,
    version_flagging, xid_differences,
};

/// A UAX 29 boundary function.
type Boundaries = fn(&str) -> Vec<usize>;

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

fn mark(ok: bool) -> String {
    if ok {
        format!("{GREEN}ok{RESET}")
    } else {
        format!("{RED}WRONG{RESET}")
    }
}

/// Text as the recording's font can draw it: Basic Latin to Latin Extended-A, Greek and Cyrillic as they are; every
/// run of other characters (Latin Extended-B, combining marks, emoji, Devanagari) as its code points in braces, for
/// example `{U+0307}`.
fn show(s: &str) -> String {
    let drawable = |c: char| matches!(c as u32, 0..=0x017F | 0x0370..=0x04FF);
    let mut out = String::new();
    let mut run: Vec<String> = Vec::new();
    for c in s.chars() {
        if drawable(c) {
            if !run.is_empty() {
                out.push_str(&format!("{{{}}}", run.join(" ")));
                run.clear();
            }
            out.push(c);
        } else {
            run.push(format!("U+{:04X}", c as u32));
        }
    }
    if !run.is_empty() {
        out.push_str(&format!("{{{}}}", run.join(" ")));
    }
    out
}

fn bracketed(items: &[String]) -> String {
    items
        .iter()
        .map(|i| format!("[{}]", show(i)))
        .collect::<Vec<_>>()
        .join("")
}

fn repl() -> ExitCode {
    let mut r = Repl::default();
    println!(
        "{BOLD}crossdb-unicode REPL{RESET} {DIM}{}{RESET}",
        crossdb_unicode_demo::db24::REPL_HELP
    );
    let stdin = std::io::stdin();
    loop {
        print!("{CYAN}{}>{RESET} ", r.name);
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) | Err(_) => return ExitCode::SUCCESS,
            Ok(_) => {}
        }
        // Input piped from a file is not echoed by a terminal, so it is printed after the prompt.
        if !stdin.is_terminal() {
            println!("{}", show(line.trim_end()));
        }
        match r.line(&line) {
            Some(out) => {
                for l in out {
                    println!("  {}", show(&l));
                }
            }
            None => return ExitCode::SUCCESS,
        }
    }
}

fn main() -> ExitCode {
    if std::env::args().any(|a| a == "--repl") {
        return repl();
    }
    let args: Vec<String> = std::env::args().collect();
    let scene: Option<u32> = args
        .iter()
        .position(|a| a == "--scene")
        .and_then(|i| args.get(i + 1))
        .and_then(|n| n.parse().ok());
    let want = |n: u32| scene.is_none_or(|s| s == n);
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
    let mut ok = true;
    println!(
        "{BOLD}CrossDB DB 24a, 24b and 24: Unicode {UNICODE_VERSION}, CLDR {CLDR_VERSION}{RESET}\n"
    );

    if want(1) {
        println!("{BOLD}{CYAN}1. Case rules{RESET}");
        for r in case_rules() {
            println!(
                "  {:<20} {:<14} -> {:<24} {}",
                r.label,
                show(&r.input),
                show(&r.output),
                mark(r.ok())
            );
            ok &= r.ok();
        }
    }
    if want(2) {
        println!("\n{BOLD}{CYAN}2. Segmentation (UAX 29){RESET}");
        println!("  text       {}", show(SEGMENT_TEXT));
        println!("  {DIM}(braces: one run of code points the recording's font cannot draw){RESET}");
        let (g, w, s) = segmentation();
        println!("  graphemes  {}", bracketed(&g));
        println!("  words      {}", bracketed(&w));
        println!("  sentences  {}", bracketed(&s));
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/unicode")
            .join(UNICODE_VERSION)
            .join("ucd/auxiliary");
        let tests: [(&str, Boundaries); 3] = [
            ("GraphemeBreakTest.txt", segment::grapheme_boundaries),
            ("WordBreakTest.txt", segment::word_boundaries),
            ("SentenceBreakTest.txt", segment::sentence_boundaries),
        ];
        for (file, f) in tests {
            match break_test(&dir.join(file), f) {
                Ok((pass, total)) => {
                    println!(
                        "  {file:<22} {pass:>5} / {total:<5} lines pass {}",
                        mark(pass == total)
                    );
                    ok &= pass == total;
                }
                Err(e) => {
                    println!("  {RED}{e}{RESET}");
                    ok = false;
                }
            }
        }
    }
    if want(3) {
        println!("\n{BOLD}{CYAN}3. Collation names{RESET}");
        for (name, result) in names() {
            match result {
                Ok((canonical, description)) => {
                    println!("  {name:<30} -> {BOLD}{canonical}{RESET}");
                    println!("  {:<30}    {DIM}{description}{RESET}", "");
                }
                Err(reason) => println!("  {name:<30} {RED}rejected{RESET}: {reason}"),
            }
        }
    }
    if want(4) {
        println!("\n{BOLD}{CYAN}4. Version flagging{RESET}");
        let (recorded, (nb, no), flagged) = version_flagging();
        for ix in &recorded {
            println!(
                "  index {} on {:<24} {DIM}recorded {}{RESET}",
                ix.index,
                ix.name,
                version_text(ix.version)
            );
        }
        println!("  nb and no share a version: {}", mark(nb == no));
        ok &= nb == no;
        for (index, change) in &flagged {
            match change {
                Change::Version(v) => println!(
                    "  {BOLD}rebuild index {index}{RESET}: the version is now {}",
                    version_text(*v)
                ),
                Change::Gone(e) => println!("  {BOLD}rebuild index {index}{RESET}: {}", e.reason),
            }
        }
    }
    if want(5) {
        println!("\n{BOLD}{CYAN}5. Identifiers (UAX 31): [ID_Start Pc] [ID_Continue]*{RESET}");
        for r in identifiers() {
            println!(
                "  {:<22} {:<26} -> {:<26} {}",
                r.label,
                show(&r.input),
                r.output,
                mark(r.ok())
            );
            ok &= r.ok();
        }
        println!(
            "  {DIM}ID and XID: UAX31-R1-1's default uses XID, the ID classes changed for closure under NFKC (UAX 31, 5.1){RESET}"
        );
        for r in xid_differences() {
            println!(
                "  {:<22} {:<26} -> {:<54} {}",
                r.label,
                show(&r.input),
                r.output,
                mark(r.ok())
            );
            ok &= r.ok();
        }
        let ucd = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../data/unicode")
            .join(UNICODE_VERSION)
            .join("ucd");
        println!(
            "  {DIM}every scalar value U+0000..U+10FFFF through each function, against the UCD's totals{RESET}"
        );
        match property_counts(&ucd) {
            Ok(counts) => {
                for c in counts {
                    println!(
                        "  {:<12} {:>7} code points, UCD says {:>7} {}",
                        c.property,
                        c.function,
                        c.ucd,
                        mark(c.function == c.ucd)
                    );
                    ok &= c.function == c.ucd;
                }
            }
            Err(e) => {
                println!("  {RED}{e}{RESET}");
                ok = false;
            }
        }
    }
    if want(6) {
        println!("\n{BOLD}{CYAN}6. Equality and normalization{RESET}");
        println!(
            "  {DIM}{:<22} {:<22} {:<24} {:<6} {:<6} equal{RESET}",
            "a", "b", "collation", "bytes", "NFC"
        );
        for r in equality() {
            let yn = |b: bool| if b { "same" } else { "diff" };
            println!(
                "  {:<22} {:<22} {:<24} {:<6} {:<6} {:<5} {}",
                show(&r.a),
                show(&r.b),
                r.collation,
                yn(r.bytes_equal),
                yn(r.nfc_equal),
                r.equal,
                mark(r.ok())
            );
            ok &= r.ok();
        }
        match normalization_test(&data) {
            Ok(c) => {
                println!(
                    "  {:<40} {:>7} / {:<7} lines pass {}",
                    "NormalizationTest.txt (UAX 15)",
                    c.pass,
                    c.total,
                    mark(c.pass == c.total)
                );
                ok &= c.pass == c.total;
            }
            Err(e) => {
                println!("  {RED}{e}{RESET}");
                ok = false;
            }
        }
    }
    if want(7) {
        println!("\n{BOLD}{CYAN}7. Language order (CLDR {CLDR_VERSION} tailorings){RESET}");
        for r in language_order() {
            println!("  {BOLD}{:<16}{RESET} {DIM}{}{RESET}", r.collation, r.rule);
            println!(
                "  {:<16} root  {}",
                "",
                r.root
                    .iter()
                    .map(|w| show(w))
                    .collect::<Vec<_>>()
                    .join(" < ")
            );
            println!(
                "  {:<16} here  {} {}",
                "",
                r.sorted
                    .iter()
                    .map(|w| show(w))
                    .collect::<Vec<_>>()
                    .join(" < "),
                mark(r.ok())
            );
            ok &= r.ok();
        }
    }
    if want(8) {
        println!("\n{BOLD}{CYAN}8. Sort keys (uca-sortkey/1) and conformance{RESET}");
        println!(
            "  {DIM}L1, then 01 and L2, then 01 and L3; a run of n common weights is one byte, 05+n before a lower weight or the end{RESET}"
        );
        for (text, collation, key) in sort_keys() {
            println!("  {:<6} {:<10} {key}", show(text), collation);
        }
        for (file, collation) in COLLATION_TESTS {
            match collation_test(&data, file, collation) {
                Ok(c) => {
                    let name = file.rsplit('/').next().unwrap_or(file);
                    println!(
                        "  {:<36} {:<38} {:>7} / {:<7} in order {}",
                        name,
                        c.collation,
                        c.pass,
                        c.total,
                        mark(c.pass == c.total)
                    );
                    ok &= c.pass == c.total;
                }
                Err(e) => {
                    println!("  {RED}{e}{RESET}");
                    ok = false;
                }
            }
        }
    }
    if want(9) {
        println!(
            "\n{BOLD}{CYAN}9. Collated row keys: one TEXT index, the rows in key byte order{RESET}"
        );
        for r in row_keys() {
            println!(
                "  {:<22} {:<44} {DIM}{} distinct keys{RESET} {}",
                r.collation,
                r.by_key
                    .iter()
                    .map(|w| show(w))
                    .collect::<Vec<_>>()
                    .join(" "),
                r.distinct,
                mark(r.ok())
            );
            ok &= r.ok();
        }
        println!(
            "  {DIM}ok: the key order is the collation's order (Collation::compare); binary is UTF-8 byte order{RESET}"
        );
    }
    if want(10) {
        println!("\n{BOLD}{CYAN}10. Telemetry through DB 11 (console exporter, key=value){RESET}");
        let t = Arc::new(Telemetry::new(Config {
            flush_each_record: true,
            min_severity: Severity::Info,
            ..Config::default()
        }));
        t.add_exporter(Arc::new(ConsoleExporter::new(
            std::io::stdout(),
            Style::KeyValue,
        )));
        let sink = TelemetrySink(t);
        for e in telemetry_events() {
            sink.emit(&e);
        }
    }
    println!();
    if ok {
        println!("{GREEN}{BOLD}every row matches the standard{RESET}");
        ExitCode::SUCCESS
    } else {
        println!("{RED}{BOLD}a row does not match the standard{RESET}");
        ExitCode::FAILURE
    }
}
