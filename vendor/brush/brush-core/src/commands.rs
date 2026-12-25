//! Command execution

use std::{
    borrow::Cow,
    fmt::Display,
    path::{Path, PathBuf},
};

use brush_parser::ast;

use crate::{
    ErrorKind, ExecutionControlFlow, ExecutionExitCode, ExecutionParameters, ExecutionResult,
    Shell, ShellFd, builtins, error, escape,
    extensions::{self, ProcessLauncher as _, ShellExtensions, TaskSpawner as _},
    functions,
    handed::Handed,
    interp::{self, ProcessGroupPolicy},
    openfiles::{self, OpenFiles},
    pathsearch, processes,
    results::ExecutionSpawnResult,
    scripts, sys, trace_categories, traps,
};

/// The function that stands in for a command that isn't found.
const NOT_FOUND_HANDLER: &str = "command_not_found_handle";

/// Encapsulates the result of waiting for a command to complete.
pub enum CommandWaitResult {
    /// The command completed.
    CommandCompleted(ExecutionResult),
    /// The command was stopped before it completed.
    CommandStopped(ExecutionResult, processes::ChildProcess),
}

/// A message on its way to the standard error.
struct Complaint<W: std::io::Write> {
    /// Where it's about.
    place: String,
    text: Vec<u8>,
    output: W,
}

impl<W: std::io::Write> std::io::Write for Complaint<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.text.is_empty() {
            self.text.extend_from_slice(self.place.as_bytes());
        }
        self.text.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.output.write_all(&std::mem::take(&mut self.text))?;
        self.output.flush()
    }
}

impl<W: std::io::Write> Drop for Complaint<W> {
    fn drop(&mut self) {
        let _ = std::io::Write::flush(self);
    }
}

/// Represents the context for executing a command.
pub struct ExecutionContext<'a, SE: ShellExtensions = extensions::DefaultShellExtensions> {
    /// The shell in which the command is being executed.
    pub shell: &'a mut Shell<SE>,
    /// The name of the command being executed.
    pub command_name: String,
    /// The parameters for the execution.
    pub params: ExecutionParameters,
}

impl<'a, SE: ShellExtensions> ExecutionContext<'a, SE> {
    /// Returns a context for running `command_name` in `shell` with `params`;
    /// e.g., to run a builtin directly, outside of a script.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell to run the command in.
    /// * `command_name` - The name the command is invoked under.
    /// * `params` - The parameters to run it with.
    pub const fn new(
        shell: &'a mut Shell<SE>,
        command_name: String,
        params: ExecutionParameters,
    ) -> Self {
        Self {
            shell,
            command_name,
            params,
        }
    }
}

impl<SE: ShellExtensions> ExecutionContext<'_, SE> {
    /// Returns the builtin's state of type `S`, seeded with `S::default()` the
    /// first time it's asked for. The state is kept in the shell, keyed by its
    /// type alone, and cloned with the shell: a change made in a subshell
    /// stays there, as a change to a variable does.
    ///
    /// The type is the state's identity, so give each state a type of its own
    /// (a newtype, not a bare `usize`): a builtin registered under several
    /// names keeps one state, and builtins that share a state type share the
    /// state. Builtin state is kept out of a serialized shell (with the `serde`
    /// feature), so a shell restored from one starts each state afresh.
    pub fn state_mut<S: Clone + Default + Send + Sync + 'static>(&mut self) -> &mut S {
        self.shell.builtin_states_mut().get_mut_or_default()
    }

    /// Returns the standard input file; usable with `write!` et al.
    pub fn stdin(&self) -> impl std::io::Read + 'static {
        self.params.stdin(self.shell)
    }

    /// Returns the standard output file; usable with `write!` et al.
    pub fn stdout(&self) -> impl std::io::Write + 'static {
        self.params.stdout(self.shell)
    }

    /// Returns the standard error file; usable with `write!` et al.
    pub fn stderr(&self) -> impl std::io::Write + 'static {
        self.params.stderr(self.shell)
    }

    /// Returns what a message to the standard error is written to, usable with `write!` et al. It
    /// tells where the message is about before it, and goes out in one piece once this is dropped.
    pub fn complaint(&self) -> impl std::io::Write + 'static {
        Complaint {
            place: self.shell.place(None),
            text: Vec::new(),
            output: self.stderr(),
        }
    }

    /// Returns the file descriptor with the given number. Returns `None`
    /// if the file descriptor is not open.
    ///
    /// # Arguments
    ///
    /// * `fd` - The file descriptor number to retrieve.
    pub fn try_fd(&self, fd: ShellFd) -> Option<openfiles::OpenFile> {
        self.params.try_fd(self.shell, fd)
    }

    /// Returns the open file that a path names, such as `/dev/stdin` or `/dev/fd/3`.
    ///
    /// # Arguments
    ///
    /// * `path` - The path.
    pub fn named(&self, path: impl AsRef<Path>) -> Option<openfiles::OpenFile> {
        self.params.named(self.shell, path.as_ref())
    }

    /// Returns the absolute form of a path that the command was given; see
    /// [`Shell::absolute_path_for`].
    ///
    /// # Arguments
    ///
    /// * `path` - The path.
    pub fn absolute_path(&self, path: impl AsRef<Path>) -> PathBuf {
        self.shell.absolute_path_for(path, &self.params)
    }

    /// Iterates over all open file descriptors.
    pub fn iter_fds(&self) -> impl Iterator<Item = (ShellFd, openfiles::OpenFile)> {
        self.params.iter_fds(self.shell)
    }
}

/// An argument to a command.
#[derive(Clone, Debug)]
pub enum CommandArg {
    /// A simple string argument.
    String(String),
    /// An assignment/declaration; typically treated as a string, but will
    /// be specially handled by a limited set of built-in commands.
    Assignment(ast::Assignment),
}

