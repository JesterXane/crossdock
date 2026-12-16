//! `arch-registry`: the service registry from the command line (ARCH 11, JAM-678; wiki ARCH-Registry-Format, "The
//! admin view", decision 14).
//!
//! ```text
//! arch-registry status <manifest>                        the registry as one node sees it, grouped
//! arch-registry override <manifest> <instance id> on|off  sets or clears an instance's OUT_OF_SERVICE override
//! ```
//!
//! Each command asks the nodes of the manifest's `registry:` block in order, and uses the first that answers within
//! 1 s. Exit codes: 0 done, 1 no node answered or the node refused, 2 usage or an unreadable manifest.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::future::Future;
use std::io::Write;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::Path;
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use arch_http::client::{ClientRequest, H1Client};
use arch_json::Value;
use arch_resilience::{Metrics, ResilientChannel};
use arch_rpc::RpcChannel;
use arch_wire::{CallContext, CallError};
use contract_registry_wire::RegistryClient;
use crossdb_rt::{RealRuntime, Runtime, RuntimeConfig};

/// How long the CLI waits for one node (decision 38's deadline).
pub const NODE_TIMEOUT: Duration = Duration::from_secs(1);

const USAGE: &str = "usage:\n  arch-registry status <manifest>\n  arch-registry override <manifest> <instance id> on|off";

/// Runs the CLI on `args` (without the program name) and returns its exit code.
pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let (command, manifest, rest) = match a.as_slice() {
        ["status", m] => ("status", *m, None),
        ["override", m, id, v @ ("on" | "off")] => {
            ("override", *m, Some((id.to_string(), *v == "on")))
        }
        _ => {
            let _ = writeln!(err, "{USAGE}");
            return 2;
        }
    };
    let nodes = match nodes(Path::new(manifest)) {
        Ok(n) => n,
        Err(e) => {
            let _ = writeln!(err, "arch-registry: {e}");
            return 2;
        }
    };
    let config = RuntimeConfig {
        cores: 1,
        ..RuntimeConfig::default()
    };
    let result = RealRuntime::block_on(config, move |rt| async move {
        match rest {
            None => status(&rt, &nodes).await,
            Some((id, on)) => set_override(&rt, &nodes, id, on).await,
        }
    });
    match result {
        Ok(Ok(text)) => {
            let _ = out.write_all(text.as_bytes());
            0
        }
        Ok(Err(e)) => {
            let _ = writeln!(err, "arch-registry {command}: {e}");
            1
        }
        Err(e) => {
            let _ = writeln!(err, "arch-registry: the runtime failed: {e}");
            1
        }
    }
}

/// The addresses of the manifest's registry nodes, in order.
pub fn nodes(manifest: &Path) -> Result<Vec<String>, String> {
    let t = arch_topology::read(manifest).map_err(|e| format!("{}:{e}", manifest.display()))?;
    let r = t.registry.ok_or_else(|| {
        format!(
            "{} has no registry block (format {}; the registry needs format 3)",
            manifest.display(),
            t.format
        )
    })?;
    Ok(r.nodes.into_iter().map(|n| n.listen).collect())
}

fn resolve(address: &str) -> Result<SocketAddr, String> {
    address
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {address}: {e}"))?
        .next()
        .ok_or_else(|| format!("{address} resolves to no address"))
}

/// `fut`, or `None` once `limit` has passed.
async fn within<R: Runtime, T>(rt: &R, limit: Duration, fut: impl Future<Output = T>) -> Option<T> {
    let mut fut = pin!(fut);
    let mut timer = pin!(rt.sleep(limit));
    std::future::poll_fn(|cx| {
        if let Poll::Ready(v) = fut.as_mut().poll(cx) {
            return Poll::Ready(Some(v));
        }
        timer.as_mut().poll(cx).map(|()| None)
    })
    .await
}

async fn view<R: Runtime>(rt: &R, address: &str) -> Result<Value, String> {
    let addr = resolve(address)?;
    let get = async {
        let mut c = H1Client::connect(rt, addr)
            .await
            .map_err(|e| e.to_string())?;
        c.send(&ClientRequest::get("/registry/v1/view", address))
            .await
            .map_err(|e| e.to_string())
    };
    let r = within(rt, NODE_TIMEOUT, get)
        .await
        .ok_or_else(|| "no answer within 1 s".to_string())??;
    if r.status != 200 {
        return Err(format!("answered {}", r.status));
    }
    arch_json::parse(&r.body, &arch_json::Limits::default())
        .map_err(|e| format!("a view that is not JSON: {e}"))
}

