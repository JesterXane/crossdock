//! The `arch-run` command. The runner daemon, the init stage and the client commands are added as they are built.
#![forbid(unsafe_code)]

fn main() -> std::process::ExitCode {
    eprintln!("arch-run: not built yet (JAM-727)");
    std::process::ExitCode::from(2)
}
