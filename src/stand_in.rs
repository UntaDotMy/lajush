//! Processes that stand for shells that have none: lists in the background, and subshells that ask for their number. bash makes each a process of its own, which other programs find by its number, look at and send signals to: `$!` for `ps -p`, `tail --pid` and `kill`, or all children of `$$` for `pkill -P`. Here such a shell is a part of this process, so a process beside it has the number. It does nothing but pass on the signals that it gets. To start one takes a few microseconds, for it shares this process's memory.

use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, Once, PoisonError};
use std::time::{Duration, Instant};

use brush_core::sys::actions::{self, Action};

use crate::os_signals::Word;
use crate::plain::{ALL, SET, ask, hold_all, let_come, start};

/// The signal by which this process hears that one of them has ended. No script can trap or send it, as C libraries keep it for themselves.
const ENDED: libc::c_int = 32;
/// The signal that says that this process is gone, or that there is something to see to.
const LOOK: libc::c_int = 33;
/// The bytes that one of them needs, most of which is stack.
const ROOM: usize = 8 << 10;
/// So many of them are made at once.
const AT_ONCE: usize = 32;
/// How long one of them is waited for that is to pass on what it got.
const PATIENCE: Duration = Duration::from_millis(50);

/// What this process and one that stands for a part of it share.
struct Facts {
    /// Not 0 from its start until it uses its room no longer.
    is_there: AtomicI32,
    pid: AtomicI32,
    /// The process that it is a part of.
    parent: AtomicI32,
    /// What it stands for is over, and so is it.
    is_over: AtomicBool,
    /// How often it was asked to pass on what it got, and how often it did.
    asked: AtomicU32,
    answered: AtomicU32,
    /// Where it writes to, and what it counts that in.
    way_in: AtomicI32,
    written: &'static AtomicU32,
}

/// The stack of such a process, with what it shares at the end.
#[repr(C, align(16))]
struct Room {
    stack: UnsafeCell<[u8; ROOM - size_of::<Facts>().next_multiple_of(16)]>,
    facts: Facts,
}
// SAFETY: only the process that has the room uses the stack.
unsafe impl Sync for Room {}

/// Rooms that nobody has, the one that was left first in front: a process may take a moment to leave it.
static FREE: Mutex<VecDeque<&'static Room>> = Mutex::new(VecDeque::new());
/// The rooms that somebody has.
static TAKEN: Mutex<Vec<&'static Room>> = Mutex::new(Vec::new());

