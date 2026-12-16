//! Pure-Rust IEEE 802.3 CRC32 (polynomial `0xEDB8_8320`, reflected).
//! Zero external dependencies, `const fn` capable.

const CRC32_POLY: u32 = 0xEDB8_8320;

const fn make_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ CRC32_POLY;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const CRC32_TABLE: [u32; 256] = make_table();

/// Compute standard IEEE 802.3 CRC32 over `data`.
#[inline]
pub const fn crc32_ieee(data: &[u8]) -> u32 {
    crc32_update(0, data)
}

/// Streaming CRC32 update given a previous finalized CRC32 value (pass `0` initially).
#[inline]
pub const fn crc32_update(prev_crc: u32, data: &[u8]) -> u32 {
    let mut crc = !prev_crc;
    let mut i = 0usize;
    while i < data.len() {
        let idx = ((crc ^ (data[i] as u32)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
        i += 1;
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_check_vector() {
        // IEEE 802.3 CRC32 of "123456789" is 0xCBF43926
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn empty_and_streaming() {
        assert_eq!(crc32_ieee(b""), 0x0000_0000);
        let c1 = crc32_update(0, b"1234");
        let c2 = crc32_update(c1, b"56789");
        assert_eq!(c2, 0xCBF4_3926);
    }
}
