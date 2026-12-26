//! Work a shell started with `&`: the programs that run in it, whether it is over, and what ends it. See `docs/file-tools.md`.

use std::any::Any;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::Poll;
use std::time::{Duration, Instant};

use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
use brush_core::commands::ExecutionContext;
use brush_core::jobs::{Job, JobState};
use brush_core::signals::{LEARNS, Signals};
use brush_core::tasks::JobInfo;
use brush_core::traps::TrapSignal;
use brush_core::{BuiltinError, ExecutionResult};
use tokio::sync::Notify;

use crate::builtin_io::BROKEN_PIPE_STATUS;
use crate::engine::Extensions;

/// The first ID of work that no process stands for: above every process ID of Linux, and none that Windows gives, for those are multiples of 4.
const FIRST_ID: i64 = (1 << 30) + 1;
/// How far the IDs of two lajush processes are apart, so that one kept in a file names no other work once its process is gone.
const STEP: i64 = 1 << 12;
/// How many processes have such a range of their own; every ID stays below 2^31.
const PROCESSES: u32 = 1 << 18;
/// How long an ID waits for the program that work starts with.
const START: Duration = Duration::from_secs(1);
/// Signals that end no program by themselves: `CHLD`, `CONT`, `STOP`, `TSTP`, `TTIN`, `TTOU`, `URG` and `WINCH`.
const HARMLESS: [i32; 8] = [17, 18, 19, 20, 21, 22, 23, 28];
const KILL: i32 = 9;
const CONT: i32 = 18;
/// Signals that stop a program: `STOP`, `TSTP`, `TTIN` and `TTOU`.
const STOPPING: [i32; 4] = [19, 20, 21, 22];
/// Signals that a stopped job is sent `CONT` with, as bash does, so that it acts on them: `HUP` and `TERM`.
const CONTINUING: [i32; 2] = [1, 15];

/// What has an ID though it is no process, for `kill` in any shell of this process: work, and subshells that asked for theirs. An ID may be used again, so the last that has it counts.
static NAMED: Mutex<Vec<(i64, Named)>> = Mutex::new(Vec::new());

/// All work of this process that is not gone.
static ALL: Mutex<Vec<Weak<Work>>> = Mutex::new(Vec::new());

/// What such an ID stands for.
enum Named {
    Work(Weak<Work>),
    Shell(Weak<Signals>),
}

impl Named {
    fn is_gone(&self) -> bool {
        match self {
            Self::Work(work) => work.strong_count() == 0,
            Self::Shell(signals) => signals.strong_count() == 0,
        }
    }
}

/// Adds to a list. What is gone goes off it whenever it is full, so that thousands can be added in no time. @param list: the list. @param item: what to add. @param is_there: whether something on it is not gone.
fn add<T>(list: &mut Vec<T>, item: T, is_there: impl Fn(&T) -> bool) {
    if list.len() == list.capacity() {
        list.retain(is_there);
    }
    list.push(item);
}

/// Gives something an ID, and forgets what is gone. @param id: the ID. @param what: what it stands for.
fn name(id: i64, what: Named) {
    let mut named = NAMED.lock().unwrap_or_else(PoisonError::into_inner);
    add(&mut named, (id, what), |(_, known)| !known.is_gone());
}

/// An ID that nothing has yet.
fn new_id() -> i64 {
    static GIVEN: AtomicI64 = AtomicI64::new(0);
    FIRST_ID + i64::from(std::process::id() % PROCESSES) * STEP + GIVEN.fetch_add(4, Ordering::Relaxed) % STEP
}

/// The ID of a shell that is no process: on Linux that of one that stands for it. @param signals: the shell's. @param is_group: whether it has a process group of its own.
#[cfg(target_os = "linux")]
fn id_of(signals: &Signals, is_group: bool) -> i64 {
    signals.id(|| id_beside(signals, is_group))
}

/// Starts a process that stands for a shell, and gives its ID. @param signals: the shell's. @param is_group: whether it has a process group of its own.
#[cfg(target_os = "linux")]
fn id_beside(signals: &Signals, is_group: bool) -> i64 {
    let Some(beside) = crate::stand_in::StandIn::start() else { return new_id() };
    if is_group {
        beside.lead_group();
    }
    let id = beside.id();
    signals.stand_in(Arc::new(beside));
    id
}

