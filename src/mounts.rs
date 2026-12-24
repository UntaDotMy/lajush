//! The file systems that are mounted, for `df` and `find -fstype`: the table of the kernel on Linux, the volumes and drives on Windows.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

/// A place where a file system can be reached.
#[derive(Clone, Debug, Default)]
pub(crate) struct Mount {
    /// What is mounted: a device, or a name that says nothing of one.
    pub(crate) device: String,
    /// The folder it is mounted on.
    pub(crate) dir: String,
    /// The folder of the file system that is seen there.
    pub(crate) root: String,
    pub(crate) kind: String,
    /// What tells it from other file systems; all its files have it.
    pub(crate) id: u64,
    /// Whether it holds no files that take room, as `/proc`.
    pub(crate) is_dummy: bool,
    pub(crate) is_remote: bool,
}

/// How much of a file system is in use. What a file system does not tell is missing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    /// The bytes of a block.
    pub(crate) block: u64,
    pub(crate) blocks: Option<u64>,
    pub(crate) free: Option<u64>,
    /// The free blocks a user may take; fewer than none where what is kept for the system is in use.
    pub(crate) available: Option<i128>,
    pub(crate) files: Option<u64>,
    pub(crate) free_files: Option<u64>,
}

/// The types of the file systems that files are on; each is asked for once.
#[derive(Default)]
pub(crate) struct Kinds {
    /// By what tells a file system from others: its number on Linux, its root on Windows.
    known: HashMap<(u64, PathBuf), String>,
    /// What is mounted, once that was asked for.
    #[cfg(unix)]
    table: Option<Vec<Mount>>,
}

impl Kinds {
    /// The type of the file system that a file is on. The last one mounted with its number counts; some systems number parts of a file system on their own, whose files say more by where they are. @param id: the number of its file system; @param path: tells where the file is.
    #[cfg(unix)]
    pub(crate) fn of<'p>(&mut self, id: u64, path: impl FnOnce() -> Cow<'p, Path>) -> &str {
        let table = self.table.get_or_insert_with(|| mounts().unwrap_or_default());
        self.known.entry((id, PathBuf::new())).or_insert_with(|| {
            let numbered = table.iter().rfind(|mount| mount.id == id);
            let whole = numbered.is_none().then(|| path().canonicalize().ok()).flatten();
            let above =
                whole.and_then(|whole| table.iter().filter(|mount| whole.starts_with(&mount.dir)).max_by_key(|mount| mount.dir.len()));
            numbered.or(above).map_or_else(|| "unknown".to_owned(), |mount| mount.kind.clone())
        })
    }

    /// The type of the volume that a file is on, in small letters. @param _id: not needed; @param path: tells where the file is.
    #[cfg(windows)]
    pub(crate) fn of<'p>(&mut self, _id: u64, path: impl FnOnce() -> Cow<'p, Path>) -> &str {
        let root = windows::root_of(&path()).unwrap_or_default();
        self.known.entry((0, root)).or_insert_with_key(|(_, root)| windows::kind(root).unwrap_or_else(|| "unknown".to_owned()))
    }
}

#[cfg(unix)]
mod linux {
    use std::ffi::{CString, OsStr};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    use brush_core::rawbytes;

    use super::{Mount, Path, Usage, io};

    /// File systems without files of their own, as gnulib counts them, and the two that Ubuntu's `df` leaves out as well: `devtmpfs` is always empty, and a `squashfs`, as every snap is one, always full.
    const DUMMIES: [&str; 15] = [
        "autofs",
        "proc",
        "subfs",
        "debugfs",
        "devpts",
        "fusectl",
        "fuse.portal",
        "mqueue",
        "rpc_pipefs",
        "sysfs",
        "devfs",
        "kernfs",
        "none",
        "devtmpfs",
        "squashfs",
    ];

