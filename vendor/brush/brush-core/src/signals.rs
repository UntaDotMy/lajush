//! Signals sent to a shell: they wait here until the shell runs their traps, or end it.
//!
//! A subshell is a task of its parent's process, so the operating system can't signal it alone.
//! What's sent to one by its [`Signals::id`] goes through here instead, as does what a shell
//! sends itself.

use std::borrow::Cow;
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

use std::time::{Duration, Instant};
use tokio::sync::Notify;

use crate::endings::{EndedJob, Ending};
use crate::{ExecutionControlFlow, ExecutionResult, error, sys::signal::Signal, traps::TrapSignal};

/// What brings a shell the signals that the system sends its process.
pub trait Source: Send + Sync {
    /// Is told that the shell handles or ignores a signal from now on, or no longer does.
    /// `EXIT` stands for its exit trap.
    ///
    /// # Arguments
    ///
    /// * `signal` - The signal.
    /// * `is_set` - Whether it handles or ignores it now.
    fn trap_changed(&self, signal: TrapSignal, is_set: bool);

    /// Is told that the shell waits for one more program in the foreground. From now on, an
    /// interrupt is left to those programs, unless the shell has a trap for it.
    fn wait_begins(&self);

    /// Is told that a wait for a program is over. Returns whether an interrupt ends the shell:
    /// one that arrived while it waited, and that ended the last program, too.
    ///
    /// # Arguments
    ///
    /// * `ended_by` - The signal that ended the program, if one did.
    fn wait_ends(&self, ended_by: Option<i32>) -> bool;

    /// Is told that a program has ended, in the foreground or not. What the program sent the
    /// shell's process came before that, so it's to be under way to the shell now.
    fn program_ended(&self) {}

    /// Waits until the shell has got the signals that its process was sent so far. It's asked
    /// after each command, so it has to be quick where none is under way.
    fn settle(&self) {}
}

/// What stands for a shell that is no process where others look for one: it has the shell's
/// number until it's dropped.
pub trait StandIn: Send + Sync {
    /// Waits until the shell has got the signals that it was sent so far.
    fn settle(&self);
}

const INT: TrapSignal = TrapSignal::Signal(Signal::SIGINT);
const QUIT: TrapSignal = TrapSignal::Signal(Signal::SIGQUIT);
const TERM: TrapSignal = TrapSignal::Signal(Signal::SIGTERM);

/// What a shell waits for that bash runs as processes of its own. An interrupt is left to them:
/// it ends the shell only if it ended one of them too, as the terminal's does.
#[derive(Default)]
struct Children {
    /// How many waits for them are under way.
    waits: u32,
    /// Whether an interrupt arrived meanwhile.
    is_interrupted: bool,
}

impl Children {
    /// Leaves an interrupt to them. Returns whether there are any.
    const fn interrupt(&mut self) -> bool {
        self.is_interrupted = self.waits > 0;
        self.is_interrupted
    }

    const fn begin(&mut self) {
        self.waits += 1;
    }

    /// Ends a wait. Returns whether it was the last, with an interrupt meanwhile.
    const fn end(&mut self) -> bool {
        self.waits -= 1;
        self.waits == 0 && std::mem::replace(&mut self.is_interrupted, false)
    }
}

/// A wait of a shell for some of its [`Children`], until it's dropped.
pub(crate) struct Waiting {
    signals: Arc<Signals>,
    /// The shell whose process the system signals along with the child, a program that runs in
    /// the foreground.
    root: Option<Arc<Signals>>,
    /// The signal that ended the child.
    ended_by: Option<i32>,
    /// Whether the child is a program.
    is_program: bool,
}

impl Waiting {
    /// Notes how a child ended. Where it's the last, an interrupt that arrived meanwhile ends
    /// the shell if it ended the child, too.
    ///
    /// # Arguments
    ///
    /// * `ended_by` - The signal that ended the child, if one did.
    pub const fn child_ended(&mut self, ended_by: Option<i32>) {
        self.ended_by = ended_by;
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if self.is_program
            && let Some(source) = self.signals.root().source.get()
        {
            source.program_ended();
        }
        let is_interrupted = locked(&self.signals.children).end();
        if is_interrupted && self.ended_by == Some(Signal::SIGINT as i32) {
            self.signals.end_by(INT);
        }
        if let Some(root) = &self.root
            && let Some(source) = root.source.get()
            && source.wait_ends(self.ended_by)
        {
            root.end_by(INT);
        }
        // What was sent to the shell and to its program may have ended the program first.
        let stand_in = self
            .ended_by
            .and_then(|_| locked(&self.signals.stand_in).get());
        if let Some(stand_in) = stand_in {
            stand_in.settle();
        }
    }
}

/// How long a shell in bash may take to learn of the end of a job that its `kill` ended, unless it
/// waits for something: until then the job still runs to it.
pub const LEARNS: Duration = Duration::from_millis(10);

/// When a shell last cleared its list of jobs of those that it knew to be over.
#[derive(Clone, Copy, Debug)]
pub struct Wait {
    /// When that was.
    pub at: Instant,
    /// When the shell had last waited for something by then, if it ever did.
    pub paused: Option<Instant>,
}

