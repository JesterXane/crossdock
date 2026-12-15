// Generated from arch-scaffold template service/1 for registry. Edit freely: `arch-scaffold drift registry` compares it with the current template.
//! Runs the service registry until SIGTERM, SIGINT or Ctrl+C (wiki ARCH-Chassis-HTTP-Format, "Shutdown").
#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    match arch_chassis::run(registry::Service::new(registry::Items::sample())) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("registry: {e}");
            ExitCode::FAILURE
        }
    }
}
