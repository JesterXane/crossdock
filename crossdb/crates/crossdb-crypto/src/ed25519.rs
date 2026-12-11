//! Ed25519 signatures, as specified in RFC 8032 ("Edwards-Curve Digital Signature Algorithm (EdDSA)"), section 5.1.
//!
//! - Key generation: section 5.1.5. Signing: section 5.1.6. Verification: section 5.1.7, with the strict checks ARCH 59
//!   decided (decision 5, user-approved 2026-12-09): S must be below L, A and R must be canonical encodings of curve
//!   points, and the check is the cofactorless [S]B = R + [k]A', which section 5.1.7 says is sufficient. On top of
//!   RFC 8032, A and R of small order (where [8]P is the identity) are rejected (user-approved 2026-12-09, after
//!   Wycheproof's "acceptable" cases): under the identity public key anyone can forge.
//! - Points use extended homogeneous coordinates (X:Y:Z:T), x = X/Z, y = Y/Z, xy = T/Z, with the addition and
//!   doubling formulas of section 5.1.4.
//!
//! Signing and key generation touch secrets: their scalar multiplication is a fixed double-and-add-always ladder with
//! constant-time selection, and the scalar arithmetic is constant-time (`scalar.rs`). Verification handles only public
//! data and uses a faster variable-time double scalar multiplication.

use crate::field::Fe;
use crate::scalar;
use crate::sha512::Sha512;
use std::fmt;
use std::sync::OnceLock;

/// The size of a public key, in bytes.
pub const PUBLIC_KEY_LEN: usize = 32;
/// The size of a secret key (the seed of RFC 8032 section 5.1.5), in bytes.
pub const SECRET_KEY_LEN: usize = 32;
/// The size of a signature, in bytes.
pub const SIGNATURE_LEN: usize = 64;

/// Curve constants, derived once from their definitions in RFC 8032 section 5.1.
struct Consts {
    /// d = -121665 / 121666.
    d: Fe,
    /// 2d.
    d2: Fe,
    /// sqrt(-1) = 2^((p-1)/4).
    sqrt_m1: Fe,
    /// The base point B: the unique point with y = 4/5 and x positive (even).
    b: Point,
}

fn consts() -> &'static Consts {
    static C: OnceLock<Consts> = OnceLock::new();
    C.get_or_init(|| {
        let d = Fe::from_u64(121665)
            .neg()
            .mul(Fe::from_u64(121666).invert());
        let sqrt_m1 = Fe::sqrt_m1();
        let y = Fe::from_u64(4).mul(Fe::from_u64(5).invert());
        let x = recover_x(y, false, d, sqrt_m1).expect("the base point's y is on the curve");
        Consts {
            d,
            d2: d.add(d),
            sqrt_m1,
            b: Point {
                x,
                y,
                z: Fe::ONE,
                t: x.mul(y),
            },
        }
    })
}

/// RFC 8032 section 5.1.3 steps 2 to 4: x from y and the sign bit, or `None` if no such point exists (including the
/// non-canonical x = 0 with the sign bit set).
fn recover_x(y: Fe, x_sign: bool, d: Fe, sqrt_m1: Fe) -> Option<Fe> {
    let yy = y.square();
    let u = yy.sub(Fe::ONE);
    let v = d.mul(yy).add(Fe::ONE);
    // x = u v^3 (u v^7)^((p-5)/8).
    let v3 = v.square().mul(v);
    let v7 = v3.square().mul(v);
    let mut x = u.mul(v3).mul(u.mul(v7).pow_p58());
    let vxx = v.mul(x.square());
    if vxx.equals(u) {
        // x is a square root.
    } else if vxx.equals(u.neg()) {
        x = x.mul(sqrt_m1);
    } else {
        return None;
    }
    if x.is_zero() && x_sign {
        return None;
    }
    if x.is_negative() != x_sign {
        x = x.neg();
    }
    Some(x)
}

