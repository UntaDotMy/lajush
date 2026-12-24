//! Files that another program has open. Windows lets nobody rename or remove a file while a program that did not allow it reads it, and a virus scanner reads every new program for a moment: what is asked for is tried again until the file is free.

use std::io;
use std::path::Path;
#[cfg(windows)]
use std::time::{Duration, Instant};

/// How long a file of lajush's own is waited for: a scanner takes its time over a program of this size.
#[cfg(windows)]
const OWN: Duration = Duration::from_secs(10);

/// How long a command waits for one file: it may have to do with many, and what a program keeps open does not come free.
#[cfg(windows)]
const ANY: Duration = Duration::from_millis(100);

/// Gives one of lajush's own files, or a client's settings, another name. @param from: the file. @param to: its new name.
pub(crate) fn rename_own(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return until_free(OWN, from, to, || std::fs::rename(from, to));
    #[cfg(not(windows))]
    std::fs::rename(from, to)
}

/// Gives a file another name for a command. @param from: the file. @param to: its new name.
pub(crate) fn rename(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        let to = &*folder_name(from, to);
        until_free(ANY, from, to, || std::fs::rename(from, to))
    }
    #[cfg(not(windows))]
    std::fs::rename(from, to)
}

/// The new name of a folder without a `/` at its end. For some ten seconds, while Windows Defender puts a new version of itself in place, Windows refuses such a name as a wrong parameter, whichever way it is asked, and takes the name without it. @param from: what gets the name; @param to: the name.
#[cfg(windows)]
fn folder_name<'a>(from: &Path, to: &'a Path) -> std::borrow::Cow<'a, Path> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let is_named = matches!(to.components().next_back(), Some(std::path::Component::Normal(_)));
    if !is_named || !crate::builtin_io::names_folder(to) || !from.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        return to.into();
    }
    let mut name = to.as_os_str().encode_wide().collect::<Vec<_>>();
    while name.last().is_some_and(|&end| end == u16::from(b'/') || end == u16::from(b'\\')) {
        name.pop();
    }
    std::path::PathBuf::from(std::ffi::OsString::from_wide(&name)).into()
}

/// Removes a file for a command. @param path: the file.
pub(crate) fn remove_file(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return until_free(ANY, path, path, || std::fs::remove_file(path));
    #[cfg(not(windows))]
    std::fs::remove_file(path)
}

/// Removes an empty folder for a command. @param path: the folder.
pub(crate) fn remove_folder(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return until_free(ANY, path, path, || std::fs::remove_dir(path));
    #[cfg(not(windows))]
    std::fs::remove_dir(path)
}

/// Tries again while another program has a file open. @param limit: for how long; @param from: the file; @param to: the one it takes the place of, or itself; @param act: does it.
#[cfg(windows)]
fn until_free(limit: Duration, from: &Path, to: &Path, act: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let start = Instant::now();
    let mut pause = Duration::from_millis(1);
    loop {
        match act() {
            Err(e) if is_held(&e, from, to) && start.elapsed() < limit => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(50));
            }
            done => return done,
        }
    }
}

/// Whether something failed because another program has one of the files open. Windows says so, or that access is denied, which has other reasons as well: then the files are asked. A folder may be renamed as such, but not while a file in it is open. @param e: the error; @param from: a file; @param to: the other.
#[cfg(windows)]
fn is_held(e: &io::Error, from: &Path, to: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT};
    // @param e: an error; @param code: one of Windows' own.
    let says = |e: &io::Error, code: u32| e.raw_os_error() == Some(code.cast_signed());
    // @param path: a file.
    let ask = |path: &Path| {
        let mut asked = std::fs::OpenOptions::new();
        asked.access_mode(DELETE).custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
        asked.open(path)
    };
    // @param path: a file.
    let is_open = |path: &Path| ask(path).is_err_and(|e| says(&e, ERROR_SHARING_VIOLATION));
    // @param folder: what was to be renamed.
    let holds_open = |folder: &Path| ask(folder).and_then(|file| file.metadata()).is_ok_and(|meta| meta.is_dir());
    says(e, ERROR_SHARING_VIOLATION)
        || (says(e, ERROR_ACCESS_DENIED) && (is_open(from) || is_open(to) || (to.symlink_metadata().is_err() && holds_open(from))))
}

