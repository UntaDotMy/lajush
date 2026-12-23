use std::io::Write;

use brush_core::{ExecutionResult, builtins, escape};

/// Echo text to standard output.
#[derive(winnow_args::Args)]
#[arg(
    disable_help_flag,
    disable_version_flag,
    disable_help_subcommand,
    unknown_flags = "value"
)]
pub(crate) struct EchoCommand {
    /// Suppress the trailing newline from the output.
    #[arg(short = 'n')]
    no_trailing_newline: bool,

    /// Interpret backslash escapes in the provided text.
    #[arg(short = 'e', overrides = "-E")]
    interpret_backslash_escapes: bool,

    /// Do not interpret backslash escapes in the provided text (the default, unless the option
    /// `xpg_echo` is on).
    #[arg(short = 'E', overrides = "-e")]
    no_interpret_backslash_escapes: bool,

    /// How many of the words are options.
    #[arg(skip)]
    options: usize,

    /// Tokens to echo to standard output.
    #[arg(positional, double_dash = "preserve", stop_flags)]
    args: Vec<String>,
}

brush_winnow_args_adapter::impl_parse_args!(
    EchoCommand,
    parse = |invocation| Ok(words(invocation))
);

/// Finds the options in front of the words. One that has any other letter is a word to print, as is
/// all that follows it, so nothing here can be wrong.
///
/// # Arguments
///
/// * `invocation` - The command.
fn words(invocation: builtins::Invocation<'_>) -> EchoCommand {
    let mut command = EchoCommand {
        no_trailing_newline: false,
        interpret_backslash_escapes: false,
        no_interpret_backslash_escapes: false,
        options: 0,
        args: invocation
            .into_args()
            .into_iter()
            .map(String::from)
            .collect(),
    };

    for word in &command.args {
        let Some(letters) = word.strip_prefix('-').filter(|letters| {
            !letters.is_empty() && letters.chars().all(|c| matches!(c, 'n' | 'e' | 'E'))
        }) else {
            break;
        };
        command.options += 1;
        for letter in letters.chars() {
            if letter == 'n' {
                command.no_trailing_newline = true;
            } else {
                command.interpret_backslash_escapes = letter == 'e';
                command.no_interpret_backslash_escapes = letter == 'E';
            }
        }
    }
    command
}

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for EchoCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<brush_core::ExecutionResult, Self::Error> {
        // With the option `xpg_echo` on, escapes are read unless `-E` is given; in POSIX mode, there
        // are no options then.
        let options = context.shell.options();
        let is_xpg = options.echo_builtin_expands_escape_sequences;
        let has_options = !(is_xpg && options.posix_mode);
        let words = self
            .args
            .get(if has_options { self.options } else { 0 }..)
            .unwrap_or_default();
        let reads_escapes = if has_options {
            self.interpret_backslash_escapes || (is_xpg && !self.no_interpret_backslash_escapes)
        } else {
            true
        };

        let mut trailing_newline = !(has_options && self.no_trailing_newline);
        let mut s: Vec<u8>;
        if reads_escapes {
            s = vec![];
            for (i, arg) in words.iter().enumerate() {
                if i > 0 {
                    s.push(b' ');
                }

                let (expanded_arg, keep_going) = escape::expand_backslash_escapes(
                    arg.as_str(),
                    escape::EscapeExpansionMode::EchoBuiltin,
                )?;
                s.extend_from_slice(&expanded_arg);

                if !keep_going {
                    trailing_newline = false;
                    break;
                }
            }
        } else {
            // Stand-ins print as the bytes they stand in for.
            s = brush_core::rawbytes::encode(&words.join(" ")).into_owned();
        }

        if trailing_newline {
            s.push(b'\n');
        }

        context.stdout().write_all(&s)?;
        context.stdout().flush()?;

        Ok(ExecutionResult::success())
    }
}