impl Display for CommandArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::String(s) => f.write_str(s),
            Self::Assignment(a) => write!(f, "{a}"),
        }
    }
}

impl From<String> for CommandArg {
    fn from(s: String) -> Self {
        Self::String(s)
    }
}

impl From<&String> for CommandArg {
    fn from(value: &String) -> Self {
        Self::String(value.clone())
    }
}

impl From<&str> for CommandArg {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<CommandArg> for String {
    /// Converts the argument to a string; an assignment renders as it was
    /// written. Like [`ToString::to_string`], but takes ownership instead of
    /// copying.
    fn from(value: CommandArg) -> Self {
        match value {
            CommandArg::String(s) => s,
            CommandArg::Assignment(a) => a.to_string(),
        }
    }
}

impl CommandArg {
    /// Returns the argument as `set -x` shows it. An array's elements were shown when they were
    /// expanded.
    pub(crate) fn quote_for_tracing(&self) -> Cow<'_, str> {
        match self {
            Self::String(s) if s.is_empty() => "''".into(),
            Self::String(s) => escape::quote_for_tracing(s),
            Self::Assignment(a) if matches!(a.value, ast::AssignmentValue::Array(_)) => {
                a.name.to_string().into()
            }
            Self::Assignment(a) => {
                let shown = a.to_string();
                escape::quote_for_tracing(&shown).into_owned().into()
            }
        }
    }
}

/// Encapsulates a possibly-owned reference to a `Shell` for command execution.
pub enum ShellForCommand<'a, SE: extensions::ShellExtensions> {
    /// The command is run in the same shell as its parent; the provided
    /// mutable reference allows modifying the parent shell.
    ParentShell(&'a mut Shell<SE>),
    /// The command is run in its own owned shell (which is also provided).
    OwnedShell {
        /// The owned shell.
        target: Box<Shell<SE>>,
        /// The parent shell.
        parent: &'a mut Shell<SE>,
    },
}

impl<SE: extensions::ShellExtensions> std::ops::Deref for ShellForCommand<'_, SE> {
    type Target = Shell<SE>;

    fn deref(&self) -> &Self::Target {
        match self {
            ShellForCommand::ParentShell(shell) => shell,
            ShellForCommand::OwnedShell { target, .. } => target,
        }
    }
}

impl<SE: extensions::ShellExtensions> std::ops::DerefMut for ShellForCommand<'_, SE> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            ShellForCommand::ParentShell(shell) => shell,
            ShellForCommand::OwnedShell { target, .. } => target,
        }
    }
}

/// The environment to start an external program with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramEnvironment {
    /// No variables at all (as for `exec -c`).
    Empty,
    /// The shell's exported variables and functions, as they are (as for `exec`).
    Exported,
    /// The shell's exported variables and functions, with `_` set to the program's
    /// path, as for a command the shell runs.
    Command,
}

/// Returns what the environment of a program would hold that the shell starts: its exported
/// variables and functions.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `program` - The program's path, which it gets as `_`.
pub fn environment(
    shell: &Shell<impl extensions::ShellExtensions>,
    program: Option<&Path>,
) -> Vec<(String, String)> {
    let handed = handed(shell, program.map(crate::rawbytes::path_text).as_deref());
    handed.texts().collect()
}

/// Composes the [`processes::LaunchRequest`] for the process that runs the given
/// external command.
///
/// The process gets the shell's working directory and the context's open files,
/// and runs in the shell's process group; callers may change that.
///
/// # Arguments
///
/// * `context` - The execution context in which the command is being composed.
/// * `program` - The resolved path of the program to execute.
/// * `argv0` - The value to use for `argv[0]` (may be different from the command).
/// * `args` - The arguments to pass to the command.
/// * `env` - The environment to start the program with.
pub fn compose_launch_request<S: AsRef<str>, SE: extensions::ShellExtensions>(
    context: &ExecutionContext<'_, SE>,
    program: &Path,
    argv0: &str,
    args: &[S],
    env: ProgramEnvironment,
) -> processes::LaunchRequest {
    use crate::rawbytes::{path_text, to_os};
    let env = match env {
        ProgramEnvironment::Empty => Handed::default(),
        ProgramEnvironment::Exported => handed(context.shell, None),
        ProgramEnvironment::Command => handed(context.shell, Some(&path_text(program))),
    };
    processes::LaunchRequest {
        program: program.to_owned(),
        argv0: to_os(argv0).into_owned(),
        args: args
            .iter()
            .map(|arg| to_os(arg.as_ref()).into_owned())
            .collect(),
        env,
        working_dir: context.shell.working_dir().to_owned(),
        place: context.shell.dir_place().clone(),
        open_files: context.iter_fds().into(),
        ignored_signals: context
            .shell
            .traps()
            .ignored_signals(context.params.is_job_command),
        heeded_signals: vec![],
        limits: context.shell.limits().clone(),
        process_group: processes::ProcessGroup::Inherit,
        kill_on_drop: context.shell.options().kill_external_commands_on_drop,
    }
}

/// Composes the environment for an external command: the shell's exported
/// variables and functions.
///
/// # Arguments
///
/// * `shell` - The shell whose exported state should be used.
/// * `program` - The program's path, to set `_` to, if it's to be set.
fn handed(shell: &Shell<impl extensions::ShellExtensions>, program: Option<&str>) -> Handed {
    let mut env = shell.env().handed(shell, program);
    for (func_name, registration) in shell.funcs().iter() {
        if registration.is_exported() {
            let var_name = std::format!("BASH_FUNC_{func_name}%%");
            let value = std::format!("() {}", registration.definition().body.exported_text());
            env.set(&var_name, &value);
        }
    }

    env
}

