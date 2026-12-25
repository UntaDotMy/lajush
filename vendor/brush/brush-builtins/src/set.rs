use std::io::Write;

use itertools::Itertools;

use brush_core::namedoptions::ShellOptionKind;
use brush_core::{ExecutionResult, builtins, variables};

/// How `set` is used, as its other wrong options have it.
const USAGE: &str = "set [-abefhkmnptuvxBCEHPT] [-o option-name] [--] [-] [arg ...]";

/// The letters of the options that can be set and unset, but for `o`.
const LETTERS: &str = "abefhkmnprtuvxBCEHPT";

/// Manage set-based shell options.
#[derive(winnow_args::Args)]
#[arg(
    plus_options,
    disable_help_short,
    disable_version_flag,
    disable_help_subcommand
)]
struct SetHelp {
    #[arg(sequence)]
    options: Vec<SetOption>,

    #[arg(positional)]
    positional_args: Vec<String>,
}

brush_winnow_args_adapter::impl_parse_args!(SetHelp);

/// One option, as `help` describes it.
#[derive(winnow_args::Occurrence)]
#[expect(dead_code, reason = "it only describes them for `help`")]
enum SetOption {
    /// Export variables on modification.
    #[arg(short = 'a', plus = 'a')]
    Allexport(bool),

    /// Notify job termination immediately.
    #[arg(short = 'b', plus = 'b')]
    Notify(bool),

    /// Exit on nonzero command exit.
    #[arg(short = 'e', plus = 'e')]
    Errexit(bool),

    /// Disable filename globbing.
    #[arg(short = 'f', plus = 'f')]
    Noglob(bool),

    /// Remember command locations.
    #[arg(short = 'h', plus = 'h')]
    Hashall(bool),

    /// Place all assignment args in command environment.
    #[arg(short = 'k', plus = 'k')]
    Keyword(bool),

    /// Enable job control.
    #[arg(short = 'm', plus = 'm')]
    Monitor(bool),

    /// Do not execute commands.
    #[arg(short = 'n', plus = 'n')]
    Noexec(bool),

    /// Real effective UID mismatch.
    #[arg(short = 'p', plus = 'p')]
    Privileged(bool),

    /// Restricted mode.
    #[arg(short = 'r', plus = 'r')]
    Restricted(bool),

    /// Exit after one command.
    #[arg(short = 't', plus = 't')]
    Onecmd(bool),

    /// Treat unset variables as error.
    #[arg(short = 'u', plus = 'u')]
    Nounset(bool),

    /// Print shell input lines.
    #[arg(short = 'v', plus = 'v')]
    Verbose(bool),

    /// Print commands and arguments.
    #[arg(short = 'x', plus = 'x')]
    Xtrace(bool),

    /// Perform brace expansion.
    #[arg(short = 'B', plus = 'B')]
    Braceexpand(bool),

    /// Disallow overwriting regular files via output redirection.
    #[arg(short = 'C', plus = 'C')]
    Noclobber(bool),

    /// Shell functions inherit ERR trap.
    #[arg(short = 'E', plus = 'E')]
    Errtrace(bool),

    /// Enable bang style history substitution.
    #[arg(short = 'H', plus = 'H')]
    Histexpand(bool),

    /// Do not resolve symlinks when changing dir.
    #[arg(short = 'P', plus = 'P')]
    Physical(bool),

    /// Shell functions inherit DEBUG and RETURN traps.
    #[arg(short = 'T', plus = 'T')]
    Functrace(bool),

    /// Set (`-o`) or unset (`+o`) the named option; alone, list the options.
    #[arg(
        short = 'o',
        plus = 'o',
        value_name = "OPT",
        default_missing = "",
        detached_only
    )]
    Named(bool, String),
}

/// The `set` builtin.
pub(crate) struct SetCommand {
    words: Vec<String>,
}

impl builtins::ParseArgs for SetCommand {
    fn content(
        name: &str,
        content_type: builtins::ContentType,
        options: &builtins::ContentOptions,
    ) -> Result<String, brush_core::Error> {
        SetHelp::content(name, content_type, options)
    }

