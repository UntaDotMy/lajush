//! What the front does. Its memory is the shell's, so it asks nothing but the system: see [`crate::plain`].

use std::arch::asm;
use std::cell::UnsafeCell;
use std::ptr::null;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

use libc::c_int;

use crate::plain::{ALL, SET, ask, leave_to_system};

/// How much room the front has.
const ROOM: usize = 16 * 1024;
/// The descriptors of the front: where the shell may say how it ended, and where the front's signals come from.
const HEARD: usize = 0;
const SIGNALS: usize = 1;

/// The front's stack.
#[repr(C, align(16))]
struct Stack(UnsafeCell<[u8; ROOM]>);
// SAFETY: only the front uses it, which has one thread.
unsafe impl Sync for Stack {}
static STACK: Stack = Stack(UnsafeCell::new([0; ROOM]));

/// Where the shell may say how it ended, as the first process has it.
static WORD: AtomicI32 = AtomicI32::new(-1);
/// Whether `PIPE` ends the front.
static DIES_OF_PIPE: AtomicBool = AtomicBool::new(false);

/// Has the calling thread go on in a new process that shares this one's memory, while this process goes on as [`front`]. @param word: where the shell may say how it ended. @param dies_of_pipe: whether `PIPE` ends this process.
/// @returns whether there is a new process; it is the one that returns then. # Safety: the calling thread is the only one, and all signals are held back.
pub(super) unsafe fn split(word: c_int, dies_of_pipe: bool) -> bool {
    WORD.store(word, Ordering::Release);
    DIES_OF_PIPE.store(dies_of_pipe, Ordering::Release);
    let flags = libc::CLONE_VM | libc::SIGCHLD;
    let top = STACK.0.get().cast::<u8>().wrapping_add(ROOM);
    let answer: isize;
    // SAFETY: the new process has the thread's stack and registers, and nobody else has: the first goes over to a stack of its own before it writes to any.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        asm!(
            "syscall",
            "test rax, rax",
            "jle 2f",
            "mov rsp, {top}",
            "xor ebp, ebp",
            "mov rdi, rax",
            "call {front}",
            "2:",
            top = in(reg) top,
            front = sym front,
            inlateout("rax") libc::SYS_clone as isize => answer,
            inlateout("rdi") flags as usize => _,
            in("rsi") 0, in("rdx") 0, in("r10") 0, in("r8") 0,
            out("rcx") _, out("r11") _,
        );
    }
    // SAFETY: as above.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        asm!(
            "svc 0",
            "cmp x0, 0",
            "b.le 2f",
            "mov sp, {top}",
            "mov x29, xzr",
            "bl {front}",
            "2:",
            top = in(reg) top,
            front = sym front,
            in("x8") libc::SYS_clone,
            inlateout("x0") flags as isize => answer,
            in("x1") 0, in("x2") 0, in("x3") 0, in("x4") 0,
            out("x30") _,
        );
    }
    answer == 0
}

/// Waits in front of the shell, and ends as it does. @param shell: its process.
extern "C" fn front(shell: isize) -> ! {
    let shell = shell.cast_unsigned();
    ask(libc::SYS_set_tid_address, [0]);
    leave_to_system(libc::SIGCHLD);
    if DIES_OF_PIPE.load(Ordering::Acquire) {
        leave_to_system(libc::SIGPIPE);
    }
    let all = ALL;
    let signals = ask(libc::SYS_signalfd4, [usize::MAX, (&raw const all).addr(), SET, 0]);
    ask(libc::SYS_dup3, [WORD.load(Ordering::Acquire) as usize, HEARD, 0]);
    ask(libc::SYS_dup3, [signals.cast_unsigned(), SIGNALS, 0]);
    ask(libc::SYS_close_range, [SIGNALS + 1, u32::MAX as usize, 0]);
    let mut asked = [HEARD, SIGNALS].map(|fd| libc::pollfd { fd: fd as c_int, events: libc::POLLIN, revents: 0 });
    loop {
        let mut status: c_int = 0;
        let how = (libc::WNOHANG | libc::WUNTRACED) as usize;
        if ask(libc::SYS_wait4, [shell, (&raw mut status).addr(), how, 0]) == shell.cast_signed() {
            if !libc::WIFSTOPPED(status) {
                end_as(status);
            }
            stop_as(libc::WSTOPSIG(status));
            continue;
        }
        ask(libc::SYS_ppoll, [(&raw mut asked).addr(), asked.len(), 0, 0, SET]);
        if asked[HEARD].revents != 0 {
            let len = ask(libc::SYS_read, [HEARD, (&raw mut status).addr(), size_of::<c_int>()]);
            if len == size_of::<c_int>().cast_signed() {
                end_as(status);
            }
            asked[HEARD].fd = -1;
        }
        if asked[SIGNALS].revents != 0 {
            pass_on(shell);
        }
    }
}

/// Passes a signal on that has come, and tells the shell while it is in hand. @param shell: its process.
fn pass_on(shell: usize) {
    super::HAS_SIGNAL.store(true, Ordering::SeqCst);
    hand_over(shell);
    super::HAS_SIGNAL.store(false, Ordering::SeqCst);
}

/// Takes a signal and sends it to the shell, unless the shell has it from the same sender. @param shell: its process.
fn hand_over(shell: usize) {
    // SAFETY: a number of zeros is a valid one.
    let mut came: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
    let len = ask(libc::SYS_read, [SIGNALS, (&raw mut came).addr(), size_of::<libc::signalfd_siginfo>()]);
    let signal = came.ssi_signo.cast_signed();
    let has_it = came.ssi_code > 0 && super::OF_TERMINAL.contains(&signal);
    if len <= 0 || signal == libc::SIGCHLD || has_it {
        return;
    }
    let me = ask(libc::SYS_getpid, []) as c_int;
    let mut told = [0; 32];
    (told[0], told[2], told[4]) = (signal, libc::SI_QUEUE, me);
    if ask(libc::SYS_rt_sigqueueinfo, [shell, signal as usize, told.as_ptr().addr()]) < 0 {
        ask(libc::SYS_kill, [shell, signal as usize]);
    }
}

/// Sends this process a signal, and lets it come. @param signal: its number. @param let_in: the signals that are not held back any more.
fn take(signal: c_int, let_in: u64) {
    leave_to_system(signal);
    ask(libc::SYS_kill, [ask(libc::SYS_getpid, []).cast_unsigned(), signal as usize]);
    ask(libc::SYS_rt_sigprocmask, [libc::SIG_UNBLOCK as usize, (&raw const let_in).addr(), 0, SET]);
}

/// Stops this process, until it is told to go on. @param signal: what stopped the shell.
fn stop_as(signal: c_int) {
    let only = 1_u64 << (signal - 1);
    take(signal, only);
    ask(libc::SYS_rt_sigprocmask, [libc::SIG_BLOCK as usize, (&raw const only).addr(), 0, SET]);
}

/// Ends this process as the shell ended, or with its status where no signal does that: in the first process of a container. @param status: that, as the system tells it.
pub(super) fn end_as(status: c_int) -> ! {
    let mut exit = libc::WEXITSTATUS(status);
    if libc::WIFSIGNALED(status) {
        let none = [0_u64; 2];
        ask(libc::SYS_prlimit64, [0, libc::RLIMIT_CORE as usize, none.as_ptr().addr(), null::<u8>().addr()]);
        take(libc::WTERMSIG(status), ALL);
        exit = 128 + libc::WTERMSIG(status);
    }
    loop {
        ask(libc::SYS_exit_group, [exit as usize]);
    }
}