/// The ID of a shell that is no process. @param signals: the shell's. @param _is_group: whether it has a process group of its own.
#[cfg(not(target_os = "linux"))]
fn id_of(signals: &Signals, _is_group: bool) -> i64 {
    signals.id(new_id)
}

/// Gives a subshell that is no job its ID, on its first use of `$BASHPID`. @param signals: the subshell's.
pub(crate) fn subshell_id(signals: &Arc<Signals>) -> i64 {
    #[cfg(target_os = "linux")]
    let id = id_beside(signals, false);
    #[cfg(not(target_os = "linux"))]
    let id = new_id();
    name(id, Named::Shell(Arc::downgrade(signals)));
    id
}

/// The way of the pipe between a process substitution and the command that has its name.
pub(crate) enum Beside {
    /// `<(…)`: the command reads what it writes.
    Writes,
    /// `>(…)`: it reads what the command writes, from this, which is closed once nothing of it does.
    Reads(Weak<std::io::PipeReader>),
}

/// The work of one job or process substitution.
pub(crate) struct Work {
    shape: Shape,
    /// Set for a process substitution.
    beside: Option<Beside>,
    state: Mutex<State>,
    changed: Notify,
    began: Instant,
    /// The signals of the shell that runs it.
    signals: Arc<Signals>,
    /// Whether a signal ended it, for whoever asks often.
    has_signal: AtomicBool,
    /// Holds what its programs start, for the work that `timeout` runs.
    holds: Option<Arc<crate::job::Job>>,
}

#[derive(Default)]
struct State {
    /// The programs started in it, with the time each started, for an ID may be used again, and the process group it is in, if job control gave it one.
    programs: Vec<(u32, Option<u64>, Option<u32>)>,
    /// The first of them.
    first: Option<u32>,
    /// How many there have been.
    started: usize,
    /// What `timeout` runs in it: a signal goes to all of it, as GNU's `timeout` passes on the one it gets.
    timed: Vec<Weak<crate::job::Job>>,
    over: bool,
    /// When it was over, or a signal ended it.
    end: Option<Instant>,
    /// When `kill` last sent it a signal.
    signalled: Option<Instant>,
    /// The signal that ended it.
    ended_by: Option<i32>,
    /// It ends at once, for its shell does not know the signal: a real-time one.
    cut: bool,
    id: Option<i64>,
    /// `disown` took it off the shell's list.
    disowned: bool,
    /// `jobs` has shown it.
    shown: bool,
    /// The signal that stopped it, until it goes on.
    stopped_by: Option<i32>,
    /// The shell has said so, under job control.
    is_stop_told: bool,
    /// How it went, once it is over: the status, and the signal that ended the last program of it, if one did.
    went: Option<(u8, Option<i32>)>,
    /// Why it did not start, if so.
    refusal: Option<String>,
}

/// How many jobs a signal has ended.
static ENDED: AtomicU64 = AtomicU64::new(0);
/// Tells whoever waits for the first of several jobs that one is over.
static OVER: Notify = Notify::const_new();
/// Tells [`until_outside`] that some work has started a program, or is over.
static AT_ALL: Notify = Notify::const_new();

/// Tells of work that is over.
fn tell_of_end() {
    OVER.notify_waiters();
    AT_ALL.notify_waiters();
}

/// How many jobs a signal has ended in this process.
pub(crate) fn ended() -> u64 {
    ENDED.load(Ordering::Acquire)
}

/// Waits until one of these is over. @param all: the works, each with what stands for it. @returns what stands for the first that is.
pub(crate) async fn first_over<'a, T>(all: impl Iterator<Item = (T, &'a Arc<Work>)> + Clone) -> T {
    loop {
        let mut over = std::pin::pin!(OVER.notified());
        over.as_mut().enable();
        if let Some((what, _)) = all.clone().find(|(_, work)| work.is_over()) {
            return what;
        }
        over.await;
    }
}

