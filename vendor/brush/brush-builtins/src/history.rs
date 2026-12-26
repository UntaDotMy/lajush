use crate::loop_control::ends_the_shell;
use crate::numeric;
use crate::references::References;
use brush_core::{ExecutionExitCode, ExecutionResult, builtins, history, strftime};
use std::{
    io::Write,
    path::{Path, PathBuf},
};

/// Query or manipulate the shell's command history.
#[derive(winnow_args::Args)]
#[arg(disable_help_short, disable_version_flag, disable_help_subcommand)]
pub(crate) struct HistoryCommand {
    /// Clears all history.
    #[arg(short = 'c')]
    clear_history: bool,

    /// Deletes the entry with the given number, or those of a range such as `2-5`. A negative
    /// number counts back from the end.
    #[arg(short = 'd', value_name = "OFFSET", allow_hyphen_values)]
    delete_offset: Option<String>,

    /// Appends the history from the current session to the history file. The
    /// first argument names the file, if given.
    #[arg(short = 'a')]
    append_session_to_file: bool,

    /// Appends any remaining history from the history file to the current session. The
    /// first argument names the file, if given.
    #[arg(short = 'n')]
    append_rest_of_file_to_session: bool,

    /// Appends the history from the history file to the current session. The first
    /// argument names the file, if given.
    #[arg(short = 'r')]
    append_file_to_session: bool,

    /// Replaces the history file with the current session history. The first
    /// argument names the file, if given.
    #[arg(short = 'w')]
    write_session_to_file: bool,

    /// History-expands positional arguments and displays them.
    #[arg(short = 'p')]
    expand: bool,

    /// Appends positional arguments as an entry in the current session.
    #[arg(short = 's')]
    append: bool,

    /// Arguments.
    #[arg(positional, double_dash = "automatic")]
    args: Vec<String>,
}

struct HistoryConfig {
    default_history_file_path: Option<PathBuf>,
    time_format: Option<String>,
    time_zone: strftime::TimeZone,
}

brush_winnow_args_adapter::impl_parse_args!(HistoryCommand);

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for HistoryCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        let config = HistoryConfig {
            default_history_file_path: context
                .shell
                .env_str("HISTFILE")
                .map(|name| name.as_ref().into()),
            time_format: context.shell.history_time_format(),
            time_zone: context.shell.time_zone(),
        };
        let file = self
            .args
            .first()
            .map(PathBuf::from)
            .or_else(|| config.default_history_file_path.clone());
        // The empty name is no file, rather than the working directory.
        let file = file.map(|path| {
            if path.as_os_str().is_empty() {
                path
            } else {
                context.absolute_path(path)
            }
        });

        let stdout = context.stdout();
        let mut stderr = context.complaint();
        let name = context.command_name.clone();
        let mut refused =
            |reason: std::fmt::Arguments<'_>| -> Result<ExecutionResult, Self::Error> {
                writeln!(stderr, "{name}: {reason}")?;
                Ok(ExecutionResult::general_error())
            };
        let is_recording = context.shell.options().enable_command_history;
        let has_patterns = context.shell.options().extended_globbing;
        let marks = context
            .shell
            .env_str("histchars")
            .map_or_else(String::new, std::borrow::Cow::into_owned);
        let history = context.shell.history_mut();
        let file_uses = [
            self.append_session_to_file,
            self.append_rest_of_file_to_session,
            self.append_file_to_session,
            self.write_session_to_file,
        ];
        let file_uses = file_uses.into_iter().filter(|&is_asked| is_asked).count();
        if file_uses > 1 {
            return refused(format_args!("cannot use more than one of -anrw"));
        }

        if self.clear_history {
            history.clear()?;
            if self.args.is_empty() {
                return Ok(ExecutionResult::success());
            }
        }
        if self.append {
            if !self.args.is_empty() {
                // It takes the place of the command that says so.
                if is_recording && history.ends_with_command() {
                    history.remove_nth_item(history.count() - 1);
                }
                history.add(history::Item::new(self.args.join(" ")))?;
            }
            return Ok(ExecutionResult::success());
        }
        if self.expand {
            return expand_all(
                &self.args,
                References::new(history, &marks, has_patterns),
                stdout,
                refused,
            );
        }
        if let Some(offset) = &self.delete_offset {
            return match delete(history, offset) {
                Ok(()) => Ok(ExecutionResult::success()),
                Err(wrong) => refused(format_args!("{wrong}: history position out of range")),
            };
        }
        if file_uses == 1 {
            let is_done = file.is_none_or(|file| self.use_file(history, &file, &config).is_ok());
            return Ok(if is_done {
                ExecutionResult::success()
            } else {
                ExecutionResult::general_error()
            });
        }

        let max_entries = match self.args.first() {
            None => None,
            Some(count) => match numeric::whole(count) {
                None => return refused(format_args!("{count}: numeric argument required")),
                Some(_) if self.args.len() > 1 => {
                    return refused(format_args!("too many arguments"))
                        .map(|_| ends_the_shell(ExecutionExitCode::GeneralError));
                }
                Some(count) => Some(usize::try_from(count.unsigned_abs()).unwrap_or(usize::MAX)),
            },
        };
        display_history(history, &config, max_entries, stdout)?;
        Ok(ExecutionResult::success())
    }
}

