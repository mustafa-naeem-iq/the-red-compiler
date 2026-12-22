pub type SlotId = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SlotKey {
    pub lo: u64,
    pub hi: u64,
}

fn fnv1a_64(seed: u64, bytes: &[u8]) -> u64 {
    let mut h = seed;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

impl SlotKey {
    /// Derives a deterministic 128-bit identity from namespace, bytecode/IR bytes, and VM epoch.
    pub fn from_parts(namespace: &str, bytecode: &[u8], epoch: u64) -> Self {
        let mut lo = fnv1a_64(0xCBF2_9CE4_8422_2325, namespace.as_bytes());
        lo = fnv1a_64(lo ^ 0xFF, bytecode);
        lo = fnv1a_64(lo, &epoch.to_le_bytes());

        let mut hi = fnv1a_64(0x8422_2325_CBF2_9CE4, &epoch.to_le_bytes());
        hi = fnv1a_64(hi ^ 0xA5, bytecode);
        hi = fnv1a_64(hi, namespace.as_bytes());

        Self {
            lo: splitmix64(lo),
            hi: splitmix64(hi),
        }
    }
}

/// Computes an IEEE 802.3 CRC32 checksum.
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_key_is_deterministic_and_sensitive_to_epoch_and_bytes() {
        let k1 = SlotKey::from_parts("ruby:4.0:A#b", b"abc", 1);
        let k2 = SlotKey::from_parts("ruby:4.0:A#b", b"abc", 1);
        let k3 = SlotKey::from_parts("ruby:4.0:A#b", b"abc", 2);
        let k4 = SlotKey::from_parts("ruby:4.0:A#b", b"abd", 1);
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);
        assert_ne!(k1, k4);
    }

    #[test]
    fn crc32_matches_standard_vector() {
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    }
}
