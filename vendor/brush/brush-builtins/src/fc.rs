use crate::numeric;
use brush_core::{ExecutionResult, builtins, escape, history::History};
use std::io::Write;

/// How many commands are listed where nothing says which.
const LISTED: usize = 16;

/// List, edit and run again commands of the history.
#[derive(winnow_args::Args)]
#[arg(disable_help_short, disable_version_flag, disable_help_subcommand)]
pub(crate) struct FcCommand {
    /// The editor to use: `$FCEDIT`, `$EDITOR` or `vi` by default. With `-`, nothing is edited, as
    /// with `-s`.
    #[arg(short = 'e', value_name = "ENAME", allow_hyphen_values)]
    editor: Option<String>,

    /// List commands instead of editing them.
    #[arg(short = 'l')]
    list: bool,

    /// Suppress line numbers when listing.
    #[arg(short = 'n')]
    no_line_numbers: bool,

    /// Reverse the order of commands.
    #[arg(short = 'r')]
    reverse: bool,

    /// Run a command again, with each OLD in it made NEW.
    #[arg(short = 's')]
    substitute: bool,

    /// The first and the last command, by number or by how it begins; with `-s`, OLD=NEW and
    /// the command.
    #[arg(positional, value_name = "FIRST", allow_negative_numbers)]
    commands: Vec<String>,
}

brush_winnow_args_adapter::impl_parse_args!(FcCommand);

/// Why `fc` finds no command.
#[derive(Debug, thiserror::Error)]
enum Refusal {
    #[error("no command found")]
    NotFound,
    #[error("history specification out of range")]
    OutOfRange,
}

/// The part of the history that `fc` is about.
struct Past<'a> {
    history: &'a History,
    /// The index of the last command before the one that `fc` is part of.
    last: usize,
}

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for FcCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        let runs_as_it_is = self.substitute || self.editor.as_deref() == Some("-");
        if context.shell.history().is_empty() && !runs_as_it_is {
            return Ok(ExecutionResult::success());
        }

        let is_recording = context.shell.options().enable_command_history;
        let past = Past::of(context.shell.history(), is_recording);
        let refusal = if runs_as_it_is {
            match past.and_then(|past| self.substituted(&past)) {
                Ok(text) => {
                    take_place(context.shell.history_mut());
                    return context.shell.run_edited(&text, &context.params).await;
                }
                Err(refusal) => refusal,
            }
        } else {
            match past.and_then(|past| self.range(&past)) {
                Ok(indices) if self.list => return self.write_list(&indices, &context),
                Ok(indices) => return self.edit(indices, context).await,
                Err(refusal) => refusal,
            }
        };
        writeln!(context.complaint(), "{}: {refusal}", context.command_name)?;
        Ok(ExecutionResult::general_error())
    }
}

/// Takes the command that `fc` is part of out of the history, for what it runs to take its place.
///
/// # Arguments
///
/// * `history` - The history.
fn take_place(history: &mut History) {
    if history.ends_with_command() {
        history.remove_nth_item(history.count() - 1);
    }
}

impl FcCommand {
    /// Lists commands.
    ///
    /// # Arguments
    ///
    /// * `indices` - Where they are in the history.
    /// * `context` - The context of the command.
    fn write_list(
        &self,
        indices: &[usize],
        context: &brush_core::ExecutionContext<'_, impl brush_core::ShellExtensions>,
    ) -> Result<ExecutionResult, brush_core::Error> {
        let mut stdout = context.stdout();
        let mark = if context.shell.options().posix_mode {
            "\t"
        } else {
            "\t "
        };
        for &index in indices {
            let Some(item) = context.shell.history().get(index) else {
                continue;
            };
            if !self.no_line_numbers {
                write!(stdout, "{}", index + 1)?;
            }
            writeln!(stdout, "{mark}{}", item.command_line)?;
        }
        Ok(ExecutionResult::success())
    }

