//! Module defining the core shell structure and behavior.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::Mutex;

use crate::aliases::Aliases;
use crate::shared::Shared;
use crate::{
    ExecutionControlFlow, ExecutionResult, builtins, env::ShellEnvironment, error, extensions,
    functions, interfaces, jobs, keywords, openfiles, options::RuntimeOptions, pathcache,
    wellknownvars,
};

/// Type for storing a key bindings helper.
pub type KeyBindingsHelper = Arc<Mutex<dyn interfaces::KeyBindings>>;

/// Type alias for shell file descriptors.
pub type ShellFd = i32;

// NOTE: The submodule files below (e.g., `shell/traps.rs`, `shell/callstack.rs`) contain
// `impl Shell<SE>` blocks that provide methods coordinating with types defined in the
// corresponding top-level modules (e.g., `traps.rs`, `callstack.rs`). This is an intentional
// layered architecture: top-level modules define domain types and data structures, while
// shell/ submodules implement Shell methods that operate on those types.

mod builder;
mod builtin_registry;
mod callstack;
mod completion;
mod env;
mod execution;
mod expansion;
mod fs;
mod funcs;
mod history;
mod initscripts;
mod io;
mod job_control;
mod parsing;
mod prompts;
mod readline;
mod restricted;
mod session;
mod state;
mod traps;

pub use builder::{CreateOptions, ShellBuilder, ShellBuilderState};
pub(crate) use env::IgnoredFiles;
pub use fs::{descriptor_in, path_in};
pub use initscripts::{ProfileLoadBehavior, RcLoadBehavior};
pub use state::ShellState;

