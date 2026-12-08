//! The shared I/O test suite (DB 3, JAM-730): the same workloads, written once against `Runtime`, run on every
//! reactor this OS has: `Auto`, the forced native reactor (io_uring on Linux, IOCP on Windows) and the forced
//! thread-pool fallback. The simulator runs them too, in `sim.rs`.
#![cfg(not(miri))]
#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crossdb_rt::sim::workloads;
use crossdb_rt::{Buf, ReactorChoice, ReactorKind, RealRuntime, Runtime, RuntimeConfig};
use crossdb_sys::events::{EventSink, RecordingSink};

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("runtime_suite")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Every reactor choice this OS supports, with the reactor it must produce.
fn choices() -> Vec<(ReactorChoice, ReactorKind)> {
    let mut v = vec![(ReactorChoice::Fallback, ReactorKind::Fallback)];
    #[cfg(target_os = "linux")]
    {
        v.push((ReactorChoice::IoUring, ReactorKind::IoUring));
        v.push((ReactorChoice::Auto, ReactorKind::IoUring));
    }
    #[cfg(windows)]
    {
        v.push((ReactorChoice::Iocp, ReactorKind::Iocp));
        v.push((ReactorChoice::Auto, ReactorKind::Iocp));
    }
    v
}

fn config(choice: ReactorChoice, cores: usize) -> RuntimeConfig {
    RuntimeConfig {
        cores,
        reactor: choice,
        blocking_threads: 4,
        ..RuntimeConfig::default()
    }
}

#[test]
fn the_timers_workload_runs_on_every_reactor() {
    for (choice, kind) in choices() {
        let (log, reactor) = RealRuntime::block_on(config(choice, 1), |rt| async move {
            let kind = rt.reactor();
            (workloads::timers(rt).await, kind)
        })
        .unwrap();
        let log = log.unwrap();
        assert_eq!(reactor, kind, "{choice:?}");
        // The yields interleave in FIFO order; the sleepers' order depends on timing within a tick.
        let yields: Vec<&String> = log.iter().filter(|l| l.starts_with("yield")).collect();
        assert_eq!(
            yields,
            [
                "yield a0", "yield b0", "yield a1", "yield b1", "yield a2", "yield b2"
            ]
        );
        let mut woke: Vec<&String> = log.iter().filter(|l| l.starts_with("woke")).collect();
        woke.sort();
        assert_eq!(
            woke,
            ["woke 0", "woke 1", "woke 2", "woke 3", "woke 4"],
            "{choice:?}"
        );
        assert_eq!(log.last().unwrap(), "aborted forever");
    }
}

#[test]
fn the_mixed_workload_runs_on_every_reactor_and_core_count() {
    for (choice, kind) in choices() {
        for cores in [1, 2, 4] {
            let dir = scratch(&format!("mixed-{}-{cores}", kind.label()));
            let d = dir.clone();
            let (log, metrics) =
                RealRuntime::block_on(config(choice, cores), move |rt| async move {
                    let log = workloads::mixed(rt.clone(), &d).await;
                    (log, rt.metrics())
                })
                .unwrap();
            let log = log.unwrap_or_else(|e| panic!("{choice:?} {cores} cores: {e}"));
            let sum: usize = (0..cores).map(|c| c * 10).sum();
            assert_eq!(
                log,
                [
                    "write+sync 4096".to_string(),
                    "write 4096".into(),
                    "read 8192 match=true".into(),
                    "len 8192".into(),
                    "read at end 0".into(),
                    "echo hello crossdb 0".into(),
                    "echo hello crossdb 1".into(),
                    "echo hello crossdb 2".into(),
                    format!("cores {cores} sum {sum}"),
                    "receive cancelled".into(),
                ],
                "{choice:?} {cores} cores"
            );
            assert_eq!(metrics.cores.len(), cores);
            let total = metrics.total();
            assert!(total.io_submitted >= 10, "{total:?}");
            assert!(total.tasks_spawned >= 4);
            assert!(metrics.cores.iter().all(|c| c.reactor == kind));
            if cores > 1 {
                assert!(total.messages_sent >= cores as u64 - 1);
                assert_eq!(total.messages_sent, total.messages_received);
            }
        }
    }
}

#[test]
fn events_report_the_probe_and_the_choice() {
    let sink = Arc::new(RecordingSink::new());
    let cfg = RuntimeConfig {
        events: Arc::clone(&sink) as Arc<dyn EventSink>,
        ..config(ReactorChoice::Auto, 2)
    };
    RealRuntime::block_on(cfg, |_| async {}).unwrap();
    let names = sink.names();
    assert!(names.contains(&"runtime.reactor"), "{names:?}");
    #[cfg(any(target_os = "linux", windows))]
    assert_eq!(names[0], "runtime.probe");
    assert!(names.contains(&"prims.dispatch"), "{names:?}");
    let line = sink
        .events()
        .into_iter()
        .find(|e| e.name() == "runtime.reactor")
        .unwrap()
        .kv_line();
    assert!(line.contains("requested=auto cores=2"), "{line}");

    let sink = Arc::new(RecordingSink::new());
    let cfg = RuntimeConfig {
        events: Arc::clone(&sink) as Arc<dyn EventSink>,
        ..config(ReactorChoice::Fallback, 1)
    };
    RealRuntime::block_on(cfg, |_| async {}).unwrap();
    assert_eq!(
        sink.names(),
        ["prims.dispatch", "runtime.reactor"],
        "a forced fallback probes no I/O interface; the SIMD dispatch is still reported"
    );
    let probe_sink = RecordingSink::new();
    let (kind, _) = RealRuntime::probe(&probe_sink);
    assert!(probe_sink.names().contains(&"prims.dispatch"));
    assert_ne!(kind, ReactorKind::Simulated);
}

