//! `lajush run` on Linux: the shell runs in a copy of this process, which the system makes in a fraction of the time that a program takes to start, and this one passes its output on, sees to the time limit and ends whatever is left. Both have one thread until the shell waits for something.
//! The shell leads a session of its own. Whatever loses its parent comes to this process, so everything the command started is below it and ends before it does. If this process is killed, the system tells the shell, which ends its session. For the last program of a command the shell only waits, and has given back its memory by then ([`guard::stand_by`]); one that `exec` starts takes the shell's place, and leaves the session to a [`guard`]; a command that is only a program needs no shell ([`started`]).

mod batch;
mod guard;
mod place;
mod started;

use std::ffi::CString;
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::ExitStatusExt;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use brush_core::endings::{EndedJob, Ending};
use brush_core::openfiles::{OpenFile, OpenFiles};
use brush_core::sys::actions::{self, Action};

use crate::calm::Calm;
use crate::config::{CallTimeout, Config};
use crate::direct::Direct;
use crate::pipe_reader::available;
use crate::session::{Status, Stream, death_status_at};

/// What this program is called with to end the session it is in (see [`parent_gone`]).
pub const END_SESSION: &str = "end-session";

/// What this program is called with to end a run that is held up past its time (see [`out_of_time`]). The children that are not the run's follow.
pub const END_CHILDREN: &str = "end-children";

/// What this program is called with to end what a killed server left. How that ended follows.
pub const END_LEFT: &str = "end-left";

/// The signal by which the system tells the shell that the process it runs for is gone. No script can trap or send it: C libraries keep it for themselves, to cancel threads, which nothing here does.
const PARENT_GONE: libc::c_int = 33;

/// The streams of a command, in the order of its pipes.
const STREAMS: [Stream; 2] = [Stream::Stdout, Stream::Stderr];

/// How much of a pipe is read at once, and how much until a command has written as much.
const CHUNK: usize = 64 * 1024;
const FIRST_CHUNK: usize = 4 * 1024;

/// How long a command is taken for a short one, whose beginning and end stay on one processor ([`place`]).
const SHORT: Duration = Duration::from_millis(3);

/// How long this process stays awake for something that is about to happen: to be put to sleep and woken takes longer than most of that.
const SOON: Duration = Duration::from_micros(150);

/// How long what is left of a command may take to end once it is killed; only a process that the system holds takes any time.
const ENDING: Duration = Duration::from_secs(2);

/// The first wait for that, each next one twice the last.
const FIRST_LOOK: Duration = Duration::from_micros(100);

/// How long after its time a run ends whatever this process is at. It sees to the time itself, unless it is held up in writing to a pipe that nobody reads.
const GRACE: Duration = Duration::from_millis(500);

/// The status of a run whose time was up.
const OUT_OF_TIME: i32 = 124;

/// The children this process had before the run, as [`END_CHILDREN`] takes them.
static OTHERS: OnceLock<CString> = OnceLock::new();

/// In a copy: where it says how the command goes, and the process that it runs for.
static WORD: OnceLock<PipeWriter> = OnceLock::new();
static PARENT: AtomicI32 = AtomicI32::new(0);

/// What a copy says of its command.
#[derive(Debug, PartialEq, Eq)]
enum Word {
    /// It is over, with this status, and whether the shell ends at once or has work left.
    Over { exit: u8, is_leaving: bool },
    /// The end of the program that this command runs is that of the command. If there is a [`guard`], which is that process, the program takes the shell's place; else the shell waits for it.
    Program { guard: libc::pid_t, command: String },
    /// The shell has waited for that program, which ended like this, as the system says it.
    Ended { how: i32 },
    /// The command is over, and what it left below the shell does nothing for now ([`Calm`]).
    Calm,
}

impl Word {
    /// What [`Word::Ended`] begins with.
    const ENDED: u8 = 2;

    /// What [`Word::Calm`] is.
    const CALM: u8 = 3;

    /// Tells it to the process that the copy runs for.
    fn say(&self) -> io::Result<()> {
        let mut bytes = Vec::new();
        match self {
            Self::Over { exit, is_leaving } => bytes.extend([0, *exit, u8::from(*is_leaving)]),
            Self::Program { guard, command } => {
                let len = u32::try_from(command.len()).map_err(io::Error::other)?;
                bytes.push(1);
                bytes.extend(guard.to_le_bytes());
                bytes.extend(len.to_le_bytes());
                bytes.extend(command.as_bytes());
            }
            Self::Ended { how } => {
                bytes.push(Self::ENDED);
                bytes.extend(how.to_le_bytes());
            }
            Self::Calm => bytes.push(Self::CALM),
        }
        WORD.get().ok_or(io::ErrorKind::NotConnected)?.write_all(&bytes)
    }

    /// The first word of what was heard, which is taken away; nothing as long as that is not whole. @param heard: all of it.
    fn take(heard: &mut Vec<u8>) -> Option<Self> {
        let (word, len) = match heard.as_slice() {
            [0, exit, is_leaving, ..] => (Self::Over { exit: *exit, is_leaving: *is_leaving != 0 }, 3),
            [1, rest @ ..] => {
                let (guard, rest) = rest.split_first_chunk()?;
                let (len, rest) = rest.split_first_chunk()?;
                let len = usize::try_from(u32::from_le_bytes(*len)).ok()?;
                let command = String::from_utf8_lossy(rest.get(..len)?).into_owned();
                (Self::Program { guard: libc::pid_t::from_le_bytes(*guard), command }, 9 + len)
            }
            [Self::ENDED, rest @ ..] => (Self::Ended { how: i32::from_le_bytes(*rest.first_chunk()?) }, 5),
            [Self::CALM, ..] => (Self::Calm, 1),
            _ => return None,
        };
        heard.drain(..len);
        Some(word)
    }
}

