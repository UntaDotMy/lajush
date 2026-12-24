//! `memcpy`, `memmove`, `memset`, `memcmp` and `bcmp`, in place of musl's, which go byte by byte or start slowly. All work on 16 bytes at a time, which every
//! x86-64 and ARM processor can; blocks up to 128 bytes, nearly all there are, take no loop.

use std::arch::asm;
use std::ffi::{c_int, c_void};

#[cfg(target_arch = "aarch64")]
use std::arch::aarch64::{uint8x16_t as Sixteen, vceqq_u8, vdupq_n_u8, vld1q_u8, vminvq_u8, vst1q_u8};
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::{__m128i as Sixteen, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8, _mm_storeu_si128};

/// From this size on the processor's own instruction for copying and filling is faster than a loop.
#[cfg(target_arch = "x86_64")]
const LONG: usize = 2048;

/// Reads 16 bytes. @param at: from where.
#[inline(always)]
unsafe fn load(at: *const u8) -> Sixteen {
    // SAFETY: the callers have 16 bytes there.
    unsafe {
        #[cfg(target_arch = "x86_64")]
        return _mm_loadu_si128(at.cast());
        #[cfg(target_arch = "aarch64")]
        return vld1q_u8(at);
    }
}

/// Writes 16 bytes. @param at: where to. @param bytes: what.
#[inline(always)]
unsafe fn store(at: *mut u8, bytes: Sixteen) {
    // SAFETY: the callers may write 16 bytes there.
    unsafe {
        #[cfg(target_arch = "x86_64")]
        _mm_storeu_si128(at.cast(), bytes);
        #[cfg(target_arch = "aarch64")]
        vst1q_u8(at, bytes);
    }
}

/// Reads 64 bytes. @param at: from where.
#[inline(always)]
unsafe fn load_four(at: *const u8) -> [Sixteen; 4] {
    // SAFETY: the callers have 64 bytes there.
    unsafe { [load(at), load(at.add(16)), load(at.add(32)), load(at.add(48))] }
}

/// Writes 64 bytes. @param at: where to. @param bytes: what.
#[inline(always)]
unsafe fn store_four(at: *mut u8, bytes: [Sixteen; 4]) {
    let [a, b, c, d] = bytes;
    // SAFETY: the callers may write 64 bytes there.
    unsafe {
        store(at, a);
        store(at.add(16), b);
        store(at.add(32), c);
        store(at.add(48), d);
    }
}

/// Keeps the compiler from seeing a loop as a copy or a fill, which it would make a call of the very function the loop is in.
#[inline(always)]
fn opaque() {
    // SAFETY: there is no instruction in it.
    unsafe { asm!("", options(nostack, preserves_flags)) };
}

/// Copies up to 16 bytes that may overlap: everything is read before anything is written. @param to: where to. @param from: from where. @param size: how many.
#[inline(always)]
unsafe fn copy_short(to: *mut u8, from: *const u8, size: usize) {
    // SAFETY: each pair of reads and writes stays within `size` bytes.
    unsafe {
        if size >= 8 {
            let (head, tail) = (from.cast::<u64>().read_unaligned(), from.add(size - 8).cast::<u64>().read_unaligned());
            to.cast::<u64>().write_unaligned(head);
            to.add(size - 8).cast::<u64>().write_unaligned(tail);
        } else if size >= 4 {
            let (head, tail) = (from.cast::<u32>().read_unaligned(), from.add(size - 4).cast::<u32>().read_unaligned());
            to.cast::<u32>().write_unaligned(head);
            to.add(size - 4).cast::<u32>().write_unaligned(tail);
        } else if size >= 2 {
            let (head, tail) = (from.cast::<u16>().read_unaligned(), from.add(size - 2).cast::<u16>().read_unaligned());
            to.cast::<u16>().write_unaligned(head);
            to.add(size - 2).cast::<u16>().write_unaligned(tail);
        } else if size == 1 {
            to.write(from.read());
        }
    }
}

