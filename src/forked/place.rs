//! Keeps the start of a short command on one processor: what this process has just worked with is in its caches, and there it goes on at once, where another processor would first have to be woken. The command itself runs wherever the system likes.

use std::sync::OnceLock;

use crate::plain::ask;

/// Where this process may run, once it keeps to one of those processors.
static BEFORE: OnceLock<libc::cpu_set_t> = OnceLock::new();

/// Keeps this process, and what it starts, on the processor that it is on, until [`leave`]. If the system does not say which that is, nothing changes.
pub(super) fn keep() {
    // SAFETY: a set of zeros is a valid one, there is a place for the answer, and the number of the processor is within the set.
    unsafe {
        let mut before: libc::cpu_set_t = std::mem::zeroed();
        let here = usize::try_from(libc::sched_getcpu()).unwrap_or(usize::MAX);
        if here >= 8 * size_of_val(&before) || libc::sched_getaffinity(0, size_of_val(&before), &raw mut before) != 0 {
            return;
        }
        let mut one: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(here, &mut one);
        if BEFORE.set(before).is_ok() {
            libc::sched_setaffinity(0, size_of_val(&one), &raw const one);
        }
    }
}

/// Lets the calling process run where it might before [`keep`]. It asks nothing but the system, as a process has to that shares its memory with another.
pub(super) fn leave() {
    if let Some(before) = BEFORE.get() {
        ask(libc::SYS_sched_setaffinity, [0, size_of_val(before), std::ptr::from_ref(before).addr()]);
    }
}