/// A point in extended homogeneous coordinates.
#[derive(Clone, Copy)]
struct Point {
    x: Fe,
    y: Fe,
    z: Fe,
    t: Fe,
}

impl Point {
    const IDENTITY: Point = Point {
        x: Fe::ZERO,
        y: Fe::ONE,
        z: Fe::ONE,
        t: Fe::ZERO,
    };

    /// RFC 8032 section 5.1.4, addition.
    fn add(&self, q: &Point) -> Point {
        let c = consts();
        let a = self.y.sub(self.x).mul(q.y.sub(q.x));
        let b = self.y.add(self.x).mul(q.y.add(q.x));
        let cc = self.t.mul(c.d2).mul(q.t);
        let dd = self.z.add(self.z).mul(q.z);
        let (e, f, g, h) = (b.sub(a), dd.sub(cc), dd.add(cc), b.add(a));
        Point {
            x: e.mul(f),
            y: g.mul(h),
            t: e.mul(h),
            z: f.mul(g),
        }
    }

    /// RFC 8032 section 5.1.4, doubling.
    fn double(&self) -> Point {
        let a = self.x.square();
        let b = self.y.square();
        let zz = self.z.square();
        let c = zz.add(zz);
        let h = a.add(b);
        let e = h.sub(self.x.add(self.y).square());
        let g = a.sub(b);
        let f = c.add(g);
        Point {
            x: e.mul(f),
            y: g.mul(h),
            t: e.mul(h),
            z: f.mul(g),
        }
    }

    /// Whether [8]P is the identity: P is one of the eight points of order 1, 2, 4 or 8. Public data only.
    fn is_small_order(&self) -> bool {
        let p8 = self.double().double().double();
        p8.x.is_zero() && p8.y.equals(p8.z)
    }

    fn neg(&self) -> Point {
        Point {
            x: self.x.neg(),
            y: self.y,
            z: self.z,
            t: self.t.neg(),
        }
    }

    fn select(a: &Point, b: &Point, choice: u64) -> Point {
        Point {
            x: Fe::select(a.x, b.x, choice),
            y: Fe::select(a.y, b.y, choice),
            z: Fe::select(a.z, b.z, choice),
            t: Fe::select(a.t, b.t, choice),
        }
    }

    /// RFC 8032 section 5.1.2: y with the low bit of x in bit 255.
    fn encode(&self) -> [u8; 32] {
        let zi = self.z.invert();
        let (x, y) = (self.x.mul(zi), self.y.mul(zi));
        let mut out = y.to_bytes();
        out[31] |= (x.is_negative() as u8) << 7;
        out
    }

    /// RFC 8032 section 5.1.3, strict: a y at or above p fails, as does any encoding of no curve point.
    fn decode(b: &[u8; 32]) -> Option<Point> {
        if !Fe::is_canonical_encoding(b) {
            return None;
        }
        let c = consts();
        let y = Fe::from_bytes(b);
        let x = recover_x(y, b[31] >> 7 == 1, c.d, c.sqrt_m1)?;
        Some(Point {
            x,
            y,
            z: Fe::ONE,
            t: x.mul(y),
        })
    }

    /// [k]P for a secret k (bits 0 to 255 of 32 little-endian bytes): double-and-add-always with constant-time
    /// selection, so the operations do not depend on k.
    fn mul_secret(&self, k: &[u8; 32]) -> Point {
        let mut q = Point::IDENTITY;
        for i in (0..256).rev() {
            q = q.double();
            let sum = q.add(self);
            let bit = std::hint::black_box(((k[i / 8] >> (i % 8)) & 1) as u64);
            q = Point::select(&q, &sum, bit);
        }
        q
    }

