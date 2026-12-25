//! The rounds of SHA-512 with three-operand rotations, their sums in the order that keeps the processor busiest, and the words of two blocks made at once.

use std::arch::asm;
use std::arch::x86_64::{
    _mm256_add_epi64, _mm256_alignr_epi8, _mm256_loadu2_m128i, _mm256_or_si256, _mm256_set_epi64x, _mm256_shuffle_epi8, _mm256_slli_epi64,
    _mm256_srli_epi64, _mm256_store_si256, _mm256_xor_si256,
};

/// What is added in each round: the first 64 bits behind the point of the cube roots of the first 80 primes.
#[rustfmt::skip]
const ROOTS: [i64; 80] = [
    0x428a_2f98_d728_ae22, 0x7137_4491_23ef_65cd, -0x4a3f_0430_13b2_c4d1, -0x164a_245a_7e76_2444, 0x3956_c25b_f348_b538,
    0x59f1_11f1_b605_d019, -0x6dc0_7d5b_50e6_b065, -0x54e3_a12a_2592_7ee8, -0x27f8_5567_5cfc_fdbe, 0x1283_5b01_4570_6fbe,
    0x2431_85be_4ee4_b28c, 0x550c_7dc3_d5ff_b4e2, 0x72be_5d74_f27b_896f, -0x7f21_4e01_c4e9_694f, -0x6423_f958_da38_edcb,
    -0x3e64_0e8b_3096_d96c, -0x1b64_963e_610e_b52e, -0x1041_b879_c7b0_da1d, 0x0fc1_9dc6_8b8c_d5b5, 0x240c_a1cc_77ac_9c65,
    0x2de9_2c6f_592b_0275, 0x4a74_84aa_6ea6_e483, 0x5cb0_a9dc_bd41_fbd4, 0x76f9_88da_8311_53b5, -0x67c1_aead_1199_2055,
    -0x57ce_3992_d24b_cdf0, -0x4ffc_d837_6704_dec1, -0x40a6_8038_4110_f11c, -0x391f_f40c_c257_703e, -0x2a58_6eb8_6cf5_58db,
    0x06ca_6351_e003_826f, 0x1429_2967_0a0e_6e70, 0x27b7_0a85_46d2_2ffc, 0x2e1b_2138_5c26_c926, 0x4d2c_6dfc_5ac4_2aed,
    0x5338_0d13_9d95_b3df, 0x650a_7354_8baf_63de, 0x766a_0abb_3c77_b2a8, -0x7e3d_36d1_b812_511a, -0x6d8d_d37a_eb7d_cac5,
    -0x5d40_175e_b30e_fc9c, -0x57e5_99b4_43bd_cfff, -0x3db4_748f_2f07_686f, -0x3893_ae5c_f9ab_41d0, -0x2e6d_17e6_2910_ade8,
    -0x2966_f9db_aa9a_56f0, -0x0bf1_ca7a_a88e_dfd6, 0x106a_a070_32bb_d1b8, 0x19a4_c116_b8d2_d0c8, 0x1e37_6c08_5141_ab53,
    0x2748_774c_df8e_eb99, 0x34b0_bcb5_e19b_48a8, 0x391c_0cb3_c5c9_5a63, 0x4ed8_aa4a_e341_8acb, 0x5b9c_ca4f_7763_e373,
    0x682e_6ff3_d6b2_b8a3, 0x748f_82ee_5def_b2fc, 0x78a5_636f_4317_2f60, -0x7b37_87eb_5e0f_548e, -0x7338_fdf7_e59b_c614,
    -0x6f41_0005_dc9c_e1d8, -0x5baf_9314_217d_4217, -0x4106_5c08_4d39_86eb, -0x398e_870d_1c8d_acd5, -0x35d8_c131_15d9_9e64,
    -0x2e79_4738_de3f_3df9, -0x1525_8229_321f_14e2, -0x0a82_b080_1191_2e88, 0x06f0_67aa_7217_6fba, 0x0a63_7dc5_a2c8_98a6,
    0x113f_9804_bef9_0dae, 0x1b71_0b35_131c_471b, 0x28db_77f5_2304_7d84, 0x32ca_ab7b_40c7_2493, 0x3c9e_be0a_15c9_bebc,
    0x431d_67c4_9c10_0d4c, 0x4cc5_d4be_cb3e_42b6, 0x597f_299c_fc65_7e2a, 0x5fcb_6fab_3ad6_faec, 0x6c44_198c_4a47_5817,
];

