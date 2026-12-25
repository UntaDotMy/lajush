//! Pieces shared by the in-process builtins.

use brush_core::commands::ExecutionContext;
use brush_core::extensions::ShellExtensions;
use brush_core::openfiles::OpenFile;
use std::borrow::Cow;
use std::fs::File;
#[cfg(windows)]
use std::io::Write;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::input::Room;

/// Bytes read and written at a time.
pub(crate) const CHUNK: usize = 64 * 1024;

/// Status of a builtin that ends quietly because its reader closed the pipe
/// early: 128 plus `SIGPIPE`, as bash reports a GNU program that signal ended.
pub(crate) const BROKEN_PIPE_STATUS: u8 = 141;

/// An I/O error's text without the trailing ` (os error N)`, as the bundled
/// commands print it.
pub(crate) fn describe(e: &io::Error) -> String {
    let text = e.to_string();
    match text.rfind(" (os error ") {
        Some(i) => text[..i].to_string(),
        None => text,
    }
}

/// Moves a file over another; a read-only one and a link to a folder are replaced too, which only Windows refuses. @param from: the file. @param to: its new place.
pub(crate) fn move_over(from: &Path, to: &Path) -> io::Result<()> {
    let done = writable_for(to, || crate::busy::rename(from, to));
    #[cfg(windows)]
    if done.is_err() && to.symlink_metadata().is_ok_and(|meta| std::os::windows::fs::FileTypeExt::is_symlink_dir(&meta.file_type())) {
        crate::busy::remove_folder(to)?;
        return crate::busy::rename(from, to);
    }
    done
}

/// Removes a file or a link. Windows has links to folders apart, and refuses them where a file is to be removed; with a `/` at its end a name is a folder. @param path: the file.
pub(crate) fn remove(path: &Path) -> io::Result<()> {
    let done = crate::busy::remove_file(path);
    #[cfg(windows)]
    if done.is_err() {
        use std::os::windows::fs::FileTypeExt;
        match path.symlink_metadata().map(|meta| meta.file_type()) {
            Ok(kind) if kind.is_symlink() && names_folder(path) => return Err(io::ErrorKind::NotADirectory.into()),
            Ok(kind) if kind.is_symlink_dir() => return crate::busy::remove_folder(path),
            Ok(kind) if kind.is_dir() => return Err(io::ErrorKind::IsADirectory.into()),
            _ => {}
        }
    }
    done
}

/// Removes an empty folder, and nothing else. Windows would take a link for the folder it leads to, and refuses a read-only one. @param path: the folder.
pub(crate) fn remove_folder(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if path.symlink_metadata()?.is_symlink() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    writable_for(path, || crate::busy::remove_folder(path))
}

/// Whether a path says that it is a folder, by a `/` at its end. @param path: the path.
#[cfg(windows)]
pub(crate) fn names_folder(path: &Path) -> bool {
    matches!(path.as_os_str().as_encoded_bytes().last(), Some(b'/' | b'\\'))
}

