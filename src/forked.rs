//! `lajush run` on Linux: the shell runs in a copy of this process, which the system makes in a fraction of the time that a program takes to start, and this one passes its output on, sees to the time limit and ends whatever is left. Both have one thread until the shell waits for something.
//! The shell leads a session of its own. Whatever loses its parent comes to this process, so everything the command started is below it and ends before it does. If this process is killed, the system tells the shell, which ends its session.

mod batch;

use std::ffi::CString;
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use brush_core::openfiles::{OpenFile, OpenFiles};
use brush_core::sys::actions::{self, Action};

use crate::calm::{Calm, LOOK};
use crate::config::{CallTimeout, Config};
use crate::pipe_reader::available;
use crate::session::{Status, Stream, death_status_at};

/// What this program is called with to end the session it is in (see [`parent_gone`]).
pub const END_SESSION: &str = "end-session";

/// What this program is called with to end a run that is held up past its time (see [`out_of_time`]). The children that are not the run's follow.
pub const END_CHILDREN: &str = "end-children";

/// The signal by which the system tells the shell that the process it runs for is gone. No script can trap or send it: C libraries keep it for themselves, to cancel threads, which nothing here does.
const PARENT_GONE: libc::c_int = 33;

/// The streams of a command, in the order of its pipes.
const STREAMS: [Stream; 2] = [Stream::Stdout, Stream::Stderr];