impl Work {
    /// Work that the shell on this thread starts now. @param shape: from [`crate::jobs::shape`]. @param signals: those of the shell that runs it. @param beside: for a process substitution.
    pub(crate) fn start(shape: Shape, signals: Arc<Signals>, beside: Option<Beside>) -> Arc<Self> {
        let work = Self::of(shape, signals, beside, None);
        let mut all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
        add(&mut all, Arc::downgrade(&work), |work| work.strong_count() > 0);
        drop(all);
        #[cfg(target_os = "linux")]
        if work.shape.programs == 0 {
            crate::front::work_begins();
            if work.beside.is_none() {
                work.id_now();
            }
        }
        work
    }

    /// @param shape: what it is made of. @param signals: those of the shell that runs it. @param beside: for a process substitution. @param holds: holds what its programs start.
    fn of(shape: Shape, signals: Arc<Signals>, beside: Option<Beside>, holds: Option<Arc<crate::job::Job>>) -> Arc<Self> {
        Arc::new(Self {
            shape,
            beside,
            state: Mutex::default(),
            changed: Notify::new(),
            began: Instant::now(),
            signals,
            has_signal: AtomicBool::new(false),
            holds,
        })
    }

    /// The work of a command that `timeout` waits for: no job of the shell's. @param signals: those of the shell that runs it. @param job: is to hold its programs.
    pub(crate) fn timed(signals: Arc<Signals>, job: Arc<crate::job::Job>) -> Arc<Self> {
        Self::of(Shape::default(), signals, None, Some(job))
    }

    /// Whether it is what `timeout` waits for.
    pub(crate) const fn is_timed(&self) -> bool {
        self.holds.is_some()
    }

    /// Notes how it went. @param result: what its shell ended with.
    pub(crate) fn went(&self, result: &Result<brush_core::ExecutionResult, brush_core::Error>) {
        let went = result.as_ref().map_or((1, None), |result| (result.exit_code.into(), result.ended_by));
        self.state().went = Some(went);
        if went.1.is_some() {
            self.note_signal();
        }
    }

