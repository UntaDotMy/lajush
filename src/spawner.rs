//! The shell's task spawner: every task the shell starts runs on tokio's blocking pool, never on an async worker thread. Jobs, coprocesses, process substitutions, subshells, pipeline stages and command substitutions are shell work that can be busy without yielding: on the few async threads, two busy background jobs would starve the foreground's timers and I/O and any further job (D-2, #24). On the blocking pool the operating system preempts them.
//! Admission is fail-fast: at most [`crate::config::MAX_SHELL_TASKS`] shell tasks per spawner family (one worker, or one standalone shell), below the runtime's ceiling, so that other blocking work keeps headroom. A task past the cap is rejected at once with an error handle, never queued, for a parent can hold a permit while it waits for a child; its future is dropped immediately, which releases the pipes and shell clones it held even if nobody awaits the handle.

use std::collections::HashMap;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;

use brush_core::extensions::TaskSpawner;
use brush_core::openfiles::OpenFile;
use brush_core::signals::{Signals, Within};
use brush_core::tasks::TaskHandle;

use crate::background::{self, Beside, Ends, Work};
use crate::config;
use crate::driver::Helper;
use crate::stop::Here;

/// Starts brush's tasks on the blocking pool under one shared admission
/// cap. Clones share the cap: a worker's template shell and every request
/// shell cloned from it admit against the same count, so background work
/// left by one request counts against the next.
pub struct ShellTaskSpawner {
    inner: Arc<Admission>,
    /// The statuses of jobs this shell has waited for, by ID, for `wait` to answer again.
    waited: Mutex<HashMap<i64, u8>>,
    /// The process substitutions of this shell that are not over, and the newest one.
    beside: Mutex<Vec<Arc<Work>>>,
}

impl Clone for ShellTaskSpawner {
    /// A shell that is made from another has none of its jobs.
    fn clone(&self) -> Self {
        Self::of(Arc::clone(&self.inner))
    }
}

struct Admission {
    cap: usize,
    /// Tasks admitted and not yet finished, including any still queued
    /// on the blocking pool: the permit is taken before dispatch.
    active: AtomicUsize,
    /// Set when the shell's engine is stopped for good (the MCP core's in-process shell, [`crate::core_shell`]): a task ends where it waits or next looks ([`crate::stop`]) instead of running its next command, and no new task is admitted.
    /// `None` where a process ends the shell instead (the worker, the single-process run), so nothing there changes.
    stop: Option<Arc<StopGate>>,
    /// The blocking-pool threads running admitted tasks, named so a
    /// stopped engine can lower their priority (see `stop`).
    threads: Option<Arc<Mutex<Vec<u64>>>>,
    /// Sees to the runtime while the shell's own thread is busy; `None` where other threads do.
    helper: Option<Arc<Helper>>,
}

/// A task thread's place in the registry, removed when the task ends.
struct ThreadPlace {
    threads: Arc<Mutex<Vec<u64>>>,
    id: u64,
}

impl Drop for ThreadPlace {
    fn drop(&mut self) {
        let mut threads = self.threads.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(place) = threads.iter().position(|id| *id == self.id) {
            threads.remove(place);
        }
    }
}

/// One admitted task's place, released when the task's closure ends,
/// panic included.
struct Permit {
    admission: Arc<Admission>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let previous = self.admission.active.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(previous > 0, "admission permit released twice");
    }
}

impl Default for ShellTaskSpawner {
    fn default() -> Self {
        Self::new(config::DEFAULT_SHELL_TASKS)
    }
}

impl ShellTaskSpawner {
    /// A spawner for a shell that ends with its process. @param cap: how many shell tasks it admits at once.
    pub fn new(cap: usize) -> Self {
        assert!((1..=config::MAX_SHELL_TASKS).contains(&cap), "shell task cap {cap} out of range");
        Self::of(Arc::new(Admission { cap, active: AtomicUsize::new(0), stop: None, threads: None, helper: None }))
    }

    /// The spawner of a shell that has started nothing yet. @param inner: admits its tasks.
    fn of(inner: Arc<Admission>) -> Self {
        Self { inner, waited: Mutex::default(), beside: Mutex::default() }
    }

    /// A spawner for a shell that must be stoppable without ending the process. @param cap: how many shell tasks it admits at once.
    /// @param stop: once set, drops every admitted task that yields and admits no more. @param threads: gets the threads tasks run on. @param helper: of the shell's runtime.
    pub(crate) fn with_stop(cap: usize, stop: Arc<StopGate>, threads: Arc<Mutex<Vec<u64>>>, helper: Arc<Helper>) -> Self {
        assert!((1..=config::MAX_SHELL_TASKS).contains(&cap), "shell task cap {cap} out of range");
        Self::of(Arc::new(Admission { cap, active: AtomicUsize::new(0), stop: Some(stop), threads: Some(threads), helper: Some(helper) }))
    }

