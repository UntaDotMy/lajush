//! Process substitutions, `<(…)` and `>(…)`: commands that run beside the one whose words they
//! stand in, which gets the name of a pipe to each.

use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt as _;

use brush_parser::ast::ProcessSubstitutionKind;

use crate::extensions::TaskSpawner as _;
use crate::openfiles::{OpenFile, OpenFiles};
use crate::traps::TrapSignal;
use crate::{
    ExecutionExitCode, ExecutionParameters, Shell, ShellFd, commands, error, extensions, sys,
};

/// The descriptor that the first pipe gets; the next ones go down from there, as in bash.
const FIRST_FD: ShellFd = 63;

/// The ends of pipes that a command keeps for the names in its words. Its copies close with it.
#[derive(Default)]
pub(crate) struct Pipes(Mutex<Ends>);

#[derive(Clone, Default)]
struct Ends {
    files: Vec<(ShellFd, OpenFile)>,
    /// How many of them belong to commands around this one, such as the call of a function that
    /// it's in.
    around: usize,
}

impl Clone for Pipes {
    fn clone(&self) -> Self {
        Self(Mutex::new(self.ends().clone()))
    }
}

impl Pipes {
    fn ends(&self) -> std::sync::MutexGuard<'_, Ends> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes that a command in another begins.
    pub(crate) fn begin_command(&mut self) {
        let ends = self.0.get_mut().unwrap_or_else(PoisonError::into_inner);
        ends.around = ends.files.len();
    }

    /// Returns those of the commands around this one alone.
    fn of_commands_around(&self) -> Self {
        let mut ends = self.ends().clone();
        ends.files.truncate(ends.around);
        Self(Mutex::new(ends))
    }

    /// Returns the end that has a descriptor.
    ///
    /// # Arguments
    ///
    /// * `fd` - The descriptor.
    pub(crate) fn get(&self, fd: ShellFd) -> Option<OpenFile> {
        self.ends()
            .files
            .iter()
            .find(|(known, _)| *known == fd)
            .map(|(_, file)| file.clone())
    }

    /// Returns all of them, with their descriptors.
    pub(crate) fn all(&self) -> Vec<(ShellFd, OpenFile)> {
        self.ends().files.clone()
    }

    /// Returns how many there are, for [`Self::keep`].
    pub(crate) fn count(&self) -> usize {
        self.ends().files.len()
    }

    /// Closes all but the first ones: those a redirection had made for it, which has its file.
    ///
    /// # Arguments
    ///
    /// * `count` - How many stay.
    pub(crate) fn keep(&self, count: usize) {
        let closed = self.ends().files.split_off(count);
        drop(closed);
    }
}

/// Starts the command of a process substitution. Returns the name of the pipe to it, which is
/// open until the command that has the name in its words is over.
///
/// # Arguments
///
/// * `shell` - The shell.
/// * `params` - The parameters of the command that gets the name.
/// * `kind` - Which way the pipe goes.
/// * `command` - The command, as it was written.
pub(crate) fn start<SE: extensions::ShellExtensions>(
    shell: &mut Shell<SE>,
    params: &ExecutionParameters,
    kind: ProcessSubstitutionKind,
    command: String,
) -> Result<String, error::Error> {
    // Bash runs nothing for it.
    if command.is_empty() {
        return Ok(command);
    }

    let mut fds = (OpenFiles::STDERR_FD + 1..=FIRST_FD).rev();
    let Some(fd) = fds.find(|fd| params.try_fd(shell, *fd).is_none()) else {
        return error::unimp("no available file descriptors");
    };
    let (reader, writer) = sys::pipes::pipe()?;
    let (reader, writer): (OpenFile, OpenFile) = (reader.into(), writer.into());

    // It has none of the pipes that this command has: with the end of another one that it would
    // keep open, what reads from that would never see its end.
    let mut child_params = params.clone();
    child_params.pipes = params.pipes.of_commands_around();
    child_params.stay_in_process_group();
    let (kept, input) = match kind {
        ProcessSubstitutionKind::Read => {
            child_params.set_fd(OpenFiles::STDOUT_FD, writer);
            (reader, None)
        }
        ProcessSubstitutionKind::Write => {
            child_params.set_fd(OpenFiles::STDIN_FD, reader.clone());
            (writer, Some(reader))
        }
    };

    shell.signals().starts_substitution();
    let mut subshell = shell.to_subshell();
    let keeps_last = !shell.options().tells_of_jobs() || shell.jobs().is_substitution();
    subshell.jobs_mut().start_substitution(keeps_last);
    let signals = Arc::clone(subshell.signals());
    signals.stands_apart();
    signals.says_nothing();
    if !shell.options().enable_job_control {
        subshell.traps_mut().ignore_interrupts();
    }
    let its_signals = Arc::clone(&signals);
    let text = command.clone();
    let parent_signals = Arc::clone(shell.signals());
    let task = async move {
        let stderr = child_params.try_stderr(&subshell);
        let run = commands::run_substitution_command(
            &mut subshell,
            &mut child_params,
            command,
            crate::interp::InPlace::AtEndRedirected,
        );
        let result = run.await.unwrap_or_else(|error| {
            subshell.report_error(stderr, &error);
            ExecutionExitCode::from(&error).into()
        });
        // The shell hears that it's over before what reads from it can see the end and be over too:
        // a trap for `CHLD` then runs right behind that command, as in bash.
        its_signals.report_ended_by(&result);
        parent_signals.send(TrapSignal::Signal(sys::signal::Signal::SIGCHLD));
        drop((child_params, subshell));
        Ok(result)
    };
    let mut handle =
        shell
            .task_spawner()
            .spawn_substitution(task, shell, &text, &signals, input.as_ref());
    drop(input);
    if let Some(info) = handle.info() {
        shell.jobs_mut().set_last_background(Arc::clone(info));
    }

    // Nobody would hear of one that couldn't start.
    if let Some(Err(error)) = (&mut handle).now_or_never() {
        return Err(error);
    }

    params.pipes.ends().files.push((fd, kept));
    Ok(std::format!("/dev/fd/{fd}"))
}
