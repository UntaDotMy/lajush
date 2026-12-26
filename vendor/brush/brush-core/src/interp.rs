use brush_parser::ast::{self, CommandPrefixOrSuffixItem, SourceLocation as _};
use futures::future::BoxFuture;
use itertools::Itertools;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::arithmetic::{self, ExpandAndEvaluate};
use crate::commands::{self, CommandArg};
use crate::endings::Ending;
use crate::env::{EnvironmentLookup, EnvironmentScope, valid_variable_name};
use crate::escape::single_quote;
use crate::extensions::TaskSpawner as _;
use crate::openfiles::{OpenFile, OpenFiles};
use crate::results::{
    ExecutionExitCode, ExecutionResult, ExecutionSpawnResult, ExecutionWaitResult,
};
use crate::shell::Shell;
use crate::sys::signal::Signal;
use crate::traps::TrapSignal;
use crate::variables::{ShellValue, ShellValueLiteral, ShellVariable};
use crate::{
    ShellFd, builtins, error, expansion, extendedtests, extensions, ioutils, jobs, openfiles,
    places::{self, Place, Target},
    procsub,
    quick::{self, Call, Choice, IsCondition, Place as ListPlace, Step, Steps, Stop, written},
    stack, sys, tasks, timing,
};

/// Encapsulates the context of execution in a command pipeline.
struct PipelineExecutionContext<'a, SE: extensions::ShellExtensions> {
    /// The shell in which the command should be executed.
    shell: commands::ShellForCommand<'a, SE>,
    /// Process group ID for spawned processes.
    process_group_id: Option<i32>,
}

/// Whether the program of a command is one that bash starts in the place of the shell that runs
/// it, which is then no level (`SHLVL`) above the program.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum InPlace {
    /// It isn't.
    #[default]
    No,
    /// If it ends the list, has no redirections, and no trap is left for the shell to run.
    AtEnd,
    /// If it ends the list, and no trap is left for the shell to run.
    AtEndRedirected,
    /// The command is a group that stands for a subshell, whose list is asked about.
    InGroup,
    /// It is.
    Yes,
}

impl InPlace {
    /// Returns what the list of a subshell is run with.
    ///
    /// # Arguments
    ///
    /// * `list` - The list.
    const fn in_subshell(list: &ast::CompoundList) -> Self {
        match list.0.as_slice() {
            [ast::CompoundListItem(only, _)] if only.additional.is_empty() => Self::Yes,
            _ => Self::AtEnd,
        }
    }

    /// Returns what a pipeline of a list is run with. As in bash, one behind `&`, or in a list of
    /// its own with `&&` behind a `;`, doesn't count as the end.
    ///
    /// # Arguments
    ///
    /// * `list` - The list.
    /// * `place` - The place of the pipeline.
    fn at(self, list: &ast::CompoundList, place: &ListPlace) -> Self {
        let is_end = match list.0.as_slice() {
            [_] => true,
            [
                ..,
                ast::CompoundListItem(_, before),
                ast::CompoundListItem(last, _),
            ] => last.additional.is_empty() && matches!(before, ast::SeparatorOperator::Sequence),
            [] => false,
        };
        if is_end && place.is_at_end_of(list) {
            self
        } else {
            Self::No
        }
    }

    /// Returns what the only command of a pipeline is run with.
    ///
    /// # Arguments
    ///
    /// * `pipeline` - The pipeline.
    /// * `shell` - The shell.
    fn in_pipeline(
        self,
        pipeline: &ast::Pipeline,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> Self {
        if self == Self::No || pipeline.timed.is_some() || pipeline.bang {
            return Self::No;
        }
        let is_in_place = match pipeline.seq.as_slice() {
            [ast::Command::Simple(command)] => match self {
                Self::Yes => true,
                Self::AtEnd => !is_redirected(command) && !shell.traps().has_last_commands(),
                Self::AtEndRedirected => !shell.traps().has_last_commands(),
                Self::No | Self::InGroup => false,
            },
            [ast::Command::Compound(ast::CompoundCommand::BraceGroup(_), _)]
                if self == Self::InGroup =>
            {
                return self;
            }
            _ => false,
        };
        if is_in_place { Self::Yes } else { Self::No }
    }
}

/// Returns whether a command has redirections of its own.
///
/// # Arguments
///
/// * `command` - The command.
fn is_redirected(command: &ast::SimpleCommand) -> bool {
    let prefix = command.prefix.iter().flat_map(|prefix| &prefix.0);
    let suffix = command.suffix.iter().flat_map(|suffix| &suffix.0);
    prefix
        .chain(suffix)
        .any(|item| matches!(item, CommandPrefixOrSuffixItem::IoRedirect(_)))
}

/// Parameters for execution.
#[derive(Clone, Default)]
pub struct ExecutionParameters {
    /// The open files tracked by the current context.
    open_files: openfiles::OpenFiles,
    /// Policy for how to manage spawned external processes.
    pub process_group_policy: ProcessGroupPolicy,
    /// Whether `set -m` and `set +m` change that policy.
    pub(crate) follows_job_control: bool,
    /// Whether `errexit` (exit on error) behavior should be
    /// suppressed in this execution context. Defaults to `false`.
    pub suppress_errexit: bool,
    /// Whether the next pipeline is all that its shell runs: the shell's parent says
    /// which signal ended it, if anything does.
    pub(crate) is_whole_shell: bool,
    /// Whether the next pipeline is all of a background job, and if so, whether `!` stands before
    /// it: that only tells what a compound command comes to whose redirections fail.
    whole_job: Option<bool>,
    /// Whether the next pipeline's shell is a background job that ignores `INT` and `QUIT`.
    is_in_job: bool,
    /// Whether the command is one that a background job consists of, and ignores them too.
    pub(crate) is_job_command: bool,
    /// Whether the redirections of the next command are the shell's own, which runs nothing else.
    redirects_shell: bool,
    /// Whether the next pipeline is all that a `( … )` runs and `!` stands before it, or it's one
    /// more `( … )`: bash negates the status of the first where it ends the subshell, and runs the
    /// `ERR` trap for the last only within it.
    is_body: bool,
    /// Whether `time` stands before the next command, a `( … )`, and if so, whether it's
    /// `time -p`: the subshell itself tells of the times.
    times_body: Option<bool>,
    /// Whether the shell is done once these commands are.
    pub(crate) ends_shell: bool,
    /// Whether the command's program is one that bash starts in the shell's place.
    pub(crate) in_place: InPlace,
    /// Whether the shell is done once the builtin is that these are given to.
    pub(crate) ends_with_builtin: bool,
    /// The pipes that the words of the command, and of those it's in, have the names of.
    pub(crate) pipes: procsub::Pipes,
}

impl ExecutionParameters {
    /// Whether there is something about the next pipeline that sets it apart from others: it's all
    /// that its shell or a `( … )` runs, or a background job.
    pub(crate) const fn is_apart(&self) -> bool {
        self.is_whole_shell || self.is_in_job || self.is_job_command || self.is_body
    }

    /// Has programs stay in the process group they're started from, whatever `set -m` says.
    pub(crate) const fn stay_in_process_group(&mut self) {
        self.process_group_policy = ProcessGroupPolicy::SameProcessGroup;
        self.follows_job_control = false;
    }

    /// Returns the standard input file; usable with `write!` et al.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell context.
    pub fn stdin(
        &self,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> impl std::io::Read + 'static {
        self.try_stdin(shell)
            .unwrap_or_else(|| ioutils::ClosedDescriptor.into())
    }

    /// Tries to retrieve the standard input file. Returns `None` if not set.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell context.
    pub fn try_stdin(&self, shell: &Shell<impl extensions::ShellExtensions>) -> Option<OpenFile> {
        self.try_fd(shell, openfiles::OpenFiles::STDIN_FD)
    }

    /// Returns the standard output file; usable with `write!` et al. In the event that
    /// no such file is available, returns a valid implementation of `std::io::Write`
    /// that fails all I/O requests.
    ///
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell context.
    pub fn stdout(
        &self,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> impl std::io::Write + 'static {
        self.try_stdout(shell)
            .unwrap_or_else(|| ioutils::ClosedDescriptor.into())
    }

    /// Tries to retrieve the standard output file. Returns `None` if not set.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell context.
    pub fn try_stdout(&self, shell: &Shell<impl extensions::ShellExtensions>) -> Option<OpenFile> {
        self.try_fd(shell, openfiles::OpenFiles::STDOUT_FD)
    }

    /// Returns the standard error file; usable with `write!` et al. In the event that
    /// no such file is available, returns a valid implementation of `std::io::Write`
    /// that fails all I/O requests.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell context.
    pub fn stderr(
        &self,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> impl std::io::Write + 'static {
        self.try_stderr(shell)
            .unwrap_or_else(|| ioutils::ClosedDescriptor.into())
    }

    /// Tries to retrieve the standard error file. Returns `None` if not set.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell context.
    pub fn try_stderr(&self, shell: &Shell<impl extensions::ShellExtensions>) -> Option<OpenFile> {
        self.try_fd(shell, openfiles::OpenFiles::STDERR_FD)
    }

    /// Returns the file descriptor with the given number. Returns `None`
    /// if the file descriptor is not open.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell context.
    /// * `fd` - The file descriptor number to retrieve.
    pub fn try_fd(
        &self,
        shell: &Shell<impl extensions::ShellExtensions>,
        fd: ShellFd,
    ) -> Option<openfiles::OpenFile> {
        match self.open_files.fd_entry(fd) {
            openfiles::OpenFileEntry::Open(f) => Some(f.clone()),
            openfiles::OpenFileEntry::NotPresent => None,
            openfiles::OpenFileEntry::NotSpecified => {
                // We didn't have this fd specified one way or the other; we fallback
                // to what's represented in the shell's open files.
                let kept = shell.persistent_open_files().try_fd(fd).cloned();
                kept.or_else(|| self.pipes.get(fd))
            }
        }
    }

    /// Returns the open file that a path names, such as `/dev/stdin` or `/dev/fd/3`.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell, which a relative path is absolute through.
    /// * `path` - The path.
    pub fn named(
        &self,
        shell: &Shell<impl extensions::ShellExtensions>,
        path: &Path,
    ) -> Option<openfiles::OpenFile> {
        let fd = crate::shell::descriptor_in(&shell.absolute_path(path))?;
        self.try_fd(shell, fd)
    }

    /// Sets the given file descriptor to the provided open file.
    ///
    /// # Arguments
    ///
    /// * `fd` - The file descriptor number to set.
    /// * `file` - The open file to set.
    pub fn set_fd(&mut self, fd: ShellFd, file: openfiles::OpenFile) {
        self.open_files.set_fd(fd, file);
    }

    /// Gives the files to the shell, which runs nothing but the command that these are for. It lets
    /// go of those that the command's redirections replaced, as in bash, where the redirections are
    /// the process's own: whoever reads from one of them doesn't wait for the command.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    fn give_files(&mut self, shell: &mut Shell<impl extensions::ShellExtensions>) {
        shell.replace_open_files(self.iter_lasting_fds(shell));
        self.open_files = openfiles::OpenFiles::default();
    }

