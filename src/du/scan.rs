//! What is in a folder, for `du`: helpers look at the folders that come next while one thread counts, in order.

use std::io;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};

use foldhash::HashSet;

use super::exclude::Excludes;
use crate::stop::Here;
use crate::tool::Io;

#[cfg(unix)]
pub(super) use linux::{Place, look};
#[cfg(windows)]
pub(super) use windows::{Place, look};

/// How many entries may lie ready before the helpers wait for them to be counted.
const MOST_AHEAD: usize = 1 << 18;

/// A file's number, and that of its file system.
pub(super) type Id = (u64, u64);

/// A moment, in seconds and nanoseconds since 1970.
pub(super) type Moment = (i64, u32);

/// What files come to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Sum {
    pub(super) size: u64,
    pub(super) files: u64,
    pub(super) latest: Moment,
}

impl Default for Sum {
    /// Of no files.
    fn default() -> Self {
        Self { size: 0, files: 0, latest: (i64::MIN, 0) }
    }
}

impl Sum {
    /// @param other: what comes in addition.
    pub(super) fn add(&mut self, other: Self) {
        self.size = self.size.saturating_add(other.size);
        self.files += other.files;
        self.latest = self.latest.max(other.latest);
    }
}

/// What is known of a file.
#[derive(Clone, Copy, Debug)]
pub(super) struct Meta {
    pub(super) id: Id,
    pub(super) is_folder: bool,
    /// Whether it may have another name.
    pub(super) has_names: bool,
    pub(super) sum: Sum,
}

/// The time that is shown.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Clock {
    Modified,
    Accessed,
    Changed,
}

/// What is asked of a file.
#[derive(Clone, Copy)]
pub(super) struct Ask {
    /// Its length, and not the room it takes.
    pub(super) is_apparent: bool,
    pub(super) clock: Clock,
    /// Whether links are taken for what they lead to.
    pub(super) follows: bool,
}

impl Ask {
    /// Where an operand is: `/dev/stdin` is the link of that name, or what it leads to. @param io: the command's streams; @param name: the operand.
    pub(super) fn place(self, io: &Io, name: &str) -> PathBuf {
        if self.follows { io.followed(name) } else { io.path(name) }
    }
}

/// How to look at folders.
pub(super) struct Plan {
    pub(super) ask: Ask,
    /// Whether a file counts once for each of its names.
    pub(super) counts_names: bool,
    /// Whether folders of other file systems are left out.
    pub(super) is_one_system: bool,
    /// Down to which level files are shown.
    pub(super) shows_files: Option<usize>,
    pub(super) excludes: Excludes,
    /// The files among the operands, which may come up in a folder as well.
    pub(super) operands: HashSet<Id>,
}

impl Plan {
    /// Whether a file could be counted twice. @param meta: the file.
    fn may_come_again(&self, meta: &Meta) -> bool {
        !self.counts_names && (meta.has_names || self.ask.follows || self.operands.contains(&meta.id))
    }
}

/// Something in a folder that is not only counted.
pub(super) struct Entry {
    /// Where its name stands among those of the folder, if it may be shown.
    pub(super) name: Range<usize>,
    pub(super) what: What,
}

/// What it is.
pub(super) enum What {
    Folder(Arc<Folder>),
    /// A file, and its number if it may come up again.
    File(Sum, Option<Id>),
    /// Nothing is known of it.
    Fault(io::Error),
}

/// A name in a folder. @param folder: the folder, as it is shown; @param name: the name.
pub(super) fn below(folder: &str, name: &str) -> String {
    [folder, if folder.ends_with('/') { "" } else { "/" }, name].concat()
}

/// What is in a folder.
#[derive(Default)]
pub(super) struct Listing {
    /// What the files that are only counted come to.
    pub(super) rest: Sum,
    pub(super) entries: Vec<Entry>,
    pub(super) names: String,
    /// Why the folder cannot be read.
    pub(super) fault: Option<io::Error>,
}

impl Listing {
    /// A folder that cannot be read. @param fault: why.
    #[cfg(unix)]
    fn failed(fault: io::Error) -> Self {
        Self { fault: Some(fault), ..Self::default() }
    }