/// When a shell waited.
#[derive(Clone, Copy, Debug, Default)]
struct Waits {
    /// When it last ended to wait for something: a process or a substitution.
    paused: Option<Instant>,
    last: Option<Wait>,
}

/// What stands for a shell.
#[derive(Default)]
enum Beside {
    #[default]
    Nothing,
    Own(Arc<dyn StandIn>),
    /// That of a shell that it's part of.
    Outer(Weak<dyn StandIn>),
}

impl Beside {
    /// Returns what a subshell of the shell has.
    fn of_subshell(&self) -> Self {
        match self {
            Self::Nothing => Self::Nothing,
            Self::Own(own) => Self::Outer(Arc::downgrade(own)),
            Self::Outer(outer) => Self::Outer(Weak::clone(outer)),
        }
    }

    /// Returns it, if it's there.
    fn get(&self) -> Option<Arc<dyn StandIn>> {
        match self {
            Self::Nothing => None,
            Self::Own(own) => Some(Arc::clone(own)),
            Self::Outer(outer) => outer.upgrade(),
        }
    }
}

/// What a shell that is a job knows of itself.
struct JobOf {
    /// The signals of the shell that started it.
    parent: Arc<Signals>,
    command_line: Arc<str>,
    /// Where it was started.
    folder: PathBuf,
}

/// The signals sent to one shell.
#[derive(Default)]
pub struct Signals {
    /// The number the shell is known by.
    id: OnceLock<i64>,
    /// What stands for the shell, or for the nearest that it's part of.
    stand_in: Mutex<Beside>,
    /// Those of the shell this one is a subshell of, however many levels up.
    root: Option<Arc<Self>>,
    /// What arrived and hasn't been acted on.
    pending: Mutex<Vec<TrapSignal>>,
    /// Whether `pending` holds anything.
    any: AtomicBool,
    /// The signals the shell handles or ignores, one bit each; bit 0 is its `EXIT` trap.
    handled: AtomicU64,
    /// Those of them the shell ignores.
    ignored: AtomicU64,
    /// The signal that ends the shell, from when it arrives until the shell leaves.
    ending: Mutex<Option<TrapSignal>>,
    /// The signal that ended the shell.
    ended_by: Mutex<Option<TrapSignal>>,
    /// How many signals have ended what the shell was running.
    endings: AtomicU32,
    /// What there is to say about jobs that signals ended.
    reports: Mutex<Vec<(Instant, EndedJob)>>,
    /// For a job: what's needed to say which signal ended it.
    job: Mutex<Option<JobOf>>,
    /// For a job that's one pipeline: how its commands ended.
    commands: Mutex<Vec<(Ending, Arc<str>)>>,
    arrived: Notify,
    /// Whether the shell, a job, is stopped.
    is_held: AtomicBool,
    /// What goes on once it isn't.
    held: Mutex<Option<std::task::Waker>>,
    /// What the shell is waiting for.
    children: Mutex<Children>,
    /// Whether no other shell waits for this one, or for the one it's part of.
    is_apart: AtomicBool,
    /// Whether the shell says nothing of what signals end: a command or process substitution
    /// doesn't, as in bash, but a subshell in it does.
    is_silent: AtomicBool,
    /// Whether the shell learned of the end of a child: see [`Self::child_ended`].
    has_waited: AtomicBool,
    /// When the shell waited: see [`Self::last_wait`].
    waits: Mutex<Waits>,
    source: OnceLock<Box<dyn Source>>,
    /// Whether an interrupt ends only the command that the shell is running, not the shell.
    is_session: AtomicBool,
}

/// Whether a shell of this process has [`Signals::is_session`].
static HAS_SESSION: AtomicBool = AtomicBool::new(false);

/// Returns whether this process has a shell that outlives an interrupt, so that what waits for
/// input has to look for one itself.
pub(crate) fn has_session() -> bool {
    HAS_SESSION.load(Ordering::Acquire)
}

thread_local! {
    /// The shells that what runs on this thread is part of, outermost first.
    static WITHIN: RefCell<Within> = RefCell::default();
}

/// The shells some work is part of: a shell, the subshell that one waits for, and so on. The
/// work is told to stop when a signal ends any of them.
///
/// A host that runs part of a command elsewhere, as [`crate::extensions::TaskSpawner`] does,
/// takes it along to learn of that.
#[derive(Clone, Debug, Default)]
pub struct Within(Vec<(Arc<Signals>, Option<u32>)>);

impl Within {
    /// Returns the shells that what runs on this thread is part of.
    pub fn now() -> Self {
        WITHIN.with_borrow(Clone::clone)
    }

    /// Adds other shells the work is part of.
    ///
    /// # Arguments
    ///
    /// * `other` - The others.
    pub fn extend(&mut self, other: Self) {
        self.0.extend(other.0);
    }

    /// Makes these the shells that this thread's work is part of, until the answer is dropped.
    #[must_use]
    pub fn enter(self) -> Before {
        Before(WITHIN.replace(self))
    }

    /// Returns whether a signal has ended one of the shells since the work began.
    pub fn is_told(&self) -> bool {
        self.0.iter().any(|(signals, endings)| {
            endings.is_some_and(|endings| signals.endings.load(Ordering::Acquire) != endings)
                || (signals.has_pending() && signals.ending().is_some())
        })
    }

