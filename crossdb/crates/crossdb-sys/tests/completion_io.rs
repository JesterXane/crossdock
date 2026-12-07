//! The completion-based bindings against the real OS (DB 3, JAM-730): io_uring on Linux, I/O completion ports on
//! Windows, and the TCP sockets both use. These call the OS, so Miri does not run them.
#![cfg(not(miri))]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use crossdb_sys::net::Socket;
use crossdb_sys::{AlignedBuf, Create, DirectFile, IoBuf, OpenOptions};

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("completion_io");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let _ = std::fs::remove_file(&path);
    path
}

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

#[test]
fn blocking_sockets_carry_bytes_both_ways() {
    let listener = Socket::listen(loopback(), 16).unwrap();
    let addr = listener.local_addr().unwrap();
    assert_ne!(addr.port(), 0);
    let client = std::thread::spawn(move || {
        let s = Socket::connect(addr).unwrap();
        s.set_nodelay(true).unwrap();
        assert_eq!(s.send(b"ping").unwrap(), 4);
        let mut buf = [0u8; 4];
        let n = s.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"pong");
    });
    let server = listener.accept().unwrap();
    let mut buf = [0u8; 4];
    let n = server.recv(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"ping");
    server.send(b"pong").unwrap();
    client.join().unwrap();
    server.shutdown(crossdb_sys::net::Shutdown::Both).unwrap();
    assert!(format!("{server:?}").starts_with("Socket("));
}

#[test]
fn readiness_waits_report_pending_connections_and_data() {
    let listener = Socket::listen(loopback(), 16).unwrap();
    assert!(!listener.wait_ready(true, Duration::from_millis(1)).unwrap());
    let client = Socket::connect(listener.local_addr().unwrap()).unwrap();
    assert!(listener.wait_ready(true, Duration::from_secs(5)).unwrap());
    let server = listener.accept().unwrap();
    assert!(
        !server.wait_ready(true, Duration::ZERO).unwrap(),
        "no data yet"
    );
    assert!(
        client.wait_ready(false, Duration::from_secs(5)).unwrap(),
        "writable"
    );
    client.send(b"x").unwrap();
    assert!(server.wait_ready(true, Duration::from_secs(5)).unwrap());
}

#[cfg(target_os = "linux")]
mod uring {
    use super::*;
    use crossdb_sys::FileIo;
    use crossdb_sys::uring::{self, Completion, EventFd, Op, Outcome, Target, Uring};
    use std::os::fd::AsRawFd;

    fn wait_for(ring: &mut Uring, n: usize) -> Vec<Completion> {
        let mut out = Vec::new();
        for _ in 0..1000 {
            ring.wait(Some(Duration::from_millis(50))).unwrap();
            ring.completions(&mut out);
            if out.len() >= n {
                return out;
            }
        }
        panic!("only {} of {n} completions arrived", out.len());
    }

    #[test]
    fn the_probe_accepts_this_kernel() {
        let report = uring::probe().unwrap_or_else(|e| panic!("io_uring unavailable: {e}"));
        eprintln!("probe: {report:?}");
        assert!(report.supported_ops.contains(&"READ_FIXED"));
        assert!(report.kernel.is_some());
    }