/// A command to run.
pub(crate) struct Task<'a> {
    pub(crate) command: &'a str,
    /// Where, or here.
    pub(crate) cwd: Option<&'a str>,
    /// Whether it gets this process's standard input, or nothing.
    pub(crate) has_input: bool,
}

/// What this process has to know of itself to run commands in copies of it.
struct Parent {
    /// Children it had before.
    others: Vec<u32>,
    /// The signals that it does not take while it waits.
    held: libc::sigset_t,
    /// Those that it did not take before, and what it did when a child ended: a copy goes on with that.
    held_before: libc::sigset_t,
    on_child: Action,
}

impl Parent {
    /// Has whatever loses its parent below this process come to it, and the end of a child interrupt a wait of [`Parent::wait`], and nothing else.
    fn new() -> Self {
        /// Does nothing: that it is called is what ends the wait. @param _signal: the signal. @param _info: where it came from.
        extern "C" fn heard(_signal: libc::c_int, _info: *const libc::siginfo_t) {}
        crate::job::set_child_subreaper();
        let on_child = if actions::get(libc::SIGCHLD) == Some(libc::SIG_IGN) { Action::Ignore } else { Action::Default };
        actions::set(libc::SIGCHLD, Action::Call(heard));
        // SAFETY: a set of zeros is a valid one, and all of them are there for the calls.
        let (held, held_before) = unsafe {
            let (mut children, mut before) = (std::mem::zeroed(), std::mem::zeroed());
            libc::sigemptyset(&raw mut children);
            libc::sigaddset(&raw mut children, libc::SIGCHLD);
            libc::sigprocmask(libc::SIG_BLOCK, &raw const children, &raw mut before);
            let mut held = before;
            libc::sigdelset(&raw mut held, libc::SIGCHLD);
            (held, before)
        };
        let others = if has_children() { crate::job::child_pids(std::process::id()) } else { Vec::new() };
        Self { others, held, held_before, on_child }
    }

    /// Has the guard of a command, if there is one, count as no command's. @param forked: the command.
    fn know(&mut self, forked: &Forked) {
        self.others.extend(forked.guard.map(libc::pid_t::cast_unsigned));
    }

    /// Waits until a pipe has something to read or a child is over. Returns whether it was a pipe, or neither in the time given.
    /// @param asked: the pipes, which get the answer. @param most: how long to wait.
    fn wait(&self, asked: &mut [libc::pollfd], most: Duration) -> io::Result<bool> {
        let most = libc::timespec { tv_sec: u32::try_from(most.as_secs()).unwrap_or(u32::MAX).into(), tv_nsec: most.subsec_nanos().into() };
        // SAFETY: as many valid entries are given as there are, and all of it outlives the call.
        let count = unsafe { libc::ppoll(asked.as_mut_ptr(), asked.len() as libc::nfds_t, &raw const most, &raw const self.held) };
        if count >= 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted { Ok(false) } else { Err(error) }
    }

    /// Takes the ends of children that are over, up to one that is asked for by its number later. @param kept: those.
    fn reap(&self, mut kept: impl FnMut(libc::pid_t) -> bool) {
        let next = || over(libc::P_ALL, 0, libc::WNOHANG).and_then(|end| libc::pid_t::try_from(end.pid?).ok());
        while let Some(pid) = next().filter(|&pid| !kept(pid)) {
            // SAFETY: the status is not asked for.
            if unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) } != pid {
                return;
            }
        }
    }
}

/// A command that runs in a copy of this process.
struct Forked {
    shell: libc::pid_t,
    /// Its output and its errors, each until it is closed.
    streams: [Option<PipeReader>; 2],
    /// Where the shell says how the command goes, if there is one, and what of a [`Word`] has come.
    word: Option<PipeReader>,
    heard: Vec<u8>,
    /// The command whose program's end is that of the command, the [`guard`] if there is one, and whether the program has taken the shell's place.
    program: Option<String>,
    guard: Option<libc::pid_t>,
    is_program: bool,
    /// Where the process is that stands for the shell of a command that is only a program.
    room: Option<Box<guard::Room>>,
    /// The status, once the shell has said it.
    exit: Option<u8>,
    /// Whether the shell has said that it ends by itself.
    is_leaving: bool,
    /// Whether nothing is left below the shell that may still write something soon, as it says.
    is_calm: bool,
    start: Instant,
    /// When the command is stopped.
    deadline: Instant,
    /// When to look at it again if nothing is heard.
    until: Instant,
    drain: Duration,
    /// When it has had all the time that it gets to end what it left.
    drained: Instant,
    /// When its pipes were closed while it was not over.
    closed: Option<Instant>,
    calm: Calm,
}

/// How many pipes there are to a command.
const PIPES: usize = 3;

/// What came of asking the pipes.
#[derive(PartialEq, Eq)]
enum News {
    /// Something, or nothing in the time given.
    Some,
    /// The shell is gone and has not said how the command went.
    Gone,
}