    /// Waits until [`Self::is_told`]; forever if the work isn't part of any shell.
    pub async fn told(&self) {
        let each = self.0.iter().map(|(signals, endings)| {
            Box::pin(signals.until(move || {
                let is_over = endings
                    .is_some_and(|endings| signals.endings.load(Ordering::Acquire) != endings);
                (is_over || signals.ending().is_some()).then_some(())
            }))
        });
        if self.0.is_empty() {
            std::future::pending::<()>().await;
        } else {
            futures::future::select_all(each).await;
        }
    }
}

/// Returns whether a signal is ending a shell that what runs on this thread is part of. A
/// command that's busy without waiting for anything can ask now and then, and stop.
pub fn is_told_to_stop() -> bool {
    WITHIN.with_borrow(Within::is_told)
}

/// The shells that a thread's work was part of before [`Within::enter`].
pub struct Before(Within);

impl Drop for Before {
    fn drop(&mut self) {
        WITHIN.set(std::mem::take(&mut self.0));
    }
}

/// Marks this thread as running a shell's work, until it's dropped.
struct Entered;

impl Entered {
    fn new(signals: &Arc<Signals>, endings: Option<u32>) -> Self {
        WITHIN.with_borrow_mut(|within| within.0.push((Arc::clone(signals), endings)));
        Self
    }
}

impl Drop for Entered {
    fn drop(&mut self) {
        WITHIN.with_borrow_mut(|within| within.0.pop());
    }
}

impl std::fmt::Debug for Signals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Signals")
            .field("id", &self.id)
            .field("pending", &self.pending)
            .finish_non_exhaustive()
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The bit of `handled` that stands for `signal`; 0 for one that no shell can handle. The last
/// signal, 64, has that of 32, which the C library keeps for itself.
fn bit(signal: TrapSignal) -> u64 {
    if matches!(
        signal,
        TrapSignal::Signal(Signal::SIGKILL | Signal::SIGSTOP)
    ) {
        return 0;
    }
    i32::try_from(signal)
        .ok()
        .map(|number| {
            if number == 64 {
                32
            } else {
                number.unsigned_abs()
            }
        })
        .and_then(|number| 1_u64.checked_shl(number))
        .unwrap_or(0)
}

impl Signals {
    /// Returns the signals of a new subshell of the shell these are for.
    pub(crate) fn for_subshell(self: &Arc<Self>) -> Arc<Self> {
        Arc::new(Self {
            root: Some(Arc::clone(self.root())),
            is_apart: AtomicBool::new(self.is_apart.load(Ordering::Acquire)),
            waits: Mutex::new(*locked(&self.waits)),
            stand_in: Mutex::new(locked(&self.stand_in).of_subshell()),
            ..Self::default()
        })
    }

    /// Returns the signals of the shell that isn't a subshell: those sent to `$$`.
    pub fn root(self: &Arc<Self>) -> &Arc<Self> {
        self.root.as_ref().unwrap_or(self)
    }

    /// Returns the number the shell is known by, calling `make` for it the first time.
    ///
    /// # Arguments
    ///
    /// * `make` - Returns the number to use.
    pub fn id(&self, make: impl FnOnce() -> i64) -> i64 {
        *self.id.get_or_init(make)
    }

    /// Returns the number the shell is known by, if anyone has asked for it.
    pub(crate) fn known_id(&self) -> Option<i64> {
        self.id.get().copied()
    }

    /// Has something stand for the shell until [`Self::is_over`].
    ///
    /// # Arguments
    ///
    /// * `what` - What stands for it.
    pub fn stand_in(&self, what: Arc<dyn StandIn>) {
        *locked(&self.stand_in) = Beside::Own(what);
    }

    /// Notes that the shell is over: nothing stands for it any more.
    pub fn is_over(&self) {
        let stand_in = std::mem::take(&mut *locked(&self.stand_in));
        drop(stand_in);
    }

    /// Notes that the shell learns of the end of something bash runs as a process of its own:
    /// a program, a subshell or a pipeline's stage. Its `CHLD` trap, if any, runs for each.
    pub fn child_ended(&self) {
        self.has_waited.store(true, Ordering::Release);
        self.has_waited_for_children();
        self.substitution_ended();
    }

    /// Notes that the shell learns of the end of a command substitution. Unlike after
    /// [`Self::child_ended`], bash doesn't tell of ended jobs then, and still knows of those that
    /// ended since the substitution began.
    pub(crate) fn substitution_ended(&self) {
        const CHLD: TrapSignal = TrapSignal::Signal(Signal::SIGCHLD);
        locked(&self.waits).paused = Some(Instant::now());
        if self.handles(CHLD) {
            self.send(CHLD);
        }
    }

    /// Notes that the shell has waited for a child until now: bash's shell forgets the jobs then
    /// that were over before.
    pub fn has_waited_for_children(&self) {
        let paused = Some(Instant::now());
        let last = paused.map(|at| Wait { at, paused });
        *locked(&self.waits) = Waits { paused, last };
    }

