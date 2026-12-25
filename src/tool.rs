//! A frame for smaller in-process commands (`cmp`, `rev`, `xxd`, …), whose
//! functions take arguments and an [`Io`] and return the exit status.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::PathBuf;

use brush_core::ExecutionResult;
use brush_core::commands::{CommandArg, ExecutionContext};
use brush_core::extensions::ShellExtensions;
use brush_core::openfiles::{OpenFile, OpenFiles};

use crate::builtin_io::{About, BROKEN_PIPE_STATUS, named_stream, os_error_text, system_file};
use crate::input::Source;
use crate::stop::Watched;
use crate::text_out::TextOut;

/// So much of an input is read in one step.
const PIECE: usize = 1 << 16;

/// What opens but cannot be read: the reason, told once.
struct Refuses(Option<io::Error>);

impl Read for Refuses {
    /// @param _room: stays as it is.
    fn read(&mut self, _room: &mut [u8]) -> io::Result<usize> {
        self.0.take().map_or(Ok(0), Err)
    }
}

/// Lets a folder open as on Unix, where only reading it fails; Windows opens none. @param opened: what came of the opening.
pub(crate) fn folder_opens(opened: io::Result<Box<dyn Read>>) -> io::Result<Box<dyn Read>> {
    match opened {
        Err(e) if e.kind() == io::ErrorKind::IsADirectory => Ok(Box::new(Refuses(Some(e)))),
        other => other,
    }
}

/// Opens an input operand when it is called.
pub(crate) type Opener = Box<dyn FnOnce() -> io::Result<Box<dyn Read>>>;

/// Starts a command for its input to be written; it is given the variables beside those of the shell.
type StartWriter<'a> = dyn Fn(&str, &[(&str, &str)]) -> Result<(io::PipeWriter, crate::popen::Running), String> + 'a;

/// Starts a command whose output is read.
type StartReader<'a> = dyn Fn(&str) -> Result<(io::PipeReader, crate::popen::Running), String> + 'a;

/// The system's program that a command line is left to, and its arguments where they are others than the built-in got.
type Left = (PathBuf, Option<Vec<String>>);

/// What a command reads and writes.
pub(crate) struct Io<'a> {
    pub out: TextOut<Box<dyn Write>>,
    /// Whether standard output is a terminal, for colour defaults.
    pub out_is_tty: bool,
    /// Whether standard input is a terminal.
    pub in_is_tty: bool,
    pub err: Box<dyn Write>,
    stdin: Box<dyn Read>,
    stdin_file: &'a dyn Fn() -> Option<File>,
    stdout_file: &'a dyn Fn() -> io::Result<Option<File>>,
    open_device: &'a dyn Fn(&str) -> Option<OpenFile>,
    /// Makes a name absolute against the shell's folder, as [`Io::path`] does.
    absolute: &'a dyn Fn(&str) -> PathBuf,
    /// Does it as [`Io::followed`] does.
    pub followed: &'a dyn Fn(&str) -> PathBuf,
    env: &'a dyn Fn(&str) -> Option<String>,
    system: &'a dyn Fn() -> Option<PathBuf>,
    /// The system's program the command line was left to, and its arguments where they are others than the built-in got.
    left_to: Option<Left>,
    left_with: Option<Vec<String>>,
    /// The status when standard output cannot be written to.
    pub write_failed: u8,
    /// Whether every byte is a character, as in the `C` locale.
    pub counts_bytes: bool,
    /// The variables a command started here would get.
    pub environment: &'a dyn Fn() -> Vec<(String, String)>,
    /// Starts a shell command to write to, with more variables: see [`crate::popen::write_to`].
    pub write_to: &'a StartWriter<'a>,
    /// Starts a shell command to read from: see [`crate::popen::read_from`].
    pub read_from: &'a StartReader<'a>,
}