/// The words of two blocks with those added, two of the one and two of the other in turn.
#[repr(align(32))]
struct Words([[u64; 4]; 40]);

/// Whether this processor has what [`take`] needs.
pub(super) fn is_there() -> bool {
    is_x86_feature_detected!("avx2") && is_x86_feature_detected!("bmi1") && is_x86_feature_detected!("bmi2")
}

/// The steps of the digest, which are no functions, for all depends on their being part of the one that uses them. `roots` is what is added in two rounds, for both blocks; `turned` words turned to the right; `small` what a word takes from the one 15 before it, and `large` from the one 2 before it. In a `round` the eight numbers change their names from one to the next instead of their places; `two` and `eight` are so many rounds of a block, and `rounds` all of them.
/// @param $at: which two rounds, or where a word is. @param $words: the words. @param $right: how far to the right. @param $left: what is missing of that to 64. @param $by_eight: the order of the bytes of words turned by 8 bits. @param $a: the first of the eight numbers under the names they have there. @param $b: the next. @param $c: the one after that. @param $d: the fourth. @param $e: the fifth. @param $f: the sixth. @param $g: the seventh. @param $h: the last. @param $new: gets what `b ^ c` is next. @param $old: what `b ^ c` was. @param $before: what is done before each two of the first 64 rounds. @param $nothing: what is done before each two of the last 16. @param $state: the digest so far.
macro_rules! step {
    (roots: $at:expr) => {
        _mm256_set_epi64x(ROOTS[2 * $at + 1], ROOTS[2 * $at], ROOTS[2 * $at + 1], ROOTS[2 * $at])
    };
    (turned: $words:expr, $right:literal, $left:literal) => {
        _mm256_or_si256(_mm256_srli_epi64::<$right>($words), _mm256_slli_epi64::<$left>($words))
    };
    (small: $words:expr, $by_eight:expr) => {{
        let words = $words;
        let turned = _mm256_xor_si256(step!(turned: words, 1, 63), _mm256_shuffle_epi8(words, $by_eight));
        _mm256_xor_si256(turned, _mm256_srli_epi64::<7>(words))
    }};
    (large: $words:expr) => {{
        let words = $words;
        let turned = _mm256_xor_si256(step!(turned: words, 19, 45), step!(turned: words, 61, 3));
        _mm256_xor_si256(turned, _mm256_srli_epi64::<6>(words))
    }};
    (round: $words:ident + $at:expr; $a:ident $b:ident $c:ident $d:ident $e:ident $f:ident $g:ident $h:ident; $new:ident $old:ident) => {
        // SAFETY: reads one of the words, which there are of every round, and changes nothing but the numbers it is given.
        unsafe {
            asm!(
                "add {h}, [{words} + {at}]",
                "mov {choice}, {f}",
                "rorx {turned}, {e}, 14",
                "xor {choice}, {g}",
                "rorx {other}, {e}, 18",
                "and {choice}, {e}",
                "xor {turned}, {other}",
                "rorx {other}, {e}, 41",
                "xor {choice}, {g}",
                "xor {turned}, {other}",
                "add {h}, {choice}",
                "add {h}, {turned}",
                "add {d}, {h}",
                "rorx {turned}, {a}, 28",
                "mov {new}, {a}",
                "rorx {other}, {a}, 34",
                "xor {new}, {b}",
                "xor {turned}, {other}",
                "rorx {other}, {a}, 39",
                "and {old}, {new}",
                "xor {turned}, {other}",
                "xor {old}, {b}",
                "add {h}, {old}",
                "add {h}, {turned}",
                words = in(reg) $words, at = const $at,
                a = in(reg) $a, b = in(reg) $b, e = in(reg) $e, f = in(reg) $f, g = in(reg) $g,
                d = inout(reg) $d, h = inout(reg) $h, new = out(reg) $new, old = inout(reg) $old => _,
                choice = out(reg) _, turned = out(reg) _, other = out(reg) _,
                options(pure, readonly, nostack)
            );
        }
    };
    (two: $words:ident, $old:ident, $at:expr; $a:ident $b:ident $c:ident $d:ident $e:ident $f:ident $g:ident $h:ident) => {
        let next: u64;
        step!(round: $words + 32 * ($at); $a $b $c $d $e $f $g $h; next $old);
        step!(round: $words + 32 * ($at) + 8; $h $a $b $c $d $e $f $g; $old next);
    };
    (eight: $words:ident, $old:ident, $at:expr, $before:ident; $a:ident $b:ident $c:ident $d:ident $e:ident $f:ident $g:ident $h:ident) => {
        $before!($at);
        step!(two: $words, $old, $at; $a $b $c $d $e $f $g $h);
        $before!($at + 1);
        step!(two: $words, $old, $at + 1; $g $h $a $b $c $d $e $f);
        $before!($at + 2);
        step!(two: $words, $old, $at + 2; $e $f $g $h $a $b $c $d);
        $before!($at + 3);
        step!(two: $words, $old, $at + 3; $c $d $e $f $g $h $a $b);
    };
    (rounds: $state:ident, $words:ident, $before:ident, $nothing:ident) => {
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *$state;
        let mut old = b ^ c;
        step!(eight: $words, old, 0, $before; a b c d e f g h);
        step!(eight: $words, old, 4, $before; a b c d e f g h);
        step!(eight: $words, old, 8, $before; a b c d e f g h);
        step!(eight: $words, old, 12, $before; a b c d e f g h);
        step!(eight: $words, old, 16, $before; a b c d e f g h);
        step!(eight: $words, old, 20, $before; a b c d e f g h);
        step!(eight: $words, old, 24, $before; a b c d e f g h);
        step!(eight: $words, old, 28, $before; a b c d e f g h);
        step!(eight: $words, old, 32, $nothing; a b c d e f g h);
        step!(eight: $words, old, 36, $nothing; a b c d e f g h);
        let _ = old;
        for (word, number) in $state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *word = word.wrapping_add(number);
        }
    };
}

