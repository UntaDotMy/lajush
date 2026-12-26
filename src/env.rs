//! In-process `env` and `printenv`, after GNU coreutils 9.12.
//! `env` becomes the command it runs, as it does natively: a program is the shell's own child, with its process number, signals and status, and a command of lajush's runs inside lajush. `-S` splits its string by GNU's rules (quotes, backslashes, `${NAME}`, `#`). Variables print sorted by name, then those that the command line adds, in its order. A value prints as it is, as every release before coreutils 9.11 has it; `QUOTING_STYLE` does not quote it. The options about signals go to the system's `env`; Windows has no signals, and there they change nothing. Windows programs need `SYSTEMROOT`, `SYSTEMDRIVE` and `WINDIR` to start, so `-i` leaves them these, as Cygwin does.

use std::cell::OnceCell;
use std::io::{self, Read, Write};

use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, Successor, UsageError};
use brush_core::commands::{CommandArg, ExecutionContext, ShellForCommand, SimpleCommand, environment};
use brush_core::env::ShellEnvironment;
use brush_core::extensions::ShellExtensions;
use brush_core::{ExecutionResult, Shell, ShellVariable};

use crate::builtin_io::{BROKEN_PIPE_STATUS, gnu_quote, maybe_quote, named_stream, os_error_text};
use crate::getopt::{Item, Spec, scan_to, scan_to_operand};
use crate::ls::quoteaf;
use crate::program::{NOT_FOUND, findable};
use crate::tool::{Io, tool};

/// The status when `env` itself fails, and `nohup`.
pub(crate) const FAILED: u8 = 125;
/// Where programs are looked for when there is no `PATH`.
#[cfg(unix)]
const USUAL_PATH: &str = "/bin:/usr/bin";
/// What no Windows program starts without.
#[cfg(windows)]
const NEEDED: [&str; 3] = ["SYSTEMROOT", "SYSTEMDRIVE", "WINDIR"];

const SPLIT: (char, &str) = ('S', "split-string");
/// The blanks stand for options that nobody means: `#!/usr/bin/env -i program` gives them all as one argument.
const SPEC: Spec = Spec {
    flags: "iv0 \t\n\u{b}\u{c}\r",
    valued: "aCSu",
    long: &[
        ("argv0", true),
        ("ignore-environment", false),
        ("env0-from", true),
        ("null", false),
        ("unset", true),
        ("chdir", true),
        ("default-signal", false),
        ("ignore-signal", false),
        ("block-signal", false),
        ("list-signal-handling", false),
        ("debug", false),
        ("split-string", true),
        ("help", false),
        ("version", false),
    ],
    optional: &["default-signal", "ignore-signal", "block-signal"],
};
const USAGE: &str = "\
Usage: env [OPTION]... [-] [NAME=VALUE]... [COMMAND [ARG]...]
Run COMMAND with each NAME set to VALUE, or print the variables.

  -i, --ignore-environment    start with no variables; so does a lone -
  -u, --unset=NAME            take a variable out
      --env0-from=FILE        add the variables of FILE, each ended by a NUL byte
  -C, --chdir=DIR             run COMMAND in DIR
  -a, --argv0=ARG             give COMMAND this name for itself
  -S, --split-string=TEXT     split TEXT into arguments, for #! lines
  -0, --null                  end each variable with a NUL byte, not a newline
  -v, --debug                 say what is done
      --default-signal[=SIG], --ignore-signal[=SIG], --block-signal[=SIG],
      --list-signal-handling  the system's env does these; without effect on Windows
      --help                  show this help
      --version               show the version

Status: that of COMMAND; 125 if env fails, 126 if COMMAND cannot be run, 127 if it is not found.
";
const PRINTENV: Spec = Spec { flags: "0", valued: "", long: &[("null", false), ("help", false), ("version", false)], optional: &[] };
const PRINTENV_USAGE: &str = "\
Usage: printenv [OPTION]... [NAME]...
Print the values of the variables, or all variables with their names.

  -0, --null     end each with a NUL byte, not a newline
      --help     show this help
      --version  show the version

