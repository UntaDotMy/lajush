//! Definition of shell behavior traits and defaults.

use std::sync::Arc;

use crate::{
    ExecutionResult, Shell, error, extensions,
    openfiles::OpenFile,
    processes::{ChildProcess, LaunchRequest},
    scripts::Interpreter,
    signals::Signals,
    sys,
    tasks::TaskHandle,
};

/// Trait for static shell extensions. Collects all associated types needed to
/// instantiate a shell into a single containing struct.
pub trait ShellExtensions: Clone + Default + Send + Sync + 'static {
    /// Type of the error behavior implementation.
    type ErrorFormatter: ErrorFormatter;
    /// Type of the process launcher implementation.
    type ProcessLauncher: ProcessLauncher;
    /// Type of the task spawner implementation.
    type TaskSpawner: TaskSpawner;
}

/// Shell extensions implementation constructed from component types.
#[derive(Clone, Default)]
pub struct ShellExtensionsImpl<
    EF: ErrorFormatter = DefaultErrorFormatter,
    PL: ProcessLauncher = DefaultProcessLauncher,
    TS: TaskSpawner = DefaultTaskSpawner,
> {
    _marker: std::marker::PhantomData<(EF, PL, TS)>,
}

impl<EF: ErrorFormatter, PL: ProcessLauncher, TS: TaskSpawner> ShellExtensions
    for ShellExtensionsImpl<EF, PL, TS>
{
    type ErrorFormatter = EF;
    type ProcessLauncher = PL;
    type TaskSpawner = TS;
}

/// Default shell extensions implementation.
/// This is a type alias for the most common shell configuration.
pub type DefaultShellExtensions = ShellExtensionsImpl;

/// Trait for defining shell error behaviors.
pub trait ErrorFormatter: Clone + Default + Send + Sync + 'static {
    /// Format the given error for display within the context of the provided shell.
    ///
    /// # Arguments
    ///
    /// * `error` - The error to format
    /// * `shell` - The shell context in which the error occurred.
    fn format_error(
        &self,
        error: &error::Error,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> String {
        let _ = shell;
        std::format!("error: {error:#}\n")
    }

    /// Returns what stands before a message of the shell or of one of its built-ins: where it's
    /// about, with what separates that from the message. Only a line that is given is told of,
    /// and only in a script's file.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `line` - The line of what the shell runs, if that isn't the one of what runs now.
    fn place(
        &self,
        shell: &Shell<impl extensions::ShellExtensions>,
        line: Option<usize>,
    ) -> String {
        line.and_then(|line| shell.call_stack().place_of_line(line))
            .map_or_else(String::new, |(file, line)| {
                std::format!("{file}: line {line}: ")
            })
    }

    /// Returns what the shell says of a command or a job that a signal ended, with what ends
    /// the line.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `job` - The command or job.
    fn ending(
        &self,
        shell: &Shell<impl extensions::ShellExtensions>,
        job: &crate::endings::EndedJob,
    ) -> String {
        let _ = shell;
        job.short_text() + "\n"
    }
}

/// Default shell error behavior implementation.
#[derive(Clone, Default)]
pub struct DefaultErrorFormatter;

impl ErrorFormatter for DefaultErrorFormatter {}

