//! The deterministic runtime (DB 3, JAM-730): the same seed gives the same run, byte for byte; the shared workloads
//! give the same results as on the real reactors; deadlocks and runaway loops are caught.
#![forbid(unsafe_code)]

use std::path::Path;
use std::time::{Duration, Instant};

use crossdb_rt::sim::{SimError, workloads};
use crossdb_rt::trace::{self, Kind};
use crossdb_rt::{Buf, Runtime, SimConfig, SimRuntime, yield_now};

#[test]
fn the_same_seed_replays_the_same_trace() {
    for &(name, seed, cores) in workloads::GOLDEN {
        let a = workloads::run_named(name, seed, cores);
        let b = workloads::run_named(name, seed, cores);
        assert_eq!(a.trace, b.trace, "{name} seed {seed}");
        assert_eq!(a.end_time, b.end_time);
        assert_eq!(a.polls, b.polls);
        assert_eq!(
            a.output.unwrap().unwrap(),
            b.output.unwrap().unwrap(),
            "{name} seed {seed}"
        );
    }
}

#[test]
fn different_seeds_take_different_paths_to_the_same_answer() {
    let mut digests = std::collections::BTreeSet::new();
    let mut logs = std::collections::BTreeSet::new();
    for seed in 0..20 {
        let run = workloads::run_named("mixed", seed, 3);
        digests.insert(run.trace.digest().crc32c);
        logs.insert(run.output.unwrap().unwrap());
    }
    assert_eq!(digests.len(), 20, "every seed schedules differently");
    assert_eq!(logs.len(), 1, "but the workload's result never changes");
}

#[test]
fn the_shared_workloads_give_the_real_runtimes_answers() {
    let timers = SimRuntime::run(SimConfig::with_seed(3), workloads::timers);
    let log = timers.output.unwrap().unwrap();
    // In the simulator, sleepers wake strictly by deadline: the reverse of spawn order.
    let woke: Vec<&String> = log.iter().filter(|l| l.starts_with("woke")).collect();
    assert_eq!(woke, ["woke 4", "woke 3", "woke 2", "woke 1", "woke 0"]);
    assert_eq!(log.last().unwrap(), "aborted forever");

    let mixed = SimRuntime::run(
        SimConfig {
            cores: 4,
            ..SimConfig::with_seed(11)
        },
        |rt| async move { workloads::mixed(rt, Path::new("d")).await },
    );
    let log = mixed.output.unwrap().unwrap();
    assert_eq!(log[0], "write+sync 4096");
    assert_eq!(log[2], "read 8192 match=true");
    assert_eq!(log[8], "cores 4 sum 60");
    assert_eq!(log[9], "receive cancelled");
    let metrics = mixed.metrics.total();
    assert_eq!(metrics.messages_sent, metrics.messages_received);
    assert!(metrics.io_latency.count > 0);
}

#[test]
fn virtual_time_jumps_over_idle_periods() {
    let wall = Instant::now();
    let run = SimRuntime::run(SimConfig::with_seed(1), |rt| async move {
        rt.sleep(Duration::from_secs(3600)).await;
        rt.now()
    });
    assert!(run.output.unwrap() >= Duration::from_secs(3600));
    assert!(run.end_time >= Duration::from_secs(3600));
    assert!(
        wall.elapsed() < Duration::from_secs(5),
        "an hour of virtual time took no real hour"
    );
}

#[test]
fn a_task_waiting_on_nothing_is_a_deadlock() {
    let run = SimRuntime::run(SimConfig::with_seed(5), |rt| async move {
        let listener = rt.listen("127.0.0.1:0".parse().unwrap()).unwrap();
        // Nobody ever connects.
        rt.accept(&listener).await.map(|_| ())
    });
    match run.output {
        Err(SimError::Deadlock { alive, .. }) => assert_eq!(alive, 1),
        other => panic!("expected a deadlock, got {other:?}"),
    }
    let (_, records) = run.trace.decode().unwrap();
    let last = records.last().unwrap();
    assert_eq!(last.kind, Kind::End);
    assert_eq!(last.b, 1, "one task alive at the end");
    assert!(
        records
            .iter()
            .any(|r| r.kind == Kind::Drop && r.b == trace::DROP_SHUTDOWN)
    );
}

#[test]
fn a_runaway_loop_hits_the_poll_limit() {
    let config = SimConfig {
        max_polls: 1000,
        ..SimConfig::with_seed(9)
    };
    let run = SimRuntime::run(config, |_rt| async move {
        loop {
            yield_now().await;
        }
    });
    assert_eq!(run.output.err(), Some(SimError::PollLimit { polls: 1000 }));
    assert_eq!(run.polls, 1000);
}

