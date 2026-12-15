//! The ARCH 9 visual demo (JAM-676, decision 16).
//!
//! ```text
//! cd arch && cargo build -q -p arch-topology-cli -p arch-router -p arch-topology-demo
//! dotnet build ..            # the seven hosts and the test that calls PIM across processes
//! target/debug/arch-topology-demo --scene N      # N = 1 to 4, or `all`
//! ```
//!
//! 1. `arch-topology up topology/full-split.cxt` starts seven module hosts and arch-router on localhost; every unit
//!    answers `/health/ready` over HTTP/2 on its own address.
//! 2. The PIM HTTP API answers through the router (HTTP/1.1) with exactly the bytes PIM's own host gives (HTTP/2).
//! 3. A cross-process call with the generated client: the test `CrossProcessCallTests` calls the PIM host's
//!    ItemCatalog over rpc/1 from another process.
//! 4. Three invalid manifests (a service in two units, a shared address, a route twice) are refused, and nothing
//!    starts.
//!
//! Scenes 1 to 3 run inside `arch-topology up`: the demo starts it with itself as the command (`inside <scene>`), so
//! the topology stops when the scene ends. A scene exits 0 only when every check holds, so a recording's exit code
//! proves it.
#![forbid(unsafe_code)]

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use arch_http::client::{ClientRequest, ClientResponse, H1Client, H2Client};
use crossdb_rt::{RealRuntime, RuntimeConfig};

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const GREEN: &str = "\x1b[32m";
const RED: &str = "\x1b[31m";
const RESET: &str = "\x1b[0m";

fn repo() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    std::fs::canonicalize(&root).unwrap_or(root)
}

fn bin(name: &str) -> PathBuf {
    let me = std::env::current_exe().expect("the demo's own path");
    me.with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

fn title(t: &str) {
    println!("\n{BOLD}== {t}{RESET}");
}

fn note(t: &str) {
    println!("{DIM}{t}{RESET}");
}

fn check(ok: bool, what: &str) -> bool {
    if ok {
        println!("{GREEN}✓ {what}{RESET}");
    } else {
        println!("{RED}✗ {what}{RESET}");
    }
    ok
}

fn addr(a: &str) -> SocketAddr {
    a.to_socket_addrs()
        .ok()
        .and_then(|mut i| i.next())
        .expect("a resolvable address")
}

fn block<T: Send + 'static>(
    f: impl AsyncFnOnce(RealRuntime) -> std::io::Result<T> + Send + 'static,
) -> std::io::Result<T> {
    let config = RuntimeConfig {
        cores: 1,
        ..RuntimeConfig::default()
    };
    RealRuntime::block_on(config, move |rt| async move { f(rt).await })?
}

fn get_h2(a: &str, path: &str) -> std::io::Result<ClientResponse> {
    let (a, path, authority) = (addr(a), path.to_string(), a.to_string());
    block(async move |rt| {
        H2Client::connect(&rt, a)
            .await?
            .send(&ClientRequest::get(&path, &authority))
            .await
    })
}

fn get_h1(a: &str, path: &str) -> std::io::Result<ClientResponse> {
    let (a, path, authority) = (addr(a), path.to_string(), a.to_string());
    block(async move |rt| {
        H1Client::connect(&rt, a)
            .await?
            .send(&ClientRequest::get(&path, &authority))
            .await
    })
}

/// Runs `scene` inside `arch-topology up topology/full-split.cxt`.
fn under_up(scene: &str) -> bool {
    let manifest = repo().join("topology/full-split.cxt");
    note(&format!(
        "$ arch-topology up topology/full-split.cxt -- arch-topology-demo inside {scene}"
    ));
    let status = Command::new(bin("arch-topology"))
        .arg("up")
        .arg(&manifest)
        .arg("--root")
        .arg(repo())
        .arg("--")
        .arg(bin("arch-topology-demo"))
        .args(["inside", scene])
        .status();
    matches!(status, Ok(s) if s.success())
}

fn topology() -> arch_topology::Topology {
    let path =
        std::env::var("CROSSDOCK_TOPOLOGY").expect("CROSSDOCK_TOPOLOGY, set by arch-topology up");
    arch_topology::read(Path::new(&path)).expect("the manifest arch-topology up checked")
}

/// Scene 1, inside: every unit's readiness over HTTP/2 on its own address.
fn inside_health() -> bool {
    let t = topology();
    title("Every unit is its own process, ready on its own address");
    println!("  {:<12} {:<17} {:<7} body", "unit", "address", "status");
    let mut ok = true;
    for u in &t.units {
        let r = get_h2(u.listen(), "/health/ready");
        let (status, body) = match &r {
            Ok(r) => (
                r.status.to_string(),
                String::from_utf8_lossy(&r.body).into_owned(),
            ),
            Err(e) => ("-".into(), e.to_string()),
        };
        println!(
            "  {:<12} {:<17} {:<7} {body}",
            u.service,
            u.listen(),
            status
        );
        ok &= r.is_ok_and(|r| r.status == 200);
    }
    let routes: Vec<String> = t
        .units
        .iter()
        .flat_map(|u| {
            u.routes
                .iter()
                .map(move |r| format!("{r} -> {}", u.service))
        })
        .collect();
    println!(
        "  {:<12} {:<17} routes: {}",
        "arch-router",
        t.router,
        routes.join(", ")
    );
    check(ok, "all 7 units answer 200 on /health/ready over HTTP/2")
}

