//! Filesystem utilities for Windows.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_TYPE_CHAR,
    FILE_TYPE_DISK, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW,
    FindNextFileW, GetFinalPathNameByHandleW, WIN32_FIND_DATAW,
};

use crate::error;
use crate::openfiles::OpenFile;
use crate::sys::platform::{owners, poll};

/// Cached list of executable extensions from the `PATHEXT` environment
/// variable. Each entry retains its leading dot (e.g. `".exe"`) and is stored
/// lowercased so case-insensitive comparisons can be done without allocating.
///
/// NOTE: This is cached for the process lifetime. Changes to `PATHEXT` made
/// inside the running shell are not reflected here. Bash itself has no
/// `PATHEXT` semantics, so this is generally acceptable for now.
static PATHEXT_EXTENSIONS: LazyLock<Vec<String>> = LazyLock::new(|| {
    std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
        .split(';')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect()
});

/// Returns the stem of a PATHEXT entry (with any leading `.` removed).
///
/// `PATHEXT` canonically stores entries like `.EXE`, but tolerant parsing
/// accepts entries without the leading dot too.
fn pathext_entry_stem(entry: &str) -> &str {
    entry.strip_prefix('.').unwrap_or(entry)
}

/// Returns true if the path's extension is in the PATHEXT list.
///
/// Performs case-insensitive comparison against the cached PATHEXT entries
/// without allocating.
fn has_executable_extension(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        PATHEXT_EXTENSIONS
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(pathext_entry_stem(e)))
    })
}

/// Returns true if `path` is, by itself, an existing executable file.
///
/// Used both for the initial check in [`resolve_executable`] and for
/// [`PathExt::executable`].
fn is_executable_file(path: &Path) -> bool {
    has_executable_extension(path) && path.is_file()
}

/// Returns true if `path` is a script: a file whose `#!` line names what runs it, which the
/// shell starts itself, as Git Bash does.
fn is_script(path: &Path) -> bool {
    use std::io::Read as _;

    let mut start = [0; 2];
    std::fs::File::open(path).is_ok_and(|mut file| file.read_exact(&mut start).is_ok())
        && start == *b"#!"
}