/// Takes in blocks. @param state: the digest so far. @param blocks: what comes next.
#[target_feature(enable = "avx2,bmi1,bmi2")]
pub(super) fn take(state: &mut [u64; 8], blocks: &[[u8; 128]]) {
    let mut words = Words([[0; 4]; 40]);
    let bytes = _mm256_set_epi64x(0x0809_0a0b_0c0d_0e0f, 0x0001_0203_0405_0607, 0x0809_0a0b_0c0d_0e0f, 0x0001_0203_0405_0607);
    let by_eight = _mm256_set_epi64x(0x080f_0e0d_0c0b_0a09, 0x0007_0605_0403_0201, 0x080f_0e0d_0c0b_0a09, 0x0007_0605_0403_0201);
    let mut near = [bytes; 8];
    for pair in blocks.chunks(2) {
        let (first, last) = (pair[0].as_chunks::<16>().0, pair[pair.len() - 1].as_chunks::<16>().0);
        for (at, near) in near.iter_mut().enumerate() {
            // SAFETY: both are 16 bytes long.
            let two = unsafe { _mm256_loadu2_m128i(last[at].as_ptr().cast(), first[at].as_ptr().cast()) };
            *near = _mm256_shuffle_epi8(two, bytes);
            // SAFETY: the words are 32 bytes long, and aligned for that.
            unsafe { _mm256_store_si256(words.0[at].as_mut_ptr().cast(), _mm256_add_epi64(*near, step!(roots: at))) };
        }
        /// Makes the words 16 rounds on. @param $at: the two rounds before which that is done.
        macro_rules! more {
            ($at:expr) => {{
                let at = $at % 8;
                let before = _mm256_alignr_epi8::<8>(near[(at + 1) % 8], near[at]);
                let after = _mm256_alignr_epi8::<8>(near[(at + 5) % 8], near[(at + 4) % 8]);
                let sum = _mm256_add_epi64(
                    _mm256_add_epi64(near[at], step!(small: before, by_eight)),
                    _mm256_add_epi64(after, step!(large: near[(at + 7) % 8])),
                );
                near[at] = sum;
                // SAFETY: as above.
                unsafe { _mm256_store_si256(words.0[$at + 8].as_mut_ptr().cast(), _mm256_add_epi64(sum, step!(roots: $at + 8))) };
            }};
        }
        /// Nothing is left to do before the last rounds, and before those of a second block. @param $at: which rounds.
        macro_rules! nothing {
            ($at:expr) => {};
        }
        let start = words.0.as_ptr().cast::<u64>();
        step!(rounds: state, start, more, nothing);
        if pair.len() == 2 {
            // SAFETY: the words of the second block begin behind the first two.
            let start = unsafe { start.add(2) };
            step!(rounds: state, start, nothing, nothing);
        }
    }
}
