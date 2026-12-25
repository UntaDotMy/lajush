//! 64 bytes compared at once, as every 64-bit ARM processor can.

use std::arch::aarch64::{
    uint8x16_t, vandq_u8, vceqq_u8, vcleq_u8, vdupq_n_u8, vgetq_lane_u64, vld1q_u8, vmaxvq_u8, vorrq_u8, vpaddq_u8, vqtbl1q_u8,
    vreinterpretq_u64_u8, vshrq_n_u8, vsubq_u8,
};

use super::{BLOCK, BLOCKS, Lines, MOST, MOST_LOST, MOST_RANGES, MOST_TRIED, NEAR, Next, Pairs, Place, Row, TAIL, Test};

/// The bytes compared at once.
type Many = uint8x16_t;

/// How many of these a block is.
const PARTS: usize = 4;

/// What each byte counts for in a bit mask.
const BITS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];

search!("neon");

/// @param byte: what each byte is to be.
#[target_feature(enable = "neon")]
#[inline]
fn all(byte: u8) -> Many {
    vdupq_n_u8(byte)
}

/// @param block: 64 bytes of a text, or more.
#[target_feature(enable = "neon")]
#[inline]
fn load(block: &[u8]) -> [Many; PARTS] {
    let block = &block[..BLOCK];
    // SAFETY: the block has four times these 16 bytes, which need not be aligned.
    // @param number: which part of the block.
    let part = |number: usize| unsafe { vld1q_u8(block.as_ptr().add(16 * number)) };
    [part(0), part(1), part(2), part(3)]
}

/// Makes each byte 0xff that two have in common, and the others 0. @param a: the one. @param b: the other.
#[target_feature(enable = "neon")]
#[inline]
fn same(a: Many, b: Many) -> Many {
    vceqq_u8(a, b)
}

/// The bits that both have. @param a: the one. @param b: the other.
#[target_feature(enable = "neon")]
#[inline]
fn both(a: Many, b: Many) -> Many {
    vandq_u8(a, b)
}

/// Whether a byte is 0xff. @param bytes: they are this or 0.
#[target_feature(enable = "neon")]
#[inline]
fn is_any(bytes: Many) -> bool {
    vmaxvq_u8(bytes) != 0
}

/// The bits of both. @param a: the one. @param b: the other.
#[target_feature(enable = "neon")]
#[inline]
fn either(a: Many, b: Many) -> Many {
    vorrq_u8(a, b)
}

/// Makes each byte 0xff that is in a range, and the others 0. @param bytes: them. @param first: the first of the range. @param more: how many follow it there.
#[target_feature(enable = "neon")]
#[inline]
fn within(bytes: Many, first: Many, more: Many) -> Many {
    vcleq_u8(vsubq_u8(bytes, first), more)
}

/// One bit for each byte that is 0xff. @param parts: bytes that are this or 0.
#[target_feature(enable = "neon")]
#[inline]
fn bits(parts: [Many; PARTS]) -> u64 {
    // SAFETY: these are 16 bytes, which need not be aligned.
    let bits = unsafe { vld1q_u8(BITS.as_ptr()) };
    // @param number: which part of the block.
    let part = |number: usize| vandq_u8(parts[number], bits);
    let halves = vpaddq_u8(vpaddq_u8(part(0), part(1)), vpaddq_u8(part(2), part(3)));
    vgetq_lane_u64::<0>(vreinterpretq_u64_u8(vpaddq_u8(halves, halves)))
}

/// @param table: sixteen bytes to look up from.
#[target_feature(enable = "neon")]
#[inline]
fn wide(table: &[u8; 16]) -> Many {
    // SAFETY: the table has these 16 bytes.
    unsafe { vld1q_u8(table.as_ptr()) }
}

/// What two tables have in common for each byte: one by its lower four bits, the other by its upper ones. @param bytes: the bytes. @param low: the one table. @param high: the other.
#[target_feature(enable = "neon")]
#[inline]
fn looked_up(bytes: Many, low: Many, high: Many) -> Many {
    vandq_u8(vqtbl1q_u8(low, vandq_u8(bytes, all(15))), vqtbl1q_u8(high, vshrq_n_u8::<4>(bytes)))
}