    /// A spawner for a shell that a command starts: what stops the command stops its tasks. @param here: what the command's thread does. @param helper: of the shell's runtime.
    pub(crate) fn within(here: &Here, helper: Arc<Helper>) -> Self {
        let gate = here.gate.clone();
        let inner =
            Admission { cap: config::DEFAULT_SHELL_TASKS, active: AtomicUsize::new(0), stop: gate, threads: None, helper: Some(helper) };
        Self::of(Arc::new(inner))
    }

    /// Notes how a job went. @param id: the job's ID. @param status: its status.
    pub(crate) fn remember(&self, id: i64, status: u8) {
        self.waited.lock().unwrap_or_else(PoisonError::into_inner).insert(id, status);
    }

    /// How a job went that was waited for before. @param id: the job's ID.
    pub(crate) fn remembered(&self, id: i64) -> Option<u8> {
        self.waited.lock().unwrap_or_else(PoisonError::into_inner).get(&id).copied()
    }

    /// Forgets how jobs went, as bash does after a `wait` for all of them.
    pub(crate) fn forget(&self) {
        self.waited.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    /// The process substitutions of this shell that may not be over.
    pub(crate) fn beside(&self) -> Vec<Arc<Work>> {
        self.beside.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Adds a process substitution. Of the earlier ones that are over, the statuses stay for those whose ID was asked for. @param work: it.
    fn add_beside(&self, work: Arc<Work>) {
        let mut beside = self.beside.lock().unwrap_or_else(PoisonError::into_inner);
        beside.retain(|earlier| {
            if earlier.is_over()
                && let Some(id) = earlier.given_id()
            {
                self.remember(id, earlier.outcome().0);
            }
            !earlier.is_over()
        });
        beside.push(work);
    }

    /// Whether this spawner's engine has been stopped for good.
    fn stopped(&self) -> bool {
        self.inner.stop.as_ref().is_some_and(|stop| stop.is_stopped())
    }

    /// Shell tasks admitted and not yet finished. The worker adds this to
    /// the runtime's async task count for its background-work accounting:
    /// blocking-pool tasks are not async tasks, so neither count alone
    /// sees all the work left running.
    pub fn active_count(&self) -> usize {
        self.inner.active.load(Ordering::Acquire)
    }

    /// Takes a permit if one is free; never waits. @param is_waited_for: whether a command that runs already waits for the task, which so adds no work of its own and gets one in any case.
    fn try_acquire(&self, is_waited_for: bool) -> Option<Permit> {
        // @param active: how many there are.
        let one_more = |active| (is_waited_for || active < self.inner.cap).then_some(active + 1);
        self.inner.active.try_update(Ordering::AcqRel, Ordering::Acquire, one_more).ok()?;
        Some(Permit { admission: Arc::clone(&self.inner) })
    }

    /// Runs `work` on the blocking pool if admitted. On rejection the work is dropped here, at once, and the cap is returned for the error message.
    /// @param work: it. @param is_waited_for: as for [`Self::try_acquire`].
    fn dispatch<T>(&self, work: impl FnOnce() -> T + Send + 'static, is_waited_for: bool) -> Result<tokio::task::JoinHandle<T>, usize>
    where
        T: Send + 'static,
    {
        if self.stopped() {
            drop(work);
            return Err(self.inner.cap);
        }
        let Some(permit) = self.try_acquire(is_waited_for) else {
            drop(work);
            return Err(self.inner.cap);
        };
        crate::driver::start();
        let threads = self.inner.threads.clone();
        Ok(tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _place = threads.map(|threads| {
                let id = crate::job::current_thread_id();
                threads.lock().unwrap_or_else(PoisonError::into_inner).push(id);
                ThreadPlace { threads, id }
            });
            work()
        }))
    }

    /// The handle of a task that does not start: an error each time it is asked. @param why: what the shell says of it; none where the engine has stopped.
    fn refused<T>(why: Option<String>) -> TaskHandle<T> {
        TaskHandle::from_future(std::future::poll_fn(move |_| {
            let kind = why.clone().map_or(brush_core::ErrorKind::Interrupted, |why| {
                brush_core::ErrorKind::TaskError(Box::new(std::io::Error::new(std::io::ErrorKind::ResourceBusy, why)))
            });
            Poll::Ready(Err(kind.into()))
        }))
    }

    /// Drives a shell future on the blocking pool, where a stretch that never yields holds only its own thread. It looks first whether it is to stop, for the end of a program may wake it at that moment, and a
    /// job that a signal ended tells its other parts nothing, for they would report it. @param future: it. @param work: its job. @param whole: whether it is all of it, and so goes on beside what the shell does next.
    fn dispatch_future<F>(&self, future: F, work: Option<Arc<Work>>, whole: bool) -> TaskHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let runtime = tokio::runtime::Handle::current();
        let within = if whole { Within::default() } else { Within::now() };
        let here = Here { work: work.clone(), gate: self.inner.stop.clone(), within };
        if whole && let Some(helper) = &self.inner.helper {
            helper.goes_apart();
        }
        let helper = self.inner.helper.clone();
        let is_waited_for = !whole && work.as_ref().is_some_and(|work| work.is_timed());
        let (job, part) = if whole { (work.clone(), None) } else { (None, Some(here.clone())) };
        let ends = job.clone().map(Ends);
        let run = move || {
            let _ends = ends;
            here.run(future, |whole| match helper {
                Some(helper) => runtime.block_on(helper.watch(whole)),
                None => runtime.block_on(whole),
            })
        };
        let handle = match self.dispatch(run, is_waited_for) {
            Ok(join) => TaskHandle::from_future(async move {
                let mut join = std::pin::pin!(join);
                let mut silent = false;
                let done = std::future::poll_fn(|cx| {
                    if silent {
                        return Poll::Pending;
                    }
                    let done = join.as_mut().poll(cx);
                    silent = matches!(done, Poll::Ready(Ok(None))) && part.as_ref().is_some_and(Here::is_ended);
                    if silent { Poll::Pending } else { done }
                });
                match done.await.map_err(join_error)? {
                    Some(output) => Ok(output),
                    None => Err(brush_core::ErrorKind::Interrupted.into()),
                }
            }),
            Err(cap) => {
                let why = (!self.stopped()).then(|| format!("lajush: too many concurrent shell tasks (limit: {cap}); task not started"));
                if let (Some(job), Some(why)) = (&job, &why) {
                    job.refuse(why.clone());
                }
                Self::refused(why)
            }
        };
        match job {
            Some(job) => handle.with_info(Arc::new(background::Known(job))),
            None => handle,
        }
    }
}