    /// Takes in what is found; a name is noted only where it may be shown. @param plan: how to look; @param folder: the folder; @param name: gives the entry's name; @param found: what it is; @param place: gives where a folder is.
    fn take(
        &mut self,
        plan: &Plan,
        folder: &Folder,
        name: impl FnOnce() -> String,
        found: io::Result<Meta>,
        place: impl FnOnce() -> Place,
    ) {
        let level = folder.level + 1;
        let is_shown = plan.shows_files.is_some_and(|most| level <= most);
        let mut text = String::new();
        let what = match found {
            Err(e) => {
                text = name();
                What::Fault(e)
            }
            Ok(meta) if plan.is_one_system && meta.id.0 != folder.system => return,
            Ok(meta) if meta.is_folder => {
                text = name();
                let shown = if plan.excludes.is_empty() { String::new() } else { below(&folder.shown, &text) };
                What::Folder(Arc::new(Folder { level, ..Folder::new(place(), &meta, shown, folder.system) }))
            }
            Ok(meta) => {
                let id = plan.may_come_again(&meta).then_some(meta.id);
                if id.is_none() && !is_shown {
                    return self.rest.add(meta.sum);
                }
                if is_shown {
                    text = name();
                }
                What::File(meta.sum, id)
            }
        };
        let start = self.names.len();
        self.names.push_str(&text);
        self.entries.push(Entry { name: start..self.names.len(), what });
    }
}

/// A folder that is to be counted.
pub(super) struct Folder {
    place: Place,
    pub(super) id: Id,
    pub(super) own: Sum,
    /// How far below the operand it is.
    pub(super) level: usize,
    /// The file system of the operand.
    system: u64,
    /// As it is shown, if that matters for what is left out.
    shown: String,
    /// Whether somebody looks at it.
    is_taken: AtomicBool,
    /// What a helper found in it.
    listing: Mutex<Option<Listing>>,
    is_listed: Condvar,
}

impl Folder {
    /// An operand. @param place: where it is; @param meta: what is known of it; @param shown: how it is shown; @param system: the file system to stay on.
    pub(super) fn new(place: Place, meta: &Meta, shown: String, system: u64) -> Self {
        let (is_taken, listing, is_listed) = (AtomicBool::new(false), Mutex::new(None), Condvar::new());
        Self { place, id: meta.id, own: meta.sum, level: 0, system, shown, is_taken, listing, is_listed }
    }

    /// Whether whoever asks is the first to, and so is to look.
    fn is_free(&self) -> bool {
        !self.is_taken.swap(true, Ordering::Relaxed)
    }
}

/// What a helper owes to the one who counts, who gets it in any case.
struct Owed<'a>(&'a Folder, Listing);

impl Drop for Owed<'_> {
    fn drop(&mut self) {
        *held(&self.0.listing) = Some(std::mem::take(&mut self.1));
        self.0.is_listed.notify_one();
    }
}

/// @param lock: a lock; what it guards is right even if a holder of it failed.
fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The folders that wait to be looked at, the next on top.
#[derive(Default)]
struct Waiting {
    folders: Vec<Weak<Folder>>,
    is_over: bool,
}

/// What the threads share.
pub(super) struct Desk<'a> {
    plan: &'a Plan,
    waiting: Mutex<Waiting>,
    news: Condvar,
    /// How many entries were found and not counted yet.
    ahead: AtomicUsize,
}

impl<'a> Desk<'a> {
    /// @param plan: how to look.
    pub(super) fn new(plan: &'a Plan) -> Self {
        Self { plan, waiting: Mutex::default(), news: Condvar::new(), ahead: AtomicUsize::new(0) }
    }

    /// Looks at a folder. What is in it is to be looked at next. @param folder: the folder; @param here: what the thread does.
    fn look_at(&self, folder: &Folder, here: &Here) -> Listing {
        let listing = folder.place.list(self.plan, folder, here);
        self.ahead.fetch_add(listing.entries.len(), Ordering::Relaxed);
        // @param entry: what may be a folder.
        let folder_of = |entry: &Entry| match &entry.what {
            What::Folder(folder) if folder.place.is_near() => Some(Arc::downgrade(folder)),
            _ => None,
        };
        let below: Vec<_> = listing.entries.iter().rev().filter_map(folder_of).collect();
        if !below.is_empty() {
            let is_one = below.len() == 1;
            held(&self.waiting).folders.extend(below);
            if is_one { self.news.notify_one() } else { self.news.notify_all() }
        }
        listing
    }