/// Copies any number of bytes, which may overlap. @param to: where to. @param from: from where. @param size: how many.
#[inline(always)]
unsafe fn copy(to: *mut u8, from: *const u8, size: usize) {
    // SAFETY: every read and write stays within `size` bytes, and what is overwritten was read before.
    unsafe {
        if size <= 16 {
            return copy_short(to, from, size);
        }
        let end = size - 16;
        if size <= 32 {
            let (a, b) = (load(from), load(from.add(end)));
            store(to, a);
            store(to.add(end), b);
            return;
        }
        if size <= 64 {
            let (a, b, c, d) = (load(from), load(from.add(16)), load(from.add(end - 16)), load(from.add(end)));
            store(to, a);
            store(to.add(16), b);
            store(to.add(end - 16), c);
            store(to.add(end), d);
            return;
        }
        if size <= 128 {
            let (head, tail) = (load_four(from), load_four(from.add(size - 64)));
            store_four(to, head);
            store_four(to.add(size - 64), tail);
            return;
        }
        copy_long(to, from, size);
    }
}

/// Copies more than 128 bytes, which may overlap. @param to: where to. @param from: from where. @param size: how many.
#[inline(never)]
unsafe fn copy_long(to: *mut u8, from: *const u8, size: usize) {
    let ahead = to.addr().wrapping_sub(from.addr());
    let end = size - 64;
    // SAFETY: the first and the last 64 bytes are read before anything is written; the loop goes the way in which it writes only over what it has read.
    unsafe {
        #[cfg(target_arch = "x86_64")]
        if size >= LONG && ahead >= size && ahead.wrapping_neg() >= size {
            asm!("rep movsb", inout("rcx") size => _, inout("rdi") to => _, inout("rsi") from => _, options(nostack, preserves_flags));
            return;
        }
        let (head, tail) = (load_four(from), load_four(from.add(end)));
        if ahead >= size {
            let mut at = 64 - (to.addr() & 15);
            while at < end {
                store_four(to.add(at), load_four(from.add(at)));
                at += 64;
                opaque();
            }
        } else {
            let mut at = end;
            while at > 64 {
                at -= 64;
                store_four(to.add(at), load_four(from.add(at)));
                opaque();
            }
        }
        store_four(to, head);
        store_four(to.add(end), tail);
    }
}

/// `memcpy(3)`. @param to: where to. @param from: from where. @param size: how many bytes.
#[cfg_attr(target_env = "musl", unsafe(no_mangle))]
pub unsafe extern "C" fn memcpy(to: *mut c_void, from: *const c_void, size: usize) -> *mut c_void {
    // SAFETY: the caller has `size` bytes at both.
    unsafe { copy(to.cast(), from.cast(), size) };
    to
}

/// `memmove(3)`. @param to: where to. @param from: from where. @param size: how many bytes.
#[cfg_attr(target_env = "musl", unsafe(no_mangle))]
pub unsafe extern "C" fn memmove(to: *mut c_void, from: *const c_void, size: usize) -> *mut c_void {
    // SAFETY: the caller has `size` bytes at both.
    unsafe { copy(to.cast(), from.cast(), size) };
    to
}

/// `memset(3)`. @param to: where to. @param byte: what each byte gets. @param size: how many bytes.
#[cfg_attr(target_env = "musl", unsafe(no_mangle))]
pub unsafe extern "C" fn memset(to: *mut c_void, byte: c_int, size: usize) -> *mut c_void {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "C has it so: only the lowest byte counts")]
    let byte = byte as u8;
    let start: *mut u8 = to.cast();
    let eight = u64::from(byte) * 0x0101_0101_0101_0101;
    // SAFETY: every write stays within `size` bytes.
    unsafe {
        if size < 16 {
            copy_short(start, (&raw const eight).cast(), size.min(8));
            if size > 8 {
                start.add(size - 8).cast::<u64>().write_unaligned(eight);
            }
            return to;
        }
        #[cfg(target_arch = "x86_64")]
        if size >= LONG {
            asm!("rep stosb", inout("rcx") size => _, inout("rdi") start => _, in("al") byte, options(nostack, preserves_flags));
            return to;
        }
        #[cfg(target_arch = "x86_64")]
        let sixteen = _mm_set1_epi8(byte.cast_signed());
        #[cfg(target_arch = "aarch64")]
        let sixteen = vdupq_n_u8(byte);
        let end = size - 16;
        if size >= 64 {
            let mut at = 0;
            while at + 64 < size {
                store_four(start.add(at), [sixteen; 4]);
                at += 64;
                opaque();
            }
            store_four(start.add(size - 64), [sixteen; 4]);
        } else {
            let half = (size / 2) & 16;
            store(start, sixteen);
            store(start.add(half), sixteen);
            store(start.add(end - half), sixteen);
            store(start.add(end), sixteen);
        }
    }
    to
}