/// Represents an instance of a shell.
///
/// # Type Parameters
///
/// * `SE` - The shell extensions implementation to use. These extensions are statically injected
///   into the shell at compile time to provide custom behavior. When unspecified, defaults to
///   `DefaultShellExtensions`, which provide standard behavior.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Shell<SE: extensions::ShellExtensions = extensions::DefaultShellExtensions> {
    /// Injected error behavior.
    #[cfg_attr(feature = "serde", serde(skip, default = "default_error_formatter"))]
    error_formatter: SE::ErrorFormatter,

    /// Injected process launcher.
    #[cfg_attr(feature = "serde", serde(skip, default = "default_process_launcher"))]
    process_launcher: SE::ProcessLauncher,

    /// Injected task spawner.
    #[cfg_attr(feature = "serde", serde(skip, default = "default_task_spawner"))]
    task_spawner: SE::TaskSpawner,

    /// The builtins' state; see [`crate::ExecutionContext::state_mut`].
    #[cfg_attr(feature = "serde", serde(skip, default))]
    builtin_states: builtins::BuiltinStates,

    /// Trap handler configuration for the shell.
    traps: crate::traps::TrapHandlerConfig,

    /// How many loops the shell is running, one in another, since the function call or
    /// subshell it's in began: how many `break` and `continue` can reach.
    #[cfg_attr(feature = "serde", serde(skip))]
    loop_depth: usize,

    /// The text of the command the shell is running, or ran before the trap it's running:
    /// `$BASH_COMMAND`.
    #[cfg_attr(feature = "serde", serde(skip))]
    command_text: String,

    /// What the quick way to run commands uses over and over.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) scratch: crate::quick::Scratch,

    /// The text of the command that gave the shell the commands it's running, as `eval` does: the
    /// outermost one. `$BASH_COMMAND` is that again once the shell is done with them.
    #[cfg_attr(feature = "serde", serde(skip))]
    outer_command_text: Option<String>,

    /// Where the command was, in functions, that had the shell end because it failed.
    #[cfg_attr(feature = "serde", serde(skip))]
    failed_at: Option<crate::callstack::CallStack>,

    /// What an expression has read or assigned to though there's no such element, to be told of
    /// once it's evaluated.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) misread_elements: Vec<crate::arithmetic::Misread>,

    /// `$?` before the last `return`, which a `RETURN` trap sees.
    #[cfg_attr(feature = "serde", serde(skip))]
    status_before_return: u8,

    /// `$?` when a signal ended the shell, which its `EXIT` trap sees, as in bash.
    #[cfg_attr(feature = "serde", serde(skip))]
    status_when_ended: Option<u8>,

    /// Whether a login shell has followed the file it follows when it's left.
    #[cfg_attr(feature = "serde", serde(skip))]
    has_logged_out: bool,

    /// Whether the shell runs the files it reads when it starts, of which an error ends one alone.
    #[cfg_attr(feature = "serde", serde(skip))]
    is_starting: bool,

    /// Whether it runs a `( … )`, or a coprocess, and no other subshell in there.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) is_in_parentheses: bool,

    /// Whether an error that ends a shell only ends what this subshell runs: bash goes back to
    /// where `-c` runs its text after one in a subshell that hasn't got that far.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) takes_errors: bool,

    /// Whether and how the shell is left.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) leaving: Leaving,

    /// What `time` measures right now, the innermost last.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) timers: Vec<crate::timing::Timer>,

    /// `$?` before the trap that's running, but for a `DEBUG` trap: what `exit` and `return`
    /// use there when they're given no status.
    #[cfg_attr(feature = "serde", serde(skip))]
    status_before_trap: Option<u8>,

    /// Manages files opened and accessible via redirection operators.
    open_files: openfiles::OpenFiles,

    /// The current working directory.
    working_dir: PathBuf,

    /// What the shell's working directory is where its path doesn't lead to it any more.
    place: crate::sys::fs::Place,

    /// What the shell holds the programs it starts to.
    #[cfg_attr(feature = "serde", serde(skip))]
    limits: crate::limits::Limits,

    /// The shell environment, containing shell variables.
    env: ShellEnvironment,

    /// Shell function definitions.
    funcs: functions::FunctionEnv,

    /// Runtime shell options.
    options: RuntimeOptions,

    /// State of managed jobs.
    /// TODO(serde): Need to warn somehow that jobs cannot be serialized.
    #[cfg_attr(feature = "serde", serde(skip))]
    jobs: jobs::JobManager,

    /// Shell aliases.
    aliases: Shared<Aliases>,

    /// The status of the last completed command.
    last_exit_status: u8,

    /// Tracks changes to `last_exit_status`. Assignment-only commands observe it
    /// to tell whether an expansion set a status (see `interp.rs`), so code that
    /// rolls back `$?` must roll this back too.
    last_exit_status_change_count: usize,

    /// The status of each of the commands in the last pipeline.
    last_pipeline_statuses: Vec<u8>,

    /// Whether a text that the shell ran names `PIPESTATUS`, or may name it further on.
    may_ask_statuses: bool,

    /// Whether `head` reads what the shell writes: it's a stage of a pipeline, and that's the next.
    is_read_briefly: bool,

    /// Clone depth from the original ancestor shell.
    depth: usize,

    /// How many of those copies bash doesn't count: `$BASH_SUBSHELL` leaves them out.
    uncounted: usize,

    /// Whether the shell counts once it runs a function or builtin: a simple command that is a
    /// stage of a pipeline has its words expanded before that.
    is_level_due: bool,

    /// The number the `\#` prompt escape shows: how many commands the shell has read itself.
    command_number: usize,

    /// Shell name
    name: Option<String>,

    /// Positional shell arguments (not including shell name).
    args: Shared<Vec<String>>,

    /// Shell version
    version: Option<String>,

    /// Detailed display string for the shell
    product_display_str: Option<String>,

    /// Function/script call stack.
    call_stack: crate::callstack::CallStack,

    /// Directory stack used by pushd et al.
    directory_stack: Shared<Vec<PathBuf>>,

    /// Programmable completion state.
    completion: Shared<crate::completion::State>,

    /// Shell built-in commands.
    #[cfg_attr(feature = "serde", serde(skip))]
    builtins: builtins::Registry<SE>,

    /// Shell program location cache.
    program_location_cache: pathcache::PathCache,

    /// The files that no pattern stands for.
    #[cfg_attr(feature = "serde", serde(skip))]
    ignored_files: IgnoredFiles,

    /// Last "SECONDS" captured time.
    last_stopwatch_time: std::time::SystemTime,

    /// Last "SECONDS" offset requested.
    last_stopwatch_offset: i64,

    /// Makes the numbers of `$RANDOM`.
    #[cfg_attr(feature = "serde", serde(skip))]
    random: crate::random::Random,

    /// Parser implementation to use.
    #[cfg_attr(feature = "serde", serde(skip))]
    parser_impl: crate::parser::ParserImpl,

    /// Key bindings for the shell, optionally implemented by an interactive shell.
    #[cfg_attr(feature = "serde", serde(skip))]
    key_bindings: Option<KeyBindingsHelper>,

    /// History of commands executed in the shell.
    history: Shared<crate::history::History>,
}