    /// Notes that the shell starts a command or process substitution now: bash's shell forgets
    /// the jobs then that it knew to be over.
    pub(crate) fn starts_substitution(&self) {
        let mut waits = locked(&self.waits);
        let at = Instant::now();
        waits.last = Some(Wait {
            at,
            paused: waits.paused,
        });
    }

    /// Returns when the shell last ended to wait for a child or started a substitution, if it
    /// ever did.
    pub fn last_wait(&self) -> Option<Wait> {
        locked(&self.waits).last
    }

    /// Returns when the shell last ended to wait for anything, if it ever did.
    pub fn last_pause(&self) -> Option<Instant> {
        locked(&self.waits).paused
    }

    /// Returns whether [`Self::child_ended`] was called since this was last asked.
    pub(crate) fn take_waited(&self) -> bool {
        self.has_waited.swap(false, Ordering::AcqRel)
    }

    /// Notes that the shell waits for children.
    pub(crate) fn wait_for_children(self: &Arc<Self>) -> Waiting {
        locked(&self.children).begin();
        Waiting {
            signals: Arc::clone(self),
            root: None,
            ended_by: None,
            is_program: false,
        }
    }

    /// Notes that the shell waits for a program, with a process that the system signals.
    pub(crate) fn wait_for_program(self: &Arc<Self>) -> Waiting {
        let mut waiting = self.wait_for_children();
        waiting.is_program = true;
        if !self.is_apart.load(Ordering::Acquire)
            && let Some(source) = self.root().source.get()
        {
            source.wait_begins();
            waiting.root = Some(Arc::clone(self.root()));
        }
        waiting
    }

    /// Returns whether the shell leaves a signal to what it's waiting for: an interrupt that it
    /// has no trap for.
    ///
    /// # Arguments
    ///
    /// * `signal` - The signal.
    pub fn leaves_to_children(&self, signal: TrapSignal) -> bool {
        signal == INT && !self.handles(INT) && locked(&self.children).waits > 0
    }

    /// Takes an interrupt that the system sent the process of the shell, and that isn't left to
    /// a program. Returns whether the shell sees to it: if not, it ends the process.
    pub fn interrupt(&self) -> bool {
        if self.handles(INT) {
            self.send(INT);
            return true;
        }
        let is_seen_to = self.handles(TrapSignal::Exit) || self.is_session.load(Ordering::Acquire);
        if is_seen_to {
            self.end_by(INT);
        }
        is_seen_to
    }

    /// Has an interrupt end only the command that the shell is running from now on, and `TERM`
    /// nothing: someone gives it its commands.
    pub(crate) fn begin_session(&self) {
        self.is_session.store(true, Ordering::Release);
        HAS_SESSION.store(true, Ordering::Release);
    }

    /// Has an interrupt end the command that such a shell is running: one ended a program that's
    /// part of it.
    pub fn interrupt_command(&self) {
        if self.is_session.load(Ordering::Acquire) {
            self.end_by(INT);
        }
    }

    /// Returns whether an interrupt ended what such a shell was running or reading, and has the
    /// shell go on.
    pub(crate) fn take_interrupt(&self) -> bool {
        if !self.is_session.load(Ordering::Acquire) {
            return false;
        }
        let is_ending = locked(&self.ending).take_if(|signal| *signal == INT);
        if is_ending.is_some() {
            self.endings.fetch_add(1, Ordering::AcqRel);
        }
        let has_ended = locked(&self.ended_by).take_if(|signal| *signal == INT);
        is_ending.or(has_ended).is_some()
    }

    /// Has a signal end the shell.
    ///
    /// # Arguments
    ///
    /// * `signal` - The signal.
    fn end_by(&self, signal: TrapSignal) {
        locked(&self.ending).get_or_insert(signal);
        self.any.store(true, Ordering::Release);
        self.arrived.notify_waiters();
    }

    /// Sends a signal to the shell. It runs the signal's trap once the command it's running
    /// is done, ends if it has none and the signal would end a process, or does nothing.
    ///
    /// # Arguments
    ///
    /// * `signal` - The signal.
    pub fn send(&self, signal: TrapSignal) {
        self.send_with(signal, false);
    }

    /// Sends a signal to the shell as one of a process group. An interrupt isn't left to what the
    /// shell is waiting for, since that gets it too.
    ///
    /// # Arguments
    ///
    /// * `signal` - The signal.
    pub fn send_to_group(&self, signal: TrapSignal) {
        self.send_with(signal, true);
    }

    /// Sends a signal to the shell.
    ///
    /// # Arguments
    ///
    /// * `signal` - The signal.
    /// * `is_for_group` - Whether what the shell is waiting for gets it too.
    fn send_with(&self, signal: TrapSignal, is_for_group: bool) {
        if self.ignored.load(Ordering::Acquire) & bit(signal) != 0 {
            return;
        }
        if !self.handles(signal) {
            // Bash ignores `QUIT`, but its subshells don't. The same goes for `TERM` in a session.
            let is_ignored = self.root.is_none()
                && (signal == QUIT || signal == TERM && self.is_session.load(Ordering::Acquire));
            let is_left = signal == INT && !is_for_group && locked(&self.children).interrupt();
            if ends_a_process(signal) && !is_ignored && !is_left {
                self.end_by(signal);
            }
            return;
        }
        let mut pending = locked(&self.pending);
        // Bash runs a trap once for however many of a signal arrived meanwhile, except
        // the one for children, which it runs for each.
        if !pending.contains(&signal) || signal == TrapSignal::Signal(Signal::SIGCHLD) {
            pending.push(signal);
        }
        drop(pending);
        self.any.store(true, Ordering::Release);
        self.arrived.notify_waiters();
    }

