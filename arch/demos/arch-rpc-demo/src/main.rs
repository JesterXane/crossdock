//! The ARCH 7 visual demo (JAM-674 decisions 16 and 56): the internal RPC protocol between generated clients and
//! servers.
//!
//! ```text
//! cd arch && cargo build -q -p arch-rpc-demo
//! target/debug/arch-rpc-demo --scene N              # N = 1 to 6, or `all`
//! target/debug/arch-rpc-demo serve                  # PIM's ItemCatalog and the sample Catalog on CROSSDOCK_LISTEN
//!                                                   # (default 0.0.0.0:8080), until Ctrl+C
//! target/debug/arch-rpc-demo call pim|sample --addr 127.0.0.1:8080
//! ```
//!
//! 1. Rust to Rust: PIM's `ItemCatalog` over HTTP/2 in binary, with the request message in hex.
//! 2. The JSON debug mode over HTTP/1.1: a 200 and a contract error as problem details.
//! 3. Contract versions: a sample 1.1 client calls a 1.0 server, and a 1.0 client calls a 1.1 server.
//! 4. Streams: server streaming, with and without a contract error first, and client streaming.
//! 5. A missed deadline and a cancelled call, each of which drops the server's handler.
//! 6. C# and Rust: the C# demo's server called by the Rust client, and the Rust server called by the C# client.
//!
//! Each scene starts the service in this process on a real runtime, on `127.0.0.1` with a port the system picks,
//! and makes real calls over TCP. Scene 6 also runs the C# demo (`demos/Crossdock.Rpc.Demo`, built with
//! `dotnet build`; `CROSSDOCK_RPC_DEMO_CS` names its `.dll` elsewhere). A scene exits 0 only when every outcome is the
//! one it expects, so a recording's exit code proves it. `call` runs the same checks the cross-language tests use.
#![forbid(unsafe_code)]

use arch_rpc_demo::pim;
use arch_rpc_demo::sample;

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arch_chassis::{Descriptor, LISTEN_ENV, Options, ServiceModule, Setup, descriptor, start};
use arch_http::client::{ClientBody, ClientRequest, H1Client};
use arch_rpc::RpcChannel;
use arch_wire::codec::encode;
use arch_wire::frame::write_message;
use arch_wire::{CallContext, CallError, Cancel, Status};
use contract_pim_wire::{
    ItemCatalogClient, ItemCatalogGetBySkuRequest, ItemCatalogGetBySkuRequestCodec,
    ItemCatalogService,
};
use crossdb_rt::{RealRuntime, Runtime, RuntimeConfig};
use sample::Seen;

/// The demo service: PIM's `ItemCatalog` and the sample `Catalog` 1.0, or the sample `Catalog` 1.1 alone.
struct Demo {
    seen: Arc<Seen>,
    v2: bool,
}

impl ServiceModule for Demo {
    fn descriptor(&self) -> Descriptor {
        descriptor!("../demo-service.cxd")
    }

    fn configure(&self, setup: &mut Setup) {
        if self.v2 {
            setup.rpc(Rc::new(sample_v2_wire::CatalogService(sample::ShopV2(
                Arc::clone(&self.seen),
            ))));
        } else {
            setup.rpc(Rc::new(ItemCatalogService(pim::Catalog)));
            setup.rpc(Rc::new(sample_v1_wire::CatalogService(sample::ShopV1(
                Arc::clone(&self.seen),
            ))));
        }
    }
}

const USAGE: &str =
    "usage: arch-rpc-demo --scene <1-6|all> | serve | call <pim|sample> --addr <ip:port>";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("serve") => serve(),
        Some("call") => call(&args[1..]),
        Some("--scene") => match args.get(1).map(String::as_str) {
            Some("all") => (1..=6).try_for_each(scene),
            Some(n) => match n.parse::<usize>() {
                Ok(n @ 1..=6) => scene(n),
                _ => Err(format!("unknown scene {n}: use 1 to 6 or all")),
            },
            None => Err("--scene needs a number or all".into()),
        },
        _ => Err(USAGE.into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("arch-rpc-demo: {e}");
            ExitCode::FAILURE
        }
    }
}

fn config() -> RuntimeConfig {
    RuntimeConfig {
        cores: 1,
        ..RuntimeConfig::default()
    }
}

