//! Call stack management for the shell.

use crate::{callstack, env, error, functions, namedoptions, options, trace_categories, traps};

/// How often a function, `eval` or `.` may run itself unless something else is asked for: more
/// often than bash has room for on the usual stack, so that only what never ends is told so.
const MOST_NESTED: usize = 7_000;

/// How many subshells may be in one another: each has a copy of the shell.
const MOST_SUBSHELLS: usize = 1_000;

impl<SE: crate::extensions::ShellExtensions> crate::Shell<SE> {
    /// Returns whether or not the shell is actively executing in a sourced script.
    pub fn in_sourced_script(&self) -> bool {
        self.call_stack.in_sourced_script()
    }

    /// Returns whether or not the shell is actively executing in a shell function.
    pub const fn in_function(&self) -> bool {
        self.call_stack.in_function()
    }

    /// Updates the shell's internal tracking state to reflect that a new interactive
    /// session is being started.
    pub fn start_interactive_session(&mut self) -> Result<(), error::Error> {
        self.call_stack.push_interactive_session();
        Ok(())
    }

    /// Updates the shell's internal tracking state to reflect that the current
    /// interactive session is ending.
    pub fn end_interactive_session(&mut self) -> Result<(), error::Error> {
        if self
            .call_stack
            .current_frame()
            .is_none_or(|frame| !frame.frame_type.is_interactive_session())
        {
            return Err(error::ErrorKind::NotInInteractiveSession.into());
        }

        self.call_stack.pop();

        Ok(())
    }

    /// Updates the shell's internal tracking state to reflect that command
    /// string mode is being started.
    pub fn start_command_string_mode(&mut self) {
        self.options.command_string_mode = true;
        self.call_stack.push_command_string();
    }

    /// Returns whether the shell runs what it was given with `-c`, and isn't a subshell.
    pub(crate) fn runs_command_string(&self) -> bool {
        !self.is_subshell() && self.is_in_command_string()
    }

    /// Returns whether an error that ends the shell leads bash back to where it runs what it was
    /// given with `-c`: nothing that a subshell runs takes the error before.
    pub(crate) fn fails_as_command_string(&self) -> bool {
        !self.takes_errors && self.is_in_command_string()
    }

    /// Returns whether what the shell was given with `-c` runs, in a subshell too.
    fn is_in_command_string(&self) -> bool {
        let is_command_string =
            |frame: &crate::callstack::Frame| frame.frame_type.is_command_string();
        self.call_stack.iter().any(is_command_string)
    }

    /// Updates the shell's internal tracking state to reflect that command
    /// string mode is ending.
    pub fn end_command_string_mode(&mut self) -> Result<(), error::Error> {
        if self
            .call_stack
            .current_frame()
            .is_none_or(|frame| !frame.frame_type.is_command_string())
        {
            return Err(error::ErrorKind::NotExecutingCommandString.into());
        }

        self.call_stack.pop();

        Ok(())
    }

