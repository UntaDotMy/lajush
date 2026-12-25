//! What other programs send to a process that runs one shell: `kill -TERM $$` from a program, a signal from the caller. The shell has a `trap` for it, or an `EXIT` trap that comes first.

use std::io::Read;
use std::os::fd::IntoRawFd;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use brush_core::signals::{Signals, Source};
use brush_core::sys::actions::{self, Action};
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
    actions::get(signal) == Some(libc::SIG_IGN)
}

/// Whether this process was started to ignore `SIGPIPE`.
#[cfg(target_os = "linux")]
pub(crate) fn is_pipe_ignored_at_start() -> bool {
    IGNORED_BEFORE_MAIN.load(Ordering::Acquire) != 0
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

/// Has a function called on a signal that C libraries keep for themselves. glibc takes one of them back once a program starts its first thread, so with it one is started here, before there is any other.
/// @param signal: its number. @param work: the function, which may only do what a handler may.
#[cfg(target_os = "linux")]
pub(crate) fn call_on_kept(signal: libc::c_int, work: extern "C" fn(libc::c_int, *const libc::siginfo_t)) {
    #[cfg(target_env = "gnu")]
    {
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| drop(std::thread::spawn(|| ()).join()));
    }
    actions::set(signal, Action::Call(work));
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
/// How long a program's end waits at most for the signals that this process was sent before it. Only one that is known to be under way is waited for: on a busy machine the thread that has it may not run for a while.
const SETTLING: std::time::Duration = std::time::Duration::from_secs(1);
/// How long threads that woke up are waited for at most.
#[cfg(target_os = "linux")]
const WAKING: std::time::Duration = std::time::Duration::from_millis(50);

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

    #[cfg(target_os = "linux")]
    fn program_ended(&self) {
        crate::front::settle();
    }

    /// The shell's thread is the process's first, so the handler has run in it for all that came; the thread that hands signals over may not have had its turn on a busy machine.
    fn settle(&self) {
        arrive();
    }
}

/// Waits until whoever a signal was sent to has got what came so far.
pub(crate) fn arrive() {
    let started = std::time::Instant::now();
    while ARRIVED.load(Ordering::Acquire) != WRITTEN.load(Ordering::Acquire) && started.elapsed() < SETTLING {
        std::thread::sleep(std::time::Duration::from_micros(20));
    }
}

/// Waits until the shell has got what this process was sent so far. A signal to its whole group ends a program, which the shell may see before a thread has taken the shell's own. Two looks in a row have to find nothing under way: between the system's list and the handler there is a moment in which a signal is in neither.
fn settle() {
    let started = std::time::Instant::now();
    #[cfg(target_os = "linux")]
    while is_first_awake() && started.elapsed() < WAKING {
        std::thread::sleep(std::time::Duration::from_micros(50));
    }
    let mut quiet = 0;
    while quiet < 2 && started.elapsed() < SETTLING {
        let is_under_way = is_coming() || is_in_hand() || ARRIVED.load(Ordering::Acquire) != WRITTEN.load(Ordering::Acquire);
        quiet = if is_under_way { 0 } else { quiet + 1 };
        if quiet < 2 {
            std::thread::sleep(std::time::Duration::from_micros(50));
        }
    }
}

/// The same after this process was stopped and has been told to go on: the threads all wake up then, and one that takes a signal is awake until it has handed it over.
#[cfg(target_os = "linux")]
pub(crate) fn go_on() {
    let started = std::time::Instant::now();
    while is_another_awake() && started.elapsed() < WAKING {
        std::thread::sleep(std::time::Duration::from_micros(50));
    }
    settle();
}

/// Whether another thread of this process is running, or could.
#[cfg(target_os = "linux")]
fn is_another_awake() -> bool {
    // SAFETY: takes nothing.
    let own = unsafe { libc::gettid() }.to_string();
    let Ok(threads) = std::fs::read_dir("/proc/self/task") else { return false };
    threads.flatten().filter(|thread| thread.file_name() != *own).any(|thread| {
        let line = std::fs::read_to_string(thread.path().join("stat")).unwrap_or_default();
        line.rsplit_once(") ").is_some_and(|(_, after)| after.starts_with('R'))
    })
}

/// Whether the first thread of this process, to which the system gives a signal if it can, is running or could, and is not the one that asks. It may have been put aside with a signal in hand that nothing tells of yet.
#[cfg(target_os = "linux")]
fn is_first_awake() -> bool {
    // SAFETY: neither takes anything.
    let (own, first) = unsafe { (libc::gettid(), libc::getpid()) };
    let line = std::fs::read_to_string(format!("/proc/self/task/{first}/stat")).unwrap_or_default();
    own != first && line.rsplit_once(") ").is_some_and(|(_, after)| after.starts_with('R'))
}

/// Whether the system has a signal for this process that no thread has taken yet.
fn is_coming() -> bool {
    signals_of(std::path::Path::new("/proc/self/status"), "ShdPnd:") & TAKEN.load(Ordering::Acquire) != 0
}

/// Whether a thread of this process is about to hand a signal over: the system holds one back from a thread that is in its handler. It may have been put aside for others right then. A thread that holds back more than such signals never takes one: see [`leave_to_first`].
fn is_in_hand() -> bool {
    let threads = std::fs::read_dir("/proc/self/task").into_iter().flatten().flatten();
    threads.into_iter().any(|thread| {
        let held = signals_of(&thread.path().join("status"), "SigBlk:");
        held & TAKEN.load(Ordering::Acquire) != 0 && held & (1 << (libc::SIGIO - 1)) == 0
    })
}

