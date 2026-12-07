//! [`Buf`]: the owned buffer every I/O operation takes and gives back.
//!
//! Completion-based I/O (io_uring, IOCP) needs the buffer to stay put until the OS reports the operation done, even
//! if the future that started it is dropped. So an operation takes its buffer by value, the runtime holds it while
//! the operation is in flight, and the future's output hands it back. A dropped future cancels the operation; the
//! runtime keeps the buffer until the cancellation's completion arrives, then frees it.
//!
//! A buffer is plain memory (a `Vec<u8>`, or an [`AlignedBuf`] for direct I/O) or a **registered** buffer from the
//! core's pool ([`crate::Runtime::registered_buffer`], io_uring only). The kernel pinned a registered buffer's pages
//! once, at start-up, so reads and writes into it skip the per-operation page mapping. A registered buffer returns
//! to its pool when dropped, and is never freed while its ring lives.

use std::cell::RefCell;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use crossdb_sys::{AlignedBuf, IoBuf};

/// The free list of a core's registered buffers (only io_uring has registered buffers).
#[derive(Default)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct Pool {
    free: RefCell<Vec<(u16, AlignedBuf)>>,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Pool {
    pub fn new(buffers: Vec<AlignedBuf>) -> Rc<Pool> {
        Rc::new(Pool {
            free: RefCell::new(
                buffers
                    .into_iter()
                    .enumerate()
                    .rev()
                    .map(|(i, b)| (i as u16, b))
                    .collect(),
            ),
        })
    }

    /// Takes a free buffer, if any.
    pub fn take(self: &Rc<Pool>) -> Option<Buf> {
        let (index, buf) = self.free.borrow_mut().pop()?;
        Some(Buf {
            io: Some(IoBuf::Aligned(buf)),
            reg: Some(RegTag {
                index,
                pool: Rc::clone(self),
            }),
        })
    }

    #[cfg(test)]
    pub fn free_count(&self) -> usize {
        self.free.borrow().len()
    }
}

/// Marks a buffer as registered buffer `index` of `pool`.
pub(crate) struct RegTag {
    pub index: u16,
    pool: Rc<Pool>,
}

/// An owned I/O buffer. Dereferences to its bytes.
pub struct Buf {
    /// Always `Some` outside of [`Buf::split`].
    io: Option<IoBuf>,
    reg: Option<RegTag>,
}

impl Buf {
    /// `len` zero bytes in a `Vec` (for buffered files and sockets).
    pub fn zeroed(len: usize) -> Buf {
        Buf::from(vec![0u8; len])
    }

    /// `len` zero bytes at an address that is a multiple of `align` (for direct I/O).
    pub fn aligned(len: usize, align: usize) -> std::io::Result<Buf> {
        let buf = AlignedBuf::zeroed(len, align)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        Ok(Buf::from(buf))
    }

    pub fn is_registered(&self) -> bool {
        self.reg.is_some()
    }

    /// The registered-buffer index, if this is a registered buffer.
    pub fn registered_index(&self) -> Option<u16> {
        self.reg.as_ref().map(|r| r.index)
    }

    /// The bytes as a `Vec`. A registered buffer is copied and returns to its pool.
    pub fn into_vec(mut self) -> Vec<u8> {
        if self.reg.is_some() {
            return self.to_vec();
        }
        self.io.take().expect("buffer present").into_vec()
    }

    /// Separates the OS-facing buffer from its registration, for handing to a reactor.
    pub(crate) fn split(mut self) -> (IoBuf, Option<RegTag>) {
        (self.io.take().expect("buffer present"), self.reg.take())
    }

    /// Puts a buffer back together after its operation completed.
    pub(crate) fn join(io: IoBuf, reg: Option<RegTag>) -> Buf {
        Buf { io: Some(io), reg }
    }
}

impl Default for Buf {
    /// An empty buffer.
    fn default() -> Buf {
        Buf::from(Vec::new())
    }
}

impl From<Vec<u8>> for Buf {
    fn from(v: Vec<u8>) -> Buf {
        Buf {
            io: Some(IoBuf::Vec(v)),
            reg: None,
        }
    }
}

impl From<AlignedBuf> for Buf {
    fn from(b: AlignedBuf) -> Buf {
        Buf {
            io: Some(IoBuf::Aligned(b)),
            reg: None,
        }
    }
}

impl Deref for Buf {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.io.as_deref().unwrap_or(&[])
    }
}

impl DerefMut for Buf {
    fn deref_mut(&mut self) -> &mut [u8] {
        match self.io.as_mut() {
            Some(IoBuf::Vec(v)) => v,
            Some(IoBuf::Aligned(a)) => a,
            None => &mut [],
        }
    }
}

impl std::fmt::Debug for Buf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Buf")
            .field("len", &self.len())
            .field("registered", &self.registered_index())
            .finish()
    }
}

impl Drop for Buf {
    fn drop(&mut self) {
        if let (Some(reg), Some(IoBuf::Aligned(buf))) = (self.reg.take(), self.io.take()) {
            reg.pool.free.borrow_mut().push((reg.index, buf));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_buffers_round_trip() {
        let mut b = Buf::zeroed(4);
        b[1] = 9;
        assert_eq!(&*b, &[0, 9, 0, 0]);
        assert!(!b.is_registered());
        let (io, reg) = b.split();
        assert!(reg.is_none());
        let b = Buf::join(io, None);
        assert_eq!(b.into_vec(), vec![0, 9, 0, 0]);
        let a = Buf::aligned(512, 512).unwrap();
        assert_eq!(a.as_ptr() as usize % 512, 0);
        assert!(format!("{a:?}").contains("len: 512"));
    }

    #[test]
    fn registered_buffers_return_to_their_pool() {
        let pool = Pool::new(vec![
            AlignedBuf::zeroed(64, 64).unwrap(),
            AlignedBuf::zeroed(64, 64).unwrap(),
        ]);
        let mut a = pool.take().unwrap();
        assert_eq!(a.len(), 64);
        assert_eq!(a.registered_index(), Some(0));
        let b = pool.take().unwrap();
        assert_eq!(b.registered_index(), Some(1));
        assert!(pool.take().is_none());
        a[0] = 7;
        let (io, reg) = a.split();
        let a = Buf::join(io, reg);
        assert_eq!(a.into_vec()[0], 7, "copied out");
        assert_eq!(pool.free_count(), 1, "and returned");
        drop(b);
        assert_eq!(pool.free_count(), 2);
    }
}