/// A path as Windows' own functions take it, with a NUL at its end. They take only some 260 characters of one, unless it says that it may be longer. @param path: the path.
#[cfg(windows)]
pub(crate) fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    /// What is left of 260 for a folder that a file of eight letters and an ending is to fit into.
    const MOST: usize = 247;
    let mut text = path.as_os_str().encode_wide().collect::<Vec<u16>>();
    if text.len() > MOST
        && let Ok(whole) = std::path::absolute(path)
    {
        let shown = whole.to_string_lossy();
        let (start, rest) = match () {
            () if shown.starts_with(r"\\?\") || shown.starts_with(r"\\.\") => ("", 0),
            () if shown.starts_with(r"\\") => (r"\\?\UNC", 1),
            () => (r"\\?\", 0),
        };
        text = start.encode_utf16().chain(whole.as_os_str().encode_wide().skip(rest)).collect();
    }
    text.push(0);
    text
}

/// Makes a hard link. Windows does not say that something is a folder, or which of the two names is at fault. @param from: the file; @param path: its new name.
pub(crate) fn hard_link(from: &Path, path: &Path) -> io::Result<()> {
    let Err(e) = std::fs::hard_link(from, path) else { return Ok(()) };
    if cfg!(unix) {
        return Err(e);
    }
    Err(match from.symlink_metadata() {
        Err(missing) => unix_error(from, missing),
        Ok(_) if path.symlink_metadata().is_ok() => io::ErrorKind::AlreadyExists.into(),
        Ok(meta) if meta.is_dir() && path.parent().is_some_and(Path::is_dir) => io::Error::other("Operation not permitted"),
        Ok(_) => unix_error(path, e),
    })
}

/// Makes a symbolic link. Windows follows one only if it is written with `\\`, has links to folders apart (what it is comes from what the link would lead to), and forbids one where a folder is in the way.
/// @param to: what it holds; @param path: where it goes.
pub(crate) fn symbolic_link(to: &str, path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(brush_core::rawbytes::to_os(to), path);
    #[cfg(windows)]
    {
        let leads_to = path.parent().map_or_else(|| to.into(), |folder| folder.join(to));
        let to = to.replace('/', "\\");
        let made =
            if leads_to.is_dir() { std::os::windows::fs::symlink_dir(to, path) } else { std::os::windows::fs::symlink_file(to, path) };
        made.map_err(|e| if path.symlink_metadata().is_ok() { io::ErrorKind::AlreadyExists.into() } else { e })
    }
}

/// Does what Windows refuses for a read-only file, which stays read-only if that fails. @param path: the file. @param act: does it.
#[cfg(windows)]
fn writable_for(path: &Path, act: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let old = std::fs::symlink_metadata(path).ok().filter(|m| !m.is_symlink() && m.permissions().readonly());
    let Some(old) = old.map(|m| m.permissions()) else { return act() };
    let mut rights = old.clone();
    #[expect(clippy::permissions_set_readonly_false, reason = "only until it is gone")]
    rights.set_readonly(false);
    std::fs::set_permissions(path, rights)?;
    let done = act();
    if done.is_err() {
        let _ = std::fs::set_permissions(path, old);
    }
    done
}

/// The folder alone decides on Unix. @param _path: unused. @param act: is done.
#[cfg(not(windows))]
fn writable_for(_path: &Path, act: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    act()
}

/// A failed copy, by side.
pub(crate) enum Failure {
    Read(io::Error),
    Write(io::Error),
}

/// One read, retried when interrupted. A command told to stop does it here, also where its input ends for that. @param from: the input. @param buf: gets the bytes.
pub(crate) fn read_some(from: &mut (impl io::Read + ?Sized), buf: &mut [u8]) -> Result<usize, Failure> {
    crate::stop::check();
    loop {
        match from.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Ok(0) => {
                crate::stop::check();
                return Ok(0);
            }
            r => return r.map_err(Failure::Read),
        }
    }
}

/// Lines read in chunks, each with its separator (added to a last line
/// that lacks one).
pub(crate) struct Lines<'r, R> {
    from: &'r mut R,
    buf: Room,
    start: usize,
    end: usize,
    eof: bool,
    sep: u8,
}

impl<'r, R: io::Read> Lines<'r, R> {
    /// Starts to read lines. @param from: where they come from; @param sep: what ends one.
    pub(crate) fn new(from: &'r mut R, sep: u8) -> Self {
        Self { from, buf: Room::new(), start: 0, end: 0, eof: false, sep }
    }

    pub(crate) fn next_line(&mut self) -> Result<Option<&[u8]>, Failure> {
        Ok(self.next_ended()?.map(|(line, _)| line))
    }

