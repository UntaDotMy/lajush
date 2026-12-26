//! What this process does on a signal.
//!
//! C libraries keep the first real-time signals for themselves and refuse to change them: glibc
//! 32 and 33, and musl 34 as well, which is the shell's `RTMIN`. For those Linux is asked itself.

use libc::{c_int, sighandler_t, siginfo_t};

/// What is done on a signal.
#[derive(Clone, Copy, Debug)]
pub enum Action {
    /// What the system does unless it's told otherwise.
    Default,
    /// Nothing.
    Ignore,
    /// This is called, with no signal held back, and a system call that it interrupts goes on.
    Call(extern "C" fn(c_int, *const siginfo_t)),
}

/// Sets what this process does on a signal, and returns whether the system took it. It may be
/// called where only the system may be, as between `fork` and `exec`.
///
/// # Arguments
///
/// * `signal` - The signal's number.
/// * `action` - What to do on it.
#[expect(unsafe_code)]
pub fn set(signal: c_int, action: Action) -> bool {
    let (handler, flags) = match action {
        Action::Default => (libc::SIG_DFL, 0),
        Action::Ignore => (libc::SIG_IGN, 0),
        Action::Call(handler) => (
            handler as *const () as sighandler_t,
            libc::SA_RESTART | libc::SA_SIGINFO,
        ),
    };
    if kernel::KEPT.contains(&signal) {
        return kernel::set(signal, handler, flags);
    }
    // SAFETY: a number of zeros is a valid one, with no signal held back.
    let mut wanted: libc::sigaction = unsafe { std::mem::zeroed() };
    wanted.sa_sigaction = handler;
    wanted.sa_flags = flags;
    // SAFETY: it reads from a place that lives long enough.
    unsafe { libc::sigaction(signal, &raw const wanted, std::ptr::null_mut()) == 0 }
}

/// Returns what this process does on a signal: `SIG_DFL`, `SIG_IGN` or the address of a handler,
/// and nothing for a number that is no signal or one the C library keeps.
///
/// # Arguments
///
/// * `signal` - The signal's number.
#[expect(unsafe_code)]
pub fn get(signal: c_int) -> Option<sighandler_t> {
    if kernel::KEPT.contains(&signal) {
        return kernel::get(signal);
    }
    // SAFETY: a number of zeros is a valid one.
    let mut found: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: it writes to a place that lives long enough.
    let result = unsafe { libc::sigaction(signal, std::ptr::null(), &raw mut found) };
    (result == 0).then_some(found.sa_sigaction)
}

/// The kernel's own calls, for the signals that the C library refuses.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[expect(unsafe_code)]
mod kernel {
    use super::{c_int, sighandler_t};

    /// The signals that a C library keeps.
    pub(super) const KEPT: &[c_int] = &[32, 33, 34];

    /// The bytes of the kernel's set of signals.
    const SET: usize = size_of::<u64>();

    /// A signal's action as the kernel has it.
    #[repr(C)]
    struct KernelAction {
        handler: sighandler_t,
        flags: libc::c_ulong,
        /// What a handler returns to.
        restorer: sighandler_t,
        held: u64,
    }

    /// Ends a handler: the kernel goes on where the signal came.
    #[cfg(target_arch = "x86_64")]
    #[unsafe(naked)]
    extern "C" fn go_on() {
        std::arch::naked_asm!("mov eax, {call}", "syscall", call = const libc::SYS_rt_sigreturn)
    }

    pub(super) fn set(signal: c_int, handler: sighandler_t, flags: c_int) -> bool {
        /// Says that there is something to return to, without which x86-64 calls no handler.
        #[cfg(target_arch = "x86_64")]
        const RETURNS: libc::c_ulong = 0x0400_0000;
        let wanted = KernelAction {
            handler,
            #[cfg(target_arch = "x86_64")]
            flags: libc::c_ulong::from(flags.cast_unsigned()) | RETURNS,
            #[cfg(target_arch = "x86_64")]
            restorer: go_on as *const () as sighandler_t,
            #[cfg(not(target_arch = "x86_64"))]
            flags: libc::c_ulong::from(flags.cast_unsigned()),
            #[cfg(not(target_arch = "x86_64"))]
            restorer: 0,
            held: 0,
        };
        let nowhere = std::ptr::null_mut::<KernelAction>();
        // SAFETY: the action is laid out as the kernel reads it, and lives long enough.
        let result = unsafe {
            libc::syscall(
                libc::SYS_rt_sigaction,
                signal,
                &raw const wanted,
                nowhere,
                SET,
            )
        };
        result == 0
    }

    pub(super) fn get(signal: c_int) -> Option<sighandler_t> {
        let mut found = KernelAction {
            handler: 0,
            flags: 0,
            restorer: 0,
            held: 0,
        };
        let nothing = std::ptr::null::<KernelAction>();
        // SAFETY: the kernel writes an action that is laid out so, to a place that lives long
        // enough.
        let result =
            unsafe { libc::syscall(libc::SYS_rt_sigaction, signal, nothing, &raw mut found, SET) };
        (result == 0).then_some(found.handler)
    }
}

/// Elsewhere the C library's word is the last.
#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
mod kernel {
    use super::{c_int, sighandler_t};

    pub(super) const KEPT: &[c_int] = &[];

    pub(super) const fn set(_signal: c_int, _handler: sighandler_t, _flags: c_int) -> bool {
        false
    }

    pub(super) const fn get(_signal: c_int) -> Option<sighandler_t> {
        None
    }
}

#[cfg(target_os = "linux")]
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI32, Ordering};

    static CAME: AtomicI32 = AtomicI32::new(0);

    extern "C" fn note(signal: c_int, _info: *const siginfo_t) {
        CAME.fetch_add(signal, Ordering::SeqCst);
    }

    #[test]
    #[expect(unsafe_code)]
    fn the_first_real_time_signal_can_be_taken_ignored_and_left() {
        let first = 34;
        assert_eq!(get(first), Some(libc::SIG_DFL));
        assert!(set(first, Action::Call(note)));
        assert_eq!(get(first), Some(note as *const () as sighandler_t));
        for times in 1..=2 {
            // SAFETY: it takes a number, and there is a handler for it.
            unsafe { libc::raise(first) };
            assert_eq!(CAME.load(Ordering::SeqCst), first * times);
        }
        assert!(set(first, Action::Ignore));
        // SAFETY: it takes a number, which is ignored.
        unsafe { libc::raise(first) };
        assert_eq!(CAME.load(Ordering::SeqCst), first * 2);
        assert!(set(first, Action::Default));
        assert_eq!(get(first), Some(libc::SIG_DFL));
        assert!(!set(0, Action::Default));
        assert_eq!(get(0), None);
    }
}
