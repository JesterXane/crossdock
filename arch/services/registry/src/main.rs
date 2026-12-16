//! Runs one registry node until SIGTERM, SIGINT or Ctrl+C (wiki ARCH-Registry-Format, "Where it runs"). It reads its
//! plan from the manifest in `CROSSDOCK_TOPOLOGY` and its node from `CROSSDOCK_UNIT`, as `arch-topology up` sets them,
//! and listens on that node's address.
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;

use arch_chassis::{LISTEN_ENV, Options};

fn main() -> ExitCode {
    let var = |k: &str| std::env::var(k).ok();
    let (Some(manifest), Some(unit)) = (var("CROSSDOCK_TOPOLOGY"), var("CROSSDOCK_UNIT")) else {
        eprintln!(
            "registry: set CROSSDOCK_TOPOLOGY to a manifest and CROSSDOCK_UNIT to a registry node's instance id"
        );
        return ExitCode::from(2);
    };
    let config = match registry::Config::from_manifest(&PathBuf::from(manifest), &unit) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("registry: {e}");
            return ExitCode::FAILURE;
        }
    };
    let listen = match registry::resolve(config.address()) {
        Ok(a) => a.to_string(),
        Err(e) => {
            eprintln!("registry: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = arch_chassis::run_with(move |rt| {
        let store = Rc::new(registry::MemoryStore::default());
        let service = registry::Service::new(rt, config, store);
        let options = Options {
            env: Rc::new(move |k| {
                if k == LISTEN_ENV {
                    Some(listen.clone())
                } else {
                    std::env::var(k).ok()
                }
            }),
            ..Options::default()
        };
        (service, options)
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("registry: {e}");
            ExitCode::FAILURE
        }
    }
}
