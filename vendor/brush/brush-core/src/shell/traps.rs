//! Trap handling for the shell.

use std::sync::Arc;

use futures::future::BoxFuture;

use crate::{
    ExecutionControlFlow, ExecutionExitCode, ExecutionParameters, ExecutionResult, error,
    signals::{self, Taken},
    sys::signal::Signal,
    traps::TrapSignal,
};

impl<SE: crate::extensions::ShellExtensions> crate::Shell<SE> {
    /// Runs any exit steps for the shell.
    ///
    /// This currently includes running the traps of signals that arrived last, and the `EXIT`
    /// trap handler, if any. If one exits the shell, its exit status becomes the shell's last
    /// exit status.
    pub async fn on_exit(&mut self) -> Result<(), error::Error> {
        let params = self.default_exec_params();
        let status = self
            .run_last_traps(self.last_exit_status.into(), &params)
            .await;
        self.set_last_exit_status(status.into());
        Ok(())
    }

    /// Leaves the shell with a status, as `exit` does. Returns the result that has it end.
    ///
    /// The shell's last traps run at once, where the shell is: they see the variables and the
    /// arguments of the function that is left, and write where it writes, as in bash. There, what
    /// `-c` gives the shell is left first if it is not in a function. A login shell follows
    /// `~/.bash_logout` before them.
    ///
    /// # Arguments
    ///
    /// * `status` - The status.
    /// * `params` - Execution parameters to use for the handlers.
    pub async fn leave(
        &mut self,
        status: ExecutionExitCode,
        params: &ExecutionParameters,
    ) -> ExecutionResult {
        Box::pin(self.run_logout_file(params)).await;
        self.leaving = super::Leaving::AsTold;
        let is_left_first = self.runs_command_string() && !self.call_stack.in_function();
        let exit_code = if is_left_first {
            status
        } else {
            self.run_last_traps_once(status, params).await
        };
        ExecutionResult {
            exit_code,
            next_control_flow: ExecutionControlFlow::ExitShell,
            ..ExecutionResult::default()
        }
    }

    /// Keeps the status that the shell had before a command for its `EXIT` trap, if the signal that
    /// is ending the shell ended the command too: bash ends without waiting for the command.
    ///
    /// # Arguments
    ///
    /// * `before` - The status that the shell had before the command.
    /// * `status` - The status that the command came to.
    pub(crate) fn keep_status_when_ended(&mut self, before: u8, status: ExecutionExitCode) {
        let ending = self.signals().ending();
        if ending.is_some_and(|signal| {
            signal != TrapSignal::Signal(Signal::SIGINT)
                && u8::from(status) == signals::status_of(signal)
        }) {
            self.status_when_ended.get_or_insert(before);
        }
    }

    /// Notes that a program has taken the shell's place.
    pub const fn left_for_program(&mut self) {
        self.leaving = super::Leaving::ForProgram;
    }

    /// Does for a shell that ends because a command failed (`set -e`) what [`Self::leave`] does. If
    /// it isn't a subshell, it leaves its functions first, but its `EXIT` trap still sees which
    /// they were, and has the arguments of the last one, as in bash.
    ///
    /// # Arguments
    ///
    /// * `result` - The result of the command, which gets the status the shell ends with.
    /// * `params` - Execution parameters to use for the handlers.
    pub(crate) async fn leave_for_failure(
        &mut self,
        result: &mut ExecutionResult,
        params: &ExecutionParameters,
    ) {
        if !self.traps.handles(TrapSignal::Exit) {
            return;
        }
        if self.is_subshell() {
            result.exit_code = self.run_last_traps_once(result.exit_code, params).await;
        } else if self.call_stack.in_function() {
            self.failed_at = Some(self.call_stack.left());
        }
    }