Status: 0 if every NAME is set, 1 if not, 2 for a wrong option.
";

/// Variables with their values, in the order in which they print.
type Variables = Vec<(String, String)>;

/// Finds the value of a variable by its name.
type Look<'a> = dyn Fn(&str) -> Option<String> + 'a;

/// What a command line asks for.
#[derive(Default)]
struct Plan {
    clears: bool,
    is_nul: bool,
    /// The file that `--env0-from` names.
    from: Option<String>,
    dir: Option<String>,
    argv0: Option<String>,
    unset: Vec<String>,
    added: Variables,
    command: Vec<String>,
    /// What `-v` has it say.
    steps: Option<Vec<String>>,
}

/// Why nothing is run.
enum Stop {
    /// This is printed.
    Say(&'static str),
    /// It fails with this message.
    Fault(String),
    /// It fails with this message and the hint to the help.
    Misuse(String),
    /// The system's `env` can do it.
    Leave,
}

impl Plan {
    /// Notes a step, if they are told. @param step: what is done.
    fn tell(&mut self, step: impl FnOnce() -> String) {
        if let Some(steps) = &mut self.steps {
            steps.push(step());
        }
    }

    /// Reads a command line. @param words: the arguments. @param look: finds the variables there are, for `-S`.
    fn read(mut words: Vec<String>, look: &Look<'_>) -> Result<Self, Stop> {
        let mut plan = Self::default();
        let mut rest = loop {
            let texts: Vec<&str> = words.iter().map(String::as_str).collect();
            let (items, next) = scan_to(&texts, &SPEC, SPLIT);
            let mut text = None;
            for item in items {
                match item.map_err(Stop::Misuse)? {
                    Item::Short('i', _) | Item::Long("ignore-environment", _) => plan.clears = true,
                    Item::Short('0', _) | Item::Long("null", _) => plan.is_nul = true,
                    Item::Short('v', _) | Item::Long("debug", _) => plan.steps = plan.steps.or_else(|| Some(Vec::new())),
                    Item::Short('u', name) | Item::Long("unset", name) => plan.unset.extend(name),
                    Item::Short('C', dir) | Item::Long("chdir", dir) => plan.dir = dir,
                    Item::Short('a', name) | Item::Long("argv0", name) => plan.argv0 = name,
                    Item::Short('S', value) | Item::Long("split-string", value) => text = value,
                    Item::Long("env0-from", file) => plan.from = file,
                    Item::Long("help", _) => return Err(Stop::Say(USAGE)),
                    Item::Long("version", _) => return Err(Stop::Say(concat!("env (lajush) ", env!("CARGO_PKG_VERSION"), "\n"))),
                    Item::Short(blank, _) => {
                        let message = format!("invalid option -- '{blank}'\nenv: use -[v]S to pass options in shebang lines");
                        return Err(Stop::Misuse(message));
                    }
                    Item::Long(..) if cfg!(unix) => return Err(Stop::Leave),
                    Item::Long(..) | Item::Operand(_) => {}
                }
            }
            let mut rest = words.split_off(next);
            let Some(text) = text else { break rest };
            words = split(&text, look).map_err(Stop::Fault)?;
            for (at, word) in words.iter().enumerate() {
                let step = if at == 0 { format!("split -S:  {}\n into:     ", gnu_quote(&text)) } else { "     &     ".to_owned() };
                plan.tell(|| step + &gnu_quote(word));
            }
            words.append(&mut rest);
        };
        if rest.first().is_some_and(|word| word == "-") {
            plan.clears = true;
            rest.remove(0);
        }
        let end = rest.iter().position(|word| !word.contains('=')).unwrap_or(rest.len());
        plan.command = rest.split_off(end);
        plan.added = rest.iter().filter_map(|word| word.split_once('=')).map(|(name, value)| (name.to_owned(), value.to_owned())).collect();
        if let Some(name) =
            plan.unset.iter().find(|name| name.is_empty() || name.contains('=')).filter(|_| !plan.clears || plan.from.is_some())
        {
            return Err(Stop::Fault(format!("cannot unset {}: Invalid argument", gnu_quote(name))));
        }
        let misuse = match plan.command.is_empty() {
            false if plan.is_nul => "cannot specify --null (-0) with command",
            true if plan.dir.is_some() => "must specify command with --chdir (-C)",
            true if plan.argv0.is_some() => "must specify command with --argv0 (-a)",
            _ => return Ok(plan),
        };
        Err(Stop::Misuse(misuse.to_owned()))
    }

