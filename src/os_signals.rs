//! What other programs send to a process that runs one shell: `kill -TERM $$` from a program, a signal from the caller. The shell has a `trap` for it, or an `EXIT` trap that comes first.

use std::io::Read;
use std::os::fd::IntoRawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use brush_core::signals::{Signals, Source};
use brush_core::sys::signal::Signal;
use brush_core::traps::TrapSignal;

/// Signals that end a process and that a shell can take: what an `EXIT` trap comes before.
const ENDING: [i32; 10] = [
    libc::SIGHUP,
    libc::SIGINT,
    libc::SIGTERM,
    libc::SIGALRM,
    libc::SIGUSR1,
    libc::SIGUSR2,
    libc::SIGXCPU,
    libc::SIGXFSZ,
    libc::SIGVTALRM,
    libc::SIGQUIT,
];
/// Signals that are never passed on: the shell says itself when a child ended, and the last two cannot be taken.
const NEVER: [i32; 3] = [libc::SIGCHLD, libc::SIGKILL, libc::SIGSTOP];

/// The signals this process was started to ignore, one bit each: of those, only the one that Rust's runtime ignores itself before `main`.
static IGNORED_BEFORE_MAIN: AtomicU64 = AtomicU64::new(0);
/// Has the system look at that signal before the runtime does.
#[used]
#[unsafe(link_section = ".init_array")]
static BEFORE_MAIN: extern "C" fn() = note_pipe;

/// Notes whether `SIGPIPE` is ignored.
extern "C" fn note_pipe() {
    if is_ignored(libc::SIGPIPE) {
        IGNORED_BEFORE_MAIN.store(1 << libc::SIGPIPE, Ordering::Release);
    }
}

/// Whether this process ignores a signal. @param signal: its number.
fn is_ignored(signal: i32) -> bool {
    // SAFETY: the call only fills in the action.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        libc::sigaction(signal, std::ptr::null(), &mut action) == 0 && action.sa_sigaction == libc::SIG_IGN
    }
}

/// The signals this process was started to ignore: its shell and the programs it runs go on ignoring them.
pub(crate) fn ignored_at_start() -> Vec<i32> {
    // @param signal: a signal.
    let is_ignored = |&signal: &i32| match signal {
        libc::SIGPIPE => IGNORED_BEFORE_MAIN.load(Ordering::Acquire) != 0,
        signal => is_ignored(signal),
    };
    (1..32).filter(is_ignored).collect()
}

/// The shell that gets them.
static TO: Mutex<Weak<Signals>> = Mutex::new(Weak::new());
/// The signals taken from the system so far, one bit each: the lowest for signal 1, as the system has them.
static TAKEN: AtomicU64 = AtomicU64::new(0);
/// The signals that the shell ignores (`trap '' TERM`), one bit each: one that is only read once the shell is gone does not end the process either.
static IGNORED: AtomicU64 = AtomicU64::new(0);
/// Where the handler writes a signal's number.
static PIPE: AtomicI32 = AtomicI32::new(-1);
/// How many it has written, and how many of them have reached the shell.
static WRITTEN: AtomicU32 = AtomicU32::new(0);
static ARRIVED: AtomicU32 = AtomicU32::new(0);
/// How long a program's end waits at most for the signals that this process was sent before it.
const SETTLING: std::time::Duration = std::time::Duration::from_millis(50);

/// Passes signals on to a shell from now on: each it sets a `trap` for, with an `EXIT` trap each that would end it, and an interrupt once it waits for a program. @param signals: the shell's.
pub(crate) fn pass_on(signals: &Arc<Signals>) {
    *TO.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(signals);
    crate::foreground::set_trapped(signals.handles(TrapSignal::Signal(Signal::SIGINT)));
    signals.listen_to(Process);
}

/// What the system sends this process.
struct Process;

impl Source for Process {
    /// @param signal: what the shell has a trap for; @param is_set: whether it has, or no longer.
    fn trap_changed(&self, signal: TrapSignal, is_set: bool) {
        if signal == TrapSignal::Signal(Signal::SIGINT) {
            crate::foreground::set_trapped(is_set);
        }
        if let Ok(number @ 1..=64) = i32::try_from(signal) {
            let to = TO.lock().unwrap_or_else(PoisonError::into_inner).upgrade();
            if to.is_some_and(|to| to.ignores(signal)) {
                IGNORED.fetch_or(1 << (number - 1), Ordering::AcqRel);
            } else {
                IGNORED.fetch_and(!(1 << (number - 1)), Ordering::AcqRel);
            }
        }
        match signal {
            TrapSignal::Exit if is_set => ENDING.into_iter().for_each(take),
            signal if is_set => i32::try_from(signal).into_iter().for_each(take),
            _ => {}
        }
    }

    fn wait_begins(&self) {
        crate::foreground::begin();
        handle(libc::SIGINT);
    }

    /// @param ended_by: the signal that ended the program.
    fn wait_ends(&self, ended_by: Option<i32>) -> bool {
        if ended_by.is_some() {
            settle();
        }
        crate::foreground::end(ended_by == Some(libc::SIGINT))
    }
}

/// Waits until the shell has got what this process was sent so far. A signal to its whole group ends a program, which the shell may see before a thread has taken the shell's own.
fn settle() {
    let started = std::time::Instant::now();
    while (is_coming() || ARRIVED.load(Ordering::Acquire) != WRITTEN.load(Ordering::Acquire)) && started.elapsed() < SETTLING {
        std::thread::sleep(std::time::Duration::from_micros(50));
    }
}

