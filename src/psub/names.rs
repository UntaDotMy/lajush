//! The names of devices and pipes in the arguments of Windows programs, which cannot open them, and switches written for Git Bash, such as `cmd //c`: `/dev/null` becomes `NUL`, as Git Bash has it, and `/dev/fd/N`, the name `<(…)` and `>(…)` leave, the path of a temporary file. See `docs/bash-exe.md`.
//! A file, unlike a pipe, can be looked at, opened again and seeked, as Windows programs expect; Git Bash passes `/proc/<pid>/fd/N`, which none can open. Built-ins read these names themselves ([`crate::builtin_io`]).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use brush_core::ShellFd;
use brush_core::openfiles::OpenFile;
use brush_core::processes::LaunchRequest;

/// Start of every temporary file's name.
const PREFIX: &str = "lajush-psub-";
/// Age past which a temporary file left by a process that was stopped before it could remove it is removed by the next one that makes such a file.
const STALE: Duration = Duration::from_secs(24 * 60 * 60);
const NULL: &str = "/dev/null";
const PIPE: &str = "/dev/fd/";

/// A pipe that arguments of a program have the name of.
pub(super) struct Named {
    fd: ShellFd,
    pipe: OpenFile,
}

/// Writes the device's name in a program's arguments as Windows has it, and the switches of Windows' own programs, and takes the pipes out of its files that they name. @param request: the program. @returns the pipes.
pub(super) fn take(request: &mut LaunchRequest) -> Vec<Named> {
    let mut found: Vec<Named> = Vec::new();
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let is_windows_own = is_below(&request.program, Path::new(&root));
    for arg in &mut request.args {
        let Some(text) = arg.to_str() else { continue };
        if let Some(switch) = switch_in(text).filter(|_| is_windows_own) {
            *arg = switch.into();
        } else if let Some(option) = text.strip_suffix(NULL).filter(|before| before.is_empty() || before.ends_with('=')) {
            *arg = format!("{option}NUL").into();
        } else if let Some((_, fd)) = pipe_in(text)
            && found.iter().all(|known| known.fd != fd)
            && matches!(request.open_files.try_fd(fd), Some(OpenFile::PipeReader(_) | OpenFile::PipeWriter(_)))
            && let Some(pipe) = request.open_files.remove_fd(fd)
        {
            found.push(Named { fd, pipe });
        }
    }
    found
}

/// Whether a program lies in a folder or below it, whatever the case and the separators. @param program: its path. @param folder: the folder.
fn is_below(program: &Path, folder: &Path) -> bool {
    // @param path: a path.
    let plain = |path: &Path| path.to_string_lossy().replace('/', r"\").to_lowercase();
    plain(program).strip_prefix(plain(folder).trim_end_matches('\\')).is_some_and(|rest| rest.starts_with('\\'))
}

/// The switch that an argument stands for in Git Bash: `//c` is `/c` there, which alone would be a drive. With another separator it names a share. @param arg: the argument.
fn switch_in(arg: &str) -> Option<&str> {
    let switch = arg.strip_prefix('/')?;
    let name = switch.strip_prefix('/')?;
    (!name.is_empty() && !name.contains(['/', '\\'])).then_some(switch)
}

/// The name of a pipe that an argument ends with: what comes before it, and its number. @param arg: the argument.
fn pipe_in(arg: &str) -> Option<(&str, ShellFd)> {
    let (before, number) = arg.rsplit_once(PIPE)?;
    let is_option = before.len() == 2 && before.starts_with('-');
    let is_apart = !before.ends_with(|c: char| c.is_alphanumeric() || matches!(c, '/' | '\\' | '.' | '_'));
    let is_number = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
    Some((before, number.parse().ok().filter(|_| is_number && (is_option || is_apart))?))
}

/// The files that stand for pipes, which go when this does, whether the program ran or not.
#[derive(Default)]
pub(super) struct Files(Vec<(PathBuf, Option<OpenFile>)>);

impl Files {
    /// Makes a file for each pipe, and has the arguments name it. @param request: the program. @param pipes: from [`take`].
    pub(super) async fn new(request: &mut LaunchRequest, pipes: Vec<Named>) -> std::io::Result<Self> {
        let mut files = Self::default();
        for Named { fd, pipe } in pipes {
            let (path, mut file) = create()?;
            for arg in &mut request.args {
                if let Some((before, _)) = arg.to_str().and_then(pipe_in).filter(|(_, named)| *named == fd) {
                    *arg = format!("{before}{}", path.display()).into();
                }
            }
            let is_read = matches!(pipe, OpenFile::PipeReader(_));
            files.0.push((path, (!is_read).then(|| pipe.clone())));
            if is_read {
                brush_core::tasks::wait_for_task(move || copy(pipe, &mut file)).await??;
            }
        }
        Ok(files)
    }

    /// Passes on what the program wrote, now that it is over. That nobody reads on is of no matter, as for a program that the signal `PIPE` tells so.
    pub(super) async fn pass_on(&mut self) -> std::io::Result<()> {
        for (path, pipe) in &mut self.0 {
            if let Some(mut pipe) = pipe.take() {
                let file = std::fs::File::open(path)?;
                let copied = brush_core::tasks::wait_for_task(move || copy(file, &mut pipe)).await?;
                copied.or_else(|e| if e.kind() == std::io::ErrorKind::BrokenPipe { Ok(()) } else { Err(e) })?;
            }
        }
        Ok(())
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        for (path, _) in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Copies all of a file. @param from: the file. @param to: gets it.
fn copy(mut from: impl std::io::Read, to: &mut impl Write) -> std::io::Result<()> {
    std::io::copy(&mut from, to)?;
    to.flush()
}

/// A new temporary file, with its path.
fn create() -> std::io::Result<(PathBuf, std::fs::File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    static SWEEP: Once = Once::new();
    let dir = std::env::temp_dir();
    SWEEP.call_once(|| sweep(&dir));
    let path = dir.join(format!("{PREFIX}{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    Ok((path, file))
}

/// Removes this module's temporary files in `dir` older than [`STALE`]: those of a call stopped before its program ended. @param dir: the folder.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_of_windows_own_programs_lose_the_slash_that_git_bash_needs() {
        assert_eq!(["//c", "//FI", "//fo:csv"].map(switch_in), ["/c", "/FI", "/fo:csv"].map(Some));
        for other in ["/c", "//", "/", "", "c//d", "//server/share", r"//server\share", "///x"] {
            assert_eq!(switch_in(other), None, "{other}");
        }
        let root = Path::new(r"C:\WINDOWS");
        assert!(
            is_below(Path::new(r"C:\Windows\System32\cmd.exe"), root) && is_below(Path::new("c:/windows/system32/wbem/wmic.exe"), root)
        );
        assert!(!is_below(Path::new(r"C:\Windows2\cmd.exe"), root) && !is_below(Path::new(r"D:\tools\rg.exe"), root));
    }

    #[test]
    fn a_pipe_s_name_is_found_behind_an_option_alone() {
        let named = ["/dev/fd/63", "--file=/dev/fd/62", "-f/dev/fd/9", "@/dev/fd/10", "a:/dev/fd/63"];
        assert_eq!(named.map(|arg| pipe_in(arg).map(|(_, fd)| fd)), [63, 62, 9, 10, 63].map(Some));
        for other in ["/dev/fd/", "/dev/fd/6x", "/dev/fd/+6", "x/dev/fd/63", "./dev/fd/63", "--file/dev/fd/3", "/dev/fd/63/"] {
            assert_eq!(pipe_in(other), None, "{other}");
        }
    }
}