    /// Notes that a signal ended it.
    fn note_signal(&self) {
        if !self.has_signal.swap(true, Ordering::AcqRel) {
            ENDED.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Whether a signal ended it; asks for no lock.
    pub(crate) fn has_signal(&self) -> bool {
        self.has_signal.load(Ordering::Acquire)
    }

    /// Notes that it did not start. @param why: what the shell says of it.
    pub(crate) fn refuse(&self, why: String) {
        self.state().refusal = Some(why);
    }

    /// Why it did not start, if so.
    pub(crate) fn refusal(&self) -> Option<String> {
        self.state().refusal.clone()
    }

    /// The status, now that it is over, and the signal that ended it, if one did. One whose shell was stopped with the engine has none of its own.
    pub(crate) fn outcome(&self) -> (u8, Option<i32>) {
        let state = self.state();
        let (status, signal) = state.went.unwrap_or((1, None));
        let signal = state.ended_by.or(signal);
        (signal.map_or(status, crate::jobs::status_of), signal)
    }

    /// Whether it can go on by itself. `>(…)` cannot while there is nothing for it to read and something still has the other end open, which may be the shell that is about to wait for it.
    fn can_go_on(&self) -> bool {
        let Some(Beside::Reads(input)) = &self.beside else { return true };
        let input = input.upgrade().map(brush_core::openfiles::OpenFile::PipeReader);
        input.is_none_or(|input| brush_core::sys::poll::poll_for_input(&input, Duration::ZERO).unwrap_or(true))
    }

    /// Whether what it does now goes on once this process is gone: it is over, or waits for a program, or is programs that have all started.
    fn goes_on_alone(&self) -> bool {
        let state = self.state();
        let is_there = match self.shape.programs {
            0 => state.programs.iter().any(|&(pid, start, _)| crate::psub::live(pid, start)),
            programs => state.started >= programs,
        };
        is_there || state.over || state.ended_by.is_some()
    }

    /// Whether bash's shell knew at some time that it was over. One that has just begun, or that its own `kill` has just ended, still runs to that shell, for a process takes a moment to start and to end: `kill %1; x=$(…); wait %1` has the job's status, and `(exit 3) & wait` waits. @param at: that time. @param paused: when the shell had last waited for something by then.
    pub(crate) fn is_known_at(&self, at: Instant, paused: Option<Instant>) -> bool {
        let state = self.state();
        state.end.is_some_and(|end| {
            let since = state.signalled.filter(|&signalled| end < signalled + LEARNS).unwrap_or(self.began);
            end <= at && (at >= since + LEARNS || paused.is_some_and(|paused| paused > since))
        })
    }

    /// Whether a shell knows that it is over. @param signals: those of the shell.
    pub(crate) fn is_known(&self, signals: &Signals) -> bool {
        self.is_known_at(Instant::now(), signals.last_pause())
    }

    /// Whether a shell knew that it was over when it last waited for a process or started a substitution. Until then `jobs` lists it: bash's shell clears its list then. @param signals: those of the shell that has it on its list.
    pub(crate) fn is_old(&self, signals: &Signals) -> bool {
        signals.last_wait().is_some_and(|wait| self.is_known_at(wait.at, wait.paused))
    }

    /// Whether it was known to be over before other work began. @param later: the other.
    pub(crate) fn is_before(&self, later: &Self) -> bool {
        self.is_known_at(later.began, None)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether it has a process group of its own, as the jobs of a shell with job control.
    pub(crate) fn is_group(&self) -> bool {
        self.shape.is_group
    }

    /// Whether nothing of it is left to run.
    pub(crate) fn is_over(&self) -> bool {
        let state = self.state();
        state.over || state.ended_by.is_some()
    }

    /// The signal that ended it, if one did.
    pub(crate) fn ended_by(&self) -> Option<i32> {
        self.state().ended_by
    }

    /// The signal that stopped it, if it is stopped.
    pub(crate) fn stopped_by(&self) -> Option<i32> {
        self.state().stopped_by
    }

    /// Notes that the shell says that it is stopped. @returns whether that is the first time since it last went on.
    pub(crate) fn stop_is_news(&self) -> bool {
        !std::mem::replace(&mut self.state().is_stop_told, true)
    }

    /// Notes that a program of it stopped or goes on. News of a stop may come after a signal has let the program go on or ended it, so it counts only while the program is stopped.
    /// @param pid: the program, if known; @param signal: what stopped it.
    pub(crate) fn program_stopped(&self, pid: Option<u32>, signal: Option<i32>) {
        let mut state = self.state();
        state.stopped_by = signal.filter(|_| pid.is_none_or(crate::job::is_stopped));
        state.is_stop_told &= state.stopped_by.is_some();
        drop(state);
        self.changed.notify_waiters();
    }

    pub(crate) fn disown(&self) {
        self.state().disowned = true;
        self.signals.disown();
    }

    pub(crate) fn is_disowned(&self) -> bool {
        self.state().disowned
    }

    /// Notes that `jobs` shows it. @returns whether it had before.
    pub(crate) fn show(&self) -> bool {
        std::mem::replace(&mut self.state().shown, true)
    }

    /// Waits until its state is as asked. Listens before it looks, so that a change between the two still wakes it. @param reached: whether it is.
    async fn until(&self, reached: impl Fn(&State) -> bool) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if reached(&self.state()) {
                return;
            }
            changed.await;
        }
    }

    /// Waits until nothing of it is left to run.
    pub(crate) async fn finished(&self) {
        self.until(|s| s.over || s.ended_by.is_some()).await;
    }

    /// Waits until nothing of it is left to run, or it is stopped. @returns the signal that stopped it.
    pub(crate) async fn finished_or_stopped(&self) -> Option<i32> {
        self.until(|s| s.over || s.ended_by.is_some() || s.stopped_by.is_some()).await;
        let state = self.state();
        state.stopped_by.filter(|_| !state.over && state.ended_by.is_none())
    }

    /// Waits until a signal ends it that its shell does not know. Looks on every wake, for the end of a program may wake the job before the word that it is ended does.
    pub(crate) async fn cut(&self) {
        let mut told = std::pin::pin!(self.until(|s| s.cut));
        std::future::poll_fn(|cx| if self.is_cut() { Poll::Ready(()) } else { told.as_mut().poll(cx) }).await;
    }

    pub(crate) fn is_cut(&self) -> bool {
        self.state().cut
    }

    /// The ID this shell knows it by: its first program's where it is programs only, else a number of its own.
    pub(crate) async fn id(self: &Arc<Self>) -> i64 {
        if self.shape.programs > 0 {
            let started = self.until(|s| s.id.is_some() || s.first.is_some() || s.over || s.ended_by.is_some());
            let _ = tokio::time::timeout(START, started).await;
        }
        self.id_now()
    }

    /// The ID as far as it can be told now: for programs of which none has started, a number that stands for them.
    pub(crate) fn id_now(self: &Arc<Self>) -> i64 {
        let mut state = self.state();
        if let Some(id) = state.id {
            return id;
        }
        let id = match state.first {
            Some(pid) if self.shape.programs > 0 => i64::from(pid),
            _ => {
                let id = id_of(&self.signals, self.shape.is_group);
                name(id, Named::Work(Arc::downgrade(self)));
                id
            }
        };
        state.id = Some(id);
        id
    }

    /// The ID, if [`Work::id`] gave it one.
    pub(crate) fn given_id(&self) -> Option<i64> {
        self.state().id
    }

    /// Sends a signal to its programs, and ends the rest of it if the signal would end a shell; one with an `EXIT` trap, which may take a while, runs that first. A shell with a trap for the signal, or that leaves it to what it waits for, gets it alone, as in bash, unless it is for all of the work's process group. Programs that have all started answer for themselves. The shell hears of the signal before its programs do, for it goes on when they end.
    /// @param signal: the signal; 0 only asks whether it runs. @param is_for_group: whether it is for the group. @param send: sends a signal to a process, or to a group as a negative number.
    pub(crate) fn signal(&self, signal: i32, is_for_group: bool, send: impl Fn(i64, i32) -> io::Result<()>) -> io::Result<()> {
        let mut state = self.state();
        if state.over || state.ended_by.is_some() {
            return Err(io::ErrorKind::NotFound.into());
        }
        if signal != 0 {
            state.signalled = Some(Instant::now());
        }
        let is_programs = self.shape.programs > 0 && state.started >= self.shape.programs;
        let trap = TrapSignal::try_from(signal).ok().filter(|_| signal != 0);
        let is_trapped = !is_programs && trap.is_some_and(|trap| self.signals.handles(trap));
        // @param trap: the signal.
        let is_shells = |trap: &TrapSignal| !is_for_group && !is_programs && (is_trapped || self.signals.leaves_to_children(*trap));
        if let Some(trap) = trap.filter(is_shells) {
            drop(state);
            self.signals.send(trap);
            return Ok(());
        }
        state.programs.retain(|&(pid, start, _)| crate::psub::live(pid, start));
        if signal != 0 {
            for job in state.timed.iter().filter_map(Weak::upgrade) {
                #[cfg(unix)]
                job.signal(signal.unsigned_abs());
                #[cfg(windows)]
                let _ = job.terminate(128 + signal.unsigned_abs());
            }
        }
        let mut ids: Vec<i64> =
            state.programs.iter().map(|&(pid, _, group)| group.map_or_else(|| pid.into(), |group| -i64::from(group))).collect();
        ids.dedup();
        let has_control = state.programs.iter().any(|(_, _, group)| group.is_some());
        let is_ending = signal != 0 && !HARMLESS.contains(&signal) && !is_programs && !is_trapped;
        if is_ending && (signal == KILL || !self.signals.handles(TrapSignal::Exit)) {
            state.ended_by = Some(signal);
            self.note_signal();
            state.end = Some(Instant::now());
            state.cut = trap.is_none();
        }
        drop(state);
        if let Some(trap) = trap.filter(|_| is_trapped || is_ending) {
            self.signals.send_to_group(trap);
        }
        let mut sent = Ok(());
        for &id in &ids {
            sent = sent.and(send(id, signal).or_else(|e| if e.kind() == io::ErrorKind::PermissionDenied { Err(e) } else { Ok(()) }));
        }
        let mut state = self.state();
        if signal == CONT || !is_programs && STOPPING.contains(&signal) {
            state.stopped_by = (signal != CONT).then_some(signal);
            state.is_stop_told &= signal != CONT;
            self.signals.hold(signal != CONT);
        }
        if CONTINUING.contains(&signal) && (has_control || state.stopped_by.is_some()) {
            for id in ids {
                let _ = send(id, CONT);
            }
            state.stopped_by = None;
            self.signals.hold(false);
        }
        let has_ended = is_ending && state.ended_by.is_some();
        drop(state);
        if has_ended {
            let status = u8::try_from(signal.saturating_add(128)).unwrap_or(u8::MAX);
            let ended_by = Some(signal);
            self.signals.report_ended_by(&brush_core::ExecutionResult { ended_by, ..brush_core::ExecutionResult::new(status) });
        }
        self.changed.notify_waiters();
        if has_ended {
            tell_of_end();
        }
        sent
    }
}

/// What a job is made of.
#[derive(Clone, Copy, Default)]
pub(crate) struct Shape {
    /// How many programs it is, where it is nothing else: 0 for a built-in, a function or anything of more than one step.
    pub(crate) programs: usize,
    /// Whether it has a process group of its own, under job control: a signal to the job is for all of it then.
    pub(crate) is_group: bool,
}

/// The work this thread does, if it is a job's.
pub(crate) fn current() -> Option<Arc<Work>> {
    crate::stop::Here::now().work
}

/// Marks work as over when it is dropped, a panic included.
pub(crate) struct Ends(pub(crate) Arc<Work>);

impl Drop for Ends {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.over = true;
        state.ended_by = state.ended_by.or_else(|| self.0.signals.ended_by().and_then(|signal| i32::try_from(signal).ok()));
        if state.ended_by.is_some() {
            self.0.note_signal();
        }
        state.end.get_or_insert_with(Instant::now);
        drop(state);
        self.0.signals.is_over();
        self.0.changed.notify_waiters();
        tell_of_end();
    }
}