/// Trait for launching the processes a shell runs.
///
/// These are the external programs that commands resolve to, once the shell has
/// set up everything they start with. A host provides its own launcher to launch
/// them some other way (e.g., in a sandbox, or where the platform can't start
/// processes).
///
/// # Limitations
///
/// Only processes the [`DefaultProcessLauncher`] starts (including for a host's
/// launcher that hands a request on to it) are native children of the shell.
/// Those a host's launcher makes itself, with [`ChildProcess::from_future`],
/// have no process ID, and so take no part in job control:
///
/// * `$!` expands to nothing for them, and `jobs -p` has no ID to list.
/// * `kill` can't signal them, and they can't be stopped (e.g., with Ctrl-Z) or
///   continued. The shell can only drop them, if [`LaunchRequest::kill_on_drop`]
///   asks it to.
/// * The shell doesn't forward signals to them: Ctrl-C reaches one only if it's
///   in the terminal's foreground process group. Waiting for one ends only when
///   its future does.
/// * They have no process group for others to join: under job control, each
///   pipeline stage after the first is asked to run in the shell's group
///   ([`ProcessGroup::Inherit`](crate::processes::ProcessGroup::Inherit)), not
///   the first stage's.
pub trait ProcessLauncher: Clone + Default + Send + Sync + 'static {
    /// Starts a process.
    ///
    /// The error starting it decides what the shell reports: one of kind
    /// [`std::io::ErrorKind::NotFound`] means the command could not be found
    /// (status 127); any other, that it could not be executed (status 126).
    ///
    /// Once started, the process's result is that of the future it was made
    /// from. If that future fails, the shell reports the error as it would any
    /// error running a command, and the command's status is 1.
    ///
    /// # Arguments
    ///
    /// * `request` - The process to start.
    fn spawn(&self, request: LaunchRequest) -> Result<ChildProcess, std::io::Error>;

    /// Replaces the shell's process with a new one, for `exec`. Returns only if
    /// that fails, with the reason why.
    ///
    /// By default, it fails as unsupported.
    ///
    /// # Arguments
    ///
    /// * `request` - The process to replace the shell's with.
    fn exec(&self, request: LaunchRequest) -> std::io::Error {
        let _ = request;
        std::io::ErrorKind::Unsupported.into()
    }

    /// Returns whether [`Self::exec`] may replace the shell's process. By default it may.
    /// Where it may not, as in a host with more to do than run the shell, `exec` runs its
    /// program as a child, and the shell ends after it.
    fn replaces_process(&self) -> bool {
        true
    }

    /// Returns whether the last program that the shell runs may take the shell's place in its
    /// process, through [`Self::give_way`]. By default it may where [`Self::exec`] replaces it.
    fn gives_way(&self) -> bool {
        self.replaces_process()
    }

    /// Has the last program that the shell runs take the shell's place. The error is why it
    /// couldn't; a process means that it was started as a child instead. By default this is
    /// [`Self::exec`].
    ///
    /// # Arguments
    ///
    /// * `request` - The program.
    /// * `command` - The command that runs it.
    /// * `is_asked` - Whether that is `exec`, which asks for the shell's place. A host may also
    ///   start a program that merely is the last one as a child.
    fn give_way(
        &self,
        request: LaunchRequest,
        command: &str,
        is_asked: bool,
    ) -> Result<ChildProcess, std::io::Error> {
        let _ = (command, is_asked);
        Err(self.exec(request))
    }

    /// Returns whether the shell's process has work that would end with it, such as a process
    /// substitution: `exec` then runs its program as a child, too. By default it has none.
    fn has_work(&self) -> bool {
        false
    }

    /// Returns what runs a script as this shell would, for an executable text file that the
    /// system doesn't take for a program. By default there's nothing, and running such a file
    /// fails.
    fn script_shell(&self) -> Option<Interpreter> {
        None
    }
}

/// Default process launcher implementation: launches native processes, where
/// the platform can start them. Elsewhere (e.g., on wasm), every launch fails as
/// unsupported.
#[derive(Clone, Default)]
pub struct DefaultProcessLauncher;

impl ProcessLauncher for DefaultProcessLauncher {
    fn spawn(&self, request: LaunchRequest) -> Result<ChildProcess, std::io::Error> {
        sys::process::spawn(request)
    }

    fn exec(&self, request: LaunchRequest) -> std::io::Error {
        sys::process::exec(request)
    }
}

