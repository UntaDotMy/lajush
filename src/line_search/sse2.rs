//! 64 bytes compared at once, as every x86-64 processor can.

use std::arch::x86_64::{
    __m128i, _mm_and_si128, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_min_epu8, _mm_movemask_epi8, _mm_or_si128, _mm_set1_epi8,
    _mm_storeu_si128, _mm_sub_epi8,
};

use super::{BLOCK, BLOCKS, Lines, MOST, MOST_LOST, MOST_RANGES, MOST_TRIED, NEAR, Next, Pairs, Place, Row, TAIL, Test};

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

/// @param table: sixteen bytes to look up from.
#[target_feature(enable = "sse2")]
#[inline]
fn wide(table: &[u8; 16]) -> Many {
    // SAFETY: the table has these 16 bytes, which need not be aligned.
    unsafe { _mm_loadu_si128(table.as_ptr().cast()) }
}

/// What two tables have in common for each byte: one by its lower four bits, the other by its upper ones. These processors look one byte up at a time. @param bytes: the bytes. @param low: the one table. @param high: the other.
#[target_feature(enable = "sse2")]
#[inline]
fn looked_up(bytes: Many, low: Many, high: Many) -> Many {
    // @param many: 16 bytes. @returns them one by one.
    let apart = |many: Many| {
        let mut one_by_one = [0; 16];
        // SAFETY: there is room for these 16 bytes, which need not be aligned.
        unsafe { _mm_storeu_si128(one_by_one.as_mut_ptr().cast(), many) };
        one_by_one
    };
    let (mut found, low, high): ([u8; 16], [u8; 16], [u8; 16]) = (apart(bytes), apart(low), apart(high));
    for byte in &mut found {
        *byte = low[usize::from(*byte & 15)] & high[usize::from(*byte >> 4)];
    }
    wide(&found)
}