    /// Returns whether a signal has arrived that the shell hasn't acted on.
    pub fn has_pending(&self) -> bool {
        self.let_arrive();
        self.any.load(Ordering::Acquire)
    }

    /// Has the signals arrive that the system has given the shell's process.
    fn let_arrive(&self) {
        if let Some(source) = self.source.get() {
            source.settle();
        }
    }

    /// Waits until a signal arrives that bash's `wait` stops for, and returns the first: any
    /// but `CHLD`.
    pub async fn arrived(&self) -> TrapSignal {
        self.until(|| self.first_arrived()).await
    }

    /// Waits until there's something that the shell hasn't acted on: see [`Self::has_pending`].
    pub(crate) async fn tells_something(&self) {
        self.until(|| self.has_pending().then_some(())).await;
    }

    /// Returns the signal that [`Self::arrived`] would, if it has arrived.
    pub fn first_arrived(&self) -> Option<TrapSignal> {
        const CHLD: TrapSignal = TrapSignal::Signal(Signal::SIGCHLD);
        self.let_arrive();
        let ending = *locked(&self.ending);
        let first = || locked(&self.pending).iter().copied().find(|s| *s != CHLD);
        ending.or_else(first)
    }

    /// Returns the signal that's ending the shell, if one is, until the shell has begun to
    /// leave.
    pub fn ending(&self) -> Option<TrapSignal> {
        *locked(&self.ending)
    }

    /// Returns the signal that ended the shell, if one did.
    pub fn ended_by(&self) -> Option<TrapSignal> {
        *locked(&self.ended_by)
    }

    /// Returns the signal that is ending the shell or has ended it. Another thread may begin to
    /// leave the shell at any time.
    pub fn ends_by(&self) -> Option<TrapSignal> {
        let ending = locked(&self.ending);
        ending.or_else(|| self.ended_by())
    }

    /// Returns whether a signal ends or has ended the shell, and not only its command.
    pub(crate) fn is_left(&self) -> bool {
        self.ends_by().is_some() && !self.is_session.load(Ordering::Acquire)
    }

    /// Returns whether the shell has a trap for the signal, or ignores it. `EXIT` stands for
    /// the shell's own exit trap.
    ///
    /// # Arguments
    ///
    /// * `signal` - The signal.
    pub fn handles(&self, signal: TrapSignal) -> bool {
        self.handled.load(Ordering::Acquire) & bit(signal) != 0
    }

    /// Returns whether the shell ignores the signal, and so do the programs it starts.
    ///
    /// # Arguments
    ///
    /// * `signal` - The signal.
    pub fn ignores(&self, signal: TrapSignal) -> bool {
        self.ignored.load(Ordering::Acquire) & bit(signal) != 0
    }

    /// Has the shell get the signals that the system sends its process.
    ///
    /// # Arguments
    ///
    /// * `source` - What brings them.
    pub fn listen_to(&self, source: impl Source + 'static) {
        let _ = self.source.set(Box::new(source));
    }

    /// Stops the shell, a job, or has it go on: a stopped one runs nothing of its own, but a
    /// signal still ends it.
    ///
    /// # Arguments
    ///
    /// * `is_held` - Whether it's to stop.
    pub fn hold(&self, is_held: bool) {
        self.is_held.store(is_held, Ordering::Release);
        if !is_held && let Some(waker) = locked(&self.held).take() {
            waker.wake();
        }
    }

    /// Notes what the shell does about a signal.
    ///
    /// # Arguments
    ///
    /// * `signal` - The signal.
    /// * `handler` - The command it runs for it: an empty one ignores it, and without one the
    ///   signal does what it does to any process.
    pub(crate) fn set_handler(&self, signal: TrapSignal, handler: Option<&str>) {
        let bit = bit(signal);
        if bit == 0 {
            return;
        }
        if handler == Some("") {
            self.ignored.fetch_or(bit, Ordering::AcqRel);
        } else {
            self.ignored.fetch_and(!bit, Ordering::AcqRel);
        }
        if handler.is_some() {
            self.handled.fetch_or(bit, Ordering::AcqRel);
        } else {
            self.handled.fetch_and(!bit, Ordering::AcqRel);
        }
        if let Some(source) = self.source.get() {
            source.trap_changed(signal, handler.is_some());
        }
    }

    /// Notes that the shell is a job.
    ///
    /// # Arguments
    ///
    /// * `parent` - The signals of the shell that started it.
    /// * `command_line` - Its command line.
    /// * `folder` - The folder it starts in.
    pub(crate) fn is_job_of(&self, parent: Arc<Self>, command_line: Arc<str>, folder: PathBuf) {
        *locked(&self.job) = Some(JobOf {
            parent,
            command_line,
            folder,
        });
        self.stands_apart();
    }