    /// Enters a trap handler for `signal` on the shell, until the returned guard is dropped.
    /// Leaving it restores `$?` and `PIPESTATUS`, so the handler doesn't change the status that triggered it.
    pub(crate) fn enter_trap_handler(
        &mut self,
        signal: crate::traps::TrapSignal,
        handler: Option<&crate::traps::TrapHandler>,
    ) -> ShellGuard<'_, SE> {
        let last_exit_status = self.last_exit_status;
        let status_before_trap = self.status_before_trap;
        let pipeline_statuses = self.last_pipeline_statuses.clone();
        if !matches!(signal, traps::TrapSignal::Debug) {
            self.status_before_trap = Some(last_exit_status);
        }
        self.call_stack.push_trap_handler(signal, handler);
        let frames = self.call_stack.depth();
        ShellGuard::new(
            self,
            Leave::TrapHandler {
                frames,
                last_exit_status,
                status_before_trap,
                pipeline_statuses,
            },
        )
    }

    /// Enters a script on the shell, until the returned guard is dropped.
    pub(crate) fn enter_script(
        &mut self,
        call_type: callstack::ScriptCallType,
        source_info: &crate::SourceInfo,
        args: impl IntoIterator<Item = String>,
    ) -> ShellGuard<'_, SE> {
        // A sourced script doesn't run the `DEBUG` trap for its commands, unless that's traced.
        let (suspended, text) = match call_type {
            callstack::ScriptCallType::Source => (
                self.traps
                    .suspend(&[traps::TrapSignal::Debug], &self.options),
                Some(self.keep_command_text()),
            ),
            callstack::ScriptCallType::Run => (vec![], None),
        };
        self.call_stack.push_script(call_type, source_info, args);
        let frames = self.call_stack.depth();
        let leave = Leave::Script {
            frames,
            suspended,
            text,
        };
        ShellGuard::new(self, leave)
    }

    /// Notes the command being run as the one that gives the shell more commands. Returns what
    /// [`Self::restore_command_text`] needs once they have run.
    fn keep_command_text(&mut self) -> CommandText {
        let text = self.command_text.clone();
        let is_outermost = self.outer_command_text.is_none();
        if is_outermost {
            self.outer_command_text = Some(text.clone());
        }
        CommandText { text, is_outermost }
    }

    /// Has `$BASH_COMMAND` be what it was before the commands that a command gave the shell.
    ///
    /// # Arguments
    ///
    /// * `kept` - What [`Self::keep_command_text`] returned before them.
    fn restore_command_text(&mut self, kept: CommandText) {
        self.command_text = kept.text;
        if kept.is_outermost {
            self.outer_command_text = None;
        }
    }

    /// Refuses one more text given to `eval` by another, where that's too many.
    pub(crate) fn check_text_nesting(&self) -> Result<(), error::Error> {
        if self.call_stack.text_depth() < MOST_NESTED {
            return Ok(());
        }
        let kind = error::ErrorKind::MaxEvalNesting(MOST_NESTED);
        Err(error::Error::from(kind).abandoning_command())
    }

    /// Refuses to run more commands where they're nested too deeply, whatever it is that nests.
    pub(crate) fn check_nesting(&self) -> Result<(), error::Error> {
        if self.depth <= MOST_SUBSHELLS && !brush_parser::stack::is_spent() {
            return Ok(());
        }
        let error = error::Error::from(error::ErrorKind::NestedTooDeeply);
        Err(error.abandoning_command())
    }

    /// Refuses one more script sourced by another, where that's too many.
    ///
    /// # Arguments
    ///
    /// * `path` - The script, as it's named.
    pub(crate) fn check_script_nesting(&self, path: &std::path::Path) -> Result<(), error::Error> {
        if self.call_stack.script_source_depth() < MOST_NESTED {
            return Ok(());
        }
        let name = path.to_string_lossy().into_owned();
        let kind = error::ErrorKind::MaxSourceNesting(name, MOST_NESTED);
        Err(error::Error::from(kind).abandoning_command())
    }

    /// Enters a text of commands that starts where the shell is now, for the lines of its commands,
    /// until the returned guard is dropped.
    ///
    /// # Arguments
    ///
    /// * `is_part` - Whether the text is a part of the current command, as a substitution is.
    pub(crate) fn enter_text(&mut self, is_part: bool) -> ShellGuard<'_, SE> {
        let outer = self.call_stack.enter_text(is_part);
        let text = (!is_part).then(|| self.keep_command_text());
        ShellGuard::new(self, Leave::Text(outer, text))
    }

    /// Enters a loop on the shell, which `break` and `continue` then reach, until the returned
    /// guard is dropped.
    ///
    /// # Arguments
    ///
    /// * `line` - The line that the shell goes by in the loop, if that isn't the one it went by.
    pub(crate) fn enter_loop(&mut self, line: Option<usize>) -> ShellGuard<'_, SE> {
        let depth = self.loop_depth;
        self.loop_depth += 1;
        let line_around = self.line_around();
        self.call_stack.go_by_line(line.or(line_around));
        ShellGuard::new(self, Leave::Loop { depth, line_around })
    }

    /// Has the shell go by a line between simple commands until the returned guard is dropped.
    ///
    /// # Arguments
    ///
    /// * `line` - The line.
    pub(crate) fn enter_line(&mut self, line: Option<usize>) -> ShellGuard<'_, SE> {
        let around = self.line_around();
        self.call_stack.go_by_line(line.or(around));
        ShellGuard::new(self, Leave::Line { around })
    }

    /// Returns the line that the shell goes by, in what the current frame runs.
    fn line_around(&self) -> Option<usize> {
        self.call_stack.current_frame()?.line_around
    }

    /// Enters a call to the shell function `name` on the shell, with its own scope for local
    /// variables, until the returned guard is dropped.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the function being entered.
    /// * `function` - The function being entered.
    /// * `args` - The arguments being passed to the function.
    pub(crate) fn enter_function(
        &mut self,
        name: &str,
        function: &functions::Registration,
        args: impl IntoIterator<Item = String>,
    ) -> Result<ShellGuard<'_, SE>, error::Error> {
        let most = self
            .env
            .most_nested_functions()
            .or(self.options.max_function_call_depth)
            .unwrap_or(MOST_NESTED);
        if self.call_stack.function_call_depth() >= most {
            let kind = error::ErrorKind::MaxFunctionNesting(name.to_owned(), most);
            return Err(error::Error::from(kind).abandoning_command());
        }

        if tracing::enabled!(target: trace_categories::FUNCTIONS, tracing::Level::DEBUG) {
            let depth = self.call_stack.function_call_depth();
            let prefix = repeated_char_str(' ', depth);
            tracing::debug!(target: trace_categories::FUNCTIONS, "Entering func [depth={depth}]: {prefix}{name}");
        }

        let inherited: &[_] = if function.is_traced() {
            &[traps::TrapSignal::Err]
        } else {
            &[
                traps::TrapSignal::Debug,
                traps::TrapSignal::Err,
                traps::TrapSignal::Return,
            ]
        };
        let suspended = self.traps.suspend(inherited, &self.options);
        self.call_stack.push_function(name, function, args);
        self.env.push_function_scope();
        let leave = Leave::Function {
            frames: self.call_stack.depth(),
            scopes: self.env.scope_depth(),
            loop_depth: std::mem::take(&mut self.loop_depth),
            suspended,
        };

        Ok(ShellGuard::new(self, leave))
    }

    /// Has the options `set` changes be those of now again once the current function ends.
    pub fn make_options_local(&mut self) {
        let options = self.options.clone();
        if let Some(frame) = self.call_stack.current_function_mut() {
            frame.outer_options.get_or_insert_with(|| Box::new(options));
        }
    }

    /// Enters a new variable scope on the shell, until the returned guard is dropped.
    pub(crate) fn enter_scope(&mut self, scope: env::EnvironmentScope) -> ShellGuard<'_, SE> {
        self.env.push_scope(scope);
        let scopes = self.env.scope_depth();
        ShellGuard::new(self, Leave::Scope { scopes, scope })
    }

    /// Blocks the delivery of traps until the returned guard is dropped. Blocks nest: traps
    /// are delivered again only once every block is dropped.
    pub(crate) const fn block_trap_delivery(&mut self) -> ShellGuard<'_, SE> {
        self.call_stack.acquire_trap_delivery_block();
        ShellGuard::new(self, Leave::TrapBlock)
    }

    /// Returns the *current* positional arguments for the shell ($1 and beyond).
    /// Influenced by the current call stack.
    pub fn current_shell_args(&self) -> &[String] {
        let frame = self.call_stack.parameters();
        frame.map_or(&self.args, |frame| &frame.args)
    }

    /// Returns a mutable reference to *current* positional parameters for the shell
    /// ($1 and beyond).
    pub fn current_shell_args_mut(&mut self) -> &mut Vec<String> {
        let frame = self.call_stack.parameters_mut();
        frame.map_or(&mut self.args, |frame| &mut frame.args)
    }

    /// Sets the *current* positional parameters, as `set` does. What a sourced script sets that
    /// has some of its own stays set after it, unless it's a function that reads it.
    ///
    /// # Arguments
    ///
    /// * `args` - The parameters.
    pub fn set_current_shell_args(&mut self, args: Vec<String>) {
        let is_in_function = self.call_stack.in_function();
        if let Some(frame) = self.call_stack.parameters_mut()
            && !is_in_function
        {
            frame.parameters = callstack::Parameters::OwnAndOuter;
        }
        *self.current_shell_args_mut() = args;
    }
}