    #[test]
    fn files_are_written_flushed_and_read_back() {
        let path = scratch("uring-file");
        let file = DirectFile::open(
            &path,
            &OpenOptions::read_write()
                .create(Create::Truncate)
                .direct(true),
        )
        .unwrap();
        let mut ring = Uring::new(32).unwrap();
        let data = AlignedBuf::copy_of(&[7u8; 4096], 4096).unwrap();
        let fd = Target::Fd(file.as_raw_fd());
        let (w, s) = ring
            .push_linked(
                (
                    Op::Write {
                        target: fd,
                        buf: IoBuf::Aligned(data),
                        at: 4096,
                    },
                    None,
                ),
                (
                    Op::Fsync {
                        target: fd,
                        datasync: true,
                    },
                    None,
                ),
            )
            .ok()
            .unwrap();
        let done = wait_for(&mut ring, 2);
        for c in &done {
            assert!(c.result.is_ok(), "{:?}", c.result);
        }
        assert!(done.iter().any(|c| c.token == w));
        assert!(done.iter().any(|c| c.token == s));
        assert_eq!(file.len().unwrap(), 8192);

        // Registered file slot and registered buffer.
        ring.register_files_sparse(4).unwrap();
        ring.update_file(2, Some(file.as_raw_fd())).unwrap();
        let fixed = AlignedBuf::zeroed(4096, 4096).unwrap();
        ring.register_buffers(&[&fixed]).unwrap();
        ring.push(
            Op::ReadFixed {
                target: Target::Fixed(2),
                buf: fixed,
                index: 0,
                at: 4096,
            },
            Some(Box::new("keep-alive")),
        )
        .ok()
        .unwrap();
        let mut done = wait_for(&mut ring, 1);
        let c = done.pop().unwrap();
        assert!(
            matches!(c.result, Ok(Outcome::Bytes(4096))),
            "{:?}",
            c.result
        );
        assert_eq!(c.keep.unwrap().downcast_ref::<&str>(), Some(&"keep-alive"));
        let buf = c.op.into_buf().unwrap();
        assert!(buf.iter().all(|&b| b == 7));
        ring.update_file(2, None).unwrap();
        ring.unregister_buffers().unwrap();
        assert_eq!(ring.in_flight(), 0);
    }

    #[test]
    fn a_failed_link_head_cancels_the_flush() {
        let path = scratch("uring-link");
        let file =
            DirectFile::open(&path, &OpenOptions::read().create(Create::OpenOrCreate)).unwrap();
        let mut ring = Uring::new(8).unwrap();
        let fd = Target::Fd(file.as_raw_fd());
        ring.push_linked(
            (
                Op::Write {
                    target: fd,
                    buf: IoBuf::Vec(vec![1; 10]),
                    at: 0,
                },
                None,
            ),
            (
                Op::Fsync {
                    target: fd,
                    datasync: true,
                },
                None,
            ),
        )
        .ok()
        .unwrap();
        let done = wait_for(&mut ring, 2);
        // The write fails (the file is read-only: EBADF), so the linked flush is cancelled (ECANCELED = 125).
        let errors: Vec<Option<i32>> = done
            .iter()
            .map(|c| c.result.as_ref().err().and_then(|e| e.raw_os_error()))
            .collect();
        assert!(errors.contains(&Some(9)), "{errors:?}");
        assert!(errors.contains(&Some(125)), "{errors:?}");
    }

    #[test]
    fn sockets_accept_connect_send_and_receive() {
        let listener = Socket::listen(loopback(), 16).unwrap();
        let addr = listener.local_addr().unwrap();
        let client = Socket::stream_for(&addr).unwrap();
        let mut ring = Uring::new(16).unwrap();
        ring.push(
            Op::Accept {
                fd: listener.as_raw_fd(),
            },
            None,
        )
        .ok()
        .unwrap();
        ring.push(Op::connect(client.as_raw_fd(), addr), None)
            .ok()
            .unwrap();
        let done = wait_for(&mut ring, 2);
        let mut server = None;
        for c in done {
            match c.result.unwrap() {
                Outcome::Accepted(s) => server = Some(s),
                Outcome::Done => {}
                other => panic!("{other:?}"),
            }
        }
        let server = server.unwrap();
        ring.push(
            Op::Send {
                fd: client.as_raw_fd(),
                buf: IoBuf::Vec(b"hello".to_vec()),
            },
            None,
        )
        .ok()
        .unwrap();
        ring.push(
            Op::Recv {
                fd: server.as_raw_fd(),
                buf: IoBuf::Vec(vec![0; 16]),
            },
            None,
        )
        .ok()
        .unwrap();
        let done = wait_for(&mut ring, 2);
        let recv = done
            .into_iter()
            .find(|c| matches!(c.op, Op::Recv { .. }))
            .unwrap();
        let Ok(Outcome::Bytes(n)) = recv.result else {
            panic!("{:?}", recv.result);
        };
        assert_eq!(&recv.op.into_buf().unwrap()[..n], b"hello");
    }