    /// Notes how the commands of the pipeline ended that is all of the shell, a job.
    ///
    /// # Arguments
    ///
    /// * `commands` - The commands.
    pub(crate) fn note_commands(&self, commands: Vec<(Ending, Arc<str>)>) {
        *locked(&self.commands) = commands;
    }

    /// Notes that no other shell waits for this one: it runs in the background, or another
    /// reads what it writes. An interrupt isn't left to its programs then.
    pub(crate) fn stands_apart(&self) {
        self.is_apart.store(true, Ordering::Release);
    }

    /// Has nothing said if a signal ends the shell, a job that its parent disowned.
    pub fn disown(&self) {
        locked(&self.job).take();
    }

    /// Has the parent of the shell, a job, say that a signal ended it, if one did, once the
    /// command the parent is running is done. It says so once, and as bash not of `TERM`, `INT`
    /// and `PIPE`, nor of a signal that it has a trap for.
    ///
    /// # Arguments
    ///
    /// * `result` - The job's result.
    pub fn report_ended_by(&self, result: &ExecutionResult) {
        let Some(signal) = result.ended_by else {
            return;
        };
        let Some(job) = locked(&self.job).take() else {
            return;
        };
        let parent = job.parent;
        let is_handled = TrapSignal::try_from(signal).is_ok_and(|signal| parent.handles(signal));
        if signal == Signal::SIGTERM as i32 || is_handled || parent.is_silent() || !is_told(signal)
        {
            return;
        }
        let mut ending = Ending::of(result);
        ending.pid = ending.pid.or_else(|| self.known_id());
        let mut commands = std::mem::take(&mut *locked(&self.commands));
        if commands.is_empty() {
            commands.push((ending, Arc::clone(&job.command_line)));
        }
        let ended = EndedJob {
            commands,
            ending,
            command_line: Some(job.command_line),
            folder: Some(job.folder),
        };
        let _pending = locked(&parent.pending);
        locked(&parent.reports).push((Instant::now(), ended));
        parent.any.store(true, Ordering::Release);
    }

    /// Has the shell, a command or process substitution, say nothing of what signals end.
    pub(crate) fn says_nothing(&self) {
        self.is_silent.store(true, Ordering::Release);
    }

    /// Returns whether the shell says nothing of what signals end.
    pub(crate) fn is_silent(&self) -> bool {
        self.is_silent.load(Ordering::Acquire)
    }

    /// Takes what there is to say of jobs whose ends the shell has learned of by now.
    pub(crate) fn take_reports(&self) -> Vec<EndedJob> {
        let paused = self.last_pause();
        let mut reports = locked(&self.reports);
        let is_known = |(at, _): &&(Instant, EndedJob)| {
            paused.is_some_and(|paused| paused > *at) || at.elapsed() >= LEARNS
        };
        let known = reports.iter().take_while(is_known).count();
        reports.drain(..known).map(|(_, job)| job).collect()
    }

    /// Takes the next signal to act on: one that ends the shell first, then by number.
    ///
    /// # Arguments
    ///
    /// * `leaves_children` - Whether to leave the ends of children for later.
    pub(crate) fn take(&self, leaves_children: bool) -> Option<Taken> {
        const CHLD: TrapSignal = TrapSignal::Signal(Signal::SIGCHLD);
        let ending = {
            let mut ending = locked(&self.ending);
            if ending.is_some() {
                *locked(&self.ended_by) = *ending;
            }
            ending.take()
        };
        if let Some(signal) = ending {
            self.endings.fetch_add(1, Ordering::AcqRel);
            return Some(Taken::Ends(signal));
        }
        let mut pending = locked(&self.pending);
        let is_left = |signal: &TrapSignal| leaves_children && *signal == CHLD;
        let first = pending
            .iter()
            .copied()
            .filter(|signal| !is_left(signal))
            .min_by_key(|signal| signal.number());
        let times = pending.iter().filter(|s| Some(**s) == first).count();
        pending.retain(|signal| Some(*signal) != first);
        if pending.iter().all(is_left) && locked(&self.reports).is_empty() {
            self.any.store(false, Ordering::Release);
        }
        drop(pending);
        first.map(|signal| Taken::Runs(signal, times))
    }

    /// Runs a subshell's body until it's done, or a signal ends it.
    ///
    /// # Arguments
    ///
    /// * `body` - Runs the body.
    ///
    /// # Errors
    ///
    /// Returns the body's error.
    pub async fn run<F>(self: &Arc<Self>, body: F) -> Result<ExecutionResult, error::Error>
    where
        F: Future<Output = Result<ExecutionResult, error::Error>>,
    {
        let endings = self.endings.load(Ordering::Acquire);
        self.run_within(body, Some(endings)).await
    }

    /// Runs what goes on after an interrupt that [`Self::take_interrupt`] saw to, until it's done
    /// or a signal ends it.
    ///
    /// # Arguments
    ///
    /// * `body` - Runs it.
    pub(crate) async fn run_session<F>(
        self: &Arc<Self>,
        body: F,
    ) -> Result<ExecutionResult, error::Error>
    where
        F: Future<Output = Result<ExecutionResult, error::Error>>,
    {
        self.run_within(body, None).await
    }

