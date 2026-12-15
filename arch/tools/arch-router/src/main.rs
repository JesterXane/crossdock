//! `arch-router [--topology <manifest>]`: serves the topology's routes until SIGTERM, SIGINT or Ctrl+C (ARCH 9,
//! JAM-676). Without `--topology`, the manifest is the file `CROSSDOCK_TOPOLOGY` names, as `arch-topology up` sets.
//! Exit codes: 0 stopped, 1 the manifest is invalid or the address cannot be bound, 2 usage.
#![forbid(unsafe_code)]

use std::sync::atomic::Ordering;
use std::time::Duration;

use crossdb_rt::{RealRuntime, Runtime, RuntimeConfig};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = match args.as_slice() {
        [flag, p] if flag == "--topology" => p.clone(),
        [] => match std::env::var("CROSSDOCK_TOPOLOGY") {
            Ok(p) => p,
            Err(_) => usage(),
        },
        _ => usage(),
    };
    let topology = match arch_topology::read(std::path::Path::new(&path)) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{path}:{e}");
            std::process::exit(1);
        }
    };
    let stop = match crossdb_sys::stop::install() {
        Ok(f) => f,
        Err(e) => {
            eprintln!("cannot watch for stop signals: {e}");
            std::process::exit(1);
        }
    };
    let config = RuntimeConfig {
        cores: 1,
        ..RuntimeConfig::default()
    };
    let result = RealRuntime::block_on(config, move |rt| async move {
        let shutdown = arch_http::local::Shutdown::new();
        let watcher = rt.spawn({
            let rt = rt.clone();
            let shutdown = shutdown.clone();
            async move {
                while !stop.load(Ordering::SeqCst) {
                    rt.sleep(Duration::from_millis(100)).await;
                }
                shutdown.trigger();
            }
        });
        let name = topology.name.clone();
        let routes: usize = topology.units.iter().map(|u| u.routes.len()).sum();
        let r = arch_router::serve(rt.clone(), topology, shutdown, |addr| {
            eprintln!("arch-router: topology {name}, {routes} routes, listening on {addr}");
        })
        .await;
        watcher.abort();
        r
    });
    match result {
        Ok(Ok(())) => {}
        Ok(Err(e)) | Err(e) => {
            eprintln!("arch-router: {e}");
            std::process::exit(1);
        }
    }
}

fn usage() -> ! {
    eprintln!("usage: arch-router [--topology <manifest>]");
    std::process::exit(2);
}
