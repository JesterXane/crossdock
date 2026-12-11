//! Arithmetic in GF(p), p = 2^255 - 19, the field of edwards25519 (RFC 8032 section 5.1, RFC 7748 section 4.1).
//!
//! An element is five 51-bit limbs, little-endian: value = l0 + l1*2^51 + l2*2^102 + l3*2^153 + l4*2^204. Products
//! use `u128`. Every operation runs the same instructions whatever the values, with no data-dependent branch or table
//! index, so signing (which handles secret values) does not leak them through timing. Only [`Fe::to_bytes`] fully
//! reduces; the other operations keep limbs below 2^52, small enough that a product cannot overflow `u128`.

const MASK51: u64 = (1 << 51) - 1;

/// An element of GF(2^255 - 19), not necessarily fully reduced.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fe(pub(crate) [u64; 5]);

impl Fe {
    pub(crate) const ZERO: Fe = Fe([0; 5]);
    pub(crate) const ONE: Fe = Fe([1, 0, 0, 0, 0]);

    /// Reads 32 little-endian bytes, ignoring the top bit (bit 255), as RFC 8032 section 5.1.3 step 1 does. The result
    /// may be at or above p; [`Fe::is_canonical_encoding`] checks for that.
    pub(crate) fn from_bytes(b: &[u8; 32]) -> Fe {
        let w = |i: usize| u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
        let (w0, w1, w2, w3) = (w(0), w(1), w(2), w(3));
        Fe([
            w0 & MASK51,
            ((w0 >> 51) | (w1 << 13)) & MASK51,
            ((w1 >> 38) | (w2 << 26)) & MASK51,
            ((w2 >> 25) | (w3 << 39)) & MASK51,
            (w3 >> 12) & MASK51,
        ])
    }

    /// The canonical little-endian encoding of the fully reduced value (below p), top bit clear.
    pub(crate) fn to_bytes(self) -> [u8; 32] {
        let mut l = self.carried().0;
        // l < 2^255 + small. Add 19 and see whether the sum reaches 2^255: that is exactly when l >= p.
        let mut q = (l[0] + 19) >> 51;
        q = (l[1] + q) >> 51;
        q = (l[2] + q) >> 51;
        q = (l[3] + q) >> 51;
        q = (l[4] + q) >> 51;
        // Subtract q*p = q*2^255 - 19q: add 19q, carry, and drop bit 255.
        l[0] += 19 * q;
        l[1] += l[0] >> 51;
        l[0] &= MASK51;
        l[2] += l[1] >> 51;
        l[1] &= MASK51;
        l[3] += l[2] >> 51;
        l[2] &= MASK51;
        l[4] += l[3] >> 51;
        l[3] &= MASK51;
        l[4] &= MASK51;
        let words = [
            l[0] | (l[1] << 51),
            (l[1] >> 13) | (l[2] << 38),
            (l[2] >> 26) | (l[3] << 25),
            (l[3] >> 39) | (l[4] << 12),
        ];
        let mut out = [0u8; 32];
        for (o, w) in out.as_chunks_mut::<8>().0.iter_mut().zip(words) {
            *o = w.to_le_bytes();
        }
        out
    }

    /// Whether `b`, with its top bit ignored, encodes a value below p, the strict check RFC 8032 section 5.1.3 step 1
    /// describes ("If the resulting value is >= p, decoding fails"). Used on public data only.
    pub(crate) fn is_canonical_encoding(b: &[u8; 32]) -> bool {
        let mut y = *b;
        y[31] &= 0x7f;
        Fe::from_bytes(&y).to_bytes() == y
    }

    /// One carry pass, leaving every limb below 2^51 plus a small carry into l0.
    fn carried(self) -> Fe {
        let mut l = self.0;
        let c = l[0] >> 51;
        l[0] &= MASK51;
        l[1] += c;
        let c = l[1] >> 51;
        l[1] &= MASK51;
        l[2] += c;
        let c = l[2] >> 51;
        l[2] &= MASK51;
        l[3] += c;
        let c = l[3] >> 51;
        l[3] &= MASK51;
        l[4] += c;
        let c = l[4] >> 51;
        l[4] &= MASK51;
        l[0] += c * 19;
        Fe(l)
    }

    pub(crate) fn add(self, b: Fe) -> Fe {
        let (a, b) = (self.0, b.0);
        Fe([
            a[0] + b[0],
            a[1] + b[1],
            a[2] + b[2],
            a[3] + b[3],
            a[4] + b[4],
        ])
        .carried()
    }

    /// a - b, computed as a + 2p - b so no limb goes negative (inputs carried, limbs below 2^51 + 2^13).
    pub(crate) fn sub(self, b: Fe) -> Fe {
        let (a, b) = (self.0, b.carried().0);
        Fe([
            (a[0] + 0xfffffffffffda) - b[0],
            (a[1] + 0xffffffffffffe) - b[1],
            (a[2] + 0xffffffffffffe) - b[2],
            (a[3] + 0xffffffffffffe) - b[3],
            (a[4] + 0xffffffffffffe) - b[4],
        ])
        .carried()
    }

    pub(crate) fn neg(self) -> Fe {
        Fe::ZERO.sub(self)
    }