impl Forked {
    /// One whose process has started. @param shell: that process. @param streams: where its output and its errors come from. @param timeout: how long it may take. @param drain: how long what it left may take to end.
    fn new(shell: libc::pid_t, streams: [PipeReader; 2], timeout: Duration, drain: Duration) -> Self {
        let start = Instant::now();
        let deadline = start + timeout;
        Self {
            shell,
            streams: streams.map(Some),
            word: None,
            heard: Vec::new(),
            program: None,
            guard: None,
            is_program: false,
            room: None,
            exit: None,
            is_leaving: false,
            is_calm: false,
            start,
            deadline,
            until: deadline,
            drain,
            drained: deadline,
            closed: None,
            calm: Calm::default(),
        }
    }

    /// Starts a command that is only a program. @returns nothing if it takes a shell.
    /// @param task: the command. @param config: the settings it runs under. @param timeout: how long it may take. @param parent: what this process knows of itself.
    fn start_program(task: &Task<'_>, config: &Config, timeout: Duration, parent: &Parent) -> io::Result<Option<Self>> {
        let Some(direct) = Direct::of(task.command).filter(|_| task.cwd.is_none()) else { return Ok(None) };
        let (out, err) = (io::pipe()?, io::pipe()?);
        let null = if task.has_input { None } else { Some(std::fs::File::open("/dev/null")?) };
        let files = [null.as_ref().map_or(-1, AsRawFd::as_raw_fd), out.1.as_raw_fd(), err.1.as_raw_fd()];
        // SAFETY: no preconditions.
        let me = unsafe { libc::getpid() };
        let read = [out.0.as_raw_fd(), err.0.as_raw_fd()];
        let Some(started) = started::begin(&direct, files, read, me, matches!(parent.on_child, Action::Ignore)) else { return Ok(None) };
        crate::startup_trace::mark("program-started");
        let mut forked = Self::new(started.stand_in, [out.0, err.0], timeout, config.drain);
        (forked.program, forked.room) = (Some(direct.text), Some(started.room));
        Ok(Some(forked))
    }

