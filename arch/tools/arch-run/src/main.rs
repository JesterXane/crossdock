//! The `arch-run` command. `arch-run init` is the init stage the runner starts in each instance's namespaces (JAM-727
//! decision 43); the runner daemon and the client commands are added as they are built.
#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        #[cfg(target_os = "linux")]
        Some("init") if args.len() == 1 => arch_run::init::main(),
        _ => {
            eprintln!(
                "usage: arch-run init   (the runner daemon and client commands are not built yet; JAM-727)"
            );
            std::process::ExitCode::from(2)
        }
    }
}