/// Represents a simple command to be executed.
pub struct SimpleCommand<'a, SE: extensions::ShellExtensions> {
    /// The shell to run the command in.
    shell: ShellForCommand<'a, SE>,

    /// The execution parameters for the command.
    pub params: ExecutionParameters,

    /// The name of the command to execute.
    pub command_name: String,

    /// The arguments to the command, including the command itself.
    pub args: Vec<CommandArg>,

    /// Whether to consider shell functions when looking up the command name.
    /// If true, shell functions will be checked; if false, they will be ignored.
    pub use_functions: bool,

    /// Optional list of directories to search for external commands. If left
    /// `None`, the default search logic will be used.
    pub path_dirs: Option<Vec<PathBuf>>,

    /// The process group ID to use for externally executed commands. This may be
    /// `None`, in which case the default behavior will be used.
    pub process_group_id: Option<i32>,

    /// Optional override for the `argv[0]` value presented to an externally
    /// spawned process. When `None`, `command_name` is used.
    pub argv0: Option<String>,

    /// Whether the command is one that someone gave the shell, to whom a restricted shell gives no
    /// program by its path.
    pub is_given: bool,

    /// Whether the shell is done once the command is.
    pub(crate) ends_shell: bool,

    /// Whether the command's program is one that bash starts in the shell's place.
    pub(crate) is_in_place: bool,

    /// Whether the command is run as a program even if it's a builtin.
    is_program: bool,
}

impl<'a, SE: extensions::ShellExtensions> SimpleCommand<'a, SE> {
    /// Creates a new `SimpleCommand` instance.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell in which to execute the command.
    /// * `params` - The execution parameters for the command.
    /// * `command_name` - The name of the command to execute.
    /// * `args` - The arguments to the command, including the command itself.
    pub fn new<I>(
        shell: ShellForCommand<'a, SE>,
        params: ExecutionParameters,
        command_name: String,
        args: I,
    ) -> Self
    where
        I: IntoIterator<Item = CommandArg>,
    {
        Self {
            shell,
            params,
            command_name,
            args: args.into_iter().collect(),
            use_functions: true,
            path_dirs: None,
            process_group_id: None,
            argv0: None,
            is_given: false,
            ends_shell: false,
            is_in_place: false,
            is_program: false,
        }
    }

    /// Has the command run as `find` or `env` would start it: never as a function, and as a
    /// program of its own, so that a builtin that nobody reads ends without its shell.
    #[must_use]
    pub const fn as_program(mut self) -> Self {
        self.use_functions = false;
        self.is_program = true;
        self
    }

    /// Has the command run in the place of the builtin that these are the parameters of, which does
    /// nothing after it: in the shell's own place, if the shell is done with that builtin too.
    #[must_use]
    pub const fn in_place_of_builtin(mut self) -> Self {
        self.ends_shell = self.params.ends_with_builtin;
        self
    }

    /// Executes the simple command.
    ///
    /// The command may be a builtin, a shell function, or an externally
    /// executed command. This function's implementation is responsible for
    /// dispatching it appropriately according to the context provided.
    pub fn execute(self) -> impl Future<Output = Result<ExecutionSpawnResult, error::Error>> {
        Box::new(self).run()
    }

    /// Finds the program that the command's name stands for.
    fn program_path(&mut self) -> Option<PathBuf> {
        let name = &self.command_name;
        match &self.path_dirs {
            Some(path_dirs) if !sys::fs::contains_path_separator(name) => {
                let name = crate::rawbytes::to_os(name);
                pathsearch::resolve_command(self.shell.working_dir(), path_dirs, name)
            }
            _ => self.shell.resolve_external_command(name),
        }
    }

    /// See [`Self::execute`]. The command is boxed, for each future it's handed on to would be
    /// larger by it.
    async fn run(mut self: Box<Self>) -> Result<ExecutionSpawnResult, error::Error> {
        // First see if it's the name of a builtin.
        let mut builtin = self.shell.builtins().get(&self.command_name).copied();
        self.count_no_level(builtin.as_ref())?;

        // One such as `env` makes way for the command that it runs.
        while let Some(successor) = builtin.as_ref().and_then(|own| self.successor(own)) {
            let mut command = *self;
            // What a program runs isn't what someone gave the shell.
            command.is_given &= !builtin
                .as_ref()
                .is_some_and(builtins::Registration::is_program);
            self = Box::new(command.succeeded_by(successor));
            builtin = self.shell.builtins().get(&self.command_name).copied();
            self.count_no_level(builtin.as_ref())?;
        }

        // If we're in POSIX mode and found a special builtin (that's not disabled), then invoke it
        // without considering functions.
        if self.shell.options().posix_mode
            && builtin
                .as_ref()
                .is_some_and(|r| r.is_enabled() && r.is_special())
        {
            #[allow(clippy::unwrap_used, reason = "we just checked that builtin is Some")]
            let builtin = builtin.unwrap();
            return self.execute_via_builtin(builtin).await;
        }

        // Assuming we weren't requested not to do so, check if it's the name of
        // a shell function.
        if self.use_functions {
            if let Some(func_registration) =
                self.shell.funcs().get(self.command_name.as_str()).cloned()
            {
                // Boxed, for every simple command's future would be as large as a function's.
                return Box::pin(self.execute_via_function(func_registration)).await;
            }
        }

        // If we haven't yet resolved the command name and found a builtin that's not disabled,
        // then invoke it. One that's a program in bash is started if a limit could stop it, which
        // would stop the shell as well.
        if let Some(builtin) = builtin
            && builtin.is_enabled()
        {
            let is_held = builtin.is_program() && self.shell.limits().may_stop_programs();
            return match is_held.then(|| self.program_path()).flatten() {
                Some(path) => (*self).execute_via_external(&path),
                None => self.execute_via_builtin(builtin).await,
            };
        }

        // We still haven't found a command to invoke. We'll need to look for an external command.
        // If we were given path directories to search, look through them for a match.
        // Otherwise, use our default search logic.
        let name = self.command_name.clone();
        if self.is_given
            && self.shell.options().restricted_shell
            && sys::fs::contains_path_separator(&name)
        {
            return Err(ErrorKind::RestrictedCommandName(name).into());
        }
        if let Some(path) = self.program_path() {
            (*self).execute_via_external(&path)
        } else {
            // Bash updates $_ even when the command is not found, so mirror
            // that here before reporting the error.
            let last_arg = Self::take_last_arg(&self.args);
            self.shell.update_last_arg_variable(last_arg);

            if let Some(handler) = self.shell.funcs().get(NOT_FOUND_HANDLER).cloned() {
                return Ok(self.execute_via_handler(handler).await);
            }
            let has_control = self.command_name.contains(char::is_control)
                || crate::rawbytes::holds_stand_in(&self.command_name);
            let name = if has_control {
                crate::escape::force_quote(
                    &self.command_name,
                    crate::escape::QuoteMode::SingleQuote,
                )
            } else {
                self.command_name
            };
            Err(ErrorKind::CommandNotFound(name).into())
        }
    }