/// How a shell is left.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Leaving {
    /// It isn't, or a failure ends it.
    #[default]
    No,
    /// `exit` was called.
    AsTold,
    /// A program took its place.
    ForProgram,
}

impl<SE: extensions::ShellExtensions> Clone for Shell<SE> {
    fn clone(&self) -> Self {
        self.copy_with(self.jobs.for_subshell())
    }
}

impl<SE: extensions::ShellExtensions> Shell<SE> {
    /// Returns a copy of the shell for a subshell, as `clone` does. The copy takes room on the
    /// stack only while it's made, for a shell takes kilobytes and its subshells nest.
    #[inline(never)]
    #[must_use]
    pub fn to_subshell(&self) -> Box<Self> {
        Box::new(self.clone())
    }

    /// Returns a copy of the shell for a subshell that doesn't list this shell's jobs. As in
    /// bash, only a command or process substitution, and `jobs` as a stage of a pipeline, list
    /// them. The time it takes doesn't depend on how many jobs there are.
    #[inline(never)]
    #[must_use]
    pub fn to_subshell_without_jobs(&self) -> Box<Self> {
        Box::new(self.copy_with(self.jobs.for_subshell_without_jobs()))
    }

    /// Returns a copy of the shell for a subshell.
    ///
    /// # Arguments
    ///
    /// * `jobs` - The jobs the subshell knows.
    fn copy_with(&self, jobs: crate::jobs::JobManager) -> Self {
        Self {
            error_formatter: self.error_formatter.clone(),
            process_launcher: self.process_launcher.clone(),
            task_spawner: self.task_spawner.clone(),
            builtin_states: self.builtin_states.clone(),
            traps: self.traps.for_subshell(&self.options),
            loop_depth: self.loop_depth,
            command_text: self.command_text.clone(),
            scratch: crate::quick::Scratch::default(),
            outer_command_text: None,
            failed_at: None,
            misread_elements: Vec::new(),
            status_before_return: self.status_before_return,
            status_when_ended: None,
            has_logged_out: self.has_logged_out,
            is_starting: self.is_starting,
            is_in_parentheses: self.is_in_parentheses,
            takes_errors: self.takes_errors,
            leaving: Leaving::No,
            timers: Vec::new(),
            status_before_trap: self.status_before_trap,
            open_files: self.open_files.clone(),
            working_dir: self.working_dir.clone(),
            place: self.place.clone(),
            limits: self.limits.clone(),
            env: self.env.clone(),
            funcs: self.funcs.clone(),
            options: self.options.clone(),
            jobs,
            aliases: self.aliases.clone(),
            last_exit_status: self.last_exit_status,
            last_exit_status_change_count: self.last_exit_status_change_count,
            last_pipeline_statuses: self.last_pipeline_statuses.clone(),
            may_ask_statuses: self.may_ask_statuses,
            is_read_briefly: self.is_read_briefly,
            name: self.name.clone(),
            args: self.args.clone(),
            version: self.version.clone(),
            product_display_str: self.product_display_str.clone(),
            call_stack: {
                // Subshells must not inherit the parent's "currently handling signal X"
                // state; otherwise a trap handler that spawns a subshell would see itself
                // as already inside that handler and skip re-entrant delivery.
                let mut cs = self.call_stack.clone();
                cs.clear_active_trap_signals();
                cs.go_apart();
                cs
            },
            directory_stack: self.directory_stack.clone(),
            // A subshell of a completion function (e.g. `$(compgen ...)`) is in that
            // completion too. Like a forked subshell in bash, it changes only its own copy
            // (e.g. with `compopt`), which its parent doesn't see.
            completion: self.completion.clone(),
            builtins: self.builtins.clone(),
            program_location_cache: self.program_location_cache.clone(),
            ignored_files: self.ignored_files.clone(),
            last_stopwatch_time: self.last_stopwatch_time,
            last_stopwatch_offset: self.last_stopwatch_offset,
            // A subshell's numbers are its own, whatever its parent's seed.
            random: crate::random::Random::default(),
            parser_impl: self.parser_impl,
            key_bindings: self.key_bindings.clone(),
            history: self.history.clone(),
            depth: self.depth + 1,
            uncounted: self.uncounted,
            is_level_due: false,
            command_number: self.command_number,
        }
    }

    /// Has a new subshell not count as one.
    pub(crate) const fn leave_level_uncounted(&mut self) {
        self.uncounted += 1;
    }