    /// Starts a command. The calling thread is the only one of this process, and holds no lock.
    /// @param task: the command. @param config: the settings it runs under. @param timeout: how long it may take. @param parent: what this process knows of itself. @param others: commands that run already.
    fn start<'a>(
        task: &Task<'_>,
        config: &Config,
        timeout: Duration,
        parent: &Parent,
        others: impl Iterator<Item = &'a Self>,
    ) -> io::Result<Self> {
        if let Some(forked) = Self::start_program(task, config, timeout, parent)? {
            return Ok(forked);
        }
        let (out, err, word) = (io::pipe()?, io::pipe()?, io::pipe()?);
        // SAFETY: no preconditions.
        let me = unsafe { libc::getpid() };
        // SAFETY: this is the only thread, so the copy finds every lock free and all memory whole.
        match unsafe { libc::fork() } {
            -1 => Err(io::Error::last_os_error()),
            0 => {
                drop((out.0, err.0, word.0));
                for pipe in others.flat_map(Self::pipes).flatten() {
                    // SAFETY: a descriptor that only the copy of a command that runs beside this one knows of, which nothing here uses.
                    unsafe { libc::close(pipe.as_raw_fd()) };
                }
                place::leave();
                actions::set(libc::SIGCHLD, parent.on_child);
                // SAFETY: a valid set, and the one before is not asked for.
                unsafe { libc::sigprocmask(libc::SIG_SETMASK, &raw const parent.held_before, std::ptr::null_mut()) };
                run_shell(task, config, me, (out.1, err.1, word.1))
            }
            shell => {
                let mut forked = Self::new(shell, [out.0, err.0], timeout, config.drain);
                forked.word = Some(word.0);
                Ok(forked)
            }
        }
    }

    /// The pipes that something may still come from.
    fn pipes(&self) -> [Option<&PipeReader>; PIPES] {
        let [out, err] = &self.streams;
        let says_more = !self.is_program && (self.exit.is_none() || !self.is_calm);
        [out.as_ref(), err.as_ref(), self.word.as_ref().filter(|_| says_more)]
    }

    /// What to ask the system for this command.
    fn asked(&self) -> [libc::pollfd; PIPES] {
        self.pipes().map(|pipe| libc::pollfd { fd: pipe.map_or(-1, AsRawFd::as_raw_fd), events: libc::POLLIN, revents: 0 })
    }

    /// Whether word of the command's end is about to come, as its pipes were closed a moment ago. @param now: the time.
    fn is_almost_over(&mut self, now: Instant) -> bool {
        self.exit.is_none() && self.streams.iter().all(Option::is_none) && now < *self.closed.get_or_insert(now) + SOON
    }

    /// Takes what the pipes have. @param parent: what this process knows of itself. @param answers: what the system says of the pipes. @param chunk: holds what is read. @param sink: takes the output.
    fn hear(
        &mut self,
        parent: &mut Parent,
        answers: &[libc::pollfd],
        chunk: &mut Vec<u8>,
        sink: &mut dyn FnMut(Stream, &[u8]),
    ) -> io::Result<News> {
        if let Some(word) = self.word.as_mut().filter(|_| answers[2].revents != 0) {
            let mut said = [0; 1 << 10];
            match word.read(&mut said)? {
                0 if self.guard.is_some() => {
                    self.is_program = true;
                    crate::startup_trace::mark("program-started");
                }
                0 if self.exit.is_some() => self.word = None,
                0 => return Ok(News::Gone),
                count => self.heard.extend(&said[..count]),
            }
            while let Some(word) = Word::take(&mut self.heard) {
                match word {
                    Word::Over { exit, is_leaving } => self.is_over(exit, is_leaving),
                    Word::Program { guard: 0, command } => self.program = Some(command),
                    Word::Program { guard, command } => {
                        self.program = Some(command);
                        if self.guard.replace(guard) != Some(guard) {
                            parent.know(self);
                        }
                    }
                    Word::Ended { how } => self.program_is_over(ending(how), chunk, sink),
                    Word::Calm => (self.is_calm, self.until) = (true, self.until.min(Instant::now())),
                }
            }
        }
        for (place, stream) in STREAMS.into_iter().enumerate() {
            if let Some(pipe) = self.streams[place].as_mut().filter(|_| answers[place].revents != 0) {
                match pipe.read(chunk) {
                    Ok(0) | Err(_) => self.streams[place] = None,
                    Ok(count) => {
                        sink(stream, &chunk[..count]);
                        if count == chunk.len() {
                            chunk.resize(CHUNK, 0);
                        }
                    }
                }
            }
        }
        Ok(News::Some)
    }

    /// Notes that the command is over. @param exit: its status. @param is_leaving: whether its shell ends by itself.
    fn is_over(&mut self, exit: u8, is_leaving: bool) {
        (self.exit, self.is_leaving, self.is_calm) = (Some(exit), is_leaving, is_leaving);
        let now = Instant::now();
        self.drained = self.deadline.min(now + self.drain);
        self.until = if is_leaving { self.deadline.min(now + self.calm.pause()) } else { self.drained };
    }

    /// Looks whether a program that has no shell is over: first whether what waits for it is gone, which says before how the program ended. @param parent: what this process knows of itself. @param chunk: holds what is read. @param sink: takes the output.
    fn look_at_program(&mut self, parent: &mut Parent, chunk: &mut [u8], sink: &mut dyn FnMut(Stream, &[u8])) -> News {
        if self.exit.is_some() {
            return News::Some;
        }
        if self.is_program {
            if let Some(end) = over(libc::P_PID, self.shell.cast_unsigned(), libc::WNOHANG) {
                self.program_is_over(end, chunk, sink);
            }
            return News::Some;
        }
        let Some(room) = &self.room else { return News::Some };
        let is_gone = over(libc::P_PID, self.shell.cast_unsigned(), libc::WNOHANG).is_some();
        match room.ended() {
            Some(how) => {
                self.guard = Some(self.shell);
                parent.know(self);
                self.program_is_over(ending(how), chunk, sink);
                News::Some
            }
            None if is_gone => News::Gone,
            None => News::Some,
        }
    }

    /// Notes how the program ended that was the last of the command, and says what a shell says of one that a signal ended. @param end: how. @param chunk: holds what is read. @param sink: takes the output.
    fn program_is_over(&mut self, end: Ending, chunk: &mut [u8], sink: &mut dyn FnMut(Stream, &[u8])) {
        self.is_over(end.status, true);
        crate::startup_trace::mark("program-over");
        if end.signal.is_none_or(|signal| [libc::SIGINT, libc::SIGPIPE].contains(&signal)) {
            return;
        }
        self.catch_up(chunk, sink);
        let command_line = self.program.take().filter(|_| end.signal != Some(libc::SIGTERM)).map(Into::into);
        let job = EndedJob { commands: Vec::new(), ending: end, command_line, folder: None };
        sink(Stream::Stderr, (job.short_text() + "\n").as_bytes());
    }

    /// Ends the [`guard`], if there is one: nothing of the command is left, or this process sees to that. @param parent: what this process knows of itself.
    fn dismiss(&mut self, parent: &mut Parent) {
        if let Some(guard) = self.guard.take() {
            parent.others.retain(|&other| other != guard.cast_unsigned());
            guard::end(guard);
            wait_for(guard);
        }
    }

    /// How the command ended, if it has. Once its shell is done, what it left is waited for as long as it goes on working, but not for ever. @param others: the children of this process that are no command's. @param has_company: whether anything of it still runs that may hold its pipes.
    fn ended(&mut self, others: &[u32], has_company: impl FnOnce(&Self) -> bool) -> Option<Status> {
        let is_closed = self.streams.iter().all(Option::is_none);
        let now = Instant::now();
        match self.exit {
            Some(exit) if is_closed && self.is_leaving => return Some(Status::Done { exit }),
            Some(exit) if is_closed => return Some(Status::Background { exit }),
            Some(exit) if now >= self.until => {
                let mut left = of_command(others, self.shell);
                left.retain(|&pid| pid != self.shell.cast_unsigned());
                let left = crate::job::below(left);
                let is_over = now >= self.drained || self.is_calm && (left.is_empty() || self.calm.look(&left, false));
                if is_over && has_company(self) {
                    return Some(Status::Background { exit });
                }
                if now >= self.deadline {
                    return Some(Status::Timeout);
                }
                self.until = if is_over { self.deadline } else { self.deadline.min(now + self.calm.pause()) };
            }
            _ if now >= self.deadline => return Some(Status::Timeout),
            _ => {}
        }
        None
    }

    /// Passes on what the pipes hold now. @param chunk: holds what is read. @param sink: takes it.
    fn catch_up(&mut self, chunk: &mut [u8], sink: &mut dyn FnMut(Stream, &[u8])) {
        for (pipe, stream) in self.streams.iter_mut().zip(STREAMS) {
            let Some(pipe) = pipe else { continue };
            let mut left = available(pipe);
            while left > 0 {
                let most = left.min(chunk.len());
                match pipe.read(&mut chunk[..most]) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        sink(stream, &chunk[..count]);
                        left -= count;
                    }
                }
            }
        }
    }

    /// Whether anything of the command still runs that may hold its pipes: the shell, or what it left to this process as it ended.
    /// @param parent: what this process knows of itself. @param is_another: whether a child is another command's shell.
    fn has_company(&self, parent: &Parent, is_another: impl Fn(libc::pid_t) -> bool) -> bool {
        if !self.is_leaving {
            return true;
        }
        if self.guard != Some(self.shell) {
            over(libc::P_PID, self.shell.cast_unsigned(), 0);
        }
        parent.reap(|pid| pid == self.shell || is_another(pid));
        left(&parent.others).into_iter().filter_map(|pid| libc::pid_t::try_from(pid).ok()).any(|pid| pid != self.shell && !is_another(pid))
    }
}