/// Whether two times 16 bytes are the same. @param a: one. @param b: the other.
#[inline(always)]
unsafe fn same(a: *const u8, b: *const u8) -> bool {
    // SAFETY: the callers have 16 bytes at both.
    unsafe {
        #[cfg(target_arch = "x86_64")]
        return _mm_movemask_epi8(_mm_cmpeq_epi8(load(a), load(b))) == 0xffff;
        #[cfg(target_arch = "aarch64")]
        return vminvq_u8(vceqq_u8(load(a), load(b))) == 0xff;
    }
}

/// How two numbers of the same bytes compare: less than, equal to or greater than zero. @param a: one, its first byte the highest. @param b: the other.
#[inline(always)]
const fn order(a: u64, b: u64) -> c_int {
    (a > b) as c_int - (a < b) as c_int
}

/// How two times 8 bytes compare. @param a: one. @param b: the other.
#[inline(always)]
unsafe fn order_eight(a: *const u8, b: *const u8) -> c_int {
    // SAFETY: the callers have 8 bytes at both.
    unsafe { order(u64::from_be(a.cast::<u64>().read_unaligned()), u64::from_be(b.cast::<u64>().read_unaligned())) }
}

/// One to three bytes as one number that compares as they do. @param at: where they are. @param size: how many.
#[inline(always)]
unsafe fn few(at: *const u8, size: usize) -> u64 {
    // SAFETY: the callers have `size` bytes there, and at least one.
    unsafe { (u64::from(*at) << 16) | (u64::from(*at.add(size / 2)) << 8) | u64::from(*at.add(size - 1)) }
}

/// `memcmp(3)`. @param a: one block. @param b: the other. @param size: how many bytes.
#[cfg_attr(target_env = "musl", unsafe(no_mangle))]
pub unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, size: usize) -> c_int {
    let (a, b): (*const u8, *const u8) = (a.cast(), b.cast());
    // SAFETY: every read stays within `size` bytes.
    unsafe {
        if size < 8 {
            if size >= 4 {
                let (first, second) = (a.cast::<u32>().read_unaligned(), b.cast::<u32>().read_unaligned());
                if first != second {
                    return order(u64::from(u32::from_be(first)), u64::from(u32::from_be(second)));
                }
                let end = size - 4;
                let (first, second) = (a.add(end).cast::<u32>().read_unaligned(), b.add(end).cast::<u32>().read_unaligned());
                return order(u64::from(u32::from_be(first)), u64::from(u32::from_be(second)));
            }
            if size == 0 {
                return 0;
            }
            return order(few(a, size), few(b, size));
        }
        let mut at = 0;
        while at + 16 <= size {
            if !same(a.add(at), b.add(at)) {
                let first = order_eight(a.add(at), b.add(at));
                return if first != 0 { first } else { order_eight(a.add(at + 8), b.add(at + 8)) };
            }
            at += 16;
        }
        if at + 8 <= size {
            let first = order_eight(a.add(at), b.add(at));
            if first != 0 {
                return first;
            }
        }
        order_eight(a.add(size - 8), b.add(size - 8))
    }
}