/// Trait for starting the tasks a shell runs concurrently with itself (e.g.,
/// pipeline stages, asynchronous lists, and command and process substitutions).
///
/// By default, they run on tokio's runtime with [`tokio::spawn`], which needs
/// tokio to be driving the thread. A host provides its own spawner when
/// something else drives it: for example, a WASI 0.3 component, whose async
/// imports only make progress under the component's own executor, can start the
/// shell's tasks with [`tokio::task::spawn_local`] on a
/// [`tokio::task::LocalSet`] it drives from that executor.
pub trait TaskSpawner: Clone + Default + Send + Sync + 'static {
    /// Starts running a future concurrently with the caller.
    ///
    /// # Arguments
    ///
    /// * `future` - The future to run.
    fn spawn<F>(&self, future: F) -> TaskHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static;

    /// Starts running a background job (e.g., an asynchronous list) concurrently with
    /// the caller. A host that knows what process stands for the job adds that with
    /// [`TaskHandle::with_info`]; without it, `$!` is empty.
    ///
    /// # Arguments
    ///
    /// * `future` - The future to run.
    /// * `shell` - The shell that starts the job.
    /// * `command_line` - The job's command line, as `jobs` shows it.
    /// * `signals` - The signals of the shell the job runs in.
    fn spawn_job<F, SE>(
        &self,
        future: F,
        shell: &Shell<SE>,
        command_line: &str,
        signals: &Arc<Signals>,
    ) -> TaskHandle<F::Output>
    where
        F: Future<Output = Result<ExecutionResult, error::Error>> + Send + 'static,
        SE: ShellExtensions,
    {
        let _ = (shell, command_line, signals);
        self.spawn(future)
    }

    /// Starts running the command of a process substitution concurrently with the caller. It's
    /// none of the shell's jobs, but a host that knows what process stands for it adds that with
    /// [`TaskHandle::with_info`], for `$!`; the shell doesn't await the handle.
    ///
    /// # Arguments
    ///
    /// * `future` - The future to run.
    /// * `shell` - The shell the substitution belongs to, as it is now.
    /// * `command` - The command, as it was written.
    /// * `signals` - The signals of the subshell the command runs in.
    /// * `input` - What the command reads from, where it's one that's written to: `>(…)`. What
    ///   writes there never hears that nobody reads any more as long as a host keeps a copy.
    fn spawn_substitution<F, SE: ShellExtensions>(
        &self,
        future: F,
        shell: &Shell<SE>,
        command: &str,
        signals: &Arc<Signals>,
        input: Option<&OpenFile>,
    ) -> TaskHandle<F::Output>
    where
        F: Future<Output = Result<ExecutionResult, error::Error>> + Send + 'static,
    {
        let _ = (shell, command, signals, input);
        self.spawn(future)
    }

    /// Called on the thread that runs a shell before each of its commands, ahead of the command's
    /// words and redirections. A host that ends shells from outside can look here whether this
    /// one is to end, and unwind: the end of a program that it killed would otherwise let the
    /// shell go on to the next command.
    fn command_begins(&self) {}

    /// Called before a shell itself runs a command while other parts of a pipeline may still run
    /// beside it: the last part under `lastpipe`, and a `DEBUG` trap between two parts. A host whose
    /// tasks need the shell's thread to go on has to see to them some other way until it waits.
    fn runs_beside_others(&self) {}

    /// Called when a shell with job control has waited for a pipeline, for the host to tell of
    /// the jobs that have ended.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `params` - The pipeline's execution parameters.
    fn pipeline_ended<SE: ShellExtensions>(
        &self,
        shell: &mut Shell<SE>,
        params: &crate::ExecutionParameters,
    ) {
        let _ = (shell, params);
    }

    /// Called before a job goes on a shell's list, for the host to take off those that are over,
    /// and to say why if it did not start the new one.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `params` - The execution parameters of what starts the job.
    /// * `job` - The new job.
    fn job_begins<SE: ShellExtensions>(
        &self,
        shell: &mut Shell<SE>,
        params: &crate::ExecutionParameters,
        job: &crate::jobs::Job,
    ) {
        let _ = (shell, params, job);
    }

    /// Returns the number a subshell is known by: `$BASHPID` in it, and what the host's
    /// `kill` finds `signals` by. Without one, it's the process's ID, as in its parent.
    ///
    /// # Arguments
    ///
    /// * `signals` - The signals of the subshell.
    fn subshell_id(&self, signals: &Arc<Signals>) -> Option<i64> {
        let _ = signals;
        None
    }

    /// Starts running a future that may block the thread it runs on (e.g., with
    /// synchronous I/O), so that it doesn't hold up the caller where it can be
    /// avoided. The returned future yields the task's handle once the caller may
    /// go on: right away if the task runs elsewhere, or once it has finished if
    /// it can only run on the caller's thread.
    ///
    /// # Arguments
    ///
    /// * `future` - The future to run.
    fn spawn_blocking<F>(
        &self,
        future: F,
    ) -> impl Future<Output = TaskHandle<F::Output>> + Send + use<Self, F>
    where
        F: Future + Send + 'static,
        F::Output: Send + Sync + 'static;
}

/// Default task spawner implementation: runs tasks on tokio's runtime, with
/// blocking tasks on threads of their own where the platform has them.
#[derive(Clone, Default)]
pub struct DefaultTaskSpawner;

impl TaskSpawner for DefaultTaskSpawner {
    fn spawn<F>(&self, future: F) -> TaskHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        sys::tasks::spawn(future)
    }

    fn spawn_blocking<F>(
        &self,
        future: F,
    ) -> impl Future<Output = TaskHandle<F::Output>> + Send + use<F>
    where
        F: Future + Send + 'static,
        F::Output: Send + Sync + 'static,
    {
        sys::tasks::spawn_blocking(future)
    }
}

/// Trait for placeholder behavior (stub for future extension).
pub trait PlaceholderBehavior: Clone + Default + Send + Sync + 'static {}

/// Default placeholder implementation.
#[derive(Clone, Default)]
pub struct DefaultPlaceholder;

impl PlaceholderBehavior for DefaultPlaceholder {}
