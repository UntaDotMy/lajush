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

/// An OS error's text as GNU tools print it: the common kinds by their
/// POSIX wording, others as the system words them without ` (os error N)`.
pub(crate) fn os_error_text(e: &io::Error) -> String {
    use io::ErrorKind::*;
    if e.raw_os_error().is_none() {
        return e.to_string();
    }
    match e.kind() {
        NotFound => "No such file or directory",
        PermissionDenied => "Permission denied",
        BrokenPipe => "Broken pipe",
        AlreadyExists => "Already exists",
        InvalidInput => "Invalid input",
        InvalidData => "Invalid data",
        IsADirectory => "Is a directory",
        _ => return describe(e),
    }
    .to_string()
}

/// `name` quoted for a message, as GNU tools quote file names.
pub(crate) fn quote(name: &str) -> String {
    if !name.contains('\'') {
        format!("'{name}'")
    } else if !name.contains(['"', '$', '`', '\\']) {
        format!("\"{name}\"")
    } else {
        format!("'{}'", name.replace('\'', "'\\''"))
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_quoted_as_gnu_quotes_them() {
        for (name, want) in [
            ("f", "'f'"),
            ("a b", "'a b'"),
            ("a$b", "'a$b'"),
            ("say\"hi", "'say\"hi'"),
            ("it's", "\"it's\""),
            ("it's \"x\"", "'it'\\''s \"x\"'"),
            ("it's $x", "'it'\\''s $x'"),
        ] {
            assert_eq!(quote(name), want, "{name}");
        }
    }

    #[test]
    fn os_errors_use_posix_wording() {
        let e = io::Error::from_raw_os_error(2);
        assert_eq!(os_error_text(&e), "No such file or directory");
        let e = io::Error::from_raw_os_error(5);
        assert_eq!(os_error_text(&e), "Permission denied");
        let e = io::Error::from_raw_os_error(123);
        assert_eq!(os_error_text(&e), describe(&e));
        assert_eq!(os_error_text(&io::Error::other("custom")), "custom");
    }
}
