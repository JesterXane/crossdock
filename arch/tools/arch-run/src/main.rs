//! The `arch-run` command (JAM-727): `serve` (the runner daemon), `hold` (the process of `arch-run-instances.service`,
//! decisions 134 to 136), `record` (decision 104), the client commands (decision 103), `log` (decision 129) and
//! `init`, the init stage the runner starts in each instance's namespaces (decision 43).
#![forbid(unsafe_code)]

use std::process::ExitCode;

fn usage() -> String {
    let mut u = String::from("usage:\n");
    #[cfg(target_os = "linux")]
    {
        u.push_str(
            "  arch-run serve   --trusted-keys F --store D --source D --state D --instance-subnet CIDR --first-uid N \
             --max-instances N --socket S --instances-cgroup D [--log-max-bytes N]\n",
        );
        u.push_str("  arch-run hold\n");
        u.push_str(arch_run::recorder::USAGE);
        u.push('\n');
    }
    #[cfg(unix)]
    {
        u.push_str(arch_run::client::USAGE);
        u.push('\n');
        u.push_str(arch_run::logcmd::USAGE);
        u.push('\n');
    }
    #[cfg(not(unix))]
    u.push_str("  arch-run runs on Linux only\n");
    u
}

#[cfg(unix)]
fn done(r: Result<(), String>) -> ExitCode {
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("arch-run: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `arch-run hold`: keeps `arch-run-instances.service` running so its delegated cgroup stays, and does nothing else
/// (decision 134). SIGTERM's default action ends it; systemd counts that as a clean stop (systemd.service,
/// `SuccessExitStatus=`), then kills what is left in the unit's cgroup: every instance.
#[cfg(target_os = "linux")]
fn hold() -> ExitCode {
    loop {
        std::thread::park();
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(unix)]
    let rest = args.get(1..).unwrap_or(&[]);
    match args.first().map(String::as_str) {
        #[cfg(target_os = "linux")]
        Some("init") if args.len() == 1 => arch_run::init::main(),
        #[cfg(target_os = "linux")]
        Some("hold") if args.len() == 1 => hold(),
        #[cfg(target_os = "linux")]
        Some("serve") => done(arch_run::serve::run(rest)),
        #[cfg(target_os = "linux")]
        Some("record") => done(arch_run::recorder::run(rest)),
        #[cfg(unix)]
        Some("log") => done(arch_run::logcmd::run(rest)),
        #[cfg(unix)]
        Some(c) if arch_run::client::flags_of(c).is_some() => done(arch_run::client::run(c, rest)),
        _ => {
            eprint!("{}", usage());
            ExitCode::from(2)
        }
    }
}
