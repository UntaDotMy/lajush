//! Job management

use std::collections::VecDeque;
use std::fmt::Display;
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use futures::FutureExt;

use crate::ExecutionResult;
use crate::error;
use crate::processes;
use crate::sys;
use crate::tasks;
use crate::trace_categories;
use crate::traps;

pub(crate) type JobResult = (Job, Result<ExecutionResult, error::Error>);

/// Manages the jobs that are currently managed by the shell.
#[derive(Default)]
pub struct JobManager {
    /// The jobs that are currently managed by the shell.
    pub jobs: Vec<Job>,

    /// The jobs of the shell this one is a subshell of, as they were when it started.
    inherited: Vec<InheritedJob>,

    /// The job or process substitution most recently started in the background, which `$!`
    /// names even once it has ended.
    last_background: Option<Arc<dyn tasks::JobInfo>>,

    /// Whether the shell is a command or process substitution, or part of one.
    is_substitution: bool,

    /// What was looked at of the list, for the host to keep.
    pub seen: Seen,
}

/// What a host has looked at of a shell's list of jobs, so that it needn't look at all of a long
/// one for each command that asks about a job.
#[derive(Clone, Default)]
pub struct Seen {
    /// How many jobs from the start of the list were looked at.
    pub jobs: usize,

    /// When the shell had last waited by then.
    pub waited: Option<Instant>,

    /// How many jobs a signal had ended by then, in the whole process; nothing if one of those
    /// that were looked at may yet be news even if that stays the same.
    pub ended: Option<u64>,

    /// Where on the list the jobs are that have been told of.
    pub told: Range<usize>,

    /// How many jobs were taken off since the list was last gone through for them.
    pub gone: usize,

    /// Where on the list a job was last found.
    pub found: usize,
}

/// A job of the shell that a subshell comes from. A forked bash still lists its
/// parent's jobs, e.g. in `kill $(jobs -p)`, but can't wait for them.
#[derive(Clone)]
pub struct InheritedJob {
    /// The ID of the job in the parent.
    pub id: usize,

    /// Whether it's the parent's current job.
    pub is_current: bool,

    /// Whether it's the parent's previous job.
    pub is_prev: bool,

    /// The command line of the job.
    pub command_line: Arc<str>,

    /// What it does.
    pub work: InheritedWork,

    /// See [`Job::told`].
    pub told: Option<Instant>,

    /// Whether the shell still knows of the job if `$!` names it, although it was over before
    /// the shell began.
    pub is_kept: bool,
}

/// What a job of the shell that a subshell comes from does.
#[derive(Clone)]
pub enum InheritedWork {
    /// Work that the host knows of.
    Known(Arc<dyn tasks::JobInfo>),
    /// Programs that the shell started in the foreground and that were stopped then.
    Programs {
        /// The ID of their process group, or of the first of them.
        id: sys::process::ProcessId,
        /// Whether that's a process group's.
        is_group: bool,
        /// The signal that they're stopped by, if they still are.
        stopped_by: Option<i32>,
    },
}

/// Represents a task that is part of a job.
pub enum JobTask {
    /// An external process.
    External(processes::ChildProcess),
    /// An internal asynchronous task.
    Internal(tasks::TaskHandle<Result<ExecutionResult, error::Error>>),
}

/// Represents the result of waiting on a job task.
pub enum JobTaskWaitResult {
    /// The task has completed.
    Completed(ExecutionResult),
    /// The task was stopped, by this signal.
    Stopped(i32),
}

impl JobTask {
    /// Returns whether the task is an external process.
    pub const fn is_external(&self) -> bool {
        matches!(self, Self::External(_))
    }

    /// Waits for the task to complete. Returns the result of the wait.
    pub async fn wait(&mut self) -> Result<JobTaskWaitResult, error::Error> {
        match self {
            Self::External(process) => {
                let wait_result = process.wait().await?;
                match wait_result {
                    processes::ProcessWaitResult::Completed(result) => {
                        Ok(JobTaskWaitResult::Completed(result))
                    }
                    processes::ProcessWaitResult::Stopped(signal) => {
                        Ok(JobTaskWaitResult::Stopped(signal))
                    }
                }
            }
            Self::Internal(handle) => Ok(JobTaskWaitResult::Completed(handle.await??)),
        }
    }

    /// Polls the task for completion. Returns `Some(result)` if the task has completed,
    /// or `None` if it is still running. The result is the execution result of the task.
    /// Behaves in a best-effort manner; if an internal error occurs during polling,
    /// it will return `None`.
    fn poll(&mut self) -> Option<Result<ExecutionResult, error::Error>> {
        match self {
            Self::External(process) => process.poll(),
            Self::Internal(handle) => {
                let checkable_handle = handle;
                checkable_handle.now_or_never().and_then(|r| r.ok())
            }
        }
    }
}