fn serve() -> Result<(), String> {
    println!(
        "demo-rpc: serving pim.ItemCatalog and sample.Catalog (binary on HTTP/2, JSON on HTTP/1.1 and HTTP/2)"
    );
    println!(
        "demo-rpc: try  curl -s -H 'content-type: application/json' -d '{{\"sku\":\"WIDGET-12\"}}' http://127.0.0.1:8080/pim.ItemCatalog/get_by_sku"
    );
    arch_chassis::run(Demo {
        seen: Arc::default(),
        v2: false,
    })?;
    println!("demo-rpc: stopped");
    Ok(())
}

fn parse_addr(args: &[String]) -> Result<SocketAddr, String> {
    let i = args.iter().position(|a| a == "--addr").ok_or(USAGE)?;
    let v = args.get(i + 1).ok_or("--addr needs an address")?;
    let v = v.strip_prefix("http://").unwrap_or(v).trim_end_matches('/');
    v.parse()
        .map_err(|_| format!("{v} is not an IP address and port"))
}

fn call(args: &[String]) -> Result<(), String> {
    let which = args.first().map(String::as_str).ok_or(USAGE)?.to_string();
    let addr = parse_addr(args)?;
    RealRuntime::block_on(config(), move |rt| async move {
        let ch = connect(&rt, addr).await?;
        match which.as_str() {
            "pim" => pim::calls(&ItemCatalogClient::new(ch)).await,
            "sample" => sample::calls(&rt, &sample_v1_wire::CatalogClient::new(ch)).await,
            other => Err(format!("unknown service {other}: use pim or sample")),
        }
    })
    .map_err(|e| e.to_string())??;
    println!("every check passed");
    Ok(())
}

async fn connect<R: Runtime>(rt: &R, addr: SocketAddr) -> Result<RpcChannel<R>, String> {
    RpcChannel::connect(rt, addr, &addr.to_string(), arch_rpc::Options::default())
        .await
        .map_err(|e| format!("cannot connect to {addr}: {e}"))
}

fn local_options() -> Options {
    Options {
        env: Rc::new(|k| (k == LISTEN_ENV).then(|| "127.0.0.1:0".to_string())),
        ..Options::default()
    }
}

fn heading(n: usize, title: &str) {
    println!("=== Scene {n}: {title}");
    println!();
}