/// Notes a program that this work started. @param work: the work. @param pid: the program. @param group: the process group it is in, if job control gave it one.
/// @returns the signal to send to it at once, where one ended the work meanwhile.
pub(crate) fn started(work: &Work, pid: u32, group: Option<u32>) -> Option<i32> {
    if let Some(job) = &work.holds {
        #[cfg(windows)]
        let _ = job.assign_pid(pid);
        #[cfg(unix)]
        let _ = job.adopt(pid);
    }
    let mut state = work.state();
    if state.programs.len() >= 16 {
        state.programs.retain(|&(pid, start, _)| crate::psub::live(pid, start));
    }
    state.programs.push((pid, crate::job::process_start_time(pid), group));
    state.first.get_or_insert(pid);
    state.started += 1;
    let ended = state.ended_by.or_else(|| work.signals.ending().and_then(|signal| i32::try_from(signal).ok()));
    drop(state);
    work.changed.notify_waiters();
    AT_ALL.notify_waiters();
    ended
}

/// Notes what `timeout` runs in this thread's work, if it does a job's. @param job: the processes.
pub(crate) fn timed(job: &Arc<crate::job::Job>) {
    if let Some(work) = current() {
        let mut state = work.state();
        state.timed.retain(|job| job.strong_count() > 0);
        state.timed.push(Arc::downgrade(job));
    }
}