    /// Iterates over all open file descriptors in this context.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell context.
    pub fn iter_fds(
        &self,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> impl Iterator<Item = (ShellFd, openfiles::OpenFile)> {
        self.iter_lasting_fds(shell).chain(self.pipes.all())
    }

    /// Iterates over the open file descriptors that `exec` can leave open in the shell: all but
    /// the pipes of process substitutions, which close with their command.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell context.
    pub fn iter_lasting_fds<SE: extensions::ShellExtensions>(
        &self,
        shell: &Shell<SE>,
    ) -> impl Iterator<Item = (ShellFd, openfiles::OpenFile)> + use<SE> {
        let our_fds = self.open_files.iter_fds();
        let shell_fds = shell
            .persistent_open_files()
            .iter_fds()
            .filter(|(fd, _)| !self.open_files.contains_fd(*fd));

        #[allow(clippy::needless_collect)]
        let all_fds: Vec<_> = our_fds
            .chain(shell_fds)
            .map(|(fd, file)| (fd, file.clone()))
            .collect();

        all_fds.into_iter()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
/// Policy for how to manage spawned external processes.
pub enum ProcessGroupPolicy {
    /// Place the process in a new process group.
    #[default]
    NewProcessGroup,
    /// Place the process in the same process group as its parent.
    SameProcessGroup,
}

#[async_trait::async_trait]
pub trait Execute {
    async fn execute(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error>;
}

#[async_trait::async_trait]
trait ExecuteInPipeline<SE: extensions::ShellExtensions> {
    async fn execute_in_pipeline(
        &self,
        context: PipelineExecutionContext<'_, SE>,
        params: ExecutionParameters,
    ) -> Result<ExecutionSpawnResult, error::Error>;
}

#[async_trait::async_trait]
impl Execute for ast::Program {
    async fn execute(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        let mut result = ExecutionResult::success();

        for command in &self.complete_commands {
            result = shell.run_complete_command(command, params).await?;

            // Check if we should stop executing subsequent commands
            if !result.is_normal_flow() {
                break;
            }
        }

        Ok(result)
    }
}

#[async_trait::async_trait]
impl Execute for ast::CompoundList {
    async fn execute(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        run_list(self, shell, params, false).await
    }
}

/// Runs a list of commands: every turn of a loop, and every branch and function, comes through
/// here.
///
/// # Arguments
///
/// * `list` - The list.
/// * `shell` - The shell.
/// * `params` - The parameters of its commands.
/// * `is_condition` - Whether it's the condition of another command, so that no failure in it ends
///   the shell.
pub(crate) async fn run_list(
    list: &ast::CompoundList,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    is_condition: IsCondition,
) -> Result<ExecutionResult, error::Error> {
    shell.check_nesting()?;
    let mut place = ListPlace::default();
    match quick::advance(list, &mut place, shell, params, is_condition) {
        Stop::Done(result) => Ok(result),
        Stop::Failed(error) => Err(error),
        stop => stack::roomy(run_on(list, place, stop, shell, params, is_condition)).await,
    }
}

/// Runs a list from where it can't go on by itself.
///
/// # Arguments
///
/// * `list` - The list.
/// * `place` - How far it has come.
/// * `stop` - Why it can't.
/// * `shell` - The shell.
/// * `params` - The parameters of its commands.
/// * `is_condition` - Whether it's the condition of another command.
fn run_on<'a>(
    list: &'a ast::CompoundList,
    mut place: ListPlace,
    mut stop: Stop<'a>,
    shell: &'a mut Shell<impl extensions::ShellExtensions>,
    params: &'a ExecutionParameters,
    is_condition: IsCondition,
) -> BoxFuture<'a, Result<ExecutionResult, error::Error>> {
    Box::pin(async move {
        loop {
            match stop {
                Stop::Done(result) => return Ok(result),
                Stop::Failed(error) => return Err(error),
                Stop::Pause => {
                    tokio::task::consume_budget().await;
                    place.go_on_after_pause();
                }
                Stop::Beside(ao_list) => {
                    let id = spawn_async_ao_list_in_task(ao_list, shell, params).id;
                    if shell.options().interactive && !shell.is_subshell() {
                        Box::pin(tell_of_background_job(shell, params, id)).await?;
                    }
                    place.go_on_beside();
                }
                Stop::Long(pipeline, is_condition) => {
                    let mut params = params.clone();
                    params.suppress_errexit = is_condition;
                    params.ends_shell &= place.is_at_end_of(list);
                    params.in_place = params.in_place.at(list, &place);
                    place.go_on(pipeline.execute(shell, &params).await?);
                }
                Stop::Compound(command, compound, is_condition) => {
                    let running = run_lone_compound(command, compound, shell, params, is_condition);
                    place.go_on(running.await?);
                }
                Stop::Call(call, is_condition) => {
                    place.go_on(run_call(call, shell, params, is_condition).await?);
                }
                Stop::Ended(result, is_condition) => {
                    let end = End {
                        checks_failure: !is_condition,
                        had_err_trap: true,
                        ends_in_subshell: false,
                    };
                    let mut params = shell.next_params(params);
                    params.suppress_errexit = is_condition;
                    place.go_on(Box::pin(conclude(result, end, shell, &params)).await?);
                }
            }
            stop = quick::advance(list, &mut place, shell, params, is_condition);
        }
    })
}

/// Runs a compound command that is a pipeline by itself, without redirections.
///
/// # Arguments
///
/// * `command` - The command.
/// * `compound` - The same.
/// * `shell` - The shell.
/// * `params` - The parameters of the list it's in.
/// * `is_condition` - Whether its failure is only an answer.
async fn run_lone_compound(
    command: &ast::Command,
    compound: &ast::CompoundCommand,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    is_condition: IsCondition,
) -> Result<ExecutionResult, error::Error> {
    shell.task_spawner().command_begins();
    shell.follow_variables();
    shell.set_current_cmd(command);
    let before = shell.last_exit_status();
    let end = End {
        checks_failure: !is_condition && !is_checked_by_its_commands(compound),
        had_err_trap: shell.traps().handles(TrapSignal::Err),
        ends_in_subshell: false,
    };
    if is_subshell(command) {
        shell.note_subshell(command, false);
    }
    let mut params = shell.next_params(params);
    params.suppress_errexit = is_condition;
    params.pipes.begin_command();

    let mut result = match run_compound(compound, shell, &params).await {
        Ok(result) => result,
        Err(error) => return Err(shell.reported_to(&params, error)),
    };
    if !result.is_success() {
        shell.keep_status_when_ended(before, result.exit_code);
    }
    shell.set_only_pipeline_status(result.exit_code.into());
    if result.ended_by.is_some() {
        report_ended_by(
            &mut result,
            std::slice::from_ref(command),
            &[],
            shell,
            &params,
        );
    }
    end_quickly_or(result, end, shell, &params).await
}

/// Runs a function that a simple command calls.
///
/// # Arguments
///
/// * `call` - The call.
/// * `shell` - The shell.
/// * `params` - The parameters of the list it's in.
/// * `is_condition` - Whether its failure is only an answer.
async fn run_call(
    call: Box<Call>,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    is_condition: IsCondition,
) -> Result<ExecutionResult, error::Error> {
    let Call {
        function,
        name,
        args,
    } = *call;
    let end = End {
        checks_failure: !is_condition,
        had_err_trap: shell.traps().handles(TrapSignal::Err),
        ends_in_subshell: false,
    };
    let mut call_params = shell.next_params(params);
    call_params.suppress_errexit = is_condition;
    call_params.pipes.begin_command();

    let last = args.last().unwrap_or(&name).clone();
    let context = commands::ExecutionContext::new(shell, name, call_params);
    let running = commands::invoke_shell_function(function, context, args.into_iter());
    let result = Box::pin(running).await;
    // Whatever its commands made of that, it's now the last argument of the call.
    shell.set_last_argument(&last);
    let result = result.or_else(|err| shell.failed_command(params.try_stderr(shell), err))?;
    shell.set_only_pipeline_status(result.exit_code.into());

    if !end.asks_for_more(&result, shell) {
        shell.set_last_exit_status(result.exit_code.into());
        return Ok(result);
    }
    let mut params = shell.next_params(params);
    params.suppress_errexit = is_condition;
    end_quickly_or(result, end, shell, &params).await
}

/// What is to be done once a pipeline has run.
#[derive(Clone, Copy)]
struct End {
    /// Whether its failure is one that ends the shell or runs the `ERR` trap.
    checks_failure: bool,
    /// Whether there was an `ERR` trap before it. Bash asks before a command whether its failure
    /// runs the trap: one that the command sets isn't for itself.
    had_err_trap: bool,
    /// Whether it's more than one command and the last is `( … )`: bash runs the trap for that
    /// one, and for the whole.
    ends_in_subshell: bool,
}

impl End {
    /// Whether there is anything to do but to note the status.
    ///
    /// # Arguments
    ///
    /// * `result` - What the pipeline came to.
    /// * `shell` - The shell.
    fn asks_for_more(
        self,
        result: &ExecutionResult,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> bool {
        let counts = self.checks_failure
            && !result.is_success()
            && result.is_normal_flow()
            && (self.had_err_trap || shell.options().exit_on_nonzero_command_exit);
        counts || shell.signals().has_pending()
    }
}

/// Ends a pipeline: at once if there's nothing to do but to note its status.
///
/// # Arguments
///
/// * `result` - What it came to.
/// * `end` - What is to be done.
/// * `shell` - The shell.
/// * `params` - The pipeline's parameters.
async fn end_quickly_or(
    result: ExecutionResult,
    end: End,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<ExecutionResult, error::Error> {
    shell.set_last_exit_status(result.exit_code.into());
    if !end.asks_for_more(&result, shell) {
        return Ok(result);
    }
    Box::pin(conclude(result, end, shell, params)).await
}

/// Does what is to be done once a pipeline has run, whose status the shell has: the `ERR` trap, the
/// end of the shell that `errexit` asks for, and the traps of signals. Returns what the pipeline
/// comes to then.
///
/// # Arguments
///
/// * `result` - What it came to.
/// * `end` - What is to be done.
/// * `shell` - The shell.
/// * `params` - The pipeline's parameters.
async fn conclude(
    mut result: ExecutionResult,
    end: End,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<ExecutionResult, error::Error> {
    // Fire the ERR trap if the pipeline failed in a non-conditional context.
    // We reuse `suppress_errexit` here because bash suppresses the ERR trap in
    // exactly the same contexts it suppresses errexit (conditionals, `!`-prefixed
    // pipelines, etc.). A pipeline that leaves this shell through `exit` or `return`
    // hasn't failed; its status is the one it leaves with. Only a stage run in this
    // shell can leave it: a stage in a shell of its own ended as a subshell, so
    // `: | exit 3` comes back here as a plain failed status.
    let is_over = shell.options().exit_on_nonzero_command_exit;
    let mut runs_again = end.ends_in_subshell && !is_over;
    while !result.is_success()
        && result.is_normal_flow()
        && end.checks_failure
        && end.had_err_trap
        && shell.traps().handles(TrapSignal::Err)
    {
        let handler = shell.invoke_trap_handler(TrapSignal::Err, params);
        let trap_result = Box::pin(handler).await?;

        // An `exit` or `return` in the handler takes effect here, with its own status;
        // a `break` or `continue`, with that of the failed pipeline.
        if trap_result.is_return_or_exit() {
            result = trap_result;
            shell.set_last_exit_status(result.exit_code.into());
        } else {
            result.next_control_flow = trap_result.next_control_flow;
        }
        if !std::mem::replace(&mut runs_again, false) {
            break;
        }
    }

    // Apply errexit if not suppressed (and not negated)
    if end.checks_failure && shell.apply_errexit_if_enabled(&mut result) {
        Box::pin(shell.leave_for_failure(&mut result, params)).await;
    }

    // Run the traps of the signals that arrived meanwhile.
    if result.is_normal_flow()
        && shell.signals().has_pending()
        && let Some(leaves) = shell.run_pending_traps(params).await?
    {
        result = leaves;
        shell.set_last_exit_status(result.exit_code.into());
    }
    Ok(result)
}

/// Starts running a compound command in a subshell of its own.
///
/// Borrowing `shell` for its task spawner inside an `async fn` makes the
/// compiler keep the whole `Shell` in that function's future across the next
/// `.await`, even after the task has taken it. Doing it here, in a function
/// that isn't `async`, keeps `Command::execute_in_pipeline`'s future small.
fn spawn_compound_in_subshell<SE: extensions::ShellExtensions>(
    mut shell: Box<Shell<SE>>,
    compound: ast::CompoundCommand,
    params: ExecutionParameters,
) -> impl Future<Output = tasks::TaskHandle<Result<ExecutionResult, error::Error>>> + use<SE> {
    let spawner = shell.task_spawner().clone();
    shell.leave_loops();
    let signals = Arc::clone(shell.signals());
    spawner.spawn_blocking(async move {
        // `( … )` runs in the stage's own shell, as in bash, not in another one.
        let mut params = params;
        let result = match &compound {
            ast::CompoundCommand::Subshell(subshell) => {
                shell.is_in_parentheses = true;
                let body = Body::begin(&subshell.list, &mut shell, &mut params);
                let run = subshell.list.execute(&mut shell, &params);
                let result = signals.run(run).await;
                body.end(result, &mut shell, &params)
            }
            compound => {
                shell.takes_errors = true;
                signals.run(compound.execute(&mut shell, &params)).await
            }
        };
        Ok(shell.end_subshell(result, &params).await)
    })
}

/// Tells an interactive shell's user of a job that has gone to the background.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - What the list that began it ran with.
/// * `id` - The job's number.
async fn tell_of_background_job(
    shell: &Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    id: usize,
) -> Result<(), error::Error> {
    let pid = shell.jobs().last_background_id().await.unwrap_or_default();
    writeln!(params.stderr(shell), "[{id}] {pid}")?;
    Ok(())
}

/// Starts running a command in the background. It's never made a part of what runs all the other
/// commands, which would need the room that this one takes on the stack at each level.
///
/// # Arguments
///
/// * `ao_list` - The command.
/// * `shell` - The shell it's a job of.
/// * `params` - The command's parameters.
#[inline(never)]
fn spawn_async_ao_list_in_task<'a, SE: extensions::ShellExtensions>(
    ao_list: &ast::AndOrList,
    shell: &'a mut Shell<SE>,
    params: &ExecutionParameters,
) -> &'a jobs::Job {
    // Clone the inputs.
    let mut cloned_shell = match ao_list.first.seq.as_slice() {
        [only] if ao_list.additional.is_empty() && has_substitution(only) => shell.to_subshell(),
        _ => shell.to_subshell_without_jobs(),
    };
    let mut cloned_params = shell.next_params(params);
    let mut cloned_ao_list = ao_list.clone();
    let command_line: Arc<str> = ao_list.job_text().into();

    // As in bash, `!` before all of a job has `set -e` not end it, and doesn't negate its status.
    if cloned_ao_list.additional.is_empty() {
        let is_negated = std::mem::take(&mut cloned_ao_list.first.bang);
        cloned_params.suppress_errexit |=
            is_negated && shell.options().exit_on_nonzero_command_exit;
        cloned_params.whole_job = Some(is_negated);
    }

    // A job that's one `( … )` runs it in the job's own shell, as in bash, not in another one.
    cloned_shell.is_in_parentheses = false;
    if cloned_ao_list.additional.is_empty()
        && let [ast::Command::Compound(command, _)] = cloned_ao_list.first.seq.as_mut_slice()
        && let ast::CompoundCommand::Subshell(ast::SubshellCommand { list, loc }) = command
    {
        cloned_shell.is_in_parentheses = true;
        cloned_params.in_place = InPlace::InGroup;
        *command = ast::CompoundCommand::BraceGroup(ast::BraceGroupCommand {
            list: list.clone(),
            loc: loc.clone(),
        });
    }

    // Mark the child shell as not interactive; we don't want it messing with the terminal too much.
    cloned_shell.options_mut().interactive = false;
    cloned_shell.leave_loops();
    cloned_params.is_whole_shell = cloned_ao_list.additional.is_empty();
    cloned_params.ends_shell = false;
    if cloned_params.is_whole_shell && cloned_params.in_place == InPlace::No {
        cloned_params.in_place = InPlace::Yes;
    }
    if !shell.options().enable_job_control {
        cloned_shell.traps_mut().ignore_interrupts();
        // Known before the job begins, for one that's interrupted before it does.
        if calls_own_command(&cloned_ao_list, &cloned_shell) {
            cloned_shell.traps_mut().heed_interrupts();
        }
        cloned_params.is_in_job = cloned_params.is_whole_shell;
    }

    // Redirect stdin to null, per spec.
    if let Ok(null) = openfiles::null() {
        cloned_params.set_fd(openfiles::OpenFiles::STDIN_FD, null);
    }

    cloned_params.give_files(&mut cloned_shell);
    cloned_params.redirects_shell = cloned_params.is_whole_shell;
    let is_one_command = cloned_params.is_whole_shell
        && cloned_ao_list.first.timed.is_none()
        && cloned_ao_list.first.seq.len() == 1;
    cloned_shell.takes_errors |= !is_one_command;

    // The job runs in a shell of its own, so only its status leaves it.
    let signals = Arc::clone(cloned_shell.signals());
    let job_signals = Arc::clone(&signals);
    let parent_signals = Arc::clone(shell.signals());
    signals.is_job_of(
        Arc::clone(&parent_signals),
        command_line.clone(),
        shell.working_dir().to_path_buf(),
    );
    let job = async move {
        let result = signals
            .run(cloned_ao_list.execute(&mut cloned_shell, &cloned_params))
            .await;
        let result = cloned_shell.end_subshell(result, &cloned_params).await;
        signals.report_ended_by(&result);
        parent_signals.send(TrapSignal::Signal(sys::signal::Signal::SIGCHLD));
        Ok(result)
    };
    let join_handle = shell
        .task_spawner()
        .spawn_job(job, shell, &command_line, &job_signals);

    let job = jobs::Job::new(
        [jobs::JobTask::Internal(join_handle)],
        command_line,
        jobs::JobState::Running,
    );
    shell.task_spawner().clone().job_begins(shell, params, &job);
    shell.jobs_mut().add_as_current(job)
}

/// Whether a background job is one call of a function or builtin that it names outright.
fn calls_own_command(
    ao_list: &ast::AndOrList,
    shell: &Shell<impl extensions::ShellExtensions>,
) -> bool {
    let [ast::Command::Simple(command)] = ao_list.first.seq.as_slice() else {
        return false;
    };
    ao_list.additional.is_empty()
        && command.word_or_name.as_ref().is_some_and(|word| {
            shell.funcs().get(&word.value).is_some()
                || shell
                    .builtins()
                    .get(&word.value)
                    .is_some_and(|builtin| builtin.is_enabled() && !builtin.is_program())
        })
}

#[async_trait::async_trait]
impl Execute for ast::AndOrList {
    async fn execute(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        let has_operators = !self.additional.is_empty();

        // For the first command, suppress errexit if there are more commands after it
        let mut result = if has_operators {
            let mut params = params.clone();
            params.suppress_errexit = true;
            self.first.execute(shell, &params).await?
        } else {
            self.first.execute(shell, params).await?
        };

        for (index, next_ao) in self.additional.iter().enumerate() {
            // Check for non-normal control flow.
            if !result.is_normal_flow() {
                break;
            }

            let (is_and, pipeline) = match next_ao {
                ast::AndOr::And(p) => (true, p),
                ast::AndOr::Or(p) => (false, p),
            };

            // If we short-circuit, then we don't break out of the whole loop
            // but we skip evaluating the current pipeline. We'll then continue
            // on and possibly evaluate a subsequent one (depending on the
            // operator before it).
            if is_and {
                if !result.is_success() {
                    continue;
                }
            } else if result.is_success() {
                continue;
            }

            // For the last command in the chain, use original params (errexit not suppressed)
            // For earlier commands, suppress errexit
            let mut params = params.clone();

            let is_last = index == self.additional.len() - 1;
            if !is_last {
                params.suppress_errexit = true;
            }

            result = pipeline.execute(shell, &params).await?;
        }

        Ok(result)
    }
}

#[async_trait::async_trait]
impl Execute for ast::Pipeline {
    async fn execute(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        if let Some(timed) = &self.timed {
            return Box::pin(run_timed(self, timed.is_posix_output(), shell, params)).await;
        }
        run_pipeline(self, shell, params).await
    }
}

/// Runs a pipeline that `time` stands before, and tells of the times, whatever else than `return`
/// or a signal it ends with.
///
/// # Arguments
///
/// * `pipeline` - The pipeline.
/// * `is_posix` - Whether it's `time -p`.
/// * `shell` - The shell.
/// * `params` - The pipeline's parameters.
async fn run_timed(
    pipeline: &ast::Pipeline,
    is_posix: bool,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<ExecutionResult, error::Error> {
    if let [command] = pipeline.seq.as_slice()
        && is_subshell(command)
    {
        let mut params = params.clone();
        params.times_body = Some(is_posix);
        return run_pipeline(pipeline, shell, &params).await;
    }

    // An exit trap may time what it does once a signal has ended the shell.
    let had_ended = shell.signals().root().is_left();
    let is_of_shell = pipeline.seq.is_empty() && shell.options().posix_mode;
    let timer = timing::Timer::start(params, is_posix, is_of_shell)?;
    let count = shell.timers.len();
    shell.timers.push(timer);
    let result = run_pipeline(pipeline, shell, params).await;
    let result = result.map_err(|error| shell.reported_to(params, error));
    let timer = if shell.timers.len() > count {
        shell.timers.drain(count..).next()
    } else {
        None
    };

    // A shell that a signal ends right now has no time for it.
    let is_ending = !had_ended && shell.signals().root().is_left();
    let returns = result
        .as_ref()
        .is_ok_and(|result| result.is_return_or_exit() && !result.is_exit());
    if let (Some(timer), false) = (timer, is_ending || returns) {
        timer.report(shell)?;
    }
    result
}

/// Runs a pipeline, without its `time`.
///
/// # Arguments
///
/// * `pipeline` - The pipeline.
/// * `shell` - The shell.
/// * `params` - The pipeline's parameters.
async fn run_pipeline(
    pipeline: &ast::Pipeline,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<ExecutionResult, error::Error> {
    let ends_shell = params.ends_shell
        && pipeline.timed.is_none()
        && !pipeline.bang
        && matches!(pipeline.seq.as_slice(), [ast::Command::Simple(_)]);
    let in_place = params.in_place.in_pipeline(pipeline, shell);
    let mut params = shell.next_params(params);
    params.ends_shell = ends_shell;
    params.in_place = in_place;
    let is_whole_shell = std::mem::take(&mut params.is_whole_shell);
    let whole_job = std::mem::take(&mut params.whole_job);
    params.is_job_command = false;
    // Bash checks no such status in a shell that the command is all there is to.
    let is_job_command = params.is_in_job
        && pipeline.timed.is_none()
        && matches!(pipeline.seq.as_slice(), [ast::Command::Simple(_)]);
    let is_body = std::mem::take(&mut params.is_body);
    let negates = pipeline.bang && !is_body;
    // What `time` says goes where the pipeline's own redirections don't lead.
    let redirects_shell = std::mem::take(&mut params.redirects_shell) && pipeline.timed.is_none();
    params.redirects_shell = redirects_shell && pipeline.seq.len() == 1;

    // Bash asks before a command whether its failure runs the ERR trap: one that the
    // command sets isn't for itself.
    let had_err_trap = shell.traps().handles(crate::traps::TrapSignal::Err);

    let ends_in_subshell = matches!(pipeline.seq.as_slice(), [_, .., last] if is_subshell(last));
    let is_exempt = params.suppress_errexit;

    // As in bash, only under `set -e` does a negated pipeline keep its commands from ending the
    // shell, and from the ERR trap.
    if negates && shell.options().exit_on_nonzero_command_exit {
        params.suppress_errexit = true;
    }

    // Spawn all the processes required for the pipeline, connecting outputs/inputs with pipes
    // as needed.
    let spawn_results = spawn_pipeline_processes(pipeline, shell, &params).await?;
    let never_ran = pipeline.seq.len() == 1
        && matches!(spawn_results.front(), Some(ExecutionSpawnResult::NotRun(_)));
    // A shell that only waits for several stages, each in a shell of its own, needs no files.
    if redirects_shell
        && pipeline.seq.len() > 1
        && !shell.options().run_last_pipeline_cmd_in_current_shell
    {
        shell.replace_open_files(std::iter::empty());
    }

    // Wait for the processes. This also has a side effect of updating pipeline status.
    let mut endings = vec![];
    let ending = wait_for_pipeline_processes_and_update_status(
        pipeline,
        spawn_results,
        &mut endings,
        shell,
        &params,
    );
    let mut result = Box::pin(ending).await?;

    // Say which signal ended the last of them, or have the shell that waits for this one say it.
    if result.ended_by.is_some() {
        if is_whole_shell {
            if let [_, _, ..] = endings.as_slice() {
                let commands = with_texts(&endings, &pipeline.seq);
                shell.signals().note_commands(commands);
            }
        } else {
            report_ended_by(&mut result, &pipeline.seq, &endings, shell, &params);
        }
    }

    // A last `( … )` has the ERR trap run for itself, whatever the pipeline comes to.
    let is_checked = !is_exempt && !shell.options().exit_on_nonzero_command_exit;
    if negates && ends_in_subshell && is_checked {
        let end = End {
            checks_failure: true,
            had_err_trap,
            ends_in_subshell: false,
        };
        result = end_quickly_or(result, end, shell, &params).await?;
    }

    // Invert the exit code if requested. Bash doesn't for a command that never ran, but in a job.
    let negates_status = if never_ran {
        whole_job == Some(true)
    } else {
        negates
    };
    if negates_status && !result.is_return_or_exit() {
        result.exit_code = ExecutionExitCode::from(if result.is_success() { 1 } else { 0 });
    }

    // Bash checks a status for `errexit` and the ERR trap where the failure happens, not
    // again for the compound command around it: `if true; then false && x; fi` fails with
    // `false`'s status, which the `&&` list exempted, and the shell goes on. A compound
    // command that never ran, for a redirection that failed, has had no such check, and in a job
    // it gets none.
    let end = End {
        checks_failure: !params.suppress_errexit
            && !negates
            && (!is_body || pipeline.bang)
            && !is_job_command
            && !is_replaced_by(pipeline, shell)
            && if never_ran {
                whole_job.is_none()
            } else {
                !is_checked_by_its_own_commands(pipeline)
            },
        had_err_trap,
        ends_in_subshell,
    };
    end_quickly_or(result, end, shell, &params).await
}

/// Returns whether bash has a program take the place of the subshell that a pipeline is all of: it
/// has none for a command with redirections.
///
/// # Arguments
///
/// * `pipeline` - The pipeline, which has run.
/// * `shell` - The shell it ran in.
fn is_replaced_by(
    pipeline: &ast::Pipeline,
    shell: &Shell<impl extensions::ShellExtensions>,
) -> bool {
    shell.leaving == crate::shell::Leaving::ForProgram
        && shell.is_subshell()
        && matches!(pipeline.seq.as_slice(), [ast::Command::Simple(command)] if !is_redirected(command))
}

/// Whether the pipeline is a lone compound command that only runs other commands in this shell, so
/// `errexit` and the ERR trap have already been applied to whichever of them failed. A subshell, an
/// arithmetic command and an extended test have a status of their own, as a pipeline of several
/// commands does.
const fn is_checked_by_its_own_commands(pipeline: &ast::Pipeline) -> bool {
    match pipeline.seq.as_slice() {
        [ast::Command::Compound(command, _)] => is_checked_by_its_commands(command),
        _ => false,
    }
}

/// Whether a compound command only runs other commands in this shell, so that `errexit` and the
/// `ERR` trap have already been applied to whichever of them failed.
///
/// # Arguments
///
/// * `command` - The command.
const fn is_checked_by_its_commands(command: &ast::CompoundCommand) -> bool {
    match command {
        ast::CompoundCommand::ArithmeticForClause(_)
        | ast::CompoundCommand::BraceGroup(_)
        | ast::CompoundCommand::ForClause(_)
        | ast::CompoundCommand::SelectClause(_)
        | ast::CompoundCommand::CaseClause(_)
        | ast::CompoundCommand::IfClause(_)
        | ast::CompoundCommand::WhileClause(_)
        | ast::CompoundCommand::UntilClause(_) => true,
        ast::CompoundCommand::Arithmetic(_)
        | ast::CompoundCommand::Subshell(_)
        | ast::CompoundCommand::Coprocess(_)
        | ast::CompoundCommand::ExtendedTest(_) => false,
    }
}

/// Whether a command is `( … )`.
///
/// # Arguments
///
/// * `command` - The command.
const fn is_subshell(command: &ast::Command) -> bool {
    matches!(
        command,
        ast::Command::Compound(ast::CompoundCommand::Subshell(_), _)
    )
}

/// Whether a list is only one `( … )`, whose status is that of the list.
///
/// # Arguments
///
/// * `list` - The list.
const fn is_one_subshell(list: &ast::CompoundList) -> bool {
    let [ast::CompoundListItem(only, ast::SeparatorOperator::Sequence)] = list.0.as_slice() else {
        return false;
    };
    only.additional.is_empty()
        && !only.first.bang
        && matches!(only.first.seq.as_slice(), [command] if is_subshell(command))
}

/// What is done around the list of a `( … )`, in the shell that runs it.
struct Body {
    /// Whether `!` stands before the only pipeline in there.
    negates: bool,
    /// Whether `time` stands before it all.
    is_timed: bool,
}

impl Body {
    /// Begins.
    ///
    /// # Arguments
    ///
    /// * `list` - The list.
    /// * `shell` - The shell that runs it.
    /// * `params` - The parameters of the `( … )`, which become the list's.
    fn begin(
        list: &ast::CompoundList,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &mut ExecutionParameters,
    ) -> Self {
        shell.takes_errors = true;
        params.in_place = InPlace::in_subshell(list);
        let only = match list.0.as_slice() {
            [ast::CompoundListItem(only, ast::SeparatorOperator::Sequence)]
                if only.additional.is_empty() =>
            {
                Some(&only.first)
            }
            _ => None,
        };
        let is_subshell = |only: &ast::Pipeline| {
            only.timed.is_none() && matches!(only.seq.as_slice(), [command] if is_subshell(command))
        };
        let negates = only.is_some_and(|only| only.bang);
        params.is_body = negates || params.times_body.is_none() && only.is_some_and(is_subshell);

        // As in bash, of two `time` only the inner one tells.
        let is_posix = params.times_body.take();
        let timer = is_posix
            .filter(|_| only.is_none_or(|only| only.timed.is_none()))
            .and_then(|is_posix| timing::Timer::start(params, is_posix, false).ok());
        let is_timed = timer.is_some();
        if is_timed {
            // The shell stays for that.
            params.in_place = InPlace::No;
        }
        shell.timers.extend(timer);
        Self { negates, is_timed }
    }

    /// Ends. Returns what the list comes to.
    ///
    /// # Arguments
    ///
    /// * `result` - What it ended with.
    /// * `shell` - The shell.
    /// * `params` - The list's parameters.
    fn end(
        self,
        result: Result<ExecutionResult, error::Error>,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        if !self.negates && !self.is_timed {
            return result;
        }
        let result = result.map_err(|error| shell.reported_to(params, error));
        let returns = result
            .as_ref()
            .is_ok_and(|result| result.is_return_or_exit() && !result.is_exit());
        if shell.leaving != crate::shell::Leaving::ForProgram
            && !returns
            && shell.signals().ended_by().is_none()
            && let Some(timer) = shell.timers.pop()
        {
            timer.report(shell)?;
        }
        if !self.negates || shell.leaving != crate::shell::Leaving::No {
            return result;
        }
        let has_worked = result.is_ok_and(|result| result.is_success());
        Ok(ExecutionResult::new(has_worked.into()))
    }
}

/// Returns the subshell for a command of a pipeline: it knows the jobs of its shell only if the
/// command lists them.
///
/// # Arguments
///
/// * `command` - The command.
/// * `shell` - The shell the pipeline runs in.
fn subshell_for<SE: extensions::ShellExtensions>(
    command: &ast::Command,
    shell: &Shell<SE>,
) -> Box<Shell<SE>> {
    if lists_jobs(command) {
        shell.to_subshell()
    } else {
        shell.to_subshell_without_jobs()
    }
}

/// Notes for `$LINENO` and `$BASH_COMMAND` which stage of a pipeline is about to start.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `command` - The stage.
/// * `is_last` - Whether it's the last one.
/// * `is_negated` - Whether a `!` stands before it, as its pipeline's only stage.
fn note_stage(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    command: &ast::Command,
    is_last: bool,
    is_negated: bool,
) {
    if matches!(command, ast::Command::Simple(_)) || is_subshell(command) {
        shell.set_current_cmd(command);
    }
    if is_last && is_subshell(command) {
        shell.note_subshell(command, is_negated);
    }
}

/// One end of each pipe of a pipeline, in the order its commands take them from the back. `None`
/// stands for the standard input that the first command keeps.
type PipeEnds = Vec<Option<openfiles::OpenFile>>;

/// The pipes between the commands of a pipeline, the ends to read and the ends to write; none for
/// a command alone.
///
/// # Arguments
///
/// * `len` - How many commands the pipeline has.
fn pipes_between(len: usize) -> Result<(PipeEnds, PipeEnds), error::Error> {
    if len < 2 {
        return Ok((vec![], vec![]));
    }
    let mut readers = Vec::with_capacity(len);
    let mut writers = Vec::with_capacity(len - 1);
    for _ in 1..len {
        let (reader, writer) = sys::pipes::pipe()?;
        readers.push(Some(reader.into()));
        writers.push(Some(writer.into()));
    }
    readers.push(None);
    Ok((readers, writers))
}

async fn spawn_pipeline_processes(
    pipeline: &ast::Pipeline,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<VecDeque<ExecutionSpawnResult>, error::Error> {
    let pipeline_len = pipeline.seq.len();
    let (mut pipe_readers, mut pipe_writers) = pipes_between(pipeline_len)?;
    let mut spawn_results = VecDeque::new();
    let mut process_group_id: Option<i32> = None;

    for (current_pipeline_index, command) in pipeline.seq.iter().enumerate() {
        //
        // We run a command directly in the current shell if either of the following is true:
        //     * There's only one command in the pipeline.
        //     * This is the *last* command in the pipeline, the lastpipe option is enabled, and job
        //       monitoring is disabled.
        // Otherwise, we spawn a separate subshell for each command in the pipeline.
        //

        let run_in_current_shell = pipeline_len == 1
            || (current_pipeline_index == pipeline_len - 1
                && shell.options().run_last_pipeline_cmd_in_current_shell
                && !shell.options().enable_job_control);

        if current_pipeline_index > 0
            && (run_in_current_shell || shell.traps().handles(TrapSignal::Debug))
        {
            shell.task_spawner().runs_beside_others();
        }

        // Set up parameters appropriate for this command.
        let mut cmd_params = params.clone();
        let is_in_job = std::mem::take(&mut cmd_params.is_in_job);
        cmd_params.is_job_command = is_in_job && matches!(command, ast::Command::Simple(_));
        cmd_params.pipes.begin_command();

        // Install pipes.
        if let Some(Some(reader)) = pipe_readers.pop() {
            cmd_params.open_files.set_fd(OpenFiles::STDIN_FD, reader);
        }
        if let Some(Some(writer)) = pipe_writers.pop() {
            cmd_params.open_files.set_fd(OpenFiles::STDOUT_FD, writer);
        }

        // A stage in a shell of its own is where this one is too, unless it's a compound command
        // that others are in.
        let is_last = current_pipeline_index == pipeline_len - 1;
        note_stage(shell, command, is_last, pipeline.bang && pipeline_len == 1);
        if let ast::Command::Simple(simple) = command
            && !shell.options().do_not_execute_commands
        {
            shell.note_command(simple);
            if let Some(result) = shell.run_debug_trap(params).await? {
                let is_over = !result.is_normal_flow();
                spawn_results.push_back(result.into());
                if is_over {
                    break;
                }
                continue;
            }
        }

        // A stage in a shell of its own is a subshell: an error ends the stage
        // alone, reported on the stage's standard error.
        let stage_params = (!run_in_current_shell).then(|| cmd_params.clone());

        let pipeline_context = if !run_in_current_shell {
            // Make sure that all commands in the pipeline are in the same process group.
            if current_pipeline_index > 0 {
                cmd_params.stay_in_process_group();
            }

            let mut target = subshell_for(command, shell);
            target.is_in_parentheses = false;
            if let Some(next) = pipeline.seq.get(current_pipeline_index + 1) {
                target.note_reader(next);
            }
            if matches!(command, ast::Command::Simple(_)) {
                target.count_level_later();
            }
            if is_in_job {
                target.traps_mut().ignore_interrupts();
            }

            PipelineExecutionContext {
                shell: commands::ShellForCommand::OwnedShell {
                    target,
                    parent: shell,
                },
                process_group_id,
            }
        } else {
            PipelineExecutionContext {
                shell: commands::ShellForCommand::ParentShell(shell),
                process_group_id,
            }
        };

        let spawn_result = match command
            .execute_in_pipeline(pipeline_context, cmd_params)
            .await
        {
            // A stage in a shell of its own that's done already ends here. It set no trap, for
            // a stage that runs shell code is a task of its own.
            Ok(ExecutionSpawnResult::Completed(result)) if !run_in_current_shell => {
                ExecutionResult::from(result.exit_code).into()
            }
            Ok(spawn_result) => spawn_result,
            Err(error) => {
                let Some(stage_params) = &stage_params else {
                    return Err(error);
                };
                shell.report_error(stage_params.try_stderr(shell), &error);
                ExecutionResult::from(error.exit_code_in(shell)).into()
            }
        };

        // Update the process group ID if something was spawned.
        if let ExecutionSpawnResult::StartedProcess(child) = &spawn_result {
            if process_group_id.is_none() {
                process_group_id = child.pgid();
            }
        }

        spawn_results.push_back(spawn_result);
    }

    Ok(spawn_results)
}

async fn wait_for_pipeline_processes_and_update_status(
    pipeline: &ast::Pipeline,
    mut process_spawn_results: VecDeque<ExecutionSpawnResult>,
    endings: &mut Vec<Ending>,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<ExecutionResult, error::Error> {
    let mut result = ExecutionResult::success();
    let mut stopped_children = vec![];
    let mut last_failure: Option<(ExecutionExitCode, Ending)> = None;
    let before = shell.last_exit_status();

    // Clear our the pipeline status so we can start filling it out.
    shell.last_pipeline_statuses_mut().clear();

    let is_single = pipeline.seq.len() == 1;
    let has_job_control = shell.options().enable_job_control && !shell.is_subshell();
    let mut stopped_by = None;
    let mut is_interrupted = false;
    let mut waiting = (!is_single).then(|| shell.signals().wait_for_children());
    while let Some(mut child) = process_spawn_results.pop_front() {
        let is_child = !is_single || matches!(child, ExecutionSpawnResult::StartedProcess(_));
        if has_job_control {
            child.control();
        }
        let wait_result = if let Some(signal) = stopped_by {
            child.poll(signal).await?
        } else {
            if let ExecutionSpawnResult::StartedProcess(process) = &child
                && is_single
            {
                process.wait_briefly();
            }
            child.wait().await?
        };

        match wait_result {
            ExecutionWaitResult::Completed(current_result) => {
                result = current_result;
                is_interrupted |= result.ended_by == Some(Signal::SIGINT as i32);
                if let Some(waiting) = &mut waiting {
                    waiting.child_ended(result.ended_by);
                }
                if is_child {
                    shell.note_child_ended();
                }
                shell.set_last_exit_status(result.exit_code.into());
                shell
                    .last_pipeline_statuses_mut()
                    .push(result.exit_code.into());

                // Track the last failure for pipefail option
                let ending = Ending::of(&result);
                if !result.is_success() {
                    shell.keep_status_when_ended(before, result.exit_code);
                    last_failure = Some((result.exit_code, ending));
                }
                if !is_single {
                    endings.push(ending);
                }
            }
            ExecutionWaitResult::Stopped(child, signal) => {
                stopped_by = Some(signal);
                result = ExecutionResult::stopped(signal);
                shell.set_last_exit_status(result.exit_code.into());
                shell
                    .last_pipeline_statuses_mut()
                    .push(result.exit_code.into());

                stopped_children.push(jobs::JobTask::External(child));
            }
        }
    }

    // Apply pipefail semantics if enabled
    if shell.options().return_last_failure_from_pipeline {
        if let Some((exit_code, ending)) = last_failure {
            result.exit_code = exit_code;
            result.ended_by = ending.signal;
            result.pid = ending.pid;
            result.has_dumped_core = ending.has_dumped_core;
        }
    }

    if shell.options().interactive {
        sys::terminal::move_self_to_foreground()?;
    }

    if has_job_control && shell.signals().take_waited() {
        shell.task_spawner().clone().pipeline_ended(shell, params);
    }

    // If there were stopped jobs, then encapsulate the pipeline as a managed job and hand it
    // off to the job manager.
    if let Some(signal) = stopped_by {
        let job = shell.jobs_mut().add_as_current(jobs::Job::new(
            stopped_children,
            pipeline.to_string().into(),
            jobs::JobState::Stopped(signal),
        ));

        let formatted = job.to_string();

        // A terminal shows `^Z` before it. A script says nothing.
        if shell.options().tells_of_jobs() && !shell.jobs().is_substitution() {
            writeln!(params.stderr(shell), "\n{formatted}")?;
        }
    }

    if is_interrupted && let Some(ended) = end_by_interrupt(pipeline, shell) {
        return Ok(ended);
    }

    Ok(result)
}

/// Has a shell with job control end after a command that `INT` ended, and returns what the pipeline
/// leaves then. A terminal's Ctrl-C reaches only the job, so the shell does the same itself. Bash
/// goes on after a subshell.
///
/// # Arguments
///
/// * `pipeline` - The pipeline that the command is one of.
/// * `shell` - The shell.
fn end_by_interrupt(
    pipeline: &ast::Pipeline,
    shell: &Shell<impl extensions::ShellExtensions>,
) -> Option<ExecutionResult> {
    if !shell.options().enable_job_control {
        return None;
    }
    let is_interactive = shell.options().interactive;
    if shell.is_subshell() {
        if is_interactive {
            // Bash's subshell is in the job, too.
            shell
                .signals()
                .send_to_group(TrapSignal::Signal(Signal::SIGINT));
        }
        return None;
    }
    if shell.signals().handles(TrapSignal::Signal(Signal::SIGINT)) {
        return None;
    }
    if is_interactive {
        shell.signals().interrupt_command();
        return None;
    }
    let is_subshell = |command: &ast::Command| matches!(command, ast::Command::Compound(..));
    if pipeline.seq.iter().any(is_subshell) {
        return None;
    }
    let mut result = ExecutionResult::new(130);
    result.next_control_flow = crate::ExecutionControlFlow::ExitShell;
    Some(result)
}

/// Returns how the commands of a pipeline ended, each with its text.
///
/// # Arguments
///
/// * `endings` - How they ended.
/// * `commands` - The commands.
fn with_texts(endings: &[Ending], commands: &[ast::Command]) -> Vec<(Ending, Arc<str>)> {
    let texts = commands.iter().map(|command| command.to_string().into());
    endings.iter().copied().zip(texts).collect()
}

/// Says that a signal ended a program or subshell, as bash does for any but `INT` and `PIPE`: a
/// crash would otherwise leave nothing but its status. The command is named unless the signal is
/// `TERM` or the shell has a trap for it. A shell that a signal ends as well says nothing any more.
///
/// # Arguments
///
/// * `result` - The result of the pipeline, which doesn't tell of the signal afterwards.
/// * `commands` - The commands of the pipeline.
/// * `endings` - How each of them ended, if they are several.
/// * `shell` - The shell.
/// * `params` - The parameters of the pipeline.
fn report_ended_by(
    result: &mut ExecutionResult,
    commands: &[ast::Command],
    endings: &[Ending],
    shell: &Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) {
    let ending = Ending::of(result);
    result.take_ending();
    let signals = shell.signals();
    let Some(signal) = ending
        .signal
        .filter(|signal| crate::signals::is_told(*signal))
    else {
        return;
    };
    if signals.ending().is_some() || signals.is_silent() || crate::signals::is_told_to_stop() {
        return;
    }
    let is_expected = signal == Signal::SIGTERM as i32
        || TrapSignal::try_from(signal).is_ok_and(|signal| shell.traps().has_trap(signal));
    let endings = if endings.is_empty() {
        std::slice::from_ref(&ending)
    } else {
        endings
    };
    let commands = with_texts(endings, commands);
    let last = commands.last().map(|(_, text)| Arc::clone(text));
    let job = crate::endings::EndedJob {
        commands,
        ending,
        command_line: last.filter(|_| !is_expected),
        folder: None,
    };
    shell.tell_of_ending(&job, params);
}

#[async_trait::async_trait]
impl<SE: extensions::ShellExtensions> ExecuteInPipeline<SE> for ast::Command {
    async fn execute_in_pipeline(
        &self,
        mut pipeline_context: PipelineExecutionContext<'_, SE>,
        mut params: ExecutionParameters,
    ) -> Result<ExecutionSpawnResult, error::Error> {
        if pipeline_context.shell.options().do_not_execute_commands {
            return Ok(ExecutionSpawnResult::Completed(ExecutionResult::success()));
        }

        // So are those of a stage in a shell of its own.
        params.redirects_shell |= matches!(
            pipeline_context.shell,
            commands::ShellForCommand::OwnedShell { .. }
        );
        pipeline_context.shell.task_spawner().command_begins();
        pipeline_context.shell.follow_variables();
        // Updates the shell with information about the currently executing command, which has that
        // of a simple one from the pipeline.
        if !matches!(self, Self::Simple(_)) {
            pipeline_context.shell.set_current_cmd(self);
        }

        match self {
            Self::Simple(simple) => simple.execute_in_pipeline(pipeline_context, params).await,
            Self::Compound(compound, redirects) => {
                // Set up any additional redirects.
                let redirects_shell = std::mem::take(&mut params.redirects_shell);
                if let Some(redirects) = redirects {
                    for redirect in &redirects.0 {
                        if let Err(e) =
                            setup_redirect(&mut pipeline_context.shell, &mut params, redirect).await
                        {
                            // Those of a subshell are expanded in it.
                            let is_in_subshell =
                                matches!(compound, ast::CompoundCommand::Subshell(_));
                            if e.is_fatal() && !is_in_subshell {
                                if redirects_shell {
                                    params.give_files(&mut pipeline_context.shell);
                                }
                                return Err(e);
                            }

                            let shell = &pipeline_context.shell;
                            let _ = shell.display_error(&mut params.stderr(shell), &e);
                            let result = ExecutionResult::from(e.exit_code_in(shell));
                            // An error that ends the subshell is how it ended.
                            return Ok(if e.is_fatal() {
                                result.into()
                            } else {
                                ExecutionSpawnResult::NotRun(result)
                            });
                        }
                    }
                    if redirects_shell {
                        params.give_files(&mut pipeline_context.shell);
                    }
                }

                match pipeline_context.shell {
                    // An owned shell is a discarded clone, so this stage can run asynchronously.
                    // That lets the pipeline start readers before writers fill the pipe.
                    commands::ShellForCommand::OwnedShell { target, .. } => {
                        let task = spawn_compound_in_subshell(target, compound.clone(), params);
                        Ok(ExecutionSpawnResult::StartedTask(task.await))
                    }
                    commands::ShellForCommand::ParentShell(shell) => {
                        shell.takes_errors |= redirects_shell;
                        match compound.execute(shell, &params).await {
                            Ok(result) => Ok(result.into()),
                            Err(error) => Err(shell.reported_to(&params, error)),
                        }
                    }
                }
            }
            Self::Function(func) => Ok(func
                .execute(&mut pipeline_context.shell, &params)
                .await?
                .into()),
        }
    }
}

enum WhileOrUntil {
    While,
    Until,
}

#[async_trait::async_trait]
impl Execute for ast::CompoundCommand {
    async fn execute(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        run_compound(self, shell, params).await
    }
}

/// Runs a compound command. It isn't an `async fn`: what it returns would then be made once more,
/// around the one that the command itself has.
///
/// # Arguments
///
/// * `compound` - The command.
/// * `shell` - The shell.
/// * `params` - Its parameters.
pub(crate) fn run_compound<'a>(
    compound: &'a ast::CompoundCommand,
    shell: &'a mut Shell<impl extensions::ShellExtensions>,
    params: &'a ExecutionParameters,
) -> BoxFuture<'a, Result<ExecutionResult, error::Error>> {
    match compound {
        ast::CompoundCommand::BraceGroup(group) if params.in_place == InPlace::InGroup => {
            Box::pin(async {
                let mut params = params.clone();
                let body = Body::begin(&group.list, shell, &mut params);
                params.redirects_shell = is_one_subshell(&group.list);
                let result = run_list(&group.list, shell, &params, false).await;
                body.end(result, shell, &params)
            })
        }
        ast::CompoundCommand::BraceGroup(group) => {
            Box::pin(run_list(&group.list, shell, params, false))
        }
        ast::CompoundCommand::Subshell(subshell) => {
            Box::pin(run_subshell(&subshell.list, shell, params))
        }
        ast::CompoundCommand::ForClause(f) => f.execute(shell, params),
        ast::CompoundCommand::SelectClause(s) => s.execute(shell, params),
        ast::CompoundCommand::CaseClause(c) => c.execute(shell, params),
        ast::CompoundCommand::IfClause(i) => i.execute(shell, params),
        ast::CompoundCommand::WhileClause(clause) => {
            Box::pin(run_while(clause, WhileOrUntil::While, shell, params))
        }
        ast::CompoundCommand::UntilClause(clause) => {
            Box::pin(run_while(clause, WhileOrUntil::Until, shell, params))
        }
        ast::CompoundCommand::Arithmetic(a) => a.execute(shell, params),
        ast::CompoundCommand::ArithmeticForClause(a) => a.execute(shell, params),
        ast::CompoundCommand::Coprocess(c) => c.execute(shell, params),
        ast::CompoundCommand::ExtendedTest(e) => {
            Box::pin(run_extended_test(compound, &e.expr, shell, params))
        }
    }
}

/// Runs `( … )`.
///
/// # Arguments
///
/// * `list` - What is in it.
/// * `shell` - The shell.
/// * `params` - Its parameters.
async fn run_subshell(
    list: &ast::CompoundList,
    shell: &Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<ExecutionResult, error::Error> {
    // Clone off a new subshell, and run the body of the subshell there.
    // TODO(source-info): Do we need to reset the line number?
    let mut subshell = shell.to_subshell_without_jobs();
    subshell.leave_loops();
    subshell.is_in_parentheses = true;
    let mut params = params.clone();
    let body = Body::begin(list, &mut subshell, &mut params);
    let params = &params;

    // Handle errors within the subshell context to prevent fatal errors
    // from propagating to the parent shell.
    let signals = Arc::clone(subshell.signals());
    let mut waiting = shell.signals().wait_for_children();
    let result = signals.run(list.execute(&mut subshell, params)).await;
    let result = body.end(result, &mut subshell, params);
    let result = subshell.end_subshell(result, params).await;
    waiting.child_ended(result.ended_by);
    shell.note_child_ended();
    Ok(result)
}

/// Runs `[[ … ]]`.
///
/// # Arguments
///
/// * `command` - The command.
/// * `expr` - What is in it.
/// * `shell` - The shell.
/// * `params` - Its parameters.
async fn run_extended_test(
    command: &ast::CompoundCommand,
    expr: &ast::ExtendedTestExpr,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<ExecutionResult, error::Error> {
    shell.note_command(command);
    if let Some(result) = shell.run_debug_trap(params).await? {
        return Ok(result);
    }
    let value = extendedtests::eval_extended_test_expr(expr, shell, params).await;
    if let Err(err) = &value
        && matches!(err.kind(), error::ErrorKind::InvalidRegexError(..))
    {
        return Ok(ExecutionExitCode::InvalidUsage.into());
    }
    Ok(match report_evaluation(shell, params, value)? {
        Some(true) => ExecutionResult::success(),
        Some(false) | None => ExecutionResult::general_error(),
    })
}

/// Returns the subshell that a coprocess runs in.
///
/// # Arguments
///
/// * `shell` - The shell that starts it.
/// * `ends` - The descriptors by which that shell reaches it, which it doesn't get.
fn coprocess_shell<SE: extensions::ShellExtensions>(
    shell: &Shell<SE>,
    ends: [ShellFd; 2],
) -> Box<Shell<SE>> {
    let mut coprocess = shell.to_subshell_without_jobs();
    coprocess.options_mut().interactive = false;
    coprocess.leave_loops();
    coprocess.is_in_parentheses = true;
    coprocess.takes_errors = true;
    for fd in ends {
        coprocess.open_files_mut().remove_fd(fd);
    }
    if !shell.options().enable_job_control {
        coprocess.traps_mut().ignore_interrupts();
    }
    coprocess
}

#[async_trait::async_trait]
impl Execute for ast::CoprocessCommand {
    async fn execute(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        if shell.options().do_not_execute_commands {
            return Ok(ExecutionResult::success());
        }

        // Resolve the name of the variable that will receive the coprocess's file descriptors.
        let name = self
            .name
            .as_ref()
            .map_or(Cow::Borrowed("COPROC"), |w| Cow::Owned(w.to_string()));

        if !valid_variable_name(&name) {
            shell.complain(
                params,
                None,
                format_args!("`{name}': not a valid identifier"),
            );
            return Ok(ExecutionExitCode::GeneralError.into());
        }

        // Set up the pipes that we'll use to communicate with the coprocess.
        let (stdin_reader, stdin_writer) = sys::pipes::pipe()?;
        let (stdout_reader, stdout_writer) = sys::pipes::pipe()?;

        // Allocate new fds in the (parent) shell for the read end of the coprocess's stdout
        // and the write end of the coprocess's stdin.
        let stdout_fd = shell.open_files_mut().add(stdout_reader.into())?;
        let stdin_fd = shell.open_files_mut().add(stdin_writer.into())?;

        let mut child_shell = coprocess_shell(shell, [stdout_fd, stdin_fd]);

        // Setup redirection for the coprocess's shell's stdin/stdout.
        let mut child_params = params.clone();
        if matches!(*self.body, ast::Command::Simple(_)) {
            child_params.in_place = InPlace::Yes;
        }
        child_params
            .open_files
            .set_fd(OpenFiles::STDIN_FD, stdin_reader.into());
        child_params
            .open_files
            .set_fd(OpenFiles::STDOUT_FD, stdout_writer.into());
        child_params.give_files(&mut child_shell);
        child_params.redirects_shell = is_subshell(&self.body);

        let body = self.body.clone();
        let command_line: Arc<str> = self.to_string().into();
        let signals = Arc::clone(child_shell.signals());
        signals.is_job_of(
            Arc::clone(shell.signals()),
            Arc::clone(&command_line),
            shell.working_dir().to_path_buf(),
        );
        let job_signals = Arc::clone(&signals);
        let job_result_signals = Arc::clone(&signals);
        let parent_signals = Arc::clone(shell.signals());
        let job = async move {
            let end_params = child_params.clone();
            let pipeline_context = PipelineExecutionContext {
                shell: commands::ShellForCommand::ParentShell(&mut child_shell),
                process_group_id: None,
            };
            let result = signals
                .run(async {
                    let spawn_result = body
                        .execute_in_pipeline(pipeline_context, child_params)
                        .await?;
                    Ok(spawn_result.wait().await?.into())
                })
                .await;
            let result = child_shell.end_subshell(result, &end_params).await;
            job_result_signals.report_ended_by(&result);
            parent_signals.send(TrapSignal::Signal(sys::signal::Signal::SIGCHLD));
            Ok(result)
        };
        let join_handle = shell
            .task_spawner()
            .spawn_job(job, shell, &command_line, &job_signals);

        let job = jobs::Job::new(
            [jobs::JobTask::Internal(join_handle)],
            command_line,
            jobs::JobState::Running,
        );
        shell.task_spawner().clone().job_begins(shell, params, &job);
        shell.jobs_mut().add_as_current(job);

        if shell
            .env()
            .get(name.as_ref())
            .is_some_and(|(_, var)| var.is_readonly())
        {
            let err = error::ErrorKind::ReadonlyVariable(name.into_owned()).into();
            let _ = shell.display_error(&mut params.stderr(shell), &err);
            return Ok(ExecutionResult::success());
        }

        // Fill out the fd variable.
        let arr_value = ShellValue::from(vec![stdout_fd.to_string(), stdin_fd.to_string()]);
        shell
            .env_mut()
            .set_global(name.clone(), ShellVariable::new(arr_value))?;

        // Set the process ID for the coprocess in a separate variable with the _PID suffix.
        let pid = shell.jobs().last_background_id().await;
        let pid_name = format!("{name}_PID");
        shell.env_mut().set_global(
            pid_name,
            ShellVariable::new(pid.map_or_else(String::new, |pid| pid.to_string())),
        )?;

        Ok(ExecutionResult::success())
    }
}

#[async_trait::async_trait]
impl Execute for ast::ForClauseCommand {
    async fn execute(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        let mut result = ExecutionResult::success();
        if !has_valid_name(self, shell, params)? {
            return Ok(ExecutionResult::general_error());
        }
        let expanded_values = loop_values(self, shell, params).await?;

        let mut shell = shell.enter_loop(self.line());
        let shell = &mut *shell;
        let header = std::format!("{:#}", self.header());
        let position = self.location().map(|span| span.start);
        for value in expanded_values {
            shell.set_current_position(position.clone(), self.line());
            shell.note_command_text(&header);
            let skipped = shell.run_debug_trap(params).await?;
            result = if let Some(skipped) = skipped {
                if skipped.is_normal_flow() {
                    result = ExecutionResult::general_error();
                    continue;
                }
                skipped
            } else {
                if shell.options().print_commands_and_arguments {
                    shell.trace_command(params, self.header().to_string()).await;
                }

                if let Some(variable) = shell.env_mut().plain_or_new(&self.variable_name) {
                    *variable = value;
                } else if !Box::pin(set_loop_variable(self, shell, params, value)).await? {
                    result = ExecutionResult::general_error();
                    break;
                }

                run_list(&self.body.list, shell, params, false).await?
            };
            if result.is_return_or_exit() {
                break;
            }

            let is_break = result.is_break();

            result.next_control_flow = result.next_control_flow.try_decrement_loop_levels();

            if is_break || result.is_continue() {
                break;
            }
        }

        shell.set_last_exit_status(result.exit_code.into());
        Ok(result)
    }
}

/// Expands what a `for` or `select` clause goes through: its words, or without any the
/// positional parameters.
async fn loop_values(
    clause: &ast::ForClauseCommand,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<Vec<String>, error::Error> {
    match &clause.values {
        Some(words) => expand_words(shell, params, words).await,
        None => Ok(shell.current_shell_args().to_vec()),
    }
}

/// Returns whether a `for` or `select` clause has a name that a variable can have; if not, it has
/// said so, and the clause doesn't run.
///
/// # Arguments
///
/// * `clause` - The clause.
/// * `shell` - The shell.
/// * `params` - The clause's parameters.
///
/// # Errors
///
/// Returns that as an error where it ends the shell.
fn has_valid_name(
    clause: &ast::ForClauseCommand,
    shell: &Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<bool, error::Error> {
    let name = &clause.variable_name;
    if valid_variable_name(name) {
        return Ok(true);
    }
    let error = error::Error::from(error::ErrorKind::InvalidIdentifier(name.clone()));
    if shell.options().posix_mode {
        return Err(error.into_fatal());
    }
    let _ = shell.display_error(&mut params.stderr(shell), &error);
    Ok(false)
}

/// Sets the variable of a `for` or `select` clause. Returns whether that worked; if not, it has
/// said why, and the clause ends.
///
/// # Arguments
///
/// * `clause` - The clause.
/// * `shell` - The shell.
/// * `params` - The clause's parameters.
/// * `value` - The variable's value.
async fn set_loop_variable(
    clause: &ast::ForClauseCommand,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    value: String,
) -> Result<bool, error::Error> {
    // The loop has a name reference refer to each value in turn.
    let name = clause.variable_name.as_str();
    let reference = shell.env().last_reference(name).map(str::to_owned);
    let set = if let Some(reference) = reference {
        places::refer(shell, &reference, &value)
    } else {
        places::assign(shell, params, name, None, ShellValueLiteral::Scalar(value)).await
    };
    let Err(err) = set else {
        return Ok(true);
    };
    if shell.options().posix_mode {
        return Err(err.into_fatal());
    }
    let _ = shell.display_error(&mut params.stderr(shell), &err);
    Ok(false)
}

#[async_trait::async_trait]
impl Execute for ast::SelectClauseCommand {
    async fn execute(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        let clause = &self.0;
        if !has_valid_name(clause, shell, params)? {
            return Ok(ExecutionResult::general_error());
        }
        if shell.options().print_commands_and_arguments {
            shell.trace_command(params, self.header().to_string()).await;
        }
        shell.note_command(self.header());
        if let Some(result) = shell.run_debug_trap(params).await? {
            return Ok(result);
        }

        let choices = loop_values(clause, shell, params).await?;
        if choices.is_empty() {
            return Ok(ExecutionResult::success());
        }

        let mut shell = shell.enter_loop(clause.line());
        let shell = &mut *shell;
        let mut result;
        let mut shows_menu = true;
        loop {
            let Some(choice) = crate::menu::ask(shell, params, &choices, shows_menu).await? else {
                // The input ended.
                writeln!(params.stdout(shell))?;
                result = ExecutionResult::general_error();
                break;
            };
            let choice = ShellValueLiteral::Scalar(choice);
            let assigned = places::assign(shell, params, &clause.variable_name, None, choice).await;
            if let Err(err) = assigned {
                let _ = shell.display_error(&mut params.stderr(shell), &err);
                result = ExecutionResult::general_error();
                break;
            }

            result = run_list(&clause.body.list, shell, params, false).await?;
            if result.is_return_or_exit() {
                break;
            }

            let is_break = result.is_break();
            result.next_control_flow = result.next_control_flow.try_decrement_loop_levels();
            if is_break || result.is_continue() {
                break;
            }

            // The body has the menu shown again by emptying the answer.
            shows_menu = shell.env_str("REPLY").is_some_and(|reply| reply.is_empty());
        }

        shell.set_last_exit_status(result.exit_code.into());
        Ok(result)
    }
}

#[async_trait::async_trait]
impl Execute for ast::CaseClauseCommand {
    async fn execute(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        let choice = Choice::of(self, shell);
        match choice {
            Some(choice) => shell.note_command_text(&choice.text),
            None => shell.note_command(format_args!("case {} in ", self.value)),
        }
        if let Some(result) = shell.run_debug_trap(params).await? {
            return Ok(result);
        }

        // N.B. One would think it makes sense to trace the expanded value being switched
        // on, but that's not it.
        if shell.options().print_commands_and_arguments {
            shell
                .trace_command(params, std::format!("case {} in", self.value))
                .await;
        }

        let expanded_value = if let Some(value) = choice.and_then(|choice| choice.value(shell)) {
            value
        } else {
            Box::pin(expansion::basic_expand_word(shell, params, &self.value)).await?
        };
        let expanded_value = match shell.characters(&expanded_value) {
            Cow::Borrowed(_) => expanded_value,
            Cow::Owned(value) => value,
        };
        let mut shell = shell.enter_line(self.line());
        let shell = &mut *shell;
        let mut result: ExecutionResult = ExecutionResult::success();
        let mut force_execute_next_case = false;

        for (item, case) in self.cases.iter().enumerate() {
            if force_execute_next_case {
                force_execute_next_case = false;
            } else {
                let mut matches = false;
                for (place, pattern) in case.patterns.iter().enumerate() {
                    let quickly = choice
                        .and_then(|choice| choice.matches(item, place, &expanded_value, shell));
                    matches = if let Some(matches) = quickly {
                        matches
                    } else {
                        let expansion = expansion::basic_expand_pattern(shell, params, pattern);
                        Box::pin(expansion)
                            .await?
                            .set_extended_globbing(shell.options().extended_globbing)
                            .set_case_insensitive(shell.options().case_insensitive_conditionals)
                            .exactly_matches(&expanded_value)?
                    };
                    if matches {
                        break;
                    }
                }

                if !matches {
                    continue;
                }
            }

            result = if let Some(case_cmd) = &case.cmd {
                run_list(case_cmd, shell, params, false).await?
            } else {
                ExecutionResult::success()
            };

            // Check for early return (return/exit) or loop control flow (break/continue)
            if !result.is_normal_flow() {
                break;
            }

            match case.post_action {
                ast::CaseItemPostAction::ExitCase => break,
                ast::CaseItemPostAction::UnconditionallyExecuteNextCaseItem => {
                    force_execute_next_case = true;
                }
                ast::CaseItemPostAction::ContinueEvaluatingCases => (),
            }
        }

        shell.set_last_exit_status(result.exit_code.into());

        Ok(result)
    }
}

#[async_trait::async_trait]
impl Execute for ast::IfClauseCommand {
    async fn execute(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        // Execute condition with errexit suppressed
        let condition = run_list(&self.condition, shell, params, true).await?;

        // Check if the condition itself resulted in non-normal control flow.
        if !condition.is_normal_flow() {
            return Ok(condition);
        }

        if condition.is_success() {
            return run_list(&self.then, shell, params, false).await;
        }

        if let Some(elses) = &self.elses {
            for else_clause in elses {
                match &else_clause.condition {
                    Some(else_condition) => {
                        let else_condition_result =
                            run_list(else_condition, shell, params, true).await?;

                        // Check if the elif condition caused non-normal control flow.
                        if !else_condition_result.is_normal_flow() {
                            return Ok(else_condition_result);
                        }

                        if else_condition_result.is_success() {
                            return run_list(&else_clause.body, shell, params, false).await;
                        }
                    }
                    None => {
                        return run_list(&else_clause.body, shell, params, false).await;
                    }
                }
            }
        }

        // If we got down here, then no branch was taken; we make sure to
        // reset the last exit status to success and then return success.
        let result = ExecutionResult::success();
        shell.set_last_exit_status(result.exit_code.into());

        Ok(result)
    }
}

/// Runs `while` or `until`.
///
/// # Arguments
///
/// * `clause` - The loop: its condition and its body.
/// * `kind` - Which of them it is.
/// * `shell` - The shell.
/// * `params` - Its parameters.
async fn run_while(
    clause: &ast::WhileOrUntilClauseCommand,
    kind: WhileOrUntil,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<ExecutionResult, error::Error> {
    let is_while = matches!(kind, WhileOrUntil::While);
    let ast::WhileOrUntilClauseCommand(condition, body, ..) = clause;

    let mut result = ExecutionResult::success();
    let mut shell = shell.enter_loop(None);
    let shell = &mut *shell;
    loop {
        // Execute loop condition with errexit suppressed
        let condition_result = run_list(condition, shell, params, true).await?;

        // Update status for condition
        shell.set_last_exit_status(condition_result.exit_code.into());

        if !condition_result.is_normal_flow() {
            result = condition_result;

            // If the condition has break/continue, the while/until loop itself
            // consumes one level. We need to decrement the level before returning.
            result.next_control_flow = result.next_control_flow.try_decrement_loop_levels();
            break;
        }

        if condition_result.is_success() != is_while {
            break;
        }

        result = run_list(&body.list, shell, params, false).await?;
        if result.is_return_or_exit() {
            break;
        }

        let is_break = result.is_break();

        result.next_control_flow = result.next_control_flow.try_decrement_loop_levels();

        if is_break || result.is_continue() {
            break;
        }
    }

    shell.set_last_exit_status(result.exit_code.into());
    Ok(result)
}

/// Reports an error in the arithmetic of a command (`((…))`, `[[ … -eq … ]]`), which as in bash
/// just fails then; any other error is returned.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The command's parameters.
/// * `value` - What was evaluated.
fn report_evaluation<T>(
    shell: &Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    value: Result<T, error::Error>,
) -> Result<Option<T>, error::Error> {
    match value {
        Ok(value) => Ok(Some(value)),
        Err(err)
            if matches!(err.kind(), error::ErrorKind::EvalError(_))
                && !err.is_fatal()
                && !err.abandons_command() =>
        {
            let _ = shell.display_error(&mut params.stderr(shell), &err);
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

#[async_trait::async_trait]
impl Execute for ast::ArithmeticCommand {
    async fn execute(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        shell.note_command(format_args!("(({}))", self.expr));
        if let Some(result) = shell.run_debug_trap(params).await? {
            return Ok(result);
        }
        let value = self.expr.eval(shell, params, true).await;
        let value = value.map_err(|error| arithmetic::in_command("((", error));
        let result = match report_evaluation(shell, params, value)? {
            None | Some(0) => ExecutionResult::general_error(),
            Some(_) => ExecutionResult::success(),
        };

        shell.set_last_exit_status(result.exit_code.into());

        Ok(result)
    }
}

/// Notes a part of `for ((…; …; …))` as the command that runs.
///
/// # Arguments
///
/// * `expr` - The part.
/// * `step` - The same, if it has been read.
/// * `shell` - The shell.
fn note_step(
    expr: &ast::UnexpandedArithmeticExpr,
    step: Option<&Step>,
    shell: &mut Shell<impl extensions::ShellExtensions>,
) {
    match step {
        Some(step) => shell.note_command_text(&step.text),
        None => shell.note_command(format_args!("(({expr}))")),
    }
}

/// Works out a part of `for ((…; …; …))`. Returns nothing if there's something wrong with it, which
/// it has said then.
///
/// # Arguments
///
/// * `expr` - The part.
/// * `step` - The same, if it has been read.
/// * `shell` - The shell.
/// * `params` - The loop's parameters.
async fn work_step(
    expr: &ast::UnexpandedArithmeticExpr,
    step: Option<&Step>,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
) -> Result<Option<i64>, error::Error> {
    let is_traced = shell.options().print_commands_and_arguments;
    if let Some(value) = step
        .filter(|_| !is_traced)
        .and_then(|step| step.work(shell))
    {
        return Ok(Some(value));
    }
    let value = Box::pin(expr.eval(shell, params, true)).await;
    let value = value.map_err(|error| arithmetic::in_command("((", error));
    report_evaluation(shell, params, value)
}

#[async_trait::async_trait]
impl Execute for ast::ArithmeticForClauseCommand {
    async fn execute(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        let mut result = ExecutionResult::success();
        let steps = Steps::of(self, shell).map(Steps::parts);
        let [first, asked, last] = steps.map_or([None; 3], |steps| steps.each_ref().map(Some));
        let parts = [&self.initializer, &self.condition, &self.updater];
        let [initializer, condition, updater] = parts.map(|part| written(part.as_ref()));
        note_step(initializer, first, shell);
        match shell.run_debug_trap(params).await? {
            Some(result) if !result.is_normal_flow() => return Ok(result),
            Some(_) => (),
            None => {
                if work_step(initializer, first, shell, params)
                    .await?
                    .is_none()
                {
                    return Ok(ExecutionResult::general_error());
                }
            }
        }

        let mut shell = shell.enter_loop(None);
        let shell = &mut *shell;
        let position = self.location().map(|span| span.start);
        loop {
            shell.set_current_position(position.clone(), self.line());
            note_step(condition, asked, shell);
            if let Some(skipped) = shell.run_debug_trap(params).await? {
                result = skipped;
                result.next_control_flow = result.next_control_flow.try_decrement_loop_levels();
                break;
            }
            match work_step(condition, asked, shell, params).await? {
                Some(0) => break,
                Some(_) => (),
                None => {
                    result = ExecutionResult::general_error();
                    break;
                }
            }

            result = run_list(&self.body.list, shell, params, false).await?;
            if result.is_return_or_exit() {
                break;
            }

            let is_break = result.is_break();

            result.next_control_flow = result.next_control_flow.try_decrement_loop_levels();

            if is_break || result.is_continue() {
                break;
            }

            shell.set_current_position(position.clone(), self.line());
            note_step(updater, last, shell);
            if let Some(skipped) = shell.run_debug_trap(params).await? {
                if skipped.is_normal_flow() {
                    continue;
                }
                result = skipped;
                result.next_control_flow = result.next_control_flow.try_decrement_loop_levels();
                break;
            }
            if work_step(updater, last, shell, params).await?.is_none() {
                result = ExecutionResult::general_error();
                break;
            }
        }

        shell.set_last_exit_status(result.exit_code.into());
        Ok(result)
    }
}

#[async_trait::async_trait]
impl Execute for ast::FunctionDefinition {
    async fn execute(
        &self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        let func_name = self.fname.value.clone();

        // In POSIX mode, function names can't shadow special builtins.
        if shell.options().posix_mode
            && shell
                .builtins()
                .get(&func_name)
                .is_some_and(|r| r.is_special())
        {
            return Err(
                error::Error::from(error::ErrorKind::FunctionNameShadowsSpecialBuiltin {
                    name: func_name,
                })
                .into_fatal(),
            );
        }

        // The function definition's source context should be the same as the current frame
        // so we directly pass that through.
        let source_info = shell
            .call_stack()
            .current_frame()
            .map_or_else(crate::SourceInfo::default, |frame| {
                frame.adjusted_source_info()
            });
        let result = match shell.define_func(func_name, self.clone(), &source_info) {
            Ok(()) => ExecutionResult::success(),
            Err(error) => {
                let _ = shell.display_error(&mut params.stderr(shell), &error);
                ExecutionResult::general_error()
            }
        };
        shell.set_last_exit_status(result.exit_code.into());

        Ok(result)
    }
}

/// A part of a simple command, in the order they are written.
enum Part<'a> {
    /// What stands before or behind the command's name.
    Item(&'a CommandPrefixOrSuffixItem),
    /// The command's name.
    Name(&'a ast::Word),
}

#[async_trait::async_trait]
#[allow(clippy::too_many_lines)]
impl<SE: extensions::ShellExtensions> ExecuteInPipeline<SE> for ast::SimpleCommand {
    async fn execute_in_pipeline(
        &self,
        mut context: PipelineExecutionContext<'_, SE>,
        mut params: ExecutionParameters,
    ) -> Result<ExecutionSpawnResult, error::Error> {
        let prefix_iter = self.prefix.as_ref().map(|s| s.0.iter()).unwrap_or_default();
        let suffix_iter = self.suffix.as_ref().map(|s| s.0.iter()).unwrap_or_default();

        let mut assignments = vec![];
        let mut args: Vec<CommandArg> = vec![];
        let mut redirects = vec![];
        // Whether the words up to now may yet be followed by that of a declaration.
        let mut is_name_due = true;
        let mut command_takes_assignments = false;
        let ends_shell = std::mem::take(&mut params.ends_shell);
        let in_place = std::mem::take(&mut params.in_place);
        // With `set -k` they're for the command wherever they stand.
        let sets_for_command = context
            .shell
            .options()
            .place_all_assignment_args_in_command_env;

        // Capture the status change count before expansion, so we can detect
        // if expansion (e.g., command substitution) set an exit status.
        let status_change_count_before_expansion = context.shell.last_exit_status_change_count();

        let name = self.word_or_name.iter().map(Part::Name);
        let suffix = suffix_iter.map(Part::Item);
        for part in prefix_iter.map(Part::Item).chain(name).chain(suffix) {
            match part {
                // They come after every expansion, wherever they're written.
                Part::Item(CommandPrefixOrSuffixItem::IoRedirect(redirect)) => {
                    redirects.push(redirect);
                }
                Part::Item(CommandPrefixOrSuffixItem::AssignmentWord(assignment, word)) => {
                    if args.is_empty() || sets_for_command {
                        // If we haven't yet seen any arguments, then this must be a proper
                        // scoped assignment. Add it to the list we're accumulating.
                        assignments.push(assignment);
                    } else {
                        let of_function =
                            matches!(assignment.value, ast::AssignmentValue::Array(_))
                                && args.first().is_some_and(|name| {
                                    let name = name.to_string();
                                    context.shell.funcs().get(&name).is_some()
                                });
                        if command_takes_assignments && of_function {
                            // As in bash, only the name of an array is left to a function.
                            let name = match &assignment.name {
                                ast::AssignmentName::VariableName(name)
                                | ast::AssignmentName::ArrayElementName(name, _) => name.clone(),
                            };
                            args.push(CommandArg::String(name));
                        } else if command_takes_assignments {
                            // This looks like an assignment, and the command being invoked is a
                            // well-known builtin that takes arguments that need to function like
                            // assignments (but which are processed by the builtin).
                            let expanded = expand_assignment(
                                &mut context.shell,
                                &params,
                                assignment,
                                declares_keyed(&args),
                            )
                            .await?;
                            args.push(CommandArg::Assignment(expanded));
                        } else {
                            // This *looks* like an assignment, but it's really a string we should
                            // fully treat as a regular looking
                            // argument.
                            let mut next_args = expansion::full_expand_and_split_word(
                                &mut context.shell,
                                &params,
                                word,
                            )
                            .await?
                            .into_iter()
                            .map(CommandArg::String)
                            .collect();
                            args.append(&mut next_args);
                        }
                    }
                }
                Part::Item(CommandPrefixOrSuffixItem::Word(arg)) | Part::Name(arg) => {
                    let mut next_args =
                        expansion::full_expand_and_split_word(&mut context.shell, &params, arg)
                            .await?;
                    if let (Some(CommandArg::String(name)), [only]) =
                        (args.first(), next_args.as_mut_slice())
                        && name == "unset"
                        && let Some(kept) = kept_element(&context.shell, &arg.value, only)
                    {
                        *only = kept;
                    }

                    // As in bash, how a declaration's words are expanded depends on what is
                    // written: not on what it expands to, nor on anything quoted.
                    if is_name_due {
                        is_name_due = arg.value == "command" && context.shell.options().posix_mode;
                        let builtin = context.shell.builtins().get(arg.value.as_str());
                        command_takes_assignments = builtin.is_some_and(|r| {
                            r.is_enabled()
                                && r.declaration_role() == builtins::DeclarationRole::Utility
                        });
                    }

                    let mut next_args = next_args.into_iter().map(CommandArg::String).collect();
                    args.append(&mut next_args);
                }
            }
        }

        // If we have a command, then execute it.
        if let Some(CommandArg::String(cmd_name)) = args.first() {
            let cmd_name = cmd_name.clone();
            let mut stderr = params.try_stderr(&context.shell);

            let (owned_shell, parent_shell) = match context.shell {
                commands::ShellForCommand::ParentShell(shell) => (None, shell),
                commands::ShellForCommand::OwnedShell { target, parent } => (Some(target), parent),
            };
            let in_owned_shell = owned_shell.is_some();

            let shell = if let Some(owned_shell) = owned_shell {
                commands::ShellForCommand::OwnedShell {
                    target: owned_shell,
                    parent: parent_shell,
                }
            } else {
                commands::ShellForCommand::ParentShell(parent_shell)
            };

            let context = PipelineExecutionContext {
                shell,
                process_group_id: context.process_group_id,
            };

            params.ends_shell = ends_shell;
            params.in_place = in_place;
            let command = execute_command(
                context,
                params,
                cmd_name,
                &assignments,
                &redirects,
                args,
                &mut stderr,
            );
            match Box::pin(command).await {
                Ok(result) => Ok(result),
                // In a shell of its own, as an expansion error in a prefix
                // assignment is, an error ends the stage alone.
                Err(err) if in_owned_shell => {
                    parent_shell.report_error(stderr, &err);
                    Ok(ExecutionResult::from(err.exit_code_in(parent_shell)).into())
                }
                Err(err) => Ok(parent_shell.failed_command(stderr, err)?.into()),
            }
        } else {
            // No command to run; assignments must be applied to this shell.
            for assignment in assignments {
                // Apply the assignment. Don't mark as fatal - let errors be handled
                // at the program level so multiple complete_commands can execute independently.
                Box::pin(apply_assignment(
                    assignment,
                    &mut context.shell,
                    &params,
                    false,
                    None,
                    EnvironmentScope::Global,
                ))
                .await?;
            }

            // The redirections may still fail, with the variables set.
            let is_redirected = redirects.is_empty()
                || Box::pin(redirect_nothing(
                    &mut context.shell,
                    &mut params,
                    &redirects,
                ))
                .await?;
            if !is_redirected {
                return Ok(ExecutionResult::general_error().into());
            }

            // Assignment-only statements clear $_ (set to empty string).
            // This matches bash behavior where assignments don't have a "last
            // argument".
            context.shell.update_last_arg_variable(None);

            // We need to set the last exit status to indicate assignment success,
            // but only if there was no status set during expansion. We use the
            // status count captured before expansion to detect if command
            // substitution (or other expansion) set an exit status.
            if status_change_count_before_expansion == context.shell.last_exit_status_change_count()
            {
                context.shell.set_last_exit_status(0);
            }

            // Return the last exit status we have; in some cases, an expansion
            // might result in a non-zero exit status stored in the shell.
            Ok(ExecutionResult::new(context.shell.last_exit_status()).into())
        }
    }
}

/// Sets up redirections that stand without a command, as [`redirect_all`] does.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The parameters that get the files.
/// * `redirects` - The redirections.
async fn redirect_nothing(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &mut ExecutionParameters,
    redirects: &[&ast::IoRedirect],
) -> Result<bool, error::Error> {
    // As in bash, a variable that gets a descriptor's number is one of a subshell here.
    let assigns = |redirect: &&ast::IoRedirect| matches!(redirect, ast::IoRedirect::Assigned(..));
    if redirects.iter().any(assigns) {
        return redirect_all(&mut shell.to_subshell(), params, redirects).await;
    }
    redirect_all(shell, params, redirects).await
}

/// Sets up a program's redirections, as [`redirect_all`] does. Bash expands their words in the
/// program's process: neither what they assign nor `$!` changes in the shell.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The program's parameters, which get the files.
/// * `redirects` - The redirections.
async fn redirect_apart(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &mut ExecutionParameters,
    redirects: &[&ast::IoRedirect],
) -> Result<bool, error::Error> {
    let last = shell.jobs().last_background();
    let result = if redirects.iter().any(|redirect| redirect.assigns()) {
        Box::pin(redirect_all(&mut shell.to_subshell(), params, redirects)).await
    } else {
        redirect_all(shell, params, redirects).await
    };
    shell.jobs_mut().restore_last_background(last);
    result
}

/// Sets up a command's redirections, in order. Returns whether that worked; if not, it has said
/// why.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The command's parameters, which get the files.
/// * `redirects` - The redirections.
async fn redirect_all(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &mut ExecutionParameters,
    redirects: &[&ast::IoRedirect],
) -> Result<bool, error::Error> {
    for redirect in redirects {
        if let Err(e) = setup_redirect(shell, params, redirect).await {
            if e.is_fatal() || e.is_in_expansion() {
                return Err(e.abandoning_command());
            }
            let _ = shell.display_error(&mut params.stderr(shell), &e);
            return Ok(false);
        }
    }
    Ok(true)
}

/// Returns whether a command runs in the shell itself: whether it's a function or a builtin.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `name` - The command's name.
fn runs_in_shell(shell: &Shell<impl extensions::ShellExtensions>, name: &str) -> bool {
    let is_own =
        |builtin: &builtins::Registration<_>| builtin.is_enabled() && !builtin.is_program();
    shell.funcs().get(name).is_some() || shell.builtins().get(name).is_some_and(is_own)
}

/// Returns whether a command is a special builtin of a shell in POSIX mode.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `name` - The command's name.
fn is_special_in_posix(shell: &Shell<impl extensions::ShellExtensions>, name: &str) -> bool {
    let builtin = shell.builtins().get(name);
    shell.options().posix_mode && builtin.is_some_and(|b| b.is_enabled() && b.is_special())
}

/// Returns whether an error of a command's ends the shell: whether it's a special builtin of a
/// shell in POSIX mode.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `name` - The command's name.
fn ends_posix_shell(shell: &Shell<impl extensions::ShellExtensions>, name: &str) -> bool {
    !shell.options().interactive && is_special_in_posix(shell, name)
}

/// Shows a command that is about to run, under `set -x`.
///
/// # Arguments
///
/// * `shell` - The shell it runs in.
/// * `params` - Its parameters.
/// * `args` - Its arguments, with its name.
async fn show_command(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    args: &[CommandArg],
) {
    if shell.options().print_commands_and_arguments {
        let words = args.iter().map(|arg| arg.quote_for_tracing()).join(" ");
        shell.trace_command(params, words).await;
    }
}

/// Runs a simple command whose words have been expanded.
///
/// # Arguments
///
/// * `context` - Where the command runs.
/// * `params` - Its parameters, without its redirections.
/// * `cmd_name` - Its name.
/// * `assignments` - The variables set for it.
/// * `redirects` - Its redirections.
/// * `args` - Its arguments, with its name.
/// * `stderr` - Gets the standard error to report a failure on.
async fn execute_command(
    context: PipelineExecutionContext<'_, impl extensions::ShellExtensions>,
    mut params: ExecutionParameters,
    cmd_name: String,
    assignments: &[&ast::Assignment],
    redirects: &[&ast::IoRedirect],
    args: Vec<CommandArg>,
    stderr: &mut Option<OpenFile>,
) -> Result<ExecutionSpawnResult, error::Error> {
    let ends_shell = std::mem::take(&mut params.ends_shell);
    let is_in_place = std::mem::take(&mut params.in_place) == InPlace::Yes;
    let redirects_shell = std::mem::take(&mut params.redirects_shell);

    // Run the command in a new ephemeral environment scope, for its variable assignments.
    let mut scoped = None;
    let mut shell = match context.shell {
        commands::ShellForCommand::ParentShell(shell) => {
            // The scope is left however the command ends, even if it's cancelled.
            let scoped = scoped.insert(shell.enter_scope(EnvironmentScope::Command));
            commands::ShellForCommand::ParentShell(scoped)
        }
        commands::ShellForCommand::OwnedShell { mut target, parent } => {
            // The command's shell is discarded after it runs, scope and all.
            target.env_mut().push_scope(EnvironmentScope::Command);
            commands::ShellForCommand::OwnedShell { target, parent }
        }
    };

    let is_special = is_special_in_posix(&shell, &cmd_name);
    for assignment in assignments {
        if let ast::AssignmentName::ArrayElementName(name, subscript) = &assignment.name {
            shell.complain(
                &params,
                None,
                format_args!("`{name}[{subscript}]': not a valid identifier"),
            );
            continue;
        }
        // Ensure it's tagged as exported and created in the command scope.
        Box::pin(apply_assignment(
            assignment,
            &mut shell,
            &params,
            true,
            Some(EnvironmentScope::Command),
            EnvironmentScope::Command,
        ))
        .await
        .map_err(|err| {
            let is_readonly = matches!(err.kind(), error::ErrorKind::ReadonlyVariable(_));
            let err = err.abandoning_command();
            // It ends a shell in POSIX mode only before a special builtin.
            if is_readonly && !is_special {
                err.sparing_shell()
            } else {
                err
            }
        })?;
    }
    shell.follow_variables();

    show_command(&mut shell, &params, &args).await;

    // The command's own variables aren't there yet for its redirections.
    if !redirects.is_empty() {
        let scope = shell.env_mut().take_command_scope();
        let changes_shell = |redirect: &&ast::IoRedirect| redirect.changes_shell();
        let mut is_redirected =
            if redirects.iter().any(changes_shell) && !runs_in_shell(&shell, &cmd_name) {
                redirect_apart(&mut shell, &mut params, redirects).await
            } else {
                redirect_all(&mut shell, &mut params, redirects).await
            };
        // A program's words are expanded in its own process.
        let mut status = ExecutionExitCode::GeneralError;
        if let Err(err) = is_redirected {
            is_redirected = if runs_in_shell(&shell, &cmd_name) {
                Err(err)
            } else {
                let _ = shell.display_error(&mut params.stderr(&shell), &err);
                status = err.into_result(&shell).exit_code;
                Ok(false)
            };
        }
        if let Some(scope) = scope {
            shell.env_mut().put_back(scope);
        }
        if !is_redirected? {
            let mut result = ExecutionResult::from(status);
            if ends_posix_shell(&shell, &cmd_name) {
                result.next_control_flow = crate::ExecutionControlFlow::ExitShell;
            }
            return Ok(result.into());
        }
        let is_program = || !runs_in_shell(&shell, &cmd_name);
        if redirects_shell || is_in_place && shell.is_subshell() && is_program() {
            params.give_files(&mut shell);
        }
        *stderr = params.try_stderr(&shell);
    }
    shell.takes_errors |= redirects_shell && shell.funcs().get(&cmd_name).is_none();
    // One of the variables may have turned POSIX mode on.
    let outlast = !assignments.is_empty() && is_special_in_posix(&shell, &cmd_name);

    // Construct the command struct.
    let mut cmd = commands::SimpleCommand::new(shell, params, cmd_name, args);
    cmd.process_group_id = context.process_group_id;
    cmd.is_given = true;
    cmd.ends_shell = ends_shell;
    cmd.is_in_place = is_in_place;

    // Execute
    // TODO(jobs): do we need to move self back to foreground on error here?
    let result = cmd.execute().await;
    if let Some(shell) = scoped.as_mut().filter(|_| outlast) {
        shell.env_mut().keep_command_variables()?;
    }
    result
}

/// Expands the given words, with splitting enabled, yielding the fields they expand to.
async fn expand_words(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    words: impl IntoIterator<Item = impl AsRef<str>>,
) -> Result<Vec<String>, error::Error> {
    // N.B. Expansion needs `&mut shell`, so the words have to be expanded in sequence.
    let mut fields = vec![];
    for word in words {
        fields.extend(expansion::full_expand_and_split_word(shell, params, word).await?);
    }
    Ok(fields)
}

/// Returns an argument of `unset` that names an element of an associative array, quoted so that its
/// key stays as it is: as in bash, `unset` expands it once more only where the word was quoted.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `written` - The word, as written.
/// * `expanded` - What it stands for.
fn kept_element(
    shell: &Shell<impl extensions::ShellExtensions>,
    written: &str,
    expanded: &str,
) -> Option<String> {
    let (name, _) = written.split_once('[')?;
    let (array, key) = crate::env::split_element(expanded)?;
    let is_kept = array == name
        && key.contains(['$', '`', '\\', '\'', '"'])
        && places::is_keyed(shell, array);
    is_kept.then(|| {
        let key = crate::escape::force_quote(key, crate::escape::QuoteMode::SingleQuote);
        std::format!("{array}[{key}]")
    })
}

/// Returns whether a declaration is one of associative arrays: whether its options have an `A`.
///
/// # Arguments
///
/// * `args` - The command's name, and its arguments up to now.
fn declares_keyed(args: &[CommandArg]) -> bool {
    let options = args.iter().skip(1).map_while(|arg| match arg {
        CommandArg::String(word) => word.strip_prefix('-'),
        CommandArg::Assignment(_) => None,
    });
    let mut options = options.take_while(|letters| !letters.is_empty() && *letters != "-");
    options.any(|letters| letters.contains('A'))
}

/// Expands an assignment that a declaration is given.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The execution parameters.
/// * `assignment` - The assignment.
/// * `is_keyed` - Whether it's one to an associative array.
async fn expand_assignment(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    assignment: &ast::Assignment,
    is_keyed: bool,
) -> Result<ast::Assignment, error::Error> {
    let value = match &assignment.value {
        ast::AssignmentValue::Array(elements) if is_keyed => {
            let list = places::expand_keyed_elements(shell, params, elements).await?;
            trace_list(shell, params, assignment, &list).await;
            let name = assignment.name.to_string();
            let paired = places::pair_up(shell, params, &name, list, None);
            let elements = paired.0.into_iter();
            ast::AssignmentValue::Array(
                elements
                    .map(|element| element.map(ast::Word::from))
                    .collect(),
            )
        }
        ast::AssignmentValue::Array(elements) => {
            let list = places::expand_elements(shell, params, elements).await?;
            trace_list(shell, params, assignment, &list).await;
            let elements = list.0.into_iter();
            ast::AssignmentValue::Array(
                elements
                    .map(|element| element.map(ast::Word::from))
                    .collect(),
            )
        }
        ast::AssignmentValue::Scalar(word) => {
            let text = expansion::basic_expand_assignment_word(shell, params, word).await?;
            ast::AssignmentValue::Scalar(ast::Word::from(text))
        }
    };
    Ok(ast::Assignment {
        name: basic_expand_assignment_name(shell, params, &assignment.name).await?,
        value,
        append: assignment.append,
        loc: assignment.loc.clone(),
    })
}

async fn basic_expand_assignment_name(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    name: &ast::AssignmentName,
) -> Result<ast::AssignmentName, error::Error> {
    match name {
        ast::AssignmentName::VariableName(name) => {
            let expanded = expansion::basic_expand_word(shell, params, name).await?;
            Ok(ast::AssignmentName::VariableName(expanded))
        }
        ast::AssignmentName::ArrayElementName(name, index) => {
            let expanded_name = expansion::basic_expand_word(shell, params, name).await?;
            let expanded_index = expansion::basic_expand_word(shell, params, index).await?;
            Ok(ast::AssignmentName::ArrayElementName(
                expanded_name,
                expanded_index,
            ))
        }
    }
}

/// Shows the elements that a declaration gives an array, if the shell shows what it runs: each in
/// single quotes, as in bash.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The execution parameters.
/// * `assignment` - The declaration's assignment.
/// * `list` - The elements, expanded.
async fn trace_list(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    assignment: &ast::Assignment,
    list: &crate::variables::ArrayLiteral,
) {
    if !shell.options().print_commands_and_arguments {
        return;
    }
    let elements = list.0.iter().map(|element| {
        let value = single_quote(&element.value);
        element.key.as_ref().map_or_else(
            || value.to_string(),
            |key| {
                let op = if element.append { "+=" } else { "=" };
                std::format!("[{}]{op}{value}", single_quote(key))
            },
        )
    });
    let elements = elements.collect::<Vec<_>>().join(" ");
    let op = if assignment.append { "+=" } else { "=" };
    let text = std::format!("{}{op}({elements})", assignment.name);
    shell.trace_command(params, text).await;
}

/// Makes an assignment.
///
/// # Arguments
///
/// * `assignment` - The assignment, as written.
/// * `shell` - The shell.
/// * `params` - The parameters of the command that it's of.
/// * `export` - Whether the variable is exported.
/// * `required_scope` - The scope that it's for, if it's for just one.
/// * `creation_scope` - The scope that a new variable goes to.
async fn apply_assignment(
    assignment: &ast::Assignment,
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    export: bool,
    required_scope: Option<EnvironmentScope>,
    creation_scope: EnvironmentScope,
) -> Result<(), error::Error> {
    // Figure out if we are trying to assign to a variable or assign to an element of an existing
    // array.
    let (written_name, subscript) = match &assignment.name {
        ast::AssignmentName::VariableName(name) => (name, None),
        ast::AssignmentName::ArrayElementName(name, index) => (name, Some(index.as_str())),
    };

    // A program can't be given an array: as in bash, a list for one command is a text.
    let is_text = required_scope.is_some() && subscript.is_none();
    let text = matches!(assignment.value, ast::AssignmentValue::Array(_) if is_text)
        .then(|| ast::AssignmentValue::Scalar(assignment.value.to_string().into()));
    let written_value = text.as_ref().unwrap_or(&assignment.value);

    // A list is shown as it's written, before it's expanded.
    let is_traced = shell.options().print_commands_and_arguments;
    if is_traced && matches!(written_value, ast::AssignmentValue::Array(_)) {
        shell.trace_command(params, assignment.to_string()).await;
    }

    // Expand the values.
    let mut keyed_elements = None;
    let mut new_value = match written_value {
        ast::AssignmentValue::Scalar(unexpanded_value) => {
            let value =
                expansion::basic_expand_assignment_word(shell, params, unexpanded_value).await?;
            ShellValueLiteral::Scalar(value)
        }
        ast::AssignmentValue::Array(_) if subscript.is_some() => {
            let subscript = subscript.unwrap_or_default();
            return Err(places::list_to_member(written_name, subscript));
        }
        ast::AssignmentValue::Array(elements) if places::is_keyed(shell, written_name) => {
            keyed_elements = Some(elements.as_slice());
            ShellValueLiteral::Array(places::expand_keyed_elements(shell, params, elements).await?)
        }
        ast::AssignmentValue::Array(unexpanded_values) => ShellValueLiteral::Array(
            places::expand_elements(shell, params, unexpanded_values).await?,
        ),
    };

    if let (true, ShellValueLiteral::Scalar(value)) = (is_traced, &new_value) {
        // One for a single command is shown with all that it's then.
        let is_whole = assignment.append && required_scope.is_some();
        let before = is_whole
            .then(|| shell.env_str(written_name).map(Cow::into_owned))
            .flatten()
            .unwrap_or_default();
        let value = std::format!("{before}{value}");
        let is_added = assignment.append && !is_whole;
        let name = assignment.name.to_string();
        shell
            .trace_assignment(params, &name, &value, is_added)
            .await;
    }

    if let (Some(_), ShellValueLiteral::Array(list)) = (keyed_elements, &mut new_value) {
        let list_taken = std::mem::replace(list, crate::variables::ArrayLiteral::new(vec![]));
        *list = places::pair_up(shell, params, written_name, list_taken, keyed_elements);
    }

    // A variable for one command is one of that name; any other assignment goes to what the name
    // stands for.
    let place = match shell.env().follow(written_name) {
        crate::env::Reached::Variable(target)
            if required_scope.is_some() && subscript.is_none() =>
        {
            Place::variable(target)
        }
        _ if required_scope.is_some() && subscript.is_none() => Place::variable(written_name),
        _ => places::find(shell, params, written_name, subscript).await?,
    };
    if place.is_unbound {
        return places::assign_at(shell, params, place, new_value);
    }
    let target = Target::new(
        &place.name,
        shell.env().get_using_policy(&place.name, place.lookup),
    );
    let settled = places::settle(shell, params, &target, new_value, assignment.append)?;
    let assigning = Assigning {
        append: assignment.append,
        export,
        required_scope,
        creation_scope,
    };
    assigning
        .assign(shell, params, &place, settled.value)
        .map_err(|error| error.about_element(written_name, subscript))?;
    settled.failure.map_or(Ok(()), Err)
}

/// How a value is assigned.
struct Assigning {
    /// Whether it's added to the one there is.
    append: bool,
    /// Whether the variable is exported.
    export: bool,
    /// The scope that it's for, if it's for just one.
    required_scope: Option<EnvironmentScope>,
    /// The scope that a new variable goes to.
    creation_scope: EnvironmentScope,
}

impl Assigning {
    /// Assigns a value.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    /// * `params` - The parameters of the command that assigns.
    /// * `place` - Where to assign to.
    /// * `new_value` - The value, settled.
    fn assign(
        self,
        shell: &mut Shell<impl extensions::ShellExtensions>,
        params: &ExecutionParameters,
        place: &Place,
        new_value: ShellValueLiteral,
    ) -> Result<(), error::Error> {
        let Self {
            append,
            mut export,
            required_scope,
            creation_scope,
        } = self;
        let variable_name = &place.name;
        let array_index = place.key.clone();
        if required_scope.is_none() && shell.assign_dynamic(place, &new_value, append)? {
            return Ok(());
        }

        // Read option before taking mutable borrow on env.
        let export_variables_on_modification = shell.options().export_variables_on_modification;

        // Like bash, a variable for one command can't override a readonly one: report that and
        // skip this assignment. The command still runs.
        if required_scope.is_some()
            && shell
                .env()
                .get(variable_name.as_str())
                .is_some_and(|(_, var)| var.is_readonly())
        {
            let err = error::Error::from(error::ErrorKind::ReadonlyVariable(variable_name.clone()));
            if shell.options().posix_mode {
                return Err(err);
            }
            let _ = shell.display_error(&mut params.stderr(shell), &err);
            return Ok(());
        }

        // See if we can find an existing value associated with the variable. A variable for one
        // command (e.g. `FOO=1 cmd`) can only be one already set for that same command, in its
        // own scope -- not one set for a command it was called from.
        let lookup = required_scope.map_or(place.lookup, EnvironmentLookup::OnlyInCurrent);
        let existing_value = shell
            .env_mut()
            .get_mut_using_policy(variable_name.as_str(), lookup);
        if let Some(existing_value) = existing_value {
            if let Some(array_index) = array_index {
                match new_value {
                    ShellValueLiteral::Scalar(s) => {
                        existing_value
                            .assign_at_index(array_index, s, append)
                            .map_err(|e| e.about(variable_name))?;
                    }
                    ShellValueLiteral::Array(_) => {
                        return Err(places::list_to_member(variable_name, &array_index));
                    }
                }
            } else {
                if !export
                    && export_variables_on_modification
                    && !matches!(new_value, ShellValueLiteral::Array(_))
                {
                    export = true;
                }

                existing_value
                    .assign(new_value, append)
                    .map_err(|e| e.about(variable_name))?;
            }

            if export {
                existing_value.export();
            }

            // That's it!
            return Ok(());
        }

        // If we fell down here, then we need to add it.
        let new_value = if let Some(array_index) = array_index {
            match new_value {
                ShellValueLiteral::Scalar(s) => {
                    let unset = ShellValue::Unset(crate::variables::ShellValueUnsetType::Untyped);
                    let mut array = ShellVariable::new(unset);
                    array
                        .assign_at_index(array_index, s, append)
                        .map_err(|e| e.about(variable_name))?;
                    array.value().clone()
                }
                ShellValueLiteral::Array(_) => {
                    return Err(places::list_to_member(variable_name, &array_index));
                }
            }
        } else {
            match new_value {
                ShellValueLiteral::Scalar(s) => {
                    export = export || shell.options().export_variables_on_modification;

                    // A new variable for a command (e.g. `FOO+=x cmd`) appends to the value the
                    // variable has where it's visible, as that variable would (e.g. adding, for
                    // an integer); the result is a plain string.
                    let s = match shell.env().get(variable_name.as_str()) {
                        Some((_, visible)) if append => {
                            let mut appended = visible.clone();
                            appended.assign(ShellValueLiteral::Scalar(s), true)?;
                            appended.value().to_cow_str(shell).into_owned()
                        }
                        _ => s,
                    };
                    ShellValue::String(s)
                }
                ShellValueLiteral::Array(values) => ShellValue::indexed_array_from_literals(values),
            }
        };

        let mut new_var = ShellVariable::new(new_value);
        if export {
            new_var = new_var.exported();
        }

        shell
            .env_mut()
            .add(variable_name.as_str(), new_var, creation_scope)
    }
}

#[expect(clippy::too_many_lines)]
pub(crate) async fn setup_redirect(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &'_ mut ExecutionParameters,
    redirect: &ast::IoRedirect,
) -> Result<(), error::Error> {
    match redirect {
        ast::IoRedirect::Assigned(name, redirect) => {
            Box::pin(setup_assigned_redirect(shell, params, name, redirect)).await?;
        }

        ast::IoRedirect::OutputAndError(f, append) => {
            let pipes = params.pipes.count();
            let mut expanded_fields =
                expansion::full_expand_and_split_word(shell, params, f).await?;
            if expanded_fields.len() != 1 {
                return Err(error::ErrorKind::AmbiguousRedirection(f.value.clone()).into());
            }

            let expanded_file_path = expanded_fields.remove(0);
            setup_redirect_output_and_error_to(shell, params, &expanded_file_path, *append)?;
            params.pipes.keep(pipes);
        }

        ast::IoRedirect::File(specified_fd_num, kind, target) => {
            match target {
                ast::IoFileRedirectTarget::Filename(f) => {
                    let mut options = std::fs::File::options();

                    let pipes = params.pipes.count();
                    let mut expanded_fields =
                        expansion::full_expand_and_split_word(shell, params, f).await?;

                    if expanded_fields.len() != 1 {
                        return Err(error::ErrorKind::AmbiguousRedirection(f.value.clone()).into());
                    }

                    let written_path = expanded_fields.remove(0);
                    let expanded_file_path: PathBuf =
                        shell.absolute_path(Path::new(written_path.as_str()));

                    let default_fd_if_unspecified = get_default_fd_for_redirect_kind(kind);
                    if !matches!(
                        kind,
                        ast::IoFileRedirectKind::Read | ast::IoFileRedirectKind::DuplicateInput
                    ) {
                        shell.check_output_to(&written_path)?;
                    }
                    match kind {
                        ast::IoFileRedirectKind::Read => {
                            options.read(true);
                        }
                        ast::IoFileRedirectKind::Write => {
                            if shell
                                .options()
                                .disallow_overwriting_regular_files_via_output_redirection
                            {
                                // First check to see if the path points to an existing regular
                                // file.
                                let path = shell.absolute_path_for(&expanded_file_path, params);
                                if !path.is_file() {
                                    options.create(true);
                                } else {
                                    options.create_new(true);
                                }
                                options.write(true);
                            } else {
                                options.create(true);
                                options.write(true);
                                options.truncate(true);
                            }
                        }
                        ast::IoFileRedirectKind::Append => {
                            options.create(true);
                            options.append(true);
                        }
                        ast::IoFileRedirectKind::ReadAndWrite => {
                            options.create(true);
                            options.read(true);
                            options.write(true);
                        }
                        ast::IoFileRedirectKind::Clobber => {
                            options.create(true);
                            options.write(true);
                            options.truncate(true);
                        }
                        ast::IoFileRedirectKind::DuplicateInput => {
                            options.read(true);
                        }
                        ast::IoFileRedirectKind::DuplicateOutput => {
                            options.create(true);
                            options.write(true);
                        }
                    }

                    let fd_num = specified_fd_num.unwrap_or(default_fd_if_unspecified);
                    let opened_file = shell
                        .open_file(&options, &expanded_file_path, params)
                        .map_err(|err| {
                            error::ErrorKind::RedirectionFailure(
                                written_path,
                                crate::scripts::system_text(&err),
                            )
                        })?;

                    params.open_files.set_fd(fd_num, opened_file);
                    params.pipes.keep(pipes);
                }

                ast::IoFileRedirectTarget::Fd(fd) => {
                    let default_fd_if_unspecified = match kind {
                        ast::IoFileRedirectKind::DuplicateInput => 0,
                        ast::IoFileRedirectKind::DuplicateOutput => 1,
                        _ => {
                            return error::unimp("unexpected redirect kind");
                        }
                    };

                    let fd_num = specified_fd_num.unwrap_or(default_fd_if_unspecified);

                    if let Some(target_file) = params.try_fd(shell, *fd) {
                        params.open_files.set_fd(fd_num, target_file);
                    } else {
                        return Err(error::ErrorKind::BadFileDescriptor(*fd).into());
                    }
                }

                ast::IoFileRedirectTarget::Duplicate(word) => {
                    let default_fd_if_unspecified = match kind {
                        ast::IoFileRedirectKind::DuplicateInput => 0,
                        ast::IoFileRedirectKind::DuplicateOutput => 1,
                        _ => {
                            return error::unimp("unexpected redirect kind");
                        }
                    };

                    let fd_num = specified_fd_num.unwrap_or(default_fd_if_unspecified);

                    let mut expanded_fields =
                        expansion::full_expand_and_split_word(shell, params, word).await?;

                    let ambiguous = || error::ErrorKind::AmbiguousRedirection(word.value.clone());
                    if expanded_fields.len() != 1 {
                        return Err(ambiguous().into());
                    }

                    let mut expanded = expanded_fields.remove(0);

                    let dash = if expanded.ends_with('-') {
                        expanded.pop();
                        true
                    } else {
                        false
                    };

                    if expanded.is_empty() && dash {
                        // Close the specified fd. Ignore it if it's not valid.
                        params.open_files.remove_fd(fd_num);
                    } else if expanded.is_empty() {
                        // Nothing to do
                    } else if expanded.chars().all(|c: char| c.is_ascii_digit()) {
                        let source_fd_num = expanded.parse::<ShellFd>().map_err(|_| ambiguous())?;

                        // Reference the same open file as the source fd (shared handle; no OS-level duplication).
                        let Some(target_file) = params.try_fd(shell, source_fd_num) else {
                            return Err(error::ErrorKind::BadFileDescriptor(source_fd_num).into());
                        };

                        // `n>&m-` moves the source fd.
                        if dash {
                            params.open_files.remove_fd(source_fd_num);
                        }
                        params.open_files.set_fd(fd_num, target_file);
                    } else if fd_num == 1 && !dash {
                        // Special case for compatibility: redirect stdout and stderr to the file
                        // given by `expanded`.
                        setup_redirect_output_and_error_to(
                            shell, params, &expanded, false, /* append? */
                        )?;
                    } else {
                        return Err(ambiguous().into());
                    }
                }
            }
        }

        ast::IoRedirect::HereDocument(fd_num, io_here) => {
            // If not specified, default to stdin (fd 0).
            let fd_num = fd_num.unwrap_or(0);

            // Expand if required.
            let io_here_doc = if io_here.requires_expansion {
                expansion::basic_expand_heredoc_word(shell, params, &io_here.doc).await?
            } else {
                io_here.doc.flatten()
            };

            let f = setup_open_file_with_contents(io_here_doc.as_str())?;

            params.open_files.set_fd(fd_num, f);
        }

        ast::IoRedirect::HereString(fd_num, word) => {
            // If not specified, default to stdin (fd 0).
            let fd_num = fd_num.unwrap_or(0);

            let mut expanded_word = expansion::basic_expand_word(shell, params, word).await?;
            expanded_word.push('\n');

            let f = setup_open_file_with_contents(expanded_word.as_str())?;

            params.open_files.set_fd(fd_num, f);
        }
    }

    Ok(())
}

/// The lowest descriptor that the shell picks for a variable.
const FIRST_ASSIGNED_FD: ShellFd = 10;

/// Sets up a redirection whose descriptor a variable has: one like `{name}>&-` closes that
/// descriptor, any other gets a free one, whose number the variable gets. As in bash, that one
/// stays open after the command, unless `varredir_close` is set.
///
/// # Arguments
///
/// * `shell` - The shell instance.
/// * `params` - The execution parameters to modify.
/// * `name` - The variable.
/// * `redirect` - The redirection, without a descriptor.
async fn setup_assigned_redirect(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &mut ExecutionParameters,
    name: &ast::AssignmentName,
    redirect: &ast::IoRedirect,
) -> Result<(), error::Error> {
    if let ast::IoRedirect::File(_, _, ast::IoFileRedirectTarget::Duplicate(source)) = redirect
        && source.value == "-"
    {
        let value = ast::Word::from(std::format!("${{{name}}}"));
        let value = expansion::basic_expand_word(shell, params, &value).await?;
        let Ok(fd) = value.trim().parse::<ShellFd>() else {
            return Err(error::ErrorKind::AmbiguousRedirection(name.to_string()).into());
        };
        params.open_files.remove_fd(fd);
        return Ok(());
    }

    let Some(fd) = (FIRST_ASSIGNED_FD..openfiles::OpenFiles::MAX_FD)
        .find(|fd| params.try_fd(shell, *fd).is_none())
    else {
        return Err(error::ErrorKind::TooManyOpenFiles.into());
    };
    let mut numbered = redirect.clone();
    match &mut numbered {
        ast::IoRedirect::File(number, ..)
        | ast::IoRedirect::HereDocument(number, _)
        | ast::IoRedirect::HereString(number, _) => *number = Some(fd),
        ast::IoRedirect::OutputAndError(..) | ast::IoRedirect::Assigned(..) => {
            return Err(error::ErrorKind::InvalidRedirection.into());
        }
    }
    setup_redirect(shell, params, &numbered).await?;

    let assignment = ast::Assignment {
        name: name.clone(),
        value: ast::AssignmentValue::Scalar(ast::Word::from(fd.to_string())),
        append: false,
        loc: crate::SourceSpan::default(),
    };
    let assigned = apply_assignment(
        &assignment,
        shell,
        params,
        false,
        None,
        EnvironmentScope::Global,
    );
    if let Err(err) = assigned.await {
        params.open_files.remove_fd(fd);
        return Err(err);
    }

    if !shell.options().var_redir_close
        && let Some(file) = params.try_fd(shell, fd)
    {
        shell.keep_open_file(fd, file);
    }
    Ok(())
}

/// Sets up redirection of both stdout and stderr to the same file, given by `file_path`.
///
/// # Arguments
///
/// * `shell` - The shell instance.
/// * `params` - The execution parameters to modify.
/// * `file_path` - The path to the file to redirect output and error to.
/// * `append` - Whether to append. If `false`, the file will be truncated.
fn setup_redirect_output_and_error_to(
    shell: &Shell<impl extensions::ShellExtensions>,
    params: &mut ExecutionParameters,
    file_path: &str,
    append: bool,
) -> Result<(), error::Error> {
    shell.check_output_to(file_path)?;
    let abs_file_path: PathBuf = shell.absolute_path(Path::new(file_path));

    let mut file_options = std::fs::File::options();
    file_options
        .create(true)
        .write(true)
        .truncate(!append)
        .append(append);

    let stdout_file = shell
        .open_file(&file_options, &abs_file_path, params)
        .map_err(|err| {
            error::ErrorKind::RedirectionFailure(
                file_path.to_owned(),
                crate::scripts::system_text(&err),
            )
        })?;

    let stderr_file = stdout_file.clone();

    params.open_files.set_fd(OpenFiles::STDOUT_FD, stdout_file);
    params.open_files.set_fd(OpenFiles::STDERR_FD, stderr_file);

    Ok(())
}

const fn get_default_fd_for_redirect_kind(kind: &ast::IoFileRedirectKind) -> ShellFd {
    match kind {
        ast::IoFileRedirectKind::Read => 0,
        ast::IoFileRedirectKind::Write => 1,
        ast::IoFileRedirectKind::Append => 1,
        ast::IoFileRedirectKind::ReadAndWrite => 0,
        ast::IoFileRedirectKind::Clobber => 1,
        ast::IoFileRedirectKind::DuplicateInput => 0,
        ast::IoFileRedirectKind::DuplicateOutput => 1,
    }
}

/// Returns whether a word as it's written has a `$( … )` or a backquoted command in it.
///
/// # Arguments
///
/// * `word` - The word.
fn has_substitution_in(word: &str) -> bool {
    let (mut is_quoted, mut is_literal, mut before) = (false, false, ' ');
    for c in word.chars() {
        let last = std::mem::replace(&mut before, c);
        match c {
            '\'' if !is_quoted => is_literal = !is_literal,
            _ if is_literal => (),
            _ if last == '\\' => before = ' ',
            '"' => is_quoted = !is_quoted,
            '`' => return true,
            '(' if last == '$' => return true,
            _ => (),
        }
    }
    false
}

/// Returns whether a substitution stands in one of a simple command's words.
///
/// # Arguments
///
/// * `command` - The command.
fn has_substitution(command: &ast::Command) -> bool {
    let ast::Command::Simple(command) = command else {
        return false;
    };
    let before = command.prefix.iter().flat_map(|prefix| &prefix.0);
    let after = command.suffix.iter().flat_map(|suffix| &suffix.0);
    before.chain(after).any(|item| match item {
        ast::CommandPrefixOrSuffixItem::Word(word)
        | ast::CommandPrefixOrSuffixItem::AssignmentWord(_, word)
        | ast::CommandPrefixOrSuffixItem::IoRedirect(ast::IoRedirect::HereString(_, word)) => {
            has_substitution_in(&word.value)
        }
        ast::CommandPrefixOrSuffixItem::IoRedirect(_) => false,
    })
}

/// Returns whether a stage of a pipeline may list the jobs of the shell that it's a subshell of: it's
/// the `jobs` command, by itself or after `command`, or a substitution stands in one of its words.
///
/// # Arguments
///
/// * `stage` - The stage.
fn lists_jobs(stage: &ast::Command) -> bool {
    let ast::Command::Simple(command) = stage else {
        return false;
    };
    if has_substitution(stage) {
        return true;
    }
    match command.word_or_name.as_ref().map(|word| word.value.as_str()) {
        Some("jobs") => true,
        Some("command") => command.suffix.as_ref().is_some_and(|suffix| {
            matches!(suffix.0.first(), Some(ast::CommandPrefixOrSuffixItem::Word(word)) if word.value == "jobs")
        }),
        _ => false,
    }
}

/// Bytes a Windows anonymous pipe holds before a write waits for a reader.
// ast-grep-ignore: platform-cfg-outside-sys
#[cfg(windows)]
const WINDOWS_PIPE_BUFFER: usize = 4096;

fn setup_open_file_with_contents(contents: &str) -> Result<OpenFile, error::Error> {
    let (reader, mut writer) = sys::pipes::pipe()?;

    // Stand-ins in the text are written as the bytes they stand in for.
    let encoded = crate::rawbytes::encode(contents);
    let bytes: &[u8] = &encoded;

    // ast-grep-ignore: platform-cfg-outside-sys
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsFd as _;

        let len = i32::try_from(bytes.len())
            .map_err(|_err| error::Error::from(error::ErrorKind::TooMuchData))?;
        nix::fcntl::fcntl(reader.as_fd(), nix::fcntl::FcntlArg::F_SETPIPE_SZ(len))?;
    }

    // A Windows pipe holds 4 KiB, and nothing reads it until the command
    // starts, so a longer text is written by a thread of its own, which ends
    // once all is written or the read end is closed, read or not.
    // ast-grep-ignore: platform-cfg-outside-sys
    #[cfg(windows)]
    if bytes.len() > WINDOWS_PIPE_BUFFER {
        let owned = bytes.to_vec();
        std::thread::Builder::new()
            .name("here-document".into())
            .spawn(move || {
                let _ = writer.write_all(&owned);
            })?;
        return Ok(reader.into());
    }

    writer.write_all(bytes)?;
    drop(writer);

    Ok(reader.into())
}

// Sizes depend on the platform's types, so they're only checked where they were measured.
#[cfg(test)]
#[cfg(target_os = "linux")] // ast-grep-ignore: platform-cfg-outside-sys
#[allow(clippy::panic_in_result_fn, reason = "assertions in a fallible test")]
mod tests {
    use super::*;
    use crate::{ProfileLoadBehavior, RcLoadBehavior};

    /// Every simple command allocates these futures, so keep them small. A rarely
    /// taken branch can grow one by a kilobyte if it holds a `Shell` across an
    /// `.await`, and clippy's `large_futures` can't see futures whose layout
    /// depends on `SE`. The limits leave room for compiler updates; if one is
    /// exceeded, find out why before raising it.
    #[tokio::test]
    async fn futures_for_a_simple_command_stay_small() -> anyhow::Result<()> {
        let mut shell = Shell::builder()
            .profile(ProfileLoadBehavior::Skip)
            .rc(RcLoadBehavior::Skip)
            .build()
            .await?;
        let params = shell.default_exec_params();

        let program = shell.parse_string("true")?;
        let list = &program.complete_commands[0];
        let and_or = &list.0[0].0;
        let pipeline = &and_or.first;
        let command = &pipeline.seq[0];
        let ast::Command::Simple(simple) = command else {
            anyhow::bail!("expected a simple command");
        };

        let mut sizes = vec![];
        let context = PipelineExecutionContext {
            shell: commands::ShellForCommand::ParentShell(&mut shell),
            process_group_id: None,
        };
        let future = simple.execute_in_pipeline(context, params.clone());
        sizes.push((
            "SimpleCommand::execute_in_pipeline",
            size_of_val(&*future),
            3072,
        ));
        drop(future);

        let context = PipelineExecutionContext {
            shell: commands::ShellForCommand::ParentShell(&mut shell),
            process_group_id: None,
        };
        let future = command.execute_in_pipeline(context, params.clone());
        sizes.push(("Command::execute_in_pipeline", size_of_val(&*future), 768));
        drop(future);

        let future = pipeline.execute(&mut shell, &params);
        sizes.push(("Pipeline::execute", size_of_val(&*future), 768));
        drop(future);

        let future = and_or.execute(&mut shell, &params);
        sizes.push(("AndOrList::execute", size_of_val(&*future), 256));
        drop(future);

        let future = list.execute(&mut shell, &params);
        sizes.push(("CompoundList::execute", size_of_val(&*future), 192));
        drop(future);

        for (name, size, limit) in sizes {
            assert!(
                size <= limit,
                "{name}'s future takes {size} bytes; the limit is {limit}"
            );
        }

        Ok(())
    }
}