    /// [a]P + [b]Q for public a and b: interleaved (Straus) double-and-add, variable time.
    fn mul2_public(p: &Point, a: &[u8; 32], q: &Point, b: &[u8; 32]) -> Point {
        let pq = p.add(q);
        let mut r = Point::IDENTITY;
        for i in (0..256).rev() {
            r = r.double();
            match ((a[i / 8] >> (i % 8)) & 1, (b[i / 8] >> (i % 8)) & 1) {
                (1, 1) => r = r.add(&pq),
                (1, 0) => r = r.add(p),
                (0, 1) => r = r.add(q),
                _ => {}
            }
        }
        r
    }
}

/// An Ed25519 signing key: the 32-byte seed and what RFC 8032 section 5.1.5 derives from it. Its secret bytes are
/// overwritten when it is dropped.
pub struct SigningKey {
    seed: [u8; SECRET_KEY_LEN],
    /// The clamped secret scalar s (section 5.1.5 steps 2 and 3).
    s: [u8; 32],
    /// The second half of SHA-512(seed), the nonce prefix (section 5.1.6 step 1).
    prefix: [u8; 32],
    public: [u8; PUBLIC_KEY_LEN],
}

impl SigningKey {
    /// The key for a 32-byte seed (RFC 8032 section 5.1.5).
    pub fn from_seed(seed: &[u8; SECRET_KEY_LEN]) -> SigningKey {
        let h = Sha512::digest(seed);
        let mut s: [u8; 32] = h[..32].try_into().expect("32 bytes");
        s[0] &= 248;
        s[31] &= 127;
        s[31] |= 64;
        let prefix = h[32..].try_into().expect("32 bytes");
        let public = consts().b.mul_secret(&s).encode();
        SigningKey {
            seed: *seed,
            s,
            prefix,
            public,
        }
    }

    /// A new key from the operating system's cryptographic random source (`getrandom(2)` on Linux,
    /// `BCryptGenRandom` on Windows, through `crossdb-sys`).
    pub fn generate() -> std::io::Result<SigningKey> {
        let mut seed = [0u8; SECRET_KEY_LEN];
        crossdb_sys::random_bytes(&mut seed)?;
        let key = SigningKey::from_seed(&seed);
        wipe(&mut seed);
        Ok(key)
    }

    /// The 32-byte seed, for storing the key.
    pub fn seed(&self) -> &[u8; SECRET_KEY_LEN] {
        &self.seed
    }

    /// The encoded public key A.
    pub fn public_key(&self) -> [u8; PUBLIC_KEY_LEN] {
        self.public
    }

    /// The signature of `msg` (RFC 8032 section 5.1.6).
    pub fn sign(&self, msg: &[u8]) -> [u8; SIGNATURE_LEN] {
        let mut h = Sha512::new();
        h.update(&self.prefix);
        h.update(msg);
        let mut r = scalar::reduce512(&h.finish());
        let big_r = consts().b.mul_secret(&r).encode();
        let k = challenge(&big_r, &self.public, msg);
        let s = scalar::mul_add(&k, &self.s, &r);
        wipe(&mut r);
        let mut sig = [0u8; SIGNATURE_LEN];
        sig[..32].copy_from_slice(&big_r);
        sig[32..].copy_from_slice(&s);
        sig
    }
}

impl Drop for SigningKey {
    fn drop(&mut self) {
        wipe(&mut self.seed);
        wipe(&mut self.s);
        wipe(&mut self.prefix);
    }
}

impl fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningKey")
            .field("public", &self.public)
            .finish_non_exhaustive()
    }
}

/// Overwrites `b` with zeros. `black_box` keeps the compiler from removing the writes as dead stores; std offers no
/// stronger guarantee without `unsafe`, so this is best effort.
fn wipe(b: &mut [u8]) {
    b.fill(0);
    std::hint::black_box(&b);
}

/// k = SHA-512(R || A || M) mod L (section 5.1.6 step 3 and section 5.1.7 step 2).
fn challenge(r: &[u8; 32], a: &[u8; 32], msg: &[u8]) -> [u8; 32] {
    let mut h = Sha512::new();
    h.update(r);
    h.update(a);
    h.update(msg);
    scalar::reduce512(&h.finish())
}

