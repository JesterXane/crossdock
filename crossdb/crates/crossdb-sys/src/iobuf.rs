//! [`IoBuf`]: an owned buffer handed to the kernel for an asynchronous transfer (DB 3, JAM-730).
//!
//! With completion-based I/O (io_uring, IOCP) the kernel reads or writes the buffer *after* the submitting call has
//! returned, until the completion arrives. A borrowed `&mut [u8]` cannot express that: the borrow could end (and the
//! memory be freed or reused) while the kernel still uses it. So every asynchronous operation in this crate takes an
//! `IoBuf` by value, keeps it while the operation is in flight, and gives it back with the completion.
//!
//! This module calls no OS function, so its tests run under Miri.

use std::ops::{Deref, DerefMut};

use crate::aligned::AlignedBuf;

/// An owned byte buffer: aligned (for direct I/O) or an ordinary `Vec<u8>`. The whole length is transferred.
pub enum IoBuf {
    Aligned(AlignedBuf),
    Vec(Vec<u8>),
}

impl IoBuf {
    pub fn len(&self) -> usize {
        match self {
            IoBuf::Aligned(b) => b.len(),
            IoBuf::Vec(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The start address, for the kernel.
    pub fn as_ptr(&self) -> *const u8 {
        match self {
            IoBuf::Aligned(b) => b.as_ptr(),
            IoBuf::Vec(v) => v.as_ptr(),
        }
    }

    /// The start address, for the kernel to write into.
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        match self {
            IoBuf::Aligned(b) => b.as_mut_ptr(),
            IoBuf::Vec(v) => v.as_mut_ptr(),
        }
    }

    /// The aligned buffer inside, if it is one.
    pub fn into_aligned(self) -> Option<AlignedBuf> {
        match self {
            IoBuf::Aligned(b) => Some(b),
            IoBuf::Vec(_) => None,
        }
    }

    pub fn into_vec(self) -> Vec<u8> {
        match self {
            IoBuf::Aligned(b) => b.to_vec(),
            IoBuf::Vec(v) => v,
        }
    }
}

impl From<AlignedBuf> for IoBuf {
    fn from(b: AlignedBuf) -> IoBuf {
        IoBuf::Aligned(b)
    }
}

impl From<Vec<u8>> for IoBuf {
    fn from(v: Vec<u8>) -> IoBuf {
        IoBuf::Vec(v)
    }
}

impl Deref for IoBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            IoBuf::Aligned(b) => b,
            IoBuf::Vec(v) => v,
        }
    }
}

impl DerefMut for IoBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        match self {
            IoBuf::Aligned(b) => b,
            IoBuf::Vec(v) => v,
        }
    }
}

impl std::fmt::Debug for IoBuf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self {
            IoBuf::Aligned(_) => "aligned",
            IoBuf::Vec(_) => "vec",
        };
        write!(f, "IoBuf({kind}, {} bytes)", self.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_kinds_expose_their_bytes() {
        let mut a = IoBuf::from(AlignedBuf::copy_of(&[1, 2, 3, 4], 512).unwrap());
        let mut v = IoBuf::from(vec![5u8, 6]);
        assert_eq!(a.len(), 4);
        assert_eq!(&*v, &[5, 6]);
        a[0] = 9;
        v[1] = 7;
        assert_eq!(a.as_ptr() as usize % 512, 0);
        assert_eq!(a.as_mut_ptr() as usize % 512, 0);
        assert!(!v.as_mut_ptr().is_null());
        assert_eq!(format!("{a:?}"), "IoBuf(aligned, 4 bytes)");
        assert_eq!(a.into_vec(), vec![9, 2, 3, 4]);
        assert!(v.into_aligned().is_none());
        assert!(IoBuf::Vec(Vec::new()).is_empty());
    }
}