    /// The variables that the command gets. @param given: those there are. @param read: gives what the file holds that adds some.
    fn variables(&mut self, given: Variables, read: impl FnOnce(&str) -> io::Result<Vec<u8>>) -> Result<Variables, Stop> {
        let mut variables = given;
        if self.clears {
            self.tell(|| "clearing environment".to_owned());
            variables.clear();
        }
        if let Some(file) = &self.from {
            let bytes = read(file).map_err(|e| Stop::Fault(format!("cannot read {}: {}", quoteaf(file), os_error_text(&e))))?;
            if bytes.last().is_some_and(|last| *last != 0) {
                return Err(Stop::Fault(format!("{}: file must end with a NUL byte", maybe_quote(file))));
            }
            let mut steps = Vec::new();
            for entry in bytes.split(|b| *b == 0).filter(|entry| !entry.is_empty()) {
                let entry = brush_core::rawbytes::decode(entry);
                match entry.split_once('=') {
                    Some((name, value)) => put(&mut variables, name, value),
                    None if cfg!(windows) => {
                        return Err(Stop::Fault(format!("invalid variable specification {} in {}", quoteaf(&entry), quoteaf(file))));
                    }
                    None => {}
                }
                if self.steps.is_some() && !self.clears {
                    let step = if entry.contains('=') { "setting:  " } else { "adding:   " };
                    steps.push(format!("{step} {}", gnu_quote(&*entry)));
                }
            }
            for step in steps {
                self.tell(|| step);
            }
        }
        for name in std::mem::take(&mut self.unset) {
            self.tell(|| format!("unsetting: {}", gnu_quote(&name)));
            variables.retain(|(other, _)| *other != name);
        }
        for (name, value) in std::mem::take(&mut self.added) {
            self.tell(|| format!("setting:   {}", gnu_quote(&format!("{name}={value}"))));
            put(&mut variables, &name, &value);
        }
        Ok(variables)
    }

