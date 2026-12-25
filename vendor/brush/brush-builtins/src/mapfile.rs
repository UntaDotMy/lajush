use std::io::{self, Write};

use brush_core::elements::Elements;
use brush_core::reading::{Input, Next};
use brush_core::variables::ShellValueLiteral;
use brush_core::{
    ErrorKind, ExecutionContext, ExecutionExitCode, ExecutionResult, ShellExtensions, builtins,
    env, escape, places, rawbytes,
};

use crate::{input, numeric};

/// The array that gets the lines where no name is given.
const DEFAULT_ARRAY: &str = "MAPFILE";
/// How many lines are in a group where `-c` doesn't say.
const DEFAULT_GROUP: usize = 5000;
/// What Ctrl+C types.
const CTRL_C: u8 = 3;
/// What Ctrl+D types.
const CTRL_D: u8 = 4;

/// Read lines from standard input into an indexed array variable.
#[derive(winnow_args::Args)]
#[arg(disable_help_short, disable_version_flag, disable_help_subcommand)]
pub(crate) struct MapFileCommand {
    /// Delimiter to use (defaults to newline).
    #[arg(short = 'd', allow_hyphen_values)]
    delimiter: Option<String>,

    /// Maximum number of entries to read (0 means no limit).
    #[arg(short = 'n', value_name = "COUNT", allow_hyphen_values)]
    max_count: Vec<String>,

    /// Index into array at which to start assignment.
    #[arg(short = 'O', allow_hyphen_values)]
    origin: Vec<String>,

    /// Number of initial entries to skip.
    #[arg(short = 's', value_name = "COUNT", allow_hyphen_values)]
    skip_count: Vec<String>,

    /// Whether or not to remove the delimiter from each read line.
    #[arg(short = 't')]
    remove_delimiter: bool,

    /// File descriptor to read from (defaults to stdin).
    #[arg(short = 'u', value_name = "FD", allow_hyphen_values)]
    descriptors: Vec<String>,

    /// Command to run each time a group of lines has been read, with the index and the text of the
    /// last one.
    #[arg(short = 'C', allow_hyphen_values)]
    callback: Option<String>,

    /// Number of lines in a group.
    #[arg(short = 'c', value_name = "QUANTUM", allow_hyphen_values)]
    callback_group_size: Vec<String>,

    /// Name of array to read into.
    #[arg(positional, stop_flags, value_name = "ARRAY")]
    names: Vec<String>,
}

brush_winnow_args_adapter::impl_parse_args!(MapFileCommand);

impl MapFileCommand {
    /// Reads the counts given with options: of lines at most and to pass over, the first index, and
    /// how many lines a callback is for. Every value given is checked, and the last one is used.
    /// As in bash, they are of 32 bits. Returns nothing once it has told of a wrong one.
    ///
    /// # Arguments
    ///
    /// * `context` - The command's context.
    fn counts(
        &self,
        context: &ExecutionContext<'_, impl ShellExtensions>,
    ) -> Result<Option<[Option<usize>; 4]>, brush_core::Error> {
        /// The largest number of 32 bits.
        const MOST: usize = 0xffff_ffff;
        let mut counts = [None; 4];
        let asked = [
            (&self.max_count, 0..=MOST, "invalid line count"),
            (&self.skip_count, 0..=MOST, "invalid line count"),
            (&self.origin, 0..=MOST, "invalid array origin"),
            (
                &self.callback_group_size,
                1..=MOST,
                "invalid callback quantum",
            ),
        ];
        for (count, (words, range, problem)) in counts.iter_mut().zip(asked) {
            for word in words {
                *count = numeric::count(word).filter(|count| range.contains(count));
                if count.is_none() {
                    let command = &context.command_name;
                    writeln!(context.complaint(), "{command}: {word}: {problem}")?;
                    return Ok(None);
                }
            }
        }
        Ok(Some(counts))
    }
}