/// Resolves an owned path to the actual on-disk executable file, if any.
///
/// If the path is already a file with a `PATHEXT` extension, it is returned
/// unchanged (no allocation). Otherwise, each `PATHEXT` extension is appended
/// in turn and the first existing file is returned; last, the path itself, if
/// it's a script.
pub fn resolve_executable(path: PathBuf) -> Option<PathBuf> {
    match names_like(&path) {
        Some(names) if names.is_empty() => return None,
        Some(names) if names.iter().all(|name| !name.leads_elsewhere) => {
            return resolve_listed(path, &names);
        }
        _ => crate::pathsearch::is_unsure(),
    }
    if is_executable_file(&path) {
        return Some(path);
    }
    // Try appending each PATHEXT extension.
    for ext in PATHEXT_EXTENSIONS.iter() {
        let mut name = path.as_os_str().to_owned();
        name.push(ext);
        let candidate = PathBuf::from(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    is_script(&path).then_some(path)
}

/// A name in a folder.
struct Listed {
    name: String,
    is_folder: bool,
    /// Whether it's a link, so that only the system knows what it is.
    leads_elsewhere: bool,
}

/// Does as [`resolve_executable`] for a path of which the folder's names are known that begin
/// with its own.
///
/// # Arguments
///
/// * `path` - The path.
/// * `names` - The names.
fn resolve_listed(path: PathBuf, names: &[Listed]) -> Option<PathBuf> {
    let own = path.file_name()?.to_str()?;
    let is_file = |ext: &str| {
        names.iter().any(|listed| {
            let split = listed.name.split_at_checked(own.len());
            !listed.is_folder
                && split.is_some_and(|(stem, end)| {
                    stem.eq_ignore_ascii_case(own) && end.eq_ignore_ascii_case(ext)
                })
        })
    };
    if has_executable_extension(&path) && is_file("") {
        return Some(path);
    }
    if let Some(ext) = PATHEXT_EXTENSIONS.iter().find(|ext| is_file(ext)) {
        let mut name = path.into_os_string();
        name.push(ext);
        return Some(PathBuf::from(name));
    }
    (is_file("") && is_script(&path)).then_some(path)
}

/// Returns the names in a path's folder that begin with the path's own name. It asks the system
/// once, where each extension that the name could have would take a question of its own: most
/// folders of `PATH` have none of them.
///
/// Returns `None` for a name that the system reads in a way of its own, and where it doesn't
/// answer.
///
/// # Arguments
///
/// * `path` - The path.
#[expect(unsafe_code)]
fn names_like(path: &Path) -> Option<Vec<Listed>> {
    /// The longest path that every system takes as it is.
    const LONGEST: usize = 240;

    let own = path.file_name()?.to_str()?;
    let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '.');
    if !own.chars().all(is_plain) || own.ends_with('.') {
        return None;
    }
    let pattern: Vec<u16> = path.as_os_str().encode_wide().collect();
    if pattern.len() > LONGEST || pattern.contains(&0) || !path.is_absolute() {
        return None;
    }
    let pattern: Vec<u16> = pattern.into_iter().chain([u16::from(b'*'), 0]).collect();
    let mut found = WIN32_FIND_DATAW::default();
    // SAFETY: `pattern` ends with a 0, and `found` has room for the answer.
    let handle = unsafe {
        FindFirstFileExW(
            pattern.as_ptr(),
            FindExInfoBasic,
            (&raw mut found).cast(),
            FindExSearchNameMatch,
            std::ptr::null(),
            0,
        )
    };
    let mut names = Vec::new();
    if handle == INVALID_HANDLE_VALUE {
        let code = std::io::Error::last_os_error().raw_os_error()?;
        let is_absent =
            [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND].contains(&code.cast_unsigned());
        return is_absent.then_some(names);
    }
    loop {
        let end = found.cFileName.iter().position(|unit| *unit == 0);
        let name = found.cFileName.get(..end.unwrap_or(found.cFileName.len()));
        names.push(Listed {
            name: String::from_utf16_lossy(name.unwrap_or_default()),
            is_folder: found.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0,
            leads_elsewhere: found.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0,
        });
        // SAFETY: the handle is that of the search, and `found` has room for the answer.
        if unsafe { FindNextFileW(handle, &raw mut found) } == 0 {
            break;
        }
    }
    // SAFETY: the handle is that of the search, which nothing uses after this.
    unsafe { FindClose(handle) };
    Some(names)
}

/// Resolves a path to a potential executable.
///
/// This exists because Windows needs `PATHEXT` resolution to determine if a path resolves to an executable or not.
/// For example, if the cwd is `C:/` and there's an executable at `C:/tools/my_tool.cmd`, we expect `tools/my_tool`
/// to resolve to the executable `my_tool.cmd` (assuming `.CMD` is part of `PATHEXT`).
pub(crate) fn resolve_executable_path(path: PathBuf, working_dir: &Path) -> PathBuf {
    resolve_executable(working_dir.join(&path)).unwrap_or(path)
}

impl crate::sys::fs::PathExt for Path {
    fn readable(&self) -> bool {
        self.exists()
    }

    fn writable(&self) -> bool {
        self.metadata().is_ok_and(|m| !m.permissions().readonly())
    }

    fn executable(&self) -> bool {
        if is_executable_file(self) {
            return true;
        }
        // Try each PATHEXT extension without allocating a separate PathBuf
        // per candidate until one exists.
        PATHEXT_EXTENSIONS.iter().any(|ext| {
            let mut name = self.as_os_str().to_owned();
            name.push(ext);
            Self::new(&name).is_file()
        }) || is_script(self)
    }

    fn enterable(&self) -> bool {
        true
    }

    fn exists_and_is_block_device(&self) -> bool {
        false
    }

    fn exists_and_is_char_device(&self) -> bool {
        false
    }

    fn exists_and_is_fifo(&self) -> bool {
        false
    }

    fn exists_and_is_socket(&self) -> bool {
        false
    }

    fn exists_and_is_setgid(&self) -> bool {
        false
    }

    fn exists_and_is_setuid(&self) -> bool {
        false
    }

    fn exists_and_is_sticky_bit(&self) -> bool {
        false
    }

    fn exists_and_is_users(&self) -> bool {
        owners::is_users(self).unwrap_or(false)
    }

    fn exists_and_is_groups(&self) -> bool {
        owners::is_groups(self).unwrap_or(false)
    }

    fn get_device_and_inode(&self) -> Result<(u64, u64), crate::error::Error> {
        Ok(volume_and_index(self)?)
    }
}

/// Returns the serial number of the volume a file is on, and its index there, which together tell
/// it from all others.
///
/// # Arguments
///
/// * `path` - The file, or a link to it.
#[expect(unsafe_code)]
fn volume_and_index(path: &Path) -> std::io::Result<(u64, u64)> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES,
        GetFileInformationByHandle,
    };

    let file = std::fs::File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let mut known = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open for as long as the call takes, which writes to `known` alone.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut known) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let index = u64::from(known.nFileIndexHigh) << 32 | u64::from(known.nFileIndexLow);
    Ok((u64::from(known.dwVolumeSerialNumber), index))
}

