//! The reflected CRC-32 the journal formats check their records with (#2407): one table builder over the
//! polynomial, so RJ01's CRC-32C and RJS0's CRC-32/IEEE differ only in the polynomial they name. Not
//! cryptography: a CRC detects torn and corrupt records.

/// CRC-32C (Castagnoli), reflected: RJ01 records.
pub(crate) const CASTAGNOLI: u32 = 0x82F6_3B78;

/// CRC-32/IEEE 802.3, reflected: RJS0 frames.
pub(crate) const IEEE: u32 = 0xEDB8_8320;

/// The register a CRC starts from, and the mask [`finish`] applies.
pub(crate) const INIT: u32 = 0xFFFF_FFFF;

/// The byte table of the reflected CRC-32 over `poly`, built at compile time.
pub(crate) const fn table(poly: u32) -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { poly ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[n] = c;
        n += 1;
    }
    t
}

/// The CRC register `crc` after `bytes`, by `table` (one of [`table`]'s).
pub(crate) fn update(table: &[u32; 256], mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        crc = table[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

/// The checksum a CRC register stands for once all its bytes are in.
pub(crate) const fn finish(crc: u32) -> u32 {
    crc ^ INIT
}

#[cfg(test)]
mod tests {
    use super::*;

    static C: [u32; 256] = table(CASTAGNOLI);
    static I: [u32; 256] = table(IEEE);

    fn whole(t: &[u32; 256], bytes: &[u8]) -> u32 {
        finish(update(t, INIT, bytes))
    }

    /// The published check values (the CRC of the ASCII `"123456789"`): CRC-32C `0xE3069283` and
    /// CRC-32/IEEE `0xCBF43926` (the catalogue of parametrised CRC algorithms, "CRC-32/ISCSI" and
    /// "CRC-32/ISO-HDLC").
    #[test]
    fn each_polynomial_gives_its_published_check_value() {
        assert_eq!(whole(&C, b"123456789"), 0xE306_9283);
        assert_eq!(whole(&I, b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn the_edges_hold_per_polynomial() {
        assert_eq!(whole(&C, b""), 0);
        assert_eq!(whole(&I, b""), 0);
        // Entry 0x80 is the polynomial itself (seven plain shifts, then one XOR); entry 0 is 0 for any.
        assert_eq!((C[0], I[0]), (0, 0));
        assert_eq!(C[128], CASTAGNOLI);
        assert_eq!(I[128], IEEE);
        assert_eq!(whole(&I, b"a"), 0xE8B7_BE43);
        assert_eq!(whole(&C, b"a"), 0xC1D0_4330);
    }

    #[test]
    fn a_crc_fed_in_pieces_equals_the_whole() {
        for t in [&C, &I] {
            let split = finish(update(t, update(t, INIT, b"1234"), b"56789"));
            assert_eq!(split, whole(t, b"123456789"));
        }
    }
}