    /// What is in a folder, as soon as it is known. @param folder: the folder; @param here: what the thread does.
    pub(super) fn listing(&self, folder: &Folder, here: &Here) -> Listing {
        if folder.is_free() {
            return self.look_at(folder, here);
        }
        let mut listing = held(&folder.listing);
        loop {
            if let Some(listing) = listing.take() {
                return listing;
            }
            listing = folder.is_listed.wait(listing).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Lets the helpers go on once a folder was counted. @param entries: how many were in it.
    pub(super) fn is_counted(&self, entries: usize) {
        let before = self.ahead.fetch_sub(entries, Ordering::Relaxed);
        if before > MOST_AHEAD && before - entries <= MOST_AHEAD {
            drop(held(&self.waiting));
            self.news.notify_all();
        }
    }

    /// Whether any folder waits.
    pub(super) fn has_work(&self) -> bool {
        !held(&self.waiting).folders.is_empty()
    }

    /// Looks at folders ahead of the one who counts, until that is over. @param here: what the thread does.
    pub(super) fn help(&self, here: &Here) {
        while let Some(folder) = self.next(here) {
            let mut owed = Owed(&folder, Listing::default());
            owed.1 = self.look_at(&folder, here);
        }
    }

    /// The next folder nobody looks at yet, or nothing if it is over. @param here: what the thread does.
    fn next(&self, here: &Here) -> Option<Arc<Folder>> {
        let mut waiting = held(&self.waiting);
        while !waiting.is_over && !here.is_told() {
            let next = if self.ahead.load(Ordering::Relaxed) > MOST_AHEAD { None } else { waiting.folders.pop() };
            match next.map(|folder| folder.upgrade()) {
                Some(Some(folder)) if folder.is_free() => return Some(folder),
                Some(_) => {}
                None => waiting = self.news.wait(waiting).unwrap_or_else(PoisonError::into_inner),
            }
        }
        None
    }
}

/// Sends the helpers home once the counting is over, however it ends.
pub(super) struct Closing<'a>(pub(super) &'a Desk<'a>);

impl Drop for Closing<'_> {
    fn drop(&mut self) {
        held(&self.0.waiting).is_over = true;
        self.0.news.notify_all();
    }
}

#[cfg(unix)]
mod linux {
    use std::ffi::{CStr, CString, OsStr};
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;
    use std::sync::Arc;

    use brush_core::rawbytes::os_text;

    use super::{Ask, Clock, Folder, Listing, Meta, Plan, Sum};
    use crate::stop::Here;

    /// How long a path may be before the folder it leads to is kept open to go on from: the system takes 4,096 bytes, and goes through every folder of a path each time.
    const LONG: usize = 500;

    /// How many entries of one folder are looked at in the order of their numbers, in which a disk reads them best, and not as they come.
    const MANY: usize = 10_000;

    /// How many of them are put in order at a time.
    const PART: usize = 100_000;

    /// Where a folder is.
    pub(in crate::du) struct Place {
        /// The folder the path starts from, where that is not the root.
        from: Option<Arc<File>>,
        path: CString,
        /// Whether it may be a link to a folder.
        is_followed: bool,
    }

    /// @param path: an absolute path. @param ask: what is asked. @returns what is there, and where to look for more.
    pub(in crate::du) fn look(path: PathBuf, ask: Ask) -> io::Result<(Meta, Place)> {
        let path = CString::new(path.into_os_string().into_vec())?;
        Ok((stat(libc::AT_FDCWD, &path, ask)?, Place { from: None, path, is_followed: ask.follows }))
    }