    /// Runs a body until it's done, or a signal ends it.
    ///
    /// # Arguments
    ///
    /// * `body` - Runs the body.
    /// * `endings` - How often signals had ended what the shell was running, unless what they end
    ///   later is no more than a part of the body.
    async fn run_within<F>(
        self: &Arc<Self>,
        body: F,
        endings: Option<u32>,
    ) -> Result<ExecutionResult, error::Error>
    where
        F: Future<Output = Result<ExecutionResult, error::Error>>,
    {
        use futures::FutureExt as _;

        // A host may end a command that's busy in this process by unwinding out of it.
        let mut body = std::pin::pin!(std::panic::AssertUnwindSafe(body).catch_unwind());
        let mut body = std::future::poll_fn(|cx| {
            if self.is_held.load(Ordering::Acquire) {
                *locked(&self.held) = Some(cx.waker().clone());
                // It may have been let go in between.
                if self.is_held.load(Ordering::Acquire) {
                    return std::task::Poll::Pending;
                }
            }
            let _entered = Entered::new(self, endings);
            body.as_mut().poll(cx)
        });
        let ended = self.until(|| self.ending());
        tokio::select! {
            biased;
            result = &mut body => match result {
                Ok(result) => result,
                Err(_) if self.ending().is_some() => Ok(ExecutionResult::success()),
                Err(panic) => std::panic::resume_unwind(panic),
            },
            _ = ended => Ok(ExecutionResult::success()),
        }
    }

    /// Waits until `look` finds something. Listens before it looks, so that nothing that
    /// happens between the two is missed.
    async fn until<T>(&self, look: impl Fn() -> Option<T>) -> T {
        loop {
            let arrived = self.arrived.notified();
            tokio::pin!(arrived);
            arrived.as_mut().enable();
            if let Some(found) = look() {
                return found;
            }
            arrived.await;
        }
    }
}

/// What a shell does about a signal.
pub(crate) enum Taken {
    /// Runs its trap, as many times.
    Runs(TrapSignal, usize),
    /// Ends.
    Ends(TrapSignal),
}

/// Returns the result of a shell that a signal ends.
pub(crate) fn ended(signal: TrapSignal) -> ExecutionResult {
    let mut result = ExecutionResult::new(status_of(signal));
    result.next_control_flow = ExecutionControlFlow::ExitShell;
    result
}

/// Returns whether bash says of a program or subshell that the signal ended it.
///
/// # Arguments
///
/// * `signal` - The signal's number.
pub(crate) const fn is_told(signal: i32) -> bool {
    signal != Signal::SIGINT as i32 && signal != Signal::SIGPIPE as i32
}

/// Returns what `jobs` says of a job that the signal ended.
///
/// # Arguments
///
/// * `signal` - The signal's number.
pub fn text_of(signal: i32) -> Cow<'static, str> {
    /// The first of the real-time signals that programs may use.
    const REAL_TIME: i32 = 34;
    let Ok(known) = Signal::try_from(signal) else {
        return if signal < REAL_TIME {
            std::format!("Signal {signal}").into()
        } else {
            std::format!("Real-time signal {}", signal - REAL_TIME).into()
        };
    };
    Cow::Borrowed(match known {
        Signal::SIGINT => "Interrupt",
        Signal::SIGPIPE => "Broken pipe",
        Signal::SIGHUP => "Hangup",
        Signal::SIGQUIT => "Quit",
        Signal::SIGILL => "Illegal instruction",
        Signal::SIGTRAP => "Trace/breakpoint trap",
        Signal::SIGABRT => "Aborted",
        Signal::SIGBUS => "Bus error",
        Signal::SIGFPE => "Floating point exception",
        Signal::SIGKILL => "Killed",
        Signal::SIGUSR1 => "User defined signal 1",
        Signal::SIGSEGV => "Segmentation fault",
        Signal::SIGUSR2 => "User defined signal 2",
        Signal::SIGALRM => "Alarm clock",
        Signal::SIGTERM => "Terminated",
        Signal::SIGXCPU => "CPU time limit exceeded",
        Signal::SIGXFSZ => "File size limit exceeded",
        Signal::SIGVTALRM => "Virtual timer expired",
        Signal::SIGPROF => "Profiling timer expired",
        Signal::SIGSYS => "Bad system call",
        signal => signal.as_str(),
    })
}

/// Returns the status of a process that a signal ended.
pub fn status_of(signal: TrapSignal) -> u8 {
    u8::try_from(signal.number().saturating_add(128)).unwrap_or(u8::MAX)
}