    fn parse(invocation: builtins::Invocation<'_>) -> Result<Self, builtins::UsageError> {
        let args = invocation.into_args();
        Ok(Self {
            words: args.into_iter().map(String::from).collect(),
        })
    }
}

/// Why `set` does nothing.
enum Refusal {
    /// It's asked for its help.
    Help,
    /// There is no such option.
    Unknown(char, char),
}

/// Whether a word is one of options.
///
/// # Arguments
///
/// * `word` - The word.
fn has_options(word: &str) -> bool {
    word.len() > 1 && word.starts_with(['-', '+'])
}

/// Checks the options before any of them is set, up to a word that has none, which a lone `+` is
/// too.
///
/// # Arguments
///
/// * `words` - The arguments.
fn check(words: &[String]) -> Result<(), Refusal> {
    let mut words = words.iter().peekable();
    while let Some(word) = words.next_if(|word| has_options(word) && *word != "--") {
        if word == "--help" {
            return Err(Refusal::Help);
        }
        let mut letters = word.chars();
        let sign = letters.next().unwrap_or('-');
        while let Some(letter) = letters.next() {
            match letter {
                'o' => {
                    // What follows is the option's name, or not known to be anything else.
                    if letters.as_str().is_empty() {
                        words.next_if(|name| !has_options(name));
                    }
                    break;
                }
                _ if !LETTERS.contains(letter) => return Err(Refusal::Unknown(sign, letter)),
                _ => (),
            }
        }
    }
    Ok(())
}

impl<SE: brush_core::ShellExtensions> builtins::Builtin<SE> for SetCommand {
    type Error = brush_core::Error;

    async fn execute(
        self,
        mut context: brush_core::ExecutionContext<'_, SE>,
    ) -> Result<ExecutionResult, Self::Error> {
        if self.words.is_empty() {
            context.stdout().write_all(&display_all(&context)?)?;
            return Ok(ExecutionResult::success());
        }
        match check(&self.words) {
            Ok(()) => (),
            Err(Refusal::Help) => {
                let help = <Self as builtins::ParseArgs>::content(
                    &context.command_name,
                    builtins::ContentType::DetailedHelp,
                    &builtins::ContentOptions::default(),
                )?;
                writeln!(context.stdout(), "{}", help.trim_end())?;
                return builtins::misused(&context);
            }
            Err(Refusal::Unknown(sign, letter)) => {
                refuse(&context, sign, letter)?;
                // As in bash, a question isn't wrong.
                if letter == '?' {
                    return Ok(ExecutionResult::success());
                }
                return builtins::misused(&context);
            }
        }

        let mut words = self.words.as_slice();
        while let [word, rest @ ..] = words {
            match word.as_str() {
                "--" => {
                    context.shell.set_current_shell_args(rest.to_vec());
                    return Ok(ExecutionResult::success());
                }
                // It ends the options, and turns off -x and -v.
                "-" => {
                    let options = context.shell.options_mut();
                    options.print_commands_and_arguments = false;
                    options.print_shell_input_lines = false;
                    words = rest;
                    break;
                }
                word if word.starts_with(['-', '+']) => words = rest,
                _ => break,
            }
            if let Some(result) = apply(&mut context, word, &mut words)? {
                return Ok(result);
            }
        }
        // With nothing left, the parameters stay as they are.
        if !words.is_empty() {
            context.shell.set_current_shell_args(words.to_vec());
        }
        Ok(ExecutionResult::success())
    }
}