    /// @param folder: where it is. @param name: its name there. @param ask: what is asked.
    fn stat(folder: i32, name: &CStr, ask: Ask) -> io::Result<Meta> {
        let how = if ask.follows { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
        // SAFETY: a zeroed `stat` is a valid one, and the call only writes to it.
        let (done, stat) = unsafe {
            let mut stat: libc::stat = std::mem::zeroed();
            (libc::fstatat(folder, name.as_ptr(), &raw mut stat, how), stat)
        };
        if done < 0 {
            return Err(io::Error::last_os_error());
        }
        let kind = stat.st_mode & libc::S_IFMT;
        let has_length = matches!(kind, libc::S_IFREG | libc::S_IFLNK);
        let size = match ask.is_apparent {
            true if has_length => stat.st_size,
            true => 0,
            false => stat.st_blocks.saturating_mul(512),
        };
        let latest = match ask.clock {
            Clock::Modified => (stat.st_mtime, stat.st_mtime_nsec),
            Clock::Accessed => (stat.st_atime, stat.st_atime_nsec),
            Clock::Changed => (stat.st_ctime, stat.st_ctime_nsec),
        };
        let is_folder = kind == libc::S_IFDIR;
        Ok(Meta {
            id: (stat.st_dev, stat.st_ino),
            is_folder,
            has_names: !is_folder && stat.st_nlink > 1,
            sum: Sum { size: u64::try_from(size).unwrap_or(0), files: 1, latest: (latest.0, u32::try_from(latest.1).unwrap_or(0)) },
        })
    }

    impl Place {
        /// Whether no folder is kept open for it or for what is in it, so that any number of them may be looked at ahead.
        pub(super) fn is_near(&self) -> bool {
            self.from.is_none() && self.path.as_bytes().len() <= LONG
        }

        /// Opens the folder.
        fn open(&self) -> io::Result<File> {
            let how = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | if self.is_followed { 0 } else { libc::O_NOFOLLOW };
            let from = self.from.as_ref().map_or(libc::AT_FDCWD, |from| from.as_raw_fd());
            // SAFETY: only reads the path.
            let fd = unsafe { libc::openat(from, self.path.as_ptr(), how) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the descriptor is new and nobody else's.
            Ok(unsafe { File::from_raw_fd(fd) })
        }

        /// What is in the folder. @param plan: how to look; @param folder: the folder; @param here: what the thread does.
        pub(super) fn list(&self, plan: &Plan, folder: &Folder, here: &Here) -> Listing {
            let mut listing = Listing::default();
            let (file, names) = match self.open().and_then(|file| Ok((names(&file)?, file))) {
                Ok((names, file)) => (Arc::new(file), names),
                Err(e) => return Listing::failed(e),
            };
            let fd = file.as_raw_fd();
            let kept = (self.path.as_bytes().len() > LONG).then_some(&file);
            for name in names.iter() {
                if here.is_told() {
                    break;
                }
                let text = || os_text(OsStr::from_bytes(name.to_bytes())).into_owned();
                if !plan.excludes.is_empty() && plan.excludes.holds(&super::below(&folder.shown, &text())) {
                    continue;
                }
                let found = match stat(fd, name, plan.ask) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound && !is_link(plan.ask, fd, name) => continue,
                    found => found,
                };
                listing.take(plan, folder, text, found, || self.below(kept, name, plan.ask.follows));
            }
            listing
        }

        /// Where a folder in this one is. @param kept: this folder, if a path to it is too long; @param name: the name of the other; @param is_followed: whether that may be a link.
        fn below(&self, kept: Option<&Arc<File>>, name: &CStr, is_followed: bool) -> Self {
            if kept.is_some() {
                return Self { from: kept.cloned(), path: name.to_owned(), is_followed };
            }
            let mut path = Vec::with_capacity(self.path.as_bytes().len() + name.to_bytes().len() + 2);
            path.extend_from_slice(self.path.as_bytes());
            if !path.ends_with(b"/") {
                path.push(b'/');
            }
            path.extend_from_slice(name.to_bytes());
            Self { from: self.from.clone(), path: CString::new(path).unwrap_or_default(), is_followed }
        }
    }

    /// Whether a name that leads nowhere is a link, and so did not just go. @param ask: how it was looked at; @param folder: where it is; @param name: its name there.
    fn is_link(ask: Ask, folder: i32, name: &CStr) -> bool {
        ask.follows && stat(folder, name, Ask { follows: false, ..ask }).is_ok()
    }

    /// The names in a folder, each with a NUL behind it.
    struct Names {
        all: Vec<u8>,
        /// Where each starts.
        starts: Vec<usize>,
    }

    impl Names {
        /// Each of them.
        fn iter(&self) -> impl Iterator<Item = &CStr> {
            self.starts.iter().filter_map(|&start| CStr::from_bytes_until_nul(&self.all[start..]).ok())
        }
    }

    /// @param folder: an open folder.
    fn names(folder: &File) -> io::Result<Names> {
        /// Where the parts of an entry stand: its number, its length, and its name.
        const PARTS: [usize; 3] = [0, 16, 19];
        let mut room = [0_u64; 4096];
        let (mut all, mut found) = (Vec::new(), Vec::new());
        loop {
            // SAFETY: the system writes at most the size it is told, and the buffer is aligned for its entries.
            let read = unsafe { libc::syscall(libc::SYS_getdents64, folder.as_raw_fd(), room.as_mut_ptr(), size_of_val(&room)) };
            let read = match usize::try_from(read) {
                Ok(0) => break,
                Ok(read) => read,
                Err(_) => return Err(io::Error::last_os_error()),
            };
            // SAFETY: the system wrote this much, and every bit pattern is a byte.
            let mut entries = unsafe { std::slice::from_raw_parts(room.as_ptr().cast::<u8>(), read) };
            while let Some((number, rest)) = entries[PARTS[0]..].split_first_chunk::<8>() {
                let length = usize::from(u16::from_ne_bytes([rest[PARTS[1] - 8], rest[PARTS[1] - 7]]));
                let name = &entries[PARTS[2]..length];
                let name = &name[..name.iter().position(|&byte| byte == 0).map_or(name.len(), |end| end + 1)];
                if !matches!(name, b".\0" | b"..\0") {
                    found.push((u64::from_ne_bytes(*number), all.len()));
                    all.extend_from_slice(name);
                }
                entries = &entries[length..];
            }
        }
        for part in found.chunks_mut(PART) {
            if part.len() > MANY && has_order(folder) {
                part.sort_unstable();
            }
        }
        Ok(Names { all, starts: found.into_iter().map(|(_, start)| start).collect() })
    }

    /// Whether the order of the numbers means anything to the file system a folder is on: not to tmpfs, NFS and CIFS (their numbers, which each C library has in a type of its own). @param folder: an open folder.
    fn has_order(folder: &File) -> bool {
        // SAFETY: a zeroed `statfs` is a valid one, and the call only writes to it.
        let (done, system) = unsafe {
            let mut system: libc::statfs = std::mem::zeroed();
            (libc::fstatfs(folder.as_raw_fd(), &raw mut system), system)
        };
        done < 0 || !matches!(system.f_type, 0x0102_1994 | 0x6969 | 0xFF53_4D42)
    }
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::io;
    use std::mem::offset_of;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    use windows_sys::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_INVALID_LEVEL, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, ERROR_NOT_SUPPORTED,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FULL_DIR_INFO, FILE_ID_BOTH_DIR_INFO, FILE_INFO_BY_HANDLE_CLASS,
        FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_STANDARD_INFO, FileFullDirectoryInfo, FileIdBothDirectoryInfo, FileStandardInfo,
        GetFileInformationByHandleEx,
    };