#[test]
fn sleeping_parks_the_core_instead_of_spinning() {
    for (choice, _) in choices() {
        let (elapsed, polls) = RealRuntime::block_on(config(choice, 1), |rt| async move {
            let start = rt.now();
            rt.sleep(Duration::from_millis(30)).await;
            (rt.now() - start, rt.metrics().total().polls)
        })
        .unwrap();
        assert!(
            elapsed >= Duration::from_millis(30),
            "{choice:?} woke early: {elapsed:?}"
        );
        // One poll to start the sleep, one when it fires (plus nothing else: no busy loop).
        assert!(polls <= 3, "{choice:?}: {polls} polls");
    }
}

#[test]
fn remote_wakes_reach_a_parked_core() {
    // Core 1 parks waiting on a value that core 0 sends after a delay; the wake crosses threads through the
    // reactor's nudge (eventfd, IOCP packet or unpark).
    for (choice, _) in choices() {
        let got = RealRuntime::block_on(config(choice, 2), |rt| async move {
            let (tx, rx) = std::sync::mpsc::channel::<u32>();
            let remote = rt.submit_to(1, move |rt| async move {
                rt.sleep(Duration::from_millis(5)).await;
                tx.send(7).unwrap();
                41
            });
            let v = remote.await.unwrap();
            (v + 1, rx.recv().unwrap())
        })
        .unwrap();
        assert_eq!(got, (42, 7), "{choice:?}");
    }
}

#[test]
fn many_messages_overflow_the_rings_and_all_arrive() {
    let cfg = RuntimeConfig {
        message_capacity: 4,
        ..config(ReactorChoice::Fallback, 2)
    };
    let sum = RealRuntime::block_on(cfg, |rt| async move {
        let handles: Vec<_> = (0..200u64)
            .map(|i| rt.submit_to(1, move |_| async move { i }))
            .collect();
        let mut sum = 0;
        for h in handles {
            sum += h.await.unwrap();
        }
        sum
    })
    .unwrap();
    assert_eq!(sum, (0..200).sum::<u64>());
}

#[test]
fn a_forced_reactor_that_is_missing_is_an_error() {
    #[cfg(not(target_os = "linux"))]
    {
        let e = RealRuntime::block_on(config(ReactorChoice::IoUring, 1), |_| async {})
            .err()
            .unwrap();
        assert!(e.to_string().contains("io_uring"), "{e}");
    }
    #[cfg(not(windows))]
    {
        let e = RealRuntime::block_on(config(ReactorChoice::Iocp, 1), |_| async {})
            .err()
            .unwrap();
        assert!(e.to_string().contains("IOCP"), "{e}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn io_uring_uses_registered_buffers_and_files() {
    use crossdb_rt::{Create, OpenOptions};
    let dir = scratch("registered");
    let cfg = RuntimeConfig {
        registered_buffers: 4,
        registered_buffer_size: 4096,
        ..config(ReactorChoice::IoUring, 1)
    };
    let ok = RealRuntime::block_on(cfg, move |rt| async move {
        let file = rt
            .open(
                &dir.join("fixed.dat"),
                &OpenOptions::read_write()
                    .create(Create::Truncate)
                    .direct(true),
            )
            .unwrap();
        assert!(
            file.registered_slot().is_some(),
            "the file took a registered slot"
        );
        let mut buf = rt.registered_buffer().expect("a registered buffer");
        assert!(buf.is_registered());
        buf.fill(0x5A);
        let (res, buf) = rt.write_at_and_sync(&file, buf, 0).await;
        assert_eq!(res.unwrap(), 4096);
        assert!(buf.is_registered(), "the buffer comes back registered");
        drop(buf);
        let read = rt.registered_buffer().unwrap();
        let (res, read) = rt.read_at(&file, read, 0).await;
        assert_eq!(res.unwrap(), 4096);
        read.iter().all(|&b| b == 0x5A)
    })
    .unwrap();
    assert!(ok);
}

#[test]
fn dropping_an_unpolled_operation_does_nothing() {
    for (choice, _) in choices() {
        let dir = scratch(&format!("unpolled-{}", choice.label()));
        RealRuntime::block_on(config(choice, 1), move |rt| async move {
            let file = rt
                .open(&dir.join("x"), &crossdb_rt::OpenOptions::read_write())
                .unwrap();
            let fut = rt.write_at(&file, Buf::from(vec![1; 8]), 0);
            drop(fut);
            assert_eq!(rt.file_len(&file).unwrap(), 0, "never submitted");
            assert_eq!(rt.metrics().total().io_submitted, 0);
        })
        .unwrap();
    }
}
