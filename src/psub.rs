//! Starts programs for the shell, and knows those it started. What a Windows program cannot open, the names of devices and pipes, is seen to first ([`names`]); elsewhere a program gets the pipes of `<(…)` and `>(…)` open under the numbers that its arguments name, as bash gives them.

#[cfg(windows)]
mod names;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use brush_core::extensions::{DefaultProcessLauncher, ProcessLauncher};
#[cfg(windows)]
use brush_core::processes::ProcessWaitResult;
use brush_core::processes::{ChildProcess, LaunchRequest, ProcessGroup};
use brush_core::scripts::Interpreter;

use crate::background::{self, Work};

/// The programs one in-process shell engine started. On Windows each is put in a kill-on-close job of the engine's own as soon as it starts, so everything it starts from then on is in the job too, but not what it started in the moment before. On Unix they share a process group of the engine's own and each is recorded by pid and start time; ending the containment kills them, their descendants and what is left of the group.
/// The shell itself is in the core process, and ending that would end the core. A daemon (Unix), which left its parent and the group, goes on after its command, as under bash, and ends with the server ([`crate::orphans`]).
pub(crate) struct Containment {
    /// The engine's job (Windows). Unix has no job a process can be put
    /// in after it starts, so the recorded pids are the containment.
    #[cfg(windows)]
    job: Option<crate::job::Job>,
    /// Programs started, by pid and start time, pruned as they end.
    pids: Mutex<Vec<(u32, Option<u64>)>>,
    /// The process group they share.
    #[cfg(target_os = "linux")]
    group: crate::orphans::Group,
    /// Set once the engine is stopped for good: no program starts after
    /// it, and what is running is ended.
    stopped: AtomicBool,
}

/// The containments of this process.
#[cfg(unix)]
static ALL: Mutex<Vec<std::sync::Weak<Containment>>> = Mutex::new(Vec::new());

/// Ends every program that the shells of this process started, for a process that is about to end itself.
#[cfg(unix)]
pub(crate) fn end_all() {
    let all = ALL.lock().unwrap_or_else(PoisonError::into_inner).clone();
    all.iter().filter_map(std::sync::Weak::upgrade).for_each(|containment| containment.terminate());
    crate::orphans::end();
}

impl Containment {
    pub(crate) fn new() -> std::io::Result<Arc<Self>> {
        let made = Arc::new(Self {
            #[cfg(windows)]
            job: Some(crate::job::Job::new()?),
            pids: Mutex::new(Vec::new()),
            #[cfg(target_os = "linux")]
            group: crate::orphans::Group::default(),
            stopped: AtomicBool::new(false),
        });
        #[cfg(unix)]
        {
            let mut all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
            all.retain(|containment| containment.strong_count() > 0);
            all.push(Arc::downgrade(&made));
        }
        Ok(made)
    }

    /// A containment that contains nothing and refuses every program:
    /// for an engine whose job could not be made, which therefore
    /// never runs a command at all.
    pub(crate) fn uncontained() -> Self {
        Self {
            #[cfg(windows)]
            job: None,
            pids: Mutex::new(Vec::new()),
            #[cfg(target_os = "linux")]
            group: crate::orphans::Group::default(),
            stopped: AtomicBool::new(true),
        }
    }

