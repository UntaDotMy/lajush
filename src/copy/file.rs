//! One file for `cp` and `mv`: what is known of it, and what a copy gets of that.

use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

#[cfg(unix)]
pub(super) use linux::*;
#[cfg(windows)]
pub(super) use windows::*;

/// What a file is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    File,
    Folder,
    Link,
    /// A fifo, a device or a socket.
    Special,
}

/// A file's number, and that of the file system it is on.
pub(super) type Id = (u64, u64);

/// What is known of a file.
#[derive(Clone, Debug)]
pub(super) struct Meta {
    pub(super) kind: Kind,
    pub(super) id: Id,
    pub(super) links: u64,
    /// With the kind in it; made up on Windows, where only whether a file is read-only is known.
    pub(super) mode: u32,
    pub(super) owner: (u32, u32),
    /// The device a device file stands for.
    #[cfg(unix)]
    pub(super) device: u64,
    pub(super) size: u64,
    /// Whether some of it takes no room on the disk.
    pub(super) has_holes: bool,
    pub(super) accessed: SystemTime,
    pub(super) modified: SystemTime,
}

impl Meta {
    pub(super) fn is_folder(&self) -> bool {
        self.kind == Kind::Folder
    }

    pub(super) fn is_link(&self) -> bool {
        self.kind == Kind::Link
    }

    pub(super) fn is_fifo(&self) -> bool {
        self.mode & 0o170_000 == 0o010_000
    }

    /// The part of the mode that can be set.
    pub(super) fn rights(&self) -> u32 {
        self.mode & 0o7777
    }

    /// What a stream of the shell's is taken for, which no file system knows: each time for another one.
    pub(super) fn of_stream() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let now = SystemTime::now();
        Self {
            kind: Kind::Special,
            id: (u64::MAX, NEXT.fetch_add(1, Ordering::Relaxed)),
            links: 1,
            mode: 0o010_600,
            owner: (0, 0),
            #[cfg(unix)]
            device: 0,
            size: 0,
            has_holes: false,
            accessed: now,
            modified: now,
        }
    }
}