fn hex(b: &[u8]) -> String {
    b.iter()
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A call's message as it goes on the wire: the 5-byte prefix (flag, big-endian length), then the cxw record.
fn print_message(label: &str, message: &[u8]) {
    let mut framed = Vec::new();
    write_message(&mut framed, message);
    println!("  {label} ({} bytes framed)", framed.len());
    println!("    prefix  {}", hex(&framed[..5]));
    println!("    record  {}", hex(message));
}

fn expect(what: &str, ok: bool) -> Result<(), String> {
    if ok {
        Ok(())
    } else {
        Err(format!("unexpected outcome: {what}"))
    }
}

fn scene(n: usize) -> Result<(), String> {
    if n == 6 {
        return cross_language();
    }
    RealRuntime::block_on(config(), move |rt| async move {
        let seen = Arc::new(Seen::default());
        let svc = start(
            &rt,
            Demo {
                seen: Arc::clone(&seen),
                v2: false,
            },
            local_options(),
        )
        .map_err(|e| e.to_string())?;
        let a = svc.addr;
        println!("demo-rpc is listening on {a}: pim.ItemCatalog and sample.Catalog 1.0.0");
        println!();
        match n {
            1 => scene_binary(&rt, a).await?,
            2 => scene_json(&rt, a).await?,
            3 => scene_versions(&rt, a, &seen).await?,
            4 => scene_streams(&rt, a).await?,
            5 => scene_cancel(&rt, a, &seen).await?,
            _ => unreachable!("scenes are 1 to 6"),
        }
        svc.stop().await.map_err(|e| e.to_string())?;
        println!();
        Ok::<_, String>(())
    })
    .map_err(|e| e.to_string())?
}

async fn scene_binary<R: Runtime>(rt: &R, a: SocketAddr) -> Result<(), String> {
    heading(
        1,
        "Rust to Rust: PIM's ItemCatalog over HTTP/2, in binary (application/grpc+cxw)",
    );
    let client = ItemCatalogClient::new(connect(rt, a).await?);
    let ctx = CallContext::new();
    println!(
        "> POST /pim.ItemCatalog/get_by_sku  content-type: application/grpc+cxw  te: trailers"
    );
    let request = ItemCatalogGetBySkuRequest {
        sku: pim::SKU.into(),
    };
    let bytes = encode(&ItemCatalogGetBySkuRequestCodec, &request).map_err(|e| e.to_string())?;
    print_message(
        "request: field 1 (sku), wire type LEN, length 9, \"WIDGET-12\"",
        &bytes,
    );
    let item = client
        .get_by_sku(&ctx, pim::SKU.into())
        .await
        .map_err(|e| format!("{e:?}"))?;
    println!("< 200, grpc-status 0");
    println!("  {}", pim::show_item(&item));
    println!();
    expect("the demo item", item == pim::item())?;

    println!("> POST /pim.ItemCatalog/get_by_sku  (sku \"NOPE\")");
    let r = client.get_by_sku(&ctx, "NOPE".into()).await;
    match &r {
        Err(CallError::Contract(e)) => {
            println!(
                "< 200, grpc-status 0: the reply holds the contract error (field 2), not a status"
            );
            println!("  Error {{ code: {:?}, message: {:?} }}", e.code, e.message);
        }
        other => return Err(format!("expected a contract error, got {other:?}")),
    }
    Ok(())
}

fn json_post(path: &str, body: &str) -> ClientRequest {
    let mut r = ClientRequest::get(path, "demo-rpc");
    r.method = "POST".into();
    r.headers
        .push(("content-type".into(), "application/json".into()));
    r.body = ClientBody::Bytes(body.as_bytes().to_vec());
    r
}

async fn scene_json<R: Runtime>(rt: &R, a: SocketAddr) -> Result<(), String> {
    heading(
        2,
        "the JSON debug mode over HTTP/1.1: a 200, and a contract error as problem details",
    );
    let mut h1 = H1Client::connect(rt, a).await.map_err(|e| e.to_string())?;
    let item_id = pim::ITEM_ID;
    let calls = [
        (
            "/pim.ItemCatalog/get_by_sku",
            "{\"sku\":\"WIDGET-12\"}".to_string(),
            200,
            "\"sku\":\"WIDGET-12\"",
        ),
        (
            "/pim.ItemCatalog/convert",
            format!(
                "{{\"item_id\":{{\"value\":\"{item_id}\"}},\"quantity\":\"37\",\"from\":\"EA\",\"to\":\"CASE\"}}"
            ),
            200,
            "\"converted_quantity\":\"3.083333\"",
        ),
        (
            "/pim.ItemCatalog/get_by_sku",
            "{\"sku\":\"NOPE\"}".to_string(),
            422,
            "\"code\":\"rpc-contract-error\"",
        ),
        (
            "/pim.ItemCatalog/get_by_sku",
            "{\"sku\":7}".to_string(),
            400,
            "\"code\":\"rpc-invalid-argument\"",
        ),
    ];
    for (path, body, status, contains) in calls {
        println!("> POST {path} (HTTP/1.1)  content-type: application/json");
        println!(">   {body}");
        let r = h1
            .send(&json_post(path, &body))
            .await
            .map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&r.body).to_string();
        println!(
            "< {} {}  content-type: {}",
            r.status,
            arch_http::reason(r.status),
            r.headers.get_str("content-type").unwrap_or("")
        );
        println!("<   {text}");
        println!();
        expect(
            &format!("{status} with {contains}"),
            r.status == status && text.contains(contains),
        )?;
    }
    Ok(())
}

async fn scene_versions<R: Runtime>(
    rt: &R,
    v1: SocketAddr,
    seen: &Arc<Seen>,
) -> Result<(), String> {
    heading(3, "contract versions: sample 1.1.0 and 1.0.0, both ways");
    let svc2 = start(
        rt,
        Demo {
            seen: Arc::clone(seen),
            v2: true,
        },
        local_options(),
    )
    .map_err(|e| e.to_string())?;
    println!(
        "a sample 1.1.0 server is listening on {}; find has a new parameter, 3: exact: boolean?",
        svc2.addr
    );
    println!();
    let ctx = CallContext::new();

    println!("> a 1.1.0 client calls the 1.0.0 server: find(\"x\", 7, exact: true)");
    let q = sample_v2_wire::CatalogFindRequest {
        name: "x".into(),
        limit: Some(7),
        exact: Some(true),
    };
    let bytes = encode(&sample_v2_wire::CatalogFindRequestCodec, &q).map_err(|e| e.to_string())?;
    print_message(
        "request: fields 1, 2 and the new field 3 (the last two bytes, 18 01)",
        &bytes,
    );
    let client2 = sample_v2_wire::CatalogClient::new(connect(rt, v1).await?);
    let r = client2.find(&ctx, "x".into(), Some(7), Some(true)).await;
    println!(
        "< {:?}   (the 1.0.0 server skipped field 3 it does not know)",
        r.as_ref().map(|m| m.as_ref().map(sample::show))
    );
    println!();
    expect("7 USD", r == Ok(Some(sample::money("7", "USD"))))?;

    println!("> a 1.0.0 client calls the 1.1.0 server: find(\"x\", 7)");
    let q = sample_v1_wire::CatalogFindRequest {
        name: "x".into(),
        limit: Some(7),
    };
    let bytes = encode(&sample_v1_wire::CatalogFindRequestCodec, &q).map_err(|e| e.to_string())?;
    print_message("request: fields 1 and 2 only", &bytes);
    let client1 = sample_v1_wire::CatalogClient::new(connect(rt, svc2.addr).await?);
    let r = client1.find(&ctx, "x".into(), Some(7)).await;
    println!(
        "< {:?}   (the 1.1.0 server read the missing field 3 as absent)",
        r.as_ref().map(|m| m.as_ref().map(sample::show))
    );
    expect("7 USD", r == Ok(Some(sample::money("7", "USD"))))?;
    svc2.stop().await.map_err(|e| e.to_string())?;
    Ok(())
}

