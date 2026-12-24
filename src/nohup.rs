//! In-process `nohup`, after GNU coreutils 9.12: a command that goes on when its terminal is closed.
//! Like `env`, it becomes the command, which so has the process number that `$!` gives for `nohup server > log &`. Windows has no `HUP`; what else `nohup` does, it does there too, without a program of that name.

use std::io::Write;

use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, Successor, UsageError};
use brush_core::commands::{CommandArg, ExecutionContext, ShellForCommand, SimpleCommand};
use brush_core::extensions::ShellExtensions;
use brush_core::openfiles::OpenFile;
use brush_core::{ExecutionResult, Shell};

use crate::builtin_io::{describe, gnu_quote};
use crate::env::{FAILED, print, refusal};
use crate::program::NOT_FOUND;

const USAGE: &str = "\
Usage: nohup COMMAND [ARG]...
  or:  nohup OPTION
Run COMMAND, ignoring hangup signals.

What would read from a terminal reads nothing; what would write to one is added
to nohup.out, or to $HOME/nohup.out if that cannot be written.

      --help     show this help
      --version  show the version

Status: that of COMMAND; 125 if nohup fails, 126 if COMMAND cannot be run, 127 if it is not found.
";
/// Where the output goes that a terminal would get.
const FILE: &str = "nohup.out";

/// What `nohup` runs, with its arguments. @param words: the arguments of `nohup`. @returns nothing where it does something else, or fails.
pub(crate) fn command_in(mut words: Vec<String>) -> Vec<String> {
    match words.first().map(String::as_str) {
        Some("--") => words.split_off(1),
        Some(option) if option.starts_with('-') && option != "-" => Vec::new(),
        _ => words,
    }
}

/// A shell like this one that ignores `HUP`, as what it runs then does. @param shell: the shell.
fn heedless<SE: ShellExtensions>(shell: &Shell<SE>) -> Box<Shell<SE>> {
    let mut own = shell.to_subshell();
    #[cfg(unix)]
    own.traps_mut().ignore_for_good([libc::SIGHUP]);
    #[cfg(windows)]
    let _ = &mut own;
    own
}

/// The command that `nohup` becomes, where there is no terminal to keep it from. @param shell: the shell. @param args: the name `nohup` and its arguments.
pub(crate) fn successor<SE: ShellExtensions>(shell: &mut Shell<SE>, args: &[CommandArg]) -> Option<Successor<SE>> {
    use std::io::IsTerminal;
    if std::io::stdin().is_terminal() || std::io::stdout().is_terminal() || std::io::stderr().is_terminal() {
        return None;
    }
    let command = command_in(args.iter().skip(1).map(ToString::to_string).collect());
    let mut own = heedless(shell);
    if refusal(&mut own, command.first()?).is_some() {
        return None;
    }
    Some(Successor { shell: Some(own), args: command.into_iter().map(CommandArg::String).collect(), argv0: None })
}

