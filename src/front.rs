//! The process that a shell was started as, where the shell may leave a list in the background that runs in it: `(sleep 5; echo done) &`. bash makes such a list a process of its own, which goes on after the shell; here it is part of the shell's process, which therefore has to go on too, while whoever started the shell waits for its end. So the shell gets a new process, before anything else is there, and the first one stands in front of it: it passes signals on, stops as the shell does, and ends as and when the shell does, whatever work is left. See `docs/engine.md`.
//! The two share their memory, as a program and one that it starts do for a moment, for a copy would take several times as long. So the front has a stack of its own, and asks nothing but the system ([`plain`]).

mod plain;
pub(crate) mod server;

use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use brush_core::signals::Signals;

/// The signal by which the system tells the shell that the front is gone, which nothing but `KILL` ends before the shell. No script can trap or send it: C libraries keep it for themselves.
const FRONT_GONE: libc::c_int = 33;
/// Signals that a terminal sends to all of its foreground group, and so to the shell too.
const OF_TERMINAL: [libc::c_int; 6] = [libc::SIGINT, libc::SIGQUIT, libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU, libc::SIGWINCH];
/// How long the two signals may be apart that the front and the shell get where their group is sent one.
const TOGETHER: u64 = 20_000_000;

/// The front, for the shell.
static FRONT: AtomicI32 = AtomicI32::new(0);
/// Where the shell says how it ended.
static WORD: OnceLock<OwnedFd> = OnceLock::new();
/// Set once the shell has ended and only work is left.
static LEFT: OnceLock<()> = OnceLock::new();

/// Whether the front has a signal in hand: it sets this before it takes one from the system, and clears it once the shell has it.
static HAS_SIGNAL: AtomicBool = AtomicBool::new(false);

/// Waits until the front has passed on what it was sent so far. The system's list is looked at first: a signal that is no longer in it is in the front's hand, or the shell has it. A child's end is for the front alone.
pub(crate) fn settle() {
    use std::os::unix::fs::FileExt;
    /// How long that may take at most.
    const LONGEST: std::time::Duration = std::time::Duration::from_secs(1);
    static STATUS: OnceLock<Option<File>> = OnceLock::new();
    let front = FRONT.load(Ordering::Acquire);
    if front == 0 || has_left() {
        return;
    }
    let Some(status) = STATUS.get_or_init(|| File::open(format!("/proc/{front}/status")).ok()) else { return };
    let started = std::time::Instant::now();
    let mut text = [0; 4096];
    loop {
        let len = status.read_at(&mut text, 0).unwrap_or(0);
        let is_coming = memchr::memmem::find(&text[..len], b"\nShdPnd:\t").is_some_and(|at| {
            let set = text[at + 9..len].split(|&byte| byte == b'\n').next().unwrap_or_default();
            let set = std::str::from_utf8(set).ok().and_then(|set| u64::from_str_radix(set, 16).ok()).unwrap_or(0);
            set & !(1 << (libc::SIGCHLD - 1)) != 0
        });
        if !is_coming && !HAS_SIGNAL.load(Ordering::Acquire) || started.elapsed() > LONGEST {
            break;
        }
        std::thread::sleep(std::time::Duration::from_micros(20));
    }
    // SAFETY: takes nothing. A signal that was sent to this process comes at the latest when a call to the system returns.
    unsafe { libc::getppid() };
}

/// Whether this is a shell that has a front.
pub(crate) fn is_behind() -> bool {
    FRONT.load(Ordering::Acquire) != 0
}

/// Whether a program may leave something in the background that runs in the shell's process: it has a `&` of its own, or runs what cannot be seen here. One that does not after all only has the front for nothing. @param text: the program.
pub(crate) fn may_leave_work(text: &[u8]) -> bool {
    // @param at: where a `&` is. @returns whether it is part of no other word: `&&`, `>&`, `&>`, `|&`, `;&` or `\&`.
    let is_alone = |at: usize| {
        let before = at.checked_sub(1).map(|before| text[before]);
        !matches!(before, Some(b'&' | b'>' | b'<' | b'|' | b';' | b'\\')) && !matches!(text.get(at + 1), Some(b'&' | b'>'))
    };
    memchr::memchr_iter(b'&', text).any(is_alone)
        || ["eval", "coproc", "source", "."].iter().any(|word| {
            let mut found = memchr::memmem::find_iter(text, word);
            found.any(|at| matches!(text.get(at + word.len()), Some(b' ' | b'\t')) && begins_command(&text[..at]))
        })
}

/// Whether a command begins behind some text of a program. @param before: the text.
fn begins_command(before: &[u8]) -> bool {
    /// Words that a command follows.
    const LEADING: [&[u8]; 12] = [b"then", b"do", b"else", b"elif", b"if", b"while", b"until", b"!", b"time", b"command", b"builtin", b"{"];
    let text = before.trim_ascii_end();
    let Some(&last) = text.last() else { return true };
    if before[text.len()..].contains(&b'\n') || b";&|(`".contains(&last) {
        return true;
    }
    let word = text.rsplit(u8::is_ascii_whitespace).next().unwrap_or_default();
    text.len() < before.len() && (LEADING.contains(&word) || word.contains(&b'='))
}