impl JobManager {
    /// Returns a new job manager.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a job to the job manager and marks it as the current job;
    /// returns an immutable reference to the job.
    ///
    /// # Arguments
    ///
    /// * `job` - The job to add.
    #[allow(
        clippy::missing_panics_doc,
        reason = "push() guarantees the vector length is >= 1"
    )]
    pub fn add_as_current(&mut self, mut job: Job) -> &Job {
        for j in self.jobs.iter_mut().rev() {
            if matches!(j.annotation, JobAnnotation::Current) {
                j.annotation = JobAnnotation::Previous;
                break;
            }
        }

        if let Some(info) = job.info() {
            self.last_background = Some(info.clone());
        }

        while self
            .jobs
            .last()
            .is_some_and(|j| matches!(j.state, JobState::Done))
        {
            self.jobs.pop();
        }

        // Each has a higher number than all before it.
        let own = self.jobs.last().map(|j| j.id);
        let inherited = self.inherited.last().map(|j| j.id);
        job.id = own.max(inherited).unwrap_or_default() + 1;
        job.annotation = JobAnnotation::Current;
        self.jobs.push(job);

        #[allow(clippy::unwrap_used, reason = "we just pushed an element")]
        self.jobs.last().unwrap()
    }

    /// Returns a job manager for a subshell, which has no jobs of its own yet.
    pub(crate) fn for_subshell(&self) -> Self {
        let is_known = |job: &&Job| job.told.is_some() || !matches!(job.state, JobState::Done);
        let own = self.jobs.iter().filter(is_known).filter_map(|job| {
            Some(InheritedJob {
                id: job.id,
                is_current: job.is_current(),
                is_prev: job.is_prev(),
                command_line: job.command_line.clone(),
                work: job.for_subshell()?,
                told: job.told,
                is_kept: true,
            })
        });
        Self {
            inherited: self.inherited.iter().cloned().chain(own).collect(),
            ..self.for_subshell_without_jobs()
        }
    }

    /// Returns a job manager for a subshell that doesn't list the jobs of its parent.
    pub(crate) fn for_subshell_without_jobs(&self) -> Self {
        Self {
            jobs: Vec::new(),
            inherited: Vec::new(),
            last_background: self.last_background.clone(),
            is_substitution: self.is_substitution,
            seen: Seen::default(),
        }
    }

    /// Notes that the shell has told of a job that it's over.
    ///
    /// # Arguments
    ///
    /// * `place` - Its place on the list.
    pub fn tell(&mut self, place: usize) {
        let Some(job) = self.jobs.get_mut(place) else {
            return;
        };
        job.state = JobState::Done;
        job.told = Some(Instant::now());
        let told = &mut self.seen.told;
        *told = if told.start == told.end {
            place..place + 1
        } else {
            told.start.min(place)..told.end.max(place + 1)
        };
    }

    /// Notes that the shell is a command or process substitution.
    ///
    /// # Arguments
    ///
    /// * `keeps_last` - Whether the shell it's a subshell of keeps the job on its list that
    ///   `$!` names, once it's over.
    pub(crate) fn start_substitution(&mut self, keeps_last: bool) {
        self.is_substitution = true;
        for job in &mut self.inherited {
            job.is_kept &= keeps_last;
        }
    }

    /// Returns whether the shell is a command or process substitution, or part of one.
    pub const fn is_substitution(&self) -> bool {
        self.is_substitution
    }

    /// Returns whether `$!` names a job.
    ///
    /// # Arguments
    ///
    /// * `info` - What the host knows of the job.
    pub fn is_last_background(&self, info: &Arc<dyn tasks::JobInfo>) -> bool {
        let last = self.last_background.as_ref();
        last.is_some_and(|last| Arc::ptr_eq(last, info))
    }

    /// Returns the jobs of the shell this one is a subshell of, as they were when it
    /// started; of those, only the ones its host knows something of.
    pub fn inherited(&self) -> &[InheritedJob] {
        &self.inherited
    }

    /// Returns the same jobs, to change what is known of them.
    pub fn inherited_mut(&mut self) -> &mut [InheritedJob] {
        &mut self.inherited
    }

    /// Returns what was started in the background last, for `$!`.
    pub(crate) fn last_background(&self) -> Option<Arc<dyn tasks::JobInfo>> {
        self.last_background.clone()
    }

    /// Has `$!` stand for what it did before.
    ///
    /// # Arguments
    ///
    /// * `info` - What [`Self::last_background`] returned.
    pub(crate) fn restore_last_background(&mut self, info: Option<Arc<dyn tasks::JobInfo>>) {
        self.last_background = info;
    }

    /// Notes what was started in the background last, for `$!`, where it's no job.
    ///
    /// # Arguments
    ///
    /// * `info` - What the host knows of it.
    pub(crate) fn set_last_background(&mut self, info: Arc<dyn tasks::JobInfo>) {
        self.last_background = Some(info);
    }

    /// Returns the process ID `$!` expands to, if there is one.
    pub(crate) async fn last_background_id(&self) -> Option<i64> {
        if let Some(info) = &self.last_background {
            return info.process_id().await;
        }
        self.current_job()
            .and_then(Job::representative_pid)
            .map(i64::from)
    }

    /// Returns the current job, if there is one.
    pub fn current_job(&self) -> Option<&Job> {
        self.jobs
            .iter()
            .find(|j| matches!(j.annotation, JobAnnotation::Current))
    }

    /// Returns a mutable reference to the current job, if there is one.
    pub fn current_job_mut(&mut self) -> Option<&mut Job> {
        self.jobs
            .iter_mut()
            .find(|j| matches!(j.annotation, JobAnnotation::Current))
    }

    /// Returns the previous job, if there is one.
    pub fn prev_job(&self) -> Option<&Job> {
        self.jobs
            .iter()
            .find(|j| matches!(j.annotation, JobAnnotation::Previous))
    }

    /// Returns a mutable reference to the previous job, if there is one.
    pub fn prev_job_mut(&mut self) -> Option<&mut Job> {
        self.jobs
            .iter_mut()
            .find(|j| matches!(j.annotation, JobAnnotation::Previous))
    }

    /// Tries to resolve the given job specification to a job.
    ///
    /// # Arguments
    ///
    /// * `job_spec` - The job specification to resolve.
    pub fn resolve_job_spec(&mut self, job_spec: &str) -> Option<&mut Job> {
        let remainder = job_spec.strip_prefix('%')?;

        match remainder {
            "%" | "+" => self.current_job_mut(),
            "-" => self.prev_job_mut(),
            s if s.chars().all(char::is_numeric) => {
                let id = s.parse::<usize>().ok()?;
                self.jobs.iter_mut().find(|j| j.id == id)
            }
            _ => {
                tracing::warn!(target: trace_categories::UNIMPLEMENTED, "unimplemented: job spec naming command: '{job_spec}'");
                None
            }
        }
    }

    /// Waits for all managed jobs to complete.
    pub async fn wait_all(&mut self) -> Result<Vec<Job>, error::Error> {
        for job in &mut self.jobs {
            // The caller wants the jobs, not their statuses: `wait` with no operands returns 0
            // whatever they were.
            let _ = job.wait().await?;
        }

        Ok(self.sweep_completed_jobs())
    }

    /// Polls all managed jobs for completion.
    pub fn poll(&mut self) -> Result<Vec<JobResult>, error::Error> {
        let mut results = Vec::with_capacity(self.jobs.len());

        let mut i = 0;
        while i != self.jobs.len() {
            if let Some(result) = self.jobs[i].poll_done()? {
                let job = self.jobs.remove(i);
                results.push((job, result));
            } else if matches!(self.jobs[i].state, JobState::Done) {
                // TODO(jobs): This is a workaround to remove jobs that are done but for which we
                // don't know what happened.
                results.push((self.jobs.remove(i), Ok(ExecutionResult::success())));
            } else {
                i += 1;
            }
        }

        Ok(results)
    }

    fn sweep_completed_jobs(&mut self) -> Vec<Job> {
        let mut completed_jobs = vec![];

        let mut i = 0;
        while i != self.jobs.len() {
            if self.jobs[i].tasks.is_empty() {
                completed_jobs.push(self.jobs.remove(i));
            } else {
                i += 1;
            }
        }

        completed_jobs
    }
}