    /// Whether the engine has been stopped for good.
    pub(crate) fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Takes a program that just started into the containment, before the shell is told that it exists: the window in which it can start something outside the job is as small as the spawn itself leaves.
    /// @param pid: its process ID.
    fn register(&self, pid: u32) {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            let _ = job.assign_pid(pid);
        }
        let start = crate::orphans::start_of(pid);
        self.pids.lock().unwrap_or_else(PoisonError::into_inner).push((pid, start));
        if self.stopped() {
            // Stopped while the program was starting: it must not run on.
            self.terminate();
        }
    }

    /// Whether any program the shell started is still running: work
    /// left behind, as a worker's job holding a new process was.
    pub(crate) fn has_live(&self) -> bool {
        #[cfg(windows)]
        if self.job.as_ref().is_some_and(|job| job.active_processes().is_ok_and(|n| n > 0)) {
            return true;
        }
        let mut pids = self.pids.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(unix)]
        pids.retain(|&(pid, start)| live(pid, start) || !crate::job::left_in_groups(&[(pid, start)]).is_empty());
        #[cfg(windows)]
        pids.retain(|(pid, start)| live(*pid, *start));
        #[cfg(target_os = "linux")]
        if pids.is_empty() && !self.group.left().is_empty() {
            return true;
        }
        !pids.is_empty()
    }

    /// The programs whose work shows whether the engine's command goes on: those in its job, or off Windows all that this process and what it started have running.
    pub(crate) fn programs(&self) -> Vec<u32> {
        #[cfg(windows)]
        return self.job.as_ref().and_then(|job| job.process_ids().ok()).unwrap_or_default();
        #[cfg(unix)]
        crate::job::programs()
    }

    /// Ends every program still running, with what each started and what is left of their groups, and refuses new ones. Safe to call again: a program registered after the first call ends itself through `register`.
    /// A recorded program counts only while it is still itself, for the pid of a dead one may have been used again.
    pub(crate) fn terminate(&self) {
        self.stopped.store(true, Ordering::Release);
        #[cfg(windows)]
        if let Some(job) = &self.job {
            let _ = job.terminate(1);
        }
        let pids = self.pids.lock().unwrap_or_else(PoisonError::into_inner).clone();
        #[cfg(unix)]
        {
            let mut roots: Vec<u32> = pids.iter().filter(|(pid, start)| live(*pid, *start)).map(|(pid, _)| *pid).collect();
            roots.extend(crate::job::left_in_groups(&pids));
            #[cfg(target_os = "linux")]
            roots.extend(self.group.left());
            crate::job::with_descendants(roots).into_iter().for_each(crate::job::kill_process);
        }
        #[cfg(windows)]
        for (pid, start) in pids {
            // The job already ended what was in it; this ends a program
            // that could not be put in it. The start time keeps a
            // reused pid from being ended in its place.
            if live(pid, start) {
                let _ = crate::job::terminate_process(pid, 1);
            }
        }
    }
}

impl Drop for Containment {
    fn drop(&mut self) {
        // The backstop: an engine dropped without being stopped still
        // ends what its shell started, as dropping a worker's job did.
        self.terminate();
    }
}

/// Whether a process still runs. @param pid: its ID, which another may have by now.
/// @param start: when it started; where that could not be read, any process of this ID counts as it.
pub(crate) fn live(pid: u32, start: Option<u64>) -> bool {
    crate::job::process_alive(pid) && start.is_none_or(|start| crate::job::process_start_time(pid) == Some(start))
}

/// Starts programs as brush does, but for the names in their arguments (see the module documentation). A launcher with a [`Containment`] is one in-process engine's: every program it starts is contained.
#[derive(Clone, Default)]
pub struct Launcher {
    containment: Option<Arc<Containment>>,
    /// Whether `exec` may put a program in this process's place. Only where the shell is all there is to the process: elsewhere the program runs as a child, and the shell ends after it.
    replaces: bool,
    /// Whether the last program may do so where `exec` may not: see [`crate::forked`].
    #[cfg(target_os = "linux")]
    is_copy: bool,
}

impl Launcher {
    /// For the shell of a copy of this process.
    #[cfg(target_os = "linux")]
    pub(crate) fn of_copy() -> Self {
        Self { is_copy: true, ..Self::default() }
    }

    /// For a shell that is all there is to its process.
    pub(crate) fn whole_process() -> Self {
        Self { replaces: true, ..Self::default() }
    }

    /// Sends a signal to every program that still runs. @param signal: the signal.
    pub(crate) fn signal(&self, signal: i32) {
        for (pid, start) in self.containment.iter().flat_map(|c| c.pids.lock().unwrap_or_else(PoisonError::into_inner).clone()) {
            if live(pid, start) {
                let _ = crate::kill::deliver(pid.into(), signal);
            }
        }
    }

    /// A launcher that contains what it starts. @param containment: where to.
    pub(crate) fn with_containment(containment: Arc<Containment>) -> Self {
        Self { containment: Some(containment), ..Self::default() }
    }

