//! Selection-vector compression tables, built at compile time and shared by the tiers that compress with a
//! shuffle (SSE4.2 and NEON use [`LUT4`], AVX2 uses [`LUT8`]), and by the bitmask-to-positions kernels (the first
//! 4 lanes of [`LUT8`] list the set bits of a nibble).

/// `LUT8[m]`: the positions of the set bits of `m`, then zeros: a `vpermd` control for 8 `u32` lanes.
#[cfg_attr(
    not(any(target_arch = "x86_64", target_arch = "aarch64")),
    allow(dead_code)
)]
pub static LUT8: [[u32; 8]; 256] = {
    let mut t = [[0u32; 8]; 256];
    let mut m = 0;
    while m < 256 {
        let mut n = 0;
        let mut j = 0;
        while j < 8 {
            if m & (1 << j) != 0 {
                t[m][n] = j as u32;
                n += 1;
            }
            j += 1;
        }
        m += 1;
    }
    t
};

/// `LUT4[m]`: a byte-shuffle control (`pshufb`, `tbl`) moving the selected `u32` lanes of 4 to the front. Byte
/// 0x80 selects zero on both instruction sets.
#[cfg_attr(
    not(any(target_arch = "x86_64", target_arch = "aarch64")),
    allow(dead_code)
)]
pub static LUT4: [[u8; 16]; 16] = {
    let mut t = [[0x80u8; 16]; 16];
    let mut m = 0;
    while m < 16 {
        let mut n = 0;
        let mut j = 0;
        while j < 4 {
            if m & (1 << j) != 0 {
                let mut b = 0;
                while b < 4 {
                    t[m][n * 4 + b] = (j * 4 + b) as u8;
                    b += 1;
                }
                n += 1;
            }
            j += 1;
        }
        m += 1;
    }
    t
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tables_list_the_set_bits_in_order() {
        for (m, row) in LUT8.iter().enumerate() {
            let want: Vec<u32> = (0..8).filter(|j| m & (1 << j) != 0).collect();
            assert_eq!(&row[..want.len()], &want[..]);
            assert!(row[want.len()..].iter().all(|&x| x == 0));
        }
        assert_eq!(
            LUT4[0b1010],
            [
                4, 5, 6, 7, 12, 13, 14, 15, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80
            ]
        );
    }
}
