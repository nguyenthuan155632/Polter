//! CRC-32C (Castagnoli, reflected polynomial 0x82F63B78), byte-wise table.

const fn build_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut j = 0;
        while j < 8 {
            c = if c & 1 != 0 {
                0x82F6_3B78 ^ (c >> 1)
            } else {
                c >> 1
            };
            j += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

static CRC32C_TABLE: [u32; 256] = build_table();

fn crc32c_extend(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = CRC32C_TABLE[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

/// CRC-32C of `data` (initial value and final xor 0xFFFFFFFF).
pub fn crc32c(data: &[u8]) -> u32 {
    !crc32c_extend(0xFFFF_FFFF, data)
}

/// CRC-32C of an SCTP packet with its checksum field (bytes 8..12) taken as zero.
pub(crate) fn packet_checksum(pkt: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    c = crc32c_extend(c, &pkt[..8]);
    c = crc32c_extend(c, &[0u8; 4]);
    if pkt.len() > 12 {
        c = crc32c_extend(c, &pkt[12..]);
    }
    !c
}
