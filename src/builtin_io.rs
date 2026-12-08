//! Pieces shared by the in-process builtins.

use brush_core::openfiles::OpenFile;
use std::fs::File;
use std::io;

/// Bytes read and written at a time.
pub(crate) const CHUNK: usize = 64 * 1024;

/// An I/O error's text without the trailing ` (os error N)`, as the bundled
/// commands print it.
pub(crate) fn describe(e: &io::Error) -> String {
    let text = e.to_string();
    match text.rfind(" (os error ") {
        Some(i) => text[..i].to_string(),
        None => text,
    }
}

/// A failed copy, by side.
pub(crate) enum Failure {
    Read(io::Error),
    Write(io::Error),
}

/// A handle on `file` if it is a regular file; `None` for pipes, consoles
/// and devices. It shares the file position with `file`.
pub(crate) fn regular_file(file: Option<OpenFile>) -> Option<File> {
    let file = match file? {
        OpenFile::File(f) => f.try_clone().ok()?,
        OpenFile::Stdin(s) => clone_std(s)?,
        OpenFile::Stdout(s) => clone_std(s)?,
        _ => return None,
    };
    file.metadata().ok()?.is_file().then_some(file)
}

/// The identity of `file` if it is a regular file; `None` for pipes,
/// consoles and devices.
pub(crate) fn regular_file_identity(file: Option<OpenFile>) -> Option<same_file::Handle> {
    same_file::Handle::from_file(regular_file(file)?).ok()
}

#[cfg(windows)]
fn clone_std(handle: impl std::os::windows::io::AsHandle) -> Option<File> {
    handle.as_handle().try_clone_to_owned().ok().map(File::from)
}

#[cfg(unix)]
fn clone_std(fd: impl std::os::fd::AsFd) -> Option<File> {
    fd.as_fd().try_clone_to_owned().ok().map(File::from)
}
