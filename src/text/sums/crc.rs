//! The CRC of `cksum`. It is the CRC-32 of zip files with every bit the other way round: with the bits of each byte turned about, what the processor offers for that one serves here too.

/// How much is turned about at a time: little enough for the nearest cache.
const PART: usize = 1 << 13;

/// The CRC of what came so far.
pub(super) struct Crc(crc32fast::Hasher);

impl Crc {
    /// The CRC of nothing. Where the other begins with bits that are set, it has none.
    pub(super) fn new() -> Self {
        Self(crc32fast::Hasher::new_with_initial(u32::MAX))
    }

    /// @param bytes: what comes next.
    pub(super) fn update(&mut self, bytes: &[u8]) {
        let mut room = [0; PART];
        for part in bytes.chunks(PART) {
            let room = &mut room[..part.len()];
            turn(part, room);
            self.0.update(room);
        }
    }

    pub(super) fn finish(self) -> u32 {
        self.0.finalize().reverse_bits()
    }
}

/// Copies bytes with the bits of each the other way round. @param from: the bytes. @param to: as many.
fn turn(from: &[u8], to: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        // SAFETY: the processor has it.
        return unsafe { turn_fast(from, to) };
    }
    turn_each(from, to);
}

/// [`turn_each`] as the compiler makes it for 32 bytes at a time. @param from: the bytes. @param to: as many.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn turn_fast(from: &[u8], to: &mut [u8]) {
    turn_each(from, to);
}

/// [`turn`] on any processor. @param from: the bytes. @param to: as many.
#[inline(always)]
fn turn_each(from: &[u8], to: &mut [u8]) {
    for (from, to) in from.iter().zip(to) {
        *to = from.reverse_bits();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The CRC one bit at a time. @param bytes: the bytes.
    fn slow(bytes: &[u8]) -> u32 {
        !bytes.iter().fold(0, |crc: u32, byte| {
            (0..8).fold(crc ^ u32::from(*byte) << 24, |crc, _| crc << 1 ^ if crc >> 31 == 1 { 0x04c1_1db7 } else { 0 })
        })
    }

    #[test]
    fn it_is_the_crc_of_cksum_however_the_bytes_come() {
        let bytes: Vec<u8> = (0..40_000_u32).map(|n| (n.wrapping_mul(2_654_435_761) >> 23).to_le_bytes()[0]).collect();
        for length in [0, 1, 7, 64, 65, PART - 1, PART, PART + 1, bytes.len()] {
            let mut crc = Crc::new();
            let (first, second) = bytes[..length].split_at(length / 3);
            crc.update(first);
            crc.update(second);
            assert_eq!(crc.finish(), slow(&bytes[..length]), "{length}");
        }
    }
}