impl Io<'_> {
    /// A name made absolute against the shell's folder, for what is about the name itself: `/dev/stdin` is the link. @param name: the name.
    pub fn path(&self, name: &str) -> PathBuf {
        (self.absolute)(name)
    }

    /// The absolute path of a file that is read, written or asked about: `/dev/stdin` is what the command has open there. @param name: its name.
    pub fn followed(&self, name: &str) -> PathBuf {
        (self.followed)(name)
    }

    /// Opens a file to be written from its start, or the pipe or device that the command has open under the name. @param name: the file.
    pub fn create(&self, name: &str) -> io::Result<Box<dyn Write>> {
        match self.shell_file(name) {
            Some(file) => Ok(Box::new(file)),
            None => {
                let path = self.followed(name);
                Ok(Box::new(File::create(&path).about_file(&path)?))
            }
        }
    }

    /// The shell variable `name` (the environment it was started with
    /// included), if set.
    pub fn env(&self, name: &str) -> Option<String> {
        (self.env)(name)
    }

    /// The time zone the shell's `TZ` names, else the system's.
    pub fn time_zone(&self) -> jiff::tz::TimeZone {
        crate::ls::time_zone(self.env("TZ").as_deref())
    }

    /// The system's own program of this name, if there is one.
    pub fn system_program(&self) -> Option<PathBuf> {
        (self.system)()
    }

    /// Leaves the command line to the system's own program of this name, before anything is read or written.
    /// @returns whether there is one: the built-in then returns at once, its status unused.
    pub fn leave_to_system(&mut self) -> bool {
        self.left_to = (self.system)().map(|program| (program, self.left_with.take()));
        self.left_to.is_some()
    }

    /// Leaves the rest of the work to the system's own program of this name. @param args: what it is to be started with. @returns as [`Io::leave_to_system`].
    pub fn leave_to_system_with(&mut self, args: Vec<String>) -> bool {
        self.left_with = Some(args);
        self.leave_to_system()
    }

    /// Ends a command line the built-in cannot take: left to the system's program, or refused with `status` after `message` and a newline.
    /// @param status: the status. @param message: what to say.
    pub fn refuse(&mut self, status: u8, message: &str) -> u8 {
        if !self.leave_to_system() {
            let _ = writeln!(self.err, "{message}");
        }
        status
    }

    /// @param name: an input operand: `-` is stdin, `/dev/…` a shell descriptor or the null device, anything else a file.
    pub fn open(&mut self, name: &str) -> io::Result<Box<dyn Read + '_>> {
        if name == "-" {
            return Ok(Box::new(&mut self.stdin));
        }
        self.opener(name)()
    }

    /// @param name: an input operand other than `-`. @returns what opens it, once it is called.
    pub fn opener(&self, name: &str) -> Opener {
        if let Some(dev) = self.device(name) {
            return Box::new(move || Ok(dev));
        }
        let path = self.followed(name);
        Box::new(move || {
            let source = Source::open(&path)?;
            Ok(Box::new(Watched(source)))
        })
    }

    /// What reads a name that stands for a device or a descriptor of the shell, if it is one. @param name: an input operand.
    pub fn device(&self, name: &str) -> Option<Box<dyn Read>> {
        self.shell_file(name).map(|file| Box::new(Watched(file)) as Box<dyn Read>)
    }

    /// The open file that a name stands for, if it names a device or a descriptor of the shell; no regular file, which is opened by its path. @param name: an operand.
    pub fn shell_file(&self, name: &str) -> Option<OpenFile> {
        (self.open_device)(name)
    }

    /// The file standard input is, for the questions only the system answers; none for the shell's own streams.
    pub fn stdin_file(&self) -> Option<File> {
        (self.stdin_file)()
    }

    /// The file standard output is, for the questions only the system answers; none for the shell's own streams, and an error if it is closed.
    pub fn stdout_file(&self) -> io::Result<Option<File>> {
        (self.stdout_file)()
    }

    /// Standard input itself, for a reader that keeps it; nothing is left to read here.
    pub fn take_stdin(&mut self) -> Box<dyn Read> {
        std::mem::replace(&mut self.stdin, Box::new(io::empty()))
    }

    /// An input operand opened as [`Io::open`] does, and standard output to copy it to. A folder opens on every system, as on Unix, and refuses to be read.
    /// @param name: the file, or `-`.
    pub fn open_beside_out(&mut self, name: &str) -> io::Result<(Box<dyn Read + '_>, &mut dyn Write)> {
        let from: Box<dyn Read + '_> = if name == "-" {
            Box::new(&mut self.stdin)
        } else if let Some(device) = self.device(name) {
            device
        } else {
            folder_opens(crate::input::open(&self.followed(name)).map(|file| Box::new(Watched(file)) as Box<dyn Read>))?
        };
        Ok((from, &mut self.out))
    }

    /// All of an input operand.
    pub fn read_all(&mut self, name: &str) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.open(name)?.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    /// Goes through an input operand piece by piece, so that what needs only its start is not kept waiting for its end.
    /// @param name: the operand. @param take: gets the bytes that it has left over and new ones behind them, where the new ones start, and whether that is all; it says how many it is done with.
    /// @returns why it cannot be read, with what `take` failed with within.
    pub fn in_pieces(
        &mut self,
        name: &str,
        mut take: impl FnMut(&mut dyn Write, &[u8], usize, bool) -> io::Result<usize>,
    ) -> io::Result<io::Result<()>> {
        let opened;
        let from: &mut dyn Read = if name == "-" {
            &mut self.stdin
        } else {
            opened = self.opener(name)()?;
            &mut { opened }
        };
        let (mut room, mut held) = (vec![0; PIECE], 0);
        loop {
            if held == room.len() {
                room.resize(2 * held, 0);
            }
            let read = match from.read(&mut room[held..]) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                read => read?,
            };
            let fresh = held;
            held += read;
            match take(&mut self.out, &room[..held], fresh, read == 0) {
                Ok(_) if read == 0 => return Ok(Ok(())),
                Ok(done) => {
                    room.copy_within(done..held, 0);
                    held -= done;
                }
                Err(e) => return Ok(Err(e)),
            }
        }
    }

    /// Standard input.
    pub fn stdin(&mut self) -> &mut dyn Read {
        &mut self.stdin
    }

    /// Writes `tool: message` and a newline to stderr, after what the command has said so far, as glibc's `error` does. @param tool: the command; @param message: what is wrong.
    pub fn complain(&mut self, tool: &str, message: &str) {
        let _ = self.out.flush();
        let _ = writeln!(self.err, "{tool}: {message}");
    }

    /// Writes `tool: message` and a newline to stderr at once, as the tools of util-linux do. @param tool: the command; @param message: what is wrong.
    pub fn warn(&mut self, tool: &str, message: &str) {
        let _ = writeln!(self.err, "{tool}: {message}");
    }

    /// Says that standard output cannot be written to, and lets go of what it did not take, so that it is said once.
    /// @param tool: the name the command runs by; @param e: the error.
    pub fn complain_out(&mut self, tool: &str, e: &io::Error) {
        self.let_go();
        self.complain_io(tool, "standard output", e);
    }

    /// Writes no more to standard output, not even what it has not taken yet.
    pub fn let_go(&mut self) {
        std::mem::replace(&mut self.out, TextOut::with_capacity(0, Box::new(io::sink()))).discard();
    }

    /// Refuses a command line as GNU's tools do; returns the status. @param tool: the command; @param message: what is wrong.
    pub fn misused(&mut self, tool: &str, message: &str) -> u8 {
        self.complain(tool, message);
        let _ = writeln!(self.err, "Try '{tool} --help' for more information.");
        1
    }

    /// Says what was asked for, a help or a version, and nothing else; returns the status. @param text: what to say.
    pub fn say(&mut self, text: &str) -> u8 {
        let _ = self.out.write_all(text.as_bytes());
        0
    }

    /// `tool: name: reason` for an I/O error on `name`. @param tool: the command; @param name: the file; @param e: what the system said.
    pub fn complain_io(&mut self, tool: &str, name: &str, e: &io::Error) {
        self.complain(tool, &format!("{name}: {}", os_error_text(e)));
    }
}

