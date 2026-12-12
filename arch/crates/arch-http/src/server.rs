//! The accept loop: protocol sniffing (decision 5), connection tracking and graceful shutdown (decision 20).

use crate::h2::PREFACE;
use crate::io::{Reader, Writer};
use crate::local::{Either, Shutdown, Token, Tracker, race};
use crate::{ServerConfig, h1, h2};
use crossdb_rt::Runtime;
use std::io;
use std::rc::Rc;
use std::time::Duration;

/// Which protocol a connection's first bytes select.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sniff {
    /// The bytes so far are a prefix of the HTTP/2 preface: read more.
    NeedMore,
    Http1,
    Http2,
}

/// HTTP/2 if `buf` starts with the whole connection preface, HTTP/1.1 as soon as it differs from it.
pub fn sniff(buf: &[u8]) -> Sniff {
    let n = buf.len().min(PREFACE.len());
    if buf[..n] != PREFACE[..n] {
        Sniff::Http1
    } else if n == PREFACE.len() {
        Sniff::Http2
    } else {
        Sniff::NeedMore
    }
}

/// Serves connections from `listener` until `shutdown` is triggered, then waits for open connections to close,
/// for at most `config.drain` (wiki ARCH-Chassis-HTTP-Format, "Shutdown"). Connections still open after that are
/// dropped when the runtime ends.
pub async fn serve<R: Runtime>(
    rt: R,
    listener: &R::Listener,
    config: ServerConfig,
    shutdown: Shutdown,
) -> io::Result<()> {
    let cfg = Rc::new(config);
    let tracker = Tracker::default();
    loop {
        match race(rt.accept(listener), shutdown.wait()).await {
            Either::Left(Ok(stream)) => {
                let token = tracker.token();
                rt.spawn(connection(
                    rt.clone(),
                    stream,
                    Rc::clone(&cfg),
                    shutdown.clone(),
                    token,
                ));
            }
            Either::Left(Err(e)) => {
                // A failed accept (for example, too many open files) is not the listener's end: wait and retry.
                if e.kind() == io::ErrorKind::InvalidInput {
                    return Err(e);
                }
                rt.sleep(Duration::from_millis(10)).await;
            }
            Either::Right(()) => break,
        }
    }
    let _ = race(tracker.idle(), rt.sleep(cfg.drain)).await;
    Ok(())
}

async fn connection<R: Runtime>(
    rt: R,
    stream: R::Stream,
    cfg: Rc<ServerConfig>,
    shutdown: Shutdown,
    _token: Token,
) {
    let stream = Rc::new(stream);
    let mut reader = Reader::new(rt.clone(), Rc::clone(&stream));
    let writer = Writer::new(rt.clone(), stream);
    let started = rt.now();
    loop {
        match sniff(reader.buffered()) {
            Sniff::Http1 => return h1::serve(rt, reader, writer, cfg, shutdown).await,
            Sniff::Http2 => {
                reader.consume(PREFACE.len());
                return h2::server::serve(rt, reader, writer, cfg, shutdown).await;
            }
            Sniff::NeedMore => {}
        }
        let read = if reader.buffered().is_empty() {
            match race(
                reader.fill(),
                race(rt.sleep(cfg.limits.idle), shutdown.wait()),
            )
            .await
            {
                Either::Left(r) => r,
                Either::Right(_) => return,
            }
        } else {
            let left = (started + cfg.limits.header_read).saturating_sub(rt.now());
            match race(reader.fill(), rt.sleep(left)).await {
                Either::Left(r) => r,
                Either::Right(()) => return,
            }
        };
        match read {
            Ok(n) if n > 0 => {}
            _ => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffing() {
        assert_eq!(sniff(b""), Sniff::NeedMore);
        assert_eq!(sniff(b"PRI * HT"), Sniff::NeedMore);
        assert_eq!(sniff(b"GET / HTTP/1.1\r\n"), Sniff::Http1);
        assert_eq!(sniff(b"PRI * HTTP/1.1\r\n"), Sniff::Http1);
        assert_eq!(
            sniff(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\x00\x00"),
            Sniff::Http2
        );
    }
}
