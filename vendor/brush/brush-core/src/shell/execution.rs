//! Execution support for shell.

use brush_parser::ast::SourceLocation as _;
use std::io::Write as _;
use std::path::Path;

use super::session::Prompts;
use crate::{
    ExecutionControlFlow, ExecutionParameters, ExecutionResult, ProcessGroupPolicy, SourceInfo,
    arithmetic::Evaluatable as _,
    callstack, error,
    interp::{Execute as _, InPlace},
    openfiles::OpenFile,
    reading::Lines,
};

/// How much of a script file is read at once.
const SCRIPT_BUFFER: usize = 8 * 1024;

/// A script to run.
enum Script<'a> {
    /// A program parsed already.
    Parsed(&'a brush_parser::ast::Program),
    /// The text of a file, whose commands are read as they're run.
    Text(Box<brush_parser::ProgramReader<Box<dyn std::io::BufRead + Send>>>),
}

/// What a program that is read command by command is to the shell.
#[derive(Clone, Copy)]
pub(super) enum Origin<'a> {
    /// Text that the shell's own program has it run.
    Text,
    /// The shell's own program, which the history is of.
    Program,
    /// The shell's own program as someone gives it, who is prompted for each command.
    Typed(&'a Prompts),
}

impl<SE: crate::extensions::ShellExtensions> crate::Shell<SE> {
    /// Returns the default execution parameters for this shell.
    pub fn default_exec_params(&self) -> ExecutionParameters {
        let mut params = ExecutionParameters::default();

        params.process_group_policy = self.process_group_policy();
        params.follows_job_control = true;

        params
    }

    /// Returns the parameters of the next command, given those of the one before it: `set -m`
    /// and `set +m` count from there on.
    ///
    /// # Arguments
    ///
    /// * `params` - The parameters so far.
    pub(crate) fn next_params(&self, params: &ExecutionParameters) -> ExecutionParameters {
        let mut params = params.clone();
        params.ends_shell = false;
        params.in_place = InPlace::No;
        if params.follows_job_control {
            params.process_group_policy = self.process_group_policy();
        }
        params
    }

    /// Has the program that the command about to run starts be at the level (`SHLVL`) that the
    /// shell was started at, as one that takes the shell's place in bash is.
    ///
    /// # Arguments
    ///
    /// * `params` - The parameters of the command.
    /// * `counts_own` - Whether a level set for the command alone is the shell's here.
    pub fn count_no_level(
        &mut self,
        params: &crate::ExecutionParameters,
        counts_own: bool,
    ) -> Result<(), error::Error> {
        let policy = if counts_own {
            crate::env::EnvironmentLookup::Anywhere
        } else {
            crate::env::EnvironmentLookup::OnlyInGlobal
        };
        let level = self.env.get_using_policy("SHLVL", policy);
        if level.is_some_and(crate::ShellVariable::is_readonly) {
            let refused = error::ErrorKind::ReadonlyVariable("SHLVL".to_owned());
            self.report_error(params.try_stderr(self), &refused.into());
            return Ok(());
        }
        let text = level.and_then(crate::ShellVariable::text);
        let level = crate::wellknownvars::level(self, text.unwrap_or_default(), -1);
        let mut level = crate::ShellVariable::new(level.to_string());
        level.export();
        let scope = crate::env::EnvironmentScope::Command;
        self.env.add("SHLVL", level, scope)
    }

    /// Returns whether `PIPESTATUS` may be read: a text that the shell ran names it, or one that it
    /// reads as it goes may do so further on.
    pub const fn may_ask_statuses(&self) -> bool {
        self.may_ask_statuses
    }

    /// Returns whether who reads what the shell writes is likely to want its beginning only: what
    /// is found first is worth more then than to be done with all sooner.
    pub const fn is_read_briefly(&self) -> bool {
        self.is_read_briefly
    }

    /// Notes which stage of a pipeline reads what the shell writes.
    ///
    /// # Arguments
    ///
    /// * `next` - The stage.
    pub(crate) fn note_reader(&mut self, next: &brush_parser::ast::Command) {
        use brush_parser::ast::Command;
        self.is_read_briefly = matches!(next, Command::Simple(simple)
            if simple.word_or_name.as_ref().is_some_and(|word| word.value == "head"));
    }

