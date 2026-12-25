//! I/O support for shell instances.

use std::io::Write;

use crate::{arithmetic::Misread, error, extensions, ioutils, openfiles::OpenFile, rawbytes};

/// How often the first character of `$PS4` is shown more than once at most.
const MOST_NESTING_SHOWN: usize = 98;

impl<SE: extensions::ShellExtensions> crate::Shell<SE> {
    /// Returns a value that can be used to write to the shell's currently configured
    /// standard output stream using `write!` et al.
    pub fn stdout(&self) -> impl std::io::Write + 'static {
        self.open_files
            .try_stdout()
            .cloned()
            .unwrap_or_else(|| ioutils::ClosedDescriptor.into())
    }

    /// Returns a value that can be used to write to the shell's currently configured
    /// standard error stream using `write!` et al.
    pub fn stderr(&self) -> impl std::io::Write + 'static {
        self.open_files
            .try_stderr()
            .cloned()
            .unwrap_or_else(|| ioutils::ClosedDescriptor.into())
    }

    /// Outputs `set -x` style trace output for a command. Intentionally does not return
    /// a result or error to avoid risk that a caller treats an error as fatal. Tracing
    /// failure should generally always be ignored to avoid interfering with execution
    /// flows.
    ///
    /// # Arguments
    ///
    /// * `command` - The command to trace.
    pub(crate) async fn trace_command<S: AsRef<str>>(
        &mut self,
        params: &crate::interp::ExecutionParameters,
        command: S,
    ) {
        // Expand the PS4 prompt variable to get our prefix; any error it reports goes to the
        // command's stderr, as in bash.
        let mut prefix = self
            .as_mut()
            .expand_prompt_var("PS4", "", params)
            .await
            .unwrap_or_default();

        // Its first character is there once more for each text that the command is in.
        if let Some(first) = prefix.chars().next() {
            let nesting = self.call_stack.nesting().min(MOST_NESTING_SHOWN);
            prefix.insert_str(0, &first.to_string().repeat(nesting));
        }

        // Resolve which file descriptor to use for tracing. We default to stderr,
        // but if BASH_XTRACEFD is set and refers to a valid file descriptor, use that instead.
        let trace_file = if let Some((_, xtracefd_var)) = self.env.get("BASH_XTRACEFD")
            && let Ok(fd) = xtracefd_var
                .value()
                .to_cow_str(self)
                .parse::<super::ShellFd>()
            && let Some(file) = self.open_files.try_fd(fd)
        {
            Some(file.clone())
        } else {
            params.try_stderr(self)
        };

        // If we have a valid trace file, write to it.
        if let Some(mut trace_file) = trace_file {
            let line = std::format!("{prefix}{}\n", command.as_ref());
            let _ = trace_file.write_all(&rawbytes::encode(&line));
        }
    }

    /// Shows an assignment that a built-in makes, if the shell shows what it runs.
    ///
    /// # Arguments
    ///
    /// * `params` - The parameters of the command.
    /// * `name` - The variable.
    /// * `value` - What it's given.
    /// * `append` - Whether that's added to its value.
    pub async fn trace_assignment(
        &mut self,
        params: &crate::interp::ExecutionParameters,
        name: &str,
        value: &str,
        append: bool,
    ) {
        if self.options.print_commands_and_arguments {
            let op = if append { "+=" } else { "=" };
            let value = crate::escape::quote_for_tracing(value);
            self.trace_command(params, std::format!("{name}{op}{value}"))
                .await;
        }
    }

    /// Displays the given error to the user, using the shell's error display mechanisms, unless
    /// it has been shown before.
    ///
    /// # Arguments
    ///
    /// * `file_table` - The open file table to use for any file descriptor references.
    /// * `err` - The error to display.
    pub fn display_error(
        &self,
        file: &mut impl std::io::Write,
        err: &error::Error,
    ) -> Result<(), error::Error> {
        use crate::extensions::ErrorFormatter as _;
        if err.is_reported() {
            return Ok(());
        }
        let str = self.error_formatter.format_error(err, self);
        write!(file, "{str}")?;

        Ok(())
    }

    /// Returns what stands before a message; see [`crate::extensions::ErrorFormatter::place`].
    ///
    /// # Arguments
    ///
    /// * `line` - The line of what the shell runs, if that isn't the one of what runs now.
    pub fn place(&self, line: Option<usize>) -> String {
        use crate::extensions::ErrorFormatter as _;
        self.error_formatter.place(self, line)
    }

    /// Writes a message to the standard error, with where it's about before it.
    ///
    /// # Arguments
    ///
    /// * `params` - The parameters of what the message is from.
    /// * `line` - The line of what the shell runs, if that isn't the one of what runs now.
    /// * `message` - The message.
    pub fn complain(
        &self,
        params: &crate::ExecutionParameters,
        line: Option<usize>,
        message: std::fmt::Arguments<'_>,
    ) {
        if let Some(mut file) = params.try_stderr(self) {
            let text = std::format!("{}{message}\n", self.place(line));
            let _ = file.write_all(text.as_bytes());
        }
    }

    /// Says that a signal ended a command or a job.
    ///
    /// # Arguments
    ///
    /// * `job` - What it ended.
    /// * `params` - The parameters of what comes next, or of the command.
    pub(crate) fn tell_of_ending(
        &self,
        job: &crate::endings::EndedJob,
        params: &crate::ExecutionParameters,
    ) {
        use crate::extensions::ErrorFormatter as _;
        if let Some(mut file) = params.try_stderr(self) {
            let _ = file.write_all(self.error_formatter.ending(self, job).as_bytes());
        }
    }

    /// Reports an error where the standard error goes, if anywhere.
    pub(crate) fn report_error(&self, file: Option<OpenFile>, err: &error::Error) {
        if let Some(mut file) = file {
            let _ = self.display_error(&mut file, err);
        }
    }

    /// Tells of the elements that an expression has just read or assigned to though there are no
    /// such ones.
    ///
    /// # Arguments
    ///
    /// * `params` - The parameters of the command that it's of.
    /// * `command` - That command's name, if it's one for expressions.
    pub(crate) fn tell_of_misread_elements(
        &mut self,
        params: &crate::ExecutionParameters,
        command: Option<&str>,
    ) {
        if self.misread_elements.is_empty() {
            return;
        }
        let (command, colon) = command.map_or(("", ""), |command| (command, ": "));
        for misread in std::mem::take(&mut self.misread_elements) {
            match misread {
                Misread::Subscript(element) => {
                    self.complain(params, None, format_args!("{element}: bad array subscript"));
                }
                Misread::Name(name) => self.complain(
                    params,
                    None,
                    format_args!("{command}{colon}`{name}': not a valid identifier"),
                ),
            }
        }
    }

    /// Reports the error that ends a command where that command sent its errors, and returns it
    /// as reported.
    ///
    /// # Arguments
    ///
    /// * `params` - The command's parameters.
    /// * `err` - The error.
    pub(crate) fn reported_to(
        &self,
        params: &crate::ExecutionParameters,
        err: error::Error,
    ) -> error::Error {
        self.report_error(params.try_stderr(self), &err);
        err.reported()
    }

    /// Reports the error that a simple command ended with, and returns what comes of it: a result,
    /// or that error again if it ends more than the command.
    ///
    /// # Arguments
    ///
    /// * `file` - The command's standard error, if it's open.
    /// * `err` - The error.
    pub(crate) fn failed_command(
        &self,
        file: Option<OpenFile>,
        err: error::Error,
    ) -> Result<crate::ExecutionResult, error::Error> {
        self.report_error(file, &err);
        if err.abandons_command() {
            return Err(err.reported());
        }
        Ok(err.into_result(self))
    }

    /// Leaves the loops the parent of a new subshell is in: `break` and `continue` in it can't
    /// reach them. A command substitution still takes a `break` meant for them, and ends.
    pub(crate) const fn leave_loops(&mut self) {
        self.loop_depth = 0;
    }

    /// Ends a subshell (a `( … )` command, or a pipeline stage that runs in a
    /// shell of its own) with its body's result, returning what leaves it:
    /// its exit status, and nothing else. An error is reported on the
    /// subshell's standard error, if it's open, and its exit code is the
    /// status. The result also says which signal ended the subshell, if one did.
    /// Whatever else the result would do to a shell (exit it, return
    /// from a function, break a loop) ends the subshell alone.
    ///
    /// The subshell's own `EXIT` trap runs first, with the traps of signals that arrived and
    /// haven't run yet, and may change the status.
    ///
    /// # Arguments
    ///
    /// * `result` - The result of the subshell's body.
    /// * `params` - Execution parameters of the subshell.
    pub(crate) async fn end_subshell(
        &mut self,
        result: Result<crate::ExecutionResult, error::Error>,
        params: &crate::ExecutionParameters,
    ) -> crate::ExecutionResult {
        let mut ended = crate::ExecutionResult::default();
        let mut exit_code = match result {
            Ok(result) => {
                let exit_code = result.exit_code;
                ended = result;
                exit_code
            }
            Err(error) => {
                if let Some(mut stderr) = params.try_stderr(self) {
                    let _ = self.display_error(&mut stderr, &error);
                }
                crate::ExecutionExitCode::from(&error)
            }
        };
        if self.signals().has_pending() || self.traps.handles(crate::traps::TrapSignal::Exit) {
            exit_code = self.run_last_traps(exit_code, params).await;
        }
        if let Some(signal) = self.signals().ended_by() {
            ended.ended_by = i32::try_from(signal).ok();
            ended.pid = self.signals().known_id();
            ended.has_dumped_core = false;
        }
        crate::ExecutionResult {
            exit_code,
            next_control_flow: crate::ExecutionControlFlow::Normal,
            ..ended
        }
    }
}