/// Scene 2, inside: the same PIM response through the router and from PIM's own host.
fn inside_same_bytes() -> bool {
    let t = topology();
    let pim = t.unit("pim").expect("a pim unit").listen().to_string();
    let path = "/api/pim/v1/items/by-sku/HK-1001";
    title("The PIM HTTP API through the router, and on PIM's own host");
    note(&format!(
        "$ GET http://{}{path}   (HTTP/1.1, through arch-router)",
        t.router
    ));
    let via = get_h1(&t.router, path);
    note(&format!(
        "$ GET http://{pim}{path}   (HTTP/2 prior knowledge, PIM's host)"
    ));
    let direct = get_h2(&pim, path);
    let (Ok(via), Ok(direct)) = (via, direct) else {
        return check(false, "both requests answered");
    };
    for (who, r) in [("router", &via), ("direct", &direct)] {
        let text = String::from_utf8_lossy(&r.body);
        let shown: String = text.chars().take(96).collect();
        println!(
            "  {who:<7} {} {:?} {} bytes: {shown}…",
            r.status,
            r.version,
            r.body.len()
        );
    }
    let mut ok = check(via.status == 200 && direct.status == 200, "both are 200");
    ok &= check(via.body == direct.body, "the bodies are the same bytes");
    ok &= check(
        via.headers.get_str("content-type") == direct.headers.get_str("content-type"),
        "the same content-type",
    );
    let none = get_h1(&t.router, "/api/orders/1");
    ok &= check(
        none.is_ok_and(|r| {
            r.status == 404 && String::from_utf8_lossy(&r.body).contains("router-no-route")
        }),
        "a path no unit routes is 404 router-no-route",
    );
    ok
}

/// Scene 3, inside: the generated client across processes.
fn inside_rpc() -> bool {
    title("A generated-client call across processes (rpc/1)");
    let project = repo().join("tests/Crossdock.Topology.Tests");
    note("$ dotnet test tests/Crossdock.Topology.Tests --no-build --filter Topology=full-split");
    note(
        "  CrossProcessCallTests: ItemCatalogClient.GetBySkuAsync(\"HK-1001\") at the pim peer of the orders unit's plan",
    );
    let status = Command::new("dotnet")
        .arg("test")
        .arg(&project)
        .args([
            "--no-build",
            "--filter",
            "Topology=full-split",
            "--nologo",
            "-v",
            "q",
        ])
        .status();
    check(
        matches!(status, Ok(s) if s.success()),
        "the PIM host answered the generated client over rpc/1",
    )
}

/// Scene 4: three invalid manifests, refused before anything starts.
fn scene_invalid() -> bool {
    title("Invalid manifests refuse to start");
    let mut ok = true;
    for name in ["service-twice", "same-address", "same-route"] {
        let manifest = repo().join(format!("topology/invalid/{name}.cxt"));
        note(&format!("$ arch-topology up topology/invalid/{name}.cxt"));
        let out = Command::new(bin("arch-topology"))
            .arg("up")
            .arg(&manifest)
            .arg("--root")
            .arg(repo())
            .output();
        let Ok(out) = out else {
            return check(false, "arch-topology ran");
        };
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err.lines().next().unwrap_or_default();
        let shown = line
            .rsplit_once("topology/invalid/")
            .map_or(line, |(_, r)| r);
        println!("  {shown}");
        let started = String::from_utf8_lossy(&out.stdout).contains("ready");
        ok &= check(
            out.status.code() == Some(1) && !started,
            &format!("{name}: refused, nothing started"),
        );
    }
    ok
}

fn scene(n: &str) -> bool {
    match n {
        "1" => under_up("1"),
        "2" => under_up("2"),
        "3" => under_up("3"),
        "4" => scene_invalid(),
        _ => false,
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ok = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["inside", "1"] => inside_health(),
        ["inside", "2"] => inside_same_bytes(),
        ["inside", "3"] => inside_rpc(),
        ["--scene", "all"] => ["1", "2", "3", "4"].iter().all(|n| scene(n)),
        ["--scene", n] if ["1", "2", "3", "4"].contains(n) => scene(n),
        _ => {
            eprintln!("usage: arch-topology-demo --scene <1-4|all>");
            return ExitCode::from(2);
        }
    };
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