    /// The next line, and whether its separator was added because the input
    /// ended without one.
    pub(crate) fn next_ended(&mut self) -> Result<Option<(&[u8], bool)>, Failure> {
        let mut searched = self.start;
        loop {
            if let Some(i) = memchr::memchr(self.sep, &self.buf[searched..self.end]) {
                let line = self.start..searched + i + 1;
                self.start = line.end;
                return Ok(Some((&self.buf[line], false)));
            }
            if self.eof {
                if self.start == self.end {
                    return Ok(None);
                }
                if self.end == self.buf.len() {
                    self.buf.push(self.sep);
                } else {
                    self.buf[self.end] = self.sep;
                }
                self.end += 1;
                let line = self.start..self.end;
                self.start = self.end;
                return Ok(Some((&self.buf[line], true)));
            }
            if self.start > 0 {
                self.buf.copy_within(self.start..self.end, 0);
                self.end -= self.start;
                self.start = 0;
            }
            searched = self.end;
            if self.end == self.buf.len() {
                let twice = self.buf.len() * 2;
                self.buf.resize(twice, 0);
            }
            match read_some(self.from, &mut self.buf[self.end..])? {
                0 => self.eof = true,
                n => self.end += n,
            }
        }
    }
}

/// Whether an error says that symbolic links lead round in a circle. @param e: the error.
pub(crate) fn is_link_loop(e: &io::Error) -> bool {
    #[cfg(unix)]
    let code = libc::ELOOP;
    #[cfg(windows)]
    let code = windows_sys::Win32::Foundation::ERROR_CANT_RESOLVE_FILENAME.cast_signed();
    e.raw_os_error() == Some(code)
}

/// An OS error's text as GNU tools print it: as Unix words it, and on Windows too for the common kinds; others as the system words them. Never with ` (os error N)`.
/// @param e: the error.
pub(crate) fn os_error_text(e: &io::Error) -> String {
    use io::ErrorKind::*;
    if (cfg!(unix) && e.raw_os_error().is_some()) || e.get_ref().is_some() {
        return describe(e);
    }
    #[cfg(windows)]
    match e.raw_os_error().and_then(|code| u32::try_from(code).ok()) {
        Some(windows_sys::Win32::Foundation::ERROR_CANT_RESOLVE_FILENAME) => return "Too many levels of symbolic links".to_owned(),
        Some(windows_sys::Win32::Foundation::ERROR_FILENAME_EXCED_RANGE) => return "File name too long".to_owned(),
        _ => {}
    }
    match e.kind() {
        NotFound => "No such file or directory",
        PermissionDenied => "Permission denied",
        BrokenPipe => "Broken pipe",
        AlreadyExists => "File exists",
        InvalidInput => "Invalid argument",
        InvalidData => "Invalid data",
        IsADirectory => "Is a directory",
        NotADirectory => "Not a directory",
        DirectoryNotEmpty => "Directory not empty",
        CrossesDevices => "Invalid cross-device link",
        TooManyLinks => "Too many links",
        ReadOnlyFilesystem => "Read-only file system",
        StorageFull => "No space left on device",
        QuotaExceeded => "Disk quota exceeded",
        FileTooLarge => "File too large",
        ResourceBusy => "Device or resource busy",
        OutOfMemory => "Cannot allocate memory",
        _ => return describe(e),
    }
    .to_string()
}

/// What a link holds, as the shell shows a path: with `/` on Windows, and a byte that is not UTF-8 as its stand-in. @param path: the link.
pub(crate) fn link_text(path: &Path) -> io::Result<String> {
    let target = std::fs::read_link(path)?;
    Ok(slashed(&brush_core::rawbytes::path_text(&target)).into_owned())
}

/// The size of a link: that of what it holds. Windows gives none. @param path: the link.
#[cfg(windows)]
pub(crate) fn link_size(path: &Path) -> u64 {
    link_text(path).map_or(0, |text| brush_core::rawbytes::encode(&text).len() as u64)
}

/// An error as Unix has it: Windows finds nothing below a file, where Unix says that it is no folder.
pub(crate) use brush_core::scripts::{open_error, unix_error};