async fn scene_streams<R: Runtime>(rt: &R, a: SocketAddr) -> Result<(), String> {
    heading(
        4,
        "streams: server streaming, a contract error before the stream, and client streaming",
    );
    let client = sample_v1_wire::CatalogClient::new(connect(rt, a).await?);
    let ctx = CallContext::new();

    println!("> watch(\"EUR\")   -> stream Money");
    let mut items = client
        .watch(&ctx, "EUR".into())
        .await
        .map_err(|f| f.to_string())?;
    let mut n = 0;
    while let Some(m) = items.next().await {
        println!("<   item {}", sample::show(&m.map_err(|f| f.to_string())?));
        n += 1;
    }
    drop(items);
    println!("<   end of stream, grpc-status 0");
    expect("3 items", n == 3)?;
    println!();

    println!("> follow(\"missing\")   -> stream Money ! CatalogError");
    let r = client.follow(&ctx, "missing".into()).await.err();
    println!("<   the head message holds the contract error: {r:?}");
    expect(
        "the contract error",
        matches!(r, Some(CallError::Contract(_))),
    )?;
    println!();

    println!("> follow(\"broken\")");
    let mut items = client
        .follow(&ctx, "broken".into())
        .await
        .map_err(|e| format!("{e:?}"))?;
    let mut last = None;
    while let Some(m) = items.next().await {
        match m {
            Ok(m) => println!("<   item {}", sample::show(&m)),
            Err(f) => {
                println!("<   the stream ends with a status: {f}");
                last = Some(f.status);
            }
        }
    }
    drop(items);
    expect(
        "UNAVAILABLE after the items",
        last == Some(Status::UNAVAILABLE),
    )?;
    println!();

    println!("> upload(stream Money)   -> int64");
    let mut up = client.upload(&ctx).await.map_err(|f| f.to_string())?;
    for i in 1..=5 {
        let m = sample::money(&i.to_string(), "EUR");
        println!(">   item {}", sample::show(&m));
        up.items().send(m).await.map_err(|f| f.to_string())?;
    }
    let count = up.finish().await.map_err(|f| f.to_string())?;
    println!("<   {count}");
    expect("5", count == 5)
}