impl<SE: ShellExtensions> builtins::Builtin<SE> for MapFileCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        mut context: ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        let command = context.command_name.clone();
        let Some([most, skipped, origin, group]) = self.counts(&context)? else {
            return Ok(ExecutionResult::general_error());
        };
        let most = most.filter(|most| *most > 0);
        let group = group.unwrap_or(DEFAULT_GROUP);

        let name = self.names.first().map_or(DEFAULT_ARRAY, String::as_str);
        if name.is_empty() {
            writeln!(context.complaint(), "{command}: empty array variable name")?;
            return Ok(ExecutionExitCode::InvalidUsage.into());
        }
        if !env::valid_variable_name(name) {
            return Err(ErrorKind::InvalidIdentifier(name.to_owned()).into());
        }
        let var = context.shell.env().get(name);
        if var.is_some_and(|(_, var)| var.value().is_associative_array()) {
            writeln!(
                context.complaint(),
                "{command}: {name}: not an indexed array"
            )?;
            return Ok(ExecutionResult::general_error());
        }

        let Some((number, file)) = input::open(&context, &self.descriptors)? else {
            return Ok(ExecutionResult::general_error());
        };

        // Without -O the array starts empty. What the name refers to is found once.
        let place = places::find(context.shell, &context.params, name, None).await?;
        if place.key.is_some() {
            return Err(ErrorKind::InvalidIdentifier(name.to_owned()).into());
        }
        if origin.is_none() {
            let empty = ShellValueLiteral::from(Vec::<String>::new());
            places::assign_at(context.shell, &context.params, place.clone(), empty)?;
        }

        let _terminal = input::set_terminal(&file, true)?;
        let is_terminal = file.is_terminal();
        let delimiter = self.delimiter.as_deref().unwrap_or("\n");
        let last = delimiter.as_bytes().first().copied().unwrap_or(0);
        let input = Input::new(file, context.shell.signals().clone(), None);
        let is_all = most.is_none() && self.callback.is_none();
        let mut lines = Lines::new(input, last, is_all, is_terminal);

        let skipped = skipped.unwrap_or(0);
        let last = most.map(|most| most.saturating_add(skipped));
        let mut count = 0_usize;
        while last.is_none_or(|last| count < last) {
            if is_all
                && count >= skipped
                && let Some(elements) = places::elements(context.shell, &place)
            {
                let first = origin.unwrap_or(0) + count - skipped;
                count += lines.take_whole(elements, first as u64, self.remove_delimiter);
            }
            match lines.next().await {
                Ok(Got::Line) => (),
                Ok(Got::End) => break,
                Ok(Got::Signal) => {
                    let left = context.shell.run_pending_traps(&context.params).await?;
                    if let Some(result) = left {
                        return Ok(result);
                    }
                    continue;
                }
                Err(error) => return input::failed(&context, number, &error),
            }
            count += 1;
            if count <= skipped {
                continue;
            }

            // Variables can't hold a NUL byte.
            let line = lines.line.as_slice();
            let without_end = line
                .strip_suffix(&[lines.delimiter])
                .filter(|_| self.remove_delimiter || lines.delimiter == 0);
            let line = rawbytes::decode(without_end.unwrap_or(line));
            let position = count - skipped;
            let index = origin.unwrap_or(0) + position - 1;
            if let Some(callback) = &self.callback
                && position.is_multiple_of(group)
            {
                let result = call(&mut context, callback, index, &line).await?;
                if result.is_return_or_exit() {
                    return Ok(result);
                }
            }

            places::assign_element(context.shell, &context.params, &place, index as u64, line)?;
        }

        Ok(ExecutionResult::success())
    }
}

/// Runs what's to be run for a group of lines.
///
/// # Arguments
///
/// * `context` - The running command.
/// * `callback` - What's run.
/// * `index` - The index of the group's last line.
/// * `line` - That line.
async fn call(
    context: &mut ExecutionContext<'_, impl ShellExtensions>,
    callback: &str,
    index: usize,
    line: &str,
) -> Result<ExecutionResult, brush_core::Error> {
    let line = escape::force_quote(line, escape::QuoteMode::SingleQuote);
    let text = format!("{callback} {index} {line}");
    context.shell.run_text(text, &context.params).await
}