    /// File systems of another machine, as gnulib counts them.
    const REMOTE: [&str; 30] = [
        "acfs",
        "afs",
        "autofs",
        "auristorfs",
        "cachefs",
        "ceph",
        "cifs",
        "coda",
        "fhgfs",
        "gfs",
        "gfs2",
        "gpfs",
        "ibrix",
        "lustre",
        "ncpfs",
        "netfs",
        "nfs",
        "nfs3",
        "nfs4",
        "ocfs2",
        "panfs",
        "smb",
        "smb2",
        "smb3",
        "smbfs",
        "snfs",
        "stnfs",
        "userlandfs",
        "vxfs",
        "websearchfs",
    ];

    /// The file systems that are mounted, in the order they were.
    pub(crate) fn mounts() -> io::Result<Vec<Mount>> {
        let table = std::fs::read("/proc/self/mountinfo")?;
        Ok(table.split(|&byte| byte == b'\n').filter_map(mount).collect())
    }

    /// Reads a line of the kernel's table; one that is no such line is left out. @param line: the line.
    pub(super) fn mount(line: &[u8]) -> Option<Mount> {
        let mut fields = line.split(|&byte| byte == b' ');
        let device = fields.nth(2)?;
        let mut numbers = device.split(|&byte| byte == b':').map(|number| std::str::from_utf8(number).ok()?.parse::<u32>().ok());
        let (major, minor) = (numbers.next()??, numbers.next()??);
        let (root, dir) = (plain(fields.next()?), plain(fields.next()?));
        let mut fields = fields.skip_while(|field| *field != b"-").skip(1);
        let (kind, device) = (plain(fields.next()?), plain(fields.next()?));
        let is_remote = device.contains(':') || device == "-hosts" || REMOTE.contains(&&kind[..]);
        Some(Mount { id: libc::makedev(major, minor), is_dummy: DUMMIES.contains(&&kind[..]), is_remote, device, dir, root, kind })
    }

    /// A field without the escapes the kernel writes for blanks (`\040`). @param field: the field.
    fn plain(field: &[u8]) -> String {
        let mut bytes = Vec::with_capacity(field.len());
        let mut rest = field;
        while let Some((&first, after)) = rest.split_first() {
            // @param byte: a digit; @param shift: where it stands.
            let digit = |byte: u8, shift: u32| u32::from(byte - b'0') << shift;
            let (byte, after) = match after {
                [a @ b'0'..=b'3', b @ b'0'..=b'7', c @ b'0'..=b'7', after @ ..] if first == b'\\' => {
                    (u8::try_from(digit(*a, 6) | digit(*b, 3) | digit(*c, 0)).unwrap_or(first), after)
                }
                _ => (first, after),
            };
            bytes.push(byte);
            rest = after;
        }
        rawbytes::os_text(OsStr::from_bytes(&bytes)).into_owned()
    }