    /// The shell that the command runs in: it has the variables, and none of the functions and other variables of the one that runs `env`. @param shell: that one. @param variables: the variables.
    fn shell<SE: ShellExtensions>(&mut self, shell: &Shell<SE>, variables: Variables) -> Result<Box<Shell<SE>>, Stop> {
        let mut own = shell.to_subshell();
        if let Some(dir) = self.dir.take() {
            self.tell(|| format!("change dir: {}", gnu_quote(&dir)));
            // @param e: why not.
            let refused = |e: brush_core::Error| {
                let why = match e.kind() {
                    brush_core::ErrorKind::UnusableDirectory(_, why) => why.clone(),
                    _ => e.to_string(),
                };
                Stop::Fault(format!("cannot change directory to {}: {why}", quoteaf(&dir)))
            };
            own.set_working_dir(&dir).map_err(refused)?;
        }
        let had = std::mem::replace(own.env_mut(), ShellEnvironment::of_program());
        own.funcs_mut().clear();
        #[cfg(unix)]
        drop(had);
        #[cfg(unix)]
        let beside = [("PATH", ShellVariable::new(USUAL_PATH))];
        #[cfg(windows)]
        let beside = beside(&own, &had);
        for (name, variable) in beside {
            let _ = own.env_mut().set_global(name, variable);
        }
        for (name, value) in variables {
            let mut variable = ShellVariable::new(value);
            variable.export();
            let _ = own.env_mut().set_global(name, variable);
        }
        Ok(own)
    }
}

/// What a shell without variables has all the same: the way to the programs, which is not handed on, and what Windows programs need to start, which is. @param shell: the shell. @param had: its variables until now.
#[cfg(windows)]
fn beside<SE: ShellExtensions>(shell: &Shell<SE>, had: &ShellEnvironment) -> Vec<(&'static str, ShellVariable)> {
    // @param name: the variable.
    let kept = |name: &'static str| had.get_str(name, shell).map(|value| (name, ShellVariable::new(value.into_owned())));
    let mut beside: Vec<_> = ["PATH", "PATHEXT"].into_iter().filter_map(kept).collect();
    for (name, mut variable) in NEEDED.into_iter().filter_map(kept) {
        variable.export();
        beside.push((name, variable));
    }
    beside
}

/// Sets a variable: in its place, or as the last. @param variables: the others. @param name: its name. @param value: its value.
fn put(variables: &mut Variables, name: &str, value: &str) {
    match variables.iter_mut().find(|(other, _)| other == name) {
        Some((_, old)) => value.clone_into(old),
        None => variables.push((name.to_owned(), value.to_owned())),
    }
}

/// The variables that a program would get, by name. @param shell: the shell. @param itself: where `env` is, for `_`.
fn given<SE: ShellExtensions>(shell: &Shell<SE>, itself: Option<&std::path::Path>) -> Variables {
    let mut variables = environment(shell, itself);
    variables.sort_by(|(a, _), (b, _)| (a == "_").cmp(&(b == "_")).then_with(|| a.cmp(b)));
    variables
}

/// The value of a variable. @param all: the variables. @param name: its name.
fn value(all: &Variables, name: &str) -> Option<String> {
    all.iter().find(|(other, _)| other == name).map(|(_, value)| value.clone())
}

/// The words of a string, as `-S` splits it. @param text: the string. @param look: finds the variables that `${NAME}` stands for.
fn split(text: &str, look: &Look<'_>) -> Result<Vec<String>, String> {
    let (mut words, mut word, mut quote) = (Vec::new(), None::<String>, None);
    let mut rest = text.chars();
    while let Some(c) = rest.next() {
        let plain = match (c, quote) {
            ('\'' | '"', None) => {
                (quote, word) = (Some(c), word.or_else(|| Some(String::new())));
                continue;
            }
            ('\'' | '"', Some(open)) if open == c => {
                quote = None;
                continue;
            }
            (' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r', None) => {
                words.extend(word.take());
                continue;
            }
            ('#', None) if word.is_none() => break,
            ('\\', Some('\'')) if !rest.as_str().starts_with(['\\', '\'']) => c,
            ('\\', _) => match (rest.next(), quote) {
                (Some(c @ ('"' | '#' | '$' | '\'' | '\\')), _) => c,
                (Some('_'), Some(_)) => ' ',
                (Some('_'), None) => {
                    words.extend(word.take());
                    continue;
                }
                (Some('c'), Some(_)) => return Err("'\\c' must not appear in double-quoted -S string".to_owned()),
                (Some('c'), None) => break,
                (Some('f'), _) => '\u{c}',
                (Some('n'), _) => '\n',
                (Some('r'), _) => '\r',
                (Some('t'), _) => '\t',
                (Some('v'), _) => '\u{b}',
                (Some(other), _) => return Err(format!("invalid sequence '\\{other}' in -S")),
                (None, _) => return Err("invalid backslash at end of string in -S".to_owned()),
            },
            ('$', None | Some('"')) => {
                let after = rest.as_str();
                let name = after.strip_prefix('{').and_then(|after| after.split_once('}')).map(|(name, _)| name);
                let Some(name) = name.filter(|name| brush_core::env::valid_variable_name(name)) else {
                    return Err(format!("only ${{VARNAME}} expansion is supported, error at: ${after}"));
                };
                if let Some(value) = look(name) {
                    word.get_or_insert_default().push_str(&value);
                }
                rest = after[name.len() + 2..].chars();
                continue;
            }
            _ => c,
        };
        word.get_or_insert_default().push(plain);
    }
    if quote.is_some() {
        return Err("no terminating quote in -S string".to_owned());
    }
    words.extend(word);
    Ok(words)
}

/// The command that `env` becomes, where it need not say anything itself. @param shell: the shell. @param args: the name `env` and its arguments.
/// The variables are put together only once they are asked for: `_` is where `env` is, for which every folder of `PATH` may have to be looked in.
pub(crate) fn successor<SE: ShellExtensions>(shell: &mut Shell<SE>, args: &[CommandArg]) -> Option<Successor<SE>> {
    // @param shell: the shell.
    let itself = |shell: &Shell<SE>| given(shell, shell.find_first_executable_in_path("env").as_deref());
    let known = OnceCell::new();
    let words = args.iter().skip(1).map(ToString::to_string).collect();
    let mut plan = Plan::read(words, &|name| value(known.get_or_init(|| itself(shell)), name)).ok()?;
    if plan.command.is_empty() || plan.steps.is_some() || plan.from.as_deref().is_some_and(|file| file == "-" || file.starts_with("/dev/"))
    {
        return None;
    }
    let given = if plan.clears { Vec::new() } else { known.into_inner().unwrap_or_else(|| itself(shell)) };
    let variables = plan.variables(given, |file| read(shell, file)).ok()?;
    let mut own = plan.shell(shell, variables).ok()?;
    yield_to_program(&mut own, &plan);
    if refusal(&mut own, &plan.command[0]).is_some() {
        return None;
    }
    Some(Successor { shell: Some(own), args: plan.command.into_iter().map(CommandArg::String).collect(), argv0: plan.argv0 })
}

/// The command that `env` would run, with its arguments, as far as they are known before the shell expands them. @param words: the arguments of `env`.
pub(crate) fn command_in(words: Vec<String>) -> Vec<String> {
    Plan::read(words, &|_| None).map(|plan| plan.command).unwrap_or_default()
}

/// Why a command cannot be run, if so: the status, and what to say. @param shell: the shell. @param name: the command.
pub(crate) fn refusal<SE: ShellExtensions>(shell: &mut Shell<SE>, name: &str) -> Option<(u8, String)> {
    let (status, why) = match findable(shell, name) {
        #[cfg(unix)]
        Ok(()) if name.contains('/') && !crate::system::may(&shell.absolute_path(name), libc::X_OK) => {
            (crate::program::CANNOT_INVOKE, "Permission denied".to_owned())
        }
        Ok(()) => return None,
        Err(refused) => refused,
    };
    Some((status, format!("{}: {why}", gnu_quote(name))))
}

/// Has the system's program run for a command of lajush's that is to go by another name, which it can't tell. @param shell: the shell it runs in. @param plan: what it is.
fn yield_to_program<SE: ShellExtensions>(shell: &mut Shell<SE>, plan: &Plan) {
    let name = &plan.command[0];
    if plan.argv0.is_none() || shell.find_first_executable_in_path(name).is_none() {
        return;
    }
    if let Some(own) = shell.builtins_mut().get_mut(name) {
        own.set_enabled(false);
    }
}

/// The `env` builtin.
pub struct Env {
    args: Vec<CommandArg>,
}

impl ParseArgs for Env {
    /// @param name: the command. @param content_type: what is asked for. @param _options: unused.
    fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(match content_type {
            ContentType::ShortDescription => format!("{name} - run a command with other variables, or print them\n"),
            _ => String::new(),
        })
    }