#[test]
fn the_trace_records_every_kind_of_step() {
    let run = workloads::run_named("mixed", 7, 2);
    let (header, records) = run.trace.decode().unwrap();
    assert_eq!(header.seed, 7);
    assert_eq!(header.cores, 2);
    let kinds: std::collections::BTreeSet<u8> = records.iter().map(|r| r.kind as u8).collect();
    for kind in [
        Kind::Spawn,
        Kind::Poll,
        Kind::Finish,
        Kind::Drop,
        Kind::TimerSet,
        Kind::TimerFired,
        Kind::IoSubmit,
        Kind::IoComplete,
        Kind::IoCancel,
        Kind::Message,
        Kind::End,
    ] {
        assert!(kinds.contains(&(kind as u8)), "no {} record", kind.name());
    }
    // Every poll picked an index inside the ready set it saw.
    for r in records.iter().filter(|r| r.kind == Kind::Poll) {
        assert!(u64::from(r.b) < r.a, "{r}");
    }
    // Time never goes backwards.
    assert!(records.windows(2).all(|w| w[0].time <= w[1].time));
    let polls = records.iter().filter(|r| r.kind == Kind::Poll).count() as u64;
    assert_eq!(records.last().unwrap().a, polls);
    assert_eq!(run.polls, polls);
}

#[test]
fn simulated_files_and_sockets_report_errors() {
    let run = SimRuntime::run(SimConfig::with_seed(2), |rt| async move {
        let missing = rt.open(Path::new("nope"), &crossdb_rt::OpenOptions::read());
        assert_eq!(missing.err().unwrap().kind(), std::io::ErrorKind::NotFound);
        let f = rt
            .open(
                Path::new("f"),
                &crossdb_rt::OpenOptions::read_write().create(crossdb_rt::Create::New),
            )
            .unwrap();
        let again = rt.open(
            Path::new("f"),
            &crossdb_rt::OpenOptions::read_write().create(crossdb_rt::Create::New),
        );
        assert_eq!(
            again.err().unwrap().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        let ro = rt
            .open(Path::new("f"), &crossdb_rt::OpenOptions::read())
            .unwrap();
        let (res, _) = rt.write_at(&ro, Buf::from(vec![1]), 0).await;
        assert_eq!(
            res.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        drop(f);
        let refused = rt.connect("127.0.0.1:9".parse().unwrap()).await;
        assert_eq!(
            refused.err().unwrap().kind(),
            std::io::ErrorKind::ConnectionRefused
        );
        let l = rt.listen("127.0.0.1:5000".parse().unwrap()).unwrap();
        assert_eq!(
            rt.listen("127.0.0.1:5000".parse().unwrap())
                .err()
                .unwrap()
                .kind(),
            std::io::ErrorKind::AddrInUse
        );
        let addr = rt.listener_addr(&l).unwrap();
        let client = rt.connect(addr).await.unwrap();
        let server = rt.accept(&l).await.unwrap();
        drop(server);
        let (res, _) = rt.recv(&client, Buf::zeroed(4)).await;
        assert_eq!(res.unwrap(), 0, "end of stream after the peer closed");
        let (res, _) = rt.send(&client, Buf::from(b"x".to_vec())).await;
        assert_eq!(res.unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);
        rt.sync(&ro, true).await.unwrap();
        rt.random_u64()
    });
    let first = run.output.unwrap();
    let again = SimRuntime::run(SimConfig::with_seed(2), |rt| async move {
        // Same seed, same draws before this point? No: a different program. Only check the generator is seeded.
        rt.random_u64()
    });
    assert_ne!(again.output.unwrap(), 0);
    assert_ne!(first, 0);
    let codes: Vec<i32> = run
        .trace
        .decode()
        .unwrap()
        .1
        .iter()
        .filter(|r| r.kind == Kind::IoComplete)
        .map(|r| r.result_code())
        .collect();
    assert!(codes.contains(&trace::error_code::CONNECTION_REFUSED));
    assert!(codes.contains(&trace::error_code::BROKEN_PIPE));
}

#[test]
fn invalid_simulations_are_refused() {
    let run = SimRuntime::run(
        SimConfig {
            cores: 0,
            ..SimConfig::default()
        },
        |_| async {},
    );
    assert!(matches!(run.output, Err(SimError::Config(_))));
    assert!(
        run.trace.decode().is_ok(),
        "even a refused run has a readable trace"
    );
    assert!(SimError::PollLimit { polls: 3 }.to_string().contains('3'));
}