    /// Has a new subshell count as one only from [`Self::count_level`] on.
    pub(crate) const fn count_level_later(&mut self) {
        self.leave_level_uncounted();
        self.is_level_due = true;
    }

    /// Counts the shell's own level, if that was put off.
    pub(crate) const fn count_level(&mut self) {
        if std::mem::replace(&mut self.is_level_due, false) {
            self.uncounted -= 1;
        }
    }

    /// Returns a copy of the shell that's a main shell itself, not a subshell of this one. A
    /// host that runs many command lines can keep one shell ready to make theirs from.
    #[must_use]
    pub fn to_main_shell(&self) -> Self {
        let mut shell = self.clone();
        (shell.depth, shell.uncounted) = (0, 0);
        shell.call_stack.stand_alone();
        shell.traps = self.traps.for_main_shell();
        shell
    }

    /// Returns what the shell holds the programs it starts to.
    pub const fn limits(&self) -> &crate::limits::Limits {
        &self.limits
    }

    /// Returns what the shell holds the programs it starts to, to be changed.
    pub const fn limits_mut(&mut self) -> &mut crate::limits::Limits {
        &mut self.limits
    }
}

impl<SE: extensions::ShellExtensions> AsRef<Self> for Shell<SE> {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl<SE: extensions::ShellExtensions> AsMut<Self> for Shell<SE> {
    fn as_mut(&mut self) -> &mut Self {
        self
    }
}

impl<SE: extensions::ShellExtensions> Shell<SE> {
    /// Returns a new shell instance created with the given options.
    /// Does *not* load any configuration files (e.g., bashrc).
    ///
    /// # Arguments
    ///
    /// * `options` - The options to use when creating the shell.
    pub(crate) fn new(options: CreateOptions<SE>) -> Result<Self, error::Error> {
        // Compute runtime options before moving fields out of `options`.
        let runtime_options = RuntimeOptions::defaults_from(&options);

        let has_no_dir = options.working_dir.is_none();
        let place = if has_no_dir {
            crate::sys::fs::Place::own()
        } else {
            crate::sys::fs::Place::default()
        };

        // Instantiate the shell with some defaults.
        let mut shell = Self {
            error_formatter: options.error_formatter,
            process_launcher: options.process_launcher,
            task_spawner: options.task_spawner,
            builtin_states: builtins::BuiltinStates::default(),
            open_files: openfiles::OpenFiles::new(),
            options: runtime_options,
            name: options.shell_name,
            args: options.shell_args.unwrap_or_default().into(),
            version: options.shell_version,
            product_display_str: options.shell_product_display_str,
            working_dir: crate::sys::fs::shell_path(
                options.working_dir.map_or_else(std::env::current_dir, Ok)?,
            ),
            place,
            builtins: options.builtins,
            parser_impl: options.parser,
            key_bindings: options.key_bindings,
            ..Self::default()
        };

        // Add in any open files provided.
        shell.open_files.update_from(options.fds.into_iter());

        // TODO(patterns): Without this a script that sets extglob will fail because we
        // parse the entire script with the same settings.
        shell.options.extended_globbing = true;

        // If requested, seed parameters from environment.
        if !options.do_not_inherit_env {
            wellknownvars::inherit_env_vars(&mut shell)?;
            if has_no_dir {
                wellknownvars::keep_name_of_working_dir(&mut shell);
            }
        }

        // If requested, set well-known variables.
        if !options.skip_well_known_vars {
            wellknownvars::init_well_known_vars(&mut shell)?;
        }

        // Set any provided variables.
        for (var_name, var_value) in options.vars {
            shell.env.set_global(var_name, var_value)?;
        }
        let is_posix = shell.options.posix_mode || shell.env.asks_for_posix();
        shell.set_posix_mode(is_posix)?;
        shell.note_ignored_files();

        Ok(shell)
    }
}

impl<SE: extensions::ShellExtensions> Shell<SE> {
    /// Counts a command that the shell read itself, which `\#` in a prompt shows. As in bash,
    /// those of functions, `eval`, sourced files and `-c` don't count.
    pub(crate) const fn count_command(&mut self) {
        self.command_number += 1;
    }

    /// Updates the currently executing command in the shell.
    pub fn set_current_cmd(&mut self, cmd: &impl brush_parser::ast::Node) {
        self.call_stack
            .set_current_pos(cmd.location().map(|span| span.start), cmd.line());
    }

