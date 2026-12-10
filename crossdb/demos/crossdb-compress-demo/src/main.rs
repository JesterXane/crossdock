//! `crossdb-compress-demo [--data <dir>] [--dataset <name>]`: the DB 79 visual demo, in four parts.
//! `crossdb-compress-demo ratios [--data <dir>]`: every dataset's compression ratio (for the proof).
//! `crossdb-compress-demo chart-csv --out <file> [--data <dir>]`: TermRecord's `chart csv` input, the compressed
//! size per codec.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;

use crossdb_compress::block;
use crossdb_compress_demo::{
    Dataset, bomb, compress, corrupt, default_data_dir, load_all, round_trips, size_chart_csv,
};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const CYAN: &str = "\x1b[36m";
const RESET: &str = "\x1b[0m";

fn usage() -> ExitCode {
    eprintln!(
        "usage: crossdb-compress-demo [--data <dir>] [--dataset <name>] | ratios [--data <dir>] | chart-csv --out <file> [--data <dir>]"
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let command = match args.first().map(String::as_str) {
        Some("ratios") | Some("chart-csv") => args.remove(0),
        _ => String::new(),
    };
    let (mut data, mut dataset, mut out) = (default_data_dir(), "dbtext/urls".to_string(), None);
    let mut i = 0;
    while i < args.len() {
        let Some(v) = args.get(i + 1).cloned() else {
            return usage();
        };
        match args[i].as_str() {
            "--data" => data = PathBuf::from(v),
            "--dataset" => dataset = v,
            "--out" => out = Some(PathBuf::from(v)),
            _ => return usage(),
        }
        i += 2;
    }
    let all = load_all(&data);
    if all.is_empty() {
        eprintln!(
            "no datasets under {}: run benchmarks/data/fetch.sh first",
            data.display()
        );
        return ExitCode::FAILURE;
    }
    match command.as_str() {
        "ratios" => ratios(&all),
        "chart-csv" => {
            let Some(out) = out else { return usage() };
            let pick: Vec<&Dataset> = all
                .iter()
                .filter(|d| d.name == "dbtext/urls" || d.name == "alp/food_prices_tw")
                .collect();
            std::fs::write(&out, size_chart_csv(&pick)).expect("write the CSV");
            println!("{}", out.display());
            ExitCode::SUCCESS
        }
        _ => match all.iter().find(|d| d.name == dataset) {
            Some(d) => demo(d),
            None => {
                eprintln!("no dataset {dataset}");
                ExitCode::FAILURE
            }
        },
    }
}

fn ratios(all: &[Dataset]) -> ExitCode {
    println!(
        "dataset,values,file_bytes,declared_bytes,compressed_bytes,ratio_declared,ratio_file,root_codecs"
    );
    for d in all {
        let c = compress(d);
        let mut roots: Vec<&str> = c
            .blocks
            .iter()
            .map(|b| b.1.choices[0].codec.format())
            .collect();
        roots.dedup();
        println!(
            "{},{},{},{},{},{:.2},{:.2},{}",
            d.name,
            c.values,
            d.file_bytes,
            c.declared,
            c.compressed,
            c.ratio(),
            d.file_bytes as f64 / c.compressed as f64,
            roots.join("+")
        );
        assert!(
            round_trips(d, &c).expect("every block decodes"),
            "{} round-trips",
            d.name
        );
    }
    ExitCode::SUCCESS
}

fn demo(d: &Dataset) -> ExitCode {
    let mut ok = true;
    println!("{BOLD}CrossDB DB 79: std-only columnar compression{RESET}\n");

    println!("{BOLD}{CYAN}1. The chooser compresses a real dataset{RESET}");
    println!(
        "{DIM}   {} ({} values in {} block(s)); the first block's codec tree:{RESET}",
        d.name,
        d.blocks.iter().map(|b| b.len()).sum::<usize>(),
        d.blocks.len()
    );
    let c = compress(d);
    let first = &c.blocks[0].1;
    for ch in &first.choices {
        println!(
            "   {:indent$}{GREEN}{:<10}{RESET} {:<5} {:>6} values  {DIM}{:?}{RESET}",
            "",
            format!("{}/1", ch.codec.format()),
            ch.value_type.name(),
            ch.values,
            ch.reason,
            indent = 2 * ch.depth as usize
        );
    }
    println!(
        "   {BOLD}{} bytes -> {} bytes, ratio {:.2}{RESET}  {DIM}(declared decoded size over compressed size){RESET}\n",
        c.declared,
        c.compressed,
        c.ratio()
    );

    println!("{BOLD}{CYAN}2. Every block decodes back, bit for bit{RESET}");
    match round_trips(d, &c) {
        Ok(true) => println!(
            "   {GREEN}OK{RESET}   {} block(s), {} values identical\n",
            c.blocks.len(),
            c.values
        ),
        other => {
            ok = false;
            println!("   {RED}FAIL{RESET} {other:?}\n");
        }
    }

    println!("{BOLD}{CYAN}3. A decompression bomb is refused{RESET}");
    let b = bomb();
    println!(
        "{DIM}   a {}-byte block that declares 64 bytes but would expand to 1,310,720{RESET}",
        b.len()
    );
    match block::decode(&b, 0, 1 << 20) {
        Err(e) => println!("   {GREEN}REFUSED{RESET} {e}\n"),
        Ok(_) => {
            ok = false;
            println!("   {RED}DECODED{RESET}\n");
        }
    }

    println!("{BOLD}{CYAN}4. A corrupt block is rejected with its offset and field{RESET}");
    let (bad, at) = corrupt(&c.blocks[0].0);
    let base = 4096;
    println!(
        "{DIM}   block byte {at} (the root codec ID) set to 200; the block sits at file offset {base}{RESET}"
    );
    match block::decode(&bad, base, 1 << 30) {
        Err(e) => println!(
            "   {GREEN}REJECTED{RESET} offset {} field \"{}\": {}",
            e.offset, e.field, e.problem
        ),
        Ok(_) => {
            ok = false;
            println!("   {RED}DECODED{RESET}");
        }
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