/// Leaves a runtime as it is, for a process that ends next: stopping it would fail the `sleep`
/// of a job left behind, which then runs its next command. @param runtime: the shell's.
pub fn leave_runtime(runtime: tokio::runtime::Runtime) {
    std::mem::forget(runtime);
}

/// How often [`finish_in_background`] looks whether the work is done.
const WORK_POLL: std::time::Duration = std::time::Duration::from_millis(50);

/// Ends the runtime of a shell that is done, in a process that lives on, once its background work has ended.
/// @param runtime: the shell's; @param spawner: admitted its tasks.
pub(crate) fn finish_in_background(runtime: tokio::runtime::Runtime, spawner: ShellTaskSpawner) {
    if crate::exec_core::background_work(runtime.metrics().num_alive_tasks(), &spawner) == 0 {
        return runtime.shutdown_background();
    }
    std::thread::spawn(move || {
        runtime.block_on(async {
            while crate::exec_core::background_work(tokio::runtime::Handle::current().metrics().num_alive_tasks(), &spawner) > 0 {
                tokio::time::sleep(WORK_POLL).await;
            }
        });
        runtime.shutdown_background();
    });
}

/// An engine's stop signal: a flag tasks can poll and a notification
/// that wakes them the moment it is set. The notification is the
/// point: polling lost the race against an external child being
/// killed, which woke its shell task into its next command before
/// the poll looked again (a timed-out command's background subshell
/// ran on). `notify_waiters` wakes every task waiting now; a task
/// that arrives later sees the flag first.
pub(crate) struct StopGate {
    stopped: AtomicBool,
    notify: tokio::sync::Notify,
}

impl StopGate {
    pub(crate) fn new() -> Self {
        Self { stopped: AtomicBool::new(false), notify: tokio::sync::Notify::new() }
    }

    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub(crate) async fn wait(&self) {
        loop {
            // Register before looking, so a stop between the look
            // and the wait still wakes this task.
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_stopped() {
                return;
            }
            notified.await;
        }
    }
}

/// What the shell is told of a task that did not end by itself. @param err: how it ended.
fn join_error(err: tokio::task::JoinError) -> brush_core::Error {
    if err.is_panic() {
        drop(err.into_panic());
        return brush_core::ErrorKind::TaskError(Box::new(Panicked)).into();
    }
    brush_core::ErrorKind::TaskError(Box::new(err)).into()
}

