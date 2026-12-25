//! Starts a program that is all there is to a command. A small process stands where the shell of another command does: it leads a session of its own, has the program as its child, says how that ended, and sees to the session if this process is gone. It shares this one's memory, so that to start it takes a few microseconds, and asks nothing but the system.

use std::os::fd::RawFd;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use super::guard::{self, Room};
use crate::direct::{Direct, pointers};
use crate::plain::{ask, close_all_but, hold_all, ignore, leave_to_system, let_come, take_end};

/// How often to look whether the stand-in is still there, while it starts the program.
const EVERY: Duration = Duration::from_millis(50);

/// What the two new processes need until the program runs. This one waits for that.
struct Plan<'a> {
    program: *const libc::c_char,
    args: *const *const libc::c_char,
    env: *const *const libc::c_char,
    /// What becomes its input, its output and its errors; -1 for this process's own.
    files: [RawFd; 3],
    /// Where this process reads its output and its errors.
    read: [RawFd; 2],
    parent: libc::pid_t,
    ignores_pipe: bool,
    ignores_child: bool,
    /// Where the stand-in is, and where the program is until it is one.
    rooms: [&'a Room; 2],
    /// Why there is no program.
    error: AtomicI32,
    /// 1 once the program runs or there is none.
    is_settled: AtomicI32,
}

/// A program that has started.
pub(super) struct Started {
    /// The process that stands for a shell.
    pub(super) stand_in: libc::pid_t,
    /// Where that is, and where it says how the program ended.
    pub(super) room: Box<Room>,
}

/// Starts a program. @param direct: the program. @param files: what becomes its input, its output and its errors; -1 for this process's own. @param read: where this process reads what it writes to the last two. @param parent: this process. @param ignores_child: whether the program is not to hear of its children.
/// @returns nothing if it cannot be started. Nothing is left of it then.
pub(super) fn begin(direct: &Direct, files: [RawFd; 3], read: [RawFd; 2], parent: libc::pid_t, ignores_child: bool) -> Option<Started> {
    let (args, env) = (pointers(&direct.args), pointers(&direct.env));
    let (room, programs) = (Room::boxed(), Room::boxed());
    let plan = Plan {
        program: direct.program.as_ptr(),
        args: args.as_ptr(),
        env: env.as_ptr(),
        files,
        read,
        parent,
        ignores_pipe: crate::os_signals::is_pipe_ignored_at_start(),
        ignores_child,
        rooms: [&room, &programs],
        error: AtomicI32::new(0),
        is_settled: AtomicI32::new(0),
    };
    let before = hold_all();
    // SAFETY: all signals are held back, `lead` calls only the system, its room is kept for as long as it is used, and this thread waits until it needs the plan no longer.
    let stand_in = unsafe { room.start(libc::SIGCHLD, lead, (&raw const plan).cast()) };
    let_come(before);
    let stand_in = libc::pid_t::try_from(stand_in).ok().filter(|&pid| pid > 0)?;
    while plan.is_settled.load(Ordering::Acquire) == 0 && room.is_used() {
        guard::wait_for_change(&plan.is_settled, 0, EVERY);
    }
    if plan.error.load(Ordering::Acquire) == 0 {
        return Some(Started { stand_in, room });
    }
    super::wait_for(stand_in);
    None
}

/// Stands for the shell. @param plan: the [`Plan`].
extern "C" fn lead(plan: *const u8) -> ! {
    // SAFETY: `begin` gives it, and waits until it is settled; nothing of it is used after that.
    let plan = unsafe { &*plan.cast::<Plan<'_>>() };
    let (parent, read, started) = (plan.parent, plan.read, start_program(plan));
    // SAFETY: `begin` keeps the room for as long as this process uses it.
    let room = unsafe { &*std::ptr::from_ref(plan.rooms[0]) };
    if let Err(error) = started {
        plan.error.store(i32::try_from(error).unwrap_or(-1), Ordering::Release);
    }
    plan.is_settled.store(1, Ordering::Release);
    guard::tell_of_change(&plan.is_settled);
    super::place::leave();
    if let Ok(program) = started {
        stand(room, parent, program, read);
    }
    guard::leave(1)
}

/// Starts the program, in a session of this process's own. @param plan: what there is to do. @returns its number, or what went wrong.
fn start_program(plan: &Plan<'_>) -> Result<isize, isize> {
    // @param answer: what the system said.
    let check = |answer: isize| if answer < 0 { Err(answer) } else { Ok(answer) };
    check(ask(libc::SYS_setsid, []))?;
    guard::hear_of_end();
    if ask(libc::SYS_getppid, []) != plan.parent as isize {
        return Err(-1);
    }
    // SAFETY: all signals are held back, and this process waits until the new one needs neither the room nor the plan.
    let program =
        check(unsafe { plan.rooms[1].start(libc::CLONE_VFORK | libc::SIGCHLD, become_program, std::ptr::from_ref(plan).cast()) })?;
    match plan.error.load(Ordering::Acquire) {
        0 => Ok(program),
        error => {
            take_end(program, true);
            Err(error as isize)
        }
    }
}

/// Becomes the program. @param plan: the [`Plan`].
extern "C" fn become_program(plan: *const u8) -> ! {
    // SAFETY: `start_program` gives it, and waits.
    let plan = unsafe { &*plan.cast::<Plan<'_>>() };
    let error = set_out(plan).err().unwrap_or_else(|| ask(libc::SYS_execve, [plan.program.addr(), plan.args.addr(), plan.env.addr()]));
    plan.error.store(i32::try_from(error).unwrap_or(-1), Ordering::Release);
    guard::leave(127)
}

/// Does all that comes before the program. @param plan: what there is to do. @returns what went wrong.
fn set_out(plan: &Plan<'_>) -> Result<(), isize> {
    for (to, &from) in plan.files.iter().enumerate() {
        if from >= 0 {
            let answer = ask(libc::SYS_dup3, [from as usize, to, 0]);
            if answer < 0 {
                return Err(answer);
            }
        }
    }
    super::place::leave();
    if !plan.ignores_pipe {
        leave_to_system(libc::SIGPIPE);
    }
    if plan.ignores_child {
        ignore(libc::SIGCHLD);
    }
    let_come(0);
    Ok(())
}

/// Waits for the end of the program, says how it ended, and goes too if nothing that it left can still write to its pipes. Otherwise it stays until its parent ends it, or ends the session once the parent is gone.
/// @param room: where to say it. @param parent: the parent. @param program: the program. @param read: where the parent reads what the program writes, of which this process has copies.
fn stand(room: &Room, parent: libc::pid_t, program: isize, read: [RawFd; 2]) -> ! {
    close_all_but(read);
    loop {
        guard::wait_beside(parent);
        if room.has_ended() {
            continue;
        }
        let Some(how) = take_end(program, false) else { continue };
        room.say_ended(how);
        let mut asked = read.map(|fd| libc::pollfd { fd, events: 0, revents: 0 });
        let at_once = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        ask(libc::SYS_ppoll, [asked.as_mut_ptr().addr(), asked.len(), (&raw const at_once).addr(), null_mut::<u8>().addr()]);
        if asked.iter().all(|pipe| pipe.revents & libc::POLLHUP != 0) {
            guard::leave(0);
        }
        ask(libc::SYS_kill, [parent as usize, libc::SIGCHLD as usize]);
    }
}