/// Has the command neither read from a terminal nor write to one, and says so. In its place standard input is open only for writing: what reads from it fails, rather than find an end. @param context: the running command. @returns why it cannot.
fn leave_terminal<SE: ShellExtensions>(context: &mut ExecutionContext<'_, SE>) -> Result<(), String> {
    let files = [0, 1, 2].map(|fd| context.params.try_fd(context.shell, fd));
    let [reads, writes, complains] = [0, 1, 2].map(|fd: usize| files[fd].as_ref().is_some_and(OpenFile::is_terminal));
    let [_, out, err] = files;
    let mut say_to = err;
    // @param text: what is done.
    let mut say = |text: &str| {
        if let Some(err) = &mut say_to {
            let _ = writeln!(err, "nohup: {text}");
        }
    };
    if reads {
        let null = std::fs::OpenOptions::new().write(true).open(if cfg!(windows) { "NUL" } else { "/dev/null" });
        context.params.set_fd(0, null.map_err(|e| format!("failed to render standard input unusable: {}", describe(&e)))?.into());
        if !writes && !complains {
            say("ignoring input");
        }
    }
    let mut out = out;
    if writes || complains && out.is_none() {
        let beside = context.shell.absolute_path(FILE);
        let at_home = context.shell.env_str("HOME").map(|home| context.shell.absolute_path(home.as_ref()).join(FILE));
        let places = [Some((beside, FILE.to_owned())), at_home.map(|path| (path.clone(), path.display().to_string()))];
        let mut opened = Err(String::new());
        for (path, name) in places.into_iter().flatten() {
            let mut options = std::fs::OpenOptions::new();
            options.append(true).create(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            match options.open(&path) {
                Ok(file) => {
                    opened = Ok((OpenFile::from(file), name));
                    break;
                }
                Err(e) => say(&format!("failed to open {}: {}", gnu_quote(&name), describe(&e))),
            }
        }
        let (file, name) = opened?;
        say(&format!("{}appending output to {}", if reads { "ignoring input and " } else { "" }, gnu_quote(&name)));
        if writes {
            context.params.set_fd(1, file.clone());
        }
        out = Some(file);
    } else if complains {
        say(&format!("{}redirecting stderr to stdout", if reads { "ignoring input and " } else { "" }));
    }
    if let Some(out) = out.filter(|_| complains) {
        context.params.set_fd(2, out);
    }
    Ok(())
}

/// The `nohup` builtin.
pub struct Nohup {
    args: Vec<CommandArg>,
}

impl ParseArgs for Nohup {
    /// @param name: the command. @param content_type: what is asked for. @param _options: unused.
    fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(match content_type {
            ContentType::ShortDescription => format!("{name} - run a command that ignores hangups\n"),
            _ => String::new(),
        })
    }

    /// @param invocation: the command line.
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.into_args() })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Nohup {
    type Error = brush_core::Error;

    /// @param context: the running command.
    async fn execute(self, mut context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let words: Vec<String> = self.args.iter().map(ToString::to_string).collect();
        let failed = if context.shell.env().is_set("POSIXLY_CORRECT") { NOT_FOUND } else { FAILED };
        let misuse = match words.first().map(String::as_str) {
            None => Some("missing operand".to_owned()),
            Some("--") if words.len() == 1 => Some("missing operand".to_owned()),
            Some("--help") => return Ok(ExecutionResult::new(print("nohup", &context, USAGE))),
            Some("--version") => {
                let version = concat!("nohup (lajush) ", env!("CARGO_PKG_VERSION"), "\n");
                return Ok(ExecutionResult::new(print("nohup", &context, version)));
            }
            Some(option) if option.starts_with("--") && option != "--" => Some(format!("unrecognized option '{option}'")),
            Some(option) if option.starts_with('-') && option.len() > 1 && option != "--" => {
                Some(format!("invalid option -- '{}'", option.chars().nth(1).unwrap_or_default()))
            }
            Some(_) => None,
        };
        if let Some(message) = misuse {
            let _ = writeln!(context.stderr(), "nohup: {message}\nTry 'nohup --help' for more information.");
            return Ok(ExecutionResult::new(failed));
        }
        let mut err = context.stderr();
        if let Err(message) = leave_terminal(&mut context) {
            if !message.is_empty() {
                let _ = writeln!(err, "nohup: {message}");
            }
            return Ok(ExecutionResult::new(failed));
        }
        let command = command_in(words);
        let mut own = heedless(context.shell);
        if let Some((status, why)) = refusal(&mut own, &command[0]) {
            let _ = writeln!(err, "nohup: failed to run command {why}");
            return Ok(ExecutionResult::new(status));
        }
        let args = command.iter().cloned().map(CommandArg::String);
        let mut run = SimpleCommand::new(ShellForCommand::ParentShell(&mut own), context.params, command[0].clone(), args);
        run.use_functions = false;
        Ok(run.execute().await?.wait().await?.into())
    }
}