    /// How much of the file system that holds a file is in use. @param path: the file.
    pub(crate) fn usage(path: &Path) -> io::Result<Usage> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        let mut told = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: `path` ends in a NUL, and `told` has room for the answer.
        if unsafe { libc::statvfs(path.as_ptr(), told.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call filled it in.
        let told = unsafe { told.assume_init() };
        // @param number: what the system says, all ones or nearly for what it does not know.
        let known = |number: u64| (number < u64::MAX - 1).then_some(number);
        Ok(Usage {
            block: if told.f_frsize == 0 { told.f_bsize } else { told.f_frsize },
            blocks: known(told.f_blocks),
            free: known(told.f_bfree),
            available: known(told.f_bavail).map(|blocks| i128::from(blocks.cast_signed())),
            files: known(told.f_files),
            free_files: known(told.f_ffree),
        })
    }

    /// What tells the file system that a file is on. @param path: the file; links are followed.
    pub(crate) fn id_of(path: &Path) -> io::Result<u64> {
        path.metadata().map(|meta| meta.dev())
    }
}

#[cfg(unix)]
pub(crate) use linux::{id_of, mounts, usage};

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::hash::BuildHasher;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    use brush_core::rawbytes;
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
        GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, GetVolumePathNamesForVolumeNameW,
    };

    use super::{Mount, Path, Usage, io};
    use crate::builtin_io::wide;

    /// What `GetDriveTypeW` says of a drive on another machine.
    const DRIVE_REMOTE: u32 = 4;

    /// The text up to the first NUL. @param text: what a function of Windows wrote.
    fn up_to_nul(text: &[u16]) -> OsString {
        OsString::from_wide(text.split(|&unit| unit == 0).next().unwrap_or_default())
    }

    /// The root of the volume that holds a path. @param path: the path.
    pub(super) fn root_of(path: &Path) -> io::Result<PathBuf> {
        let path = wide(path);
        let mut root = vec![0; path.len().max(261)];
        // SAFETY: `path` ends in a NUL; `root` is writable for its length.
        let ok = unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), u32::try_from(root.len()).unwrap_or(u32::MAX)) };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(up_to_nul(&root).into()) }
    }

    /// A path as lajush shows it: `C:/dir`, and the root of a drive as `C:/`. @param path: the path, with a `\` at its end.
    fn shown(path: &Path) -> String {
        let text = rawbytes::path_text(path);
        let text = text
            .strip_prefix(r"\\?\UNC")
            .map(|rest| format!(r"\{rest}"))
            .unwrap_or_else(|| text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned());
        let text = text.replace('\\', "/");
        let bare = text.trim_end_matches('/');
        if bare.ends_with(':') { format!("{bare}/") } else { bare.to_owned() }
    }

    /// What Windows calls a volume (`\\?\Volume{…}\`), or nothing for a drive that is none, as one on another machine. @param root: the root of the volume.
    fn volume(root: &Path) -> Option<OsString> {
        let root = wide(root);
        let mut name = [0; 64];
        // SAFETY: `root` ends in a NUL; `name` is writable for its length.
        let ok = unsafe { GetVolumeNameForVolumeMountPointW(root.as_ptr(), name.as_mut_ptr(), name.len() as u32) };
        (ok != 0).then(|| up_to_nul(&name))
    }

    /// The name of the kind of a file system, in small letters. @param root: the root of the volume.
    pub(super) fn kind(root: &Path) -> Option<String> {
        let root = wide(root);
        let mut name = [0; 64];
        let none = std::ptr::null_mut();
        // SAFETY: `root` ends in a NUL; the null pointers stand for answers nobody asks for; `name` is writable for its length.
        let ok = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                none,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                name.as_mut_ptr(),
                name.len() as u32,
            )
        };
        (ok != 0).then(|| up_to_nul(&name).to_string_lossy().to_lowercase())
    }

    /// The file system whose root a folder is. @param root: the folder.
    fn mount(root: &Path) -> Mount {
        // SAFETY: the text ends in a NUL.
        let is_remote =
            root.as_os_str().as_encoded_bytes().starts_with(b"\\\\") || unsafe { GetDriveTypeW(wide(root).as_ptr()) } == DRIVE_REMOTE;
        let volume = volume(root);
        let dir = shown(root);
        let device = match &volume {
            Some(volume) if !dir.ends_with(":/") => volume.to_string_lossy().trim_end_matches('\\').replace('\\', "/"),
            _ => dir.trim_end_matches('/').to_owned(),
        };
        let id = foldhash::fast::FixedState::default().hash_one(volume.unwrap_or_else(|| dir.to_lowercase().into()));
        Mount { device, dir, root: "/".to_owned(), kind: kind(root).unwrap_or_else(|| "-".to_owned()), id, is_dummy: false, is_remote }
    }

    /// The folders a volume can be reached by. @param volume: its name, with a NUL at its end.
    fn folders(volume: &[u16]) -> Vec<PathBuf> {
        let mut names = vec![0; 1024];
        loop {
            let mut needed = 0;
            // SAFETY: `volume` ends in a NUL; `names` is writable for its length.
            let ok = unsafe { GetVolumePathNamesForVolumeNameW(volume.as_ptr(), names.as_mut_ptr(), names.len() as u32, &raw mut needed) };
            if ok != 0 {
                return names
                    .split(|&unit| unit == 0)
                    .take_while(|name| !name.is_empty())
                    .map(|name| OsString::from_wide(name).into())
                    .collect();
            }
            if io::Error::last_os_error().raw_os_error() != Some(ERROR_MORE_DATA.cast_signed()) || needed as usize <= names.len() {
                return Vec::new();
            }
            names.resize(needed as usize, 0);
        }
    }

    /// The drives, and the folders that volumes are mounted on, by their names.
    pub(crate) fn mounts() -> io::Result<Vec<Mount>> {
        // SAFETY: the call takes nothing.
        let drives = unsafe { GetLogicalDrives() };
        if drives == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut roots: Vec<PathBuf> = (b'A'..=b'Z')
            .filter(|letter| drives >> (letter - b'A') & 1 == 1)
            .map(|letter| format!("{}:\\", char::from(letter)).into())
            .collect();
        let mut name = [0; 64];
        // SAFETY: `name` is writable for its length.
        let search = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
        if search != INVALID_HANDLE_VALUE {
            loop {
                roots.extend(folders(&name).into_iter().filter(|folder| folder.as_os_str().len() > 3));
                // SAFETY: `search` is open, and `name` is writable for its length.
                if unsafe { FindNextVolumeW(search, name.as_mut_ptr(), name.len() as u32) } == 0 {
                    break;
                }
            }
            // SAFETY: `search` is open, and not used after this.
            unsafe { FindVolumeClose(search) };
        }
        roots.sort();
        Ok(roots.iter().map(|root| mount(root)).collect())
    }

    /// How much of the file system that holds a file is in use. @param path: the file.
    pub(crate) fn usage(path: &Path) -> io::Result<Usage> {
        let root = wide(&root_of(path)?);
        let (mut available, mut all, mut free) = (0, 0, 0);
        // SAFETY: `root` ends in a NUL; the three numbers are writable.
        if unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &raw mut available, &raw mut all, &raw mut free) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Usage { block: 1, blocks: Some(all), free: Some(free), available: Some(available.into()), files: None, free_files: None })
    }

    /// The file system that holds a file. @param path: the file.
    pub(crate) fn holding(path: &Path) -> io::Result<Mount> {
        root_of(path).map(|root| mount(&root))
    }
}

#[cfg(windows)]
pub(crate) use windows::{holding, mounts, usage};

#[cfg(all(test, unix))]
mod tests {
    use super::linux::mount;

    #[test]
    fn a_line_of_the_kernels_table_is_read() {
        let line = br"36 35 98:7 /mnt1 /mnt\040two\134x rw,noatime master:1 shared:2 - ext3 /dev/ro\011ot rw,errors=continue";
        let read = mount(line).unwrap();
        assert_eq!((&read.root[..], &read.dir[..], &read.kind[..]), ("/mnt1", r"/mnt two\x", "ext3"));
        assert_eq!((&read.device[..], read.id), ("/dev/ro\tot", libc::makedev(98, 7)));
        assert!(!read.is_dummy && !read.is_remote);
        assert!(mount(b"22 28 0:21 / /proc rw - proc proc rw").unwrap().is_dummy);
        assert!(mount(b"22 28 0:21 / /net rw - fuse.sshfs me@host:/dir rw").unwrap().is_remote);
        for line in ["", "22 28 0:21 / /proc rw", "22 28 021 / /proc rw - proc proc rw"] {
            assert!(mount(line.as_bytes()).is_none(), "{line}");
        }
    }
}