    /// Has the program that the command is, in bash, be one that takes the shell's place, if it
    /// does.
    ///
    /// # Arguments
    ///
    /// * `builtin` - The builtin of that name.
    fn count_no_level(
        &mut self,
        builtin: Option<&builtins::Registration<SE>>,
    ) -> Result<(), error::Error> {
        let is_program = builtin.is_none_or(|own| !own.is_enabled() || own.is_program());
        if self.is_in_place
            && is_program
            && !(self.use_functions && self.shell.funcs().get(&self.command_name).is_some())
        {
            self.is_in_place = false;
            self.shell.count_no_level(&self.params, false)?;
        }
        Ok(())
    }

    /// Finds the command line that takes the place of a builtin's.
    fn successor(
        &mut self,
        builtin: &builtins::Registration<SE>,
    ) -> Option<builtins::Successor<SE>> {
        let find = builtin.successor().filter(|_| builtin.is_enabled())?;
        if self.use_functions && self.shell.funcs().get(&self.command_name).is_some() {
            return None;
        }
        find(&mut self.shell, &self.args)
    }

    /// Returns the command that another command line makes of this one. The shell that it leaves
    /// remembers this one's last argument as `$_`.
    fn succeeded_by(self, successor: builtins::Successor<SE>) -> Self {
        let mut command = self;
        if let Some(target) = successor.shell {
            let parent = match command.shell {
                ShellForCommand::ParentShell(parent) => {
                    parent.update_last_arg_variable(Self::take_last_arg(&command.args));
                    parent
                }
                ShellForCommand::OwnedShell { parent, .. } => parent,
            };
            command.shell = ShellForCommand::OwnedShell { target, parent };
        }
        command.command_name = successor
            .args
            .first()
            .map(ToString::to_string)
            .unwrap_or_default();
        command.args = successor.args;
        command.argv0 = successor.argv0;
        command.use_functions = false;
        command
    }

    /// Lets a function of the user's, which gets the command as its arguments, stand in for a
    /// command that isn't found. It runs in a subshell, as it does in bash.
    fn execute_via_handler(
        self,
        handler: functions::Registration,
    ) -> impl Future<Output = ExecutionSpawnResult> + use<SE> {
        let mut args = self.args;
        args.insert(0, CommandArg::String(NOT_FOUND_HANDLER.to_owned()));
        let subshell = match self.shell {
            ShellForCommand::OwnedShell { target, .. } => target,
            ShellForCommand::ParentShell(shell) => {
                let mut subshell = shell.to_subshell_without_jobs();
                subshell.leave_level_uncounted();
                subshell.leave_loops();
                subshell
            }
        };
        Self::run_function_in_owned_shell(
            subshell,
            self.params,
            handler,
            NOT_FOUND_HANDLER.to_owned(),
            args,
        )
    }

    /// Extracts the owned string representation of the last argument of a
    /// command, suitable for recording into `$_`.
    fn take_last_arg(args: &[CommandArg]) -> Option<String> {
        args.last().map(ToString::to_string)
    }

    async fn execute_via_builtin(
        self: Box<Self>,
        builtin: builtins::Registration<SE>,
    ) -> Result<ExecutionSpawnResult, error::Error> {
        match self.shell {
            ShellForCommand::OwnedShell { target, .. } => {
                Ok(Self::execute_via_builtin_in_owned_shell(
                    target,
                    self.params,
                    (builtin, self.is_program),
                    self.command_name,
                    self.args,
                )
                .await)
            }
            ShellForCommand::ParentShell(..) => {
                self.execute_via_builtin_in_parent_shell(builtin).await
            }
        }
    }

    // Not an `async fn`: its future would hold `shell`, and that would grow the
    // future of every simple command, not just this rare case.
    fn execute_via_builtin_in_owned_shell(
        mut shell: Box<Shell<SE>>,
        params: ExecutionParameters,
        (builtin, is_program): (builtins::Registration<SE>, bool),
        command_name: String,
        args: Vec<CommandArg>,
    ) -> impl Future<Output = ExecutionSpawnResult> + use<SE> {
        shell.count_level();
        let last_arg = Self::take_last_arg(&args);
        // Builtins may block (e.g., reading input), so keep them from holding up the
        // rest of the pipeline.
        let spawner = shell.task_spawner().clone();
        let task = spawner.spawn_blocking(async move {
            // The stage runs in a shell of its own, as a subshell does, so an
            // error ends the stage alone: it's reported on the stage's
            // standard error and becomes the stage's status.
            let signals = std::sync::Arc::clone(shell.signals());
            let stage_params = params.clone();
            let cmd_context = ExecutionContext::new(&mut shell, command_name, params);

            let result = signals
                .run(execute_builtin_command(
                    &builtin,
                    is_program,
                    cmd_context,
                    args,
                ))
                .await;
            let result = shell.end_subshell(result, &stage_params).await;

            // Update $_ after command execution.
            shell.update_last_arg_variable(last_arg);

            Ok(result)
        });

        async move { ExecutionSpawnResult::StartedTask(task.await) }
    }

