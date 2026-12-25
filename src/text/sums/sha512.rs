//! SHA-512 and SHA-384, a sixth faster on processors with AVX2 than what OpenSSL and the `sha2` crate have for them.

use super::blocks::Blocks;

#[cfg(target_arch = "x86_64")]
mod avx2;

/// A digest being made.
pub(super) struct Sha512 {
    state: [u64; 8],
    blocks: Blocks<128>,
    /// How many bytes of it are wanted.
    length: usize,
}

impl Sha512 {
    /// SHA-512 of nothing so far.
    pub(super) const fn new() -> Self {
        let state = [
            0x6a09_e667_f3bc_c908,
            0xbb67_ae85_84ca_a73b,
            0x3c6e_f372_fe94_f82b,
            0xa54f_f53a_5f1d_36f1,
            0x510e_527f_ade6_82d1,
            0x9b05_688c_2b3e_6c1f,
            0x1f83_d9ab_fb41_bd6b,
            0x5be0_cd19_137e_2179,
        ];
        Self { state, blocks: Blocks::new(), length: 64 }
    }

    /// SHA-384 of nothing so far.
    pub(super) const fn new_384() -> Self {
        let state = [
            0xcbbb_9d5d_c105_9ed8,
            0x629a_292a_367c_d507,
            0x9159_015a_3070_dd17,
            0x152f_ecd8_f70e_5939,
            0x6733_2667_ffc0_0b31,
            0x8eb4_4a87_6858_1511,
            0xdb0c_2e0d_64f9_8fa7,
            0x47b5_481d_befa_4fa4,
        ];
        Self { state, blocks: Blocks::new(), length: 48 }
    }

    /// @param bytes: what comes next.
    pub(super) fn update(&mut self, bytes: &[u8]) {
        self.blocks.update(bytes, |blocks| take(&mut self.state, blocks));
    }

    /// The digest.
    pub(super) fn finish(mut self) -> Vec<u8> {
        self.blocks.finish(&self.blocks.bits().to_be_bytes(), |blocks| take(&mut self.state, blocks));
        let mut digest: Vec<u8> = self.state.iter().flat_map(|word| word.to_be_bytes()).collect();
        digest.truncate(self.length);
        digest
    }
}

/// Takes in blocks. @param state: the digest so far. @param blocks: what comes next.
fn take(state: &mut [u64; 8], blocks: &[[u8; 128]]) {
    #[cfg(target_arch = "x86_64")]
    if avx2::is_there() {
        // SAFETY: the processor has what the function is compiled for.
        return unsafe { avx2::take(state, blocks) };
    }
    sha2::block_api::compress512(state, blocks);
}

#[cfg(test)]
mod tests {
    use sha2::Digest as _;

    use super::Sha512;

    #[test]
    fn digests_are_those_of_the_library() {
        let bytes: Vec<u8> = (0..5000_u32).map(|n| ((n * n) >> 5).to_le_bytes()[0]).collect();
        for length in (0..300).chain([383, 384, 385, 511, 512, 513, 5000]) {
            let (first, second) = bytes[..length].split_at(length / 3);
            for mut digest in [Sha512::new(), Sha512::new_384()] {
                let wanted = if digest.length == 64 {
                    sha2::Sha512::digest(&bytes[..length]).to_vec()
                } else {
                    sha2::Sha384::digest(&bytes[..length]).to_vec()
                };
                digest.update(first);
                digest.update(second);
                assert_eq!(digest.finish(), wanted, "{length} bytes");
            }
        }
    }
}