    /// Has the pipeline that ran last be one of a single command.
    ///
    /// # Arguments
    ///
    /// * `status` - The command's status.
    pub(crate) fn set_only_pipeline_status(&mut self, status: u8) {
        self.last_pipeline_statuses.clear();
        self.last_pipeline_statuses.push(status);
    }

    /// Whether [`Self::set_text`] can set a variable.
    ///
    /// # Arguments
    ///
    /// * `name` - The variable's name, a valid one.
    pub fn takes_text(&self, name: &str) -> bool {
        self.env.is_plain_or_new(name)
    }

    /// Sets a variable to a text, as an assignment does. Returns whether that was all there is to
    /// it; if not, nothing has been done: the variable is an array, a reference or has an attribute.
    ///
    /// # Arguments
    ///
    /// * `name` - The variable's name, a valid one.
    /// * `text` - The text.
    pub fn set_text(&mut self, name: &str, text: &str) -> bool {
        let Some(value) = self.env.plain_or_new(name) else {
            return false;
        };
        value.clear();
        crate::rawbytes::append(value, text);
        true
    }

    /// Updates where the currently executing command is.
    ///
    /// # Arguments
    ///
    /// * `position` - Where it starts, if that's known.
    /// * `line` - The line it's said to be on.
    pub(crate) fn set_current_position(
        &mut self,
        position: Option<std::sync::Arc<crate::SourcePosition>>,
        line: Option<usize>,
    ) {
        self.call_stack.set_current_pos(position, line);
    }

    /// Updates `$_` as [`Self::update_last_arg_variable`] does, in the variable that is there if it
    /// can be.
    ///
    /// # Arguments
    ///
    /// * `last` - The last argument.
    pub(crate) fn set_last_argument(&mut self, last: &str) {
        if let Some((crate::env::EnvironmentScope::Global, var)) = self.env.get_own_mut("_")
            && !var.is_exported()
            && let Some(text) = var.text_mut()
        {
            text.clear();
            crate::rawbytes::append(text, last);
            return;
        }
        self.update_last_arg_variable(Some(last.to_owned()));
    }

    /// Updates the `$_` shell variable (last-argument of the previous simple
    /// command).
    ///
    /// Passes `Some(last_arg)` to record the last argument of the just-executed
    /// command, or `None` to clear `$_` (used for assignment-only statements,
    /// which bash treats as having no "last argument").
    ///
    /// The update is applied in-place so that attributes on `_` (notably
    /// `readonly`) are preserved: attempting to update a readonly `_` is a
    /// silent no-op, matching bash's observable stdout behavior.
    pub(crate) fn update_last_arg_variable(&mut self, last_arg: Option<String>) {
        // Bash refuses to update a readonly `_`, emitting an error to stderr
        // on each attempt. We silently skip the update here — the observable
        // stdout effect ($_ stays unchanged) matches bash; the missing stderr
        // diagnostics are harmless.
        if self
            .env
            .get_using_policy("_", crate::env::EnvironmentLookup::Anywhere)
            .is_some_and(|v| v.is_readonly())
        {
            return;
        }

        // Replace the variable entirely (fresh, non-exported). This matches
        // bash, which never exports `_` — even under `set -a` — and always
        // clears any previously-set attributes (except readonly, handled
        // above).
        let value = last_arg.unwrap_or_default();
        let _ = self
            .env
            .set_global("_", crate::variables::ShellVariable::new(value));
    }

    /// Captures the state the last command left behind; see [`SavedCommandStatus`].
    pub fn save_command_status(&self) -> SavedCommandStatus {
        SavedCommandStatus {
            exit_status: self.last_exit_status,
            exit_status_change_count: self.last_exit_status_change_count,
            pipeline_statuses: self.last_pipeline_statuses.clone(),
            last_arg: self.env_str("_").map(|value| value.into_owned()),
        }
    }

    /// Reapplies a snapshot, exit-status change counter included. Consumes it; `clone` it to
    /// put the same one back more than once, e.g. between successive hook functions.
    ///
    /// # Arguments
    ///
    /// * `saved` - The snapshot to restore.
    pub fn restore_command_status(&mut self, saved: SavedCommandStatus) {
        self.last_pipeline_statuses = saved.pipeline_statuses;
        // Assigned directly rather than through `set_last_exit_status`, which would bump
        // the change counter we're about to put back.
        self.last_exit_status = saved.exit_status;
        self.last_exit_status_change_count = saved.exit_status_change_count;
        match saved.last_arg {
            Some(last_arg) => self.update_last_arg_variable(Some(last_arg)),
            // `_` was unset when the snapshot was taken, so put it back that way. Unsetting
            // a readonly `_` fails; ignore that, as `update_last_arg_variable` does.
            None => _ = self.env.unset("_"),
        }
    }

