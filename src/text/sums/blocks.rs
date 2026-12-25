//! What a digest is made of: blocks of one size, the last of them filled up with the length of all.

/// A number, which the compiler is to have ready before it adds what comes next. @param number: it.
#[inline(always)]
pub(super) fn ready(number: u32) -> u32 {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    {
        let mut number = number;
        // SAFETY: no instruction at all, which leaves everything as it is.
        #[cfg(target_arch = "x86_64")]
        unsafe {
            std::arch::asm!("/* {0:e} */", inout(reg) number, options(pure, nomem, nostack, preserves_flags));
        }
        // SAFETY: as above.
        #[cfg(target_arch = "aarch64")]
        unsafe {
            std::arch::asm!("/* {0:w} */", inout(reg) number, options(pure, nomem, nostack, preserves_flags));
        }
        number
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    number
}

/// The bytes that did not fill a block yet.
pub(super) struct Blocks<const N: usize> {
    rest: [u8; N],
    length: u64,
}

impl<const N: usize> Blocks<N> {
    /// Nothing so far.
    pub(super) const fn new() -> Self {
        Self { rest: [0; N], length: 0 }
    }

    /// How many bytes wait for the rest of their block.
    const fn held(&self) -> usize {
        (self.length % N as u64) as usize
    }

    /// How many bits there were.
    pub(super) const fn bits(&self) -> u128 {
        self.length as u128 * 8
    }

    /// Takes bytes. @param bytes: what comes next. @param take: gets every block that is full.
    pub(super) fn update(&mut self, mut bytes: &[u8], mut take: impl FnMut(&[[u8; N]])) {
        let held = self.held();
        self.length = self.length.wrapping_add(bytes.len() as u64);
        if held > 0 {
            let (first, others) = bytes.split_at(bytes.len().min(N - held));
            self.rest[held..held + first.len()].copy_from_slice(first);
            if held + first.len() < N {
                return;
            }
            take(&[self.rest]);
            bytes = others;
        }
        let (blocks, rest) = bytes.as_chunks();
        if !blocks.is_empty() {
            take(blocks);
        }
        self.rest[..rest.len()].copy_from_slice(rest);
    }

    /// Gives the last blocks. @param length: the number of bits as the digest wants it, which stands at the very end. @param take: gets them.
    pub(super) fn finish(&self, length: &[u8], take: impl FnOnce(&[[u8; N]])) {
        let held = self.held();
        let mut last = [[0; N]; 2];
        last[0][..held].copy_from_slice(&self.rest[..held]);
        last[0][held] = 0x80;
        let blocks = if held < N - length.len() { &mut last[..1] } else { &mut last[..] };
        if let Some(block) = blocks.last_mut() {
            block[N - length.len()..].copy_from_slice(length);
        }
        take(blocks);
    }
}