#[cfg(all(test, windows))]
mod tests {
    use std::fs::OpenOptions;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::PathBuf;
    use std::time::Duration;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

    /// An empty folder for a test, and two files in it. @param name: the test's own part of its name.
    fn two_files(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("lajush-busy-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("from"), dir.join("to"));
        std::fs::write(&from, "new").unwrap();
        std::fs::write(&to, "old").unwrap();
        (dir, from, to)
    }

    /// A file that a scanner reads is renamed as soon as the scanner is done, and so is one that takes the place of a file that is read.
    #[test]
    fn a_file_that_is_read_for_a_moment_is_waited_for() {
        for held in ["from", "to"] {
            let (dir, from, to) = two_files(held);
            let scanner = OpenOptions::new().read(true).share_mode(0).open(dir.join(held)).unwrap();
            let reading = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                drop(scanner);
            });
            super::rename_own(&from, &to).unwrap();
            reading.join().unwrap();
            assert_eq!(std::fs::read_to_string(&to).unwrap(), "new", "{held}");
            assert!(!from.exists(), "{held}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// A folder is renamed as soon as nobody reads a file in it, also under a name with a `/` at its end.
    #[test]
    fn a_folder_with_a_file_that_is_read_is_waited_for() {
        for end in ["", "/"] {
            let (dir, from, _) = two_files("folder");
            let folder = dir.join("d");
            std::fs::create_dir(&folder).unwrap();
            std::fs::rename(&from, folder.join("from")).unwrap();
            let scanner = OpenOptions::new().read(true).open(folder.join("from")).unwrap();
            let reading = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                drop(scanner);
            });
            super::rename(&folder, std::path::Path::new(&format!("{}{end}", dir.join("new").display()))).unwrap();
            reading.join().unwrap();
            assert_eq!(std::fs::read_to_string(dir.join("new").join("from")).unwrap(), "new", "{end}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    /// A folder's new name loses what is at its end, but neither a drive nor what a file is to be called does.
    #[test]
    fn a_folder_gets_its_name_without_a_slash_at_the_end() {
        let (dir, file, _) = two_files("named");
        for (from, to, name) in [
            (&dir, "new/", "new"),
            (&dir, r"a/new\/\", "a/new"),
            (&dir, "new", "new"),
            (&dir, "C:/", "C:/"),
            (&dir, r"\\?\C:\new\", r"\\?\C:\new"),
            (&file, "new/", "new/"),
        ] {
            assert_eq!(super::folder_name(from, to.as_ref()).as_os_str(), name, "{to}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A folder is removed as soon as nobody lists it.
    #[test]
    fn a_folder_that_is_listed_for_a_moment_is_waited_for() {
        let (dir, _, _) = two_files("listed");
        let folder = dir.join("d");
        std::fs::create_dir(&folder).unwrap();
        let mut asked = OpenOptions::new();
        let scanner = asked.read(true).share_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(&folder).unwrap();
        let reading = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            drop(scanner);
        });
        super::remove_folder(&folder).unwrap();
        reading.join().unwrap();
        assert!(!folder.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A file that stays open is told of after the time a command waits, and nothing was changed.
    #[test]
    fn a_file_that_stays_open_is_told_of() {
        let (dir, from, to) = two_files("stays");
        let program = OpenOptions::new().read(true).share_mode(0).open(&to).unwrap();
        assert!(super::rename(&from, &to).is_err());
        assert!(super::remove_file(&to).is_err());
        drop(program);
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "old");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
