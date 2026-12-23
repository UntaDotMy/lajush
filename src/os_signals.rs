//! What other programs send to a process that runs one shell: `kill -TERM $$` from a program, a signal from the caller. The shell has a `trap` for it, or an `EXIT` trap that comes first.

use std::io::Read;
use std::os::fd::IntoRawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use brush_core::signals::Signals;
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
/// The signals taken from the system so far, one bit each.
static TAKEN: AtomicU64 = AtomicU64::new(0);
/// Where the handler writes a signal's number.
static PIPE: AtomicI32 = AtomicI32::new(-1);

/// Passes signals on to a shell from now on: each it sets a `trap` for, and with an `EXIT` trap each that would end it. @param signals: the shell's.
pub(crate) fn pass_on(signals: &Arc<Signals>) {
    *TO.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(signals);
    signals.watch(|signal| match signal {
        TrapSignal::Exit => ENDING.into_iter().for_each(take),
        TrapSignal::Signal(signal) => take(signal as i32),
        _ => {}
    });
}

/// Whether the shell gets a signal that is sent to the process, later than the system would. @param signal: its number.
pub(crate) fn takes(signal: i32) -> bool {
    (1..64).contains(&signal) && TAKEN.load(Ordering::Acquire) & (1 << signal) != 0
}

/// Whether the programs that this process started end with it.
static ENDS_PROGRAMS: AtomicBool = AtomicBool::new(false);

/// Has what ends this process end the programs it started first: a server's are in process groups of their own, which a signal to the server does not reach.
pub(crate) fn end_programs_first() {
    ENDS_PROGRAMS.store(true, Ordering::Release);
    [libc::SIGHUP, libc::SIGINT, libc::SIGTERM, libc::SIGQUIT].into_iter().filter(|&signal| !is_ignored(signal)).for_each(take);
}

/// Takes a signal from the system. @param signal: its number.
fn take(signal: i32) {
    static STARTING: Mutex<()> = Mutex::new(());
    let bit = 1_u64 << signal;
    if NEVER.contains(&signal) || TAKEN.load(Ordering::Acquire) & bit != 0 {
        return;
    }
    let _one = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
    if PIPE.load(Ordering::Acquire) < 0 && !listen() {
        return;
    }
    // SAFETY: the handler only writes to a pipe.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = note as extern "C" fn(i32) as usize;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(signal, &action, std::ptr::null_mut());
    }
    TAKEN.fetch_or(bit, Ordering::AcqRel);
}

/// The signals' handler. @param signal: the signal's number.
extern "C" fn note(signal: i32) {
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
                (Some(to), Ok(signal)) => to.send(signal),
                _ => {
                    if ENDS_PROGRAMS.load(Ordering::Acquire) {
                        crate::psub::end_all();
                    }
                    die_of(signal);
                }
            }
        }
    };
    let is_started = std::thread::Builder::new().name("lajush-signals".to_owned()).stack_size(128 * 1024).spawn(read).is_ok();
    if is_started {
        PIPE.store(writer.into_raw_fd(), Ordering::Release);
    }
    is_started
}

/// Ends this process as a signal does that nothing takes. @param signal: its number.
pub(crate) fn die_of(signal: i32) {
    // SAFETY: plain numbers.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::kill(libc::getpid(), signal);
    }
}
