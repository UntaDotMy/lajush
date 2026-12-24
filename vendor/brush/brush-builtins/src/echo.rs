use std::io::Write;

use brush_core::{ExecutionResult, builtins, escape, options::RuntimeOptions, rawbytes};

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

/// The options in front of the words.
#[derive(Default)]
struct Asked {
    /// How many words they are.
    count: usize,
    /// Whether there's no newline after the text.
    is_bare: bool,
    /// Whether escapes are read.
    reads_escapes: bool,
    /// Whether they're kept.
    keeps_escapes: bool,
}

/// Finds the options in front of the words. One that has any other letter is a word to print, as is
/// all that follows it, so nothing here can be wrong.
///
/// # Arguments
///
/// * `args` - The words.
fn asked(args: &[String]) -> Asked {
    let mut asked = Asked::default();
    for word in args {
        let Some(letters) = word.strip_prefix('-').filter(|letters| {
            !letters.is_empty() && letters.bytes().all(|c| matches!(c, b'n' | b'e' | b'E'))
        }) else {
            break;
        };
        asked.count += 1;
        for letter in letters.bytes() {
            if letter == b'n' {
                asked.is_bare = true;
            } else {
                asked.reads_escapes = letter == b'e';
                asked.keeps_escapes = letter == b'E';
            }
        }
    }
    asked
}

/// Reads the command.
///
/// # Arguments
///
/// * `invocation` - The command.
fn words(invocation: builtins::Invocation<'_>) -> EchoCommand {
    let args = invocation.into_args().into_iter().map(String::from);
    let args: Vec<String> = args.collect();
    let asked = asked(&args);
    EchoCommand {
        no_trailing_newline: asked.is_bare,
        interpret_backslash_escapes: asked.reads_escapes,
        no_interpret_backslash_escapes: asked.keeps_escapes,
        options: asked.count,
        args,
    }
}

/// Returns what the command prints.
///
/// # Arguments
///
/// * `args` - The command's words, without its name.
/// * `options` - The shell's options.
pub(crate) fn text(
    args: &[String],
    options: &RuntimeOptions,
) -> Result<Vec<u8>, brush_core::Error> {
    text_of(args, &asked(args), options)
}

/// Returns what the command prints, given the options in front of the words.
///
/// # Arguments
///
/// * `args` - The command's words, without its name.
/// * `asked` - The options.
/// * `options` - The shell's options.
fn text_of(
    args: &[String],
    asked: &Asked,
    options: &RuntimeOptions,
) -> Result<Vec<u8>, brush_core::Error> {
    // With the option `xpg_echo` on, escapes are read unless `-E` is given; in POSIX mode, there
    // are no options then.
    let is_xpg = options.echo_builtin_expands_escape_sequences;
    let has_options = !(is_xpg && options.posix_mode);
    let words = args
        .get(if has_options { asked.count } else { 0 }..)
        .unwrap_or_default();
    let reads_escapes = if has_options {
        asked.reads_escapes || (is_xpg && !asked.keeps_escapes)
    } else {
        true
    };

    let mut text = Vec::with_capacity(words.iter().map(|word| word.len() + 1).sum());
    for (i, word) in words.iter().enumerate() {
        if i > 0 {
            text.push(b' ');
        }
        if reads_escapes {
            let mode = escape::EscapeExpansionMode::EchoBuiltin;
            let (expanded, keep_going) = escape::expand_backslash_escapes(word, mode)?;
            text.extend_from_slice(&expanded);
            if !keep_going {
                return Ok(text);
            }
        } else {
            // Stand-ins print as the bytes they stand in for.
            text.extend_from_slice(&rawbytes::encode(word));
        }
    }
    if !(has_options && asked.is_bare) {
        text.push(b'\n');
    }
    Ok(text)
}

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for EchoCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<brush_core::ExecutionResult, Self::Error> {
        let asked = Asked {
            count: self.options,
            is_bare: self.no_trailing_newline,
            reads_escapes: self.interpret_backslash_escapes,
            keeps_escapes: self.no_interpret_backslash_escapes,
        };
        let text = text_of(&self.args, &asked, context.shell.options())?;
        context.stdout().write_all(&text)?;
        context.stdout().flush()?;

        Ok(ExecutionResult::success())
    }
}
