//! Bundled GNU coreutils (uutils) that ship inside the lajush binary.
//!
//! uutils write to the process's own standard streams, so each one runs as a
//! child process, busybox-style: `lajush <name> <args>`. That way shell
//! redirections, pipes and the shell's working directory apply to it exactly
//! as they do to any external program. This form is internal, not part of the
//! documented CLI.
//!
//! The name goes in argv\[1\], not argv\[0\], because Windows cannot set a
//! child's argv\[0\]; uutils is told to read its name from argv\[1\] so its
//! messages say `ls:`, not `lajush.exe:`.
//!
//! The shim builtin follows brush-shell's
//! `src/bundled.rs`, used under its MIT license:
//!
//! ```text
//! MIT License
//!
//! Copyright (c) 2024 reuben olinsky
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy
//! of this software and associated documentation files (the "Software"), to deal
//! in the Software without restriction, including without limitation the rights
//! to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
//! copies of the Software, and to permit persons to whom the Software is
//! furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in all
//! copies or substantial portions of the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
//! IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
//! FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//! AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
//! LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
//! OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
//! SOFTWARE.
//! ```

use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, Named, ParseArgs, Registration, UsageError};
use brush_core::commands::{self, CommandArg, ExecutionContext};
use brush_core::extensions::ShellExtensions;
use brush_core::results::ExecutionSpawnResult;
use brush_core::{ExecutionExitCode, ExecutionResult};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;

/// Names that stay with the native program of the same name, unbundled:
/// their output is compatible enough, and agents rarely need the GNU form.
pub const NATIVE_NAMES: &[&str] = &["hostname", "whoami", "more"];

type BundledFn = fn(Vec<OsString>) -> i32;

/// All bundled commands, keyed by name.
pub fn registry() -> &'static HashMap<String, BundledFn> {
    static REGISTRY: OnceLock<HashMap<String, BundledFn>> = OnceLock::new();
    REGISTRY.get_or_init(brush_coreutils_builtins::bundled_commands)
}

/// The bundled commands the shell runs, each in a process of its own: all but [`NATIVE_NAMES`] and those it has a version of. The shells are lajush itself.
pub(crate) const SHIMS: &Named<crate::engine::Extensions> = &[
    ("bash", Registration::of::<Shim>().program()),
    ("csplit", Registration::of::<Shim>().program()),
    ("dd", Registration::of::<Shim>().program()),
    ("dircolors", Registration::of::<Shim>().program()),
    ("factor", Registration::of::<Shim>().program()),
    ("numfmt", Registration::of::<Shim>().program()),
    ("pr", Registration::of::<Shim>().program()),
    ("ptx", Registration::of::<Shim>().program()),
    ("sh", Registration::of::<Shim>().program()),
    ("shred", Registration::of::<Shim>().program()),
    ("sync", Registration::of::<Shim>().program()),
    ("tsort", Registration::of::<Shim>().program()),
];

/// Whether the shell starts lajush again for this command, so that it runs in a process of its own. @param name: the command.
pub(crate) fn is_shim(name: &str) -> bool {
    SHIMS.iter().any(|&(shim, _)| shim == name)
}

/// Whether [`dispatch`] runs `name` as a bundled command.
pub fn is_bundled(name: &str) -> bool {
    !crate::SUBCOMMANDS.contains(&name) && registry().contains_key(name)
}

/// If the first of `args` (argv without argv\[0\]) names a bundled command and is not one of [`crate::SUBCOMMANDS`], runs it with `args` as its argv and returns its exit code; otherwise returns `None`.
/// @param args: the process's arguments.
pub fn dispatch(args: &[OsString]) -> Option<i32> {
    let name = args.first()?.to_str()?;
    if !is_bundled(name) {
        return None;
    }
    let func = registry().get(name)?;
    // Must run before the command first asks uucore for its name (it is cached).
    uucore::set_utility_is_second_arg();
    Some(quiet_broken_pipe(name, || func(args.to_vec())))
}