    use super::{Ask, Clock, Folder, Listing, Meta, Moment, Plan, Sum};
    use crate::clock::since_1970;
    use crate::ls::win::{Handle, open, stat};
    use crate::stop::Here;

    /// Where a folder is.
    pub(in crate::du) struct Place {
        path: PathBuf,
        /// Whether it may be a link to a folder.
        is_followed: bool,
    }

    /// @param path: an absolute path. @param ask: what is asked. @returns what is there, and where to look for more.
    pub(in crate::du) fn look(path: PathBuf, ask: Ask) -> io::Result<(Meta, Place)> {
        let is_followed = ask.follows || crate::builtin_io::names_folder(&path);
        let stat = stat(&path, is_followed, false).map_err(|e| crate::builtin_io::unix_error(&path, e))?;
        let time = match ask.clock {
            Clock::Modified => stat.mtime,
            Clock::Accessed => stat.atime,
            Clock::Changed => stat.ctime,
        };
        let size = match () {
            () if stat.is_dir => 0,
            () if ask.is_apparent => stat.size,
            () => stat.blocks * 512,
        };
        let id = has_id(stat.ino).then_some(stat.ino);
        let sum = Sum { size, files: 1, latest: time.map_or((0, 0), since_1970) };
        Ok((
            Meta { id: (stat.dev, id.unwrap_or(0)), is_folder: stat.is_dir, has_names: id.is_some() && !stat.is_dir, sum },
            Place { path, is_followed },
        ))
    }

