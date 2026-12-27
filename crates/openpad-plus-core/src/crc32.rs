const fn generate_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

const CRC32_TABLE: [u32; 256] = generate_table();

/// Streaming IEEE 802.3 CRC32 hasher so callers can hash `ropey::Rope::chunks()` with zero cloning.
#[derive(Debug, Clone, Copy)]
pub struct Crc32Hasher {
    state: u32,
}

impl Default for Crc32Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32Hasher {
    pub const fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        let mut crc = self.state;
        for &b in bytes {
            let idx = ((crc ^ b as u32) & 0xFF) as usize;
            crc = CRC32_TABLE[idx] ^ (crc >> 8);
        }
        self.state = crc;
    }

    pub const fn finalize(self) -> u32 {
        !self.state
    }
}

pub fn checksum(bytes: &[u8]) -> u32 {
    let mut hasher = Crc32Hasher::new();
    hasher.update(bytes);
    hasher.finalize()
}

/// Computes CRC32 across an iterator of byte slices without cloning into a contiguous buffer.
pub fn checksum_chunks<'a>(chunks: impl IntoIterator<Item = &'a [u8]>) -> u32 {
    let mut hasher = Crc32Hasher::new();
    for chunk in chunks {
        hasher.update(chunk);
    }
    hasher.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_matches_contiguous_checksum() {
        let whole = b"OpenPad+ streaming CRC32 check!";
        let streamed = checksum_chunks([&whole[..8], &whole[8..18], &whole[18..]]);
        assert_eq!(streamed, checksum(whole));
    }
}