/// The outcome of asking for a path, with the error that Unix has for it.
pub(crate) trait About {
    /// See [`unix_error`]. @param path: what was asked for.
    fn about(self, path: &Path) -> Self;

    /// The same of a file that was to be opened: see [`open_error`]. @param path: the file.
    fn about_file(self, path: &Path) -> Self;
}

impl<T> About for io::Result<T> {
    /// @param path: what was asked for.
    fn about(self, path: &Path) -> Self {
        self.map_err(|e| unix_error(path, e))
    }

    /// @param path: the file.
    fn about_file(self, path: &Path) -> Self {
        self.map_err(|e| open_error(path, e))
    }
}

/// @param path: a path. @returns its last name, without a `/` at the end.
pub(crate) fn last_name(path: &str) -> &str {
    let path = path.trim_end_matches(is_separator);
    path.rsplit(is_separator).next().unwrap_or(path)
}

/// Whether two paths are one name in one folder, however they are written; Windows does not tell `a` from `A`. @param a: one; @param b: the other.
pub(crate) fn same_name(a: &Path, b: &Path) -> bool {
    let (one, other) = (brush_core::rawbytes::path_text(a), brush_core::rawbytes::path_text(b));
    let (first, second) = (last_name(&one), last_name(&other));
    // @param path: a path; @param name: its last name.
    let folder = |path: &str, name: &str| {
        let above = &path[..path.trim_end_matches(is_separator).len() - name.len()];
        PathBuf::from(brush_core::rawbytes::to_os(if above.is_empty() { path } else { above }).into_owned())
    };
    (first == second || (cfg!(windows) && first.to_lowercase() == second.to_lowercase()))
        && crate::layout::same_file(&folder(&one, first), &folder(&other, second))
}

/// A name in a folder, with one `/` between them. @param folder: the folder; @param name: the name, which may be a path.
pub(crate) fn join(folder: &str, name: &str) -> String {
    let bare = folder.trim_end_matches(is_separator);
    let is_root = bare.is_empty() || (cfg!(windows) && bare.ends_with(':'));
    let folder = if is_root && !folder.is_empty() { folder } else { bare };
    match (folder.ends_with(is_separator), name.starts_with(is_separator)) {
        (true, true) => format!("{folder}.{name}"),
        (false, false) => format!("{folder}/{name}"),
        _ => format!("{folder}{name}"),
    }
}

/// Makes something in the place of a file: beside it first, so that there is always one of the two. @param path: the file; @param make: makes it where it is told to, and fails where something is.
pub(crate) fn make_over(path: &Path, make: impl Fn(&Path) -> io::Result<()>) -> io::Result<()> {
    let mut turn = 0;
    loop {
        let beside = path.with_file_name(format!(".new{}.{turn}", std::process::id()));
        match make(&beside) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => turn += 1,
            Err(e) => return Err(e),
            Ok(()) => {
                let moved = move_over(&beside, path);
                let _ = remove(&beside);
                return moved;
            }
        }
    }
}

/// @param c: a character of a path.
pub(crate) fn is_separator(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// [`is_separator`] of a byte. @param byte: a byte of a path.
pub(crate) fn is_separator_byte(byte: u8) -> bool {
    is_separator(char::from(byte))
}

/// A path with `/` between its names. A `\\` is part of a name except on Windows. @param path: the path.
pub(crate) fn slashed(path: &str) -> Cow<'_, str> {
    if cfg!(windows) && path.contains('\\') { Cow::Owned(path.replace('\\', "/")) } else { Cow::Borrowed(path) }
}