/// Splits a platform-specific PATH-like value into individual paths.
///
/// On Windows, this delegates to [`std::env::split_paths`].
pub fn split_paths<T: AsRef<OsStr> + ?Sized>(s: &T) -> std::env::SplitPaths<'_> {
    std::env::split_paths(s)
}

/// Opens a null file that will discard all I/O.
pub fn open_null_file() -> Result<std::fs::File, error::Error> {
    let f = std::fs::File::options()
        .read(true)
        .write(true)
        .open("NUL")?;
    Ok(f)
}

/// Reads from the shell's standard input, and no more than asked for: what is left there is for
/// the programs that the shell starts. The standard library would read ahead, into a buffer of
/// its own; it only does so for a console, whose text it has to convert.
///
/// # Arguments
///
/// * `stdin` - The standard input.
/// * `into` - Gets what is read.
pub(crate) fn read_stdin(mut stdin: &std::io::Stdin, into: &mut [u8]) -> std::io::Result<usize> {
    use std::io::{IsTerminal as _, Read as _};
    use std::os::windows::io::AsHandle as _;

    if stdin.is_terminal() {
        return stdin.read(into);
    }
    let handle = stdin.as_handle().try_clone_to_owned()?;
    std::fs::File::from(handle).read(into)
}

/// Returns a path by which what's open can be asked about, and a regular file opened anew. A pipe,
/// a console and the null device have none.
///
/// # Arguments
///
/// * `file` - The open file.
#[expect(unsafe_code)]
pub fn path_of_open_file(file: &OpenFile) -> Option<PathBuf> {
    /// The most that a path can have, with the NUL at its end.
    const MOST: u32 = 32_768;

    let handle = poll::handle(file)?;
    if poll::type_of(handle) != FILE_TYPE_DISK {
        return None;
    }
    let mut room = vec![0; MOST as usize];
    // SAFETY: the file is open, and `room` is as long as it's said to be.
    let length =
        unsafe { GetFinalPathNameByHandleW(handle, room.as_mut_ptr(), MOST, FILE_NAME_NORMALIZED) };
    let name = room.get(..usize::try_from(length).ok()?)?;
    (length > 0).then(|| usual_path(PathBuf::from(OsString::from_wide(name))))
}