    #[test]
    fn a_cancelled_receive_returns_its_buffer() {
        let listener = Socket::listen(loopback(), 16).unwrap();
        let client = Socket::connect(listener.local_addr().unwrap()).unwrap();
        let _server = listener.accept().unwrap();
        let mut ring = Uring::new(8).unwrap();
        let token = ring
            .push(
                Op::Recv {
                    fd: client.as_raw_fd(),
                    buf: IoBuf::Vec(vec![0; 64]),
                },
                None,
            )
            .ok()
            .unwrap();
        ring.submit().unwrap();
        ring.cancel(token).unwrap();
        let mut done = wait_for(&mut ring, 1);
        let c = done.pop().unwrap();
        assert_eq!(c.result.unwrap_err().raw_os_error(), Some(125), "ECANCELED");
        assert_eq!(c.op.into_buf().unwrap().len(), 64);
        // Cancelling a finished token is a no-op.
        ring.cancel(token).unwrap();
    }

    #[test]
    fn an_eventfd_wakes_a_waiting_ring_from_another_thread() {
        let event = std::sync::Arc::new(EventFd::new().unwrap());
        let mut ring = Uring::new(8).unwrap();
        ring.push(
            Op::Read {
                target: Target::Fd(event.raw()),
                buf: IoBuf::Vec(vec![0; 8]),
                at: 0,
            },
            None,
        )
        .ok()
        .unwrap();
        let other = std::sync::Arc::clone(&event);
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            other.notify().unwrap();
        });
        ring.wait(None).unwrap();
        let mut out = Vec::new();
        ring.completions(&mut out);
        t.join().unwrap();
        assert!(matches!(out[0].result, Ok(Outcome::Bytes(8))));
        event.notify().unwrap();
        assert_eq!(event.read_blocking().unwrap(), 1);
    }

    #[test]
    fn dropping_a_ring_with_work_in_flight_waits_for_it() {
        let listener = Socket::listen(loopback(), 16).unwrap();
        let client = Socket::connect(listener.local_addr().unwrap()).unwrap();
        let _server = listener.accept().unwrap();
        let mut ring = Uring::new(8).unwrap();
        for _ in 0..3 {
            ring.push(
                Op::Recv {
                    fd: client.as_raw_fd(),
                    buf: IoBuf::Vec(vec![0; 64]),
                },
                None,
            )
            .ok()
            .unwrap();
        }
        ring.submit().unwrap();
        assert_eq!(ring.in_flight(), 3);
        drop(ring);
    }
}

#[cfg(windows)]
mod iocp {
    use super::*;
    use crossdb_sys::WindowsIo;
    use crossdb_sys::iocp::{Completion, Op, Outcome, Port};
    use std::os::windows::io::{AsRawHandle, AsRawSocket};

    fn wait_for(port: &mut Port, n: usize) -> Vec<Completion> {
        let mut out = Vec::new();
        for _ in 0..1000 {
            port.wait(Some(Duration::from_millis(50)), &mut out)
                .unwrap();
            if out.len() >= n {
                return out;
            }
        }
        panic!("only {} of {n} completions arrived", out.len());
    }

    #[test]
    fn files_are_written_flushed_and_read_back() {
        let path = scratch("iocp-file");
        let file = std::rc::Rc::new(
            DirectFile::open(
                &path,
                &OpenOptions::read_write()
                    .create(Create::Truncate)
                    .direct(true)
                    .windows_io(WindowsIo::Overlapped),
            )
            .unwrap(),
        );
        let mut port = Port::new().unwrap();
        port.associate_file(&file).unwrap();
        let handle = file.as_raw_handle();
        let data = AlignedBuf::copy_of(&[9u8; 4096], 4096).unwrap();
        port.submit(
            Op::Write {
                file: handle,
                buf: IoBuf::Aligned(data),
                at: 4096,
            },
            Some(Box::new(std::rc::Rc::clone(&file))),
        );
        let c = wait_for(&mut port, 1).pop().unwrap();
        assert!(
            matches!(c.result, Ok(Outcome::Bytes(4096))),
            "{:?}",
            c.result
        );
        port.submit(
            Op::Flush { file: handle },
            Some(Box::new(std::rc::Rc::clone(&file))),
        );
        let c = wait_for(&mut port, 1).pop().unwrap();
        assert!(matches!(c.result, Ok(Outcome::Done)), "{:?}", c.result);
        port.submit(
            Op::Read {
                file: handle,
                buf: IoBuf::Aligned(AlignedBuf::zeroed(4096, 4096).unwrap()),
                at: 4096,
            },
            None,
        );
        let c = wait_for(&mut port, 1).pop().unwrap();
        assert!(
            matches!(c.result, Ok(Outcome::Bytes(4096))),
            "{:?}",
            c.result
        );
        assert!(c.op.into_buf().unwrap().iter().all(|&b| b == 9));
        // Past the end of the file: 0 bytes, not an error.
        port.submit(
            Op::Read {
                file: handle,
                buf: IoBuf::Aligned(AlignedBuf::zeroed(4096, 4096).unwrap()),
                at: 1 << 20,
            },
            None,
        );
        let c = wait_for(&mut port, 1).pop().unwrap();
        assert!(matches!(c.result, Ok(Outcome::Bytes(0))), "{:?}", c.result);
        assert_eq!(port.in_flight(), 0);
    }