/// Runs a built-in made of `run`, or the system's program it leaves its command line to.
/// @param context: execution context; @param args: command arguments; @param run: the command's function.
pub(crate) async fn run_builtin<SE: ShellExtensions>(
    context: ExecutionContext<'_, SE>,
    args: Vec<CommandArg>,
    run: fn(&mut Io, &[&str]) -> u8,
) -> Result<ExecutionResult, brush_core::Error> {
    let texts = crate::builtin_io::arg_texts(&args);
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    match run_tool(&context, &texts, run) {
        Ok(status) => Ok(ExecutionResult::new(status)),
        Err((program, others)) => {
            let args = others.map_or(args, |others| others.into_iter().map(CommandArg::String).collect());
            crate::system::run(context, program, args).await
        }
    }
}

/// The status of `run`, or the system's program it left the command line to.
/// @param context: execution context; @param args: command arguments; @param run: command function; a closed pipe gives [`BROKEN_PIPE_STATUS`].
fn run_tool<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, args: &[&str], run: fn(&mut Io, &[&str]) -> u8) -> Result<u8, Left> {
    // @param name: the device.
    let open_device = |name: &str| named_stream(context, name);
    // @param name: a file.
    let absolute = |name: &str| crate::builtin_io::own_path(context, name);
    // @param name: a file.
    let followed = |name: &str| context.absolute_path(name);
    // @param name: the variable.
    let env = |name: &str| context.shell.exported_str(name).map(std::borrow::Cow::into_owned);
    let system = || crate::system::program(context);
    let stdin_file = || context.try_fd(OpenFiles::STDIN_FD).and_then(system_file);
    let stdout_file = || context.try_fd(OpenFiles::STDOUT_FD).map(system_file).ok_or_else(|| io::Error::other("Bad file descriptor"));
    let environment = || {
        let itself = context.shell.find_first_executable_in_path(&context.command_name);
        brush_core::commands::environment(context.shell, itself.as_deref())
    };
    // @param command: the command. @param more: the variables.
    let write_to = |command: &str, more: &[(&str, &str)]| crate::popen::write_to(context, command, more);
    let mut terminals = [false; 2];
    for (terminal, fd) in terminals.iter_mut().zip([OpenFiles::STDIN_FD, OpenFiles::STDOUT_FD]) {
        *terminal = context.try_fd(fd).is_some_and(|file| file.is_terminal());
    }
    let [in_is_tty, out_is_tty] = terminals;
    let mut io = Io {
        out: TextOut::with_capacity(64 * 1024, Box::new(Watched(context.stdout()))),
        out_is_tty,
        in_is_tty,
        err: Box::new(context.stderr()),
        stdin: Box::new(Watched(context.stdin())),
        stdin_file: &stdin_file,
        stdout_file: &stdout_file,
        open_device: &open_device,
        absolute: &absolute,
        followed: &followed,
        env: &env,
        system: &system,
        left_to: None,
        left_with: None,
        write_failed: 1,
        counts_bytes: context.shell.programs_count_bytes(),
        environment: &environment,
        write_to: &write_to,
        read_from: &|command| crate::popen::read_from(context, command),
    };
    let is_strict = io.env("POSIXLY_CORRECT").is_some();
    let status = crate::getopt::in_order(is_strict, || run(&mut io, args));
    if let Some(left) = io.left_to.take() {
        return Err(left);
    }
    Ok(match io.out.flush() {
        Ok(()) => status,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => BROKEN_PIPE_STATUS,
        Err(e) => {
            io.complain(&context.command_name, &format!("write error: {}", os_error_text(&e)));
            io.write_failed
        }
    })
}