    /// Notes whether a text that the shell is to run names `PIPESTATUS`.
    ///
    /// # Arguments
    ///
    /// * `text` - The text.
    pub(crate) fn look_for_statuses(&mut self, text: &str) {
        self.may_ask_statuses |= text.contains("PIPESTATUS");
    }

    /// Whether the shell runs a `( … )`, or a coprocess.
    pub const fn is_in_parentheses(&self) -> bool {
        self.is_in_parentheses
    }

    /// Sets the shell's limit on a resource. A shell that's all there is to its process is ended by
    /// the system where bash would be: once it has used up its time, or written too large a file.
    ///
    /// # Arguments
    ///
    /// * `resource` - The system's number of the resource (`RLIMIT_…`).
    /// * `limit` - The limit.
    pub fn limit_resource(
        &mut self,
        resource: i32,
        limit: crate::limits::Limit,
    ) -> std::io::Result<()> {
        use crate::extensions::ProcessLauncher as _;

        self.limits_mut().set_resource(resource, limit)?;
        if !self.is_subshell()
            && self.process_launcher().replaces_process()
            && crate::sys::limits::is_enforced_by_signal(resource)
        {
            crate::sys::limits::set_process_limit(resource, limit)?;
        }
        Ok(())
    }

    /// Returns whether a program may take the place of the shell in its process if the shell has no
    /// command left to run: nobody waits for more from the shell, and nothing else runs in there.
    pub(crate) fn may_be_replaced(&self) -> bool {
        use crate::extensions::ProcessLauncher as _;

        let launcher = self.process_launcher();
        crate::sys::commands::REPLACES_IN_PROCESS
            && !self.is_subshell()
            && !self.options.interactive
            && !self.options.enable_job_control
            && !self.traps.has_commands()
            && !self.signals().has_pending()
            && self.jobs.jobs.is_empty()
            && launcher.gives_way()
            && !launcher.has_work()
    }

    /// Returns where programs run: in groups of their own under job control.
    const fn process_group_policy(&self) -> ProcessGroupPolicy {
        if self.options.enable_job_control {
            ProcessGroupPolicy::NewProcessGroup
        } else {
            ProcessGroupPolicy::SameProcessGroup
        }
    }

    /// Source the given file as a shell script, returning the execution result.
    ///
    /// # Arguments
    ///
    /// * `path` - The path to the file to source.
    /// * `args` - The arguments to pass to the script as positional parameters.
    /// * `params` - Execution parameters.
    pub async fn source_script<S: Into<String>, P: AsRef<Path>, I: Iterator<Item = S>>(
        &mut self,
        path: P,
        args: I,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        self.parse_and_execute_script_file(
            path.as_ref(),
            args,
            params,
            callstack::ScriptCallType::Source,
        )
        .await
    }

    /// Source an already parsed program, as [`Self::source_script`] sources a file: in a
    /// script's call frame, with `args` as its positional parameters. A library sourced by
    /// many scripts then needs parsing only once.
    ///
    /// Parsing is the caller's job. A parse error never reaches this function, so it is not
    /// reported as fatal the way [`Self::source_script`] reports one. The program also keeps
    /// the [`Self::parser_options`] it was parsed with (e.g., extended globbing), so a cache
    /// of parsed programs should be keyed on them.
    ///
    /// # Arguments
    ///
    /// * `program` - The parsed program to run.
    /// * `source_info` - Where the program came from, for its call frame and errors.
    /// * `args` - The arguments to pass to the script as positional parameters.
    /// * `params` - Execution parameters.
    pub async fn source_program<S: Into<String>, I: Iterator<Item = S>>(
        &mut self,
        program: &brush_parser::ast::Program,
        source_info: &crate::SourceInfo,
        args: I,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        self.run_in_script_frame(
            callstack::ScriptCallType::Source,
            source_info,
            args,
            Script::Parsed(program),
            params,
        )
        .await
    }