/// Returns whether a signal ends a process that has no handler for it. One that would stop
/// it does nothing to a shell here, which can't be stopped alone.
const fn ends_a_process(signal: TrapSignal) -> bool {
    match signal {
        TrapSignal::Signal(signal) => !matches!(
            signal,
            Signal::SIGCHLD
                | Signal::SIGCONT
                | Signal::SIGURG
                | Signal::SIGWINCH
                | Signal::SIGSTOP
                | Signal::SIGTSTP
                | Signal::SIGTTIN
                | Signal::SIGTTOU
        ),
        TrapSignal::RealTime(_) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHLD: TrapSignal = TrapSignal::Signal(Signal::SIGCHLD);

    #[test]
    fn a_signal_without_a_trap_ends_the_shell_or_does_nothing() {
        let signals = Signals::default();
        signals.send(CHLD);
        assert!(!signals.has_pending());
        signals.send(TERM);
        assert!(matches!(signals.take(false), Some(Taken::Ends(TERM))));
        assert_eq!(signals.ended_by(), Some(TERM));
    }

    #[test]
    fn a_trap_runs_once_but_for_each_child() {
        let signals = Signals::default();
        signals.set_handler(TERM, Some("trap"));
        signals.set_handler(CHLD, Some("trap"));
        for signal in [CHLD, TERM, CHLD, TERM] {
            signals.send(signal);
        }
        let mut taken = vec![];
        while let Some(Taken::Runs(signal, times)) = signals.take(false) {
            taken.push((signal, times));
        }
        assert_eq!(taken, [(TERM, 1), (CHLD, 2)]);
        assert!(!signals.has_pending());
        signals.send(CHLD);
        assert!(signals.take(true).is_none());
        assert!(
            !signals.has_pending(),
            "it's left for when the next child ends"
        );
        assert!(matches!(signals.take(false), Some(Taken::Runs(CHLD, 1))));
        signals.set_handler(TERM, Some(""));
        signals.send(TERM);
        assert!(!signals.has_pending());
    }

    #[test]
    fn an_interrupt_is_left_to_what_the_shell_waits_for() {
        let signals = Arc::new(Signals::default());
        for (ended_by, ends) in [(None, false), (Some(15), false), (Some(2), true)] {
            let mut waiting = signals.wait_for_children();
            assert!(signals.leaves_to_children(INT));
            signals.send(INT);
            assert!(!signals.has_pending());
            waiting.child_ended(ended_by);
            drop(waiting);
            assert_eq!(signals.ending() == Some(INT), ends, "{ended_by:?}");
        }
        let signals = Arc::new(Signals::default());
        signals.send(INT);
        assert_eq!(signals.ending(), Some(INT), "it waits for nothing");
    }

    #[test]
    fn an_interrupt_of_an_earlier_wait_is_forgotten() {
        let signals = Arc::new(Signals::default());
        let waiting = signals.wait_for_children();
        signals.send(INT);
        drop(waiting);
        signals.wait_for_children().child_ended(Some(2));
        assert_eq!(signals.ending(), None);
    }

    #[test]
    fn an_interrupt_of_the_process_is_left_to_programs_in_the_foreground() {
        struct Told(Arc<Mutex<Vec<String>>>);
        impl Source for Told {
            fn trap_changed(&self, signal: TrapSignal, is_set: bool) {
                locked(&self.0).push(format!("{signal} {is_set}"));
            }
            fn wait_begins(&self) {
                locked(&self.0).push("begins".to_owned());
            }
            fn wait_ends(&self, ended_by: Option<i32>) -> bool {
                locked(&self.0).push(format!("ends {ended_by:?}"));
                ended_by == Some(2)
            }
        }
        let main = Arc::new(Signals::default());
        let told = Arc::default();
        main.listen_to(Told(Arc::clone(&told)));
        let job = main.for_subshell();
        job.stands_apart();
        drop(job.for_subshell().wait_for_program());
        drop(main.for_subshell().wait_for_program());
        assert_eq!(*locked(&told), ["begins", "ends None"]);
        assert!(!main.interrupt(), "nothing sees to it");
        main.for_subshell().wait_for_program().child_ended(Some(2));
        assert_eq!(main.ending(), Some(INT));
        main.set_handler(INT, Some("x"));
        assert!(main.interrupt());
        main.set_handler(INT, None);
        assert_eq!(locked(&told)[4..], ["SIGINT true", "SIGINT false"]);
    }

    #[test]
    fn only_subshells_heed_quit() {
        let main = Arc::new(Signals::default());
        let subshell = main.for_subshell();
        main.send(QUIT);
        subshell.send(QUIT);
        assert_eq!((main.ending(), subshell.ending()), (None, Some(QUIT)));
    }

    #[tokio::test]
    async fn a_held_shell_runs_nothing_until_it_goes_on_or_ends() {
        let signals = Arc::new(Signals::default());
        let ran = AtomicBool::new(false);
        let body = async {
            ran.store(true, Ordering::Release);
            Ok(ExecutionResult::new(3))
        };
        signals.hold(true);
        let mut run = std::pin::pin!(signals.run(body));
        assert!(futures::poll!(run.as_mut()).is_pending());
        assert!(!ran.load(Ordering::Acquire));
        signals.hold(false);
        assert_eq!(
            run.await.map(|result| u8::from(result.exit_code)).ok(),
            Some(3)
        );

        signals.hold(true);
        let mut run = std::pin::pin!(signals.run(std::future::pending()));
        assert!(futures::poll!(run.as_mut()).is_pending());
        signals.send(TERM);
        assert!(run.await.is_ok());
        assert_eq!(signals.ending(), Some(TERM));
    }
}
