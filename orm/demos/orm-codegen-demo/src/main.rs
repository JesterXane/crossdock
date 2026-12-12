//! `orm-codegen-demo`: see the library's documentation for the scenes.

#![forbid(unsafe_code)]

use orm_codegen_demo::{SCENES, generate_file, scene};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("generate") if args.len() == 2 => generate_file(&args[1]),
        None | Some("all") => i32::from(!SCENES.iter().all(|s| scene(s))),
        Some(s) if SCENES.contains(&s) => i32::from(!scene(s)),
        _ => {
            eprintln!(
                "usage: orm-codegen-demo [all|{}] | generate <file.cxs>",
                SCENES.join("|")
            );
            2
        }
    };
    std::process::exit(code);
}
