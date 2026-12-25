//! SM3, with its sums made in the order that leaves the fewest to wait for each other, as those of [`super::md5`].

use super::blocks::{Blocks, ready};

/// A digest being made.
pub(super) struct Sm3 {
    state: [u32; 8],
    blocks: Blocks<64>,
}

impl Sm3 {
    /// The digest of nothing so far.
    pub(super) const fn new() -> Self {
        let state = [0x7380_166f, 0x4914_b2b9, 0x1724_42d7, 0xda8a_0600, 0xa96f_30bc, 0x1631_38aa, 0xe38d_ee4d, 0xb0fb_0e4e];
        Self { state, blocks: Blocks::new() }
    }

    /// @param bytes: what comes next.
    pub(super) fn update(&mut self, bytes: &[u8]) {
        self.blocks.update(bytes, |blocks| take(&mut self.state, blocks));
    }

    /// The digest.
    pub(super) fn finish(mut self) -> [u8; 32] {
        let bits = self.blocks.bits().to_be_bytes();
        self.blocks.finish(&bits[8..], |blocks| take(&mut self.state, blocks));
        let mut digest = [0; 32];
        for (bytes, word) in digest.as_chunks_mut().0.iter_mut().zip(self.state) {
            *bytes = word.to_be_bytes();
        }
        digest
    }
}

/// What is added in each step: a number of the first 16 or of the others, turned as far as the step's place.
const ADDED: [u32; 64] = {
    let mut added = [0; 64];
    let mut step = 0;
    while step < 64 {
        let number: u32 = if step < 16 { 0x79cc_4519 } else { 0x7a87_9d8a };
        added[step as usize] = number.rotate_left(step % 32);
        step += 1;
    }
    added
};

/// A step. @param $n: which. @param $a: the first of the eight numbers, in the order they have by then. @param $b: the next. @param $c: the one after that. @param $d: the fourth. @param $e: the fifth. @param $f: the sixth. @param $g: the seventh. @param $h: the last. @param $words: those of the block.
macro_rules! step {
    ($n:expr, $a:ident $b:ident $c:ident $d:ident $e:ident $f:ident $g:ident $h:ident, $words:ident) => {
        let turned = $a.rotate_left(12);
        let first = turned.wrapping_add($e).wrapping_add(ADDED[$n]).rotate_left(7);
        let (one, other) = if $n < 16 { ($a ^ $b ^ $c, $e ^ $f ^ $g) } else { (($a & $b) | (($a ^ $b) & $c), (($f ^ $g) & $e) ^ $g) };
        let word = $words[$n];
        $d = ready(ready($d.wrapping_add(word ^ $words[$n + 4])).wrapping_add(one)).wrapping_add(first ^ turned);
        $h = ready(ready($h.wrapping_add(word)).wrapping_add(other)).wrapping_add(first);
        $b = $b.rotate_left(9);
        $f = $f.rotate_left(19);
        $h = $h ^ $h.rotate_left(9) ^ $h.rotate_left(17);
    };
}

/// Takes in blocks. @param state: the digest so far. @param blocks: what comes next.
fn take(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("bmi1") && std::is_x86_feature_detected!("bmi2") && std::is_x86_feature_detected!("avx") {
        // SAFETY: the processor has these instructions.
        return unsafe { take_fast(state, blocks) };
    }
    take_all(state, blocks);
}

/// [`take_all`] with instructions that turn a number into another place, which leave more of them at hand. @param state: as there. @param blocks: as there.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx,bmi1,bmi2")]
fn take_fast(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
    take_all(state, blocks);
}

/// The next four words of a block. @param words: those so far. @param at: which.
#[inline(always)]
fn more(words: &mut [u32; 68], at: usize) {
    for at in at..at + 4 {
        let sum = words[at - 16] ^ words[at - 9] ^ words[at - 3].rotate_left(15);
        words[at] = sum ^ sum.rotate_left(15) ^ sum.rotate_left(23) ^ words[at - 13].rotate_left(7) ^ words[at - 6];
    }
}

/// See [`take`]. @param state: as there. @param blocks: as there.
#[inline(always)]
fn take_all(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for block in blocks {
        let before = [a, b, c, d, e, f, g, h];
        let mut words = [0; 68];
        for (word, bytes) in words.iter_mut().zip(block.as_chunks().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        /// Four steps from each of the given ones on, once the words are made that they need. @param $n: the first of the four.
        macro_rules! steps {
            ($($n:literal)*) => {
                $(
                    if $n >= 12 {
                        more(&mut words, $n + 4);
                    }
                    step!($n, a b c d e f g h, words);
                    step!($n + 1, d a b c h e f g, words);
                    step!($n + 2, c d a b g h e f, words);
                    step!($n + 3, b c d a f g h e, words);
                )*
            };
        }
        steps!(0 4 8 12 16 20 24 28 32 36 40 44 48 52 56 60);
        [a, b, c, d, e, f, g, h] =
            [a ^ before[0], b ^ before[1], c ^ before[2], d ^ before[3], e ^ before[4], f ^ before[5], g ^ before[6], h ^ before[7]];
    }
    *state = [a, b, c, d, e, f, g, h];
}

#[cfg(test)]
mod tests {
    use super::Sm3;
    use crate::text::sums::check::hex;

    /// The digest of parts. @param parts: those.
    fn of(parts: &[&[u8]]) -> String {
        let mut sm3 = Sm3::new();
        parts.iter().for_each(|part| sm3.update(part));
        hex(&sm3.finish())
    }

    #[test]
    fn digests_are_those_of_the_standard() {
        assert_eq!(of(&[]), "1ab21d8355cfa17f8e61194831e81a8f22bec8c728fefb747ed035eb5082aa2b");
        assert_eq!(of(&[b"abc"]), "66c7f0f462eeedd9d1f2d46bdc10e4e24167c4875cf2f7a2297da02b8f4ba8e0");
        assert_eq!(of(&[&b"abcd".repeat(16)]), "debe9ff92275b8a138604889c18e5a4d6fdb70e5387e5765293dcba39c0c5732");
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