fn repeated_char_str(c: char, count: usize) -> String {
    (0..count).map(|_| c).collect()
}

/// Guards something entered on a shell -- a function call, a script, a trap handler, a
/// variable scope, or a block on trap delivery -- and leaves it when dropped: when
/// whatever runs in it returns, fails, or is cancelled (its future dropped, as when the
/// user hits Ctrl-C during completion).
///
/// It dereferences to the shell, for running whatever's entered.
pub(crate) struct ShellGuard<'a, SE: crate::extensions::ShellExtensions> {
    shell: &'a mut crate::Shell<SE>,
    leave: Leave,
}

/// `$BASH_COMMAND` before the commands that a command gave the shell.
#[derive(Debug)]
struct CommandText {
    text: String,
    /// Whether that command was itself not among such.
    is_outermost: bool,
}

/// What a [`ShellGuard`] leaves when it's dropped, with how deep the call stack (`frames`)
/// and variable scopes (`scopes`) were once it was entered.
#[derive(Debug)]
enum Leave {
    Function {
        frames: usize,
        scopes: usize,
        loop_depth: usize,
        /// The traps the function doesn't inherit.
        suspended: Vec<(traps::TrapSignal, traps::TrapHandler)>,
    },
    Script {
        frames: usize,
        /// The traps the script doesn't inherit.
        suspended: Vec<(traps::TrapSignal, traps::TrapHandler)>,
        text: Option<CommandText>,
    },
    /// The frame of a script has been left, but its traps haven't been put back.
    ScriptTraps(Vec<(traps::TrapSignal, traps::TrapHandler)>),
    Loop {
        depth: usize,
        line_around: Option<usize>,
    },
    /// What has a line of its own that the shell went by.
    Line {
        around: Option<usize>,
    },
    TrapHandler {
        frames: usize,
        last_exit_status: u8,
        status_before_trap: Option<u8>,
        pipeline_statuses: Vec<u8>,
    },
    Scope {
        scopes: usize,
        scope: env::EnvironmentScope,
    },
    TrapBlock,
    Text(Option<callstack::OuterText>, Option<CommandText>),
    /// It has been left.
    Nothing,
}