/// A shell task that panicked, for the task error its waiter gets.
#[derive(Debug)]
struct Panicked;

impl std::fmt::Display for Panicked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a shell task panicked")
    }
}

impl std::error::Error for Panicked {}

/// Runs a job or a process substitution, and has its work know how it went. @param future: what it does. @param work: its work.
async fn noted<F>(future: F, work: Arc<Work>) -> F::Output
where
    F: Future<Output = Result<brush_core::ExecutionResult, brush_core::Error>>,
{
    let result = future.await;
    work.went(&result);
    result
}

impl TaskSpawner for ShellTaskSpawner {
    /// @param future: a job of its own.
    fn spawn<F>(&self, future: F) -> TaskHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.dispatch_future(future, Some(Work::start(background::Shape::default(), Arc::default(), None)), true)
    }

    /// Leaves the shell here if it was told to stop, before the command so much as makes a file: a program that the stop ended may just have woken it.
    fn command_begins(&self) {
        crate::stop::check();
    }

    /// What the shell runs now may read what the other parts write, and their programs are to be seen ending meanwhile.
    fn runs_beside_others(&self) {
        if let Some(helper) = &self.inner.helper {
            helper.goes_apart();
        }
    }

    /// @param future: the job. @param shell: starts it. @param command_line: its text. @param signals: those of the job's own shell.
    fn spawn_job<F, SE>(
        &self,
        future: F,
        shell: &brush_core::Shell<SE>,
        command_line: &str,
        signals: &Arc<Signals>,
    ) -> TaskHandle<F::Output>
    where
        F: Future<Output = Result<brush_core::ExecutionResult, brush_core::Error>> + Send + 'static,
        SE: brush_core::extensions::ShellExtensions,
    {
        let mut shape = crate::jobs::shape(shell, command_line);
        shape.is_group = shell.options().enable_job_control;
        let work = Work::start(shape, Arc::clone(signals), None);
        self.dispatch_future(noted(future, Arc::clone(&work)), Some(work), true)
    }

    /// Tells of the jobs that ended meanwhile, as bash does under job control. @param shell: the shell. @param params: where its errors go.
    fn pipeline_ended<SE: brush_core::extensions::ShellExtensions>(
        &self,
        shell: &mut brush_core::Shell<SE>,
        params: &brush_core::ExecutionParameters,
    ) {
        let shell: &mut dyn std::any::Any = shell;
        let Some(shell) = shell.downcast_mut::<crate::engine::Shell>() else { return };
        let lines = crate::jobs::clean(shell);
        if !lines.is_empty() {
            let _ = params.stderr(shell).write_all(lines.as_bytes());
        }
    }

    /// Takes jobs that are over off the list, so that the next one can have their numbers, and says so if that one was refused. @param shell: the shell. @param params: where its errors go. @param job: the new job.
    fn job_begins<SE: brush_core::extensions::ShellExtensions>(
        &self,
        shell: &mut brush_core::Shell<SE>,
        params: &brush_core::ExecutionParameters,
        job: &brush_core::jobs::Job,
    ) {
        if let Some(why) = job.info().and_then(background::work_of).and_then(|work| work.refusal()) {
            let _ = writeln!(params.stderr(shell), "{}: {why}", job.command_line);
        }
        let shell: &mut dyn std::any::Any = shell;
        if let Some(shell) = shell.downcast_mut::<crate::engine::Shell>() {
            crate::jobs::tidy(shell);
        }
    }

    /// @param future: the substitution. @param shell: starts it. @param command: its text. @param signals: those of its own shell. @param input: what `>(…)` reads from.
    fn spawn_substitution<F, SE>(
        &self,
        future: F,
        shell: &brush_core::Shell<SE>,
        command: &str,
        signals: &Arc<Signals>,
        input: Option<&OpenFile>,
    ) -> TaskHandle<F::Output>
    where
        F: Future<Output = Result<brush_core::ExecutionResult, brush_core::Error>> + Send + 'static,
        SE: brush_core::extensions::ShellExtensions,
    {
        let beside = match input {
            Some(OpenFile::PipeReader(input)) => Beside::Reads(Arc::downgrade(input)),
            _ => Beside::Writes,
        };
        let work = Work::start(crate::jobs::shape(shell, command), Arc::clone(signals), Some(beside));
        self.add_beside(Arc::clone(&work));
        self.dispatch_future(noted(future, Arc::clone(&work)), Some(work), true)
    }

    /// @param signals: those of the subshell.
    fn subshell_id(&self, signals: &Arc<Signals>) -> Option<i64> {
        Some(background::subshell_id(signals))
    }

    /// It is admitted and dispatched now, so that the caller may go on at once. @param future: a part of the job that this thread does, if it does one.
    fn spawn_blocking<F>(&self, future: F) -> impl Future<Output = TaskHandle<F::Output>> + Send + use<F>
    where
        F: Future + Send + 'static,
        F::Output: Send + Sync + 'static,
    {
        std::future::ready(self.dispatch_future(future, background::current(), false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(config::MAX_BLOCKING_THREADS)
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn cloned_spawners_share_admission() {
        let first = ShellTaskSpawner::new(1);
        let second = first.clone();
        let permit = first.try_acquire(false).unwrap();
        assert_eq!(second.active_count(), 1);
        assert!(second.try_acquire(false).is_none());
        drop(second.try_acquire(true).expect("what a command waits for is no more work"));
        assert_eq!(second.active_count(), 1);
        drop(permit);
        assert_eq!(second.active_count(), 0);
        assert!(second.try_acquire(false).is_some());
    }

    #[test]
    fn separate_spawners_admit_independently() {
        let first = ShellTaskSpawner::new(1);
        let second = ShellTaskSpawner::new(1);
        let _permit = first.try_acquire(false).unwrap();
        assert!(second.try_acquire(false).is_some(), "no process-global admission state");
    }

    #[test]
    fn rejection_drops_the_work_at_once() {
        let spawner = ShellTaskSpawner::new(1);
        let _permit = spawner.try_acquire(false).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let result = spawner.dispatch(move || drop(tx), false);
        assert_eq!(result.err(), Some(1));
        assert!(
            matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)),
            "rejected work released its captures immediately"
        );
    }

    #[test]
    fn a_panicking_task_releases_its_permit() {
        let spawner = ShellTaskSpawner::new(1);
        runtime().block_on(async {
            let join = spawner.dispatch(|| -> () { panic!("intentional task panic") }, false).unwrap();
            assert!(join.await.unwrap_err().is_panic());
        });
        assert_eq!(spawner.active_count(), 0);
        assert!(spawner.try_acquire(false).is_some());
    }

    #[test]
    fn a_detached_task_holds_its_permit_until_it_ends() {
        let spawner = ShellTaskSpawner::new(1);
        let (release, wait) = std::sync::mpsc::channel::<()>();
        runtime().block_on(async {
            let handle = spawner.spawn(async move {
                let _ = wait.recv();
                42
            });
            drop(handle);
            assert_eq!(spawner.active_count(), 1, "dropping the handle does not free the permit");
            assert!(spawner.try_acquire(false).is_none());
            release.send(()).unwrap();
            for _ in 0..200 {
                if spawner.active_count() == 0 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        });
        assert_eq!(spawner.active_count(), 0, "the permit is freed when the task ends");
    }

    #[test]
    fn a_thousand_short_tasks_leak_no_permits() {
        let spawner = ShellTaskSpawner::new(4);
        runtime().block_on(async {
            for _ in 0..250 {
                let mut handles = Vec::new();
                for _ in 0..4 {
                    handles.push(spawner.spawn(async { 42 }));
                }
                for handle in handles {
                    assert_eq!(handle.await.unwrap(), 42);
                }
                assert_eq!(spawner.active_count(), 0);
            }
        });
    }

    /// Tasks that never wait and never look whether they are to stop leave the timers alone.
    #[test]
    fn busy_tasks_do_not_starve_the_runtime_timer() {
        let spawner = ShellTaskSpawner::new(config::DEFAULT_SHELL_TASKS);
        runtime().block_on(async {
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let mut busy = Vec::new();
            for _ in 0..8 {
                let stop = Arc::clone(&stop);
                busy.push(spawner.spawn(async move {
                    while !stop.load(Ordering::Relaxed) {
                        std::hint::spin_loop();
                    }
                }));
            }
            let start = std::time::Instant::now();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            assert!(start.elapsed() < std::time::Duration::from_secs(1), "timer starved: {:?}", start.elapsed());
            assert_eq!(spawner.active_count(), 8);
            stop.store(true, Ordering::Relaxed);
            for handle in busy {
                handle.await.unwrap();
            }
            assert_eq!(spawner.active_count(), 0);
        });
    }

    #[test]
    fn a_rejected_future_errors_when_awaited() {
        let spawner = ShellTaskSpawner::new(1);
        let _permit = spawner.try_acquire(false).unwrap();
        runtime().block_on(async {
            let handle = spawner.spawn(async { 42 });
            let err = handle.await.unwrap_err();
            assert!(format!("{err:?}").contains("too many concurrent shell tasks") || format!("{err}").contains("task"), "{err}");
        });
    }
}