/// Whether the environment holds a program that may leave such work: a function, or the file that a shell reads first.
fn environment_may() -> bool {
    use std::os::unix::ffi::OsStrExt;
    std::env::vars_os().any(|(name, value)| {
        let name = name.as_bytes();
        name == b"BASH_ENV" || name.starts_with(b"BASH_FUNC_") && may_leave_work(value.as_bytes())
    })
}

/// What a shell is to run.
pub(crate) enum Program<'a> {
    Text(&'a str),
    File(&'a Path),
    Input,
}

impl Program<'_> {
    /// Whether it may leave work behind. What can be read once only may, as may a file that is not there: the shell looks for it elsewhere.
    fn may(&self) -> bool {
        match self {
            Self::Text(text) => may_leave_work(text.as_bytes()),
            Self::File(path) => match std::fs::metadata(path) {
                Ok(facts) if facts.is_file() => std::fs::read(path).is_ok_and(|text| may_leave_work(&text)),
                _ => true,
            },
            Self::Input => rest_of_input().is_none_or(|text| may_leave_work(&text)),
        }
    }
}

/// What is left to read of standard input, which stays where it is; none where that cannot be.
fn rest_of_input() -> Option<Vec<u8>> {
    use std::os::unix::fs::FileExt;
    // SAFETY: a descriptor of its own, or none.
    let copy = unsafe { libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 3) };
    // SAFETY: a new descriptor that nothing else has.
    let file = (copy != -1).then(|| File::from(unsafe { OwnedFd::from_raw_fd(copy) }))?;
    let facts = file.metadata().ok().filter(std::fs::Metadata::is_file)?;
    // SAFETY: plain numbers.
    let at = u64::try_from(unsafe { libc::lseek(0, 0, libc::SEEK_CUR) }).ok()?;
    let mut text = vec![0; usize::try_from(facts.len().saturating_sub(at)).ok()?];
    file.read_exact_at(&mut text, at).is_ok().then_some(text)
}

/// Goes on in a new process, with this one in front, if the program may leave work behind. The calling thread is the only one of the process.
/// @param program: what the shell runs. @param reads_more: whether it reads files of its own first.
pub(crate) fn stand(program: &Program<'_>, reads_more: bool) {
    if !(reads_more || program.may() || environment_may()) {
        return;
    }
    let Ok((heard, said)) = std::io::pipe() else { return };
    // SAFETY: neither takes anything.
    let (me, parent) = unsafe { (libc::getpid(), libc::getppid()) };
    let before = crate::plain::hold_all();
    // SAFETY: a stack of zeros is a valid one, and it is there for the call.
    let stack = unsafe {
        let mut stack = std::mem::zeroed::<libc::stack_t>();
        libc::sigaltstack(std::ptr::null(), &raw mut stack);
        stack
    };
    let dies_of_pipe = !crate::os_signals::ignored_at_start().contains(&libc::SIGPIPE);
    // SAFETY: this is the only thread, no signal can come, and the front uses nothing of the shell's but this descriptor, which it has a copy of.
    let is_shell = unsafe { plain::split(heard.as_raw_fd(), dies_of_pipe) };
    // SAFETY: what was there before, for the system forgets it in a new process that shares memory.
    unsafe { libc::sigaltstack(&raw const stack, std::ptr::null_mut()) };
    if is_shell {
        drop(heard);
        brush_core::sys::terminal::has_parent(parent);
        FRONT.store(me, Ordering::Release);
        let _ = WORD.set(said.into());
        crate::os_signals::call_on_kept(FRONT_GONE, front_gone);
        // SAFETY: plain numbers.
        unsafe {
            libc::prctl(libc::PR_SET_PDEATHSIG, FRONT_GONE);
            if libc::getppid() != me {
                libc::kill(libc::getpid(), libc::SIGKILL);
            }
        }
    }
    crate::plain::let_come(before);
}

/// Ends the shell as `KILL` does: that is what ended the front. Work that the shell has goes on. @param _signal: [`FRONT_GONE`]. @param _info: who sent it.
extern "C" fn front_gone(_signal: libc::c_int, _info: *const libc::siginfo_t) {
    if LEFT.get().is_none() && !crate::os_signals::pass_kill() {
        // SAFETY: plain numbers; it may be called in a handler.
        unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
    }
}

/// Gives the shell standard streams of its own, so that they are closed with it, whatever is left of the process. @param files: its files.
pub(crate) fn give_streams(files: &mut brush_core::openfiles::OpenFiles) {
    for fd in 0..=2 {
        // SAFETY: a new descriptor, or none.
        let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10) };
        if copy != -1 {
            // SAFETY: nothing else has it.
            files.set_fd(fd, File::from(unsafe { OwnedFd::from_raw_fd(copy) }).into());
        }
    }
}

