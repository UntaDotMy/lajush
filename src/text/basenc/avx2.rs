//! Base64 written 24 bytes at a time, as Wojciech Muła and Daniel Lemire showed (<https://arxiv.org/abs/1704.00605>).

use std::arch::x86_64::{
    _mm_loadu_si128, _mm256_add_epi8, _mm256_and_si256, _mm256_cmpgt_epi8, _mm256_loadu_si256, _mm256_mulhi_epu16, _mm256_mullo_epi16,
    _mm256_or_si256, _mm256_set_m128i, _mm256_set1_epi8, _mm256_set1_epi32, _mm256_shuffle_epi8, _mm256_storeu_si256, _mm256_subs_epu8,
};

/// How many bytes are used at a time, and how many are looked at for that.
const USED: usize = 24;
const LOOKED_AT: usize = 28;

/// Which bytes of twelve the 16 bits of each two letters are in: each half of the 24 gets its own.
const ORDER: [u8; 32] = {
    let half = [1, 0, 2, 1, 4, 3, 5, 4, 7, 6, 8, 7, 10, 9, 11, 10];
    let mut order = [0; 32];
    let mut at = 0;
    while at < 32 {
        order[at] = half[at % 16];
        at += 1;
    }
    order
};

/// Whether the processor can do this.
pub(super) fn is_there() -> bool {
    std::is_x86_feature_detected!("avx2")
}

/// What is to be added to a number to get its letter, by what kind of number it is. @param last: the letters of 62 and 63.
fn steps(last: [u8; 2]) -> [u8; 32] {
    let digit = b'0'.wrapping_sub(52);
    let half = [
        b'a' - 26,
        digit,
        digit,
        digit,
        digit,
        digit,
        digit,
        digit,
        digit,
        digit,
        digit,
        last[0].wrapping_sub(62),
        last[1].wrapping_sub(63),
        b'A',
        0,
        0,
    ];
    std::array::from_fn(|at| half[at % 16])
}

/// Writes the first of some bytes in base64. Each letter's six bits go to a byte of their own; the kinds of letters are 13 for capitals, 0 for small ones, 1 to 10 for digits, and 11 and 12 for the last two. @param bytes: they. @param last: the letters of 62 and 63. @param to: gets the letters, and has room for all. @returns how many bytes it wrote; it leaves some at the end.
#[target_feature(enable = "avx2")]
pub(super) fn written(bytes: &[u8], last: [u8; 2], to: &mut [u8]) -> usize {
    let steps = steps(last);
    // SAFETY: both hold 32 bytes, which need not be aligned.
    let (order, steps) = unsafe { (_mm256_loadu_si256(ORDER.as_ptr().cast()), _mm256_loadu_si256(steps.as_ptr().cast())) };
    let mut used = 0;
    for text in to.as_chunks_mut::<32>().0 {
        let Some(part) = bytes.get(used..used + LOOKED_AT) else { break };
        // SAFETY: of the 28 bytes, the first 16 are read, and those from the twelfth on.
        let (first, second) = unsafe { (_mm_loadu_si128(part.as_ptr().cast()), _mm_loadu_si128(part.as_ptr().add(12).cast())) };
        let pairs = _mm256_shuffle_epi8(_mm256_set_m128i(second, first), order);
        let odd = _mm256_mulhi_epu16(_mm256_and_si256(pairs, _mm256_set1_epi32(0x0fc0_fc00)), _mm256_set1_epi32(0x0400_0040));
        let even = _mm256_mullo_epi16(_mm256_and_si256(pairs, _mm256_set1_epi32(0x003f_03f0)), _mm256_set1_epi32(0x0100_0010));
        let numbers = _mm256_or_si256(odd, even);
        let kinds = _mm256_subs_epu8(numbers, _mm256_set1_epi8(51));
        let capitals = _mm256_and_si256(_mm256_cmpgt_epi8(_mm256_set1_epi8(26), numbers), _mm256_set1_epi8(13));
        let letters = _mm256_add_epi8(_mm256_shuffle_epi8(steps, _mm256_or_si256(kinds, capitals)), numbers);
        // SAFETY: the text has these 32 bytes, which need not be aligned.
        unsafe { _mm256_storeu_si256(text.as_mut_ptr().cast(), letters) };
        used += USED;
    }
    used
}