    /// Parse and execute the given file as a shell script, returning the execution result.
    ///
    /// # Arguments
    ///
    /// * `path` - The path to the file to source.
    /// * `args` - The arguments to pass to the script as positional parameters.
    /// * `params` - Execution parameters.
    /// * `call_type` - The type of script call being made.
    async fn parse_and_execute_script_file<
        S: Into<String>,
        P: AsRef<Path>,
        I: Iterator<Item = S>,
    >(
        &mut self,
        path: P,
        args: I,
        params: &ExecutionParameters,
        call_type: callstack::ScriptCallType,
    ) -> Result<ExecutionResult, error::Error> {
        let path = path.as_ref();
        tracing::debug!("sourcing: {}", path.display());

        let is_sourced = matches!(call_type, callstack::ScriptCallType::Source);
        if is_sourced {
            self.check_script_nesting(path)?;
        }

        let mut options = std::fs::File::options();
        options.read(true);

        let opened_file: OpenFile = self.open_file(&options, path, params).map_err(|e| {
            // Windows says of a folder only that access to it is denied.
            let name = path.to_string_lossy().into_owned();
            if self.absolute_path(path).is_dir() {
                error::ErrorKind::ScriptIsADirectory(name)
            } else {
                error::ErrorKind::FailedSourcingFile(name, e)
            }
        })?;

        if opened_file.is_dir() {
            let name = path.to_string_lossy().into_owned();
            return Err(error::ErrorKind::ScriptIsADirectory(name).into());
        }

        // What a script gets through a pipe is read no further than its commands go: the rest
        // may be for them to read, as with `bash /dev/stdin`.
        let opened_file: Box<dyn std::io::Read + Send> = if opened_file.is_regular_file() {
            Box::new(opened_file)
        } else {
            Box::new(Lines::new(opened_file))
        };
        let source_info = crate::SourceInfo::from(path.to_owned());
        let mut decoder = crate::rawbytes::Decoder::new(opened_file);
        let text: Box<dyn std::io::BufRead + Send> = if is_sourced {
            // Read whole, as by bash: the file can change while it runs, and scripts that source
            // each other deeply don't keep one open each.
            let mut text = vec![];
            std::io::Read::read_to_end(&mut decoder, &mut text)?;
            self.look_for_statuses(&String::from_utf8_lossy(&text));
            Box::new(std::io::Cursor::new(text))
        } else {
            Box::new(std::io::BufReader::with_capacity(SCRIPT_BUFFER, decoder))
        };
        let script = Script::Text(Box::new(brush_parser::ProgramReader::new(text)));

        self.run_in_script_frame(call_type, &source_info, args, script, params)
            .await
    }

    /// Runs a script's program in a new call frame for the script, as every way of running
    /// a script file or a parsed program as a script does: enters the frame, runs the
    /// program (or reports why it failed to parse), reports any error, and ends the
    /// script's `return` at the script's boundary.
    ///
    /// # Arguments
    ///
    /// * `call_type` - The type of script call being made.
    /// * `source_info` - Where the script came from, for its call frame and errors.
    /// * `args` - The arguments to pass to the script as positional parameters.
    /// * `script` - The script itself.
    /// * `params` - Execution parameters.
    async fn run_in_script_frame<S: Into<String>, I: Iterator<Item = S>>(
        &mut self,
        call_type: callstack::ScriptCallType,
        source_info: &crate::SourceInfo,
        args: I,
        script: Script<'_>,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        let is_sourced = matches!(call_type, callstack::ScriptCallType::Source);
        let mut shell = self.enter_script(call_type, source_info, args.map(Into::into));
        let mut result = match script {
            Script::Parsed(program) => {
                shell
                    .run_parsed_result(Ok(program), source_info, params)
                    .await?
            }
            Script::Text(mut commands) if is_sourced => {
                shell
                    .run_commands(&mut commands, source_info, params, Origin::Text)
                    .await?
            }
            Script::Text(mut commands) => {
                // What a signal ends is the commands: the shell's last traps still run then.
                let signals = std::sync::Arc::clone(shell.signals());
                let commands =
                    shell.run_commands(&mut commands, source_info, params, Origin::Program);
                signals.run(commands).await?
            }
        };

        if is_sourced {
            // The trap is one of those who sourced the script.
            shell.leave_script_frame();
            if let Some(leaves) = shell.run_return_trap(&result, None, params).await? {
                return Ok(leaves);
            }
        } else {
            // The shell ends with the script: its last traps are still the script's.
            let status = if result.is_exit() {
                result.exit_code
            } else {
                shell.last_exit_status().into()
            };
            result.exit_code = shell.run_last_traps_once(status, params).await;
            shell.set_last_exit_status(result.exit_code.into());
        }
        drop(shell);

        // A `return` that ended the script has been used up at the script's boundary. All
        // other control flow is preserved.
        if matches!(
            result.next_control_flow,
            ExecutionControlFlow::ReturnFromFunctionOrScript
        ) {
            result.next_control_flow = ExecutionControlFlow::Normal;
        }

        Ok(result)
    }