    /// Starts a program as brush does, and takes it into the containment when there is one, in a group that is not the server's: that is also the group of the agent's client, and a script's `trap 'kill 0' EXIT` would end both.
    /// If its job is over by then, nothing ever hears that the program ended, so that the job does not go on to its next command. @param request: the program. @param work: the job that starts it, which `kill` may end.
    fn start(&self, request: LaunchRequest, work: Option<&Arc<Work>>) -> Result<ChildProcess, std::io::Error> {
        if self.containment.as_ref().is_some_and(|c| c.stopped()) {
            return Err(std::io::Error::other("lajush: the shell has stopped"));
        }
        #[cfg(windows)]
        crate::job::share_hidden_console();
        #[cfg(target_os = "linux")]
        let (place, request) = {
            let mut request = request;
            crate::timeout::set_apart(&mut request);
            let place = match &self.containment {
                Some(containment) if request.process_group == ProcessGroup::Inherit => Some(containment.group.enter()?),
                _ => None,
            };
            if let Some(place) = &place {
                request.process_group = ProcessGroup::Placed(place.id);
            }
            (place, request)
        };
        let leads = matches!(request.process_group, ProcessGroup::New { .. });
        let joins = if let ProcessGroup::Join(group) = request.process_group { u32::try_from(group).ok() } else { None };
        #[cfg(windows)]
        let sleeps = crate::sleep::asked_of(&request);
        // @param child: the program, if it started.
        let id = |child: &std::io::Result<ChildProcess>| u32::try_from(child.as_ref().ok()?.pid()?).ok();
        let child = crate::orphans::started(|| DefaultProcessLauncher.spawn(request), id)?;
        #[cfg(target_os = "linux")]
        drop(place);
        if let (Some(containment), Some(pid)) = (&self.containment, child.pid()) {
            containment.register(pid as u32);
        }
        #[cfg(windows)]
        if let (Some(time), Some(pid)) = (sleeps, child.pid()) {
            crate::sleep::note(pid as u32, time);
        }
        if let (Some(work), Some(pid)) = (work, child.pid())
            && let Some(signal) = background::started(work, pid as u32, if leads { u32::try_from(pid).ok() } else { joins })
        {
            let _ = crate::kill::deliver(pid.into(), signal);
            return Ok(ChildProcess::from_future(async move {
                let _child = child;
                std::future::pending().await
            }));
        }
        Ok(match work {
            Some(work) => {
                let (work, pid) = (Arc::clone(work), child.pid().and_then(|pid| u32::try_from(pid).ok()));
                child.watch_stops(move |signal| work.program_stopped(pid, signal))
            }
            None => child,
        })
    }
}

impl ProcessLauncher for Launcher {
    /// @param request: the program.
    #[cfg(not(windows))]
    fn spawn(&self, request: LaunchRequest) -> Result<ChildProcess, std::io::Error> {
        self.start(request, background::current().as_ref())
    }

    /// @param request: the program.
    #[cfg(windows)]
    fn spawn(&self, mut request: LaunchRequest) -> Result<ChildProcess, std::io::Error> {
        let pipes = names::take(&mut request);
        if pipes.is_empty() {
            return self.start(request, background::current().as_ref());
        }
        // Started now, not when the shell first waits: a pipeline waits for its
        // stages in order, and an earlier stage may need this one running.
        let launcher = self.clone();
        let work = background::current();
        let task = tokio::spawn(async move {
            let mut files = names::Files::new(&mut request, pipes).await?;
            let mut child = launcher.start(request, work.as_ref())?;
            let result = match child.wait().await.map_err(std::io::Error::other)? {
                ProcessWaitResult::Completed(result) => result,
                ProcessWaitResult::Stopped(signal) => brush_core::ExecutionResult::stopped(signal),
            };
            files.pass_on().await?;
            Ok(result)
        });
        Ok(ChildProcess::from_future(async move { task.await.map_err(std::io::Error::other)? }))
    }

    /// @param request: the program that takes the shell's place.
    fn exec(&self, request: LaunchRequest) -> std::io::Error {
        #[cfg(windows)]
        crate::job::share_hidden_console();
        DefaultProcessLauncher.exec(request)
    }

    fn replaces_process(&self) -> bool {
        self.replaces
    }

    #[cfg(target_os = "linux")]
    fn gives_way(&self) -> bool {
        self.replaces || self.is_copy
    }

    /// @param request: the program. @param command: the command that runs it. @param is_asked: whether that is `exec`.
    #[cfg(target_os = "linux")]
    fn give_way(&self, request: LaunchRequest, command: &str, is_asked: bool) -> Result<ChildProcess, std::io::Error> {
        if self.is_copy && !is_asked {
            let child = self.spawn(request)?;
            if let Some(pid) = child.pid() {
                crate::forked::waits_for(pid, command);
            }
            return Ok(child);
        }
        if self.is_copy && !crate::forked::gives_way(command) {
            return self.spawn(request);
        }
        let error = self.exec(request);
        if self.is_copy {
            crate::forked::stays();
        }
        Err(error)
    }

    /// Whether work runs in this process that is not programs only.
    fn has_work(&self) -> bool {
        background::is_any_inside(None)
    }

    /// This program, as `bash`.
    fn script_shell(&self) -> Option<Interpreter> {
        let program = crate::self_exe::path().ok()?;
        let args = crate::self_exe::before_arguments(&program).iter().chain(&["bash"]).map(ToString::to_string).collect();
        Some(Interpreter { program, args })
    }
}
