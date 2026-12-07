//! Workloads written once against [`Runtime`], run on every runtime: on [`crate::SimRuntime`] they make the golden
//! traces; on [`crate::RealRuntime`] they are the shared I/O test suite, once per reactor.
//!
//! Each returns a log of what it observed. On the simulator the log is part of the deterministic result; on the
//! real runtime the tests check the facts in it that do not depend on timing.

use std::cell::RefCell;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use crate::{Buf, Create, JoinError, OpenOptions, Runtime, recv_exact, send_all, yield_now};

fn other(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

/// Timers, spawning, yielding and abort, on one core.
///
/// Five tasks sleep 1 to 5 ms (task `i` sleeps `5 - i` ms, so they wake in reverse spawn order) and log their
/// index; a sixth sleeps for an hour and is aborted; two more yield to each other three times.
pub async fn timers<R: Runtime>(rt: R) -> io::Result<Vec<String>> {
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut sleepers = Vec::new();
    for i in 0..5u64 {
        let rt2 = rt.clone();
        let log = Rc::clone(&log);
        sleepers.push(rt.spawn(async move {
            rt2.sleep(Duration::from_millis(5 - i)).await;
            log.borrow_mut().push(format!("woke {i}"));
        }));
    }
    let rt2 = rt.clone();
    let forever = rt.spawn(async move { rt2.sleep(Duration::from_secs(3600)).await });
    let mut yielders = Vec::new();
    for name in ["a", "b"] {
        let log = Rc::clone(&log);
        yielders.push(rt.spawn(async move {
            for round in 0..3 {
                log.borrow_mut().push(format!("yield {name}{round}"));
                yield_now().await;
            }
        }));
    }
    for h in yielders {
        h.await.map_err(other)?;
    }
    for h in sleepers {
        h.await.map_err(other)?;
    }
    forever.abort();
    match forever.await {
        Err(JoinError::Aborted) => log.borrow_mut().push("aborted forever".into()),
        other => {
            return Err(io::Error::other(format!(
                "abort did not stop the task: {other:?}"
            )));
        }
    }
    let out = log.borrow().clone();
    Ok(out)
}

async fn echo_server<R: Runtime>(rt: R, listener: R::Listener) -> io::Result<()> {
    loop {
        let stream = rt.accept(&listener).await?;
        let rt2 = rt.clone();
        rt.spawn(async move {
            loop {
                let (res, buf) = rt2.recv(&stream, Buf::zeroed(256)).await;
                match res {
                    Ok(0) | Err(_) => return,
                    Ok(n) => {
                        if send_all(&rt2, &stream, &buf[..n]).await.is_err() {
                            return;
                        }
                    }
                }
            }
        });
    }
}

/// Starts an echo server on `core`, returning its address.
pub async fn start_echo<R: Runtime>(rt: &R, core: usize) -> io::Result<SocketAddr> {
    rt.submit_to(core, |rt: R| async move {
        let listener = rt.listen("127.0.0.1:0".parse().expect("a socket address"))?;
        let addr = rt.listener_addr(&listener)?;
        let rt2 = rt.clone();
        rt.spawn(async move {
            let _ = echo_server(rt2, listener).await;
        });
        Ok::<SocketAddr, io::Error>(addr)
    })
    .await
    .map_err(other)?
}

/// Files, TCP, cross-core messages and cancellation, on every core.
///
/// 1. Writes two 4 KiB blocks to `dir/mixed.dat` (the first with a linked write-then-flush), flushes, reads all
///    8 KiB back and checks them.
/// 2. Starts an echo server on the last core and sends three messages to it from core 0.
/// 3. Asks every core for `core * 10` through [`Runtime::submit_to`].
/// 4. Starts a receive that can never complete, aborts its task after 1 ms, and checks the abort.
pub async fn mixed<R: Runtime>(rt: R, dir: &Path) -> io::Result<Vec<String>> {
    let mut log = Vec::new();

    // 1. Files.
    let path = dir.join("mixed.dat");
    let options = OpenOptions::read_write().create(Create::Truncate);
    let file = rt.open(&path, &options)?;
    let block = |seed: u8| -> Vec<u8> {
        (0..4096u32)
            .map(|i| (i as u8).wrapping_mul(7).wrapping_add(seed))
            .collect()
    };
    let (res, _) = rt.write_at_and_sync(&file, Buf::from(block(1)), 0).await;
    log.push(format!("write+sync {}", res?));
    let (res, _) = rt.write_at(&file, Buf::from(block(2)), 4096).await;
    log.push(format!("write {}", res?));
    rt.sync(&file, false).await?;
    let (res, buf) = rt.read_at(&file, Buf::zeroed(8192), 0).await;
    let n = res?;
    let ok = n == 8192 && buf[..4096] == block(1)[..] && buf[4096..] == block(2)[..];
    log.push(format!("read {n} match={ok}"));
    if !ok {
        return Err(io::Error::other("file contents differ"));
    }
    log.push(format!("len {}", rt.file_len(&file)?));
    let (res, _) = rt.read_at(&file, Buf::zeroed(16), 8192).await;
    log.push(format!("read at end {}", res?));

    // 2. TCP echo across cores.
    let server_core = rt.cores() - 1;
    let addr = start_echo(&rt, server_core).await?;
    let stream = rt.connect(addr).await?;
    for round in 0..3 {
        let msg = format!("hello crossdb {round}");
        send_all(&rt, &stream, msg.as_bytes()).await?;
        let back = recv_exact(&rt, &stream, msg.len()).await?;
        log.push(format!("echo {}", String::from_utf8_lossy(&back)));
    }
    drop(stream);

    // 3. Every core answers.
    let mut answers = Vec::new();
    for core in 0..rt.cores() {
        answers.push(rt.submit_to(core, move |rt: R| async move { rt.core() * 10 }));
    }
    let mut sum = 0;
    for a in answers {
        sum += a.await.map_err(other)?;
    }
    log.push(format!("cores {} sum {sum}", rt.cores()));

    // 4. Cancel a receive that would wait forever.
    let quiet = rt.connect(addr).await?;
    let rt2 = rt.clone();
    let waiting = rt.spawn(async move {
        let (res, _) = rt2.recv(&quiet, Buf::zeroed(8)).await;
        res
    });
    rt.sleep(Duration::from_millis(1)).await;
    waiting.abort();
    match waiting.await {
        Err(JoinError::Aborted) => log.push("receive cancelled".into()),
        other => {
            return Err(io::Error::other(format!(
                "the receive was not cancelled: {other:?}"
            )));
        }
    }
    Ok(log)
}

/// The named workloads with golden traces: name, seed, cores.
pub const GOLDEN: &[(&str, u64, usize)] = &[("timers", 1, 1), ("mixed", 7, 2), ("mixed", 8, 4)];

/// Runs a named workload on the simulator.
pub fn run_named(
    name: &str,
    seed: u64,
    cores: usize,
) -> crate::sim::SimOutcome<io::Result<Vec<String>>> {
    let config = crate::SimConfig {
        seed,
        cores,
        ..crate::SimConfig::default()
    };
    match name {
        "timers" => crate::SimRuntime::run(config, timers),
        "mixed" => crate::SimRuntime::run(
            config,
            |rt| async move { mixed(rt, Path::new("sim")).await },
        ),
        other => panic!("unknown workload {other}"),
    }
}

/// The golden file name of a workload run: `<name>-seed<seed>-cores<cores>.cdbtrace`.
pub fn golden_name(name: &str, seed: u64, cores: usize) -> String {
    format!("{name}-seed{seed}-cores{cores}.cdbtrace")
}