/// Returns whether an open file that has no path is a device: the null device or a console.
///
/// # Arguments
///
/// * `file` - The open file.
pub(crate) fn is_device(file: &OpenFile) -> bool {
    poll::handle(file).is_some_and(|handle| poll::type_of(handle) == FILE_TYPE_CHAR)
}

/// Gives the platform an opportunity to handle a special file path (e.g. `/dev/null`).
pub fn try_open_special_file(path: &Path) -> Option<Result<std::fs::File, std::io::Error>> {
    if path.ends_with("dev/null") && path.has_root() {
        Some(open_null_file().map_err(std::io::Error::other))
    } else {
        None
    }
}

/// Returns the Windows path an MSYS-style drive path names, as Git Bash reads it.
///
/// `/c` is `C:\` and `/c/dir/f` is `C:/dir/f` (a lone drive letter as the first component,
/// either case). Any other path (`//c`, `/cd`, `c/dir`, `/dev/null`) gives `None`.
pub fn msys_drive_path(path: &Path) -> Option<PathBuf> {
    let rest = path.to_str()?.strip_prefix('/')?;
    let mut chars = rest.chars();
    let drive = chars.next().filter(char::is_ascii_alphabetic)?;
    let after = chars.as_str();
    if !(after.is_empty() || after.starts_with('/')) {
        return None;
    }
    let mut mapped = String::with_capacity(rest.len() + 2);
    mapped.push(drive.to_ascii_uppercase());
    mapped.push(':');
    mapped.push_str(if after.is_empty() { "\\" } else { after });
    Some(PathBuf::from(mapped))
}

/// Returns the default paths where executables are typically found on Windows.
pub(crate) fn get_default_executable_search_paths() -> Vec<PathBuf> {
    default_system_paths()
}

/// Returns the default paths where standard system utilities are found on Windows.
pub fn get_default_standard_utils_paths() -> Vec<PathBuf> {
    default_system_paths()
}

fn default_system_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(sysroot) = std::env::var("SystemRoot") {
        paths.push(PathBuf::from(&sysroot).join("system32"));
        paths.push(PathBuf::from(&sysroot));
        paths.push(PathBuf::from(&sysroot).join("System32").join("Wbem"));
        paths.push(
            PathBuf::from(&sysroot)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0"),
        );
    }
    if let Ok(userprofile) = std::env::var("USERPROFILE") {
        paths.push(
            PathBuf::from(userprofile)
                .join("AppData")
                .join("Local")
                .join("Microsoft")
                .join("WindowsApps"),
        );
    }
    paths
}

/// Returns the path to the system-wide shell profile script.
///
/// On Windows, no system profile is loaded by default.
pub const fn get_system_profile_path() -> Option<&'static Path> {
    None
}

/// Returns the path to the system-wide shell rc script.
///
/// On Windows, no system rc file is loaded by default.
pub const fn get_system_rc_path() -> Option<&'static Path> {
    None
}

/// Returns the platform default for case-insensitive pathname expansion.
///
/// On Windows, filesystems are typically case-insensitive, so this returns `true`.
pub const fn default_case_insensitive_path_expansion() -> bool {
    true
}

/// Path separator characters on Windows.
const PATH_SEPARATORS: [char; 2] = ['/', '\\'];

/// Returns true if the string contains a path separator character.
///
/// On Windows, both `/` and `\` are considered path separators.
pub fn contains_path_separator(s: &str) -> bool {
    s.contains(PATH_SEPARATORS)
}

/// Returns true if the string ends with a path separator character.
///
/// On Windows, both `/` and `\` are considered path separators.
pub fn ends_with_path_separator(s: &str) -> bool {
    s.ends_with(PATH_SEPARATORS)
}

/// Returns the string with a trailing path separator removed, if present.
///
/// On Windows, both `/` and `\` are considered path separators.
pub fn strip_path_separator_suffix(s: &str) -> &str {
    s.strip_suffix(PATH_SEPARATORS).unwrap_or(s)
}