impl<'a, SE: crate::extensions::ShellExtensions> ShellGuard<'a, SE> {
    const fn new(shell: &'a mut crate::Shell<SE>, leave: Leave) -> Self {
        Self { shell, leave }
    }
}

impl<SE: crate::extensions::ShellExtensions> std::ops::Deref for ShellGuard<'_, SE> {
    type Target = crate::Shell<SE>;

    fn deref(&self) -> &Self::Target {
        self.shell
    }
}

impl<SE: crate::extensions::ShellExtensions> std::ops::DerefMut for ShellGuard<'_, SE> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.shell
    }
}

impl<SE: crate::extensions::ShellExtensions> ShellGuard<'_, SE> {
    /// Returns whether this guard's frame is on top of the call stack, `depth` frames deep.
    fn frame_on_top(&self, depth: usize, is_expected: fn(&callstack::FrameType) -> bool) -> bool {
        let stack = &self.shell.call_stack;
        stack.depth() == depth
            && stack
                .current_frame()
                .is_some_and(|frame| is_expected(&frame.frame_type))
    }

    /// Pops this guard's frame if it's on top, `depth` frames deep; returns whether it was.
    fn pop_frame(&mut self, depth: usize, is_expected: fn(&callstack::FrameType) -> bool) -> bool {
        let on_top = self.frame_on_top(depth, is_expected);
        if on_top {
            self.shell.call_stack.pop();
        }
        on_top
    }

    /// Pops this guard's variable scope if it's on top, `depth` scopes deep; returns whether
    /// it was.
    fn pop_scope(&mut self, depth: usize, scope_type: env::EnvironmentScope) -> bool {
        self.shell.env.scope_depth() == depth && self.shell.env.pop_scope(scope_type).is_ok()
    }

    /// Has the options `set` changes be those given again, and those POSIX mode brought in be as
    /// they were.
    /// @param outer: the options.
    fn restore_options(&mut self, outer: &options::RuntimeOptions) -> Result<(), error::Error> {
        let leaves_posix = self.shell.options.posix_mode && !outer.posix_mode;
        for option in namedoptions::options(namedoptions::ShellOptionKind::SetO).iter() {
            let value = option.definition.get(outer);
            option.definition.set(&mut self.shell.options, value);
        }
        if leaves_posix {
            let options = &mut self.shell.options;
            options.expand_aliases = outer.expand_aliases;
            options.shift_verbose = outer.shift_verbose;
            options.interactive_comments = outer.interactive_comments;
            options.source_builtin_searches_path = outer.source_builtin_searches_path;
            options.command_subst_inherits_errexit = outer.command_subst_inherits_errexit;
        }
        self.shell.set_posix_mode(outer.posix_mode)
    }

    /// Leaves the frame of a script, and keeps the traps it doesn't inherit suspended until the
    /// guard is dropped.
    pub(crate) fn leave_script_frame(&mut self) {
        if let Leave::Script {
            frames,
            suspended,
            text,
        } = std::mem::replace(&mut self.leave, Leave::Nothing)
        {
            if !self.pop_script(frames, text) {
                self.report_imbalance();
            }
            self.leave = Leave::ScriptTraps(suspended);
        }
    }

    /// Pops the frame of a script if it's on top, `depth` frames deep; returns whether it was.
    /// Parameters that `set` gave the script stay set.
    fn pop_script(&mut self, depth: usize, text: Option<CommandText>) -> bool {
        if let Some(text) = text {
            self.shell.restore_command_text(text);
        }
        let frame = self.shell.call_stack.current_frame_mut();
        let set = frame
            .filter(|frame| frame.parameters == callstack::Parameters::OwnAndOuter)
            .map(|frame| std::mem::take(&mut frame.args));
        let left = self.pop_frame(depth, callstack::FrameType::is_script);
        if let Some(args) = set {
            *self.shell.current_shell_args_mut() = args;
        }
        left
    }

    /// Reports that what ran in this guard didn't leave everything it entered.
    fn report_imbalance(&self) {
        tracing::error!(
            "shell state out of balance: call stack {} deep, {} variable scopes",
            self.shell.call_stack.depth(),
            self.shell.env.scope_depth()
        );
    }
}