/// Whether the system has a signal for this process that no thread has taken yet.
fn is_coming() -> bool {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let coming = status.lines().find_map(|line| u64::from_str_radix(line.strip_prefix("ShdPnd:")?.trim(), 16).ok()).unwrap_or(0);
    coming & TAKEN.load(Ordering::Acquire) != 0
}

/// Whether the shell gets a signal that is sent to the process, later than the system would. @param signal: its number.
pub(crate) fn takes(signal: i32) -> bool {
    (1..=64).contains(&signal) && TAKEN.load(Ordering::Acquire) & (1 << (signal - 1)) != 0
}

/// Takes what a session of a shell outlives: an interrupt ends no more than its command, and the others nothing.
pub(crate) fn begin_session() {
    [libc::SIGINT, libc::SIGTERM, libc::SIGQUIT].into_iter().for_each(take);
}

/// Whether the programs that this process started end with it.
static ENDS_PROGRAMS: AtomicBool = AtomicBool::new(false);

/// Has what ends this process end the programs it started first: a server's are in process groups of their own, which a signal to the server does not reach.
pub(crate) fn end_programs_first() {
    ENDS_PROGRAMS.store(true, Ordering::Release);
    [libc::SIGHUP, libc::SIGINT, libc::SIGTERM, libc::SIGQUIT].into_iter().filter(|&signal| !is_ignored(signal)).for_each(take);
}

/// Has the shell get a signal from the system. @param signal: its number.
fn take(signal: i32) {
    static STARTING: Mutex<()> = Mutex::new(());
    if NEVER.contains(&signal) {
        return;
    }
    if PIPE.load(Ordering::Acquire) < 0 {
        let _one = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
        if PIPE.load(Ordering::Acquire) < 0 && !listen() {
            return;
        }
    }
    handle(signal);
}

/// Takes a signal from the system. @param signal: its number.
fn handle(signal: i32) {
    let bit = 1_u64 << (signal - 1);
    if TAKEN.load(Ordering::Acquire) & bit != 0 || signal == libc::SIGINT && is_ignored(signal) {
        return;
    }
    // SAFETY: the handler only writes to a pipe.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = note as extern "C" fn(i32, *const libc::siginfo_t) as usize;
        action.sa_flags = libc::SA_RESTART | libc::SA_SIGINFO;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(signal, &action, std::ptr::null_mut());
    }
    TAKEN.fetch_or(bit, Ordering::AcqRel);
}

/// The signals' handler. A `PIPE` that this process sends itself is for the tool that wrote to a pipe that nobody reads, not for the shell. @param signal: the signal's number. @param info: who sent it.
extern "C" fn note(signal: i32, info: *const libc::siginfo_t) {
    // SAFETY: the system gives the handler a valid one, which has a sender for `PIPE`; `getpid` may be called in a handler.
    if signal == libc::SIGPIPE && unsafe { (*info).si_pid() == libc::getpid() } {
        return;
    }
    if signal == libc::SIGINT && crate::foreground::interrupt() {
        return;
    }
    if PIPE.load(Ordering::Acquire) < 0 {
        die_of(signal);
        return;
    }
    WRITTEN.fetch_add(1, Ordering::AcqRel);
    let byte = signal.to_ne_bytes();
    // SAFETY: `write` may be called in a handler, and `errno` is put back.
    unsafe {
        let errno = libc::__errno_location();
        let before = *errno;
        let _ = libc::write(PIPE.load(Ordering::Acquire), byte.as_ptr().cast(), byte.len());
        *errno = before;
    }
}

/// Starts the thread that hands signals to the shell. @returns whether it runs.
fn listen() -> bool {
    let Ok((mut reader, writer)) = std::io::pipe() else { return false };
    let read = move || {
        let mut number = [0; size_of::<i32>()];
        while reader.read_exact(&mut number).is_ok() {
            let signal = i32::from_ne_bytes(number);
            let to = TO.lock().unwrap_or_else(PoisonError::into_inner).upgrade();
            match (to, TrapSignal::try_from(signal)) {
                (Some(to), _) if signal == libc::SIGINT => {
                    if !to.interrupt() {
                        die_of(signal);
                    }
                }
                (Some(to), Ok(signal)) => to.send(signal),
                _ if IGNORED.load(Ordering::Acquire) & 1 << (signal - 1) != 0 => {}
                _ => {
                    if ENDS_PROGRAMS.load(Ordering::Acquire) {
                        crate::psub::end_all();
                    }
                    die_of(signal);
                }
            }
            ARRIVED.fetch_add(1, Ordering::AcqRel);
        }
    };
    let is_started = std::thread::Builder::new().name("lajush-signals".to_owned()).stack_size(128 * 1024).spawn(read).is_ok();
    if is_started {
        PIPE.store(writer.into_raw_fd(), Ordering::Release);
    }
    is_started
}

/// Has `SEGV` or `BUS` end this process when it sends one to itself: Rust's runtime catches the first of each to tell of a stack overflow, and goes on if there was no fault. @param signal: the signal it is about to send.
pub(crate) fn stop_catching(signal: i32) {
    if [libc::SIGSEGV, libc::SIGBUS].contains(&signal) {
        // SAFETY: the default action runs no code of this process.
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
}

/// Ends this process as a signal does that nothing takes. @param signal: its number.
pub(crate) fn die_of(signal: i32) {
    // SAFETY: plain numbers.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::kill(libc::getpid(), signal);
    }
}