    /// Executes the given string as a shell program, returning the resulting exit status.
    ///
    /// # Arguments
    ///
    /// * `command` - The command to execute.
    /// * `source_info` - Information about the source of the command text.
    /// * `params` - Execution parameters.
    pub async fn run_string<S: Into<String>>(
        &mut self,
        command: S,
        source_info: &crate::SourceInfo,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        let command = super::parsing::program_text(command.into());
        let options = self.parser_options();
        self.look_for_statuses(&command);

        // Only the last command is one that the shell may end with.
        let is_apart = params.ends_shell || params.in_place != InPlace::No;
        let before = is_apart.then(|| self.next_params(params));
        let before = before.as_ref().unwrap_or(params);

        // Mostly, all of it can be parsed at once, and is the next time too.
        let mut count = 0;
        if self.substituted_aliases().is_none()
            && !self.options.print_shell_input_lines
            && let Ok(program) = self.parse_string(command.as_str())
            && program.unended_here_docs.is_empty()
        {
            let mut result = ExecutionResult::success();
            loop {
                let Some(command) = program.complete_commands.get(count) else {
                    return Ok(result);
                };
                count += 1;
                let is_last = count == program.complete_commands.len();
                let params = if is_last { params } else { before };
                let end = command.location().map(|span| span.end.line);
                self.call_stack.go_by_line(end);
                result = self.run_complete_command(command, params).await?;
                if !result.is_normal_flow() {
                    return Ok(result);
                }
                if self.substituted_aliases().is_some()
                    || self.options.print_shell_input_lines
                    || self.parser_options() != options
                {
                    break;
                }
            }
            if count == program.complete_commands.len() {
                return Ok(result);
            }
        }

        let mut commands = brush_parser::ProgramReader::new(command.as_bytes());
        for _ in 0..count {
            let _ = commands.next_command(&options, None);
        }
        self.run_commands(&mut commands, source_info, before, Origin::Text)
            .await
    }

    /// Runs commands given as a text by one that is running, as `eval` does. Their lines are counted
    /// from that one's.
    ///
    /// # Arguments
    ///
    /// * `commands` - The commands.
    /// * `params` - Execution parameters.
    pub async fn run_text<S: Into<String>>(
        &mut self,
        commands: S,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        self.check_text_nesting()?;
        let source_info = SourceInfo {
            source: "eval".to_owned(),
            ..self.call_stack.current_pos_as_source_info()
        };
        let mut shell = self.enter_text(false);
        shell.run_string(commands, &source_info, params).await
    }

    /// Runs commands of the history that `fc` changed: each is written to the standard error, and
    /// becomes the history's last, before it's run.
    ///
    /// # Arguments
    ///
    /// * `commands` - The commands.
    /// * `params` - Execution parameters.
    pub async fn run_edited(
        &mut self,
        commands: &str,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        self.check_text_nesting()?;
        let options = &mut self.options;
        let are_written = std::mem::replace(&mut options.print_shell_input_lines, true);
        let are_recorded = std::mem::replace(&mut options.enable_command_history, true);
        let number = self.command_number;
        let mut commands = brush_parser::ProgramReader::new(commands.as_bytes());
        let source_info = SourceInfo::from("(history)");
        let result = self
            .enter_text(false)
            .run_commands(&mut commands, &source_info, params, Origin::Program)
            .await;
        self.command_number = number;
        self.options.print_shell_input_lines = are_written;
        self.options.enable_command_history = are_recorded;
        result
    }