impl<SE: crate::extensions::ShellExtensions> Drop for ShellGuard<'_, SE> {
    fn drop(&mut self) {
        // Whatever was entered on top of this has been left already, since its guard
        // borrowed this one; so unless something left the shell out of balance, what this
        // entered is on top. If it isn't, report that and pop nothing, rather than risk
        // popping something else.
        let left = match std::mem::replace(&mut self.leave, Leave::Nothing) {
            Leave::Function {
                frames,
                scopes,
                loop_depth,
                suspended,
            } => {
                self.shell.loop_depth = loop_depth;
                self.shell.traps.restore(suspended);

                // Pop the frame and its scope together, or neither.
                let left = self.frame_on_top(frames, callstack::FrameType::is_function)
                    && self.pop_scope(scopes, env::EnvironmentScope::Local);
                if left
                    && let Some(frame) = self.shell.call_stack.pop()
                    && let callstack::FrameType::Function(call) = frame.frame_type
                {
                    if let Some(outer) = &frame.outer_options {
                        if let Err(error) = self.restore_options(outer) {
                            tracing::error!("options not put back: {error}");
                        }
                    }
                    if tracing::enabled!(target: trace_categories::FUNCTIONS, tracing::Level::DEBUG)
                    {
                        let depth = self.shell.call_stack.function_call_depth();
                        let prefix = repeated_char_str(' ', depth);
                        tracing::debug!(target: trace_categories::FUNCTIONS, "Exiting func  [depth={depth}]: {prefix}{}", call.function_name);
                    }
                }
                left
            }
            Leave::Script {
                frames,
                suspended,
                text,
            } => {
                self.shell.traps.restore(suspended);
                self.pop_script(frames, text)
            }
            Leave::ScriptTraps(suspended) => {
                self.shell.traps.restore(suspended);
                true
            }
            Leave::Loop { depth, line_around } => {
                self.shell.loop_depth = depth;
                self.shell.call_stack.go_by_line(line_around);
                true
            }
            Leave::Line { around } => {
                self.shell.call_stack.go_by_line(around);
                true
            }
            Leave::TrapHandler {
                frames,
                last_exit_status,
                status_before_trap,
                pipeline_statuses,
            } => {
                self.shell.last_exit_status = last_exit_status;
                self.shell.last_pipeline_statuses = pipeline_statuses;
                self.shell.status_before_trap = status_before_trap;
                self.pop_frame(frames, callstack::FrameType::is_trap_handler)
            }
            Leave::Scope { scopes, scope } => self.pop_scope(scopes, scope),
            Leave::TrapBlock => {
                let blocked = self.shell.call_stack.is_trap_delivery_suppressed();
                self.shell.call_stack.release_trap_delivery_block();
                blocked
            }
            Leave::Text(outer, text) => {
                self.shell.call_stack.leave_text(outer);
                if let Some(text) = text {
                    self.shell.restore_command_text(text);
                }
                true
            }
            Leave::Nothing => true,
        };

        if !left {
            self.report_imbalance();
        }
    }
}