    async fn execute_via_builtin_in_parent_shell(
        self: Box<Self>,
        builtin: builtins::Registration<SE>,
    ) -> Result<ExecutionSpawnResult, error::Error> {
        let mut shell = self.shell;
        let last_arg = Self::take_last_arg(&self.args);

        let mut params = self.params;
        params.ends_with_builtin = self.ends_shell;
        let cmd_context = ExecutionContext::new(&mut shell, self.command_name, params);

        let result =
            execute_builtin_command(&builtin, self.is_program, cmd_context, self.args).await;

        // Update $_ after command execution.
        shell.update_last_arg_variable(last_arg);

        let result = result?;

        Ok(result.into())
    }

    async fn execute_via_function(
        self: Box<Self>,
        func_registration: functions::Registration,
    ) -> Result<ExecutionSpawnResult, error::Error> {
        match self.shell {
            ShellForCommand::OwnedShell { mut target, .. } => {
                target.count_level();
                Ok(Self::run_function_in_owned_shell(
                    target,
                    self.params,
                    func_registration,
                    self.command_name,
                    self.args,
                )
                .await)
            }
            ShellForCommand::ParentShell(..) => {
                self.execute_via_function_in_parent_shell(func_registration)
                    .await
            }
        }
    }

    // As a non-last pipeline stage, a function must run as a background task
    // (mirroring `execute_via_builtin_in_owned_shell` above) rather than
    // being awaited inline in `spawn_pipeline_processes`'s own per-stage
    // loop: awaiting it inline there blocks that loop until the function's
    // body fully returns, so the *next* pipeline stage (the one that would
    // actually drain this function's stdout pipe) is never even spawned
    // until this one is done. A function that writes more to its stdout
    // pipe than the OS pipe buffer holds (~64KiB on Linux) before returning
    // then blocks on that `write()` forever, since nothing is reading the
    // other end yet -- a plain deadlock, not a slow completion. Confirmed
    // empirically with a two-line repro having nothing to do with any
    // external command or builtin: `f() { for i in $(seq 1 5000); do echo
    // line $i; done; }; f | cat` hangs indefinitely. Real bash always runs
    // every pipeline stage as its own concurrently-running process, so this
    // case never arises there.
    fn run_function_in_owned_shell(
        mut shell: Box<Shell<SE>>,
        params: ExecutionParameters,
        func_registration: functions::Registration,
        command_name: String,
        args: Vec<CommandArg>,
    ) -> impl Future<Output = ExecutionSpawnResult> + use<SE> {
        let last_arg = Self::take_last_arg(&args);
        let spawner = shell.task_spawner().clone();
        let task = spawner.spawn_blocking(async move {
            // The stage runs in a shell of its own, as a subshell does, so an
            // error ends the stage alone.
            let signals = std::sync::Arc::clone(shell.signals());
            let stage_params = params.clone();
            let cmd_context = ExecutionContext::new(&mut shell, command_name, params);
            let args = args.into_iter().skip(1).map(String::from);

            let result = signals
                .run(invoke_shell_function(func_registration, cmd_context, args))
                .await;

            // Update $_ after command execution.
            shell.update_last_arg_variable(last_arg);

            Ok(shell.end_subshell(result, &stage_params).await)
        });

        async move { ExecutionSpawnResult::StartedTask(task.await) }
    }

    async fn execute_via_function_in_parent_shell(
        self: Box<Self>,
        func_registration: functions::Registration,
    ) -> Result<ExecutionSpawnResult, error::Error> {
        let mut shell = self.shell;
        let last_arg = Self::take_last_arg(&self.args);

        let cmd_context = ExecutionContext::new(&mut shell, self.command_name, self.params);

        // The function's name isn't among its arguments, which are its own from here on: nothing
        // else keeps them while it runs.
        let args = self.args.into_iter().skip(1).map(String::from);
        let result = invoke_shell_function(func_registration, cmd_context, args).await;

        // $_ is reset *after* the function body runs, to the last argument of
        // the invocation (or the function name itself if zero args). Any
        // mutations made inside the body are overwritten — this matches bash,
        // where the caller observes only the invocation's last argument.
        shell.update_last_arg_variable(last_arg);

        Ok(result?.into())
    }

    fn execute_via_external(self, path: &Path) -> Result<ExecutionSpawnResult, error::Error> {
        let mut shell = self.shell;
        let last_arg = Self::take_last_arg(&self.args);

        let cmd_context = ExecutionContext::new(&mut shell, self.command_name, self.params);

        let result = execute_external_command(
            cmd_context,
            path,
            self.process_group_id,
            self.argv0.as_deref(),
            &self.args[1..],
            self.ends_shell,
        );

        // Update $_ after command execution.
        shell.update_last_arg_variable(last_arg);

        result
    }
}

