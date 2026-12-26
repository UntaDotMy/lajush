//! Commands run as GNU's `popen` and `system` run them through `/bin/sh`:
//! for `sed`'s `e` command and `awk`'s pipes and `system()`.

use std::io::{PipeReader, PipeWriter, Read};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;

use brush_core::commands::ExecutionContext;
use brush_core::extensions::ShellExtensions;
use brush_core::openfiles::{OpenFile, OpenFiles};
use brush_core::{ShellFd, ShellValue, ShellVariable, rawbytes};

use crate::stop::Here;

/// Why a command has no status: its thread is gone, or it was told to stop.
const STOPPED: &str = "the command's thread stopped";

/// Runs a command for its output, as GNU's `popen` does for reading, and gives all it wrote; not its status, at which GNU `sed` does not look.
/// @param context: the running built-in; @param command: the command.
pub(crate) fn run_command<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, command: &[u8]) -> Result<Vec<u8>, String> {
    let (mut output, running) = read_from(context, &rawbytes::decode(command))?;
    let mut out = Vec::new();
    let read = output.read_to_end(&mut out);
    drop(output);
    running.wait()?;
    crate::stop::check();
    read.map(|_| out).map_err(|e| e.to_string())
}

/// Runs a command as `system` does and gives its status. @param context: the running built-in; @param command: the command.
pub(crate) fn run<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, command: &str) -> Result<u8, String> {
    let done = start(context, command, &[], None)?.wait();
    crate::stop::check();
    done
}

/// Starts a command to write to: gives the write end of its input at once. Its own failures are its status.
/// @param context: the running built-in; @param command: the command; @param more: variables that it gets beside those of the shell.
pub(crate) fn write_to<SE: ShellExtensions>(
    context: &ExecutionContext<'_, SE>,
    command: &str,
    more: &[(&str, &str)],
) -> Result<(PipeWriter, Running), String> {
    let (reader, writer) = std::io::pipe().map_err(|e| crate::builtin_io::os_error_text(&e))?;
    Ok((writer, start(context, command, more, Some((OpenFiles::STDIN_FD, reader.into())))?))
}

/// Starts a command to read from: gives the read end of its output at once, so that one that never ends can be read too. Its own failures are its status.
/// @param context: the running built-in; @param command: the command.
pub(crate) fn read_from<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, command: &str) -> Result<(PipeReader, Running), String> {
    let (reader, writer) = std::io::pipe().map_err(|e| crate::builtin_io::os_error_text(&e))?;
    Ok((reader, start(context, command, &[], Some((OpenFiles::STDOUT_FD, writer.into())))?))
}

/// A command that was started and still runs, on a thread of its own. Dropped without a [`Running::wait`], it finishes on its own.
pub(crate) struct Running(JoinHandle<Result<u8, String>>);

impl Running {
    /// Its status, once it has ended; the caller's end of a pipe to it is dropped before, or it may never.
    pub(crate) fn wait(self) -> Result<u8, String> {
        self.0.join().unwrap_or_else(|_| Err(STOPPED.into()))
    }
}

/// Starts a command as GNU's `popen` starts it through `/bin/sh`: in a new shell that has of the caller what a program has ([`Inherited`]).
/// @param context: the running built-in; @param command: the command, as written: `/bin/sh` would see no Windows path rewriting either; @param more: variables that it gets beside those of the shell; @param pipe: the end of a pipe it has, and in place of which descriptor.
fn start<SE: ShellExtensions>(
    context: &ExecutionContext<'_, SE>,
    command: &str,
    more: &[(&str, &str)],
    pipe: Option<(ShellFd, OpenFile)>,
) -> Result<Running, String> {
    let mut inherited = Inherited::of(context);
    inherited.vars.extend(more.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())));
    if let Some((fd, end)) = pipe {
        inherited.files.retain(|(held, _)| *held != fd);
        inherited.files.push((fd, end));
    }
    let command = command.to_string();
    let here = Here::now();
    let thread = std::thread::Builder::new()
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .max_blocking_threads(crate::config::MAX_BLOCKING_THREADS)
                .build()
                .map_err(|e| e.to_string())?;
            let own = crate::driver::Own::new(runtime);
            let spawner = crate::spawner::ShellTaskSpawner::within(&here, own.helper());
            let whole = run_in_new_shell(inherited, command, spawner.clone());
            let result = here.run(whole, |whole| own.run(whole)).unwrap_or_else(|| Err(STOPPED.into()));
            crate::spawner::finish_in_background(own.into_runtime(), spawner);
            result
        })
        .map_err(|e| crate::builtin_io::os_error_text(&e))?;
    Ok(Running(thread))
}

/// What `/bin/sh` has of the shell that starts it, as any program has: nothing else of that shell reaches it.
struct Inherited {
    /// The exported variables.
    vars: Vec<(String, String)>,
    cwd: PathBuf,
    /// The file mask, and what `ulimit` set.
    limits: brush_core::limits::Limits,
    /// The signals that are ignored, and stay so.
    ignored: Vec<i32>,
    /// The open files.
    files: Vec<(ShellFd, OpenFile)>,
}

impl Inherited {
    /// @param context: the running built-in.
    fn of<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>) -> Self {
        let shell = &*context.shell;
        let vars = shell.env().iter_exported().filter_map(|(name, var)| match var.resolve_value(shell) {
            ShellValue::String(value) => Some((name.to_owned(), value)),
            _ => None,
        });
        Self {
            vars: vars.collect(),
            cwd: shell.working_dir().to_path_buf(),
            limits: shell.limits().clone(),
            ignored: shell.traps().ignored_signals(false),
            files: context.iter_fds().collect(),
        }
    }

    /// A new shell that has all this, as `sh` runs. @param spawner: admits its tasks.
    async fn into_shell(self, spawner: crate::spawner::ShellTaskSpawner) -> Result<crate::engine::Shell, brush_core::Error> {
        let mut shell = crate::engine::new_named_shell_with_spawner(Some("sh".into()), Vec::new(), spawner).await?;
        let others: Vec<String> = shell.env().iter_exported().map(|(name, _)| name.to_owned()).collect();
        for name in others {
            shell.env_mut().unset(&name)?;
        }
        for (name, value) in self.vars {
            let mut var = ShellVariable::new(value);
            var.export();
            shell.set_env_global(&name, var)?;
        }
        shell.set_working_dir(&self.cwd)?;
        *shell.limits_mut() = self.limits;
        shell.traps_mut().ignore_for_good(self.ignored);
        shell.replace_open_files(self.files.into_iter());
        shell.options_mut().reads_env_file = false;
        shell.set_posix_mode(true)?;
        Ok(shell)
    }
}

/// Runs the command in its new shell, whose descriptors go with it: a pipe's other end meets its end then. Gives the status.
/// @param inherited: what the shell has of its caller; @param command: what `sh -c` would run; @param spawner: admits its tasks.
async fn run_in_new_shell(inherited: Inherited, command: String, spawner: crate::spawner::ShellTaskSpawner) -> Result<u8, String> {
    let mut shell = inherited.into_shell(spawner).await.map_err(|e| e.to_string())?;
    let result = shell.run_dash_c_command(&command).await;
    let signals = Arc::clone(shell.signals());
    drop(shell);
    crate::background::settle(signals.root(), std::time::Duration::ZERO).await;
    Ok(result.map_or(127, |result| result.exit_code.into()))
}