impl Drop for Forked {
    /// A process that is still there keeps its room.
    fn drop(&mut self) {
        if let Some(room) = self.room.take_if(|room| room.is_used()) {
            Box::leak(room);
        }
    }
}

pub(crate) use batch::run as run_batch;

/// The one command of `lajush run`.
pub(crate) struct Run {
    parent: Parent,
    forked: Forked,
}

impl Run {
    /// Starts the command. The calling thread is the only one of this process, and holds no lock.
    /// @param task: the command. @param config: the settings it runs under. @param timeout: how long it may take, if not as long as the settings say.
    pub(crate) fn start(task: &Task<'_>, config: &Config, timeout: Option<CallTimeout>) -> io::Result<Self> {
        let mut parent = Parent::new();
        let timeout = timeout.unwrap_or(config.timeout).get();
        place::keep();
        let forked = Forked::start(task, config, timeout, &parent, std::iter::empty()).inspect_err(|_| place::leave())?;
        parent.know(&forked);
        Ok(Self { parent, forked })
    }

    /// Passes on the command's output as it comes, and returns how it ended and when it began.
    /// @param cancel: stops it once set. @param sink: takes each piece of output.
    pub(crate) fn run_raw(&mut self, cancel: Option<&AtomicBool>, sink: &mut dyn FnMut(Stream, &[u8])) -> (Status, Instant) {
        let _ = OTHERS.set(CString::new(listed(&self.parent.others)).unwrap_or_default());
        actions::set(libc::SIGALRM, Action::Call(out_of_time));
        ring_in(self.forked.deadline - self.forked.start + GRACE);
        let status = self.follow(&|| cancel.is_some_and(|cancel| cancel.load(Ordering::Acquire)), sink);
        ring_in(Duration::ZERO);
        (status, self.forked.start)
    }

    /// Passes on the command's output until it ends. @param is_cancelled: whether it is to stop. @param sink: takes its output.
    fn follow(&mut self, is_cancelled: &dyn Fn() -> bool, sink: &mut dyn FnMut(Stream, &[u8])) -> Status {
        let Self { parent, forked } = self;
        let mut chunk = vec![0; FIRST_CHUNK];
        let mut is_short = true;
        loop {
            if is_cancelled() {
                return Status::Cancelled;
            }
            if forked.look_at_program(parent, &mut chunk, sink) == News::Gone {
                forked.catch_up(&mut chunk, sink);
                return death_status_at(Instant::now(), forked.deadline, is_cancelled());
            }
            if let Some(status) = forked.ended(&parent.others, |forked| forked.has_company(parent, |_| false)) {
                if matches!(status, Status::Background { .. }) {
                    forked.catch_up(&mut chunk, sink);
                }
                return status;
            }
            let mut asked = forked.asked();
            let now = Instant::now();
            let mut most = forked.until.saturating_duration_since(now);
            if forked.is_almost_over(now) {
                std::thread::yield_now();
                most = Duration::ZERO;
            } else if is_short {
                is_short = now < forked.start + SHORT;
                if is_short {
                    most = most.min(SHORT);
                } else {
                    place::leave();
                }
            }
            let news = match parent.wait(&mut asked, most) {
                Ok(true) => forked.hear(parent, &asked, &mut chunk, sink),
                Ok(false) => {
                    parent.reap(|pid| pid == forked.shell);
                    Ok(News::Some)
                }
                Err(error) => Err(error),
            };
            if !matches!(news, Ok(News::Some)) {
                forked.catch_up(&mut chunk, sink);
                return death_status_at(Instant::now(), forked.deadline, is_cancelled());
            }
        }
    }

    /// Finishes the output and ends everything that the command left; a command that left something is ended first. Returns the exit status.
    /// @param finish_output: writes what is held of the output, and gives the status.
    pub(crate) fn finish(mut self, finish_output: impl FnOnce() -> u8) -> u8 {
        if self.forked.is_leaving {
            let code = finish_output();
            self.end();
            return code;
        }
        self.end();
        finish_output()
    }

    /// Ends everything that the command left, and returns once it is gone.
    fn end(&mut self) {
        self.forked.dismiss(&mut self.parent);
        crate::startup_trace::mark("guard-over");
        if self.forked.is_leaving {
            wait_for(self.forked.shell);
            crate::startup_trace::mark("copy-over");
            if self.parent.others.is_empty() && !has_children() {
                return;
            }
        }
        end_all(&self.parent.others);
    }
}

/// The children of this process that a command left. @param others: those that are not the command's.
fn left(others: &[u32]) -> Vec<u32> {
    let mut children = crate::job::child_pids(std::process::id());
    children.retain(|pid| !others.contains(pid));
    children
}