pub(crate) fn execute_external_command(
    context: ExecutionContext<'_, impl extensions::ShellExtensions>,
    executable_path: &Path,
    process_group_id: Option<i32>,
    argv0_override: Option<&str>,
    args: &[CommandArg],
    ends_shell: bool,
) -> Result<ExecutionSpawnResult, error::Error> {
    // Filter out the args; we only want strings.
    let cmd_args = args
        .iter()
        .filter_map(|e| {
            if let CommandArg::String(s) = e {
                Some(s)
            } else {
                None
            }
        })
        .collect::<Vec<_>>();

    // Before we lose ownership of the open files, figure out if stdin will be a terminal.
    let child_stdin_is_terminal = context
        .try_fd(openfiles::OpenFiles::STDIN_FD)
        .is_some_and(|f| f.is_terminal());

    // Figure out if we should be setting up a new process group.
    let new_pg = matches!(
        context.params.process_group_policy,
        ProcessGroupPolicy::NewProcessGroup
    );

    // argv[0] defaults to context.command_name (the user-facing name of the
    // command) unless the caller specified an explicit override.
    let argv0 = argv0_override.unwrap_or(context.command_name.as_str());

    // Set up process group state.
    let process_group = if new_pg {
        if child_stdin_is_terminal && context.shell.options().external_cmd_leads_session {
            processes::ProcessGroup::NewSession
        } else {
            processes::ProcessGroup::New {
                take_foreground: child_stdin_is_terminal,
            }
        }
    } else if let Some(pgid) = process_group_id {
        // We need to join an established process group.
        processes::ProcessGroup::Join(pgid)
    } else {
        processes::ProcessGroup::Inherit
    };

    let mut request = compose_launch_request(
        &context,
        executable_path,
        argv0,
        cmd_args.as_slice(),
        ProgramEnvironment::Command,
    );
    request.process_group = process_group;

    // When tracing is enabled, report.
    tracing::debug!(
        target: trace_categories::COMMANDS,
        "Spawning: cmd='{} {}'",
        executable_path.display(),
        request.args.join(" ".as_ref()).display()
    );

    // As in bash, a program that is all that's left to run takes the place of the shell.
    let started = if ends_shell && context.shell.may_be_replaced() {
        let command = context.shell.command_text();
        context
            .shell
            .process_launcher()
            .give_way(request, command, false)
    } else {
        context.shell.process_launcher().spawn(request)
    };
    let refused = match started {
        Ok(child) => {
            let child = child.started_by(context.shell.signals());
            return Ok(ExecutionSpawnResult::StartedProcess(child));
        }
        Err(refused) => refused,
    };

    // The file may be a script for the shell to run.
    let mut request = compose_launch_request(
        &context,
        executable_path,
        argv0,
        cmd_args.as_slice(),
        ProgramEnvironment::Command,
    );
    request.process_group = process_group;
    let refusal = match scripts::run_as_script(context.shell, executable_path, refused, request) {
        Ok(request) => match context.shell.process_launcher().spawn(request) {
            Ok(child) => {
                let child = child.started_by(context.shell.signals());
                return Ok(ExecutionSpawnResult::StartedProcess(child));
            }
            Err(error) => scripts::Refusal {
                error,
                is_missing: false,
            },
        },
        Err(refusal) => refusal,
    };

    if context.shell.options().interactive {
        sys::terminal::move_self_to_foreground()?;
    }
    Err(spawn_error(context, executable_path, refusal))
}

/// Translates a refusal to start an external command into a shell error.
fn spawn_error(
    context: ExecutionContext<'_, impl extensions::ShellExtensions>,
    path: &Path,
    refusal: scripts::Refusal,
) -> error::Error {
    let name = context.command_name;
    if !refusal.is_missing {
        error::ErrorKind::FailedToExecuteCommand(name, refusal.error).into()
    } else if !context.shell.working_dir().exists() {
        error::ErrorKind::WorkingDirMissing(context.shell.working_dir().to_owned()).into()
    } else {
        // One that's no longer where the shell found it is missing there.
        let is_gone =
            !sys::fs::contains_path_separator(&name) && !context.shell.absolute_path(path).exists();
        let name = if is_gone {
            crate::rawbytes::path_text(path).into_owned()
        } else {
            name
        };
        error::ErrorKind::ProgramNotFound(name, scripts::system_text(&refusal.error)).into()
    }
}

/// The signal for writing to a pipe that nobody reads.
const BROKEN_PIPE: traps::TrapSignal = traps::TrapSignal::Signal(sys::signal::Signal::SIGPIPE);

/// Runs a builtin, and returns what comes of it.
///
/// # Arguments
///
/// * `builtin` - The builtin.
/// * `is_program` - Whether it's run as a program although it may be none in bash.
/// * `context` - What it runs in.
/// * `args` - Its name and arguments.
async fn execute_builtin_command<SE: extensions::ShellExtensions>(
    builtin: &builtins::Registration<SE>,
    is_program: bool,
    mut context: ExecutionContext<'_, SE>,
    args: Vec<CommandArg>,
) -> Result<ExecutionResult, error::Error> {
    let is_program = is_program || builtin.is_program();
    if !is_program && std::mem::take(&mut context.params.is_job_command) {
        context.shell.traps_mut().heed_interrupts();
    }

    // In POSIX mode, special builtins that return errors are to be treated as fatal.
    // A condition is what a failure is for.
    let mark_errors_fatal = builtin.is_special()
        && context.shell.options().posix_mode
        && !context.params.suppress_errexit;

    let signals = context.shell.signals().clone();
    context.shell.limits().enter();
    let _waiting = is_program.then(|| signals.wait_for_children());
    match builtin.execute(context, args).await {
        Ok(result) => Ok(result),
        Err(e) => failed_builtin(&signals, is_program, mark_errors_fatal, e),
    }
}

/// Returns what comes of the error that a builtin ended with: a result, or that error again.
///
/// # Arguments
///
/// * `signals` - The signals of the shell it ran in.
/// * `is_program` - Whether it's a program in bash.
/// * `is_fatal` - Whether its errors end the shell.
/// * `error` - The error.
fn failed_builtin(
    signals: &crate::signals::Signals,
    is_program: bool,
    is_fatal: bool,
    error: error::Error,
) -> Result<ExecutionResult, error::Error> {
    // Where nobody reads what a builtin writes, the shell it runs in is sent the signal, as a
    // program is: it ends, unless it has a trap for that or ignores it.
    let is_unread = error
        .as_io_error()
        .is_some_and(|err| err.kind() == std::io::ErrorKind::BrokenPipe);
    if is_unread {
        let is_handled = !is_program && signals.handles(BROKEN_PIPE);
        if !is_program {
            signals.send(BROKEN_PIPE);
        }
        if !is_handled {
            return Ok(ExecutionExitCode::BrokenPipe.into());
        }
    }
    Err(if is_fatal { error.into_fatal() } else { error })
}

