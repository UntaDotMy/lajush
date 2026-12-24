//! An interactive shell's session: commands that are prompted for.

use std::{
    io::{BufRead, Read, Write},
    sync::Mutex,
};

use super::execution::Origin;
use crate::{
    ExecutionExitCode, ExecutionResult, Shell, SourceInfo, error, extensions,
    interp::ExecutionParameters, openfiles::OpenFile, variables::ShellValue,
};

/// What is shown to whoever gives the commands.
#[derive(Default)]
pub(super) struct Prompts {
    texts: Mutex<Texts>,
}

#[derive(Default)]
struct Texts {
    /// Asks for a command.
    first: String,
    /// Asks for the rest of one.
    next: String,
    /// Whether a line of the command has been read.
    is_begun: bool,
}

impl Prompts {
    fn texts(&self) -> std::sync::MutexGuard<'_, Texts> {
        self.texts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Reads lines, and prompts for each.
struct Prompter<'a, R> {
    lines: R,
    prompts: &'a Prompts,
    /// Where the prompts go.
    output: Option<OpenFile>,
    /// Whether the line that is read has been prompted for.
    is_shown: bool,
    /// The first character of that line that isn't blank.
    first: Option<u8>,
}

impl<R: BufRead> BufRead for Prompter<'_, R> {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if !self.is_shown {
            self.is_shown = true;
            let texts = self.prompts.texts();
            let text = if texts.is_begun {
                &texts.next
            } else {
                &texts.first
            };
            if let Some(output) = &mut self.output {
                let _ = output.write_all(&crate::rawbytes::restore(text.as_bytes()));
                let _ = output.flush();
            }
        }
        let read = self.lines.fill_buf();
        if read.is_err() {
            self.is_shown = false;
            self.first = None;
        }
        read
    }

    fn consume(&mut self, amount: usize) {
        for &byte in self
            .lines
            .fill_buf()
            .unwrap_or_default()
            .iter()
            .take(amount)
        {
            if byte == b'\n' {
                self.is_shown = false;
                if self.first.take().is_some_and(|first| first != b'#') {
                    self.prompts.texts().is_begun = true;
                }
            } else if self.first.is_none() && !byte.is_ascii_whitespace() {
                self.first = Some(byte);
            }
        }
        self.lines.consume(amount);
    }
}

impl<R: BufRead> Read for Prompter<'_, R> {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        let count = self.fill_buf()?.read(into)?;
        self.consume(count);
        Ok(count)
    }
}

impl<SE: extensions::ShellExtensions> Shell<SE> {
    /// Has the shell go on after an interrupt, which ends no more than what it's running. To be
    /// called before it reads the files it starts with, if someone gives it its commands.
    pub fn begin_session(&self) {
        self.signals().begin_session();
    }

    /// Returns whether an interrupt ended what the shell was running or reading, and goes on.
    pub(super) fn take_interrupt(&mut self) -> bool {
        let is_interrupted = self.signals().take_interrupt();
        if is_interrupted {
            self.status_when_ended = None;
            self.set_last_exit_status(130);
            if let Some(mut stderr) = self.default_exec_params().try_stderr(self) {
                let _ = writeln!(stderr);
            }
        }
        is_interrupted
    }

    /// Runs the commands that someone gives an interactive shell one by one, until they leave it
    /// or give no more; the history is read before and written after.
    ///
    /// # Arguments
    ///
    /// * `text` - Gives the commands.
    /// * `params` - Execution parameters.
    pub(super) async fn run_session<R: BufRead + Send>(
        &mut self,
        text: R,
        params: &ExecutionParameters,
    ) -> Result<ExecutionResult, error::Error> {
        // What the startup files added stays the history.
        if self.options.enable_command_history
            && self.history.is_empty()
            && let Ok(Some(history)) = self.load_history()
        {
            self.history = history.into();
        }

        let prompts = Prompts::default();
        let mut commands = brush_parser::ProgramReader::new(Prompter {
            lines: text,
            prompts: &prompts,
            output: params.try_stderr(self),
            is_shown: false,
            first: None,
        });
        let source_info = SourceInfo::from("stdin");
        let signals = std::sync::Arc::clone(self.signals());
        let session =
            self.run_commands(&mut commands, &source_info, params, Origin::Typed(&prompts));
        let mut result = signals.run_session(session).await?;
        if !result.is_exit() && signals.ending().is_none() {
            self.say_goodbye(params);
            let status = ExecutionExitCode::from(self.last_exit_status());
            result = self.leave(status, params).await;
        }

        result.exit_code = self.run_last_traps(result.exit_code, params).await;
        self.set_last_exit_status(result.exit_code.into());
        if self.options.enable_command_history {
            let _ = self.save_history();
        }
        Ok(result)
    }

    /// Says that an interactive shell is left.
    ///
    /// # Arguments
    ///
    /// * `params` - Execution parameters.
    pub fn say_goodbye(&self, params: &ExecutionParameters) {
        if self.options.interactive && !self.is_subshell() && !self.is_starting() {
            let is_login = self.options.login_shell;
            let _ = writeln!(
                params.stderr(self),
                "{}",
                if is_login { "logout" } else { "exit" }
            );
        }
    }

    /// Runs what `PROMPT_COMMAND` holds, and makes up the prompts for the next command. Returns a
    /// result only if that ended the shell.
    ///
    /// # Arguments
    ///
    /// * `prompts` - Gets the prompts.
    /// * `params` - Execution parameters.
    pub(super) async fn renew_prompts(
        &mut self,
        prompts: &Prompts,
        params: &ExecutionParameters,
    ) -> Option<ExecutionResult> {
        use extensions::TaskSpawner as _;

        if self.options.enable_job_control {
            // The shell has heard of the ends of its children by now.
            self.signals().has_waited_for_children();
            self.task_spawner().clone().pipeline_ended(self, params);
        }

        let variable = self.env.get("PROMPT_COMMAND").map(|(_, variable)| variable);
        let commands: Vec<String> = match variable.map(crate::ShellVariable::value) {
            Some(ShellValue::IndexedArray(values)) => values.values().cloned().collect(),
            Some(_) => self
                .env_str("PROMPT_COMMAND")
                .map(std::borrow::Cow::into_owned)
                .into_iter()
                .collect(),
            None => vec![],
        };
        for command in commands {
            let status = self.save_command_status();
            let source_info = SourceInfo::from("PROMPT_COMMAND");
            let signals = std::sync::Arc::clone(self.signals());
            let result = signals
                .run(self.run_string(command, &source_info, params))
                .await;
            match result {
                _ if self.take_interrupt() => (),
                Ok(result) if result.is_exit() => return Some(result),
                Ok(_) => (),
                Err(err) => {
                    let _ = self.display_error(&mut params.stderr(self), &err);
                }
            }
            self.restore_command_status(status);
        }

        let mut made = [String::new(), String::new()];
        for (text, variable) in made.iter_mut().zip(["PS1", "PS2"]) {
            match self.expand_prompt_var(variable, "", params).await {
                Ok(expanded) => *text = expanded,
                Err(err) => {
                    let _ = self.display_error(&mut params.stderr(self), &err);
                }
            }
        }
        let [first, next] = made;
        *prompts.texts() = Texts {
            first,
            next,
            is_begun: false,
        };
        None
    }
}