    /// Whether a file's number is one: file systems without them give 0, and those with longer ones -1. @param id: the number.
    const fn has_id(id: u64) -> bool {
        id != 0 && id != u64::MAX
    }

    /// The answers the system gives about what is in a folder: the first also gives the files' numbers, and not every file system has it.
    const ANSWERS: [(FILE_INFO_BY_HANDLE_CLASS, Option<usize>, usize); 2] = [
        (FileIdBothDirectoryInfo, Some(offset_of!(FILE_ID_BOTH_DIR_INFO, FileId)), offset_of!(FILE_ID_BOTH_DIR_INFO, FileName)),
        (FileFullDirectoryInfo, None, offset_of!(FILE_FULL_DIR_INFO, FileName)),
    ];

    /// The part of an entry that both answers start with.
    #[derive(Clone, Copy)]
    struct Entry<'a>(&'a [u8]);

    impl Entry<'_> {
        /// A number in it. @param at: where.
        fn long(self, at: usize) -> i64 {
            i64::from_ne_bytes(self.0[at..at + 8].try_into().unwrap_or_default())
        }

        /// A short one. @param at: where.
        fn short(self, at: usize) -> u32 {
            u32::from_ne_bytes(self.0[at..at + 4].try_into().unwrap_or_default())
        }

        /// What it says of a file. @param ask: what is asked; @param system: the file system; @param id: the file's number.
        fn meta(self, ask: Ask, system: u64, id: u64) -> Meta {
            let time = match ask.clock {
                Clock::Modified => offset_of!(FILE_FULL_DIR_INFO, LastWriteTime),
                Clock::Accessed => offset_of!(FILE_FULL_DIR_INFO, LastAccessTime),
                Clock::Changed => offset_of!(FILE_FULL_DIR_INFO, ChangeTime),
            };
            let is_folder = !self.is_link() && self.attributes() & FILE_ATTRIBUTE_DIRECTORY != 0;
            let size = match () {
                () if is_folder => 0,
                () if ask.is_apparent => self.long(offset_of!(FILE_FULL_DIR_INFO, EndOfFile)),
                () if self.is_link() => 0,
                () => self.long(offset_of!(FILE_FULL_DIR_INFO, AllocationSize)),
            };
            let sum = Sum { size: u64::try_from(size).unwrap_or(0), files: 1, latest: moment(self.long(time)) };
            Meta { id: (system, id), is_folder, has_names: !is_folder && has_id(id), sum }
        }

        fn attributes(self) -> u32 {
            self.short(offset_of!(FILE_FULL_DIR_INFO, FileAttributes))
        }