/// A word quoted for bash. @param word: the word.
pub(crate) fn bash_quote(word: &str) -> String {
    if !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:,+%@".contains(c)) {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// Text quoted as GNU's `quote` does in a UTF-8 locale, with `'` for its curly quotes: a backslash doubled, control characters escaped, and a byte that is not UTF-8 in octal.
/// @param name: the text.
pub(crate) fn gnu_quote(name: &(impl Named + ?Sized)) -> String {
    let bytes = &*name.named();
    let mut out = String::from("'");
    let mut at = 0;
    while at < bytes.len() {
        let (n, c) = crate::utf8::step(&bytes[at..]);
        match c {
            Some('\\') => out.push_str("\\\\"),
            Some('\u{7}') => out.push_str("\\a"),
            Some('\u{8}') => out.push_str("\\b"),
            Some('\u{c}') => out.push_str("\\f"),
            Some('\n') => out.push_str("\\n"),
            Some('\r') => out.push_str("\\r"),
            Some('\t') => out.push_str("\\t"),
            Some('\u{b}') => out.push_str("\\v"),
            Some(c) if !c.is_control() => out.push(c),
            _ => bytes[at..at + n].iter().for_each(|b| out.push_str(&format!("\\{b:03o}"))),
        }
        at += n;
    }
    out.push('\'');
    out
}

/// A name quoted for a message, as GNU's tools quote file names. @param name: the name.
pub(crate) fn quote(name: &str) -> String {
    crate::ls::quoteaf(name)
}

/// A name as GNU's tools show it where quotes are optional: bare unless the shell would read it differently.
/// On Windows a backslash alone, which stands between names there, does not call for quotes, nor does the colon behind a drive. @param name: the name.
pub(crate) fn maybe_quote(name: &str) -> String {
    let shown = crate::ls::quotef(name);
    if cfg!(windows) && shown.len() > name.len() {
        let path = name.replace('\\', "/");
        let path = path.strip_prefix(|drive: char| drive.is_ascii_alphabetic()).and_then(|path| path.strip_prefix(':')).unwrap_or(&path);
        if !path.is_empty() && crate::ls::quotef(path) == path {
            return name.to_owned();
        }
    }
    shown
}

/// Fills a block; returns how much there was. @param from: what to read. @param block: where the bytes go.
pub(crate) fn fill(from: &mut dyn Read, block: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < block.len() {
        match from.read(&mut block[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// A handle on an open file if it is a regular file; none for pipes, consoles and devices. It shares the file's position. @param file: the open file.
pub(crate) fn regular_file(file: Option<OpenFile>) -> Option<File> {
    system_file(file?).filter(|file| file.metadata().is_ok_and(|meta| meta.is_file()))
}

/// Whether all that is written to a file is gone at once, for it is the null device: who asks nothing but whether there is something need find no more of it. @param file: the open file.
pub(crate) fn is_null(file: OpenFile) -> bool {
    system_file(file).is_some_and(|file| is_null_device(&file))
}

/// @param file: any.
#[cfg(unix)]
pub(crate) fn is_null_device(file: &File) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    file.metadata().is_ok_and(|meta| {
        meta.file_type().is_char_device() && Path::new("/dev/null").metadata().is_ok_and(|null| null.rdev() == meta.rdev())
    })
}

/// @param file: any.
#[cfg(windows)]
fn is_null_device(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    crate::job::is_null_device(file.as_raw_handle())
}

/// A handle on what an open file is to the system; none for the shell's own streams. It shares the file's position. @param file: the open file.
pub(crate) fn system_file(file: OpenFile) -> Option<File> {
    match file {
        OpenFile::File(f) => f.try_clone().ok(),
        OpenFile::Stdin(s) => clone_std(s),
        OpenFile::Stdout(s) => clone_std(s),
        _ => None,
    }
}

/// Has a pipe hold more, for a command that reads all of it whatever comes: with little room the writer and it wait for each other by turns. One that may stop earlier must not ask for it: how far a writer comes before it is ended depends on the room. @param file: what is read; anything but a pipe stays as it is.
pub(crate) fn make_room(file: &OpenFile) {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        const ROOM: libc::c_int = 1 << 18;
        let pipe = match file {
            OpenFile::PipeReader(pipe) => pipe.as_raw_fd(),
            OpenFile::Stdin(pipe) => pipe.as_raw_fd(),
            OpenFile::File(pipe) => pipe.as_raw_fd(),
            _ => return,
        };
        // SAFETY: plain numbers; a file that is no pipe, or may hold no more, stays as it is.
        unsafe {
            if (1..ROOM).contains(&libc::fcntl(pipe, libc::F_GETPIPE_SZ)) {
                libc::fcntl(pipe, libc::F_SETPIPE_SZ, ROOM);
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = file;
}

/// Standard input, for a command that reads all of it (see [`make_room`]). @param context: the running command.
pub(crate) fn whole_stdin<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>) -> crate::stop::Watched<impl Read> {
    if let Some(file) = context.try_fd(brush_core::openfiles::OpenFiles::STDIN_FD) {
        make_room(&file);
    }
    crate::stop::Watched(context.stdin())
}

/// The open file that a name of a device stands for, or of what the command has open: `None` for any other name, and for a descriptor
/// that is not open, which then fails as a missing file. @param context: the running command; @param name: a file operand.
pub(crate) fn device<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, name: &str) -> Option<OpenFile> {
    match name {
        "/dev/null" => brush_core::sys::fs::open_null_file().ok().map(OpenFile::from),
        #[cfg(windows)]
        "/dev/zero" => Some(OpenFile::Stream(Box::new(Endless::Zeros))),
        #[cfg(windows)]
        "/dev/random" | "/dev/urandom" => Some(OpenFile::Stream(Box::new(Endless::Random))),
        _ if name.starts_with("/dev/") || name.starts_with("/proc/") => context.named(name),
        _ => None,
    }
}

/// What [`device`] gives, for a command that opens it. A regular file is none here: it is opened by its path, as Linux does it, and so read from its start again, or cut off to be written anew.
/// @param context: the running command; @param name: a file operand.
pub(crate) fn named_stream<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, name: &str) -> Option<OpenFile> {
    device(context, name).filter(|file| !file.is_regular_file())
}

/// Whether a name of an open file, such as `/dev/fd/3`, is of the command's own: `/dev/stdin` is a link that every program finds.
/// Windows has none of them, so nothing there is to be taken for the file that they lead to. @param name: the name.
fn is_own(name: &str) -> bool {
    cfg!(unix) && !matches!(name, "/dev/stdin" | "/dev/stdout" | "/dev/stderr")
}

/// The path of a name that is not followed where it is a link: to be removed, moved or asked about itself.
/// @param context: the running command; @param name: the name as written.
pub(crate) fn own_path<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, name: &str) -> PathBuf {
    if is_own(name) { context.absolute_path(name) } else { context.shell.absolute_path(name) }
}

/// Where the files are that a command's arguments name, for one that outlives its context.
pub(crate) struct Places {
    /// The folder that relative names start in.
    pub(crate) base: PathBuf,
    /// The names among the arguments that are of open files, each with the path of its file.
    open: Vec<(String, PathBuf)>,
}

impl Places {
    /// @param context: the running command; @param args: its arguments.
    pub(crate) fn of<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, args: &[String]) -> Self {
        let named = args.iter().filter(|arg| brush_core::descriptor_in(Path::new(arg.as_str())).is_some());
        Self { base: context.shell.absolute_path("."), open: named.map(|arg| (arg.clone(), context.absolute_path(arg))).collect() }
    }

    /// Those of a command that has nothing open. @param base: the folder that relative names start in.
    #[cfg(test)]
    pub(crate) fn below(base: PathBuf) -> Self {
        Self { base, open: Vec::new() }
    }

    /// The path of a name; on Windows `/c/dir` is `C:/dir`, as the shell reads it.
    /// @param name: the name as written; @param is_followed: whether it is followed where it is a link.
    pub(crate) fn path(&self, name: &str, is_followed: bool) -> PathBuf {
        let mut open = self.open.iter().filter(|_| is_followed || is_own(name));
        match open.find(|(open, _)| open == name) {
            Some((_, path)) => path.clone(),
            None => brush_core::path_in(&self.base, Path::new(name)),
        }
    }
}

/// The devices of Linux that give bytes without end, and take any.
#[cfg(windows)]
#[derive(Clone, Copy)]
enum Endless {
    Zeros,
    Random,
}

#[cfg(windows)]
impl Read for Endless {
    /// @param buf: filled whole.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Zeros => buf.fill(0),
            Self::Random => getrandom::fill(buf).map_err(io::Error::from)?,
        }
        Ok(buf.len())
    }
}