async fn status<R: Runtime>(rt: &R, nodes: &[String]) -> Result<String, String> {
    let mut tried = Vec::new();
    for address in nodes {
        match view(rt, address).await {
            Ok(v) => return render(address, &v),
            Err(e) => tried.push(format!("{address}: {e}")),
        }
    }
    Err(format!(
        "no registry node answered:\n  {}",
        tried.join("\n  ")
    ))
}

/// The view as one table grouped by service, zone, build and effective status (wiki "The admin view").
pub fn render(address: &str, v: &Value) -> Result<String, String> {
    let bad = || "the view lacks a field of ARCH-Registry-Format's admin view".to_string();
    let n = |k: &str| v.get(k).and_then(Value::as_u64).ok_or_else(bad);
    let b = |k: &str| v.get(k).and_then(Value::as_bool).ok_or_else(bad);
    let mut out = format!(
        "node {} ({address}): self-preservation {}, expected {}, threshold {}, last window renewals {}{}\n",
        n("node")?,
        if b("selfPreservation")? { "on" } else { "off" },
        n("expected")?,
        n("threshold")?,
        n("lastWindowRenewals")?,
        if b("syncing")? { ", syncing" } else { "" },
    );
    let mut groups: BTreeMap<[String; 4], Vec<String>> = BTreeMap::new();
    for i in v
        .get("instances")
        .and_then(Value::as_array)
        .ok_or_else(bad)?
    {
        let s = |k: &str| {
            i.get(k)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(bad)
        };
        groups
            .entry([
                s("service")?,
                s("zone")?,
                s("build")?,
                s("effectiveStatus")?,
            ])
            .or_default()
            .push(s("address")?);
    }
    let header = ["SERVICE", "ZONE", "BUILD", "STATUS", "COUNT", "ADDRESSES"];
    let rows: Vec<[String; 6]> = groups
        .into_iter()
        .map(|([service, zone, build, status], addrs)| {
            [
                service,
                zone,
                build,
                status,
                addrs.len().to_string(),
                addrs.join(", "),
            ]
        })
        .collect();
    let mut width = header.map(str::len);
    for r in &rows {
        for (w, c) in width.iter_mut().zip(r) {
            *w = (*w).max(c.len());
        }
    }
    let line = |cells: [&str; 6]| {
        let mut s = String::new();
        for (k, c) in cells.iter().enumerate() {
            if k == 5 {
                s.push_str(c);
            } else {
                s.push_str(&format!("{c:<w$}  ", w = width[k]));
            }
        }
        s.trim_end().to_string() + "\n"
    };
    out.push_str(&line(header));
    for r in &rows {
        out.push_str(&line(r.each_ref().map(String::as_str)));
    }
    if rows.is_empty() {
        out.push_str("(no instances)\n");
    }
    Ok(out)
}

async fn set_override<R: Runtime>(
    rt: &R,
    nodes: &[String],
    id: String,
    on: bool,
) -> Result<String, String> {
    let mut tried = Vec::new();
    for address in nodes {
        let addr = match resolve(address) {
            Ok(a) => a,
            Err(e) => {
                tried.push(format!("{address}: {e}"));
                continue;
            }
        };
        let channel = match within(
            rt,
            NODE_TIMEOUT,
            RpcChannel::connect(rt, addr, address, arch_rpc::Options::default()),
        )
        .await
        {
            Some(Ok(c)) => c,
            Some(Err(e)) => {
                tried.push(format!("{address}: {e}"));
                continue;
            }
            None => {
                tried.push(format!("{address}: no answer within 1 s"));
                continue;
            }
        };
        let channel = ResilientChannel::new(
            rt,
            channel,
            "registry",
            &arch_resilience::policies::REGISTRY,
            Metrics::default(),
        );
        let client = RegistryClient::new(channel);
        let ctx = CallContext::new().with_deadline(rt.now() + NODE_TIMEOUT);
        // arch-chatty: allow one call per registry node in turn, until one answers (failover)
        match client.set_override(&ctx, id.clone(), on, None, false).await {
            Ok(changed) => {
                return Ok(format!(
                    "{id}: override {} on node {address}{}\n",
                    if on {
                        "set to OUT_OF_SERVICE"
                    } else {
                        "cleared"
                    },
                    if changed { "" } else { " (no change)" }
                ));
            }
            Err(CallError::Contract(e)) => return Err(format!("{address} refused: {}", e.message)),
            Err(CallError::Status(f)) => tried.push(format!("{address}: {}", f.message)),
        }
    }
    Err(format!(
        "no registry node answered:\n  {}",
        tried.join("\n  ")
    ))
}