    /// Runs the commands of a program as they're read, up to one that ends it, and returns the
    /// last one's result. A syntax error ends it too.
    ///
    /// # Arguments
    ///
    /// * `commands` - Reads the commands.
    /// * `source_info` - Where the program comes from.
    /// * `params` - Execution parameters.
    /// * `origin` - What the program is to the shell.
    pub(super) async fn run_commands<R: std::io::BufRead + Send>(
        &mut self,
        commands: &mut brush_parser::ProgramReader<R>,
        source_info: &crate::SourceInfo,
        params: &ExecutionParameters,
        origin: Origin<'_>,
    ) -> Result<ExecutionResult, error::Error> {
        let is_recorded = !matches!(origin, Origin::Text);
        let is_typed = matches!(origin, Origin::Typed(_));
        // What comes after a command isn't read before that is run.
        self.may_ask_statuses |= is_recorded;
        let mut result = ExecutionResult::success();
        loop {
            if let Origin::Typed(prompts) = origin
                && let Some(left) = Box::pin(self.renew_prompts(prompts, params)).await
            {
                return Ok(left);
            }
            let options = self.parser_options();
            let command = commands.next_command(&options, self.substituted_aliases());
            if is_typed && self.take_interrupt() {
                commands.start_over();
                continue;
            }
            let Some(command) = command else {
                break;
            };
            self.call_stack.go_by_line(Some(commands.last_line()));
            if is_recorded {
                self.count_command();
            }
            if is_recorded && self.options.enable_command_history {
                let lines = String::from_utf8_lossy(commands.lines()).into_owned();
                self.add_to_history(lines.trim_end_matches('\n'))?;
            }
            if self.options.print_shell_input_lines {
                let lines = commands.lines();
                let mut stderr = params.stderr(self);
                let _ = stderr.write_all(&crate::rawbytes::restore(lines));
                if !lines.is_empty() && !lines.ends_with(b"\n") {
                    let _ = stderr.write_all(b"\n");
                }
            }
            if command.is_err() {
                self.report_unended_here_docs(&commands.take_unended_here_docs(), params);
            }
            let is_error = command.is_err();
            let is_in_array = matches!(command, Err(brush_parser::ParseError::InArray(_)));
            let ends_shell =
                matches!(command, Err(brush_parser::ParseError::InSubstitution(_))) || is_in_array;
            if is_typed {
                let signals = std::sync::Arc::clone(self.signals());
                let run = Box::pin(self.run_parsed_result(command, source_info, params));
                result = signals.run(run).await?;
                if self.take_interrupt() {
                    result = ExecutionResult::new(130);
                    commands.start_over();
                } else if is_error {
                    commands.go_on();
                }
            } else {
                result = self.run_parsed_result(command, source_info, params).await?;
                if is_in_array && !self.is_subshell() && !self.options.posix_mode {
                    // As in bash, only the rest of the line isn't run.
                    commands.go_on();
                    result = ExecutionResult::general_error();
                    self.set_last_exit_status(result.exit_code.into());
                } else if ends_shell && !self.options.interactive {
                    result = self.end_at_misread_text(origin, is_in_array);
                }
            }
            if !result.is_normal_flow() {
                break;
            }
        }
        Ok(result)
    }

    /// Ends the shell at an error in a `$(…)` or an array of the text that it runs, with bash's
    /// statuses.
    ///
    /// # Arguments
    ///
    /// * `origin` - What the text is to the shell.
    /// * `is_in_array` - Whether the error is in an array.
    fn end_at_misread_text(&mut self, origin: Origin<'_>, is_in_array: bool) -> ExecutionResult {
        let status = if self.runs_command_string() {
            127
        } else if matches!(origin, Origin::Program) && !self.is_subshell() && !is_in_array {
            2
        } else {
            1
        };
        self.set_last_exit_status(status);
        ExecutionResult {
            next_control_flow: ExecutionControlFlow::ExitShell,
            ..ExecutionResult::new(status)
        }
    }

    /// The aliases to substitute in what the shell reads, if there are any.
    fn substituted_aliases(&self) -> Option<&std::collections::HashMap<String, String>> {
        (self.options.expand_aliases && !self.aliases.is_empty()).then_some(&self.aliases)
    }

    /// Warns of the here-documents that the end of a program's text cut short.
    ///
    /// # Arguments
    ///
    /// * `docs` - The here-documents.
    /// * `params` - The execution parameters of what runs the program.
    fn report_unended_here_docs(
        &self,
        docs: &[brush_parser::ast::UnendedHereDocument],
        params: &ExecutionParameters,
    ) {
        for doc in docs {
            let shown = brush_parser::ast::UnendedHereDocument {
                line: self.call_stack.line_in_source(doc.line),
                ..doc.clone()
            };
            self.complain(
                params,
                Some(doc.last_line),
                format_args!("warning: {shown}"),
            );
        }
    }

