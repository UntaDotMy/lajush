//! What a process asks of the system that shares its memory with the one it stands for. Thread-local memory is shared as well, where a C library keeps the last error: so nothing here calls one, allocates or takes a lock, and neither may who calls it.

use std::arch::asm;

use libc::{c_int, c_long};

/// The bytes of the system's set of signals.
pub(crate) const SET: usize = size_of::<u64>();
/// Every signal.
pub(crate) const ALL: u64 = u64::MAX;

/// Asks the system for something. @param number: what. @param given: what it takes. @returns the answer, or an error as a negative number.
pub(crate) fn ask<const N: usize>(number: c_long, given: [usize; N]) -> isize {
    // @param at: which of them. @returns it, or nothing where there are not so many.
    let one = |at: usize| given.get(at).copied().unwrap_or(0);
    let answer: isize;
    // SAFETY: who asks sees to it that places in memory are there; the system changes no others.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        asm!("syscall", inlateout("rax") number as isize => answer, in("rdi") one(0), in("rsi") one(1), in("rdx") one(2), in("r10") one(3), in("r8") one(4), lateout("rcx") _, lateout("r11") _, options(nostack));
    }
    // SAFETY: as above.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        asm!("svc 0", in("x8") number, inlateout("x0") one(0) as isize => answer, in("x1") one(1), in("x2") one(2), in("x3") one(3), in("x4") one(4), options(nostack));
    }
    answer
}

/// Holds back every signal of the calling thread, also those that a C library keeps for itself. @returns those that were before, for [`let_come`].
pub(crate) fn hold_all() -> u64 {
    let (all, mut before) = (ALL, 0_u64);
    ask(libc::SYS_rt_sigprocmask, [libc::SIG_SETMASK as usize, (&raw const all).addr(), (&raw mut before).addr(), SET]);
    before
}

/// Lets signals come to the calling thread again. @param held: those that are still held back.
pub(crate) fn let_come(held: u64) {
    ask(libc::SYS_rt_sigprocmask, [libc::SIG_SETMASK as usize, (&raw const held).addr(), 0, SET]);
}

/// Starts a process that shares this one's memory. @param flags: how, besides that, with the signal that its end sends. @param stack: the end of its stack, a multiple of 16. @param work: what it does. @param given: what for. @param ended: set to 0 once it uses its stack no longer.
/// @returns its number, or an error as a negative number. # Safety: the stack is its own until `ended` is 0, all signals are held back, and `work` calls nothing but the system.
pub(crate) unsafe fn start(
    flags: c_int,
    stack: *mut u8,
    work: extern "C" fn(*const u8) -> !,
    given: *const u8,
    ended: *const c_int,
) -> isize {
    let flags = (flags | libc::CLONE_VM | libc::CLONE_CHILD_CLEARTID) as usize;
    let answer: isize;
    // SAFETY: the new process has a stack of its own, and leaves this one's alone.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        asm!(
            "syscall",
            "test rax, rax",
            "jnz 2f",
            "xor ebp, ebp",
            "mov rdi, r9",
            "call r12",
            "2:",
            in("r12") work,
            inlateout("rax") libc::SYS_clone as isize => answer,
            in("rdi") flags, in("rsi") stack, in("rdx") 0, in("r10") ended, in("r8") 0, in("r9") given,
            out("rcx") _, out("r11") _,
            options(nostack),
        );
    }
    // SAFETY: as above.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        asm!(
            "svc 0",
            "cbnz x0, 2f",
            "mov x29, xzr",
            "mov x0, x5",
            "blr x6",
            "2:",
            in("x6") work,
            in("x8") libc::SYS_clone,
            inlateout("x0") flags as isize => answer,
            in("x1") stack, in("x2") 0, in("x3") 0, in("x4") ended, in("x5") given,
            options(nostack),
        );
    }
    answer
}

/// Takes the end of a child. @param child: its number. @param waits: whether to wait for it. @returns how it ended, as the system says it; nothing if it runs or there is no such child.
pub(crate) fn take_end(child: isize, waits: bool) -> Option<i32> {
    let mut how = 0_i32;
    loop {
        let options = if waits { 0 } else { libc::WNOHANG as usize };
        let answer = ask(libc::SYS_wait4, [child.cast_unsigned(), (&raw mut how).addr(), options, 0]);
        if answer != -(libc::EINTR as isize) {
            return (answer == child).then_some(how);
        }
    }
}

/// Closes every descriptor of this process but two. @param kept: those, or -1.
pub(crate) fn close_all_but(kept: [c_int; 2]) {
    /// How many are closed one by one where the system cannot close a range.
    const MOST: usize = 4096;
    let mut from = 0;
    let (low, high) = if kept[0] < kept[1] { (kept[0], kept[1]) } else { (kept[1], kept[0]) };
    for end in [low, high, c_int::MAX] {
        let Ok(end) = usize::try_from(end) else { continue };
        if end > from && ask(libc::SYS_close_range, [from, end - 1, 0]) < 0 {
            for fd in from..end.min(MOST) {
                ask(libc::SYS_close, [fd]);
            }
        }
        from = end + 1;
    }
}

/// Gives back the memory of this process, which takes the system a while at its end otherwise: all between its variables and its stack, unless libraries that the program needs are there, and what it has read of the program, which comes again when it is needed. What is left is enough to ask the system for things, and to become another program.
/// # Safety: nothing else uses the memory, and the caller never returns, and uses only its own variables and those of the program.
pub(crate) unsafe fn give_back_memory() {
    /// The least that is left below the variables of the caller.
    const STACK: usize = 64 << 20;
    // SAFETY: the linker has these, and only where they are is asked for.
    unsafe extern "C" {
        static __executable_start: u8;
        static etext: u8;
        static _end: u8;
    }
    let here = 0_u8;
    let (program, code, variables) = ((&raw const __executable_start).addr(), (&raw const etext).addr(), (&raw const _end).addr());
    // SAFETY: a plain number.
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(1 << 16);
    let (from, to) = (variables.next_multiple_of(page), (&raw const here).addr().saturating_sub(STACK) / page * page);
    if cfg!(target_feature = "crt-static") && from < to {
        ask(libc::SYS_munmap, [from, to - from]);
    }
    let start = program / page * page;
    ask(libc::SYS_madvise, [start, code.next_multiple_of(page) - start, libc::MADV_DONTNEED as usize]);
}

/// Has the system do nothing on a signal, also for the program that this process becomes. @param signal: its number.
pub(crate) fn ignore(signal: c_int) {
    let ignored = [libc::SIG_IGN as u64, 0, 0, 0];
    ask(libc::SYS_rt_sigaction, [signal as usize, ignored.as_ptr().addr(), 0, SET]);
}

/// Has the system do on a signal what it does unless it is told otherwise. @param signal: its number.
pub(crate) fn leave_to_system(signal: c_int) {
    let plainly = [0_u64; 4];
    ask(libc::SYS_rt_sigaction, [signal as usize, plainly.as_ptr().addr(), 0, SET]);
}