/// What comes next in the input.
enum Got {
    /// A line: [`Lines::line`], with what ends it.
    Line,
    /// The end.
    End,
    /// A signal came. Reading can go on after that.
    Signal,
}

/// The lines of some input.
struct Lines {
    input: Input,
    /// What ends a line.
    delimiter: u8,
    is_terminal: bool,
    /// The line that's being read, or was read last.
    line: Vec<u8>,
    /// Whether that line has been given out.
    is_done: bool,
}

impl Lines {
    /// Returns the lines of some input.
    ///
    /// # Arguments
    ///
    /// * `input` - The input.
    /// * `delimiter` - The byte that ends a line.
    /// * `is_all` - Whether all of them are asked for.
    /// * `is_terminal` - Whether the input is a terminal.
    const fn new(input: Input, delimiter: u8, is_all: bool, is_terminal: bool) -> Self {
        Self {
            input: if is_all {
                input.taking_all()
            } else {
                input.ending_with(Some(delimiter))
            },
            delimiter,
            is_terminal,
            line: vec![],
            is_done: false,
        }
    }

    /// Gives an array the lines that have been read already, and returns how many there were.
    ///
    /// # Arguments
    ///
    /// * `elements` - The array's elements.
    /// * `first` - The index of the first line.
    /// * `is_without_end` - Whether they are to go without what ends them.
    fn take_whole(&mut self, elements: &mut Elements, first: u64, is_without_end: bool) -> usize {
        let is_within_line = !self.is_done && !self.line.is_empty();
        if self.is_terminal || is_within_line {
            return 0;
        }
        let Some(text) = self.input.text_at_hand(self.delimiter) else {
            return 0;
        };
        let taken = text.len();
        let is_without_end = is_without_end || self.delimiter == 0;
        let count = elements.insert_lines(first, text, self.delimiter, is_without_end);
        self.input.take(taken);
        count
    }

    /// Returns what comes next, once it has come.
    async fn next(&mut self) -> io::Result<Got> {
        if std::mem::take(&mut self.is_done) {
            self.line.clear();
        }
        loop {
            // Most lines have been read with the one before them.
            let at_hand = if self.is_terminal {
                &[]
            } else {
                self.input.at_hand(self.delimiter)
            };
            if self.delimiter != 0 && at_hand.contains(&0) {
                self.line.extend(at_hand.iter().filter(|byte| **byte != 0));
            } else {
                self.line.extend_from_slice(at_hand);
            }
            if at_hand.last() == Some(&self.delimiter) {
                self.is_done = true;
                return Ok(Got::Line);
            }

            let byte = match self.input.next().await? {
                Next::Byte(byte) => byte,
                Next::Signal => return Ok(Got::Signal),
                Next::End | Next::TimedOut => break,
            };
            let is_first = self.line.is_empty();
            if self.is_terminal && (byte == CTRL_C || byte == CTRL_D && is_first) {
                break;
            }
            if byte == 0 && self.delimiter != 0 {
                continue;
            }
            self.line.push(byte);
            if byte == self.delimiter {
                self.is_done = true;
                return Ok(Got::Line);
            }
        }
        if self.line.is_empty() {
            return Ok(Got::End);
        }
        self.is_done = true;
        Ok(Got::Line)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[tokio::test]
    async fn lines_that_arent_ready_yet_are_waited_for() {
        let file = crate::not_ready::NotReadyYet::file([
            None,
            Some(b"a\nb".as_slice()),
            None,
            Some(b"\x04\0\nc".as_slice()),
        ]);
        let mut lines = Lines {
            input: Input::new(file, Arc::default(), None).taking_all(),
            delimiter: b'\n',
            is_terminal: false,
            line: vec![],
            is_done: false,
        };
        for expected in [&b"a\n"[..], b"b\x04\n", b"c"] {
            assert!(matches!(lines.next().await.unwrap(), Got::Line));
            assert_eq!(lines.line, expected);
        }
        assert!(matches!(lines.next().await.unwrap(), Got::End));
    }
}