/// Has the shell take what would end it from now on, since work of its own begins that goes on after it. Only a shell that has a front needs that.
pub(crate) fn work_begins() {
    static HAS_BEGUN: AtomicBool = AtomicBool::new(false);
    if is_behind() && !HAS_BEGUN.swap(true, Ordering::AcqRel) {
        crate::os_signals::take_ending();
    }
}

/// When each signal last came: to this process itself, and from the front.
static CAME: [[AtomicU64; 65]; 2] = [const { [const { AtomicU64::new(0) }; 65] }; 2];

/// Whether a signal is news to the shell. One that somebody sends to the group comes twice: to this process, and by way of the front. It may be called in a handler. @param signal: its number. @param info: who sent it.
pub(crate) fn is_new(signal: libc::c_int, info: *const libc::siginfo_t) -> bool {
    let front = FRONT.load(Ordering::Acquire);
    let Some(place) = usize::try_from(signal).ok().filter(|&place| place < CAME[0].len()) else { return true };
    // SAFETY: the system gives the handler a valid one; a queued signal has a sender.
    let is_fronts = unsafe { front != 0 && (*info).si_code == libc::SI_QUEUE && (*info).si_pid() == front };
    let now = now();
    let other = CAME[usize::from(!is_fronts)][place].swap(0, Ordering::AcqRel);
    let is_second = other != 0 && now.saturating_sub(other) <= TOGETHER;
    if !is_second {
        CAME[usize::from(is_fronts)][place].store(now, Ordering::Release);
    }
    !is_second
}

/// Whether this process itself was sent a signal just now, and so all of its group. @param signal: its number.
pub(crate) fn is_for_group(signal: libc::c_int) -> bool {
    let came = usize::try_from(signal).ok().and_then(|place| CAME[0].get(place)).map_or(0, |came| came.load(Ordering::Acquire));
    came != 0 && now().saturating_sub(came) <= TOGETHER
}

/// The time since the machine started, in nanoseconds.
fn now() -> u64 {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: the place is there, and it may be called in a handler.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut time) };
    u64::try_from(time.tv_sec).unwrap_or(0) * 1_000_000_000 + u64::try_from(time.tv_nsec).unwrap_or(0)
}

/// Whether the shell has ended, and only its work is left.
pub(crate) fn has_left() -> bool {
    LEFT.get().is_some()
}

/// The group that a script means by the number of its shell: that of the front, which whoever started it made a group's first. @param id: a process, or a group as a negative number.
pub(crate) fn meant(id: i64) -> i64 {
    let front = FRONT.load(Ordering::Acquire);
    // SAFETY: neither takes anything.
    let (me, group) = unsafe { (libc::getpid(), libc::getpgrp()) };
    if front != 0 && id == -i64::from(me) && group == front { -i64::from(front) } else { id }
}

/// Tells the front how the shell ended, lets go of what was the shell's, and stays until no work is left that runs in this process. @param signals: the shell's. @param status: its status.
pub(crate) async fn leave(signals: &Arc<Signals>, status: u8) -> ! {
    use std::io::Write;
    let signal = signals.ended_by().and_then(|signal| i32::try_from(signal).ok());
    let _ = std::io::stdout().flush();
    let _ = LEFT.set(());
    if let Ok(null) = File::options().read(true).write(true).open("/dev/null") {
        for fd in 0..=2 {
            // SAFETY: plain numbers.
            unsafe { libc::dup2(null.as_raw_fd(), fd) };
        }
    }
    let how = signal.unwrap_or(libc::c_int::from(status) << 8).to_ne_bytes();
    if let Some(word) = WORD.get() {
        let word: RawFd = word.as_raw_fd();
        // SAFETY: plain numbers, and as many bytes as are said to be there.
        unsafe {
            libc::prctl(libc::PR_SET_PDEATHSIG, 0);
            libc::write(word, how.as_ptr().cast(), how.len());
            libc::close(word);
        }
    }
    crate::background::until_outside().await;
    crate::ending::end_now(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_that_may_leave_work_are_known() {
        for text in [
            "(sleep 1; echo x) &",
            "sleep 1 &",
            "a & b",
            "f& wait",
            "eval \"$x\"",
            ". ./lib.sh",
            "if . lib; then x; fi",
            "cd x && . lib",
            "A=1 . lib",
            "{ source lib; }",
            "x\n  source lib",
            "coproc cat",
            "$(eval x)",
            "a &>/dev/null &",
        ] {
            assert!(may_leave_work(text.as_bytes()), "{text}");
        }
        for text in [
            "echo hello",
            "a && b || c",
            "make 2>&1 | tail",
            "a &> log",
            "a |& b",
            "a >&2",
            "find . -name x",
            "cp a . && ls",
            "cat source file",
            "sed 's/x/\\&/'",
            "case x in x) a ;& y) b ;; esac",
            "echo done. now",
            "evaluate x",
            "",
        ] {
            assert!(!may_leave_work(text.as_bytes()), "{text}");
        }
    }
}