/// A file that attributes are taken from or given to.
#[derive(Clone, Copy)]
pub(super) enum At<'a> {
    Open(&'a File),
    /// By its name, and itself if it is a link.
    Named(&'a Path),
}

#[cfg(unix)]
mod linux {
    use std::ffi::{CStr, CString, OsString};
    use std::fs::{File, Metadata, OpenOptions};
    use std::io;
    use std::os::fd::{AsRawFd, IntoRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirEntryExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{At, Kind, Meta};

    /// The attributes that hold who else may use a file, and who may use what is made in a folder.
    const LISTS: [&CStr; 2] = [c"system.posix_acl_access", c"system.posix_acl_default"];

    /// @param done: what a system call returned.
    fn check(done: i32) -> io::Result<()> {
        if done < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// @param path: a path for a system call.
    fn text(path: &Path) -> io::Result<CString> {
        Ok(CString::new(path.as_os_str().as_bytes())?)
    }

    impl From<&Metadata> for Meta {
        /// @param meta: what the system says.
        fn from(meta: &Metadata) -> Self {
            let kind = meta.file_type();
            Self {
                kind: match () {
                    () if kind.is_file() => Kind::File,
                    () if kind.is_dir() => Kind::Folder,
                    () if kind.is_symlink() => Kind::Link,
                    () => Kind::Special,
                },
                id: (meta.dev(), meta.ino()),
                links: meta.nlink(),
                mode: meta.mode(),
                owner: (meta.uid(), meta.gid()),
                device: meta.rdev(),
                size: meta.len(),
                has_holes: meta.blocks() * 512 < meta.len(),
                accessed: meta.accessed().unwrap_or(UNIX_EPOCH),
                modified: meta.modified().unwrap_or(UNIX_EPOCH),
            }
        }
    }

    /// @param path: a file. @param follows: whether a link stands for what it leads to.
    pub(in crate::copy) fn look(path: &Path, follows: bool) -> io::Result<Meta> {
        Ok(Meta::from(&if follows { path.metadata()? } else { path.symlink_metadata()? }))
    }

    /// @param file: an open file.
    pub(in crate::copy) fn look_at(file: &File) -> io::Result<Meta> {
        Ok(Meta::from(&file.metadata()?))
    }

    /// What is in a folder, in the order of the files' numbers. @param path: the folder.
    pub(in crate::copy) fn names(path: &Path) -> io::Result<Vec<OsString>> {
        let entries = path.read_dir()?.map(|entry| entry.map(|entry| (entry.ino(), entry.file_name())));
        let mut entries = entries.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|(id, _)| *id);
        Ok(entries.into_iter().map(|(_, name)| name).collect())
    }

    /// The bits that new files do not get.
    pub(in crate::copy) fn umask() -> u32 {
        crate::tar::rights().1
    }

    /// Whether this process may do everything.
    pub(in crate::copy) fn is_admin() -> bool {
        // SAFETY: only asks for this process's user.
        unsafe { libc::geteuid() == 0 }
    }

    /// Opens a file to read it. @param path: the file. @param follows: whether it may be a link.
    pub(in crate::copy) fn open_input(path: &Path, follows: bool) -> io::Result<File> {
        File::options().read(true).custom_flags(if follows { 0 } else { libc::O_NOFOLLOW }).open(path)
    }

    /// Opens a file to write to it. @param options: what is to be done with one that is there; @param path: the file; @param mode: what a new one gets, less the umask.
    pub(in crate::copy) fn open_output(options: &mut OpenOptions, path: &Path, mode: u32) -> io::Result<File> {
        options.write(true).mode(mode).open(path)
    }

    /// Makes a folder, or what is there one that can be gone into and written to; gives what it is then, and how it was made. @param path: where; @param mode: its mode, less the umask.
    pub(in crate::copy) fn make_folder(path: &Path, mode: u32) -> io::Result<Meta> {
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), mode).create(path)?;
        look(path, false)
    }

    /// Makes a fifo, a device or a socket. @param path: where; @param like: what it is to be; @param mode: its mode, less the umask.
    pub(in crate::copy) fn make_special(path: &Path, like: &Meta, mode: u32) -> io::Result<()> {
        // SAFETY: only reads the path.
        check(unsafe { libc::mknod(text(path)?.as_ptr(), (like.mode & libc::S_IFMT) | mode, like.device) })
    }

    /// Whether this process may write to what is there; a link counts as writable, for it is replaced itself. @param path: the file; @param meta: what it is.
    pub(in crate::copy) fn is_writable(path: &Path, meta: &Meta) -> bool {
        // SAFETY: only reads the path.
        meta.is_link()
            || text(path).is_ok_and(|path| unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::W_OK, libc::AT_EACCESS) } == 0)
    }

    /// Closes a file, and says if what was written to it got lost only then. @param file: the file.
    pub(in crate::copy) fn close(file: File) -> io::Result<()> {
        // SAFETY: the descriptor is this function's alone.
        check(unsafe { libc::close(file.into_raw_fd()) })
    }

    /// Gives a file another name if nothing has that yet. @param from: its name; @param to: the new one.
    pub(in crate::copy) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
        match rename_with(from, to, libc::RENAME_NOREPLACE) {
            Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)) => match to.symlink_metadata() {
                Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
                Err(_) => std::fs::rename(from, to),
            },
            done => done,
        }
    }

    /// Lets two files change their names. @param from: one; @param to: the other.
    pub(in crate::copy) fn exchange(from: &Path, to: &Path) -> io::Result<()> {
        rename_with(from, to, libc::RENAME_EXCHANGE)
    }

    /// Gives a file the name of another, which is gone then. @param from: the file; @param to: the other.
    pub(in crate::copy) fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    /// @param from: a file. @param to: its new name. @param flags: what is to be done with one that has it.
    fn rename_with(from: &Path, to: &Path, flags: u32) -> io::Result<()> {
        let (from, to) = (text(from)?, text(to)?);
        // SAFETY: only reads the two paths.
        let done = unsafe { libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), flags) };
        if done < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// @param time: a time, which may be before 1970.
    fn timespec(time: SystemTime) -> libc::timespec {
        // SAFETY: zeroed is a valid `timespec`.
        let mut at: libc::timespec = unsafe { std::mem::zeroed() };
        let (seconds, nanos) = match time.duration_since(UNIX_EPOCH) {
            Ok(since) => (i64::try_from(since.as_secs()).unwrap_or(i64::MAX), since.subsec_nanos()),
            Err(before) => {
                let before = before.duration();
                let whole = -i64::try_from(before.as_secs()).unwrap_or(i64::MAX);
                if before.subsec_nanos() == 0 { (whole, 0) } else { (whole - 1, 1_000_000_000 - before.subsec_nanos()) }
            }
        };
        (at.tv_sec, at.tv_nsec) = (seconds, nanos.into());
        at
    }

    impl At<'_> {
        /// Sets both times. @param accessed: when it was read; @param modified: when it was written.
        pub(in crate::copy) fn set_times(self, accessed: SystemTime, modified: SystemTime) -> io::Result<()> {
            let times = [timespec(accessed), timespec(modified)];
            // SAFETY: an open descriptor or a path, and two times, all only read.
            check(unsafe {
                match self {
                    At::Open(file) => libc::futimens(file.as_raw_fd(), times.as_ptr()),
                    At::Named(path) => libc::utimensat(libc::AT_FDCWD, text(path)?.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW),
                }
            })
        }

        /// @param owner: the user, if that is to be set, and the group.
        pub(in crate::copy) fn set_owner(self, owner: (Option<u32>, u32)) -> io::Result<()> {
            match self {
                At::Open(file) => std::os::unix::fs::fchown(file, owner.0, Some(owner.1)),
                At::Named(path) => std::os::unix::fs::lchown(path, owner.0, Some(owner.1)),
            }
        }

        /// @param mode: what it gets, whatever the umask. A link has none, and what it leads to is left alone.
        pub(in crate::copy) fn set_mode(self, mode: u32) -> io::Result<()> {
            match self {
                At::Open(file) => file.set_permissions(PermissionsExt::from_mode(mode)),
                // SAFETY: only reads the path.
                At::Named(path) => check(unsafe { libc::fchmodat(libc::AT_FDCWD, text(path)?.as_ptr(), mode, libc::AT_SYMLINK_NOFOLLOW) }),
            }
        }

        /// The value of an attribute, if it has that. @param name: the attribute.
        fn attribute(self, name: &CStr) -> io::Result<Vec<u8>> {
            read(|room| {
                let (at, length) = (room.as_mut_ptr().cast(), room.len());
                // SAFETY: the names end in a NUL, and `room` is as long as it is said to be.
                Ok(unsafe {
                    match self {
                        At::Open(file) => libc::fgetxattr(file.as_raw_fd(), name.as_ptr(), at, length),
                        At::Named(path) => libc::lgetxattr(text(path)?.as_ptr(), name.as_ptr(), at, length),
                    }
                })
            })
        }

        /// The names of its attributes, each ended by a NUL.
        fn attributes(self) -> io::Result<Vec<u8>> {
            read(|room| {
                let (at, length) = (room.as_mut_ptr().cast(), room.len());
                // SAFETY: as in `attribute`.
                Ok(unsafe {
                    match self {
                        At::Open(file) => libc::flistxattr(file.as_raw_fd(), at, length),
                        At::Named(path) => libc::llistxattr(text(path)?.as_ptr(), at, length),
                    }
                })
            })
        }

        /// @param name: an attribute. @param value: its value.
        fn set_attribute(self, name: &CStr, value: &[u8]) -> io::Result<()> {
            let (at, length) = (value.as_ptr().cast(), value.len());
            // SAFETY: the names end in a NUL, and `value` is as long as it is said to be.
            check(unsafe {
                match self {
                    At::Open(file) => libc::fsetxattr(file.as_raw_fd(), name.as_ptr(), at, length, 0),
                    At::Named(path) => libc::lsetxattr(text(path)?.as_ptr(), name.as_ptr(), at, length, 0),
                }
            })
        }

        /// @param name: an attribute, which it need not have.
        fn remove_attribute(self, name: &CStr) -> io::Result<()> {
            // SAFETY: the names end in a NUL.
            check(unsafe {
                match self {
                    At::Open(file) => libc::fremovexattr(file.as_raw_fd(), name.as_ptr()),
                    At::Named(path) => libc::lremovexattr(text(path)?.as_ptr(), name.as_ptr()),
                }
            })
        }

        /// Gives a copy the lists of who else may use the file, or takes away those it has. @param copy: the copy; @param is_new: whether it was made just now, without any; @param is_folder: whether it is a folder.
        pub(in crate::copy) fn copy_lists(self, copy: At<'_>, is_new: bool, is_folder: bool) -> io::Result<()> {
            for name in &LISTS[..1 + usize::from(is_folder)] {
                match self.attribute(name) {
                    Ok(list) => copy.set_attribute(name, &list)?,
                    Err(_) if !is_new => drop(copy.remove_attribute(name)),
                    Err(_) => {}
                }
            }
            Ok(())
        }

        /// Gives a copy the file's other attributes; for each that cannot be given its name, and why. @param copy: the copy; @param only_mark: whether only the mark for SELinux is meant.
        pub(in crate::copy) fn copy_attributes(self, copy: At<'_>, only_mark: bool) -> Vec<(String, io::Error)> {
            let names = match self.attributes() {
                Ok(names) => names,
                Err(e) if e.kind() == io::ErrorKind::Unsupported => return Vec::new(),
                Err(e) => return vec![(String::new(), e)],
            };
            let names = names.split_inclusive(|b| *b == 0).filter_map(|name| CStr::from_bytes_with_nul(name).ok());
            let names = names.filter(|name| match name.to_bytes() {
                name if only_mark => name == b"security.selinux",
                name => !name.starts_with(b"system.") && name != b"security.evm",
            });
            names
                .filter_map(|name| {
                    let done = self.attribute(name).and_then(|value| copy.set_attribute(name, &value));
                    done.err().map(|e| (name.to_string_lossy().into_owned(), e))
                })
                .collect()
        }
    }

    /// Reads what the system writes into the room given to it, in more room where that was too little. @param ask: asks the system, for the length it answers with.
    fn read(ask: impl Fn(&mut [u8]) -> io::Result<isize>) -> io::Result<Vec<u8>> {
        let mut room = vec![0; 1024];
        loop {
            if let Ok(length) = usize::try_from(ask(&mut room)?) {
                room.truncate(length);
                return Ok(room);
            }
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::ERANGE) {
                return Err(e);
            }
            room.resize(room.len() * 8, 0);
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_TYPE_CHAR, FILE_TYPE_DISK, FILE_WRITE_ATTRIBUTES, GetFileType,
    };

    use super::{At, Kind, Meta};
    use crate::builtin_io::{move_over, names_folder, remove_folder, unix_error};

    impl From<&crate::ls::Stat> for Meta {
        /// @param stat: what the system says.
        fn from(stat: &crate::ls::Stat) -> Self {
            Self {
                kind: match stat {
                    stat if stat.is_symlink => Kind::Link,
                    stat if stat.is_dir => Kind::Folder,
                    _ => Kind::File,
                },
                id: (stat.dev, stat.ino),
                links: stat.nlink,
                mode: stat.mode_bits(false),
                owner: (0, 0),
                size: stat.size,
                has_holes: false,
                accessed: stat.atime.unwrap_or(UNIX_EPOCH),
                modified: stat.mtime.unwrap_or(UNIX_EPOCH),
            }
        }
    }

    /// @param path: a file. @param follows: whether a link stands for what it leads to; with a `/` at its end it does, and has to be a folder.
    pub(in crate::copy) fn look(path: &Path, follows: bool) -> io::Result<Meta> {
        let is_named_folder = names_folder(path);
        let stat = crate::ls::win::stat(path, follows || is_named_folder, false).map_err(|e| unix_error(path, e))?;
        if is_named_folder && !stat.is_dir { Err(io::ErrorKind::NotADirectory.into()) } else { Ok(Meta::from(&stat)) }
    }

    /// What is known of an open file; of a pipe or a device Windows knows nothing, but that there is one null device. @param file: the file.
    pub(in crate::copy) fn look_at(file: &File) -> io::Result<Meta> {
        // SAFETY: only asks for the kind of an open handle.
        match unsafe { GetFileType(file.as_raw_handle()) } {
            FILE_TYPE_DISK => {}
            FILE_TYPE_CHAR => return Ok(Meta { id: (u64::MAX, 0), ..Meta::of_stream() }),
            _ => return Ok(Meta::of_stream()),
        }
        let meta = file.metadata()?;
        Ok(Meta {
            kind: if meta.is_dir() { Kind::Folder } else { Kind::File },
            mode: if meta.permissions().readonly() { 0o100_444 } else { 0o100_644 },
            size: meta.len(),
            accessed: meta.accessed().unwrap_or(UNIX_EPOCH),
            modified: meta.modified().unwrap_or(UNIX_EPOCH),
            ..Meta::of_stream()
        })
    }

    /// What is in a folder. @param path: the folder.
    pub(in crate::copy) fn names(path: &Path) -> io::Result<Vec<OsString>> {
        path.read_dir()?.map(|entry| entry.map(|entry| entry.file_name())).collect()
    }

    /// The bits that new files do not get, had Windows any.
    pub(in crate::copy) fn umask() -> u32 {
        0o022
    }

    /// Whether this process may do everything, which it is asked where owners matter: there are none.
    pub(in crate::copy) fn is_admin() -> bool {
        true
    }

    /// Opens a file to read it. @param path: the file. @param _follows: unused, for what is opened is looked at first.
    pub(in crate::copy) fn open_input(path: &Path, _follows: bool) -> io::Result<File> {
        File::open(path)
    }

    /// Opens a file to write to it. @param options: what is to be done with one that is there; @param path: the file; @param _mode: unused, for there are no modes.
    pub(in crate::copy) fn open_output(options: &mut OpenOptions, path: &Path, _mode: u32) -> io::Result<File> {
        for_file(path)?;
        options.write(true).open(path).map_err(|e| unix_error(path, e))
    }

    /// Fails for a name with a `/` at its end, which no file can get. @param path: the name.
    pub(in crate::copy) fn for_file(path: &Path) -> io::Result<()> {
        if names_folder(path) { Err(io::ErrorKind::NotADirectory.into()) } else { Ok(()) }
    }

    /// Makes a folder; gives what it is then. @param path: where; @param _mode: unused.
    pub(in crate::copy) fn make_folder(path: &Path, _mode: u32) -> io::Result<Meta> {
        std::fs::create_dir(path).map_err(|e| unix_error(path, e))?;
        look(path, false)
    }

    /// There is nothing of the kind to copy. @param _path: unused; @param _like: unused; @param _mode: unused.
    pub(in crate::copy) fn make_special(_path: &Path, _like: &Meta, _mode: u32) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Whether what is there is not read-only. @param _path: unused; @param meta: what it is.
    pub(in crate::copy) fn is_writable(_path: &Path, meta: &Meta) -> bool {
        meta.kind != Kind::File || meta.mode & 0o200 != 0
    }

    /// Closes a file, of which Windows tells nothing. @param file: the file.
    pub(in crate::copy) fn close(file: File) -> io::Result<()> {
        drop(file);
        Ok(())
    }

    /// Gives a file another name if nothing has that yet; `foo` may become `Foo`. @param from: its name; @param to: the new one.
    pub(in crate::copy) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
        let is_same = crate::builtin_io::same_name(from, to) && from.file_name() != to.file_name();
        if !is_same && to.symlink_metadata().is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        if !from.symlink_metadata().inspect_err(|e| crate::probe!("PROBE look {from:?} raw {:?}", e.raw_os_error()))?.is_dir() {
            for_file(from).and_then(|()| for_file(to))?;
        }
        crate::busy::rename(from, to).map_err(|e| renamed(from, to, e))
    }

    /// Gives a file the name of another, which is gone then; a folder takes the place of an empty one. @param from: the file; @param to: the other.
    pub(in crate::copy) fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
        if to.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            remove_folder(to)?;
        }
        move_over(from, to).map_err(|e| renamed(from, to, e))
    }

    /// Why a file could not get another name, as Unix has it: Windows says that a folder is in use where it was to go into itself. @param from: the file; @param to: the new name; @param e: the error.
    fn renamed(from: &Path, to: &Path, e: io::Error) -> io::Error {
        let above = to.parent().and_then(|above| above.canonicalize().ok());
        crate::probe!("PROBE renamed {from:?} {to:?} raw {:?} real {:?} above {above:?}", e.raw_os_error(), from.canonicalize());
        if from.canonicalize().is_ok_and(|from| above.is_some_and(|above| above.starts_with(from))) {
            return io::ErrorKind::InvalidInput.into();
        }
        unix_error(to, unix_error(from, e))
    }

    /// Lets two files change their names, by a third one. @param from: one; @param to: the other.
    pub(in crate::copy) fn exchange(from: &Path, to: &Path) -> io::Result<()> {
        to.symlink_metadata()?;
        let aside = from.with_file_name(format!(".mv{}", std::process::id()));
        rename_new(from, &aside)?;
        let done = rename_new(to, from).and_then(|()| {
            rename_new(&aside, to).inspect_err(|_| {
                let _ = crate::busy::rename(from, to);
            })
        });
        done.inspect_err(|_| {
            let _ = crate::busy::rename(&aside, from);
        })
    }

    impl At<'_> {
        /// Sets both times. @param accessed: when it was read; @param modified: when it was written.
        pub(in crate::copy) fn set_times(self, accessed: SystemTime, modified: SystemTime) -> io::Result<()> {
            let times = std::fs::FileTimes::new().set_accessed(accessed).set_modified(modified);
            match self {
                At::Open(file) => file.set_times(times),
                At::Named(path) => {
                    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
                    File::options().access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(flags).open(path)?.set_times(times)
                }
            }
        }

        /// There are no such owners. @param _owner: unused.
        pub(in crate::copy) fn set_owner(self, _owner: (Option<u32>, u32)) -> io::Result<()> {
            Ok(())
        }

        /// There are no such lists. @param _copy: unused; @param _is_new: unused; @param _is_folder: unused.
        pub(in crate::copy) fn copy_lists(self, _copy: At<'_>, _is_new: bool, _is_folder: bool) -> io::Result<()> {
            Ok(())
        }

        /// There are no such attributes. @param _copy: unused; @param _only_mark: unused.
        pub(in crate::copy) fn copy_attributes(self, _copy: At<'_>, _only_mark: bool) -> Vec<(String, io::Error)> {
            Vec::new()
        }

        /// Makes a file read-only, or not, as the mode has it; a folder is left alone, for there it means nothing. @param mode: the mode.
        pub(in crate::copy) fn set_mode(self, mode: u32) -> io::Result<()> {
            let meta = match self {
                At::Open(file) => file.metadata()?,
                At::Named(path) => path.metadata()?,
            };
            let mut rights = meta.permissions();
            if meta.is_dir() || rights.readonly() == (mode & 0o200 == 0) {
                return Ok(());
            }
            rights.set_readonly(mode & 0o200 == 0);
            match self {
                At::Open(file) => file.set_permissions(rights),
                At::Named(path) => std::fs::set_permissions(path, rights),
            }
        }
    }
}
