//! Processes that see to a command's session without a shell: they ask nothing but the system, and share the memory of the process that starts them, so that to start one takes a few microseconds.
//! One of them, the guard, sees to it that a command ends with `lajush run` once `exec` has had a program take the place of its shell, which did so until then: the copy leaves it behind, in its session, as a child of the process that the copy runs for.

use std::cell::UnsafeCell;
use std::os::unix::fs::MetadataExt;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use crate::plain::{ALL, SET, ask, close_all_but, give_back_memory, hold_all, ignore, leave_to_system, let_come, start};

/// The bytes that one needs, most of which is stack.
const ROOM: usize = 8 << 10;

/// What a [`Room`] says as long as the program runs.
const RUNS: i32 = -1;

/// The stack of one, or of a process that is to become a program.
#[repr(C, align(16))]
pub(super) struct Room {
    stack: UnsafeCell<[u8; ROOM]>,
    /// Not 0 as long as a process uses the stack.
    is_there: AtomicI32,
    /// How the program ended that the process waits for, as the system says it.
    ended: AtomicI32,
}
// SAFETY: only the process that it is for uses the stack.
unsafe impl Sync for Room {}

/// That of the only guard that a copy starts.
static STACK: Room = Room::new();
/// Its number, once there is one.
static GUARD: AtomicI32 = AtomicI32::new(0);

impl Room {
    const fn new() -> Self {
        Self { stack: UnsafeCell::new([0; ROOM]), is_there: AtomicI32::new(0), ended: AtomicI32::new(RUNS) }
    }

    /// One of its own.
    pub(super) fn boxed() -> Box<Self> {
        Box::new(Self::new())
    }

    /// Starts a process in here. @param flags: how, with the signal that its end sends. @param work: what it does. @param given: what for. @returns its number, or an error as a negative number.
    /// # Safety: the room is free and stays for as long as [`Room::is_used`] says, all signals are held back, and `work` calls nothing but the system.
    pub(super) unsafe fn start(&self, flags: libc::c_int, work: extern "C" fn(*const u8) -> !, given: *const u8) -> isize {
        self.is_there.store(1, Ordering::Release);
        // SAFETY: the end of the array, which is a multiple of 16; the rest is the caller's to see to.
        let answer = unsafe { start(flags, self.stack.get().cast::<u8>().add(ROOM), work, given, self.is_there.as_ptr()) };
        if answer < 0 {
            self.is_there.store(0, Ordering::Release);
        }
        answer
    }

    /// Whether a process uses the stack.
    pub(super) fn is_used(&self) -> bool {
        self.is_there.load(Ordering::Acquire) != 0
    }

    /// Notes how the program ended. @param how: that, as the system says it.
    pub(super) fn say_ended(&self, how: i32) {
        self.ended.store(how, Ordering::Release);
    }

    /// Whether the program has ended.
    pub(super) fn has_ended(&self) -> bool {
        self.ended().is_some()
    }

    /// How the program ended, if it has.
    pub(super) fn ended(&self) -> Option<i32> {
        Some(self.ended.load(Ordering::Acquire)).filter(|&how| how != RUNS)
    }
}

/// Has a guard end, whatever it is at. @param guard: its number, which is still its own.
pub(super) fn end(guard: libc::pid_t) {
    // SAFETY: plain numbers.
    unsafe { libc::kill(guard, libc::SIGKILL) };
}

/// Starts the guard of this copy, unless there is one. @param parent: the process that the copy runs for. @returns its number, or nothing if there can be no more processes.
pub(super) fn set_up(parent: libc::pid_t) -> Option<libc::pid_t> {
    let known = GUARD.load(Ordering::Acquire);
    if known != 0 {
        return Some(known);
    }
    let before = hold_all();
    // SAFETY: nobody else uses this stack, all signals are held back, and `watch` calls only the system.
    let guard = unsafe { STACK.start(libc::CLONE_PARENT, watch, std::ptr::without_provenance(parent as usize)) };
    let_come(before);
    let guard = libc::pid_t::try_from(guard).ok().filter(|&guard| guard > 0)?;
    GUARD.store(guard, Ordering::Release);
    Some(guard)
}