    /// @param invocation: the command line.
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.into_args() })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Env {
    type Error = brush_core::Error;

    /// @param context: the running command.
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let mut err = context.stderr();
        let status = match prepare(&context, &self.args, &mut err) {
            Ok(Ready::Print(text)) => return Ok(ExecutionResult::new(print("env", &context, &text))),
            Ok(Ready::Run(mut own, plan)) => match refusal(&mut own, &plan.command[0]) {
                Some((status, message)) => {
                    let _ = writeln!(err, "env: {message}");
                    if status == NOT_FOUND && plan.command[0].contains(|c: char| c.is_ascii_whitespace() || c == '\u{b}') {
                        let _ = writeln!(err, "env: use -[v]S to pass options in shebang lines");
                    }
                    status
                }
                None => {
                    yield_to_program(&mut own, &plan);
                    let words = plan.command.iter().cloned().map(CommandArg::String);
                    let mut command =
                        SimpleCommand::new(ShellForCommand::ParentShell(&mut own), context.params, plan.command[0].clone(), words)
                            .as_program();
                    command.argv0 = plan.argv0;
                    return Ok(command.execute().await?.wait().await?.into());
                }
            },
            Err(Stop::Say(text)) => print("env", &context, text),
            Err(Stop::Leave) if let Some(program) = crate::system::program(&context) => {
                return crate::system::run(context, program, self.args).await;
            }
            Err(Stop::Leave) => {
                let _ = writeln!(err, "env: only the system's env handles signals, and there is none");
                FAILED
            }
            Err(Stop::Fault(message)) => {
                let _ = writeln!(err, "env: {message}");
                FAILED
            }
            Err(Stop::Misuse(message)) => {
                let _ = writeln!(err, "env: {message}\nTry 'env --help' for more information.");
                FAILED
            }
        };
        Ok(ExecutionResult::new(status))
    }
}