    /// Executes the given command, provided to a shell executable on the command
    /// line (i.e., via `-c`).
    ///
    /// It is expected that the shell will not be used for any further execution
    /// after this command; this function will perform any necessary shell exit
    /// handling.
    ///
    /// # Arguments
    ///
    /// * `command` - The command to execute.
    pub async fn run_dash_c_command<S: Into<String>>(
        &mut self,
        command: S,
    ) -> Result<ExecutionResult, error::Error> {
        // Execute the command string.
        let params = self.default_exec_params();
        let signals = std::sync::Arc::clone(self.signals());
        let mut result = signals
            .run(self.run_command_string(command.into(), &params))
            .await?;

        // Give the shell a chance to run on-exit tasks. An `exit` there sets the shell's
        // status; a failure there doesn't change the command's outcome.
        result.exit_code = self.run_last_traps(result.exit_code, &params).await;
        self.set_last_exit_status(result.exit_code.into());

        Ok(result)
    }

    /// Runs what the shell was given with `-c`, after the file that `BASH_ENV` names.
    ///
    /// # Arguments
    ///
    /// * `command` - The command to execute.
    /// * `params` - Execution parameters.
    async fn run_command_string(
        &mut self,
        command: String,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        let text = crate::ShellVariable::new(command.clone());
        crate::wellknownvars::set_own(self, "BASH_EXECUTION_STRING", text)?;
        if let Some(result) = Box::pin(self.run_env_file(params)).await? {
            return Ok(result);
        }
        self.start_command_string_mode();
        let source_info = SourceInfo::from("-c");
        let mut params = params.clone();
        params.ends_shell = true;
        params.in_place = InPlace::AtEnd;
        let result = self.run_string(command, &source_info, &params).await?;
        self.end_command_string_mode()?;
        Ok(result)
    }

    /// Executes the program that the shell's standard input gives, returning the resulting exit
    /// status. Its commands are read one at a time and no further, since what follows a command
    /// there may be for it to read.
    ///
    /// It is expected that the shell will not be used for any further execution
    /// after this command; this function will perform any necessary shell exit
    /// handling.
    pub async fn run_standard_input(&mut self) -> Result<ExecutionResult, error::Error> {
        let params = self.default_exec_params();
        let signals = std::sync::Arc::clone(self.signals());
        let mut result = ExecutionResult::success();
        self.options.read_commands_from_stdin = true;
        self.call_stack.push_interactive_session();
        if let Some(input) = params.try_fd(self, crate::openfiles::OpenFiles::STDIN_FD) {
            let text = crate::rawbytes::Decoder::new(Lines::new(input));
            let text = std::io::BufReader::with_capacity(SCRIPT_BUFFER, text);
            if self.options.interactive {
                return self.run_session(text, &params).await;
            }
            let mut commands = brush_parser::ProgramReader::new(text);
            let source_info = SourceInfo::from("stdin");
            let program = async {
                if let Some(result) = Box::pin(self.run_env_file(&params)).await? {
                    return Ok(result);
                }
                self.run_commands(&mut commands, &source_info, &params, Origin::Program)
                    .await
            };
            result = signals.run(program).await?;
        }

        result.exit_code = self.run_last_traps(result.exit_code, &params).await;
        self.set_last_exit_status(result.exit_code.into());

        Ok(result)
    }

