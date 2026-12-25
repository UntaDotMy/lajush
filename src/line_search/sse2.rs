//! 64 bytes compared at once, as every x86-64 processor can.

use std::arch::x86_64::{
    __m128i, _mm_and_si128, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_min_epu8, _mm_movemask_epi8, _mm_or_si128, _mm_set1_epi8, _mm_sub_epi8,
};

use super::{BLOCK, BLOCKS, Lines, MOST, MOST_LOST, MOST_RANGES, MOST_TRIED, NEAR, Next, Place, Row, TAIL, Test};

/// The bytes compared at once.
type Many = __m128i;

/// How many of these a block is.
const PARTS: usize = 4;

search!("sse2");

/// @param byte: what each byte is to be.
#[target_feature(enable = "sse2")]
#[inline]
fn all(byte: u8) -> Many {
    _mm_set1_epi8(byte.cast_signed())
}

/// @param block: 64 bytes of a text, or more.
#[target_feature(enable = "sse2")]
#[inline]
fn load(block: &[u8]) -> [Many; PARTS] {
    let block = &block[..BLOCK];
    // SAFETY: the block has four times these 16 bytes, which need not be aligned.
    // @param number: which part of the block.
    let part = |number: usize| unsafe { _mm_loadu_si128(block.as_ptr().add(16 * number).cast()) };
    [part(0), part(1), part(2), part(3)]
}

/// Makes each byte 0xff that two have in common, and the others 0. @param a: the one. @param b: the other.
#[target_feature(enable = "sse2")]
#[inline]
fn same(a: Many, b: Many) -> Many {
    _mm_cmpeq_epi8(a, b)
}

/// The bits that both have. @param a: the one. @param b: the other.
#[target_feature(enable = "sse2")]
#[inline]
fn both(a: Many, b: Many) -> Many {
    _mm_and_si128(a, b)
}

/// Whether a byte is 0xff. @param bytes: they are this or 0.
#[target_feature(enable = "sse2")]
#[inline]
fn is_any(bytes: Many) -> bool {
    _mm_movemask_epi8(bytes) != 0
}

/// The bits of both. @param a: the one. @param b: the other.
#[target_feature(enable = "sse2")]
#[inline]
fn either(a: Many, b: Many) -> Many {
    _mm_or_si128(a, b)
}

/// Makes each byte 0xff that is in a range, and the others 0. @param bytes: them. @param first: the first of the range. @param more: how many follow it there.
#[target_feature(enable = "sse2")]
#[inline]
fn within(bytes: Many, first: Many, more: Many) -> Many {
    let from = _mm_sub_epi8(bytes, first);
    _mm_cmpeq_epi8(_mm_min_epu8(from, more), from)
}

/// One bit for each byte that is 0xff. @param parts: bytes that are this or 0.
#[target_feature(enable = "sse2")]
#[inline]
fn bits(parts: [Many; PARTS]) -> u64 {
    // @param number: which part of the block.
    let part = |number: usize| u64::from(_mm_movemask_epi8(parts[number]).cast_unsigned()) << (16 * number);
    part(0) | part(1) | part(2) | part(3)
}