/// How getopt words the first thing it does not know in an argument.
/// @param arg: the argument. @param known: the letters that may stand together before it.
pub(crate) fn unknown_option(arg: &str, known: &str) -> String {
    match arg.strip_prefix("--") {
        Some(long) => format!("unrecognized option '--{long}'"),
        None => format!("invalid option -- '{}'", arg[1..].chars().find(|c| !known.contains(*c)).unwrap_or('-')),
    }
}

/// Whether a write failed because the reader went away.
pub(crate) fn broken_pipe(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::BrokenPipe
}

/// Makes the brush builtin `$name` (command `$cmd`, described as `$what`)
/// around `$run: fn(&mut Io, &[&str]) -> u8`.
macro_rules! tool {
    ($name:ident, $cmd:literal, $what:literal, $run:path) => {
        crate::tool::tool!($name, $cmd, $what, $run, |_| false);
    };
    ($name:ident, $cmd:literal, $what:literal, $run:path, $leaves:expr) => {
        #[doc = concat!("The `", $cmd, "` builtin: ", $what, ".")]
        pub struct $name {
            args: Vec<brush_core::commands::CommandArg>,
        }

        impl brush_core::builtins::ParseArgs for $name {
            fn content(
                name: &str,
                content_type: brush_core::builtins::ContentType,
                _options: &brush_core::builtins::ContentOptions,
            ) -> Result<String, brush_core::Error> {
                Ok(match content_type {
                    brush_core::builtins::ContentType::ShortDescription => format!("{name} - {}\n", $what),
                    _ => String::new(),
                })
            }

            fn parse(invocation: brush_core::builtins::Invocation<'_>) -> Result<Self, brush_core::builtins::UsageError> {
                Ok(Self { args: invocation.into_args() })
            }
        }

        impl<SE: brush_core::extensions::ShellExtensions> brush_core::builtins::Builtin<SE> for $name {
            type Error = brush_core::Error;

            /// Runs the tool, or the system's program of this name where that one answers the arguments.
            /// @param context: the running command.
            async fn execute(
                self,
                context: brush_core::commands::ExecutionContext<'_, SE>,
            ) -> Result<brush_core::ExecutionResult, Self::Error> {
                let leaves: fn(&[brush_core::commands::CommandArg]) -> bool = $leaves;
                if leaves(&self.args)
                    && let Some(program) = crate::system::program(&context)
                {
                    return crate::system::run(context, program, self.args).await;
                }
                crate::tool::run_builtin(context, self.args, $run).await
            }
        }
    };
}
pub(crate) use tool;
