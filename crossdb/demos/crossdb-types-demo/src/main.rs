//! `crossdb-types-demo`: the DB 23 visual demo. See the library documentation.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use crossdb_types_demo::{
    encode_lines, key_order, numbers, record_layout, time_zones, type_names, uuids, zone_lines,
};

const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";

fn step(n: usize, title: &str, lines: Vec<String>) {
    println!("{BOLD}{n}. {title}{RESET}");
    for l in lines {
        println!("   {l}");
    }
    println!();
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => {
            step(
                1,
                "Type names: every alias resolves to one canonical type",
                type_names(),
            );
            step(
                2,
                "Exact numbers: DECIMAL keeps its scale, rounds only when asked; shortest float text",
                numbers(),
            );
            step(3, "row-record/1: one row, byte by byte", record_layout());
            step(
                4,
                "row-key/1: values sorted by their key bytes alone",
                key_order(),
            );
            step(
                5,
                "Time zones: a gap and an overlap under each policy",
                time_zones(),
            );
            step(
                6,
                "UUIDv7 (RFC 9562 method 1): the clock stalls and goes back, values still increase",
                uuids(),
            );
            ExitCode::SUCCESS
        }
        Some("encode") if args.len() == 3 => {
            encode_lines(&args[1], &args[2])
                .iter()
                .for_each(|l| println!("{l}"));
            ExitCode::SUCCESS
        }
        Some("zone") if args.len() == 3 => {
            zone_lines(&args[1], &args[2])
                .iter()
                .for_each(|l| println!("{l}"));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!(
                "usage: crossdb-types-demo [encode <type> <value> | zone <zone> <local timestamp>]"
            );
            ExitCode::from(2)
        }
    }
}