/// Represents the current execution state of a job.
#[derive(Clone)]
pub enum JobState {
    /// Unknown state.
    Unknown,
    /// The job is running.
    Running,
    /// The job is stopped, by this signal.
    Stopped(i32),
    /// The job has completed.
    Done,
}

impl Display for JobState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown => write!(f, "Unknown"),
            Self::Running => write!(f, "Running"),
            Self::Stopped(_) => write!(f, "Stopped"),
            Self::Done => write!(f, "Done"),
        }
    }
}

/// Represents an annotation for a job.
#[derive(Clone)]
pub enum JobAnnotation {
    /// No annotation.
    None,
    /// The job is the current job.
    Current,
    /// The job is the previous job.
    Previous,
}

impl Display for JobAnnotation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => write!(f, ""),
            Self::Current => write!(f, "+"),
            Self::Previous => write!(f, "-"),
        }
    }
}

/// Encapsulates a set of processes managed by the shell as a single unit.
pub struct Job {
    /// The tasks that make up the job.
    tasks: VecDeque<JobTask>,

    /// The annotation of the job (e.g., current, previous).
    annotation: JobAnnotation,

    /// The shell-internal ID of the job.
    pub id: usize,

    /// The command line of the job.
    pub command_line: Arc<str>,

    /// The current operational state of the job.
    pub state: JobState,