    /// Applies errexit semantics to a result if enabled and appropriate. Returns whether it did.
    /// This should be called at "statement boundaries" where errexit should be checked.
    ///
    /// # Arguments
    ///
    /// * `result` - The execution result to potentially modify.
    pub const fn apply_errexit_if_enabled(&self, result: &mut ExecutionResult) -> bool {
        let applies = self.options.exit_on_nonzero_command_exit
            && !result.is_success()
            && result.is_normal_flow();
        if applies {
            result.next_control_flow = ExecutionControlFlow::ExitShell;
        }
        applies
    }

    /// Returns the keywords that are reserved by the shell, in the order bash lists them.
    pub(crate) fn get_keywords(&self) -> impl IntoIterator<Item = &'static str> {
        keywords::keywords(self.options.sh_mode)
    }

    /// Returns the launcher that starts the processes the shell runs.
    pub const fn process_launcher(&self) -> &SE::ProcessLauncher {
        &self.process_launcher
    }

    /// Returns the spawner that starts the tasks the shell runs concurrently with
    /// itself.
    pub const fn task_spawner(&self) -> &SE::TaskSpawner {
        &self.task_spawner
    }

    /// Checks if the given string is a keyword reserved in this shell.
    ///
    /// # Arguments
    ///
    /// * `s` - The string to check.
    pub fn is_keyword(&self, s: &str) -> bool {
        keywords::keywords(self.options.sh_mode).any(|keyword| keyword == s)
    }

    pub(crate) const fn last_exit_status_change_count(&self) -> usize {
        self.last_exit_status_change_count
    }

    pub(crate) const fn command_number(&self) -> usize {
        self.command_number
    }
}

/// Snapshot of the state the last command left behind: `$?`, `PIPESTATUS`, and `$_`.
///
/// Take one with [`Shell::save_command_status`] and put it back with
/// [`Shell::restore_command_status`] around anything the user didn't type -- a shell hook,
/// `PROMPT_COMMAND`, prompt expansion -- so it stays invisible to the next command.
#[derive(Clone, Debug)]
pub struct SavedCommandStatus {
    exit_status: u8,
    exit_status_change_count: usize,
    pipeline_statuses: Vec<u8>,
    last_arg: Option<String>,
}

#[inherent::inherent]
impl<SE: extensions::ShellExtensions> ShellState for Shell<SE> {
    /// Returns whether or not this shell is a subshell.
    pub fn is_subshell(&self) -> bool {
        self.depth > 0
    }

    /// Returns the last "SECONDS" captured time.
    pub fn last_stopwatch_time(&self) -> std::time::SystemTime {
        self.last_stopwatch_time
    }

    /// Returns the last "SECONDS" offset requested.
    pub fn last_stopwatch_offset(&self) -> i64 {
        self.last_stopwatch_offset
    }

    /// Has "SECONDS" count from now, and from the given number.
    pub fn restart_stopwatch(&mut self, offset: i64) {
        self.last_stopwatch_time = std::time::SystemTime::now();
        self.last_stopwatch_offset = offset;
    }

    /// Returns what makes the numbers of "RANDOM".
    pub fn random(&self) -> &crate::random::Random {
        &self.random
    }

    /// Returns the shell environment containing variables.
    pub fn env(&self) -> &ShellEnvironment {
        &self.env
    }

    /// Returns a mutable reference to the shell environment.
    pub fn env_mut(&mut self) -> &mut ShellEnvironment {
        &mut self.env
    }

    /// Returns the shell's runtime options.
    pub fn options(&self) -> &RuntimeOptions {
        &self.options
    }

    /// Returns a mutable reference to the shell's runtime options.
    pub fn options_mut(&mut self) -> &mut RuntimeOptions {
        &mut self.options
    }

    /// Returns the shell's aliases.
    pub fn aliases(&self) -> &Aliases {
        &self.aliases
    }

    /// Returns a mutable reference to the shell's aliases.
    pub fn aliases_mut(&mut self) -> &mut Aliases {
        &mut self.aliases
    }

    /// Returns the shell's job manager.
    pub fn jobs(&self) -> &jobs::JobManager {
        &self.jobs
    }

    /// Returns a mutable reference to the shell's job manager.
    pub fn jobs_mut(&mut self) -> &mut jobs::JobManager {
        &mut self.jobs
    }