/// Runs a bundled command as a GNU program runs when its reader goes away (`seq 9 | od | head -1`): `SIGPIPE` ends it, with status 141 and no message. `SIGPIPE` is put back to its default, which Rust's runtime changed to ignored, unless the shell ignores it (`trap '' PIPE`).
/// @param _name: the command, which only Windows needs. @param run: the command's work. @returns its status.
#[cfg(unix)]
fn quiet_broken_pipe(_name: &str, run: impl FnOnce() -> i32) -> i32 {
    if !crate::os_signals::ignored_at_start().contains(&libc::SIGPIPE) {
        // SAFETY: setting a signal's disposition to its default.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
    run()
}

/// Windows has no `SIGPIPE`: a write to a pipe with no reader fails, and the command says so on stderr and exits 1. While stdout is a pipe and stderr is not a console, stderr goes through a filter that drops those messages; a command that had one ends with 141.
/// @param name: the command's name. @param run: runs it.
#[cfg(windows)]
fn quiet_broken_pipe(name: &str, run: impl FnOnce() -> i32) -> i32 {
    use std::io::{BufRead, Write};
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_CHAR, FILE_TYPE_PIPE, GetFileType};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle};
    // SAFETY: plain queries of this process's standard handles.
    let (out, err) = unsafe { (GetStdHandle(STD_OUTPUT_HANDLE), GetStdHandle(STD_ERROR_HANDLE)) };
    // SAFETY: as above; an invalid handle gives FILE_TYPE_UNKNOWN.
    if unsafe { GetFileType(out) != FILE_TYPE_PIPE || GetFileType(err) == FILE_TYPE_CHAR } {
        return run();
    }
    let Ok((reader, writer)) = brush_core::openfiles::pipe() else { return run() };
    // SAFETY: the handle stays this process's stderr, put back below.
    if unsafe { SetStdHandle(STD_ERROR_HANDLE, writer.as_raw_handle()) } == 0 {
        return run();
    }
    let prefix = format!("{name}: ");
    let raw_err = err as usize;
    let filter = std::thread::spawn(move || {
        // SAFETY: the original stderr outlives this thread (joined below)
        // and is never closed through this File.
        let target = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_handle(raw_err as _) });
        let mut target: &std::fs::File = &target;
        let mut lines = std::io::BufReader::new(reader);
        let mut line = Vec::new();
        let mut dropped = false;
        while lines.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            if is_broken_pipe_message(&line, &prefix) {
                dropped = true;
            } else {
                let _ = target.write_all(&line);
            }
            line.clear();
        }
        dropped
    });
    let code = run();
    // SAFETY: putting back the handle taken above.
    unsafe { SetStdHandle(STD_ERROR_HANDLE, err) };
    drop(writer);
    let dropped = filter.join().unwrap_or(false);
    if dropped && code != 0 { i32::from(crate::builtin_io::BROKEN_PIPE_STATUS) } else { code }
}

/// Whether a line is a command's message that the reader of its standard output went away.
/// @param line: the line. @param prefix: what the command's messages begin with.
#[cfg(any(windows, test))]
fn is_broken_pipe_message(line: &[u8], prefix: &str) -> bool {
    let text = String::from_utf8_lossy(line);
    let text = text.trim_end();
    text.starts_with(prefix)
        && (text.ends_with(": Broken pipe") || text.contains("The pipe is being closed") || text.ends_with("(os error 232)"))
}

/// Bundled commands whose operands name files. Run as programs of their own, they would read an MSYS drive path (`/c/dir/f`) as `\c\dir\f` on the current drive, so [`relaunch`] gives them the path the shell reads (`C:/dir/f`, by [`file_arg`]).
/// Commands whose arguments are text, not files (`echo`, `printf`, `expr`, `basename`, …), get theirs as written.
const FILE_NAMES: &[&str] = &["csplit", "dd", "pr", "ptx", "shred", "tsort"];

/// An argument with the path in it made the one the shell reads: an MSYS drive path the Windows path it names, and `x/../f` nothing where there is no `x` ([`brush_core::sys::fs::with_real_parents`]). The path is the whole argument, or the value of `--name=value` (and of `dd`'s `if=` and `of=`).
/// Anything else, and every argument off Windows, is kept. @param name: the command. @param dir: where it runs. @param arg: the argument.
fn file_arg(name: &str, dir: &Path, arg: CommandArg) -> CommandArg {
    let CommandArg::String(text) = &arg else { return arg };
    let (option, value) = match text.split_once('=') {
        Some((option, value)) if option.starts_with("--") || (name == "dd" && matches!(option, "if" | "of")) => (Some(option), value),
        _ => (None, text.as_str()),
    };
    let written = Path::new(value);
    let drive = brush_core::sys::fs::msys_drive_path(written);
    let is_drive = drive.is_some();
    let path = brush_core::sys::fs::with_real_parents(dir, drive.unwrap_or_else(|| written.to_path_buf()));
    if !is_drive && path == written {
        return arg;
    }
    let path = path.to_string_lossy();
    CommandArg::String(option.map_or_else(|| path.to_string(), |option| format!("{option}={path}")))
}

/// The builtin behind every bundled name.
pub struct Shim {
    args: Vec<CommandArg>,
}

impl ParseArgs for Shim {
    fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(match content_type {
            ContentType::ShortDescription => format!("{name} - bundled GNU command\n"),
            _ => String::new(),
        })
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.into_args() })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Shim {
    type Error = brush_core::Error;

    /// Runs the system's own program where it has one, as bash does, and like bash looks for it once (`hash`); this binary has them for a system without.
    /// @param context: the running command.
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let is_shell = crate::bash_cli::SHELL_NAMES.contains(&context.command_name.as_str());
        let is_ours = is_shell || cfg!(windows);
        let program = if is_ours { None } else { context.shell.find_first_executable_in_path_using_cache(context.command_name.as_str()) };
        match program {
            Some(program) => crate::system::run(context, program, self.args).await,
            None => relaunch(context, self.args).await,
        }
    }
}