/// @param lock: one of the locks here; what a thread that failed left is whole.
fn locked<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A room that no process uses. @param written: what signals are counted in.
fn room(written: &'static AtomicU32) -> &'static Room {
    let mut free = locked(&FREE);
    if let Some(room) = free.pop_front_if(|room| room.facts.is_there.load(Ordering::Acquire) == 0) {
        return room;
    }
    // @returns a new one, whose stack takes no memory until it is used.
    let make = || Room {
        stack: UnsafeCell::new([0; _]),
        facts: Facts {
            is_there: AtomicI32::new(0),
            pid: AtomicI32::new(0),
            parent: AtomicI32::new(0),
            is_over: AtomicBool::new(false),
            asked: AtomicU32::new(0),
            answered: AtomicU32::new(0),
            way_in: AtomicI32::new(-1),
            written,
        },
    };
    let new: &'static [Room; AT_ONCE] = Box::leak(Box::new(std::array::from_fn(|_| make())));
    let [first, rest @ ..] = new;
    free.extend(rest);
    first
}

/// A process that stands for a part of this one, until it is dropped.
pub(crate) struct StandIn(&'static Room);

impl StandIn {
    /// Starts one. @returns nothing if there can be no more processes.
    pub(crate) fn start() -> Option<Self> {
        static READY: Once = Once::new();
        let (way_in, written) = crate::os_signals::way_in()?;
        READY.call_once(|| {
            actions::set(ENDED, Action::Call(collect));
        });
        let room = room(written);
        let facts = &room.facts;
        facts.is_there.store(1, Ordering::Release);
        facts.is_over.store(false, Ordering::Release);
        facts.parent.store(std::process::id().cast_signed(), Ordering::Release);
        facts.way_in.store(way_in, Ordering::Release);
        let stack = room.stack.get();
        let before = hold_all();
        // SAFETY: the room is there for good and nobody else's until the process has left it, all signals are held back, and `stand` calls only the system.
        let pid = unsafe {
            start(ENDED, stack.cast::<u8>().add(size_of_val(&*stack)), stand, std::ptr::from_ref(facts).cast(), facts.is_there.as_ptr())
        };
        let_come(before);
        if pid <= 0 {
            facts.is_there.store(0, Ordering::Release);
            locked(&FREE).push_back(room);
            return None;
        }
        facts.pid.store(i32::try_from(pid).unwrap_or(0), Ordering::Release);
        locked(&TAKEN).push(room);
        Some(Self(room))
    }

    /// Its number.
    pub(crate) fn id(&self) -> i64 {
        self.0.facts.pid.load(Ordering::Acquire).into()
    }

    /// Has it be the first of a process group of its own.
    pub(crate) fn lead_group(&self) {
        // SAFETY: plain numbers.
        unsafe { libc::setpgid(self.0.facts.pid.load(Ordering::Acquire), 0) };
    }

    /// Tells it to look at what it shares.
    fn wake(&self) {
        // SAFETY: plain numbers, and the process is this one's child until this one takes its end.
        unsafe { libc::kill(self.0.facts.pid.load(Ordering::Acquire), LOOK) };
    }
}

/// Whether a signal has stopped a process that stands for a part of this one. To ask takes less time than to have it go on. @param pid: the process.
fn is_stopped(pid: i32) -> bool {
    // SAFETY: all zeros is a valid value, which the system fills in.
    unsafe {
        let mut told: libc::siginfo_t = std::mem::zeroed();
        let options = libc::WSTOPPED | libc::WNOHANG | libc::WNOWAIT | libc::__WCLONE;
        libc::waitid(libc::P_PID, pid.cast_unsigned(), &raw mut told, options) == 0 && told.si_pid() == pid
    }
}

/// Has a process that stands for a part of this one end, one that a signal stopped too. @param facts: what it shares.
fn end(facts: &Facts) {
    facts.is_over.store(true, Ordering::Release);
    let pid = facts.pid.load(Ordering::Acquire);
    for signal in [LOOK, libc::SIGCONT] {
        // SAFETY: plain numbers, and the process is this one's child until this one takes its end.
        unsafe { libc::kill(pid, signal) };
    }
}

/// Has all of them end, and returns once they are gone, so that none comes to this process's own parent, which would take it for work that goes on. This process is to do nothing any more.
pub(crate) fn end_all() {
    for room in locked(&FREE).iter().chain(locked(&TAKEN).iter()) {
        if room.facts.is_there.load(Ordering::Acquire) != 0 {
            end(&room.facts);
        }
    }
    // SAFETY: the status is not asked for. One that has left its room may still be on its way out. Only children whose end is told by another signal than that of a program are meant.
    while unsafe { libc::waitpid(-1, null_mut(), libc::__WCLONE) } > 0
        || std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
    {}
}

impl brush_core::signals::StandIn for StandIn {
    fn settle(&self) {
        let facts = &self.0.facts;
        let asked = facts.asked.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        self.wake();
        let began = Instant::now();
        while facts.answered.load(Ordering::Acquire) != asked && facts.is_there.load(Ordering::Acquire) != 0 && began.elapsed() < PATIENCE {
            std::thread::sleep(Duration::from_micros(20));
        }
        crate::os_signals::arrive();
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        let facts = &self.0.facts;
        if is_stopped(facts.pid.load(Ordering::Acquire)) {
            end(facts);
        } else {
            facts.is_over.store(true, Ordering::Release);
            self.wake();
        }
        locked(&TAKEN).retain(|room| !std::ptr::eq(*room, self.0));
        locked(&FREE).push_back(self.0);
    }
}

/// Whether a process stands for a part of this one. @param pid: the process.
pub(crate) fn is_one(pid: u32) -> bool {
    locked(&TAKEN)
        .iter()
        .chain(locked(&FREE).iter())
        .any(|room| room.facts.is_there.load(Ordering::Acquire) != 0 && room.facts.pid.load(Ordering::Acquire) == pid.cast_signed())
}

/// Whether any of them still uses this process's memory.
pub(crate) fn is_any_there() -> bool {
    locked(&TAKEN).iter().chain(locked(&FREE).iter()).any(|room| room.facts.is_there.load(Ordering::Acquire) != 0)
}

/// Takes the end of one of them, which leaves nothing of it. If something ended it before what it stands for was over, that is ended the same way. @param _signal: [`ENDED`]. @param info: which it was, and what ended it.
extern "C" fn collect(_signal: libc::c_int, info: *const libc::siginfo_t) {
    // SAFETY: the system gives the handler a valid one, about a child that has ended.
    let (pid, status, is_killed) = unsafe { ((*info).si_pid(), (*info).si_status(), (*info).si_code == libc::CLD_KILLED) };
    ask(libc::SYS_wait4, [pid as usize, 0, (libc::WNOHANG | libc::__WALL) as usize, 0]);
    if is_killed {
        crate::os_signals::write_for(pid, status);
    }
}

/// Passes signals on, until what this process stands for is over or gone. @param given: what it shares, as [`Facts`].
extern "C" fn stand(given: *const u8) -> ! {
    /// Where it writes to.
    const WORD: usize = 0;
    /// Signals that nobody sends a shell on purpose.
    const IDLE: [libc::c_int; 3] = [libc::SIGCHLD, libc::SIGURG, libc::SIGWINCH];
    // SAFETY: whoever started this process gave it that, which is there for good.
    let facts = unsafe { &*given.cast::<Facts>() };
    // @returns whether this process has nobody to stand for any more.
    let is_done = || facts.is_over.load(Ordering::Acquire) || ask(libc::SYS_getppid, []) != facts.parent.load(Ordering::Acquire) as isize;
    ask(libc::SYS_prctl, [libc::PR_SET_PDEATHSIG as usize, LOOK as usize]);
    ask(libc::SYS_prctl, [libc::PR_SET_NAME as usize, c"bash".as_ptr().addr()]);
    ask(libc::SYS_dup3, [facts.way_in.load(Ordering::Acquire) as usize, WORD, 0]);
    ask(libc::SYS_close_range, [WORD + 1, u32::MAX as usize, 0]);
    let me = ask(libc::SYS_getpid, []) as i32;
    while !is_done() {
        let all = ALL;
        let signal =
            ask(libc::SYS_rt_sigtimedwait, [(&raw const all).addr(), null_mut::<u8>().addr(), null_mut::<u8>().addr(), SET]) as i32;
        if signal == LOOK {
            facts.answered.store(facts.asked.load(Ordering::Acquire), Ordering::Release);
        } else if signal > 0 && !IDLE.contains(&signal) {
            facts.written.fetch_add(1, Ordering::AcqRel);
            let word: Word = [signal, me];
            ask(libc::SYS_write, [WORD, word.as_ptr().addr(), size_of::<Word>()]);
        }
    }
    loop {
        ask(libc::SYS_exit_group, [0]);
    }
}