    /// Returns the shell's trap handler configuration.
    pub fn traps(&self) -> &crate::traps::TrapHandlerConfig {
        &self.traps
    }

    /// Returns a mutable reference to the shell's trap handler configuration.
    pub fn traps_mut(&mut self) -> &mut crate::traps::TrapHandlerConfig {
        &mut self.traps
    }

    /// Returns the signals sent to the shell.
    pub fn signals(&self) -> &std::sync::Arc<crate::signals::Signals> {
        self.traps.signals()
    }

    /// Returns the number the shell is known by, `$BASHPID`: the process's ID, or for a
    /// subshell the number its host gives it, if it does.
    pub fn process_id(&self) -> i64 {
        use crate::extensions::TaskSpawner as _;

        let signals = self.signals();
        signals.id(|| {
            let of_subshell = if self.is_subshell() {
                self.task_spawner.subshell_id(signals)
            } else {
                None
            };
            of_subshell.unwrap_or_else(|| i64::from(std::process::id()))
        })
    }

    /// Returns the text of the command the shell is running: `$BASH_COMMAND`.
    pub fn command_text(&self) -> &str {
        &self.command_text
    }

    /// Returns how many loops `break` and `continue` can reach.
    pub fn loop_depth(&self) -> usize {
        self.loop_depth
    }

    /// Notes that the shell is about to return from a function or sourced script.
    pub fn note_return(&mut self) {
        self.status_before_return = self.last_exit_status;
    }

    /// Returns the status `exit` and `return` use when they're given none.
    pub fn status_to_leave_with(&self) -> u8 {
        self.status_before_trap.unwrap_or(self.last_exit_status)
    }

    /// Returns the shell's directory stack.
    pub fn directory_stack(&self) -> &[PathBuf] {
        &self.directory_stack
    }

    /// Returns a mutable reference to the shell's directory stack.
    pub fn directory_stack_mut(&mut self) -> &mut Vec<PathBuf> {
        &mut self.directory_stack
    }

    /// Returns the statuses of commands in the last pipeline.
    pub fn last_pipeline_statuses(&self) -> &[u8] {
        &self.last_pipeline_statuses
    }

    /// Returns a mutable reference to the statuses of commands in the last pipeline.
    pub fn last_pipeline_statuses_mut(&mut self) -> &mut Vec<u8> {
        &mut self.last_pipeline_statuses
    }

    /// Returns the shell's program location cache.
    pub fn program_location_cache(&self) -> &pathcache::PathCache {
        &self.program_location_cache
    }

    /// Returns where the shell found programs with the `PATH` it has now, if it found any.
    pub fn known_programs(&self) -> Option<pathcache::PathCache> {
        let path_var = self.env.get_str("PATH", self).unwrap_or_default();
        let is_current = self.program_location_cache.is_for(&path_var);
        is_current.then(|| self.program_location_cache.clone())
    }

    /// Returns a mutable reference to the shell's program location cache, without what was found
    /// with a `PATH` the shell no longer has.
    pub fn program_location_cache_mut(&mut self) -> &mut pathcache::PathCache {
        let path_var = self.env.get_str("PATH", self).unwrap_or_default();
        let is_current = self.program_location_cache.is_for(&path_var);
        if !is_current {
            let path_var = path_var.into_owned();
            self.program_location_cache.follow(&path_var);
        }
        &mut self.program_location_cache
    }

    /// Returns the shell's completion configuration.
    pub fn completion_config(&self) -> &crate::completion::Config {
        &self.completion.config
    }

    /// Returns a mutable reference to the shell's completion configuration.
    pub fn completion_config_mut(&mut self) -> &mut crate::completion::Config {
        &mut self.completion.config
    }

    /// Returns the shell's open files.
    pub fn open_files(&self) -> &openfiles::OpenFiles {
        &self.open_files
    }

    /// Returns a mutable reference to the shell's open files.
    pub fn open_files_mut(&mut self) -> &mut openfiles::OpenFiles {
        &mut self.open_files
    }