impl HistoryCommand {
    /// Reads from or writes to a history file, as the options say.
    ///
    /// # Arguments
    ///
    /// * `history` - The history.
    /// * `file` - The file's path.
    /// * `config` - Whether times are written too.
    fn use_file(
        &self,
        history: &mut history::History,
        file: &Path,
        config: &HistoryConfig,
    ) -> Result<(), brush_core::Error> {
        if self.append_file_to_session {
            history.read(std::fs::File::open(file)?, 0)
        } else if self.append_rest_of_file_to_session {
            let known = history.entries_in_file();
            history.read(std::fs::File::open(file)?, known)
        } else {
            let is_appended = self.append_session_to_file;
            history.flush(file, is_appended, is_appended, config.time_format.is_some())
        }
    }
}

/// Returns the index of the entry that an offset names, if there is one.
///
/// # Arguments
///
/// * `offset` - The offset, which counts back from the end if it's negative.
/// * `count` - How many entries there are.
fn position(offset: &str, count: usize) -> Option<usize> {
    let number = numeric::whole(offset)?;
    let distance = usize::try_from(number.unsigned_abs()).ok()?;
    if number < 0 {
        count.checked_sub(distance)
    } else {
        distance.checked_sub(1).filter(|&index| index < count)
    }
}

/// Returns the first and last index of the entries that `history -d` is to delete, if they are
/// all there.
///
/// # Arguments
///
/// * `offsets` - An offset, or two with a `-` between them.
/// * `count` - How many entries there are.
fn range(offsets: &str, count: usize) -> Option<(usize, usize)> {
    // The `-` of a negative offset isn't one between two.
    let between = offsets.char_indices().skip(1).find(|&(_, c)| c == '-');
    let Some((between, _)) = between else {
        let index = position(offsets, count)?;
        return Some((index, index));
    };
    let first = position(offsets.get(..between)?, count)?;
    let last = position(offsets.get(between + 1..)?, count)?;
    (first <= last).then_some((first, last))
}

/// Writes each text with the history entries it refers to in place of the references.
///
/// # Arguments
///
/// * `texts` - The texts.
/// * `references` - What they refer to.
/// * `stdout` - Where to write them.
/// * `refused` - Tells of a text that refers to no entry.
fn expand_all(
    texts: &[String],
    mut references: References<'_>,
    mut stdout: impl Write,
    mut refused: impl FnMut(std::fmt::Arguments<'_>) -> Result<ExecutionResult, brush_core::Error>,
) -> Result<ExecutionResult, brush_core::Error> {
    let mut result = ExecutionResult::success();
    for text in texts {
        match references.expand(text) {
            Some(text) => writeln!(stdout, "{text}")?,
            None => result = refused(format_args!("{text}: history expansion failed"))?,
        }
    }
    Ok(result)
}

/// Writes the entries of the history.
///
/// # Arguments
///
/// * `history` - The history.
/// * `config` - How to write their times.
/// * `max_entries` - How many of the last ones to write.
/// * `stdout` - Where to write them.
fn display_history(
    history: &history::History,
    config: &HistoryConfig,
    max_entries: Option<usize>,
    mut stdout: impl Write,
) -> Result<(), brush_core::Error> {
    let item_count = history.count();
    // Asking for more entries than there are shows them all.
    let skip_count = item_count.saturating_sub(max_entries.unwrap_or(item_count));

    for (i, item) in history.iter().skip(skip_count).enumerate() {
        let mut formatted_timestamp = String::new();

        if let Some(timestamp) = item.timestamp {
            if let Some(time_format) = &config.time_format {
                formatted_timestamp = timestamp.format_in(time_format, &config.time_zone);
            }
        }

        // Output format is something like:
        //     1  echo hello world
        std::writeln!(
            stdout,
            "{:>5}  {formatted_timestamp}{}",
            skip_count + i + 1,
            item.command_line
        )?;
    }

    Ok(())
}

/// Removes entries from a history, or returns the part of the range that isn't there.
///
/// # Arguments
///
/// * `history` - The history.
/// * `offset` - The range as given to `history -d`.
fn delete<'t>(history: &mut history::History, offset: &'t str) -> Result<(), &'t str> {
    let count = history.count();
    let Some((first, last)) = range(offset, count) else {
        return Err(match offset.rsplit_once('-') {
            Some((first, last)) if !first.is_empty() && position(first, count).is_some() => last,
            _ => offset,
        });
    };
    for index in (first..=last).rev() {
        history.remove_nth_item(index);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use brush_core::builtins::{Invocation, ParseArgs};
    use pretty_assertions::assert_eq;

    fn parse(words: &[&str]) -> Option<HistoryCommand> {
        let words = Invocation::new("history", words.iter().copied());
        <HistoryCommand as ParseArgs>::parse(words).ok()
    }

    #[test]
    fn the_file_is_the_first_argument() {
        for words in [
            &["-a", "token"][..],
            &["-a", "--", "token"],
            &["-ac", "token"],
        ] {
            let command = parse(words);
            assert!(command.is_some_and(|command| {
                command.append_session_to_file && command.args == ["token"]
            }));
        }
        assert!(parse(&["-atoken"]).is_none());
        assert!(parse(&["5"]).is_some_and(|command| !command.append_session_to_file));
    }

    #[test]
    fn offsets_count_from_either_end() {
        let cases = [
            ("1", Some((0, 0))),
            ("-1", Some((2, 2))),
            ("1-2", Some((0, 1))),
            ("-2--1", Some((1, 2))),
            ("2-1", None),
            ("4", None),
            ("0", None),
            ("-4", None),
            ("x", None),
        ];
        for (offsets, expected) in cases {
            assert_eq!(range(offsets, 3), expected, "{offsets}");
        }
    }
}