impl<SE: extensions::ShellExtensions> Shell<SE> {
    /// Returns what comes of the error that a builtin ended with that ran at once in this shell: a
    /// result, or an error if it ends more than the command.
    ///
    /// # Arguments
    ///
    /// * `params` - The parameters it ran with.
    /// * `name` - Its name.
    /// * `error` - The error.
    /// * `is_fatal` - Whether its errors end the shell.
    pub(crate) fn failed_quick_builtin(
        &self,
        params: &ExecutionParameters,
        name: &str,
        error: error::Error,
        is_fatal: bool,
    ) -> Result<ExecutionResult, error::Error> {
        let error = error::ErrorKind::BuiltinError(Box::new(error), name.to_owned()).into();
        failed_builtin(self.signals(), false, is_fatal, error)
            .or_else(|error| self.failed_command(params.try_stderr(self), error))
    }
}

pub(crate) async fn invoke_shell_function(
    function: functions::Registration,
    mut context: ExecutionContext<'_, impl extensions::ShellExtensions>,
    args: impl Iterator<Item = String> + Send,
) -> Result<ExecutionResult, error::Error> {
    let ast::FunctionBody(body, redirects) = &function.definition().body;

    // As a background job, bash runs a function without ignoring `INT`.
    if std::mem::take(&mut context.params.is_job_command) {
        context.shell.traps_mut().heed_interrupts();
    }

    // Apply any redirects specified at function definition-time.
    if let Some(redirects) = redirects {
        for redirect in &redirects.0 {
            interp::setup_redirect(context.shell, &mut context.params, redirect).await?;
        }
    }

    // Enter the function; it's left however its body ends, even if it's cancelled.
    let mut shell = context
        .shell
        .enter_function(context.command_name.as_str(), &function, args)?;

    // Where it's traced, the function's call is one more command to its `DEBUG` trap.
    if shell.traps().handles(crate::traps::TrapSignal::Debug) {
        shell.set_current_cmd(body);
    }
    if let Some(mut result) = shell.run_debug_trap(&context.params).await? {
        if !result.is_exit() {
            result.next_control_flow = ExecutionControlFlow::Normal;
        }
        return Ok(result);
    }

    // A function executes within the current shell process and shares its caller's open files,
    // so the parameters are passed through by shared reference rather than cloned. This prevents
    // direct mutation of the caller's `ExecutionParameters` open-file table, though the function
    // may still change the shell's persistent open files via builtins (e.g. `exec`).
    let result = match interp::run_compound(body, &mut shell, &context.params).await {
        Ok(result) => {
            let trap = shell.run_return_trap(&result, Some(body), &context.params);
            trap.await.map(|leaves| leaves.unwrap_or(result))
        }
        // It reported what only failed one of its commands: the rest isn't run.
        Err(error) => {
            let error = shell.reported_to(&context.params, error);
            Err(error.abandoning_command())
        }
    };

    // Leave the function: pop its frame and its local variables.
    drop(shell);

    // Get the actual execution result from the body of the function.
    let mut result = result?;

    // Handle control-flow.
    match result.next_control_flow {
        ExecutionControlFlow::BreakLoop { .. }
        | ExecutionControlFlow::ContinueLoop { .. }
        | ExecutionControlFlow::ReturnFromFunctionOrScript => {
            // It's now been handled. No loop outside the function can be reached from it.
            result.next_control_flow = ExecutionControlFlow::Normal;
        }
        _ => {}
    }

    Ok(result)
}

pub(crate) async fn invoke_command_in_subshell_and_get_output(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &ExecutionParameters,
    s: String,
) -> Result<String, error::Error> {
    // Instantiate a subshell to run the command in.
    shell.signals().starts_substitution();
    let mut subshell = shell.to_subshell();
    let keeps_last = !shell.options().tells_of_jobs() || shell.jobs().is_substitution();
    subshell.jobs_mut().start_substitution(keeps_last);
    subshell.signals().stands_apart();
    subshell.signals().says_nothing();

    // Command substitutions don't inherit errexit by default. Only inherit it when
    // command_subst_inherits_errexit is enabled, otherwise disable errexit in the subshell.
    if !shell.options().command_subst_inherits_errexit {
        subshell.options_mut().exit_on_nonzero_command_exit = false;
    }

    // Get our own set of parameters we can customize and use.
    let outer_stderr = params.try_stderr(shell);
    let mut params = params.clone();
    params.stay_in_process_group();

    // Set up pipe so we can read the output.
    let (reader, writer) = sys::pipes::pipe()?;
    params.set_fd(OpenFiles::STDOUT_FD, writer.into());

    let mut async_reader = sys::async_pipe::AsyncPipeReader::new(reader)?;

    // The command may block writing to the pipe (e.g., a builtin writing more than the
    // pipe's buffer holds), so don't run it on a thread that drives the runtime's I/O:
    // that thread must stay free to deliver readiness to the reader below.
    let cmd_join_handle = shell
        .task_spawner()
        .spawn_blocking(async move {
            run_substitution_command(&mut subshell, &mut params, s, interp::InPlace::AtEnd).await
        })
        .await;

    let output_str = async_reader.read_to_string().await?;

    // Now observe the command's completion.
    let run_result = cmd_join_handle.await?;
    let cmd_result = run_result.or_else(|error| {
        // As in bash, the shell itself reads what a `<` alone names: it ends where that can't be
        // expanded, and under `set -e` also where it can't be read.
        if shell.options().exit_on_nonzero_command_exit {
            return Err(error.into_fatal());
        }
        if error.is_fatal() || error.is_in_expansion() {
            return Err(error);
        }
        shell.report_error(outer_stderr, &error);
        Ok(ExecutionResult::general_error())
    })?;

    // Store the status.
    shell.set_last_exit_status(cmd_result.exit_code.into());
    shell.signals().substitution_ended();

    // An interrupt that ended the command was for the shell too.
    let interrupt = sys::signal::Signal::SIGINT;
    if cmd_result.ended_by == Some(interrupt as i32) {
        shell
            .signals()
            .send(crate::traps::TrapSignal::Signal(interrupt));
    }

    // Note: $_ is naturally isolated from the parent because we cloned the
    // shell to run the substitution.

    Ok(output_str)
}