/// Finds the byte index of the last path separator in the string.
///
/// On Windows, both `/` and `\` are considered path separators.
pub fn rfind_path_separator(s: &str) -> Option<usize> {
    s.rfind(PATH_SEPARATORS)
}

/// Splits a string on path separator characters, returning an iterator of components.
///
/// On Windows, both `/` and `\` are used as separators.
pub fn split_path_for_pattern(s: &str) -> impl Iterator<Item = &str> {
    s.split(PATH_SEPARATORS)
}

/// Returns the root path for an absolute pattern, if the first component indicates one.
///
/// On Windows, recognizes both a leading separator (empty first component from splitting
/// a path like `/foo`) and a drive-letter prefix like `C:` as absolute.
///
/// TODO(windows): UNC paths like `\\server\share\foo` are not yet handled
/// specially; they split into `["", "", "server", "share", "foo"]`, and the
/// leading empty component causes them to be treated as if they were rooted
/// at `/`, which drops the server/share portion. Supporting UNC requires
/// peeking further into the component list.
pub fn pattern_path_root(first_component: &str) -> Option<PathBuf> {
    if first_component.is_empty() {
        // Leading separator, e.g. `/foo` split into ["", "foo"].
        Some(PathBuf::from("/"))
    } else if first_component.len() == 2
        && first_component.as_bytes()[0].is_ascii_alphabetic()
        && first_component.as_bytes()[1] == b':'
    {
        // Drive letter prefix, e.g. `c:/foo` split into ["c:", "foo"].
        let mut root = String::with_capacity(3);
        root.push_str(first_component);
        root.push('/');
        Some(PathBuf::from(root))
    } else {
        None
    }
}

/// Pushes a component onto a path for pattern expansion.
///
/// On Windows, `PathBuf::push` has special drive-letter and root-replacement
/// semantics that conflict with shell path construction (e.g. pushing `C:foo`
/// onto `D:\bar` replaces the whole path). This function always appends the
/// component as a child, operating on the underlying `OsString` so non-UTF-8
/// content in the path is preserved and no reallocation is needed.
pub fn push_path_for_pattern(path: &mut PathBuf, component: impl AsRef<OsStr>) {
    // Separator characters are ASCII, and WTF-8-encoded OsStr bytes are a
    // superset of UTF-8, so checking the last byte directly is safe.
    let bytes = path.as_os_str().as_encoded_bytes();
    let needs_sep = !bytes.is_empty() && !matches!(bytes.last(), Some(b'/' | b'\\'));

    let buf = path.as_mut_os_string();
    if needs_sep {
        buf.push("/");
    }
    buf.push(component);
}

