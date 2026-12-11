//! Arithmetic modulo L = 2^252 + 27742317777372353535851937790883648493, the order of edwards25519's base point
//! (RFC 8032 section 5.1). Scalars are 32 bytes, little-endian.
//!
//! [`reduce512`] and [`mul_add`] handle secret values (the signing key and nonce), so they run a fixed sequence of
//! operations: reduction is bit-by-bit shift-and-subtract with a masked subtraction, never a branch on the data.

/// L as four little-endian 64-bit words: 2^252 + 0x14def9dea2f79cd65812631a5cf5d3ed.
const L: [u64; 4] = [
    0x5812631a5cf5d3ed,
    0x14def9dea2f79cd6,
    0,
    0x1000000000000000,
];

/// The encoding of L, for the canonical-scalar check.
pub(crate) fn l_bytes() -> [u8; 32] {
    words_to_bytes(&L)
}

fn bytes_to_words<const N: usize>(b: &[u8]) -> [u64; N] {
    let mut w = [0u64; N];
    for (i, c) in b.as_chunks::<8>().0.iter().enumerate() {
        w[i] = u64::from_le_bytes(*c);
    }
    w
}

fn words_to_bytes(w: &[u64; 4]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (o, x) in out.as_chunks_mut::<8>().0.iter_mut().zip(w) {
        *o = x.to_le_bytes();
    }
    out
}

/// Reduces a 512-bit little-endian number modulo L.
pub(crate) fn reduce512(x: &[u8; 64]) -> [u8; 32] {
    reduce_words(&bytes_to_words::<8>(x))
}

fn reduce_words(x: &[u64; 8]) -> [u8; 32] {
    // Invariant: rem < L < 2^253, so 2*rem + 1 < 2^254 fits in four words.
    let mut rem = [0u64; 4];
    for i in (0..512).rev() {
        let bit = (x[i / 64] >> (i % 64)) & 1;
        rem = [
            rem[0] << 1 | bit,
            rem[1] << 1 | rem[0] >> 63,
            rem[2] << 1 | rem[1] >> 63,
            rem[3] << 1 | rem[2] >> 63,
        ];
        // t = rem - L; keep it when there was no borrow (rem >= L).
        let mut t = [0u64; 4];
        let mut borrow = 0u64;
        for j in 0..4 {
            let (d1, b1) = rem[j].overflowing_sub(L[j]);
            let (d2, b2) = d1.overflowing_sub(borrow);
            t[j] = d2;
            borrow = (b1 | b2) as u64;
        }
        let keep_t = std::hint::black_box(borrow.wrapping_sub(1)); // all ones when borrow == 0
        for j in 0..4 {
            rem[j] ^= keep_t & (rem[j] ^ t[j]);
        }
    }
    words_to_bytes(&rem)
}

/// (a * b + c) mod L, where a, b and c are 32-byte little-endian numbers (each below 2^256).
pub(crate) fn mul_add(a: &[u8; 32], b: &[u8; 32], c: &[u8; 32]) -> [u8; 32] {
    let (a, b, c) = (
        bytes_to_words::<4>(a),
        bytes_to_words::<4>(b),
        bytes_to_words::<4>(c),
    );
    let mut r = [0u64; 8];
    for i in 0..4 {
        let mut carry = 0u128;
        for j in 0..4 {
            let t = r[i + j] as u128 + (a[i] as u128) * (b[j] as u128) + carry;
            r[i + j] = t as u64;
            carry = t >> 64;
        }
        r[i + 4] = carry as u64;
    }
    // Callers pass a < L < 2^253 (a reduced hash) and b < 2^256 (the clamped secret scalar), so a*b < 2^509 and adding
    // c < 2^256 cannot overflow 512 bits; carry through all words.
    let mut carry = 0u128;
    for (i, w) in r.iter_mut().enumerate() {
        let t = *w as u128 + if i < 4 { c[i] as u128 } else { 0 } + carry;
        *w = t as u64;
        carry = t >> 64;
    }
    reduce_words(&r)
}

/// Whether `s` is below L: RFC 8032 section 5.1.7 step 1 ("If ... S is not in the range 0 <= S < L ... the
/// signature is invalid"). Public data only.
pub(crate) fn is_canonical(s: &[u8; 32]) -> bool {
    let l = l_bytes();
    for i in (0..32).rev() {
        if s[i] != l[i] {
            return s[i] < l[i];
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l_reduces_to_zero_and_l_minus_one_is_canonical() {
        let mut x = [0u8; 64];
        x[..32].copy_from_slice(&l_bytes());
        assert_eq!(reduce512(&x), [0u8; 32]);
        let mut lm1 = l_bytes();
        lm1[0] -= 1;
        assert!(is_canonical(&lm1));
        assert!(!is_canonical(&l_bytes()));
        x[..32].copy_from_slice(&lm1);
        assert_eq!(reduce512(&x), lm1);
    }

    #[test]
    fn two_to_the_256_mod_l() {
        // 2^256 mod L = 16 * (2^252 mod L) = 16 * (L - 2^252 subtracted) = -16 * 0x14def9dea2f79cd65812631a5cf5d3ed mod L.
        let mut x = [0u8; 64];
        x[32] = 1;
        let r = reduce512(&x);
        // Check r + 16 * c == 0 mod L by computing (r + 16*c) mod L with mul_add.
        let mut c = [0u8; 32];
        c[..16].copy_from_slice(&0x14def9dea2f79cd65812631a5cf5d3edu128.to_le_bytes());
        let mut sixteen = [0u8; 32];
        sixteen[0] = 16;
        assert_eq!(mul_add(&sixteen, &c, &r), [0u8; 32]);
    }

    #[test]
    fn mul_add_small() {
        let n = |v: u64| {
            let mut b = [0u8; 32];
            b[..8].copy_from_slice(&v.to_le_bytes());
            b
        };
        assert_eq!(mul_add(&n(6), &n(7), &n(8)), n(50));
    }
}