    /// When the host told how the job ended, if it did: the job stays on the list for a while
    /// then. For the host to keep.
    pub told: Option<Instant>,

    /// Whether the job is neither the current nor the previous one any more, for it was over when
    /// another took its mark along. For the host to keep.
    pub is_unmarked: bool,

    /// What the host knows of the job, if it said so.
    info: Option<Arc<dyn tasks::JobInfo>>,

    /// How the job ended, once the host has asked. For the host to keep.
    pub result: Option<Arc<Result<ExecutionResult, error::Error>>>,
}

impl Display for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (annotation, state) = (self.annotation.to_string(), self.state.to_string());
        write!(
            f,
            "[{}]{annotation:<3}{state:<24}{}",
            self.id, self.command_line
        )
    }
}

impl Job {
    /// Returns a new job object.
    ///
    /// # Arguments
    ///
    /// * `children` - The job's known child processes.
    /// * `command_line` - The command line of the job.
    /// * `state` - The current operational state of the job.
    pub(crate) fn new<I>(tasks: I, command_line: Arc<str>, state: JobState) -> Self
    where
        I: IntoIterator<Item = JobTask>,
    {
        let tasks: VecDeque<JobTask> = tasks.into_iter().collect();
        let info = tasks.iter().find_map(|task| match task {
            JobTask::External(_) => None,
            JobTask::Internal(handle) => handle.info().cloned(),
        });
        Self {
            id: 0,
            tasks,
            info,
            annotation: JobAnnotation::None,
            command_line,
            state,
            told: None,
            is_unmarked: false,
            result: None,
        }
    }

    /// Returns the annotation of the job.
    pub fn annotation(&self) -> JobAnnotation {
        self.annotation.clone()
    }

    /// Returns the command name of the job.
    pub fn command_name(&self) -> &str {
        self.command_line
            .split_ascii_whitespace()
            .next()
            .unwrap_or_default()
    }

    /// Returns whether the job is the current job.
    pub const fn is_current(&self) -> bool {
        matches!(self.annotation, JobAnnotation::Current)
    }

    /// Returns whether the job is the previous job.
    pub const fn is_prev(&self) -> bool {
        matches!(self.annotation, JobAnnotation::Previous)
    }

    /// Polls whether the job has completed.
    pub fn poll_done(
        &mut self,
    ) -> Result<Option<Result<ExecutionResult, error::Error>>, error::Error> {
        let mut result: Option<Result<ExecutionResult, error::Error>> = None;

        tracing::debug!(target: trace_categories::JOBS, "Polling job {} for completion...", self.id);

        while !self.tasks.is_empty() {
            let task = &mut self.tasks[0];
            match task.poll() {
                Some(r) => {
                    self.tasks.remove(0);
                    result = Some(r);
                }
                None => {
                    return Ok(None);
                }
            }
        }

        tracing::debug!(target: trace_categories::JOBS, "Job {} has completed.", self.id);

        self.state = JobState::Done;

        Ok(result)
    }

    /// Waits for the job to complete.
    pub async fn wait(&mut self) -> Result<ExecutionResult, error::Error> {
        let mut result = ExecutionResult::success();

        while let Some(task) = self.tasks.back_mut() {
            match task.wait().await? {
                JobTaskWaitResult::Completed(execution_result) => {
                    result = execution_result;
                    self.tasks.pop_back();
                }
                JobTaskWaitResult::Stopped(signal) => {
                    self.state = JobState::Stopped(signal);
                    return Ok(ExecutionResult::stopped(signal));
                }
            }
        }

        self.state = JobState::Done;

        Ok(result)
    }

    /// Moves the job to execute in the background.
    pub fn move_to_background(&mut self) -> Result<(), error::Error> {
        self.continue_job()
    }