/// Runs a bundled command by starting this binary again; returns its status.
/// @param context: the running command, whose name says which. @param args: its arguments.
pub(crate) async fn relaunch<SE: ShellExtensions>(
    context: ExecutionContext<'_, SE>,
    args: Vec<CommandArg>,
) -> Result<ExecutionResult, brush_core::Error> {
    let Ok(exe) = crate::self_exe::path() else {
        let _ = writeln!(context.stderr(), "lajush: cannot find its own executable");
        return Ok(ExecutionExitCode::CannotExecute.into());
    };
    let name = context.command_name.clone();
    // args[0] is dropped by the external-command path; argv0 below names the child.
    let words = std::iter::once("").chain(crate::self_exe::before_arguments(&exe).iter().copied()).chain([name.as_str()]);
    let mut child_args: Vec<CommandArg> = words.map(|word| CommandArg::String(word.to_owned())).collect();
    if FILE_NAMES.contains(&name.as_str()) {
        let dir = context.shell.working_dir();
        child_args.extend(args.into_iter().map(|arg| file_arg(&name, dir, arg)));
    } else {
        child_args.extend(args);
    }
    let mut cmd = commands::SimpleCommand::new(
        commands::ShellForCommand::ParentShell(context.shell),
        context.params,
        brush_core::rawbytes::path_text(&exe).into_owned(),
        child_args,
    );
    cmd.use_functions = false;
    // On Unix the child keeps this program's path as argv[0], as it does on
    // Windows (which has no separate argv[0]): named `sh` or `bash` there,
    // it would read its first argument as a script when a file of that name
    // is in the folder.
    #[cfg(windows)]
    {
        cmd.argv0 = Some(name);
    }
    match cmd.in_place_of_builtin().execute().await? {
        ExecutionSpawnResult::StartedProcess(child) => crate::launch::wait(child).await,
        other => Ok(other.wait().await?.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn drive_paths_become_the_windows_paths_they_name() {
        // @param name: the command. @param text: its argument.
        let given = |name: &str, text: &str| file_arg(name, Path::new(""), CommandArg::String(text.to_owned())).to_string();
        assert_eq!(given("cp", "/c/dir/f"), "C:/dir/f");
        assert_eq!(given("mv", "/d"), "D:\\");
        assert_eq!(given("cp", "--target-directory=/c/x"), "--target-directory=C:/x");
        assert_eq!(given("dd", "of=/c/x"), "of=C:/x");
        // Not a drive path, or not where the command reads a path.
        assert_eq!(given("cp", "if=/c/x"), "if=/c/x");
        assert_eq!(given("cp", "/cd/x"), "/cd/x");
        assert_eq!(given("cp", "dir/f"), "dir/f");
        assert_eq!(given("cp", "-r"), "-r");
        assert_eq!(given("mv", "no_such_dir/../f"), r"no_such_dir\f");
        assert_eq!(given("mv", "src/../f"), "src/../f");
    }

    #[test]
    fn broken_pipe_messages_are_told_apart() {
        let p = "od: ";
        assert!(is_broken_pipe_message(b"od: Broken pipe\n", p));
        assert!(is_broken_pipe_message(b"od: error writing 'standard output': The pipe is being closed.\r\n", p));
        assert!(is_broken_pipe_message(b"od: write error: The pipe is being closed. (os error 232)\n", p));
        assert!(!is_broken_pipe_message(b"base64: Broken pipe\n", p), "another command's message");
        assert!(!is_broken_pipe_message(b"od: x: No such file or directory\n", p));
        assert!(!is_broken_pipe_message(b"Broken pipe\n", p));
    }

    #[test]
    fn no_subcommand_is_a_bundled_name() {
        for sub in crate::SUBCOMMANDS {
            assert!(!registry().contains_key(*sub), "subcommand {sub} collides with a bundled command");
        }
    }

    /// @returns whether the shell runs a command of this name in its own process.
    /// @param name: the command.
    fn runs_itself(name: &str) -> bool {
        crate::engine::COMMANDS.has(name) && !is_shim(name)
    }

    #[test]
    fn every_bundled_command_is_known_to_the_shell() {
        let bundled = registry().keys().map(String::as_str).filter(|name| !NATIVE_NAMES.contains(name) && !runs_itself(name));
        let mut names: Vec<&str> = bundled.chain(crate::bash_cli::SHELL_NAMES.iter().copied()).collect();
        names.sort_unstable();
        assert_eq!(names, SHIMS.iter().map(|&(name, _)| name).collect::<Vec<_>>());
    }

    #[test]
    fn native_names_are_not_bundled_or_shimmed() {
        for n in NATIVE_NAMES {
            assert!(!registry().contains_key(*n), "{n} is bundled again; the native program owns it");
            assert!(!is_shim(n));
            assert!(!is_bundled(n));
        }
    }
}