/// Work by the ID that is no process's. @param id: the ID.
pub(crate) fn named(id: i64) -> Option<Arc<Work>> {
    let named = NAMED.lock().unwrap_or_else(PoisonError::into_inner);
    named
        .iter()
        .rev()
        .filter(|(known, _)| *known == id)
        .find_map(|(_, what)| if let Named::Work(work) = what { work.upgrade() } else { None })
}

/// How often [`all_beside`] looks whether `>(…)` can go on.
const LOOK: Duration = Duration::from_millis(5);

/// Waits until process substitutions are over, but for no `>(…)` that only reads on once others write or close what they have of its pipe.
/// @param works: them. @param grace: how long to wait even so.
async fn all_beside(works: &[Arc<Work>], grace: Duration) {
    let mut stuck: Option<Instant> = None;
    loop {
        let Some((work, can_go_on)) = one_running(works) else { return };
        if can_go_on {
            stuck = None;
        } else if stuck.get_or_insert_with(Instant::now).elapsed() >= grace {
            return;
        }
        let _ = tokio::time::timeout(LOOK, work.finished()).await;
    }
}

/// One of these that is not over, and whether it can go on; one that can, if there is one. All that run are found first: one that ends while the others are asked is what those could not go on for. @param works: them.
fn one_running(works: &[Arc<Work>]) -> Option<(&Arc<Work>, bool)> {
    let running: Vec<_> = works.iter().filter(|work| !work.is_over()).collect();
    let moving = running.iter().find(|work| work.can_go_on());
    Some((moving.or(running.first())?, moving.is_some()))
}