/// Sets or unsets the options that a word names. Returns what `set` ends with, if that's the end.
///
/// # Arguments
///
/// * `context` - The running command.
/// * `word` - The word.
/// * `rest` - Those behind it, of which each `o` takes one.
fn apply<SE: brush_core::ShellExtensions>(
    context: &mut brush_core::ExecutionContext<'_, SE>,
    word: &str,
    rest: &mut &[String],
) -> Result<Option<ExecutionResult>, brush_core::Error> {
    let by_letter = brush_core::namedoptions::options(ShellOptionKind::Set);
    let by_name = brush_core::namedoptions::options(ShellOptionKind::SetO);
    let mut letters = word.chars();
    let sign = letters.next().unwrap_or('-');
    let on = sign == '-';
    for letter in letters {
        if letter == 'r' && on {
            context.shell.restrict()?;
            continue;
        }
        if letter != 'o' {
            let is_kept = letter == 'r' && context.shell.options().restricted_shell;
            let known = LETTERS.contains(letter) && !is_kept;
            let Some(option) = by_letter
                .get(letter.encode_utf8(&mut [0; 4]))
                .filter(|_| known)
            else {
                refuse(context, sign, letter)?;
                return Ok(Some(ExecutionResult::general_error()));
            };
            option.set(context.shell.options_mut(), on);
            continue;
        }
        let name = rest.first();
        let Some(name) = name.filter(|name| !name.is_empty() && !name.starts_with(['-', '+']))
        else {
            list_named_options(context, on, &mut context.stdout())?;
            continue;
        };
        *rest = rest.get(1..).unwrap_or_default();
        let Some(option) = by_name.get(name) else {
            // Like bash, stop at the bad name: what follows is not applied.
            let command = &context.command_name;
            writeln!(
                context.complaint(),
                "{command}: {name}: invalid option name"
            )?;
            return builtins::misused(context).map(Some);
        };
        option.set(context.shell.options_mut(), on);
        let is_posix = context.shell.options().posix_mode;
        context.shell.set_posix_mode(is_posix)?;
    }
    Ok(None)
}

/// Says that there is no such option.
///
/// # Arguments
///
/// * `context` - The running command.
/// * `sign` - What stands before the option.
/// * `letter` - The option.
fn refuse(
    context: &brush_core::ExecutionContext<'_, impl brush_core::ShellExtensions>,
    sign: char,
    letter: char,
) -> Result<(), brush_core::Error> {
    let command = &context.command_name;
    writeln!(
        context.complaint(),
        "{command}: {sign}{letter}: invalid option"
    )?;
    say_usage(context)
}

/// Says how `set` is used.
///
/// # Arguments
///
/// * `context` - The running command.
fn say_usage(
    context: &brush_core::ExecutionContext<'_, impl brush_core::ShellExtensions>,
) -> Result<(), brush_core::Error> {
    writeln!(context.stderr(), "{}: usage: {USAGE}", context.command_name)?;
    Ok(())
}

/// `set -o` (`on`) or `set +o`: every option, as a table or as the commands restoring it.
fn list_named_options(
    context: &brush_core::ExecutionContext<'_, impl brush_core::ShellExtensions>,
    on: bool,
    output: &mut impl Write,
) -> Result<(), brush_core::Error> {
    for option in brush_core::namedoptions::options(ShellOptionKind::SetO)
        .iter()
        .sorted_by_key(|option| option.name)
    {
        let value = option.definition.get(context.shell.options());
        if on {
            writeln!(
                output,
                "{:15}\t{}",
                option.name,
                if value { "on" } else { "off" }
            )?;
        } else {
            writeln!(
                output,
                "set {} {}",
                if value { "-o" } else { "+o" },
                option.name
            )?;
        }
    }
    Ok(())
}

fn display_all(
    context: &brush_core::ExecutionContext<'_, impl brush_core::ShellExtensions>,
) -> Result<Vec<u8>, brush_core::Error> {
    let mut output = Vec::new();

    for (name, var) in context.shell.env().iter().sorted_by_key(|v| v.0) {
        if !var.is_enumerable() {
            continue;
        }

        if matches!(var.value(), variables::ShellValue::Dynamic { .. }) {
            continue;
        }

        if !var.value().is_set() {
            continue;
        }

        let value = var
            .value()
            .format(variables::FormatStyle::Basic, context.shell)?;
        // Nothing is shown as just that.
        let value = if value == "''" { "" } else { &value };
        writeln!(output, "{name}={value}")?;
    }

    if !context.shell.options().posix_mode {
        for (_name, registration) in context.shell.funcs().iter().sorted_by_key(|v| v.0) {
            writeln!(output, "{}", registration.definition())?;
        }
    }

    Ok(output)
}