/// `bcmp(3)`: zero for equal blocks. @param a: one block. @param b: the other. @param size: how many bytes.
#[cfg_attr(target_env = "musl", unsafe(no_mangle))]
pub unsafe extern "C" fn bcmp(a: *const c_void, b: *const c_void, size: usize) -> c_int {
    // SAFETY: the caller has `size` bytes at both.
    unsafe {
        if size < 16 {
            return memcmp(a, b, size);
        }
        let (a, b): (*const u8, *const u8) = (a.cast(), b.cast());
        let mut at = 0;
        while at + 16 < size {
            if !same(a.add(at), b.add(at)) {
                return 1;
            }
            at += 16;
        }
        c_int::from(!same(a.add(size - 16), b.add(size - 16)))
    }
}

#[cfg(test)]
mod tests {
    use super::{bcmp, memcmp, memcpy, memmove, memset};

    /// Bytes that differ from each other. @param size: how many.
    fn bytes(size: usize) -> Vec<u8> {
        (0..size).map(|at| (at * 31 + at / 251) as u8).collect()
    }

    /// Sizes around every one at which the functions change how they go about it.
    fn sizes() -> impl Iterator<Item = usize> {
        (0..=300).chain([511, 512, 513, 2047, 2048, 2049, 4096, 5000, 70_001])
    }

    #[test]
    fn copies_are_whole_and_touch_nothing_else() {
        for size in sizes() {
            for (skip, start) in [(0, 0), (1, 0), (0, 3), (7, 9), (16, 5)] {
                let from = bytes(skip + size);
                let mut to = vec![0xaa; start + size + 17];
                // SAFETY: both have the room.
                unsafe { memcpy(to[start..].as_mut_ptr().cast(), from[skip..].as_ptr().cast(), size) };
                assert!(to[start..start + size] == from[skip..], "{size} from {skip} to {start}");
                assert!(to[..start].iter().chain(&to[start + size..]).all(|&b| b == 0xaa), "{size}");
            }
        }
    }

    #[test]
    fn what_overlaps_is_copied_as_if_it_did_not() {
        for size in sizes() {
            for shift in [0, 1, 2, 7, 8, 15, 16, 17, 31, 33, 63, 64, 65, 100, 4000] {
                for (from, to) in [(0, shift), (shift, 0)] {
                    let mut room = bytes(size + shift);
                    let want = room[from..from + size].to_vec();
                    // SAFETY: both places are inside `room`.
                    unsafe { memmove(room.as_mut_ptr().add(to).cast(), room.as_ptr().add(from).cast(), size) };
                    assert!(room[to..to + size] == want, "{size} from {from} to {to}");
                }
            }
        }
    }

    #[test]
    fn a_fill_is_whole_and_touches_nothing_else() {
        for size in sizes() {
            for start in [0, 1, 5] {
                let mut room = vec![1_u8; start + size + 17];
                // SAFETY: there is room.
                unsafe { memset(room[start..].as_mut_ptr().cast(), 0x1_c3, size) };
                assert!(room[start..start + size].iter().all(|&b| b == 0xc3), "{size}");
                assert!(room[..start].iter().chain(&room[start + size..]).all(|&b| b == 1), "{size}");
            }
        }
    }

    #[test]
    fn blocks_compare_as_their_first_different_byte_does() {
        for size in (0..=100).chain([255, 1000]) {
            let one = bytes(size);
            for at in (0..size).step_by(size / 40 + 1) {
                for change in [1, 0x7f, 0x80, 0xff] {
                    let mut other = one.clone();
                    other[at] ^= change;
                    other[at + 1..].reverse();
                    // SAFETY: both are `size` bytes long.
                    let (order, same) = unsafe {
                        (memcmp(one.as_ptr().cast(), other.as_ptr().cast(), size), bcmp(one.as_ptr().cast(), other.as_ptr().cast(), size))
                    };
                    assert_eq!(order.signum(), one.cmp(&other) as i32, "{size} at {at}");
                    assert_ne!(same, 0, "{size} at {at}");
                }
            }
            let other = one.clone();
            // SAFETY: as above.
            let both = unsafe {
                (memcmp(one.as_ptr().cast(), other.as_ptr().cast(), size), bcmp(one.as_ptr().cast(), other.as_ptr().cast(), size))
            };
            assert_eq!(both, (0, 0), "{size}");
        }
    }
}