/// Waits until its parent is gone, and then has this program end the session. @param parent: the number of the parent.
extern "C" fn watch(parent: *const u8) -> ! {
    hear_of_end();
    ask(libc::SYS_setpgid, [0, 0]);
    close_all_but([-1, -1]);
    loop {
        wait_beside(parent.addr() as libc::pid_t);
    }
}

/// Has the system tell this process of the end of its parent.
pub(super) fn hear_of_end() {
    ask(libc::SYS_prctl, [libc::PR_SET_PDEATHSIG as usize, super::PARENT_GONE as usize]);
}

/// Waits for any signal, all of which are held back. If the parent is gone by then or was before, this program ends the session instead: word of that end may still come when it is seen already, and is not to end this process before it is another program.
/// @param parent: the number of the parent.
pub(super) fn wait_beside(parent: libc::pid_t) {
    let is_there = || ask(libc::SYS_getppid, []) == parent as isize;
    if is_there() {
        let all = ALL;
        ask(libc::SYS_rt_sigtimedwait, [(&raw const all).addr(), null_mut::<u8>().addr(), null_mut::<u8>().addr(), SET]);
    }
    if is_there() {
        return;
    }
    ignore(super::PARENT_GONE);
    let_come(0);
    let nothing = [std::ptr::null::<u8>()];
    let args = [c"lajush".as_ptr(), c"--to-lajush-itself".as_ptr(), c"end-session".as_ptr(), std::ptr::null()];
    ask(libc::SYS_execve, [c"/proc/self/exe".as_ptr().addr(), args.as_ptr().addr(), nothing.as_ptr().addr()]);
    leave(1)
}

/// Ends this process. @param status: with what.
pub(super) fn leave(status: usize) -> ! {
    loop {
        ask(libc::SYS_exit_group, [status]);
    }
}

/// Waits until a number is another one, or somebody says so, or for a while. @param number: the number. @param is: what it is now. @param most: the while.
pub(super) fn wait_for_change(number: &AtomicI32, is: i32, most: Duration) {
    let most = libc::timespec { tv_sec: 0, tv_nsec: most.subsec_nanos().into() };
    let how = (libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG) as usize;
    ask(libc::SYS_futex, [number.as_ptr().addr(), how, is as usize, (&raw const most).addr()]);
}

/// Wakes who waits for a change of a number. @param number: the number.
pub(super) fn tell_of_change(number: &AtomicI32) {
    ask(libc::SYS_futex, [number.as_ptr().addr(), (libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG) as usize, 1]);
}

/// Waits for the last program of a copy where its shell would, which has nothing else to do then, and says how it ended. Until then what the shell used is given back, which would hold up the end of the copy otherwise. Late word of the end of a process that stood for a part of this one is nothing to it.
/// @param program: the program, a child of this process. @param word: where to say it.
/// # Safety: [`is_alone`] has said so.
pub(super) unsafe fn stand_by(program: libc::pid_t, word: libc::c_int) -> ! {
    close_all_but([word, -1]);
    for signal in (1..=libc::SIGRTMAX()).filter(|&signal| signal != super::PARENT_GONE) {
        if brush_core::sys::actions::get(signal).is_some_and(|action| ![libc::SIG_DFL, libc::SIG_IGN].contains(&action)) {
            let handle = if signal > libc::SIGSYS { ignore } else { leave_to_system };
            handle(signal);
        }
    }
    // SAFETY: nothing else uses the memory, and this does not return.
    unsafe { give_back_memory() };
    let how = crate::plain::take_end(program as isize, true).unwrap_or(1 << 8);
    let mut said = [super::Word::ENDED, 0, 0, 0, 0];
    said[1..].copy_from_slice(&how.to_le_bytes());
    ask(libc::SYS_write, [word as usize, said.as_ptr().addr(), said.len()]);
    leave(0)
}

/// Whether nothing but the calling thread uses the memory of this process: no other thread, which the system says by the links of a folder, and no process that stands for a part of it.
pub(super) fn is_alone() -> bool {
    /// The links of a folder with one folder in it.
    const ONE: u64 = 3;
    !crate::stand_in::is_any_there() && std::fs::metadata("/proc/self/task").is_ok_and(|threads| threads.nlink() == ONE)
}