/// Waits for the end of a child, which mostly is about to come. @param child: its number.
fn wait_for(child: libc::pid_t) {
    // SAFETY: the status is not asked for.
    // @param options: whether to wait. @returns whether the child still runs.
    let runs = |options| unsafe { libc::waitpid(child, std::ptr::null_mut(), options) == 0 };
    let began = Instant::now();
    while began.elapsed() < SOON {
        if !runs(libc::WNOHANG) {
            return;
        }
        std::thread::yield_now();
    }
    runs(0);
}

/// Ends every process that commands left, and returns once all are gone. @param others: the children of this process that are not the commands'.
fn end_all(others: &[u32]) {
    if !others.is_empty() || has_children() {
        end_below(&|| left(others));
    }
}

/// Ends what is left of one of several commands, and returns once it is gone: its shell, what is below it, and what came to this process from its session.
/// @param others: the children of this process that are no command's. @param shell: the command's shell.
fn end_command(others: &[u32], shell: libc::pid_t) {
    end_below(&|| of_command(others, shell));
}

/// The children of this process that are one of several commands' own: its shell, and what came to this process from its session.
/// @param others: the children of this process that are no command's. @param shell: the command's shell.
fn of_command(others: &[u32], shell: libc::pid_t) -> Vec<u32> {
    let mut children = left(others);
    // SAFETY: a plain number.
    children.retain(|&pid| libc::pid_t::try_from(pid).is_ok_and(|pid| pid == shell || unsafe { libc::getsid(pid) } == shell));
    children
}

/// Ends children of this process and all that is below them, and returns once they are gone. @param roots: finds those children.
fn end_below(roots: &dyn Fn() -> Vec<u32>) {
    let until = Instant::now() + ENDING;
    let mut wait = FIRST_LOOK;
    loop {
        end_tree(roots, until);
        for pid in roots() {
            // SAFETY: the status is not asked for.
            unsafe { libc::waitpid(pid.cast_signed(), std::ptr::null_mut(), libc::WNOHANG) };
        }
        if roots().is_empty() || Instant::now() >= until {
            return;
        }
        std::thread::sleep(wait);
        wait *= 2;
    }
}

/// Kills children of this process and all that is below them, having stopped all of them first, so that none sees another's end and goes on to its next step.
/// @param roots: finds those children. @param until: when to look for no more.
fn end_tree(roots: &dyn Fn() -> Vec<u32>, until: Instant) {
    let mut tree = Vec::new();
    let mut still = 0;
    while still < 2 && Instant::now() < until {
        let before = tree.len();
        let mut parents = roots();
        while let Some(pid) = parents.pop() {
            if !tree.contains(&pid) {
                crate::job::stop_process(pid);
                tree.push(pid);
            }
            parents.extend(crate::job::child_pids(pid));
        }
        still = if tree.len() == before { still + 1 } else { 0 };
    }
    crate::job::kill_processes(&tree);
}

/// @param pids: processes. @returns them as [`END_CHILDREN`] takes them.
fn listed(pids: &[u32]) -> String {
    pids.iter().map(ToString::to_string).collect::<Vec<_>>().join(",")
}

/// Ends what is left of a run whose time is up, and this process with the status for that: what [`out_of_time`] starts it for.
/// @param others: the children of this process that are not the run's, as [`listed`] has them.
pub fn end_children(others: &str) -> ! {
    end_all(&others.split(',').filter_map(|pid| pid.parse().ok()).collect::<Vec<_>>());
    std::process::exit(OUT_OF_TIME)
}

/// Ends what a killed server left, which came to this process, and this process as the server ended: what the server's front starts it for (see [`crate::front`]). @param status: how that was, as the system tells it.
pub fn end_left(status: &str) -> ! {
    end_all(&[]);
    crate::front::server::end_as(status.parse().unwrap_or(1 << 8))
}

/// Has the system call [`out_of_time`] after a while, or not at all. @param after: the while, or nothing.
fn ring_in(after: Duration) {
    let once = libc::itimerval {
        it_interval: libc::timeval { tv_sec: 0, tv_usec: 0 },
        it_value: libc::timeval {
            tv_sec: u32::try_from(after.as_secs()).unwrap_or(u32::MAX).into(),
            tv_usec: after.subsec_micros().into(),
        },
    };
    // SAFETY: the time lives long enough, and the one before is not asked for.
    unsafe { libc::setitimer(libc::ITIMER_REAL, &raw const once, std::ptr::null_mut()) };
}

/// Puts this program in its own place to end the run: nothing that takes a lock may be done from here. What the command started stays below this process.
/// @param _signal: `SIGALRM`. @param _info: who sent it.
extern "C" fn out_of_time(_signal: libc::c_int, _info: *const libc::siginfo_t) {
    let others = OTHERS.get().map_or(c"", CString::as_c_str);
    become_itself(&[c"lajush".as_ptr(), c"--to-lajush-itself".as_ptr(), c"end-children".as_ptr(), others.as_ptr(), std::ptr::null()]);
}

/// Runs this program anew in this process, from a signal's handler. @param args: its name and arguments, with nothing after them.
fn become_itself(args: &[*const libc::c_char]) -> ! {
    let nothing = [std::ptr::null::<u8>()];
    // SAFETY: both calls may be made from a handler, and the lists end as they must.
    unsafe {
        crate::plain::ask(libc::SYS_execve, [c"/proc/self/exe".as_ptr().addr(), args.as_ptr().addr(), nothing.as_ptr().addr()]);
        libc::_exit(1);
    }
}

