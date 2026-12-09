//! Pieces shared by the in-process builtins.

use brush_core::openfiles::OpenFile;
use std::fs::File;
use std::io;

/// Bytes read and written at a time.
pub(crate) const CHUNK: usize = 64 * 1024;

/// Status of a builtin that ends quietly because its reader closed the pipe
/// early, as the bundled `cat` ended.
pub(crate) const BROKEN_PIPE_STATUS: u8 = 13;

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

/// One read, retried when interrupted.
pub(crate) fn read_some(from: &mut impl io::Read, buf: &mut [u8]) -> Result<usize, Failure> {
    loop {
        match from.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            r => return r.map_err(Failure::Read),
        }
    }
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

/// `name` as GNU tools show it where quotes are optional: bare unless the
/// shell would read it differently, else as [`quote`] gives it. A backslash
/// alone does not call for quotes: it is the path separator here.
pub(crate) fn maybe_quote(name: &str) -> String {
    let special = |c: char| c.is_whitespace() || "|&;<>()$`\"'*?[]=^{}".contains(c) || c.is_ascii_control();
    if name.is_empty() || name.starts_with(['~', '#', '!']) || name.contains(special) {
        quote(name)
    } else {
        name.to_string()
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
    fn names_are_quoted_only_when_needed() {
        for (name, want) in [
            ("f", "f"),
            ("sub/f.txt", "sub/f.txt"),
            (r"sub\f.txt", r"sub\f.txt"),
            (r"C:\x\y.rs", r"C:\x\y.rs"),
            (r"a b\c", r"'a b\c'"),
            ("a b", "'a b'"),
            ("a$b", "'a$b'"),
            ("it's", "\"it's\""),
            ("~x", "'~x'"),
            ("x~", "x~"),
            ("", "''"),
            ("-n", "-n"),
        ] {
            assert_eq!(maybe_quote(name), want, "{name}");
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