/// Writes what was asked for; returns the status. @param name: the command. @param context: the running command. @param text: the text.
pub(crate) fn print<SE: ShellExtensions>(name: &str, context: &ExecutionContext<'_, SE>, text: &str) -> u8 {
    let mut out = context.stdout();
    match out.write_all(&brush_core::rawbytes::encode(text)).and_then(|()| out.flush()) {
        Ok(()) => 0,
        Err(e) if crate::tool::broken_pipe(&e) => BROKEN_PIPE_STATUS,
        Err(e) => {
            let _ = writeln!(context.stderr(), "{name}: write error: {}", os_error_text(&e));
            FAILED
        }
    }
}

/// What `env` is to do now.
enum Ready<SE: ShellExtensions> {
    Print(String),
    Run(Box<Shell<SE>>, Plan),
}

/// What an ordinary file holds. @param shell: the shell, which knows where it is. @param file: its name.
fn read<SE: ShellExtensions>(shell: &Shell<SE>, file: &str) -> io::Result<Vec<u8>> {
    crate::stop::read(&shell.absolute_path(file))
}

/// Reads a command line of `env` and does what comes before the command. @param context: the running command. @param args: the arguments. @param err: where the steps are told.
fn prepare<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, args: &[CommandArg], err: &mut impl Write) -> Result<Ready<SE>, Stop> {
    let shell = &*context.shell;
    let given = given(shell, shell.find_first_executable_in_path(&context.command_name).as_deref());
    let mut plan = Plan::read(args.iter().map(ToString::to_string).collect(), &|name| value(&given, name))?;
    let variables = plan.variables(given, |file| {
        let mut all = Vec::new();
        if file == "-" {
            crate::stop::Watched(context.stdin()).read_to_end(&mut all)?;
        } else if let Some(mut open) = named_stream(context, file) {
            open.read_to_end(&mut all)?;
        } else {
            all = read(shell, file)?;
        }
        Ok(all)
    });
    let ready = match variables {
        Ok(variables) if plan.command.is_empty() => {
            let end = if plan.is_nul { '\0' } else { '\n' };
            Ok(Ready::Print(variables.iter().map(|(name, value)| format!("{name}={value}{end}")).collect()))
        }
        Ok(variables) => plan.shell(shell, variables).map(|own| Ready::Run(own, Plan::default())),
        Err(stop) => Err(stop),
    };
    if let Some(name) = plan.argv0.clone() {
        plan.tell(|| format!("argv0:     {}", gnu_quote(&name)));
    }
    if let (Ok(Ready::Run(..)), Some(first)) = (&ready, plan.command.first().map(gnu_quote)) {
        plan.tell(|| format!("executing: {first}"));
        for (at, word) in plan.command.clone().iter().enumerate() {
            plan.tell(|| format!("   arg[{at}]= {}", gnu_quote(word)));
        }
    }
    for step in plan.steps.iter().flatten() {
        let _ = writeln!(err, "{step}");
    }
    Ok(match ready? {
        Ready::Run(own, _) => Ready::Run(own, plan),
        print => print,
    })
}

