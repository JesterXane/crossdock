//! CRC32C (Castagnoli, reflected polynomial 0x82F63B78), the checksum of iSCSI (RFC 3720), of Kafka's record batch
//! v2 and of the broker's segment logs.
//!
//! Two paths compute the same value:
//!
//! - **hardware:** the SSE4.2 `crc32` instruction on x86_64, the ARMv8 CRC32C instructions on aarch64, chosen at
//!   run time after feature detection;
//! - **software:** a table-driven "slicing-by-8" loop, used when the CPU has no CRC instruction.
//!
//! [`append`] picks the fastest available path. Tests check both against the RFC 3720 appendix B.4 vectors and
//! against each other.

/// The reflected Castagnoli polynomial.
pub const POLYNOMIAL: u32 = 0x82F6_3B78;

/// The CRC32C of `data`.
pub fn crc32c(data: &[u8]) -> u32 {
    append(0, data)
}

/// Continues a CRC32C: `append(crc32c(a), b) == crc32c(a ++ b)`.
pub fn append(crc: u32, data: &[u8]) -> u32 {
    match append_hardware(crc, data) {
        Some(value) => value,
        None => append_software(crc, data),
    }
}

/// Whether this CPU has a CRC32C instruction that [`append_hardware`] uses.
pub fn hardware_available() -> bool {
    hardware::available()
}

/// The hardware path, or `None` when the CPU has no CRC32C instruction. Under Miri, x86_64 reports SSE4.2 only
/// when the code is compiled with it (`-C target-feature=+sse4.2`), and the aarch64 path is not built.
pub fn append_hardware(crc: u32, data: &[u8]) -> Option<u32> {
    hardware::append(crc, data)
}

/// The software path: table-driven, slicing by 8 bytes.
pub fn append_software(crc: u32, data: &[u8]) -> u32 {
    let mut state = !crc;
    let (chunks, remainder) = data.as_chunks::<8>();
    for chunk in chunks {
        let low = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) ^ state;
        let high = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        state = TABLES[7][(low & 0xFF) as usize]
            ^ TABLES[6][((low >> 8) & 0xFF) as usize]
            ^ TABLES[5][((low >> 16) & 0xFF) as usize]
            ^ TABLES[4][(low >> 24) as usize]
            ^ TABLES[3][(high & 0xFF) as usize]
            ^ TABLES[2][((high >> 8) & 0xFF) as usize]
            ^ TABLES[1][((high >> 16) & 0xFF) as usize]
            ^ TABLES[0][(high >> 24) as usize];
    }
    for &byte in remainder {
        state = TABLES[0][((state ^ byte as u32) & 0xFF) as usize] ^ (state >> 8);
    }
    !state
}

/// `TABLES[0]` is the classic byte table; `TABLES[k][i]` is the CRC of byte `i` followed by `k` zero bytes.
static TABLES: [[u32; 256]; 8] = build_tables();

const fn build_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ POLYNOMIAL
            } else {
                crc >> 1
            };
            bit += 1;
        }
        tables[0][i] = crc;
        i += 1;
    }
    let mut k = 1;
    while k < 8 {
        let mut i = 0;
        while i < 256 {
            let previous = tables[k - 1][i];
            tables[k][i] = (previous >> 8) ^ tables[0][(previous & 0xFF) as usize];
            i += 1;
        }
        k += 1;
    }
    tables
}

#[cfg(target_arch = "x86_64")]
mod hardware {
    use core::arch::x86_64::{_mm_crc32_u8, _mm_crc32_u64};

    pub fn available() -> bool {
        std::arch::is_x86_feature_detected!("sse4.2")
    }

    pub fn append(crc: u32, data: &[u8]) -> Option<u32> {
        if !available() {
            return None;
        }
        // SAFETY: `append_sse42` only requires the `sse4.2` target feature, and `is_x86_feature_detected!` has just
        // confirmed that this CPU supports it.
        Some(unsafe { append_sse42(crc, data) })
    }

    #[target_feature(enable = "sse4.2")]
    fn append_sse42(crc: u32, data: &[u8]) -> u32 {
        let mut state = u64::from(!crc);
        let (chunks, remainder) = data.as_chunks::<8>();
        for &chunk in chunks {
            let word = u64::from_le_bytes(chunk);
            state = _mm_crc32_u64(state, word);
        }
        let mut state = state as u32;
        for &byte in remainder {
            state = _mm_crc32_u8(state, byte);
        }
        !state
    }
}

#[cfg(all(target_arch = "aarch64", not(miri)))]
mod hardware {
    use core::arch::aarch64::{__crc32cb, __crc32cd};

    pub fn available() -> bool {
        std::arch::is_aarch64_feature_detected!("crc")
    }

