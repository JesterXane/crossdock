//! `arch-registry status` and `override` against two real registry nodes (wiki ARCH-Registry-Format, "The admin
//! view"). The nodes run on their own thread and runtime; the CLI runs its own, as the binary does.
#![forbid(unsafe_code)]

use std::net::TcpListener;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use arch_chassis::{LISTEN_ENV, Options, start};
use arch_rpc::RpcChannel;
use arch_wire::CallContext;
use contract_registry::{Instance, InstanceStatus};
use contract_registry_wire::RegistryClient;
use crossdb_rt::{RealRuntime, Runtime, RuntimeConfig};

fn free() -> String {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .to_string()
}

fn instance(address: &str, zone: &str) -> Instance {
    let mut inc = [0u8; 16];
    inc[6] = 0x70;
    inc[8] = 0x80;
    inc[15] = 1;
    Instance {
        id: format!("pim@{address}"),
        service_name: "pim".into(),
        address: address.into(),
        zone: zone.into(),
        cell: "default".into(),
        build: "0.1.0".into(),
        incarnation: crossdb_types::uuid::Uuid(inc),
        revision: 1,
        status: InstanceStatus::Up,
        admin_override: None,
    }
}

/// Starts the nodes of `manifest` on a thread, registers three pim instances, and runs until `stop`.
fn nodes(manifest: std::path::PathBuf, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
    let (ready, wait) = mpsc::channel();
    let h = std::thread::spawn(move || {
        let config = RuntimeConfig {
            cores: 1,
            ..RuntimeConfig::default()
        };
        RealRuntime::block_on(config, move |rt| async move {
            let mut running = Vec::new();
            let mut first = String::new();
            for unit in ["0", "1"] {
                let addrs = arch_registry_cli::nodes(&manifest).unwrap();
                let id = format!("registry@{}", addrs[unit.parse::<usize>().unwrap()]);
                let config = registry::Config::from_manifest(&manifest, &id).unwrap();
                let listen = config.address().to_string();
                if first.is_empty() {
                    first = listen.clone();
                }
                let service = registry::Service::new(
                    rt.clone(),
                    config,
                    Rc::new(registry::MemoryStore::default()),
                );
                let options = Options {
                    env: Rc::new(move |k| (k == LISTEN_ENV).then(|| listen.clone())),
                    ..Options::default()
                };
                running.push(start(&rt, service, options).unwrap());
            }
            let ch = RpcChannel::connect(
                &rt,
                first.parse().unwrap(),
                &first,
                arch_rpc::Options::default(),
            )
            .await
            .unwrap();
            let c = RegistryClient::new(ch);
            for (a, z) in [
                ("127.0.0.1:9101", "east"),
                ("127.0.0.1:9102", "east"),
                ("127.0.0.1:9103", "west"),
            ] {
                // arch-chatty: allow three instances register themselves, one call each, as their hosts would
                c.register(&CallContext::new(), instance(a, z), false)
                    .await
                    .unwrap();
            }
            ready.send(()).unwrap();
            while !stop.load(Ordering::SeqCst) {
                rt.sleep(Duration::from_millis(20)).await;
            }
            for r in running {
                r.stop().await.unwrap();
            }
        })
        .unwrap();
    });
    wait.recv_timeout(Duration::from_secs(10))
        .expect("the nodes start");
    h
}

fn cli(args: &[&str]) -> (i32, String, String) {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = arch_registry_cli::run(&args, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn status_groups_the_view_and_override_changes_it() {
    let dir = std::env::temp_dir().join(format!("arch-registry-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = dir.join("t.cxt");
    // The first node listed is down: the CLI falls through to the next.
    let (down, a, b) = (free(), free(), free());
    std::fs::write(
        &manifest,
        format!(
            "format: 3\nname: cli-test\n\nrouter:\n  listen: {}\n\nregistry:\n  nodes:\n    - {down}\n    - {a}\n    - {b}\n  sync-empty-wait: 0s\n\nunits:\n  - service: pim\n    listen: 127.0.0.1:9101\n",
            free()
        ),
    )
    .unwrap();
    let m = manifest.to_str().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    // Only the block's last two nodes run: a manifest without the down node starts them, as its nodes 0 and 1.
    let alive = dir.join("alive.cxt");
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&alive, text.replace(&format!("    - {down}\n"), "")).unwrap();
    let started = nodes(alive, Arc::clone(&stop));

    let (code, out, err) = cli(&["status", m]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.starts_with(&format!("node 0 ({a}): self-preservation off")),
        "{out}"
    );
    assert!(
        out.contains("SERVICE  ZONE  BUILD  STATUS  COUNT  ADDRESSES\n"),
        "{out}"
    );
    assert!(
        out.contains("pim      east  0.1.0  UP      2      127.0.0.1:9101, 127.0.0.1:9102\n"),
        "{out}"
    );
    assert!(
        out.contains("pim      west  0.1.0  UP      1      127.0.0.1:9103\n"),
        "{out}"
    );

    let (code, out, err) = cli(&["override", m, "pim@127.0.0.1:9103", "on"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        out,
        format!("pim@127.0.0.1:9103: override set to OUT_OF_SERVICE on node {a}\n")
    );
    let (_, out, _) = cli(&["status", m]);
    assert!(
        out.contains("pim      west  0.1.0  OUT_OF_SERVICE  1      127.0.0.1:9103\n"),
        "{out}"
    );

    assert_eq!(cli(&["status"]).0, 2);
    assert_eq!(cli(&["override", m, "x", "maybe"]).0, 2);
    stop.store(true, Ordering::SeqCst);
    started.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