async fn scene_cancel<R: Runtime>(rt: &R, a: SocketAddr, seen: &Arc<Seen>) -> Result<(), String> {
    heading(
        5,
        "a missed deadline and a cancelled call, each dropping the server's handler",
    );
    let client = Rc::new(sample_v1_wire::CatalogClient::new(connect(rt, a).await?));

    println!("> find(\"slow\") with a 200 ms deadline (sent as grpc-timeout)");
    let ctx = CallContext::new().with_deadline(rt.now() + Duration::from_millis(200));
    let started = rt.now();
    let r = client.find(&ctx, "slow".into(), None).await;
    let took = rt.now() - started;
    rt.sleep(Duration::from_millis(50)).await;
    println!(
        "< {}  after {} ms",
        r.as_ref()
            .err()
            .map(ToString::to_string)
            .unwrap_or_default(),
        took.as_millis()
    );
    expect(
        "DEADLINE_EXCEEDED",
        matches!(&r, Err(f) if f.status == Status::DEADLINE_EXCEEDED),
    )?;
    expect(
        "one handler dropped",
        seen.dropped.load(Ordering::SeqCst) == 1,
    )?;
    println!();

    println!("> find(\"slow\"), cancelled by the caller after 100 ms");
    let cancel = Cancel::new();
    let call = {
        let c = Rc::clone(&client);
        let cancel = cancel.clone();
        rt.spawn(async move {
            let ctx = CallContext::new().with_cancel(cancel);
            c.find(&ctx, "slow".into(), None).await
        })
    };
    rt.sleep(Duration::from_millis(100)).await;
    cancel.fire();
    let r = call.await.map_err(|e| format!("{e:?}"))?;
    rt.sleep(Duration::from_millis(50)).await;
    println!(
        "< {}",
        r.as_ref()
            .err()
            .map(ToString::to_string)
            .unwrap_or_default()
    );
    expect(
        "CANCELLED",
        matches!(&r, Err(f) if f.status == Status::CANCELLED),
    )?;
    expect(
        "two handlers dropped",
        seen.dropped.load(Ordering::SeqCst) == 2,
    )?;
    println!();
    println!(
        "the server dropped {} handlers, {} with their cancellation signal fired; the connection still serves calls:",
        seen.dropped.load(Ordering::SeqCst),
        seen.cancelled.load(Ordering::SeqCst)
    );
    let r = client.ping(&CallContext::new()).await;
    println!("> ping()  < {r:?}");
    expect("ping", r.is_ok())
}

/// The C# demo's `.dll`: `CROSSDOCK_RPC_DEMO_CS`, or the debug build under `demos/Crossdock.Rpc.Demo`.
fn cs_demo() -> Result<PathBuf, String> {
    let path = match std::env::var_os("CROSSDOCK_RPC_DEMO_CS") {
        Some(p) => PathBuf::from(p),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../demos/Crossdock.Rpc.Demo/bin/Debug/net10.0/Crossdock.Rpc.Demo.dll"),
    };
    if path.is_file() {
        Ok(path)
    } else {
        Err(format!(
            "the C# demo is not built at {}: run `dotnet build demos/Crossdock.Rpc.Demo`, or set CROSSDOCK_RPC_DEMO_CS",
            path.display()
        ))
    }
}

/// Kills the child process when dropped.
struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn cross_language() -> Result<(), String> {
    heading(
        6,
        "C# and Rust: PIM's ItemCatalog, each language calling the other",
    );
    let dll = cs_demo()?;

    // The C# server, called by the Rust client.
    let mut child = Child(
        Command::new("dotnet")
            .arg(&dll)
            .args(["serve", "--port", "0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("cannot start dotnet: {e}"))?,
    );
    let out = child.0.stdout.take().ok_or("no stdout")?;
    let mut lines = BufReader::new(out).lines();
    let addr = loop {
        let line = lines
            .next()
            .ok_or("the C# demo ended before it listened")?
            .map_err(|e| e.to_string())?;
        println!("  [C#] {line}");
        if let Some(rest) = line.split("binary (HTTP/2): ").nth(1) {
            break parse_addr(&["--addr".into(), rest.trim().into()])?;
        }
    };
    println!();
    println!("--- the Rust client calls the C# server at {addr}");
    RealRuntime::block_on(config(), move |rt| async move {
        let ch = connect(&rt, addr).await?;
        pim::calls(&ItemCatalogClient::new(ch)).await
    })
    .map_err(|e| e.to_string())??;
    drop(child);
    println!();

    // The Rust server, called by the C# client.
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    let server = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            RealRuntime::block_on(config(), move |rt| async move {
                let svc = start(
                    &rt,
                    Demo {
                        seen: Arc::default(),
                        v2: false,
                    },
                    local_options(),
                )
                .map_err(|e| e.to_string())?;
                let _ = tx.send(svc.addr);
                while !stop.load(Ordering::SeqCst) {
                    rt.sleep(Duration::from_millis(20)).await;
                }
                svc.stop().await.map_err(|e| e.to_string())
            })
            .map_err(|e| e.to_string())
        })
    };
    let addr = rx
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| "the Rust server did not start".to_string())?;
    println!("--- the C# client calls the Rust server at {addr}");
    let status = Command::new("dotnet")
        .arg(&dll)
        .args(["call", "--addr", &format!("http://{addr}")])
        .status()
        .map_err(|e| format!("cannot start dotnet: {e}"))?;
    stop.store(true, Ordering::SeqCst);
    server
        .join()
        .map_err(|_| "the Rust server panicked".to_string())???;
    println!();
    expect("the C# client's checks", status.success())
}