/// Normalizes path separators for shell output.
///
/// On Windows, replaces `\` with `/` since backslash is the shell escape character.
pub fn normalize_path_separators(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('\\') {
        std::borrow::Cow::Owned(s.replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// Returns the path as the shell keeps and shows it: with `/`, which scripts take a path apart at
/// (`${PWD##*/}`). A verbatim one (`\\?\`) has no other separator than `\` and stays as it is.
pub fn shell_path(path: PathBuf) -> PathBuf {
    match path.to_str() {
        Some(text) if text.contains('\\') && !text.starts_with(r"\\?\") => {
            PathBuf::from(normalize_path_separators(text).into_owned())
        }
        _ => path,
    }
}

/// Returns the path to ask the system for.
///
/// Windows takes a `..` and the name before it away unseen, so that `x/../f` is `f` even with no
/// `x`, where Unix finds nothing, and `link/..` is the link's directory, not that of what it leads
/// to. Here the first `..` is left out, as nothing stands below a name that is no directory either,
/// and the second goes from where the link leads. Where such a path ends with the first, a name
/// stands for the `..`, or the path would be that of `x`. A relative path is one from `dir`.
pub fn with_real_parents(dir: &Path, path: PathBuf) -> PathBuf {
    let mut real = PathBuf::new();
    let mut is_changed = false;
    let mut ends_nowhere = false;
    if path.components().any(|part| part == Component::ParentDir) {
        for part in path.components() {
            ends_nowhere = false;
            let is_after_name = matches!(real.components().next_back(), Some(Component::Normal(_)));
            if part == Component::ParentDir && is_after_name {
                let place = dir.join(&real);
                if !place.is_dir() {
                    is_changed = true;
                    ends_nowhere = true;
                    continue;
                }
                if place.is_symlink()
                    && let Ok(target) = real_path(&place)
                {
                    is_changed = true;
                    real = target;
                }
            }
            real.push(part);
        }
    }
    if ends_nowhere {
        real.push("_");
    }
    if is_changed { real } else { path }
}

/// Returns the path without links that names a file, in the usual form.
///
/// The system gives a verbatim one (`\\?\C:\dir`), which many programs do not read. One that only
/// the verbatim form can name, with a dot or a space at the end of a name, stays as it is.
pub fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    Ok(usual_path(path.canonicalize()?))
}

/// Returns a path in the usual form that the system gave in the verbatim one.
///
/// # Arguments
///
/// * `real` - The path.
fn usual_path(real: PathBuf) -> PathBuf {
    let needs_verbatim = real.components().any(|part| {
        matches!(part, Component::Normal(name) if name.to_string_lossy().ends_with(['.', ' ']))
    });
    let Some(text) = real.to_str().filter(|_| !needs_verbatim) else {
        return real;
    };
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(std::format!(r"\\{share}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => real,
    }
}

/// What a shell's directory is where its path doesn't lead to it any more: nothing here.
#[derive(Clone, Debug, Default)]
pub struct Place(());

impl Place {
    /// Keeps hold of a directory.
    ///
    /// # Arguments
    ///
    /// * `_dir` - Its path.
    pub(crate) const fn of(_dir: &std::path::Path) -> Self {
        Self(())
    }

    /// Returns that of the shell's own process.
    pub(crate) const fn own() -> Self {
        Self(())
    }
}

/// Returns the given path if it's one of the names of a directory. Here a path names it in a way
/// of its own, which the shell doesn't take from others.
///
/// # Arguments
///
/// * `_given` - The path.
/// * `_dir` - The directory.
pub(crate) const fn same_dir_by_name(
    _given: &std::path::Path,
    _dir: &std::path::Path,
) -> Option<std::path::PathBuf> {
    None
}

#[cfg(test)]
#[expect(clippy::panic_in_result_fn)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_found_by_the_extensions_that_they_may_have() -> std::io::Result<()> {
        let scratch = tempfile::tempdir()?;
        let folder = scratch.path();
        for name in [
            "one.EXE",
            "one.txt",
            "two.cmd",
            "two.exe",
            "three",
            "four.txt",
            "none.exex",
        ] {
            std::fs::write(folder.join(name), "")?;
        }
        std::fs::write(folder.join("five"), "#!/bin/sh\n")?;
        std::fs::create_dir(folder.join("six.exe"))?;
        std::fs::write(folder.join("six.bat"), "")?;
        for (name, found) in [
            ("one", Some("one.exe")),
            ("ONE", Some("ONE.exe")),
            ("one.exe", Some("one.exe")),
            ("two", Some("two.exe")),
            ("two.cmd", Some("two.cmd")),
            ("three", None),
            ("four", None),
            ("four.txt", None),
            ("none", None),
            ("five", Some("five")),
            ("six", Some("six.bat")),
            ("missing", None),
        ] {
            let resolved = resolve_executable(folder.join(name));
            assert_eq!(resolved, found.map(|found| folder.join(found)), "{name}");
        }
        assert_eq!(resolve_executable(folder.join("no").join("one")), None);
        Ok(())
    }

    #[test]
    fn path_separator_helpers_both_slashes() {
        assert!(contains_path_separator("foo/bar"));
        assert!(contains_path_separator(r"foo\bar"));
        assert!(contains_path_separator(r"mixed/and\back"));
        assert!(!contains_path_separator("foobar"));

        assert!(ends_with_path_separator("foo/"));
        assert!(ends_with_path_separator(r"foo\"));
        assert!(!ends_with_path_separator("foo"));

        assert_eq!(strip_path_separator_suffix("foo/"), "foo");
        assert_eq!(strip_path_separator_suffix(r"foo\"), "foo");
        assert_eq!(strip_path_separator_suffix("foo"), "foo");

        assert_eq!(rfind_path_separator("a/b/c"), Some(3));
        assert_eq!(rfind_path_separator(r"a\b\c"), Some(3));
        assert_eq!(rfind_path_separator(r"a/b\c"), Some(3));
        assert_eq!(rfind_path_separator("abc"), None);
    }

    #[test]
    fn split_path_for_pattern_both_slashes() {
        let parts: Vec<_> = split_path_for_pattern("a/b/c").collect();
        assert_eq!(parts, vec!["a", "b", "c"]);

        let parts: Vec<_> = split_path_for_pattern(r"a\b\c").collect();
        assert_eq!(parts, vec!["a", "b", "c"]);

        let parts: Vec<_> = split_path_for_pattern(r"a/b\c").collect();
        assert_eq!(parts, vec!["a", "b", "c"]);

        let parts: Vec<_> = split_path_for_pattern("/a/b").collect();
        assert_eq!(parts, vec!["", "a", "b"]);
    }

    #[test]
    fn pattern_path_root_leading_separator() {
        assert_eq!(pattern_path_root(""), Some(PathBuf::from("/")));
    }

    #[test]
    fn pattern_path_root_drive_letters() {
        assert_eq!(pattern_path_root("c:"), Some(PathBuf::from("c:/")));
        assert_eq!(pattern_path_root("C:"), Some(PathBuf::from("C:/")));
        assert_eq!(pattern_path_root("Z:"), Some(PathBuf::from("Z:/")));
    }

    #[test]
    fn pattern_path_root_rejects_non_drive_two_char_prefix() {
        // "1:" is not a valid drive letter — must be alphabetic.
        assert_eq!(pattern_path_root("1:"), None);
        // Longer drive-like strings are not treated as roots.
        assert_eq!(pattern_path_root("cd"), None);
        assert_eq!(pattern_path_root("c:\\"), None);
        assert_eq!(pattern_path_root("foo"), None);
    }

    #[test]
    fn push_path_for_pattern_appends_with_forward_slash() {
        let mut p = PathBuf::from(r"C:\Users\reuben");
        push_path_for_pattern(&mut p, "foo");
        // Forward slash is used as the appended separator, yielding mixed
        // separators — acceptable because `normalize_path_separators` is
        // applied downstream before display.
        assert_eq!(p, PathBuf::from(r"C:\Users\reuben/foo"));
    }

    #[test]
    fn push_path_for_pattern_no_double_separator() {
        let mut p = PathBuf::from("C:/Users/reuben/");
        push_path_for_pattern(&mut p, "foo");
        assert_eq!(p, PathBuf::from("C:/Users/reuben/foo"));

        let mut p = PathBuf::from(r"C:\Users\reuben\");
        push_path_for_pattern(&mut p, "foo");
        assert_eq!(p, PathBuf::from(r"C:\Users\reuben\foo"));
    }

    #[test]
    fn push_path_for_pattern_onto_drive_root() {
        let mut p = PathBuf::from("c:/");
        push_path_for_pattern(&mut p, "foo");
        assert_eq!(p, PathBuf::from("c:/foo"));
    }

    #[test]
    fn push_path_for_pattern_onto_empty() {
        let mut p = PathBuf::new();
        push_path_for_pattern(&mut p, "foo");
        // Empty path stays un-prefixed — we only add a separator between
        // existing content and the new component.
        assert_eq!(p, PathBuf::from("foo"));
    }

    #[test]
    fn normalize_path_separators_converts_backslashes() {
        use std::borrow::Cow;
        // Already-forward-slashed input is borrowed (no allocation).
        assert!(matches!(
            normalize_path_separators("c:/foo/bar"),
            Cow::Borrowed("c:/foo/bar")
        ));
        // Mixed or backslashed input becomes owned and fully forward-slashed.
        let normalized = normalize_path_separators(r"c:\foo\bar");
        assert_eq!(normalized.as_ref(), "c:/foo/bar");
        let normalized = normalize_path_separators(r"c:\foo/bar");
        assert_eq!(normalized.as_ref(), "c:/foo/bar");
    }

    #[test]
    fn shell_paths_have_forward_slashes() {
        let cases = [
            (r"C:\dir\sub", "C:/dir/sub"),
            (r"C:\dir/sub", "C:/dir/sub"),
            (r"\\server\share\dir", "//server/share/dir"),
            (r"\\?\C:\dir\sub", r"\\?\C:\dir\sub"),
            ("C:/dir", "C:/dir"),
        ];
        for (path, shown) in cases {
            assert_eq!(
                shell_path(PathBuf::from(path)).to_str(),
                Some(shown),
                "{path}"
            );
        }
        assert!(shell_path(PathBuf::from(r"\\server\share\dir")).is_absolute());
    }

    #[test]
    fn a_parent_is_taken_of_what_is_there() {
        let dir = std::env::temp_dir().join(std::format!("brush-parents-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::write(dir.join("f"), "").unwrap();
        for (path, wanted) in [
            (r"a\..\f", r"a\..\f"),
            (r"x\..\f", r"x\f"),
            (r"f\..\a", r"f\a"),
            (r"a\..\x\..\..\a", r"a\..\x\a"),
            (r"a\..", r"a\.."),
            (r"x\..", r"x\_"),
            (r"f\..", r"f\_"),
        ] {
            assert_eq!(
                with_real_parents(Path::new(""), dir.join(path)),
                dir.join(wanted),
                "{path}"
            );
            assert_eq!(
                with_real_parents(&dir, path.into()),
                Path::new(wanted),
                "{path}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_real_path_is_not_a_verbatim_one() {
        let dir = std::env::temp_dir();
        let real = real_path(&dir).unwrap();
        assert!(
            !real.to_string_lossy().starts_with(r"\\?\"),
            "{}",
            real.display()
        );
        assert_eq!(real.canonicalize().unwrap(), dir.canonicalize().unwrap());
    }

    #[test]
    fn default_case_insensitive_is_true() {
        assert!(default_case_insensitive_path_expansion());
    }

    #[test]
    fn has_executable_extension_is_case_insensitive() {
        // Force the PATHEXT cache for this test's defaults.
        assert!(has_executable_extension(Path::new("foo.exe")));
        assert!(has_executable_extension(Path::new("foo.EXE")));
        assert!(has_executable_extension(Path::new("foo.Cmd")));
        assert!(!has_executable_extension(Path::new("foo.txt")));
        assert!(!has_executable_extension(Path::new("foo")));
    }

    #[test]
    fn pathext_entry_stem_strips_dot() {
        assert_eq!(pathext_entry_stem(".exe"), "exe");
        assert_eq!(pathext_entry_stem(".cmd"), "cmd");
        // Tolerant: entries without a leading dot are returned as-is.
        assert_eq!(pathext_entry_stem("exe"), "exe");
        assert_eq!(pathext_entry_stem(""), "");
    }

    #[test]
    fn resolve_executable_for_nonexistent_returns_none() {
        // A path that cannot exist on any test host.
        let path = PathBuf::from(r"C:\__brush_test_definitely_missing__");
        assert!(resolve_executable(path).is_none());
    }
}