/// Waits for the process substitutions of a shell, as its `wait` does. @param works: them.
pub(crate) async fn wait_beside(works: &[Arc<Work>]) {
    all_beside(works, Duration::ZERO).await;
}

/// Whether no shell of this process has had any work beside it.
pub(crate) fn is_unused() -> bool {
    ALL.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
}

/// Waits for what still reads from a shell that is gone, and from its subshells: their `>(…)`. What reads bash's output waits until all of them are over; here they end with the shell's process, or are left behind in it.
/// @param root: the shell's signals. @param grace: how long to wait for those that something left in the background still writes to.
pub(crate) async fn settle(root: &Arc<Signals>, grace: Duration) {
    let all = ALL.lock().unwrap_or_else(PoisonError::into_inner).clone();
    // @param work: work of any shell.
    let is_left = |work: &Arc<Work>| matches!(work.beside, Some(Beside::Reads(_))) && Arc::ptr_eq(work.signals.root(), root);
    let left: Vec<Arc<Work>> = all.iter().filter_map(Weak::upgrade).filter(is_left).collect();
    all_beside(&left, grace).await;
}

/// Waits, before the process ends with its shell, until what the shell left in the background goes on without the process: until its programs have started. Work that does something else first ends with the process, unless that takes no longer than `grace`.
/// @param root: the shell's signals. @param grace: how long such work has.
pub(crate) async fn launch(root: &Arc<Signals>, grace: Duration) {
    let all = ALL.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let left: Vec<Arc<Work>> = all.iter().filter_map(Weak::upgrade).filter(|work| Arc::ptr_eq(work.signals.root(), root)).collect();
    let began = Instant::now();
    for work in left {
        let most = if work.shape.programs > 0 { START } else { grace };
        while !work.goes_on_alone() && began.elapsed() < most {
            let _ = tokio::time::timeout(LOOK, work.finished()).await;
        }
    }
}

/// Whether anything a shell of this process started runs in it, rather than as programs only. @param root: the signals of the shell, if one alone is asked about.
pub(crate) fn is_any_inside(root: Option<&Arc<Signals>>) -> bool {
    let all = ALL.lock().unwrap_or_else(PoisonError::into_inner).clone();
    all.iter().filter_map(Weak::upgrade).filter(|work| root.is_none_or(|root| Arc::ptr_eq(work.signals.root(), root))).any(|work| {
        let state = work.state();
        !state.over && state.ended_by.is_none() && (work.shape.programs == 0 || state.started < work.shape.programs)
    })
}

/// Waits until nothing runs in this process that a shell of it started, but programs.
#[cfg(target_os = "linux")]
pub(crate) async fn until_outside() {
    loop {
        let mut changed = std::pin::pin!(AT_ALL.notified());
        changed.as_mut().enable();
        if !is_any_inside(None) {
            return;
        }
        changed.await;
    }
}

/// Tells work or a subshell of a signal that the system sent to the process that stands for it. Where all of the group got it, so did its programs. @param id: that process; one that stands for nothing is passed over. @param signal: the signal.
#[cfg(target_os = "linux")]
pub(crate) fn signal_by_system(id: i32, signal: i32) {
    if let Some(work) = named(id.into()) {
        let is_told = crate::front::is_for_group(signal);
        let _ = work.signal(signal, work.is_group(), |id, signal| if is_told { Ok(()) } else { crate::kill::deliver(id, signal) });
    } else if let Some(subshell) = subshell(id.into()) {
        crate::kill::tell(&subshell, signal);
    }
}

