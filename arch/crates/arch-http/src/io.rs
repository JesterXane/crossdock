//! Buffered connection I/O over a crossdb-rt stream.

use crossdb_rt::{Buf, Runtime};
use std::io;
use std::rc::Rc;

const READ_SIZE: usize = 16 * 1024;

/// The reading side of a connection, with the bytes received but not yet consumed.
pub(crate) struct Reader<R: Runtime> {
    rt: R,
    stream: Rc<R::Stream>,
    buf: Vec<u8>,
    start: usize,
}

impl<R: Runtime> Reader<R> {
    pub fn new(rt: R, stream: Rc<R::Stream>) -> Reader<R> {
        Reader {
            rt,
            stream,
            buf: Vec::new(),
            start: 0,
        }
    }

    pub fn buffered(&self) -> &[u8] {
        &self.buf[self.start..]
    }

    pub fn consume(&mut self, n: usize) {
        self.start += n;
        if self.start == self.buf.len() {
            self.buf.clear();
            self.start = 0;
        }
    }

    /// Receives more bytes into the buffer. Returns how many; 0 means the peer closed the connection.
    pub async fn fill(&mut self) -> io::Result<usize> {
        if self.start > 0 && self.start * 2 >= self.buf.len() {
            self.buf.drain(..self.start);
            self.start = 0;
        }
        let (res, buf) = self.rt.recv(&self.stream, Buf::zeroed(READ_SIZE)).await;
        let n = res?;
        self.buf.extend_from_slice(&buf[..n]);
        Ok(n)
    }

    /// Takes up to `max` buffered bytes, receiving first if none are buffered. Empty means the peer closed.
    pub async fn take_some(&mut self, max: usize) -> io::Result<Vec<u8>> {
        if self.buffered().is_empty() && self.fill().await? == 0 {
            return Ok(Vec::new());
        }
        let n = self.buffered().len().min(max);
        let out = self.buffered()[..n].to_vec();
        self.consume(n);
        Ok(out)
    }

    /// Ensures at least `n` bytes are buffered. `UnexpectedEof` if the peer closes first.
    pub async fn need(&mut self, n: usize) -> io::Result<()> {
        while self.buffered().len() < n {
            if self.fill().await? == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
        }
        Ok(())
    }
}

/// The writing side of a connection.
pub(crate) struct Writer<R: Runtime> {
    rt: R,
    stream: Rc<R::Stream>,
}

impl<R: Runtime> Clone for Writer<R> {
    fn clone(&self) -> Writer<R> {
        Writer {
            rt: self.rt.clone(),
            stream: Rc::clone(&self.stream),
        }
    }
}

impl<R: Runtime> Writer<R> {
    pub fn new(rt: R, stream: Rc<R::Stream>) -> Writer<R> {
        Writer { rt, stream }
    }

    pub async fn write_all(&self, data: &[u8]) -> io::Result<()> {
        crossdb_rt::send_all(&self.rt, &self.stream, data).await
    }
}
