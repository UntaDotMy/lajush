//! Device names in a started program's arguments.
//!
//! A Windows program cannot open bash's device names, so before a program
//! starts, lajush rewrites two kinds of argument (each only when it is the
//! whole argument):
//!
//! - `/dev/null` becomes `NUL` on Windows, as Git Bash passes it to Windows
//!   programs (elsewhere the device is there to open).
//! - `/dev/fd/N` with N the read end of a pipe, the name `<(…)` passes, is read
//!   to its end into a temporary file, and the program gets that file's path;
//!   the file is removed once the program ends. Git Bash passes
//!   `/proc/<pid>/fd/N`, which a Windows program cannot open either. A file,
//!   unlike a pipe, can be looked at, opened again and seeked, as Windows
//!   programs expect. The cost: the program starts only once the command has
//!   finished, so a command that never ends never lets it start.
//!
//! lajush's built-ins read these names themselves (see
//! [`crate::builtin_io::device`]). Not covered: `>(…)`, `--opt=/dev/fd/N`,
//! and `/dev/stdin`; they reach the program as written.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use brush_core::ShellFd;
use brush_core::extensions::{DefaultProcessLauncher, ProcessLauncher};
use brush_core::openfiles::OpenFile;
use brush_core::processes::{ChildProcess, LaunchRequest, ProcessWaitResult};

/// Start of every temporary file's name.
const PREFIX: &str = "lajush-psub-";

/// Age past which a temporary file left by a process that was stopped before
/// it could remove it is removed by the next one that makes such a file.
const STALE: Duration = Duration::from_secs(24 * 60 * 60);

/// Starts programs as brush does, after rewriting device names (see the
/// module documentation).
#[derive(Clone, Default)]
pub struct Launcher;

impl ProcessLauncher for Launcher {
    fn spawn(&self, mut request: LaunchRequest) -> Result<ChildProcess, std::io::Error> {
        let mut found = Vec::new();
        for (i, arg) in request.args.iter_mut().enumerate() {
            if cfg!(windows) && arg == "/dev/null" {
                "NUL".clone_into(arg);
            } else if let Some(fd) = substitution_fd(arg)
                && matches!(request.open_files.try_fd(fd), Some(OpenFile::PipeReader(_)))
            {
                found.push((i, fd));
            }
        }
        let pipes: Vec<(usize, OpenFile)> = found.into_iter().filter_map(|(i, fd)| Some((i, request.open_files.remove_fd(fd)?))).collect();
        if pipes.is_empty() {
            return DefaultProcessLauncher.spawn(request);
        }
        // Started now, not when the shell first waits: a pipeline waits for its
        // stages in order, and an earlier stage may need this one running.
        let task = tokio::spawn(async move {
            let mut files = TempFiles(Vec::new());
            for (i, pipe) in pipes {
                let path = tokio::task::spawn_blocking(move || drain(pipe)).await.map_err(std::io::Error::other)??;
                request.args[i] = path.display().to_string();
                files.0.push(path);
            }
            let mut child = DefaultProcessLauncher.spawn(request)?;
            match child.wait().await.map_err(std::io::Error::other)? {
                ProcessWaitResult::Completed(result) => Ok(result),
                ProcessWaitResult::Stopped => Err(std::io::Error::other("the program stopped")),
            }
        });
        Ok(ChildProcess::from_future(async move { task.await.map_err(std::io::Error::other)? }))
    }

    fn exec(&self, request: LaunchRequest) -> std::io::Error {
        DefaultProcessLauncher.exec(request)
    }
}

/// N for an argument that is exactly `/dev/fd/N`.
fn substitution_fd(arg: &str) -> Option<ShellFd> {
    let n = arg.strip_prefix("/dev/fd/")?;
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    n.parse().ok()
}

/// Reads `pipe` to its end into a new temporary file; returns its path.
fn drain(mut pipe: OpenFile) -> std::io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    static SWEEP: Once = Once::new();
    let dir = std::env::temp_dir();
    SWEEP.call_once(|| sweep(&dir));
    let path = dir.join(format!("{PREFIX}{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    let copied = std::io::copy(&mut pipe, &mut file).and_then(|_| file.flush());
    drop(file);
    match copied {
        Ok(()) => Ok(path),
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            Err(e)
        }
    }
}

/// Removes this module's temporary files in `dir` older than [`STALE`]: those
/// of a call stopped before its program ended.
fn sweep(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let old = entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > STALE));
        if old && entry.file_name().to_string_lossy().starts_with(PREFIX) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Temporary files removed when dropped, whether the program ran or not.
struct TempFiles(Vec<PathBuf>);

impl Drop for TempFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}