    #[test]
    fn sockets_accept_connect_send_and_receive() {
        let listener = Socket::listen(loopback(), 16).unwrap();
        let addr = listener.local_addr().unwrap();
        let client = Socket::stream_for(&addr).unwrap();
        let mut port = Port::new().unwrap();
        port.associate_socket(&listener).unwrap();
        port.associate_socket(&client).unwrap();
        port.submit(Op::accept(&listener, &addr).unwrap(), None);
        port.submit(Op::connect(&client, addr), None);
        let mut server = None;
        for c in wait_for(&mut port, 2) {
            match c.result.unwrap() {
                Outcome::Accepted(s) => server = Some(s),
                Outcome::Done => {}
                other => panic!("{other:?}"),
            }
        }
        let server = server.unwrap();
        port.associate_socket(&server).unwrap();
        port.submit(
            Op::Send {
                socket: client.as_raw_socket() as usize,
                buf: IoBuf::Vec(b"hello".to_vec()),
            },
            None,
        );
        port.submit(
            Op::Recv {
                socket: server.as_raw_socket() as usize,
                buf: IoBuf::Vec(vec![0; 16]),
            },
            None,
        );
        let recv = wait_for(&mut port, 2)
            .into_iter()
            .find(|c| matches!(c.op, Op::Recv { .. }))
            .unwrap();
        let Ok(Outcome::Bytes(n)) = recv.result else {
            panic!("{:?}", recv.result);
        };
        assert_eq!(&recv.op.into_buf().unwrap()[..n], b"hello");
        assert_eq!(server.local_addr().unwrap(), addr);
    }

    #[test]
    fn a_cancelled_receive_returns_its_buffer() {
        let listener = Socket::listen(loopback(), 16).unwrap();
        let client = Socket::connect(listener.local_addr().unwrap()).unwrap();
        let _server = listener.accept().unwrap();
        let mut port = Port::new().unwrap();
        port.associate_socket(&client).unwrap();
        let token = port.submit(
            Op::Recv {
                socket: client.as_raw_socket() as usize,
                buf: IoBuf::Vec(vec![0; 64]),
            },
            None,
        );
        port.cancel(token);
        let c = wait_for(&mut port, 1).pop().unwrap();
        // ERROR_OPERATION_ABORTED (995) as a Winsock error: WSA_OPERATION_ABORTED is the same value.
        assert_eq!(c.result.unwrap_err().raw_os_error(), Some(995));
        assert_eq!(c.op.into_buf().unwrap().len(), 64);
        port.cancel(token);
    }

    #[test]
    fn a_notifier_wakes_a_waiting_port_from_another_thread() {
        let mut port = Port::new().unwrap();
        let notifier = port.notifier();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            notifier.notify().unwrap();
        });
        let mut out = Vec::new();
        assert!(port.wait(None, &mut out).unwrap());
        assert!(out.is_empty());
        t.join().unwrap();
        assert!(!port.wait(Some(Duration::from_millis(1)), &mut out).unwrap());
    }

    #[test]
    fn dropping_a_port_with_work_in_flight_waits_for_it() {
        let listener = Socket::listen(loopback(), 16).unwrap();
        let client = Socket::connect(listener.local_addr().unwrap()).unwrap();
        let _server = listener.accept().unwrap();
        let mut port = Port::new().unwrap();
        port.associate_socket(&client).unwrap();
        for _ in 0..3 {
            port.submit(
                Op::Recv {
                    socket: client.as_raw_socket() as usize,
                    buf: IoBuf::Vec(vec![0; 64]),
                },
                None,
            );
        }
        assert_eq!(port.in_flight(), 3);
        drop(port);
    }
}