        /// Whether it is a link or a junction: what stands for another name has this bit in its tag, which is where the size of extended attributes is otherwise.
        fn is_link(self) -> bool {
            self.attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 && self.short(offset_of!(FILE_FULL_DIR_INFO, EaSize)) & 0x2000_0000 != 0
        }
    }

    /// @param ticks: tenths of microseconds since 1601.
    fn moment(ticks: i64) -> Moment {
        const TO_UNIX: i64 = 116_444_736_000_000_000;
        const SECOND: i64 = 10_000_000;
        let ticks = ticks - TO_UNIX;
        (ticks.div_euclid(SECOND), u32::try_from(ticks.rem_euclid(SECOND) * 100).unwrap_or(0))
    }

    impl Place {
        /// Whether any number of folders may be looked at ahead: none is kept open.
        pub(super) const fn is_near(&self) -> bool {
            true
        }

        /// What is in the folder, and the room it takes itself, which only an open folder tells. @param plan: how to look; @param folder: the folder; @param here: what the thread does.
        pub(super) fn list(&self, plan: &Plan, folder: &Folder, here: &Here) -> Listing {
            let mut listing = Listing::default();
            let read = open(&self.path, self.is_followed, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES).and_then(|handle| {
                if !plan.ask.is_apparent {
                    listing.rest.size = room(&handle);
                }
                read(&handle, |id, name, entry| {
                    self.take(&mut listing, plan, folder, id, name, entry);
                    !here.is_told()
                })
            });
            listing.fault = read.err();
            listing
        }

        /// Takes in an entry. How long a link is and where it leads is not in the folder: that is asked for. @param listing: what was found so far; @param plan: how to look; @param folder: the folder; @param id: the file's number; @param name: its name; @param entry: what is known of it.
        fn take(&self, listing: &mut Listing, plan: &Plan, folder: &Folder, id: u64, name: OsString, entry: Entry<'_>) {
            let text = name.to_string_lossy();
            if !plan.excludes.is_empty() && plan.excludes.holds(&super::below(&folder.shown, &text)) {
                return;
            }
            let path = self.path.join(&name);
            if entry.is_link() && (plan.ask.follows || plan.ask.is_apparent) {
                let (found, place) = look(path, plan.ask).map_or_else(|e| (Err(e), None), |(meta, place)| (Ok(meta), Some(place)));
                return listing.take(
                    plan,
                    folder,
                    || text.into_owned(),
                    found,
                    || place.unwrap_or(Self { path: PathBuf::new(), is_followed: false }),
                );
            }
            let meta = entry.meta(plan.ask, folder.id.0, id);
            listing.take(plan, folder, || text.into_owned(), Ok(meta), || Self { path, is_followed: false });
        }
    }

    /// The room a folder takes itself. @param folder: an open folder.
    fn room(folder: &Handle) -> u64 {
        // SAFETY: a zeroed `FILE_STANDARD_INFO` is a valid one, and the call only writes to it.
        let info = unsafe {
            let mut info: FILE_STANDARD_INFO = std::mem::zeroed();
            GetFileInformationByHandleEx(folder.0, FileStandardInfo, (&raw mut info).cast(), size_of::<FILE_STANDARD_INFO>() as u32);
            info
        };
        u64::try_from(info.AllocationSize).unwrap_or(0)
    }

    /// Goes through what is in a folder. @param folder: an open folder; @param take: gets the number, the name and the rest of each entry, and says whether to go on.
    fn read(folder: &Handle, mut take: impl FnMut(u64, OsString, Entry<'_>) -> bool) -> io::Result<()> {
        let mut room = vec![0_u64; 8192];
        let mut answers = ANSWERS.into_iter();
        let mut answer = answers.next();
        let mut is_first = true;
        while let Some((class, id_at, name_at)) = answer {
            // SAFETY: the system writes at most the size it is told, and the buffer is aligned for its entries.
            let is_done =
                unsafe { GetFileInformationByHandleEx(folder.0, class, room.as_mut_ptr().cast(), size_of_val(&room[..]) as u32) } == 0;
            if is_done {
                let e = io::Error::last_os_error();
                match e.raw_os_error().map(|code| code as u32) {
                    Some(ERROR_NO_MORE_FILES | ERROR_FILE_NOT_FOUND) => return Ok(()),
                    Some(ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED | ERROR_INVALID_LEVEL) if is_first && id_at.is_some() => {
                        answer = answers.next()
                    }
                    _ => return Err(e),
                }
                continue;
            }
            is_first = false;
            // SAFETY: the buffer is initialised throughout, and every bit pattern is a byte.
            let mut rest = unsafe { std::slice::from_raw_parts(room.as_ptr().cast::<u8>(), size_of_val(&room[..])) };
            loop {
                let entry = Entry(rest);
                let length = entry.short(offset_of!(FILE_FULL_DIR_INFO, FileNameLength)) as usize;
                let name: Vec<u16> = rest[name_at..name_at + length].as_chunks().0.iter().map(|&pair| u16::from_ne_bytes(pair)).collect();
                let id = id_at.map_or(0, |at| entry.long(at) as u64);
                let is_self = matches!(&name[..], [46] | [46, 46]);
                if !is_self && !take(id, OsString::from_wide(&name), entry) {
                    return Ok(());
                }
                match entry.short(offset_of!(FILE_FULL_DIR_INFO, NextEntryOffset)) {
                    0 => break,
                    next => rest = &rest[next as usize..],
                }
            }
        }
        Ok(())
    }
}