    pub(crate) fn mul(self, b: Fe) -> Fe {
        let (a, b) = (self.0, b.0);
        let m = |x: u64, y: u64| (x as u128) * (y as u128);
        let (b1, b2, b3, b4) = (b[1] * 19, b[2] * 19, b[3] * 19, b[4] * 19);
        let r0 = m(a[0], b[0]) + m(a[1], b4) + m(a[2], b3) + m(a[3], b2) + m(a[4], b1);
        let r1 = m(a[0], b[1]) + m(a[1], b[0]) + m(a[2], b4) + m(a[3], b3) + m(a[4], b2);
        let r2 = m(a[0], b[2]) + m(a[1], b[1]) + m(a[2], b[0]) + m(a[3], b4) + m(a[4], b3);
        let r3 = m(a[0], b[3]) + m(a[1], b[2]) + m(a[2], b[1]) + m(a[3], b[0]) + m(a[4], b4);
        let r4 = m(a[0], b[4]) + m(a[1], b[3]) + m(a[2], b[2]) + m(a[3], b[1]) + m(a[4], b[0]);
        let mask = MASK51 as u128;
        let r1 = r1 + (r0 >> 51);
        let r2 = r2 + (r1 >> 51);
        let r3 = r3 + (r2 >> 51);
        let r4 = r4 + (r3 >> 51);
        let c = (r4 >> 51) as u64;
        let mut l = [
            (r0 & mask) as u64,
            (r1 & mask) as u64,
            (r2 & mask) as u64,
            (r3 & mask) as u64,
            (r4 & mask) as u64,
        ];
        l[0] += c * 19;
        l[1] += l[0] >> 51;
        l[0] &= MASK51;
        Fe(l)
    }

    pub(crate) fn square(self) -> Fe {
        self.mul(self)
    }

    /// self^e for a public exponent `e` (32 bytes, little-endian), by left-to-right square-and-multiply. The exponents
    /// used are constants, so the sequence of operations is fixed.
    fn pow(self, e: &[u8; 32]) -> Fe {
        let mut r = Fe::ONE;
        for i in (0..256).rev() {
            r = r.square();
            if (e[i / 8] >> (i % 8)) & 1 == 1 {
                r = r.mul(self);
            }
        }
        r
    }

    /// The inverse, as self^(p-2) (Fermat). Zero maps to zero.
    pub(crate) fn invert(self) -> Fe {
        // p - 2 = 2^255 - 21.
        let mut e = [0xffu8; 32];
        e[0] = 0xeb;
        e[31] = 0x7f;
        self.pow(&e)
    }

    /// self^((p-5)/8), the exponent RFC 8032 section 5.1.3 step 3 uses for the square root candidate.
    pub(crate) fn pow_p58(self) -> Fe {
        // (p - 5) / 8 = 2^252 - 3.
        let mut e = [0xffu8; 32];
        e[0] = 0xfd;
        e[31] = 0x0f;
        self.pow(&e)
    }

    /// sqrt(-1) = 2^((p-1)/4) (RFC 8032 section 5.1.3 step 3).
    pub(crate) fn sqrt_m1() -> Fe {
        // (p - 1) / 4 = 2^253 - 5.
        let mut e = [0xffu8; 32];
        e[0] = 0xfb;
        e[31] = 0x1f;
        Fe([2, 0, 0, 0, 0]).pow(&e)
    }

    /// Whether the fully reduced value is odd: the "negative" x of RFC 8032 section 5.1.2.
    pub(crate) fn is_negative(self) -> bool {
        self.to_bytes()[0] & 1 == 1
    }

    pub(crate) fn is_zero(self) -> bool {
        self.to_bytes() == [0u8; 32]
    }

    /// Equality of the reduced values. Public data only (used in decoding).
    pub(crate) fn equals(self, b: Fe) -> bool {
        self.to_bytes() == b.to_bytes()
    }

    /// `b` if `choice` is 1, `a` if 0, with no branch on `choice`.
    pub(crate) fn select(a: Fe, b: Fe, choice: u64) -> Fe {
        let mask = std::hint::black_box(0u64.wrapping_sub(choice));
        let mut r = a.0;
        for (x, y) in r.iter_mut().zip(b.0) {
            *x ^= mask & (*x ^ y);
        }
        Fe(r)
    }

    pub(crate) fn from_u64(v: u64) -> Fe {
        Fe([v & MASK51, v >> 51, 0, 0, 0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p_minus(k: u8) -> [u8; 32] {
        let mut b = [0xffu8; 32];
        b[0] = 0xed - k;
        b[31] = 0x7f;
        b
    }

    #[test]
    fn reduces_p_to_zero_and_p_plus_one_to_one() {
        // p = 2^255 - 19 is encoded ed ff .. ff 7f.
        assert_eq!(Fe::from_bytes(&p_minus(0)).to_bytes(), [0u8; 32]);
        let mut p1 = p_minus(0);
        p1[0] = 0xee;
        assert_eq!(Fe::from_bytes(&p1).to_bytes(), Fe::ONE.to_bytes());
        assert!(!Fe::is_canonical_encoding(&p_minus(0)));
        assert!(Fe::is_canonical_encoding(&p_minus(1)));
    }

    #[test]
    fn inverse_and_sqrt_m1() {
        let x = Fe::from_u64(121666);
        assert!(x.mul(x.invert()).equals(Fe::ONE));
        let i = Fe::sqrt_m1();
        assert!(i.square().equals(Fe::ONE.neg()));
    }

    #[test]
    fn sub_wraps() {
        assert!(Fe::ZERO.sub(Fe::ONE).equals(Fe::from_bytes(&p_minus(1))));
        assert!(Fe::ONE.neg().add(Fe::ONE).is_zero());
    }

    #[test]
    fn select_picks() {
        let (a, b) = (Fe::from_u64(5), Fe::from_u64(9));
        assert!(Fe::select(a, b, 0).equals(a));
        assert!(Fe::select(a, b, 1).equals(b));
    }
}