/// Whether this process has children, running or over.
fn has_children() -> bool {
    // SAFETY: nothing is asked for but whether there are any, and there is a place for the answer.
    unsafe {
        let mut found: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(libc::P_ALL, 0, &raw mut found, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) == 0
    }
}

/// How a child that is over has ended, whose end is left to be taken. @param kind: whether any will do or only one. @param id: that one. @param options: whether to wait for it.
fn over(kind: libc::idtype_t, id: libc::id_t, options: libc::c_int) -> Option<Ending> {
    // SAFETY: there is a place for the answer, which names no process if there is none.
    let (pid, status, code) = unsafe {
        let mut found: libc::siginfo_t = std::mem::zeroed();
        if libc::waitid(kind, id, &raw mut found, options | libc::WEXITED | libc::WNOWAIT) != 0 {
            return None;
        }
        (found.si_pid(), found.si_status(), found.si_code)
    };
    let signal = (code != libc::CLD_EXITED).then_some(status);
    let status = u8::try_from(signal.map_or(status, |signal| 128 + signal)).unwrap_or(u8::MAX);
    (pid != 0).then_some(Ending { pid: Some(pid.into()), status, signal, has_dumped_core: code == libc::CLD_DUMPED })
}

/// How a program ended whose end another process has taken. @param how: that, as the system says it.
fn ending(how: i32) -> Ending {
    let how = std::process::ExitStatus::from_raw(how);
    let status = how.code().or_else(|| how.signal().map(|signal| 128 + signal)).and_then(|status| u8::try_from(status).ok());
    Ending { pid: None, status: status.unwrap_or(u8::MAX), signal: how.signal(), has_dumped_core: how.core_dumped() }
}

/// Runs the command in the copy, says how it went, and ends the copy.
/// @param task: the command. @param config: its settings. @param parent: the process it runs for. @param pipes: for its output, its errors and the word of its end.
fn run_shell(task: &Task<'_>, config: &Config, parent: libc::pid_t, pipes: (PipeWriter, PipeWriter, PipeWriter)) -> ! {
    let (out, err, word) = pipes;
    let _ = WORD.set(word);
    PARENT.store(parent, Ordering::Release);
    crate::job::start_own_session();
    end_with(parent);
    let held = [out.as_raw_fd(), err.as_raw_fd()];
    let spawner = crate::spawner::ShellTaskSpawner::new(config.max_shell_tasks);
    let work = async {
        let exit = execute(task, (out, err), spawner.clone()).await;
        let left = crate::exec_core::background_work(tokio::runtime::Handle::current().metrics().num_alive_tasks(), &spawner);
        let _ = Word::Over { exit, is_leaving: left == 0 }.say();
        if left > 0 {
            std::thread::spawn(say_once_calm);
            std::future::pending::<()>().await;
        }
    };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::driver::run(work)));
    // SAFETY: nothing of this process is to run any more, not what it would do at its end either. That the pipes close first lets the other process go on while the system takes this one down. Processes that stood for parts of it go before it does.
    unsafe {
        for fd in held {
            libc::close(fd);
        }
        crate::stand_in::end_all();
        libc::_exit(0)
    }
}

/// Runs the command in a new shell, and returns its status once the shell is gone.
/// @param task: the command. @param out: for its output. @param err: for its errors. @param spawner: admits its tasks.
async fn execute(task: &Task<'_>, (out, err): (PipeWriter, PipeWriter), spawner: crate::spawner::ShellTaskSpawner) -> u8 {
    let files = crate::bash_cli::inherited_files();
    let (input, told) = match take_streams(task.has_input).and_then(|input| Ok((input, err.try_clone()?))) {
        Ok(both) => both,
        Err(error) => return fail(&err, 1, &format!("cannot set up the command's files: {error}")),
    };
    let mut shell = match crate::engine::new_copy_shell(spawner).await {
        Ok(shell) => shell,
        Err(error) => return fail(&told, 2, &format!("cannot create shell: {error}")),
    };
    if let Some(dir) = task.cwd
        && let Err(error) = shell.set_working_dir(dir)
    {
        return fail(&told, 1, &format!("cannot use {dir} as the working directory: {error}"));
    }
    let streams = [(OpenFiles::STDIN_FD, input), (OpenFiles::STDOUT_FD, out.into()), (OpenFiles::STDERR_FD, err.into())];
    shell.replace_open_files(streams.into_iter().chain(files));
    shell.traps_mut().ignore_for_good(crate::os_signals::ignored_at_start());
    crate::os_signals::pass_on(shell.signals());
    crate::startup_trace::mark("shell-ready");
    let command = crate::winpath::normalize(task.command);
    let exit = match shell.run_dash_c_command(command.as_ref()).await {
        Ok(result) => result.exit_code.into(),
        Err(error) => fail(&told, 2, &error.to_string()),
    };
    if crate::background::is_unused() {
        std::mem::forget(shell);
    } else {
        let signals = Arc::clone(shell.signals());
        drop(shell);
        crate::background::settle(signals.root(), Duration::ZERO).await;
    }
    exit
}

/// Says why a command could not be run, and returns the status that this has.
/// @param err: where to. @param status: the status. @param why: the reason.
fn fail(mut err: &PipeWriter, status: u8, why: &str) -> u8 {
    let _ = err.write_all(format!("lajush: {why}\n").as_bytes());
    status
}

