//! 64 bytes compared at once, as most x86-64 processors can.

use std::arch::x86_64::{
    __m256i, _mm_loadu_si128, _mm256_and_si256, _mm256_broadcastsi128_si256, _mm256_cmpeq_epi8, _mm256_loadu_si256, _mm256_min_epu8,
    _mm256_movemask_epi8, _mm256_or_si256, _mm256_set1_epi8, _mm256_shuffle_epi8, _mm256_srli_epi16, _mm256_sub_epi8,
};

use super::{BLOCK, BLOCKS, Lines, MOST, MOST_LOST, MOST_RANGES, MOST_TRIED, NEAR, Next, Pairs, Place, Row, TAIL, Test};

/// The bytes compared at once.
type Many = __m256i;

/// How many of these a block is.
const PARTS: usize = 2;

search!("avx2,bmi1,popcnt");

/// @param byte: what each byte is to be.
#[target_feature(enable = "avx2")]
#[inline]
fn all(byte: u8) -> Many {
    _mm256_set1_epi8(byte.cast_signed())
}

/// @param block: 64 bytes of a text, or more.
#[target_feature(enable = "avx2")]
#[inline]
fn load(block: &[u8]) -> [Many; PARTS] {
    let block = &block[..BLOCK];
    // SAFETY: the block has twice these 32 bytes, which need not be aligned.
    // @param number: which part of the block.
    let part = |number: usize| unsafe { _mm256_loadu_si256(block.as_ptr().add(32 * number).cast()) };
    [part(0), part(1)]
}

/// Makes each byte 0xff that two have in common, and the others 0. @param a: the one. @param b: the other.
#[target_feature(enable = "avx2")]
#[inline]
fn same(a: Many, b: Many) -> Many {
    _mm256_cmpeq_epi8(a, b)
}

/// The bits that both have. @param a: the one. @param b: the other.
#[target_feature(enable = "avx2")]
#[inline]
fn both(a: Many, b: Many) -> Many {
    _mm256_and_si256(a, b)
}

/// Whether a byte is 0xff. @param bytes: they are this or 0.
#[target_feature(enable = "avx2")]
#[inline]
fn is_any(bytes: Many) -> bool {
    _mm256_movemask_epi8(bytes) != 0
}

/// The bits of both. @param a: the one. @param b: the other.
#[target_feature(enable = "avx2")]
#[inline]
fn either(a: Many, b: Many) -> Many {
    _mm256_or_si256(a, b)
}

/// Makes each byte 0xff that is in a range, and the others 0. @param bytes: them. @param first: the first of the range. @param more: how many follow it there.
#[target_feature(enable = "avx2")]
#[inline]
fn within(bytes: Many, first: Many, more: Many) -> Many {
    let from = _mm256_sub_epi8(bytes, first);
    _mm256_cmpeq_epi8(_mm256_min_epu8(from, more), from)
}

/// One bit for each byte that is 0xff. @param parts: bytes that are this or 0.
#[target_feature(enable = "avx2")]
#[inline]
fn bits(parts: [Many; PARTS]) -> u64 {
    // @param number: which part of the block.
    let part = |number: usize| u64::from(_mm256_movemask_epi8(parts[number]).cast_unsigned()) << (32 * number);
    part(0) | part(1)
}

/// @param table: sixteen bytes to look up from.
#[target_feature(enable = "avx2")]
#[inline]
fn wide(table: &[u8; 16]) -> Many {
    // SAFETY: the table has these 16 bytes, which need not be aligned.
    _mm256_broadcastsi128_si256(unsafe { _mm_loadu_si128(table.as_ptr().cast()) })
}

/// What two tables have in common for each byte: one by its lower four bits, the other by its upper ones. @param bytes: the bytes. @param low: the one table. @param high: the other.
#[target_feature(enable = "avx2")]
#[inline]
fn looked_up(bytes: Many, low: Many, high: Many) -> Many {
    let four = all(15);
    let upper = _mm256_and_si256(_mm256_srli_epi16::<4>(bytes), four);
    _mm256_and_si256(_mm256_shuffle_epi8(low, _mm256_and_si256(bytes, four)), _mm256_shuffle_epi8(high, upper))
}