/// How much of a pipe is read at once.
const CHUNK: usize = 64 * 1024;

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
        while let Some(pid) = over(libc::P_ALL, 0, libc::WNOHANG).filter(|&pid| !kept(pid)) {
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
    /// Where the shell says how the command went: its status, and whether the shell ends at once or has work left.
    word: PipeReader,
    /// The status, once the shell has said it.
    exit: Option<u8>,
    /// Whether the shell has said that it ends by itself.
    is_leaving: bool,
    start: Instant,
    /// When the command is stopped.
    deadline: Instant,
    /// When to look at it again if nothing is heard.
    until: Instant,
    drain: Duration,
    /// When it has had all the time that it gets to end what it left.
    drained: Instant,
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
    /// Starts a command. The calling thread is the only one of this process, and holds no lock.
    /// @param task: the command. @param config: the settings it runs under. @param timeout: how long it may take. @param parent: what this process knows of itself. @param others: commands that run already.
    fn start<'a>(
        task: &Task<'_>,
        config: &Config,
        timeout: Duration,
        parent: &Parent,
        others: impl Iterator<Item = &'a Self>,
    ) -> io::Result<Self> {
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
                actions::set(libc::SIGCHLD, parent.on_child);
                // SAFETY: a valid set, and the one before is not asked for.
                unsafe { libc::sigprocmask(libc::SIG_SETMASK, &raw const parent.held_before, std::ptr::null_mut()) };
                run_shell(task, config, me, (out.1, err.1, word.1))
            }
            shell => {
                let start = Instant::now();
                let deadline = start + timeout;
                Ok(Self {
                    shell,
                    streams: [Some(out.0), Some(err.0)],
                    word: word.0,
                    exit: None,
                    is_leaving: false,
                    start,
                    deadline,
                    until: deadline,
                    drain: config.drain,
                    drained: deadline,
                    calm: Calm::default(),
                })
            }
        }
    }

    /// The pipes that something may still come from.
    fn pipes(&self) -> [Option<&PipeReader>; PIPES] {
        let [out, err] = &self.streams;
        [out.as_ref(), err.as_ref(), self.exit.is_none().then_some(&self.word)]
    }

    /// What to ask the system for this command.
    fn asked(&self) -> [libc::pollfd; PIPES] {
        self.pipes().map(|pipe| libc::pollfd { fd: pipe.map_or(-1, AsRawFd::as_raw_fd), events: libc::POLLIN, revents: 0 })
    }

    /// Takes what the pipes have. @param answers: what the system says of them. @param chunk: holds what is read. @param sink: takes the output.
    fn hear(&mut self, answers: &[libc::pollfd], chunk: &mut [u8], sink: &mut dyn FnMut(Stream, &[u8])) -> io::Result<News> {
        for (place, stream) in STREAMS.into_iter().enumerate() {
            if let Some(pipe) = self.streams[place].as_mut().filter(|_| answers[place].revents != 0) {
                match pipe.read(chunk) {
                    Ok(0) | Err(_) => self.streams[place] = None,
                    Ok(count) => sink(stream, &chunk[..count]),
                }
            }
        }
        if answers[2].revents != 0 {
            let mut said = [0; 2];
            if self.word.read(&mut said)? < said.len() {
                return Ok(News::Gone);
            }
            self.exit = Some(said[0]);
            self.is_leaving = said[1] != 0;
            self.until = Instant::now();
            self.drained = self.deadline.min(self.until + self.drain);
        }
        Ok(News::Some)
    }

    /// How the command ended, if it has. Once its shell is done, what it left is waited for as long as it goes on working, but not for ever. @param others: the children of this process that are no command's. @param has_company: whether anything of it still runs that may hold its pipes.
    fn ended(&mut self, others: &[u32], has_company: impl FnOnce(&Self) -> bool) -> Option<Status> {
        let is_closed = self.streams.iter().all(Option::is_none);
        let now = Instant::now();
        match self.exit {
            Some(exit) if is_closed && self.is_leaving => return Some(Status::Done { exit }),
            Some(exit) if is_closed => return Some(Status::Background { exit }),
            Some(exit) if now >= self.until => {
                let is_over = now >= self.drained || self.calm.look(&crate::job::below(of_command(others, self.shell)));
                if is_over && has_company(self) {
                    return Some(Status::Background { exit });
                }
                if now >= self.deadline {
                    return Some(Status::Timeout);
                }
                self.until = if is_over { self.deadline } else { self.deadline.min(now + LOOK) };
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
        over(libc::P_PID, self.shell.cast_unsigned(), 0);
        parent.reap(|pid| pid == self.shell || is_another(pid));
        left(&parent.others).into_iter().filter_map(|pid| libc::pid_t::try_from(pid).ok()).any(|pid| pid != self.shell && !is_another(pid))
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
        let parent = Parent::new();
        let timeout = timeout.unwrap_or(config.timeout).get();
        let forked = Forked::start(task, config, timeout, &parent, std::iter::empty())?;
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
        let mut chunk = vec![0; CHUNK];
        loop {
            if is_cancelled() {
                return Status::Cancelled;
            }
            if let Some(status) = forked.ended(&parent.others, |forked| forked.has_company(parent, |_| false)) {
                if matches!(status, Status::Background { .. }) {
                    forked.catch_up(&mut chunk, sink);
                }
                return status;
            }
            let mut asked = forked.asked();
            let news = match parent.wait(&mut asked, forked.until.saturating_duration_since(Instant::now())) {
                Ok(true) => forked.hear(&asked, &mut chunk, sink),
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
    pub(crate) fn finish(self, finish_output: impl FnOnce() -> u8) -> u8 {
        if self.forked.is_leaving {
            let code = finish_output();
            self.end();
            return code;
        }
        self.end();
        finish_output()
    }

    /// Ends everything that the command left, and returns once it is gone.
    fn end(&self) {
        if self.forked.is_leaving {
            wait_for(self.forked.shell);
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

/// Waits for the end of a child. @param child: its number.
fn wait_for(child: libc::pid_t) {
    // SAFETY: the status is not asked for.
    unsafe { libc::waitpid(child, std::ptr::null_mut(), 0) };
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
    let nothing = [std::ptr::null()];
    // SAFETY: both calls may be made from a handler, and the lists end as they must.
    unsafe {
        libc::execve(c"/proc/self/exe".as_ptr(), args.as_ptr(), nothing.as_ptr());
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

/// A child that is over, whose end is left to be taken. @param kind: whether any will do or only one. @param id: that one. @param options: whether to wait for it.
fn over(kind: libc::idtype_t, id: libc::id_t, options: libc::c_int) -> Option<libc::pid_t> {
    // SAFETY: there is a place for the answer, which names no process if there is none.
    let pid = unsafe {
        let mut found: libc::siginfo_t = std::mem::zeroed();
        if libc::waitid(kind, id, &raw mut found, options | libc::WEXITED | libc::WNOWAIT) != 0 {
            return None;
        }
        found.si_pid()
    };
    (pid != 0).then_some(pid)
}

/// Runs the command in the copy, says how it went, and ends the copy.
/// @param task: the command. @param config: its settings. @param parent: the process it runs for. @param pipes: for its output, its errors and the word of its end.
fn run_shell(task: &Task<'_>, config: &Config, parent: libc::pid_t, pipes: (PipeWriter, PipeWriter, PipeWriter)) -> ! {
    let (out, err, mut word) = pipes;
    crate::job::start_own_session();
    end_with(parent);
    let held = [out.as_raw_fd(), err.as_raw_fd()];
    let spawner = crate::spawner::ShellTaskSpawner::new(config.max_shell_tasks);
    let work = async {
        let exit = execute(task, (out, err), spawner.clone()).await;
        let left = crate::exec_core::background_work(tokio::runtime::Handle::current().metrics().num_alive_tasks(), &spawner);
        let _ = word.write_all(&[exit, u8::from(left == 0)]);
        if left > 0 {
            std::future::pending::<()>().await;
        }
    };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::driver::run(work)));
    // SAFETY: nothing of this process is to run any more, not what it would do at its end either. That the pipes close first lets the other process go on while the system takes this one down.
    unsafe {
        for fd in held {
            libc::close(fd);
        }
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
    let mut shell = match crate::engine::new_shell_with_spawner(spawner).await {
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

/// Has this process and its session end once its parent does. @param parent: the parent, which may be gone already.
fn end_with(parent: libc::pid_t) {
    actions::set(PARENT_GONE, Action::Call(parent_gone));
    // SAFETY: plain numbers.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, PARENT_GONE);
        if libc::getppid() != parent {
            libc::_exit(1);
        }
    }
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
        assert_eq!((crate::self_exe::TO_ITSELF, END_SESSION, END_CHILDREN), ("--to-lajush-itself", "end-session", "end-children"));
        assert_eq!((listed(&[]), listed(&[7, 81])), (String::new(), "7,81".to_owned()));
    }

    #[test]
    fn a_child_that_is_over_is_told_from_one_that_runs() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        assert!(has_children());
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
    }
}