/// Why a signature was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyError {
    /// S is not below L.
    NonCanonicalS,
    /// The public key is not the canonical encoding of a curve point.
    BadPublicKey,
    /// R is not the canonical encoding of a curve point.
    BadR,
    /// The public key or R is a point of small order (order 1, 2, 4 or 8).
    SmallOrder,
    /// The group equation does not hold.
    Mismatch,
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            VerifyError::NonCanonicalS => "signature scalar S is not below the group order",
            VerifyError::BadPublicKey => "public key is not a canonical curve point",
            VerifyError::BadR => "signature point R is not a canonical curve point",
            VerifyError::SmallOrder => "public key or signature point R has small order",
            VerifyError::Mismatch => "signature does not match the message and public key",
        })
    }
}

impl std::error::Error for VerifyError {}

/// Verifies `sig` on `msg` under `public` (RFC 8032 section 5.1.7, strict and cofactorless, small-order A and R
/// rejected).
pub fn verify(
    public: &[u8; PUBLIC_KEY_LEN],
    msg: &[u8],
    sig: &[u8; SIGNATURE_LEN],
) -> Result<(), VerifyError> {
    let r_bytes: &[u8; 32] = sig[..32].try_into().expect("32 bytes");
    let s: &[u8; 32] = sig[32..].try_into().expect("32 bytes");
    if !scalar::is_canonical(s) {
        return Err(VerifyError::NonCanonicalS);
    }
    let a = Point::decode(public).ok_or(VerifyError::BadPublicKey)?;
    let r = Point::decode(r_bytes).ok_or(VerifyError::BadR)?;
    if a.is_small_order() || r.is_small_order() {
        return Err(VerifyError::SmallOrder);
    }
    let k = challenge(r_bytes, public, msg);
    // [S]B - [k]A' must equal R. R decoded canonically, and the encoding of a point is unique, so comparing encodings
    // compares points.
    let check = Point::mul2_public(&consts().b, s, &a.neg(), &k);
    if check.encode() == *r_bytes {
        Ok(())
    } else {
        Err(VerifyError::Mismatch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_point_encodes_as_rfc_8032_says() {
        // Section 5.1: B's y is 4/5; its encoding is 0x58 followed by 0x66s.
        let mut want = [0x66u8; 32];
        want[0] = 0x58;
        assert_eq!(consts().b.encode(), want);
    }

    #[test]
    fn base_point_has_order_l() {
        let l = scalar::l_bytes();
        assert_eq!(consts().b.mul_secret(&l).encode(), Point::IDENTITY.encode());
    }

    #[test]
    fn identity_public_key_is_refused() {
        // The identity encodes as y = 1, x = 0. Any R = [S]B satisfies the equation under it, so it must be refused.
        let mut id = [0u8; 32];
        id[0] = 1;
        let key = SigningKey::from_seed(&[1u8; 32]);
        let mut sig = [0u8; 64];
        sig[..32].copy_from_slice(&key.public_key()); // R = [s]B for some s
        assert_eq!(verify(&id, b"any", &sig), Err(VerifyError::SmallOrder));
    }

    #[test]
    fn sign_then_verify_and_tamper() {
        let key = SigningKey::from_seed(&[7u8; 32]);
        let sig = key.sign(b"manifest");
        assert_eq!(verify(&key.public_key(), b"manifest", &sig), Ok(()));
        assert_eq!(
            verify(&key.public_key(), b"manifesT", &sig),
            Err(VerifyError::Mismatch)
        );
        let mut bad = sig;
        bad[63] |= 0x80;
        assert_eq!(
            verify(&key.public_key(), b"manifest", &bad),
            Err(VerifyError::NonCanonicalS)
        );
    }
}
