//! What the code that PCRE2 makes for a pattern needs on ARM64, where a processor may still hold what stood in memory before. C compilers leave it to their own library, which a static program for musl has none of.

use std::arch::asm;

/// Has every processor read code anew that was just written, with the steps that the architecture's manual gives and that LLVM's `clear_cache` takes.
/// @param start: where the code begins. @param end: where it ends.
#[unsafe(no_mangle)]
extern "C" fn __clear_cache(start: usize, end: usize) {
    let about: usize;
    // SAFETY: Linux lets every program read this register.
    unsafe { asm!("mrs {}, ctr_el0", out(reg) about, options(nomem, nostack, preserves_flags)) };
    // @param shift: where the register has the size of a cache's lines, as a power of two words.
    let lines = |shift: usize| {
        let size = 4_usize << (about >> shift & 15);
        (start & !(size - 1)..end).step_by(size)
    };
    let [is_data_clean, is_code_clean] = [28, 29].map(|bit| about >> bit & 1 == 1);
    if !is_data_clean {
        for line in lines(16) {
            // SAFETY: it changes no memory, and the line has code that the caller just wrote.
            unsafe { asm!("dc cvau, {}", in(reg) line, options(nostack, preserves_flags)) };
        }
    }
    // SAFETY: it only waits.
    unsafe { asm!("dsb ish", options(nostack, preserves_flags)) };
    if !is_code_clean {
        for line in lines(0) {
            // SAFETY: as above.
            unsafe { asm!("ic ivau, {}", in(reg) line, options(nostack, preserves_flags)) };
        }
        // SAFETY: as above.
        unsafe { asm!("dsb ish", options(nostack, preserves_flags)) };
    }
    // SAFETY: as above.
    unsafe { asm!("isb", options(nostack, preserves_flags)) };
}
