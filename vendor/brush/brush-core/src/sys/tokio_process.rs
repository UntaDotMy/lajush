//! Process management utilities

use std::process::{ExitStatus, Stdio};

use crate::{
    ExecutionResult, ShellFd,
    openfiles::OpenFiles,
    processes::{ChildProcess, LaunchRequest, ProcessGroup},
    sys::commands::{
        self, CommandClosedStreamsExt, CommandExt, CommandFdInjectionExt, CommandFgControlExt,
        CommandLimitsExt, CommandSignalsExt,
    },
};

pub(crate) type ProcessId = i32;

/// How long a thread waits for a process that may end at once, before it does something else
/// until it hears of the end: longer than small programs take.
#[cfg(target_os = "linux")]
const MOMENT: std::time::Duration = std::time::Duration::from_millis(3);

/// Starts a native child process.
///
/// # Arguments
///
/// * `command` - The process to start.
pub(crate) fn spawn(command: LaunchRequest) -> std::io::Result<ChildProcess> {
    let process_group = command.process_group;
    let Started { pid, end, exited } = start(command)?;
    let pgid = match process_group {
        ProcessGroup::Inherit | ProcessGroup::Placed(_) => None,
        ProcessGroup::Join(pgid) => Some(pgid),
        ProcessGroup::New { .. } | ProcessGroup::NewSession | ProcessGroup::Apart => pid,
    };
    let exited = async move { exited.await.map(ExecutionResult::from) };
    Ok(ChildProcess::from_future(exited).native_child(pid, pgid, end))
}

/// A process that has been started.
struct Started<F> {
    pid: Option<ProcessId>,
    /// What a thread can wait with for its end.
    end: Option<ProcessEnd>,
    /// Waits for its end.
    exited: F,
}

/// Starts a process.
#[cfg(target_os = "linux")]
fn start(
    command: LaunchRequest,
) -> std::io::Result<Started<impl Future<Output = std::io::Result<ExitStatus>>>> {
    let child = crate::sys::platform::child::Child::start(command)?;
    Ok(Started {
        pid: Some(child.pid()),
        end: child.end().map(std::sync::Arc::clone).map(ProcessEnd),
        exited: child.wait(),
    })
}

/// Starts a process.
#[cfg(not(target_os = "linux"))]
fn start(
    command: LaunchRequest,
) -> std::io::Result<Started<impl Future<Output = std::io::Result<ExitStatus>>>> {
    // See `CreateOptions::kill_external_commands_on_drop` (false for ordinary shells).
    let kill_on_drop = command.kill_on_drop;

    let limits = command.limits.clone();
    let mut command = tokio::process::Command::from(compose_std_command(command)?);
    command.kill_on_drop(kill_on_drop);
    let mut child = limits.with_file_mask(|| command.spawn())?;

    #[expect(clippy::cast_possible_wrap)]
    let pid = child.id().map(|id| id as ProcessId);
    if pid.is_none() {
        tracing::warn!("could not retrieve pid for child process");
    }
    Ok(Started {
        pid,
        end: None,
        exited: async move { child.wait().await },
    })
}

/// What tells a thread that a process has ended.
#[cfg(target_os = "linux")]
pub(crate) struct ProcessEnd(std::sync::Arc<std::os::fd::OwnedFd>);

/// What tells a thread that a process has ended: nothing here.
#[cfg(not(target_os = "linux"))]
pub(crate) struct ProcessEnd(std::convert::Infallible);

impl ProcessEnd {
    /// Has this thread wait until the process has ended, or for a moment.
    #[cfg(target_os = "linux")]
    pub(crate) fn wait_briefly(&self) {
        crate::sys::platform::poll::wait_for_descriptor(&self.0, MOMENT);
    }

    /// Has this thread wait until the process has ended, or for a moment.
    #[cfg(not(target_os = "linux"))]
    pub(crate) const fn wait_briefly(&self) {
        match self.0 {}
    }
}

/// Replaces the current process with a new one. Returns only if that fails, with
/// the reason why.
///
/// # Arguments
///
/// * `command` - The process to replace the current one with.
pub(crate) fn exec(command: LaunchRequest) -> std::io::Error {
    let limits = command.limits.clone();
    match compose_std_command(command) {
        Ok(command) => limits.with_file_mask(|| commands::exec(command)),
        Err(err) => err,
    }
}

/// Composes the `std::process::Command` that starts a process.
fn compose_std_command(command: LaunchRequest) -> std::io::Result<std::process::Command> {
    #[cfg(windows)]
    let (program, more) =
        match crate::sys::platform::git::behind(&command.program, command.env.iter()) {
            Some(git) => (git.program, git.variables),
            None => (command.program, vec![]),
        };
    #[cfg(not(windows))]
    let program = command.program;
    let mut cmd = std::process::Command::new(program);

    // Override argv[0].
    // NOTE: Not supported on all platforms.
    cmd.arg0(command.argv0);
    cmd.args(command.args);
    cmd.current_dir(command.working_dir);
    cmd.env_clear();
    command.env.check()?;
    cmd.envs(command.env.iter());
    #[cfg(windows)]
    cmd.envs(more);
    cmd.ignore_signals(command.ignored_signals);

    let mut open_files = command.open_files;
    let standard = [
        OpenFiles::STDIN_FD,
        OpenFiles::STDOUT_FD,
        OpenFiles::STDERR_FD,
    ];
    let closed = standard
        .into_iter()
        .filter(|fd| open_files.try_fd(*fd).is_none())
        .collect();
    cmd.stdin(take_stdio(&mut open_files, OpenFiles::STDIN_FD)?);
    cmd.stdout(take_stdio(&mut open_files, OpenFiles::STDOUT_FD)?);
    cmd.stderr(take_stdio(&mut open_files, OpenFiles::STDERR_FD)?);

    cmd.inject_fds(open_files.iter_fds().map(|(fd, file)| (fd, file.clone())))
        .map_err(std::io::Error::other)?;
    cmd.close_streams(closed);

    match command.process_group {
        ProcessGroup::Inherit => {}
        ProcessGroup::Join(pgid) | ProcessGroup::Placed(pgid) => {
            cmd.process_group(pgid);
        }
        ProcessGroup::New { take_foreground } => {
            cmd.process_group(0);
            if take_foreground {
                cmd.take_foreground();
            }
        }
        // setsid() makes a new process group too.
        ProcessGroup::NewSession => cmd.lead_session(),
        ProcessGroup::Apart => {
            cmd.process_group(0);
        }
    }

    // Last, as what is done before may need more than they allow.
    cmd.limit(command.limits.resources().to_vec());

    Ok(cmd)
}

/// Takes the file for standard stream `fd` out of `open_files`, for the process
/// to have as that stream: the null device if it's closed, until the process starts.
fn take_stdio(open_files: &mut OpenFiles, fd: ShellFd) -> std::io::Result<Stdio> {
    match open_files.remove_fd(fd) {
        Some(file) => commands::stdio_for(file),
        None => Ok(Stdio::null()),
    }
}