    /// Lets an editor change commands, and runs what it leaves.
    ///
    /// # Arguments
    ///
    /// * `indices` - Where they are in the history.
    /// * `context` - The context of the command.
    async fn edit(
        &self,
        mut indices: Vec<usize>,
        context: brush_core::ExecutionContext<'_, impl brush_core::ShellExtensions>,
    ) -> Result<ExecutionResult, brush_core::Error> {
        let shell = context.shell;
        take_place(shell.history_mut());
        // Without the command taken out, it's about the one before.
        let count = shell.history().count();
        indices.retain(|&index| index < count);
        if indices.is_empty() {
            let Some(last) = count.checked_sub(1) else {
                return Ok(ExecutionResult::success());
            };
            indices.push(last);
        }

        let mut file = tempfile::Builder::new().prefix("bash-fc.").tempfile()?;
        for item in indices
            .iter()
            .filter_map(|&index| shell.history().get(index))
        {
            writeln!(file, "{}", item.command_line)?;
        }
        // Closed, so that an editor can put another in its place on Windows too.
        let path = file.into_temp_path();

        let named = |name: &str| {
            let value = shell.env_str(name)?.into_owned();
            (!value.is_empty()).then_some(value)
        };
        let usual = if shell.options().posix_mode {
            "ed"
        } else {
            "vi"
        };
        let editor = self
            .editor
            .clone()
            .or_else(|| named("FCEDIT"))
            .or_else(|| named("EDITOR"))
            .unwrap_or_else(|| usual.to_owned());
        let name = path.to_string_lossy();
        let command = format!("{editor} {}", escape::single_quote(&name));
        let source_info = brush_core::SourceInfo::from("(history)");
        let edited = shell
            .run_string(command, &source_info, &context.params)
            .await?;
        if !edited.is_success() || !edited.is_normal_flow() {
            return Ok(ExecutionResult::general_error());
        }

        let text = std::fs::read_to_string(&path)?;
        drop(path);
        shell.run_edited(&text, &context.params).await
    }

    /// Returns the command to run again, with what's to be changed in it changed.
    ///
    /// # Arguments
    ///
    /// * `past` - The history.
    fn substituted(&self, past: &Past<'_>) -> Result<String, Refusal> {
        let changes = self.commands.iter().map_while(|word| word.split_once('='));
        let command = self.commands.iter().find(|word| !word.contains('='));
        let index = command.map_or(Ok(past.last), |command| past.find(command, past.last))?;
        let item = past.history.get(index).ok_or(Refusal::NotFound)?;
        Ok(changes.fold(item.command_line.clone(), |text, (old, new)| {
            if old.is_empty() {
                text
            } else {
                text.replace(old, new)
            }
        }))
    }

    /// Returns where the commands to list or edit are in the history.
    ///
    /// # Arguments
    ///
    /// * `past` - The history.
    fn range(&self, past: &Past<'_>) -> Result<Vec<usize>, Refusal> {
        let first = match self.commands.first() {
            Some(command) => past.find(command, 0)?,
            None if self.list => (past.last + 1).saturating_sub(LISTED),
            None => past.last,
        };
        let last = match self.commands.get(1) {
            Some(command) => past.find(command, past.last)?,
            None if self.list || self.commands.is_empty() => past.last,
            None => first,
        };
        let mut indices: Vec<usize> = (first.min(last)..=first.max(last)).collect();
        if self.reverse || last < first {
            indices.reverse();
        }
        Ok(indices)
    }
}

impl<'a> Past<'a> {
    /// Returns the part of a history that `fc` is about.
    ///
    /// # Arguments
    ///
    /// * `history` - The history.
    /// * `is_recording` - Whether the shell records its commands, and so the one that `fc` is part of.
    fn of(history: &'a History, is_recording: bool) -> Result<Self, Refusal> {
        let end = history.count().checked_sub(1).ok_or(Refusal::NotFound)?;
        let own = usize::from(is_recording) + usize::from(history.ends_with_command());
        let last = history
            .count()
            .checked_sub(own)
            .ok_or(Refusal::OutOfRange)?;
        Ok(Self {
            history,
            last: last.min(end),
        })
    }

    /// Returns the index of a command.
    ///
    /// # Arguments
    ///
    /// * `command` - Its number, which counts back from the last if it's negative, or how it begins.
    /// * `otherwise` - What a number past the last stands for.
    fn find(&self, command: &str, otherwise: usize) -> Result<usize, Refusal> {
        let Some(number) = numeric::whole(command) else {
            return (0..=self.last)
                .rev()
                .find(|&index| {
                    let item = self.history.get(index);
                    item.is_some_and(|item| item.command_line.starts_with(command))
                })
                .ok_or(Refusal::NotFound);
        };
        let distance = usize::try_from(number.unsigned_abs()).unwrap_or(usize::MAX);
        Ok(match number {
            0 => self.last,
            ..0 => (self.last + 1).saturating_sub(distance),
            _ if distance < self.history.count() => distance - 1,
            _ => otherwise,
        })
    }
}