    pub fn append(crc: u32, data: &[u8]) -> Option<u32> {
        if !available() {
            return None;
        }
        // SAFETY: `append_armv8` only requires the `crc` target feature, and `is_aarch64_feature_detected!` has
        // just confirmed that this CPU supports it.
        Some(unsafe { append_armv8(crc, data) })
    }

    #[target_feature(enable = "crc")]
    fn append_armv8(crc: u32, data: &[u8]) -> u32 {
        let mut state = !crc;
        let (chunks, remainder) = data.as_chunks::<8>();
        for &chunk in chunks {
            let word = u64::from_le_bytes(chunk);
            state = __crc32cd(state, word);
        }
        for &byte in remainder {
            state = __crc32cb(state, byte);
        }
        !state
    }
}

#[cfg(any(
    all(miri, target_arch = "aarch64"),
    not(any(target_arch = "x86_64", target_arch = "aarch64"))
))]
mod hardware {
    pub fn available() -> bool {
        false
    }

    pub fn append(_crc: u32, _data: &[u8]) -> Option<u32> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `crc32c` line of the shared vector file, written by .NET through Crossdock.Messaging's `Crc32C`.
    #[test]
    fn every_crc32c_line_of_the_shared_vector_file_matches_dotnet() {
        let mut checked = 0;
        for v in crate::vectors::shared_vectors() {
            if v.algorithm == "crc32c" {
                assert_eq!(format!("{:08x}", crc32c(&v.input)), v.output, "{}", v.line);
                assert_eq!(
                    format!("{:08x}", append_software(0, &v.input)),
                    v.output,
                    "{}",
                    v.line
                );
                checked += 1;
            }
        }
        assert_eq!(checked, 268);
    }

    /// RFC 3720 (iSCSI), appendix B.4, plus the common "123456789" check value.
    fn vectors() -> Vec<(&'static str, Vec<u8>, u32)> {
        vec![
            ("empty", vec![], 0x0000_0000),
            ("123456789", b"123456789".to_vec(), 0xE306_9283),
            ("32 bytes of zeros", vec![0; 32], 0x8A91_36AA),
            ("32 bytes of 0xFF", vec![0xFF; 32], 0x62A8_AB43),
            ("32 incrementing bytes", (0..32u8).collect(), 0x46DD_794E),
            (
                "32 decrementing bytes",
                (0..32u8).rev().collect(),
                0x113F_DB5C,
            ),
            (
                "iSCSI read command PDU",
                vec![
                    0x01, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                    0x00, 0x00, 0x00, 0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
                    0x00, 0x14, 0x00, 0x00, 0x00, 0x18, 0x28, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                    0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                ],
                0xD996_3A56,
            ),
        ]
    }

    /// Bit by bit, straight from the definition.
    fn reference(data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in data {
            crc ^= byte as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ POLYNOMIAL
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    #[test]
    fn software_matches_the_published_vectors() {
        for (name, data, expected) in vectors() {
            assert_eq!(append_software(0, &data), expected, "{name}");
        }
    }

    #[test]
    fn the_dispatcher_matches_the_published_vectors() {
        for (name, data, expected) in vectors() {
            assert_eq!(crc32c(&data), expected, "{name}");
        }
    }

    #[test]
    fn hardware_matches_the_published_vectors_when_present() {
        if !hardware_available() {
            assert_eq!(append_hardware(0, b"x"), None);
            return;
        }
        for (name, data, expected) in vectors() {
            assert_eq!(append_hardware(0, &data), Some(expected), "{name}");
        }
    }

    #[test]
    fn both_paths_match_the_bitwise_reference_at_every_length_and_alignment() {
        let buffer: Vec<u8> = (0..300u32).map(|i| (i * 31 + 7) as u8).collect();
        let lengths: &[usize] = if cfg!(miri) {
            &[0, 1, 7, 8, 9, 15, 16, 17, 64]
        } else {
            &[
                0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 100, 255, 256,
                257, 290,
            ]
        };
        for &length in lengths {
            for start in 0..8 {
                let data = &buffer[start..start + length];
                let expected = reference(data);
                assert_eq!(append_software(0, data), expected, "software, len {length}");
                if let Some(hw) = append_hardware(0, data) {
                    assert_eq!(hw, expected, "hardware, len {length}");
                }
            }
        }
    }

    #[test]
    fn append_continues_a_checksum() {
        let data = b"The quick brown fox jumps over the lazy dog";
        for split in 0..=data.len() {
            let (a, b) = data.split_at(split);
            assert_eq!(append(crc32c(a), b), crc32c(data));
            assert_eq!(append_software(append_software(0, a), b), crc32c(data));
        }
    }
}