/// A set of signals, one bit each. @param file: what the system says of a process or a thread. @param name: the set's name there.
fn signals_of(file: &std::path::Path, name: &str) -> u64 {
    let status = std::fs::read_to_string(file).unwrap_or_default();
    status.lines().find_map(|line| u64::from_str_radix(line.strip_prefix(name)?.trim(), 16).ok()).unwrap_or(0)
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
    if NEVER.contains(&signal) {
        return;
    }
    if has_listener() {
        handle(signal);
    }
}

/// Whether there is a thread that sees to signals; starts it if not.
fn has_listener() -> bool {
    static STARTING: Mutex<()> = Mutex::new(());
    if PIPE.load(Ordering::Acquire) >= 0 {
        return true;
    }
    let _one = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
    PIPE.load(Ordering::Acquire) >= 0 || listen()
}

/// Takes a signal from the system. @param signal: its number.
fn handle(signal: i32) {
    let bit = 1_u64 << (signal - 1);
    if TAKEN.load(Ordering::Acquire) & bit != 0 || signal == libc::SIGINT && is_ignored(signal) {
        return;
    }
    actions::set(signal, Action::Call(note));
    TAKEN.fetch_or(bit, Ordering::AcqRel);
}

/// The signals' handler. A `PIPE` that this process sends itself is for the tool that wrote to a pipe that nobody reads, not for the shell. @param signal: the signal's number. @param info: who sent it.
extern "C" fn note(signal: i32, info: *const libc::siginfo_t) {
    // SAFETY: the system gives the handler a valid one, which has a sender for `PIPE`; `getpid` may be called in a handler.
    if signal == libc::SIGPIPE && unsafe { (*info).si_pid() == libc::getpid() } {
        return;
    }
    #[cfg(target_os = "linux")]
    if !crate::front::is_new(signal, info) {
        return;
    }
    if signal == libc::SIGINT && crate::foreground::interrupt() {
        return;
    }
    if PIPE.load(Ordering::Acquire) < 0 {
        die_of(signal);
        return;
    }
    write(signal);
}

/// What the handler tells the thread that sees to signals: the signal, and the process that stands for whom it was sent to, or 0 for this one.
pub(crate) type Word = [i32; 2];

/// Hands a signal to the thread that sees to them. @param signal: its number.
fn write(signal: i32) {
    write_for(0, signal);
}

/// The same for a part of this process. @param whose: the process that stands for that. @param signal: its number.
pub(crate) fn write_for(whose: i32, signal: i32) {
    WRITTEN.fetch_add(1, Ordering::AcqRel);
    let word: Word = [signal, whose];
    // SAFETY: `write` may be called in a handler, and `errno` is put back.
    unsafe {
        let errno = libc::__errno_location();
        let before = *errno;
        let _ = libc::write(PIPE.load(Ordering::Acquire), word.as_ptr().cast(), size_of::<Word>());
        *errno = before;
    }
}

/// Where whoever stands for a part of this process writes the signals that it gets, each as a [`Word`], and what it counts them in; nothing if there is no thread to see to them.
#[cfg(target_os = "linux")]
pub(crate) fn way_in() -> Option<(i32, &'static AtomicU32)> {
    has_listener().then(|| (PIPE.load(Ordering::Acquire), &WRITTEN))
}

/// Has the shell end as `KILL` ends it, while its work goes on. It may be called in a handler. @returns whether there is a thread to see to it.
#[cfg(target_os = "linux")]
pub(crate) fn pass_kill() -> bool {
    let is_there = PIPE.load(Ordering::Acquire) >= 0;
    if is_there {
        write(libc::SIGKILL);
    }
    is_there
}

/// Takes the signals that would end the shell and what runs beside it in the process, but those that it ignores.
#[cfg(target_os = "linux")]
pub(crate) fn take_ending() {
    ENDING.into_iter().filter(|&signal| !is_ignored(signal)).for_each(take);
}

/// Leaves what this process is sent to its first thread, which is the shell's: a handler has run in that one before the shell goes on. Called by any other thread as it starts. What a thread's own work sends to it, and the end of a child, still comes to it.
pub(crate) fn leave_to_first() {
    /// The signals of the calling thread's own faults and writes, and the one for a child.
    const OWN: [i32; 8] =
        [libc::SIGCHLD, libc::SIGPIPE, libc::SIGXFSZ, libc::SIGSEGV, libc::SIGBUS, libc::SIGFPE, libc::SIGILL, libc::SIGTRAP];
    // SAFETY: a set of its own, which the calls fill and read.
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&raw mut set);
        for signal in (1..32).filter(|signal| !OWN.contains(signal)) {
            libc::sigaddset(&raw mut set, signal);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &raw const set, std::ptr::null_mut());
    }
}

/// Starts the thread that hands signals to the shell. @returns whether it runs.
fn listen() -> bool {
    let Ok((mut reader, writer)) = std::io::pipe() else { return false };
    let read = move || {
        leave_to_first();
        let mut word = [[0; size_of::<i32>()]; 2];
        while reader.read_exact(word.as_flattened_mut()).is_ok() {
            let [signal, whose] = word.map(i32::from_ne_bytes);
            #[cfg(not(target_os = "linux"))]
            let _ = whose;
            #[cfg(target_os = "linux")]
            if whose != 0 || crate::front::has_left() {
                crate::background::signal_by_system(whose, signal);
                ARRIVED.fetch_add(1, Ordering::AcqRel);
                continue;
            }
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
        actions::set(signal, Action::Default);
    }
}

/// Ends this process as a signal does that nothing takes. @param signal: its number.
pub(crate) fn die_of(signal: i32) {
    actions::set(signal, Action::Default);
    // SAFETY: plain numbers.
    unsafe { libc::kill(libc::getpid(), signal) };
}