/// Sends a signal to all work of a shell that is in its process group. @param root: the shell's signals. @param signal: the signal.
pub(crate) fn signal_all(root: &Arc<Signals>, signal: i32) {
    let all = ALL.lock().unwrap_or_else(PoisonError::into_inner).clone();
    for work in all.iter().filter_map(Weak::upgrade).filter(|work| !work.is_group() && Arc::ptr_eq(work.signals.root(), root)) {
        let _ = work.signal(signal, false, crate::kill::deliver);
    }
}

/// A subshell by its ID. @param id: the ID.
pub(crate) fn subshell(id: i64) -> Option<Arc<Signals>> {
    let named = NAMED.lock().unwrap_or_else(PoisonError::into_inner);
    named
        .iter()
        .rev()
        .filter(|(known, _)| *known == id)
        .find_map(|(_, what)| if let Named::Shell(signals) = what { signals.upgrade() } else { None })
}

/// Work, as the shell engine keeps it with its job: for `$!`, and for [`work_of`].
pub(crate) struct Known(pub(crate) Arc<Work>);

impl JobInfo for Known {
    fn process_id(&self) -> std::pin::Pin<Box<dyn Future<Output = Option<i64>> + Send + '_>> {
        Box::pin(async { Some(self.0.id().await) })
    }
}

/// @param info: what the shell engine keeps with a job. @returns the job's work.
pub(crate) fn work_of(info: &Arc<dyn JobInfo>) -> Option<Arc<Work>> {
    known(info).map(Arc::clone)
}

/// The same without a copy. @param info: what the shell engine keeps with a job. @returns the job's work.
pub(crate) fn known(info: &Arc<dyn JobInfo>) -> Option<&Arc<Work>> {
    let known: &dyn Any = &**info;
    known.downcast_ref::<Known>().map(|known| &known.0)
}

/// What a job of the shell's list is.
pub(crate) enum Look {
    /// Work of this module.
    Work(Arc<Work>),
    /// Programs that job control stopped and may have continued.
    Programs,
    /// Such programs, or work that was refused, now over: how it went.
    Over(Arc<Result<ExecutionResult, brush_core::Error>>),
    /// Waited for before.
    Gone,
}

/// Looks at a job without waiting for it. @param job: the job.
pub(crate) fn look(job: &mut Job) -> Look {
    let is_done = matches!(job.state, JobState::Done);
    if let Some(work) = job.info().and_then(work_of).filter(|_| !is_done || job.told.is_some()) {
        return Look::Work(work);
    }
    if job.result.is_none() && !is_done {
        job.result = match job.poll_done() {
            Ok(Some(result)) => Some(Arc::new(result)),
            Ok(None) if matches!(job.state, JobState::Done) => None,
            Ok(None) => return Look::Programs,
            Err(e) => Some(Arc::new(Err(e))),
        };
    }
    job.result.as_ref().map_or(Look::Gone, |result| Look::Over(Arc::clone(result)))
}

/// A command that is a program where bash is the shell, so that bash waits for a process when it runs; here it is a builtin.
pub(crate) struct Program<B>(B);

impl<B: ParseArgs> ParseArgs for Program<B> {
    /// @param name: the command. @param content_type: what is asked for. @param options: how.
    fn content(name: &str, content_type: ContentType, options: &ContentOptions) -> Result<String, brush_core::Error> {
        B::content(name, content_type, options)
    }

    /// @param invocation: the command line.
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        B::parse(invocation).map(Self)
    }
}

impl<B: Builtin<Extensions> + Send> Builtin<Extensions> for Program<B> {
    type Error = B::Error;

    /// @param context: the running command.
    async fn execute(self, context: ExecutionContext<'_, Extensions>) -> Result<ExecutionResult, Self::Error> {
        let parent = Arc::clone(context.shell.signals());
        let goes_on = crate::unread::goes_on(&parent).then(|| (context.command_name.clone(), context.stderr()));
        let result = self.0.execute(context).await;
        parent.child_ended();
        let is_unread = match &result {
            Ok(result) => u8::from(result.exit_code) == BROKEN_PIPE_STATUS,
            Err(e) => e.as_io_error().is_some_and(crate::tool::broken_pipe),
        };
        match goes_on {
            Some((name, mut err)) if is_unread => Ok(ExecutionResult::new(crate::unread::tell(&name, &mut err))),
            _ => result,
        }
    }
}