/// Leaves this process's own standard output and errors to the process it runs for, so that no program holds them after the run, and returns the input for the command.
/// @param has_input: whether that is this process's input, or nothing.
fn take_streams(has_input: bool) -> io::Result<OpenFile> {
    let null = std::fs::File::options().read(true).write(true).open("/dev/null")?;
    let kept = if crate::startup_trace::is_enabled() { 1..=1 } else { 1..=2 };
    for fd in kept {
        // SAFETY: plain numbers, of which the first is open.
        if unsafe { libc::dup2(null.as_raw_fd(), fd) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    // SAFETY: a plain number; the answer is looked at.
    let input = if has_input { unsafe { libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 3) } } else { -1 };
    // SAFETY: a new descriptor that nothing else has.
    Ok(if input == -1 { null.into() } else { std::fs::File::from(unsafe { OwnedFd::from_raw_fd(input) }).into() })
}

/// Says so once what the command left below this process does nothing for a while. It has a thread of its own, whose time does not count.
fn say_once_calm() {
    let mut calm = Calm::default();
    loop {
        std::thread::sleep(calm.pause());
        if calm.look(&crate::job::programs(), crate::background::is_any_inside(None)) {
            let _ = Word::Calm.say();
            return;
        }
    }
}

/// Has this process and its session end once its parent does. @param parent: the parent, which may be gone already.
fn end_with(parent: libc::pid_t) {
    crate::os_signals::call_on_kept(PARENT_GONE, parent_gone);
    // SAFETY: plain numbers.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, PARENT_GONE);
        if libc::getppid() != parent {
            libc::_exit(1);
        }
    }
}

/// Has the shell of this copy only wait for the last program of its command, which runs. Returns if the shell has to do that itself: other threads of this process are at work. @param program: the program, a child of this process. @param command: the command that runs it.
pub(crate) fn waits_for(program: libc::pid_t, command: &str) {
    let Some(word) = WORD.get().filter(|_| guard::is_alone()) else { return };
    if (Word::Program { guard: 0, command: command.to_owned() }).say().is_ok() {
        crate::startup_trace::mark("copy-stands-by");
        // SAFETY: nothing has started since it was asked for.
        unsafe { guard::stand_by(program, word.as_raw_fd()) };
    }
}

/// Has a program that `exec` runs take the place of the shell in this copy: says so to the process that the copy runs for, and leaves the end of the session to a [`guard`], as the program would end alone where the shell takes all of it along. @param command: the command that runs the program. @returns whether the program may.
pub(crate) fn gives_way(command: &str) -> bool {
    let Some(guard) = guard::set_up(PARENT.load(Ordering::Acquire)) else { return false };
    let is_said = Word::Program { guard, command: command.to_owned() }.say().is_ok();
    // SAFETY: plain numbers.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, 0) };
    crate::startup_trace::mark("copy-gives-way");
    is_said
}

/// Has the shell see to its session again, as the program could not take its place.
pub(crate) fn stays() {
    end_with(PARENT.load(Ordering::Acquire));
}

/// Ends the session as [`end_session`] does. @param _signal: [`PARENT_GONE`]. @param _info: who sent it.
extern "C" fn parent_gone(_signal: libc::c_int, _info: *const libc::siginfo_t) {
    end_session();
}

/// Puts this program in its own place to end the session this process is in, which cannot be done from here: a thread that was interrupted may hold any lock. Every thread of the shell is over with it, so that none takes a next step.
pub(crate) fn end_session() -> ! {
    become_itself(&[c"lajush".as_ptr(), c"--to-lajush-itself".as_ptr(), c"end-session".as_ptr(), std::ptr::null()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_handler_calls_this_program_as_it_is_to_be_called() {
        let names = [crate::self_exe::TO_ITSELF, END_SESSION, END_CHILDREN, END_LEFT];
        assert_eq!(names, ["--to-lajush-itself", "end-session", "end-children", "end-left"]);
        assert_eq!((listed(&[]), listed(&[7, 81])), (String::new(), "7,81".to_owned()));
    }

    #[test]
    fn words_are_taken_as_they_come() {
        let mut heard = vec![1, 7, 0, 0, 0, 2, 0, 0, 0, b'l'];
        assert_eq!(Word::take(&mut heard), None);
        heard.extend([b's', 0, 3, 1, 0]);
        assert_eq!(Word::take(&mut heard), Some(Word::Program { guard: 7, command: "ls".to_owned() }));
        assert_eq!(Word::take(&mut heard), Some(Word::Over { exit: 3, is_leaving: true }));
        assert_eq!((Word::take(&mut heard), &heard), (None, &vec![0]));
        heard = vec![Word::ENDED, 0, 3, 0];
        assert_eq!(Word::take(&mut heard), None);
        heard.push(0);
        assert_eq!(Word::take(&mut heard), Some(Word::Ended { how: 0x300 }));
        heard.extend([Word::CALM, 0]);
        assert_eq!((Word::take(&mut heard), &heard), (Some(Word::Calm), &vec![0]));
    }

    #[test]
    fn an_end_is_what_the_system_says() {
        // @param how: the status as the system gives it.
        let told = |how| (ending(how).status, ending(how).signal, ending(how).has_dumped_core);
        assert_eq!(
            [told(0), told(7 << 8), told(9), told(11 | 0x80)],
            [(0, None, false), (7, None, false), (137, Some(9), false), (139, Some(11), true)]
        );
    }

    #[test]
    fn a_child_that_is_over_is_told_from_one_that_runs() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        assert!(has_children());
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
    }
}