    /// Runs what [`Self::run_last_traps`] does, if there's an `EXIT` trap that isn't running yet,
    /// so that it won't run again when the shell is done.
    ///
    /// # Arguments
    ///
    /// * `status` - The status the shell is done with.
    /// * `params` - Execution parameters to use for the handlers.
    pub(crate) async fn run_last_traps_once(
        &mut self,
        status: ExecutionExitCode,
        params: &ExecutionParameters,
    ) -> ExecutionExitCode {
        if !self.traps.handles(TrapSignal::Exit)
            || self.call_stack.is_trap_signal_active(TrapSignal::Exit)
        {
            return status;
        }
        if let Some(text) = self.outer_command_text.take() {
            self.command_text = text;
        }
        // What is timed is over before the trap runs.
        while let Some(timer) = self.timers.pop() {
            let _ = timer.report(self);
        }
        let status = self.run_last_traps(status, params).await;
        self.traps.remove_handlers(TrapSignal::Exit);
        status
    }

    /// Runs what's left to run when the shell is done with a status: the traps of signals
    /// that arrived last, and its `EXIT` trap. Returns the status the shell ends with.
    ///
    /// # Arguments
    ///
    /// * `exit_code` - The status the shell is done with.
    /// * `params` - Execution parameters to use for the handlers.
    pub(crate) fn run_last_traps<'a>(
        &'a mut self,
        mut exit_code: ExecutionExitCode,
        params: &'a ExecutionParameters,
    ) -> BoxFuture<'a, ExecutionExitCode> {
        // Boxed, since a handler may run subshells that come through here in turn.
        Box::pin(async move {
            let signals = Arc::clone(self.signals());
            if signals.ending().is_none() {
                self.set_last_exit_status(exit_code.into());
            }
            drop(signals.take_reports());

            // Only a handler that leaves the shell changes its status.
            if signals.has_pending()
                && let Ok(Some(result)) = self.run_pending_traps(params).await
            {
                exit_code = result.exit_code;
                self.set_last_exit_status(exit_code.into());
            }
            if let Some(status) = self.status_when_ended {
                self.set_last_exit_status(status);
            }

            let is_killed = signals.ended_by() == Some(TrapSignal::Signal(Signal::SIGKILL));
            if !is_killed && self.traps.handles(TrapSignal::Exit) {
                // From here on, a signal ends the shell for good.
                signals.set_handler(TrapSignal::Exit, None);
                let failed_at = self.failed_at.take();
                let outer = failed_at.map(|stack| std::mem::replace(&mut self.call_stack, stack));
                let result = signals
                    .run(self.invoke_trap_handler(TrapSignal::Exit, params))
                    .await;
                if let Some(outer) = outer {
                    self.call_stack = outer;
                }
                if let Ok(result) = result
                    && result.is_return_or_exit()
                {
                    exit_code = result.exit_code;
                }
                while signals.take(false).is_some() {}
            }

            // A shell that a signal ended has the status that says so, whatever its traps did.
            signals
                .ended_by()
                .map_or(exit_code, |signal| signals::status_of(signal).into())
        })
    }

    /// Runs the traps of the signals that have arrived. Returns how the shell goes on, where
    /// that's not with its next command: a handler left the shell, function or loop, or a
    /// signal without a handler ends the shell. Says first which signals ended which jobs.
    ///
    /// # Arguments
    ///
    /// * `params` - Execution parameters to use for the handlers.
    pub fn run_pending_traps<'a>(
        &'a mut self,
        params: &'a ExecutionParameters,
    ) -> BoxFuture<'a, Result<Option<ExecutionResult>, error::Error>> {
        Box::pin(async move {
            const CHLD: TrapSignal = TrapSignal::Signal(Signal::SIGCHLD);

            for job in self.signals().take_reports() {
                self.tell_of_ending(&job, params);
            }

            // The end of what the handler for children runs doesn't have it run once more, there
            // or right after: bash gets to it when the next child ends.
            let mut leaves_children = self.call_stack().is_trap_signal_active(CHLD);
            while let Some(taken) = self.signals().take(leaves_children) {
                match taken {
                    Taken::Ends(signal) => {
                        self.status_when_ended.get_or_insert(self.last_exit_status);
                        return Ok(Some(signals::ended(signal)));
                    }
                    Taken::Runs(signal, times) => {
                        leaves_children |= signal == CHLD;
                        for _ in 0..times {
                            let result = self.invoke_trap_handler(signal, params).await?;
                            if !result.is_normal_flow() {
                                return Ok(Some(result));
                            }
                        }
                    }
                }
            }
            Ok(None)
        })
    }

    /// See [`crate::signals::Signals::child_ended`].
    pub(crate) fn note_child_ended(&self) {
        self.signals().child_ended();
    }

    /// Notes the command the shell is about to run, for `$BASH_COMMAND`, with the commands of
    /// its substitutions as they were written. The `DEBUG` trap comes next: see
    /// [`Self::run_debug_trap`].
    ///
    /// # Arguments
    ///
    /// * `command` - The command.
    pub(crate) fn note_command(&mut self, command: impl std::fmt::Display) {
        use std::fmt::Write as _;

        // In a trap, it stays the command that the trap came after.
        if !self.call_stack.is_in_trap_handler() {
            self.command_text.clear();
            let _ = write!(self.command_text, "{command:#}");
        }
    }

    /// Notes a `( … )` that the shell is about to run, as [`Self::note_command`] does: bash's
    /// `$BASH_COMMAND` is that only with a trap for `ERR`.
    ///
    /// # Arguments
    ///
    /// * `command` - The command.
    /// * `is_negated` - Whether a `!` stands before its pipeline.
    pub(crate) fn note_subshell(&mut self, command: &brush_parser::ast::Command, is_negated: bool) {
        if self.traps.has_trap(TrapSignal::Err) {
            let sign = if is_negated { "! " } else { "" };
            self.note_command(format_args!("{sign}{command:#}"));
        }
    }

    /// Notes the command the shell is about to run, as [`Self::note_command`] does, by its text.
    ///
    /// # Arguments
    ///
    /// * `text` - The text.
    pub(crate) fn note_command_text(&mut self, text: &str) {
        if !self.call_stack.is_in_trap_handler() {
            self.command_text.clear();
            self.command_text.push_str(text);
        }
    }

    /// Runs the `DEBUG` trap, if any, before a command. Returns the result to go on with in
    /// place of the command's, where the command isn't to run: the handler left the shell,
    /// function or loop, or failed with the option `extdebug` on.
    ///
    /// # Arguments
    ///
    /// * `params` - Execution parameters to use for the handler.
    pub(crate) async fn run_debug_trap(
        &mut self,
        params: &ExecutionParameters,
    ) -> Result<Option<ExecutionResult>, error::Error> {
        /// The status that has the function the command is in return.
        const RETURNS: u8 = 2;

        if !self.traps.handles(TrapSignal::Debug) {
            return Ok(None);
        }
        let result = Box::pin(self.invoke_trap_handler(TrapSignal::Debug, params)).await?;
        if !result.is_normal_flow() {
            return Ok(Some(result));
        }
        if !self.options.enable_debugger || result.is_success() {
            return Ok(None);
        }

        let status = u8::from(result.exit_code);
        if status != RETURNS || !(self.in_function() || self.in_sourced_script()) {
            return Ok(Some(ExecutionResult::success()));
        }
        let mut result = ExecutionResult::new(status);
        result.next_control_flow = ExecutionControlFlow::ReturnFromFunctionOrScript;
        Ok(Some(result))
    }

    /// Runs the `RETURN` trap, if any, at the end of a function or sourced script. Returns the
    /// result that takes the place of the function's or script's, where the handler exits the
    /// shell or returns a status of its own.
    ///
    /// # Arguments
    ///
    /// * `result` - The result of the function or script.
    /// * `body` - The body of the function: the handler runs where that starts, unless a `return`
    ///   ended the function.
    /// * `params` - Execution parameters to use for the handler.
    pub(crate) async fn run_return_trap(
        &mut self,
        result: &ExecutionResult,
        body: Option<&brush_parser::ast::CompoundCommand>,
        params: &ExecutionParameters,
    ) -> Result<Option<ExecutionResult>, error::Error> {
        if result.is_exit() || !self.traps.handles(TrapSignal::Return) {
            return Ok(None);
        }

        // The handler sees the status before the `return`, as in bash.
        let status = self.last_exit_status;
        if matches!(
            result.next_control_flow,
            ExecutionControlFlow::ReturnFromFunctionOrScript
        ) {
            self.last_exit_status = self.status_before_return;
        } else if let Some(body) = body {
            self.set_current_cmd(body);
        }
        let trap_result = self.invoke_trap_handler(TrapSignal::Return, params).await;
        self.last_exit_status = status;

        let trap_result = trap_result?;
        Ok(trap_result.is_return_or_exit().then_some(trap_result))
    }

    /// Invokes the handler registered for `signal`, if any.
    ///
    /// * **Per-signal recursion guard** — each trap guards against its own self-recursion, but
    ///   different traps *can* fire from within each other's handlers (matching bash semantics).
    ///
    /// * **Inheritance** — a function or subshell that doesn't inherit a trap doesn't have it
    ///   registered; see [`crate::traps::TrapHandlerConfig`].
    ///
    /// * **`$?` preservation** — `last_exit_status` is saved before and restored after the handler
    ///   runs so the trap does not clobber the status that triggered it.
    ///
    /// # Arguments
    ///
    /// * `signal`: Signal to run handler for.
    ///
    /// * `params`: Execution parameters to use for handler.
    pub(crate) async fn invoke_trap_handler(
        &mut self,
        signal: TrapSignal,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        // Per-trap self-recursion guard: don't re-enter a trap that is
        // already being handled. Different traps *can* fire from each
        // other's handlers (e.g. ERR inside EXIT, EXIT inside ERR), and a
        // signal's trap from its own, where that sends the signal again.
        if !matches!(signal, TrapSignal::Signal(_))
            && self.call_stack().is_trap_signal_active(signal)
        {
            return Ok(ExecutionResult::success());
        }

        // Don't fire traps that have been explicitly suppressed (e.g. DEBUG
        // during programmable completion).
        if self.call_stack().is_trap_delivery_suppressed() {
            return Ok(ExecutionResult::success());
        }

        // A handler without a command ignores its signal.
        let Some(handler) = self
            .traps
            .get_handler(signal)
            .filter(|handler| !handler.command.is_empty())
            .cloned()
        else {
            return Ok(ExecutionResult::success());
        };

        let mut params = params.clone();
        params.stay_in_process_group();

        let source_info = crate::SourceInfo {
            source: match signal {
                TrapSignal::Exit => "exit trap",
                TrapSignal::Debug => "debug trap",
                TrapSignal::Err => "error trap",
                TrapSignal::Return => "return trap",
                _ => "trap",
            }
            .to_owned(),
            ..handler.source_info.clone()
        };

        // A handler that doesn't parse says so once what comes before has run, and changes nothing.
        if self.parse_string(handler.command.as_str()).is_err() {
            let result = self
                .enter_trap_handler(signal, Some(&handler))
                .run_string(&handler.command, &source_info, &params)
                .await?;
            let is_last = matches!(signal, TrapSignal::Exit);
            return Ok(if is_last || result.is_normal_flow() {
                ExecutionResult::success()
            } else {
                result
            });
        }

        // The guard leaves the handler, restoring `$?`, once this finishes -- or is cancelled.
        self.enter_trap_handler(signal, Some(&handler))
            .run_string(&handler.command, &handler.source_info, &params)
            .await
    }
}