#[cfg(windows)]
impl Write for Endless {
    /// @param buf: thrown away.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(windows)]
impl brush_core::openfiles::Stream for Endless {
    fn clone_box(&self) -> Box<dyn brush_core::openfiles::Stream> {
        Box::new(*self)
    }
}

#[cfg(windows)]
fn clone_std(handle: impl std::os::windows::io::AsHandle) -> Option<File> {
    handle.as_handle().try_clone_to_owned().ok().map(File::from)
}

#[cfg(unix)]
fn clone_std(fd: impl std::os::fd::AsFd) -> Option<File> {
    fd.as_fd().try_clone_to_owned().ok().map(File::from)
}

/// Reads a command's options, which end at its first operand when `POSIXLY_CORRECT` is set.
/// @param context: execution context; @param read: reads them.
pub(crate) fn scanned<SE: ShellExtensions, T>(context: &ExecutionContext<'_, SE>, read: impl FnOnce() -> T) -> T {
    crate::getopt::in_order(context.shell.exported_str("POSIXLY_CORRECT").is_some(), read)
}

/// A builtin's arguments as the shell's text, in which a stand-in holds each byte that is not UTF-8. @param args: the arguments.
pub(crate) fn arg_texts(args: &[brush_core::commands::CommandArg]) -> Vec<String> {
    args.iter().map(ToString::to_string).collect()
}

/// What a message may name: the shell's text, or bytes as the system has them.
pub(crate) trait Named {
    /// Its bytes.
    fn named(&self) -> Cow<'_, [u8]>;
}

impl Named for str {
    fn named(&self) -> Cow<'_, [u8]> {
        brush_core::rawbytes::encode(self)
    }
}