    /// Executes the given script file, returning the resulting exit status.
    ///
    /// It is expected that the shell will not be used for any further execution
    /// after this command; this function will perform any necessary shell exit
    /// handling.
    ///
    /// # Arguments
    ///
    /// * `script_path` - The path to the script file to execute. A name alone that isn't in the
    ///   current folder is looked for in those of `PATH`.
    /// * `args` - The arguments to pass to the script as positional parameters.
    pub async fn run_script<S: Into<String>, P: AsRef<Path>, I: Iterator<Item = S>>(
        &mut self,
        script_path: P,
        args: I,
    ) -> Result<ExecutionResult, error::Error> {
        let script_path = { script_path }.as_ref().to_path_buf();
        let params = self.default_exec_params();
        let signals = std::sync::Arc::clone(self.signals());
        let name = script_path.to_string_lossy().into_owned();
        let own_name = self.name.replace(name);
        self.args = args.map(Into::into).collect::<Vec<_>>().into();
        let env_file = async {
            let left = Box::pin(self.run_env_file(&params)).await?;
            Ok(left.unwrap_or_else(ExecutionResult::success))
        };
        let mut result = signals.run(env_file).await?;
        if !result.is_exit() && signals.ending().is_none() {
            let args = self.args.clone();
            let args = args.iter().cloned();
            result = match crate::scripts::to_run(self, &script_path) {
                Ok(path) => {
                    let call_type = callstack::ScriptCallType::Run;
                    self.parse_and_execute_script_file(path, args, &params, call_type)
                        .await?
                }
                Err(err) => {
                    if !crate::scripts::is_of_content(&err) {
                        self.name = own_name;
                    }
                    let _ = self.display_error(&mut params.stderr(self), &err);
                    err.into_result(self)
                }
            };
        }

        // Give the shell a chance to run on-exit tasks. An `exit` there sets the shell's
        // status; a failure there doesn't change the script's outcome.
        result.exit_code = self.run_last_traps(result.exit_code, &params).await;
        self.set_last_exit_status(result.exit_code.into());

        Ok(result)
    }

    /// Runs a complete command of a program; an error is reported, and doesn't end the program
    /// unless it ends the shell, or the text that the program is.
    ///
    /// # Arguments
    ///
    /// * `command` - The command.
    /// * `params` - Execution parameters.
    pub(crate) async fn run_complete_command(
        &mut self,
        command: &brush_parser::ast::CompleteCommand,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        let result = match command.execute(self, params).await {
            Ok(result) => result,
            Err(err) => {
                let _ = self.display_error(&mut params.stderr(self), &err);
                if err.leaves_texts() && self.call_stack.is_in_text() {
                    return Err(err.reported());
                }
                // What only drops a line otherwise, as an error in an assignment does, ends a
                // shell in POSIX mode. As in bash, one in a subscript also ends one with `-c`.
                let ends_shell = (self.options.posix_mode && !err.spares_shell())
                    || (err.leaves_texts() && self.runs_command_string());
                let err = if ends_shell { err.into_fatal() } else { err };
                err.into_result(self)
            }
        };
        self.set_last_exit_status(result.exit_code.into());
        Ok(result)
    }

    pub(crate) async fn run_parsed_result<P: std::borrow::Borrow<brush_parser::ast::Program>>(
        &mut self,
        parse_result: Result<P, brush_parser::ParseError>,
        source_info: &crate::SourceInfo,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        // If parsing succeeded, run the program. A parse error ends it, and the shell too in POSIX
        // mode.
        let result = match parse_result {
            Ok(prog) => {
                let prog = prog.borrow();
                self.report_unended_here_docs(&prog.unended_here_docs, params);
                prog.execute(self, params).await
            }
            Err(parse_err) => {
                let kind = error::ErrorKind::ParseError(parse_err, source_info.clone());
                let err = error::Error::from(kind);
                Err(if self.options.posix_mode {
                    err.into_fatal()
                } else {
                    err
                })
            }
        };

        // Report any errors.
        match result {
            Ok(result) => Ok(result),
            Err(err) => {
                let _ = self.display_error(&mut params.stderr(self), &err);
                if err.leaves_texts() && self.call_stack.is_in_text() {
                    return Err(err.reported());
                }

                let result = err.into_result(self);
                self.set_last_exit_status(result.exit_code.into());

                Ok(result)
            }
        }
    }

    /// Executes the given parsed shell program, returning the resulting exit status.
    ///
    /// # Arguments
    ///
    /// * `program` - The program to execute.
    /// * `params` - Execution parameters.
    pub async fn run_program(
        &mut self,
        program: brush_parser::ast::Program,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        program.execute(self, params).await
    }

    /// Evaluate the given arithmetic expression, returning the result.
    pub fn eval_arithmetic(
        &mut self,
        expr: &brush_parser::ast::ArithmeticExpr,
    ) -> Result<i64, error::Error> {
        Ok(expr.eval(self)?)
    }
}
