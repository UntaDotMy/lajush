//! MD5, with its sums made in the order that leaves the fewest to wait for each other: a third more in the same time than when the compiler orders them.

use super::blocks::{Blocks, ready};

/// What is added in each step: the first 32 bits behind the point of the sines of 1, 2, 3 and so on.
const SINES: [u32; 64] = [
    0xd76a_a478,
    0xe8c7_b756,
    0x2420_70db,
    0xc1bd_ceee,
    0xf57c_0faf,
    0x4787_c62a,
    0xa830_4613,
    0xfd46_9501,
    0x6980_98d8,
    0x8b44_f7af,
    0xffff_5bb1,
    0x895c_d7be,
    0x6b90_1122,
    0xfd98_7193,
    0xa679_438e,
    0x49b4_0821,
    0xf61e_2562,
    0xc040_b340,
    0x265e_5a51,
    0xe9b6_c7aa,
    0xd62f_105d,
    0x0244_1453,
    0xd8a1_e681,
    0xe7d3_fbc8,
    0x21e1_cde6,
    0xc337_07d6,
    0xf4d5_0d87,
    0x455a_14ed,
    0xa9e3_e905,
    0xfcef_a3f8,
    0x676f_02d9,
    0x8d2a_4c8a,
    0xfffa_3942,
    0x8771_f681,
    0x6d9d_6122,
    0xfde5_380c,
    0xa4be_ea44,
    0x4bde_cfa9,
    0xf6bb_4b60,
    0xbebf_bc70,
    0x289b_7ec6,
    0xeaa1_27fa,
    0xd4ef_3085,
    0x0488_1d05,
    0xd9d4_d039,
    0xe6db_99e5,
    0x1fa2_7cf8,
    0xc4ac_5665,
    0xf429_2244,
    0x432a_ff97,
    0xab94_23a7,
    0xfc93_a039,
    0x655b_59c3,
    0x8f0c_cc92,
    0xffef_f47d,
    0x8584_5dd1,
    0x6fa8_7e4f,
    0xfe2c_e6e0,
    0xa301_4314,
    0x4e08_11a1,
    0xf753_7e82,
    0xbd3a_f235,
    0x2ad7_d2bb,
    0xeb86_d391,
];

/// How far each of four steps turns its number, in each of the four rounds.
const TURNS: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];

/// Which word of a block a step takes, by its place in the round: so many times that, and so many more.
const WORDS: [(usize, usize); 4] = [(1, 0), (5, 1), (3, 5), (7, 0)];

/// A digest being made.
pub(super) struct Md5 {
    state: [u32; 4],
    blocks: Blocks<64>,
}

impl Md5 {
    /// The digest of nothing so far.
    pub(super) const fn new() -> Self {
        Self { state: [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476], blocks: Blocks::new() }
    }

    /// @param bytes: what comes next.
    pub(super) fn update(&mut self, bytes: &[u8]) {
        self.blocks.update(bytes, |blocks| take(&mut self.state, blocks));
    }

    /// The digest.
    pub(super) fn finish(mut self) -> [u8; 16] {
        let bits = self.blocks.bits().to_le_bytes();
        self.blocks.finish(&bits[..8], |blocks| take(&mut self.state, blocks));
        let mut digest = [0; 16];
        for (bytes, word) in digest.as_chunks_mut().0.iter_mut().zip(self.state) {
            *bytes = word.to_le_bytes();
        }
        digest
    }
}

/// What a step adds first: its sine and its word. @param a: the number it changes. @param words: those of the block.
#[inline(always)]
fn begun<const N: usize>(a: u32, words: &[u32; 16]) -> u32 {
    let (times, more) = WORDS[N / 16];
    ready(a.wrapping_add(SINES[N]).wrapping_add(words[(times * (N % 16) + more) % 16]))
}

/// The end of a step. @param a: the number with all that is added. @param b: the next.
#[inline(always)]
const fn ended<const N: usize>(a: u32, b: u32) -> u32 {
    a.rotate_left(TURNS[N / 16][N % 4]).wrapping_add(b)
}

/// A step. @param a: the number it changes. @param b: the one that was changed before, which only the last sums may wait for. @param c: another. @param d: another. @param words: those of the block.
#[inline(always)]
fn step<const N: usize>(a: u32, b: u32, c: u32, d: u32, words: &[u32; 16]) -> u32 {
    let a = begun::<N>(a, words);
    let a = match N / 16 {
        0 => a.wrapping_add(d ^ (b & (c ^ d))),
        1 => ready(a.wrapping_add(!d & c)).wrapping_add(d & b),
        2 => a.wrapping_add(b ^ (c ^ d)),
        _ => a.wrapping_add(c ^ (b | !d)),
    };
    ended::<N>(a, b)
}

/// Takes in blocks. @param state: the digest so far. @param blocks: what comes next.
fn take(state: &mut [u32; 4], blocks: &[[u8; 64]]) {
    let [mut a, mut b, mut c, mut d] = *state;
    for block in blocks {
        let before = [a, b, c, d];
        let mut words = [0; 16];
        for (word, bytes) in words.iter_mut().zip(block.as_chunks().0) {
            *word = u32::from_le_bytes(*bytes);
        }
        /// Four steps from each of the given ones on. @param $n: the first of the four.
        macro_rules! steps {
            ($($n:literal)*) => {
                $(
                    a = step::<{ $n }>(a, b, c, d, &words);
                    d = step::<{ $n + 1 }>(d, a, b, c, &words);
                    c = step::<{ $n + 2 }>(c, d, a, b, &words);
                    b = step::<{ $n + 3 }>(b, c, d, a, &words);
                )*
            };
        }
        steps!(0 4 8 12 16 20 24 28 32 36 40 44 48 52 56 60);
        a = a.wrapping_add(before[0]);
        b = b.wrapping_add(before[1]);
        c = c.wrapping_add(before[2]);
        d = d.wrapping_add(before[3]);
    }
    *state = [a, b, c, d];
}

#[cfg(test)]
mod tests {
    use super::Md5;
    use crate::text::sums::check::hex;

    /// The digest of parts. @param parts: those.
    fn of(parts: &[&[u8]]) -> String {
        let mut md5 = Md5::new();
        parts.iter().for_each(|part| md5.update(part));
        hex(&md5.finish())
    }

    #[test]
    fn digests_are_those_of_the_standard() {
        assert_eq!(of(&[]), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(of(&[b"abc"]), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(of(&[b"message ", b"digest"]), "f96b697d7cb7938d525a2f31aaf161d0");
        assert_eq!(of(&[&b"1234567890".repeat(8)]), "57edf4a22be3c955ac49da2e2107b67a");
    }

    #[test]
    fn it_does_not_matter_how_the_bytes_come() {
        let bytes: Vec<u8> = (0..200_u8).collect();
        for length in 0..bytes.len() {
            let whole = of(&[&bytes[..length]]);
            for at in [0, 1, 55, 56, 63, 64, 65, 128].into_iter().filter(|&at| at <= length) {
                assert_eq!(of(&[&bytes[..at], &bytes[at..length]]), whole, "{length} bytes, {at} of them first");
            }
        }
    }
}