impl Named for String {
    fn named(&self) -> Cow<'_, [u8]> {
        self.as_str().named()
    }
}

impl Named for [u8] {
    fn named(&self) -> Cow<'_, [u8]> {
        Cow::Borrowed(self)
    }
}

impl<const N: usize> Named for [u8; N] {
    fn named(&self) -> Cow<'_, [u8]> {
        Cow::Borrowed(self)
    }
}

impl Named for Cow<'_, [u8]> {
    fn named(&self) -> Cow<'_, [u8]> {
        Cow::Borrowed(self)
    }
}

impl Named for Vec<u8> {
    fn named(&self) -> Cow<'_, [u8]> {
        Cow::Borrowed(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use brush_core::rawbytes::{decode, encode, into_lossy, lossy, restore};

    /// Paths longer than Windows takes as they are.
    #[cfg(windows)]
    #[test]
    fn long_paths_say_that_they_are() {
        let long = "x".repeat(300);
        for (path, whole) in [
            ("C:/a".to_owned(), "C:/a".to_owned()),
            (format!("C:/a/../{long}"), format!(r"\\?\C:\{long}")),
            (format!("//s/t/{long}"), format!(r"\\?\UNC\s\t\{long}")),
            (format!(r"\\?\C:\{long}"), format!(r"\\?\C:\{long}")),
        ] {
            assert_eq!(String::from_utf16(&wide(Path::new(&path))).unwrap(), whole + "\0", "{path}");
        }
    }

    #[test]
    fn last_names_come_without_the_slashes() {
        for (path, name) in [
            ("a/b", "b"),
            ("a/b//", "b"),
            (".", "."),
            ("./", "."),
            ("a/..", ".."),
            ("../", ".."),
            ("a/.//", "."),
            ("/", ""),
            ("..a", "..a"),
        ] {
            assert_eq!(last_name(path), name, "{path}");
        }
    }

    /// Bytes read into the shell come back out as the same bytes, and leave
    /// as text as `from_utf8_lossy` makes them: every one- and two-byte input,
    /// and every stand-in's own encoding, alone and between other bytes.
    #[test]
    fn bytes_round_trip_through_stand_ins() {
        let mut inputs: Vec<Vec<u8>> = (0..=255u8).map(|b| vec![b]).collect();
        inputs.extend((0..=0xFFFFu16).map(|w| w.to_be_bytes().to_vec()));
        for hi in [0xBA, 0xBB] {
            for lo in 0x80..=0xBF {
                inputs.push(vec![0xF4, 0x8F, hi, lo]);
                inputs.push(vec![b'a', 0xF4, 0x8F, hi, lo, 0x80, b'b']);
            }
        }
        inputs.push(b"\xe3\x80a".to_vec());
        for bytes in &inputs {
            let text = decode(bytes);
            assert_eq!(&*encode(&text), bytes.as_slice(), "{bytes:x?}");
            assert_eq!(decode(&encode(&text)), text, "{bytes:x?}");
            assert_eq!(lossy(&text), String::from_utf8_lossy(bytes), "{bytes:x?}");
            assert_eq!(into_lossy(text), String::from_utf8_lossy(bytes), "{bytes:x?}");
        }
        // Bytes built from shell text (as escape expansion builds them) hold
        // each stand-in's encoding, which means the byte it stands in for.
        for b in 0x80..=0xFFu8 {
            let text = decode(&[b]);
            assert_eq!(&*restore(text.as_bytes()), [b].as_slice(), "{b:x}");
            let built = [b"<".as_slice(), text.as_bytes(), b"\xff>".as_slice()].concat();
            assert_eq!(&*restore(&built), [b'<', b, 0xFF, b'>'].as_slice(), "{b:x}");
        }
        // One stand-in per byte, not one U+FFFD per bad sequence.
        assert_eq!(decode(b"\xe3\x80a").chars().count(), 3);
        assert_eq!(decode(b"\xf4\x8f\xba\x80").chars().count(), 4);
        // Text that is UTF-8 and holds no stand-in is left as it is.
        assert_eq!(decode("é€x".as_bytes()), "é€x");
    }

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
            (r"sub\f.txt", if cfg!(windows) { r"sub\f.txt" } else { r"'sub\f.txt'" }),
            (r"C:\x\y.rs", if cfg!(windows) { r"C:\x\y.rs" } else { r"'C:\x\y.rs'" }),
            (r"a b\c", r"'a b\c'"),
            ("a b", "'a b'"),
            ("ab:c", "'ab:c'"),
            ("a:b", if cfg!(windows) { "a:b" } else { "'a:b'" }),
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
        #[cfg(unix)]
        assert_eq!(os_error_text(&io::Error::from_raw_os_error(1)), "Operation not permitted");
        let e = io::Error::from_raw_os_error(if cfg!(windows) { 5 } else { 13 });
        assert_eq!(os_error_text(&e), "Permission denied");
        let e = io::Error::from_raw_os_error(123);
        assert_eq!(os_error_text(&e), describe(&e));
        assert_eq!(os_error_text(&io::Error::other("custom")), "custom");
        assert_eq!(os_error_text(&io::ErrorKind::NotADirectory.into()), "Not a directory");
    }

    #[test]
    fn quotes_as_gnu_quote_does() {
        assert_eq!(gnu_quote(b"a'b"), "'a'b'");
        assert_eq!(gnu_quote(b"a\\b"), "'a\\\\b'");
        assert_eq!(gnu_quote(b"a\tb"), "'a\\tb'");
        assert_eq!(gnu_quote(b"a\x80"), "'a\\200'");
        assert_eq!(gnu_quote("é"), "'é'");
    }
}