/// Runs `printenv`; returns its status. @param io: the command's streams. @param args: its arguments.
fn printenv(io: &mut Io, args: &[&str]) -> u8 {
    let mut end = '\n';
    let (items, first) = scan_to_operand(args, &PRINTENV);
    for item in items {
        match item {
            Err(message) => return 2 * io.misused("printenv", &message),
            Ok(Item::Short('0', _) | Item::Long("null", _)) => end = '\0',
            Ok(Item::Long("help", _)) => return io.say(PRINTENV_USAGE),
            Ok(Item::Long(..)) => return io.say(concat!("printenv (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Ok(_) => {}
        }
    }
    io.write_failed = 2;
    let mut variables = (io.environment)();
    variables.sort();
    if first == args.len() {
        for (name, value) in variables {
            let _ = write!(io.out, "{name}={value}{end}");
        }
        return 0;
    }
    let mut status = 0;
    for name in &args[first..] {
        match variables.iter().find(|(other, _)| other == name) {
            Some((_, value)) => {
                let _ = write!(io.out, "{value}{end}");
            }
            None => status = 1,
        }
    }
    status
}
tool!(PrintEnv, "printenv", "print environment variables", printenv);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_string_is_split_as_gnu_does() {
        let given = [("A", "x y"), ("E", "")].map(|(name, value)| (name.to_owned(), value.to_owned())).to_vec();
        let cases: [(&str, Result<&[&str], &str>); 22] = [
            ("a b\t c ", Ok(&["a", "b", "c"])),
            ("", Ok(&[])),
            ("'a b' \"c d\"e", Ok(&["a b", "c de"])),
            ("'' \"\"", Ok(&["", ""])),
            (r"a\_b 'a\_b' ", Ok(&["a", r"b", r"a\_b"])),
            (r#""a\_b""#, Ok(&["a b"])),
            (r"a\tb\nc", Ok(&["a\tb\nc"])),
            (r"a\cb c", Ok(&["a"])),
            ("a #b c", Ok(&["a"])),
            ("a#b", Ok(&["a#b"])),
            (r"\#a", Ok(&["#a"])),
            ("${A}z", Ok(&["x yz"])),
            ("a ${E} ${NO} b", Ok(&["a", "", "b"])),
            ("'${A}'", Ok(&["${A}"])),
            ("\"${A}\"", Ok(&["x y"])),
            (r"'a\'b\\c'", Ok(&[r"a'b\c"])),
            (r"\$A", Ok(&["$A"])),
            ("$A b", Err("only ${VARNAME} expansion is supported, error at: $A b")),
            ("${9}", Err("only ${VARNAME} expansion is supported, error at: ${9}")),
            ("'a", Err("no terminating quote in -S string")),
            (r"a\", Err("invalid backslash at end of string in -S")),
            (r#""a\cb""#, Err("'\\c' must not appear in double-quoted -S string")),
        ];
        for (text, expected) in cases {
            let expected = expected.map(|words| words.iter().map(|word| (*word).to_owned()).collect::<Vec<_>>()).map_err(str::to_owned);
            assert_eq!(split(text, &|name| value(&given, name)), expected, "{text}");
        }
    }
}