#[cfg(test)]
#[allow(clippy::panic_in_result_fn, reason = "assertions in a fallible test")]
mod tests {
    use super::*;

    /// Guards pop nothing -- not even part of what they entered -- if what ran in them left
    /// the call stack or variable scopes out of balance (as a buggy builtin could).
    #[tokio::test]
    async fn guards_pop_nothing_when_out_of_balance() -> Result<(), error::Error> {
        let mut shell = crate::Shell::builder()
            .profile(crate::ProfileLoadBehavior::Skip)
            .rc(crate::RcLoadBehavior::Skip)
            .build()
            .await?;
        let params = shell.default_exec_params();
        let result = shell
            .run_string("f() { :; }", &crate::SourceInfo::default(), &params)
            .await?;
        assert!(result.is_success());
        let f = shell
            .funcs()
            .get("f")
            .cloned()
            .ok_or_else(|| error::ErrorKind::FunctionNotFound("f".into()))?;
        let frames = shell.call_stack.depth();
        let scopes = shell.env.scope_depth();

        // A function whose scope has another left on top of it.
        let mut function = shell.enter_function("f", &f, std::iter::empty())?;
        function.env_mut().push_scope(env::EnvironmentScope::Local);
        drop(function);
        assert_eq!(shell.call_stack.depth(), frames + 1);
        assert_eq!(shell.env.scope_depth(), scopes + 2);

        // A script whose frame was replaced by another.
        let mut script = shell.enter_script(
            callstack::ScriptCallType::Source,
            &crate::SourceInfo::default(),
            std::iter::empty(),
        );
        script.call_stack.pop();
        script.start_command_string_mode();
        drop(script);
        assert_eq!(shell.call_stack.depth(), frames + 2);

        Ok(())
    }
}
