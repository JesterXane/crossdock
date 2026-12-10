//! `crossdb-unicode-demo`: the DB 24a and DB 24b visual demo. See the library documentation.
#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;

use crossdb_unicode::collation::version::Change;
use crossdb_unicode::{UNICODE_VERSION, collation::CLDR_VERSION, segment};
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

fn main() -> ExitCode {
    let mut ok = true;
    println!(
        "{BOLD}CrossDB DB 24a and 24b: Unicode {UNICODE_VERSION}, CLDR {CLDR_VERSION}{RESET}\n"
    );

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

    println!("\n{BOLD}{CYAN}4. Version flagging{RESET}");
    let (recorded, (nb, no), flagged) = version_flagging();
    for ix in &recorded {
        println!(
            "  index {} on {:<24} {DIM}recorded {:032x}{RESET}",
            ix.index, ix.name, ix.version.tables
        );
    }
    println!("  nb and no share a version: {}", mark(nb == no));
    ok &= nb == no;
    for (index, change) in &flagged {
        match change {
            Change::Version(v) => println!(
                "  {BOLD}rebuild index {index}{RESET}: the version is now {:032x}",
                v.tables
            ),
            Change::Gone(e) => println!("  {BOLD}rebuild index {index}{RESET}: {}", e.reason),
        }
    }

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

    println!();
    if ok {
        println!("{GREEN}{BOLD}every row matches the standard{RESET}");
        ExitCode::SUCCESS
    } else {
        println!("{RED}{BOLD}a row does not match the standard{RESET}");
        ExitCode::FAILURE
    }
}