    /// Returns the *current* name of the shell ($0).
    /// Influenced by the current call stack.
    pub fn current_shell_name(&self) -> Option<Cow<'_, str>> {
        self.name.as_deref().map(|name| name.into())
    }

    /// Changes the name that the shell goes by, which is `$0`.
    ///
    /// # Arguments
    ///
    /// * `name` - The name.
    pub fn set_current_shell_name(&mut self, name: String) {
        self.name = Some(name);
    }

    /// Returns the current subshell depth, as `$BASH_SUBSHELL` has it; 0 is returned if this shell
    /// is not a subshell.
    pub fn depth(&self) -> usize {
        self.depth - self.uncounted
    }

    /// Returns the call stack for the shell.
    pub fn call_stack(&self) -> &crate::callstack::CallStack {
        &self.call_stack
    }

    /// Returns the shell's history. A shell that doesn't record its commands has one too, of what
    /// `history` puts there.
    pub fn history(&self) -> &crate::history::History {
        &self.history
    }

    /// Returns a mutable reference to the shell's history.
    pub fn history_mut(&mut self) -> &mut crate::history::History {
        &mut self.history
    }

    /// Returns the shell's official version string (if available).
    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    /// Returns the exit status of the last command executed in this shell.
    pub fn last_exit_status(&self) -> u8 {
        self.last_exit_status
    }

    /// Updates the last exit status, bumping `last_exit_status_change_count`. To *restore* a
    /// status rather than set one, use [`Self::restore_command_status`], which puts the
    /// counter back too.
    pub fn set_last_exit_status(&mut self, status: u8) {
        self.last_exit_status = status;
        self.last_exit_status_change_count += 1;
    }

    /// Returns the key bindings helper for the shell.
    pub fn key_bindings(&self) -> Option<&KeyBindingsHelper> {
        self.key_bindings.as_ref()
    }

    /// Sets the key bindings helper for the shell.
    pub fn set_key_bindings(&mut self, key_bindings: Option<KeyBindingsHelper>) {
        self.key_bindings = key_bindings;
    }

    /// Returns the shell's current working directory.
    pub fn working_dir(&self) -> &Path {
        &self.working_dir
    }

    /// Returns a mutable reference to the shell's current working directory.
    /// This is only accessible within the crate.
    pub(crate) fn working_dir_mut(&mut self) -> &mut PathBuf {
        &mut self.working_dir
    }

    /// Returns the product display name for this shell.
    pub fn product_display_str(&self) -> Option<&str> {
        self.product_display_str.as_deref()
    }
}

#[cfg(feature = "serde")]
fn default_error_formatter<EF: extensions::ErrorFormatter>() -> EF {
    EF::default()
}

#[cfg(feature = "serde")]
fn default_process_launcher<PL: extensions::ProcessLauncher>() -> PL {
    PL::default()
}

#[cfg(feature = "serde")]
fn default_task_spawner<TS: extensions::TaskSpawner>() -> TS {
    TS::default()
}

#[cfg(test)]
#[allow(clippy::panic_in_result_fn, reason = "assertions in a fallible test")]
mod tests {
    use super::*;

    /// `$_` round-trips through a snapshot, unset included, so an embedder that saves before
    /// running commands of its own gets back exactly what was there -- not an empty string.
    /// (The interactive loop can't reach the unset case: every command resets `$_`.)
    #[tokio::test]
    async fn saved_command_status_round_trips_last_arg() -> Result<(), error::Error> {
        let mut shell = Shell::builder()
            .profile(ProfileLoadBehavior::Skip)
            .rc(RcLoadBehavior::Skip)
            .build()
            .await?;

        shell.update_last_arg_variable(Some(String::from("saved")));
        let with_value = shell.save_command_status();

        shell.env.unset("_")?;
        let while_unset = shell.save_command_status();

        shell.restore_command_status(with_value);
        assert_eq!(shell.env_str("_").as_deref(), Some("saved"));

        shell.restore_command_status(while_unset);
        assert_eq!(shell.env_str("_"), None);

        Ok(())
    }

    #[tokio::test]
    async fn unset_env_str_contract_is_independent_of_ifs_default() -> Result<(), error::Error> {
        let mut shell = Shell::builder()
            .profile(ProfileLoadBehavior::Skip)
            .rc(RcLoadBehavior::Skip)
            .build()
            .await?;

        shell.env.set_global(
            "IFS",
            crate::ShellVariable::new(crate::ShellValue::Unset(
                crate::variables::ShellValueUnsetType::Untyped,
            )),
        )?;
        assert_eq!(shell.env_str("IFS").as_deref(), Some(""));
        assert_eq!(shell.ifs(), " \t\n");

        shell.env.set_global("IFS", crate::ShellVariable::new(""))?;
        assert_eq!(shell.env_str("IFS").as_deref(), Some(""));
        assert_eq!(shell.ifs(), "");

        Ok(())
    }
}