/// Runs the command of a command or process substitution. Returns its status, or what went wrong
/// where it's an input redirection alone.
///
/// # Arguments
///
/// * `shell` - The subshell it runs in, which is over with it.
/// * `params` - Its parameters. They hold its end of the pipe.
/// * `command` - The command, as it was written.
/// * `in_place` - Whether its program is one that bash starts in the subshell's place.
pub(crate) async fn run_substitution_command(
    shell: &mut Shell<impl extensions::ShellExtensions>,
    params: &mut ExecutionParameters,
    command: String,
    in_place: interp::InPlace,
) -> Result<ExecutionResult, error::Error> {
    // Parse the string into a whole shell program.
    let parse_result = shell.parse_string(command.as_str());

    // Check for a command that is only an input redirection ("< file").
    // If detected, emulate `cat file` to stdout and return immediately.
    // If we failed to parse, then we'll fall below and handle it there.
    if let Ok(program) = &parse_result {
        if let Some(redir) = try_unwrap_bare_input_redir_program(program) {
            interp::setup_redirect(shell, params, redir).await?;
            // As in bash, what can't be read, such as a folder, is just nothing.
            let _ = std::io::copy(&mut params.stdin(shell), &mut params.stdout(shell));
            return Ok(ExecutionResult::new(0));
        }
    }

    // Bash puts a command that's all there is in the shell's place, and doesn't say which
    // signal ended it.
    params.is_whole_shell = parse_result.as_ref().is_ok_and(is_one_pipeline);
    params.in_place = in_place;

    let source_info = crate::SourceInfo {
        source: "command substitution".to_owned(),
        ..shell.call_stack().current_pos_as_source_info()
    };
    let mut shell = shell.enter_text(true);

    let signals = std::sync::Arc::clone(shell.signals());
    let result = signals
        .run(shell.run_string(command, &source_info, params))
        .await;
    Ok(shell.end_subshell(result, params).await)
}

/// Returns whether a program is a single pipeline.
const fn is_one_pipeline(program: &ast::Program) -> bool {
    matches!(program.complete_commands.as_slice(),
        [ast::CompoundList(items)] if matches!(items.as_slice(),
            [ast::CompoundListItem(list, ast::SeparatorOperator::Sequence)] if list.additional.is_empty()))
}

// Detects a subshell command that consists solely of a single input redirection
// (e.g., "< file"), returning the IoRedirect when present.
fn try_unwrap_bare_input_redir_program(program: &ast::Program) -> Option<&ast::IoRedirect> {
    // We're looking for exactly one complete command...
    let [complete] = program.complete_commands.as_slice() else {
        return None;
    };

    // ...a single list item...
    let ast::CompoundList(items) = complete;
    let [item] = items.as_slice() else {
        return None;
    };

    // ...with a single pipeline (no && or || chaining)...
    let and_or = &item.0;
    if !and_or.additional.is_empty() {
        return None;
    }

    // ...not negated...
    let pipeline = &and_or.first;
    if pipeline.bang {
        return None;
    }

    // ...with a single command in the pipeline...
    let [ast::Command::Simple(simple_cmd)] = pipeline.seq.as_slice() else {
        return None;
    };

    // ...with no program word/name and no suffix...
    if simple_cmd.word_or_name.is_some() || simple_cmd.suffix.is_some() {
        return None;
    }

    // ...and exactly one prefix containing an I/O redirect...
    let prefix = simple_cmd.prefix.as_ref()?;
    let [ast::CommandPrefixOrSuffixItem::IoRedirect(redir)] = prefix.0.as_slice() else {
        return None;
    };

    // ...that is a file input redirection to a filename, targeting stdin.
    match redir {
        ast::IoRedirect::File(
            fd,
            ast::IoFileRedirectKind::Read,
            ast::IoFileRedirectTarget::Filename(..),
        ) if fd.is_none_or(|fd| fd == openfiles::OpenFiles::STDIN_FD) => Some(redir),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assignment(name: ast::AssignmentName, value: &str, append: bool) -> CommandArg {
        CommandArg::Assignment(ast::Assignment {
            name,
            value: ast::AssignmentValue::Scalar(ast::Word::new(value)),
            append,
            loc: crate::SourceSpan::default(),
        })
    }

    #[test]
    fn a_word_converts_to_itself() {
        assert_eq!(String::from(CommandArg::from("a b")), "a b");
        assert_eq!(String::from(CommandArg::from(&String::from("x"))), "x");
        assert_eq!(String::from(CommandArg::from(String::new())), "");
    }

    #[test]
    fn an_assignment_converts_to_its_text() {
        let name = || ast::AssignmentName::VariableName("x".to_owned());
        assert_eq!(String::from(assignment(name(), "1 2", false)), "x=1 2");
        assert_eq!(String::from(assignment(name(), "1", true)), "x+=1");
        assert_eq!(String::from(assignment(name(), "", false)), "x=");

        let element = ast::AssignmentName::ArrayElementName("a".to_owned(), "1".to_owned());
        assert_eq!(String::from(assignment(element, "v", false)), "a[1]=v");
    }

    #[test]
    fn conversion_matches_display() {
        let args = [
            CommandArg::from("w"),
            assignment(ast::AssignmentName::VariableName("x".to_owned()), "1", true),
        ];
        for arg in args {
            assert_eq!(arg.to_string(), String::from(arg));
        }
    }
}
