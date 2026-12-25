//! The process that a server was started as, on Linux: it stands in front of the server, which goes on in a copy of it, and has one task, to see to it that nothing the server's commands started outlives the server, however that ends. A process that `KILL` ends can do nothing more itself, and its programs are nobody's then. So each of the two sees to the end of the other: the server ends what it started once the front is gone, and what a killed server leaves comes to the front, which ends it.
//! Whoever started the server talks to the server itself, on the same descriptors: the front takes no part in that, keeps no memory but its variables, and passes signals on.

use libc::{c_int, pid_t};

use super::{FRONT_GONE, front_gone};
use crate::plain::{ALL, SET, ask, close_all_but, give_back_memory, hold_all, leave_to_system, let_come};

/// Goes on as the server in a new process, with this one in front. The calling thread is the only one of the process. Where there can be no new process the server goes on in this one.
pub(crate) fn stand() {
    // SAFETY: neither takes anything.
    let (me, parent) = unsafe { (libc::getpid(), libc::getppid()) };
    let before = hold_all();
    // SAFETY: this is the only thread, so that nothing is left half done in the copy.
    let copy = unsafe { libc::fork() };
    if copy > 0 {
        // SAFETY: this is the only thread, and nothing but this runs in the process from now on.
        unsafe { watch(copy) };
    }
    if copy == 0 {
        brush_core::sys::terminal::has_parent(parent);
        crate::os_signals::call_on_kept(FRONT_GONE, front_gone);
        // SAFETY: plain numbers. A session of its own keeps what is sent to the group of the front from the server, which has it from the front then: a `KILL` to all of the group ends the front alone.
        unsafe {
            libc::setsid();
            libc::prctl(libc::PR_SET_PDEATHSIG, FRONT_GONE);
            if libc::getppid() != me {
                libc::_exit(1);
            }
        }
    }
    crate::room::make();
    let_come(before);
}

/// Waits for the end of the server, and ends as it does, once nothing is left of what it started. What stops this process stops the server too: the system itself does not where a process has no terminal. @param server: its process.
/// # Safety: this process has no other thread, and all signals are held back.
unsafe fn watch(server: pid_t) -> ! {
    ask(libc::SYS_prctl, [libc::PR_SET_CHILD_SUBREAPER as usize, 1]);
    leave_to_system(libc::SIGCHLD);
    let all = ALL;
    let signals = ask(libc::SYS_signalfd4, [usize::MAX, (&raw const all).addr(), SET, libc::SFD_CLOEXEC as usize]) as c_int;
    close_all_but([signals, -1]);
    // SAFETY: nothing below uses any of it.
    unsafe { give_back_memory() };
    let server = server as usize;
    loop {
        let mut status: c_int = 0;
        if ask(libc::SYS_wait4, [server, (&raw mut status).addr(), libc::WNOHANG as usize, 0]) == server.cast_signed() {
            end_left(status);
        }
        // SAFETY: a number of zeros is a valid one.
        let mut came: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
        let len = ask(libc::SYS_read, [signals as usize, (&raw mut came).addr(), size_of::<libc::signalfd_siginfo>()]);
        let signal = came.ssi_signo.cast_signed();
        if len <= 0 || signal == libc::SIGCHLD {
            continue;
        }
        if [libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU].contains(&signal) {
            ask(libc::SYS_kill, [server, libc::SIGSTOP as usize]);
            ask(libc::SYS_kill, [ask(libc::SYS_getpid, []).cast_unsigned(), libc::SIGSTOP as usize]);
            ask(libc::SYS_kill, [server, libc::SIGCONT as usize]);
        } else {
            ask(libc::SYS_kill, [server, signal as usize]);
        }
    }
}

/// Ends what the server left, and this process as the server ended: what does the first is this program, started anew with the status in five digits. @param status: that, as the system tells it, which is two bytes.
fn end_left(status: c_int) -> ! {
    // SAFETY: a place of zeros is a valid one.
    let mut found: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let options = (libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) as usize;
    if ask(libc::SYS_waitid, [libc::P_ALL as usize, 0, (&raw mut found).addr(), options, 0]) == 0 {
        let mut digits = *b"00000\0";
        let mut rest = status & 0xffff;
        for digit in digits[..5].iter_mut().rev() {
            *digit = b'0' + (rest % 10) as u8;
            rest /= 10;
        }
        let nothing = [std::ptr::null::<u8>()];
        let args = [c"lajush".as_ptr(), c"--to-lajush-itself".as_ptr(), c"end-left".as_ptr(), digits.as_ptr().cast(), std::ptr::null()];
        ask(libc::SYS_execve, [c"/proc/self/exe".as_ptr().addr(), args.as_ptr().addr(), nothing.as_ptr().addr()]);
    }
    end_as(status)
}

/// Ends this process as the server ended. @param status: that, as the system tells it.
pub(crate) fn end_as(status: c_int) -> ! {
    super::plain::end_as(status)
}