    /// Moves the job to execute in the foreground.
    pub fn move_to_foreground(&mut self) -> Result<(), error::Error> {
        // The job gets the terminal before it's continued, so that it doesn't find itself in the
        // background and stop again on reading from the terminal. (Without a terminal, as in a
        // script that enables job control, there's none to give it, and it's continued anyway.)
        if let Some(pgid) = self.own_process_group()
            && let Err(err) = sys::terminal::move_to_foreground(pgid)
        {
            tracing::debug!(target: trace_categories::JOBS, "not giving job {} the terminal: {err}", self.id);
        }

        self.continue_job()
    }

    /// Continues the job, and records it running.
    fn continue_job(&mut self) -> Result<(), error::Error> {
        if matches!(self.state, JobState::Stopped(_)) {
            self.continue_processes()?;
            self.state = JobState::Running;
        } else {
            // As bash does for `fg`, continue it anyway: it may have been stopped without the
            // shell noticing yet (e.g., by reading from the terminal in the background).
            let _ = self.continue_processes();
        }

        Ok(())
    }

    /// Continues the job's stopped processes: all of its process group, if it has one.
    fn continue_processes(&self) -> Result<(), error::Error> {
        if let Some(pgid) = self.own_process_group() {
            sys::signal::continue_process_group(pgid)
        } else if let Some(pid) = self.representative_pid() {
            sys::signal::continue_process(pid)
        } else {
            Err(error::ErrorKind::FailedToSendSignal.into())
        }
    }

    /// Checks whether the job can be signaled.
    pub fn check_signalable(&self) -> Result<(), error::Error> {
        if let Some(pgid) = self.own_process_group() {
            sys::signal::check_process_group_signalable(pgid)
        } else if let Some(pid) = self.representative_pid() {
            sys::signal::check_signalable(pid)
        } else {
            Err(error::ErrorKind::FailedToSendSignal.into())
        }
    }

    /// Kills the job: sends the signal to all of its process group, if it has one. A job sent
    /// SIGTERM or SIGHUP is also continued, so that it acts on it if it's stopped.
    ///
    /// # Arguments
    ///
    /// * `signal` - The signal to send to the job.
    pub fn kill(&mut self, signal: traps::TrapSignal) -> Result<(), error::Error> {
        if let Some(pgid) = self.own_process_group() {
            sys::signal::kill_process_group(pgid, signal)?;
        } else if let Some(pid) = self.representative_pid() {
            sys::signal::kill_process(pid, signal)?;
        } else {
            return Err(error::ErrorKind::FailedToSendSignal.into());
        }

        // As bash does, continue a stopped job sent SIGTERM or SIGHUP, so that it acts on it;
        // and one not known to be stopped, which may have stopped without the shell's noticing.
        if sys::signal::continue_stopped_on(signal) {
            self.continue_job()?;
        }

        Ok(())
    }

    /// Returns what a subshell knows of the job's work: nothing if it has neither a process nor
    /// anything that the host knows.
    fn for_subshell(&self) -> Option<InheritedWork> {
        if let Some(info) = &self.info {
            return Some(InheritedWork::Known(Arc::clone(info)));
        }
        let group = self.own_process_group();
        Some(InheritedWork::Programs {
            id: group.or_else(|| self.representative_pid())?,
            is_group: group.is_some(),
            stopped_by: match self.state {
                JobState::Stopped(signal) => Some(signal),
                _ => None,
            },
        })
    }

    /// Returns what the host knows of the job, if it said so.
    pub const fn info(&self) -> Option<&Arc<dyn tasks::JobInfo>> {
        self.info.as_ref()
    }

    /// Tries to retrieve a "representative" pid for the job.
    pub fn representative_pid(&self) -> Option<sys::process::ProcessId> {
        for task in &self.tasks {
            match task {
                JobTask::External(p) => {
                    if let Some(pid) = p.pid() {
                        return Some(pid);
                    }
                }
                JobTask::Internal(_) => (),
            }
        }
        None
    }

    /// Tries to retrieve the process group ID (PGID) of the job: that of its own process group,
    /// if it has one, or else its representative pid.
    pub fn process_group_id(&self) -> Option<sys::process::ProcessId> {
        self.own_process_group()
            .or_else(|| self.representative_pid())
    }

    /// Returns the job's own process group, if it has one: under job control, its processes
    /// run in a group of their own, which needn't be led by the first of them.
    fn own_process_group(&self) -> Option<sys::process::ProcessId> {
        self.tasks.iter().find_map(|task| match task {
            JobTask::External(child) => child.pgid(),
            JobTask::Internal(_) => None,
        })
    }
}
