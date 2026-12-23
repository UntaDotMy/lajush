//! What is in a file, on its way to a copy: shared where the file system can do that, handed on inside the system where it cannot, and else read and written; with holes where there is nothing.

use std::fs::File;
use std::io::{self, Read, Write};

use super::{Share, Sparse};
use crate::builtin_io::Failure;
use crate::stop;

/// How much is read at once.
const PIECE: usize = 256 * 1024;

/// How something was done, for `--debug`.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Done {
    #[default]
    Unknown,
    No,
    Yes,
    Unsupported,
}

/// How a file was copied, for `--debug`.
#[derive(Clone, Copy, Default)]
pub(super) struct Told {
    handed_on: Done,
    cloned: Done,
    /// What told where the holes are.
    holes: &'static str,
}

impl Told {
    /// The line `--debug` writes.
    pub(super) fn line(self) -> String {
        // @param done: how it was done.
        let word = |done| match done {
            Done::Unknown => "unknown",
            Done::No => "no",
            Done::Yes => "yes",
            Done::Unsupported => "unsupported",
        };
        let holes = if self.holes.is_empty() { "unknown" } else { self.holes };
        format!("copy offload: {}, reflink: {}, sparse detection: {holes}", word(self.handed_on), word(self.cloned))
    }
}

/// Why a file could not be copied.
pub(super) enum Fault {
    Read(io::Error),
    Write(io::Error),
    /// The system, which was to hand it on, does not say which side it was.
    #[cfg(unix)]
    Both(io::Error),
    /// The copy was to share what is in the file, and cannot.
    Clone(io::Error),
}

impl From<Failure> for Fault {
    /// @param failure: a failed copy.
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Read(e) => Self::Read(e),
            Failure::Write(e) => Self::Write(e),
        }
    }
}

/// Copies files, one after the other.
#[derive(Default)]
pub(super) struct Data {
    room: Vec<u8>,
    /// Two file systems of which it is known that files cannot be shared between them.
    unshared: Option<(u64, u64)>,
    pub(super) told: Told,
}

/// What is to be copied.
pub(super) struct Job<'a> {
    pub(super) from: &'a File,
    pub(super) to: &'a File,
    pub(super) size: u64,
    pub(super) has_holes: bool,
    /// The file systems both are on.
    pub(super) systems: (u64, u64),
    pub(super) share: Share,
    pub(super) sparse: Sparse,
}

impl Data {
    /// Copies a file into an empty one. @param job: the two files.
    pub(super) fn copy(&mut self, job: &Job<'_>) -> Result<(), Fault> {
        self.told = Told { cloned: if job.share == Share::Never { Done::No } else { Done::Unknown }, ..Told::default() };
        if self.is_cloned(job)? {
            return Ok(());
        }
        let is_small = usize::try_from(job.size).is_ok_and(|size| size <= PIECE / 4);
        match job.sparse {
            Sparse::Always => return self.with_holes(job),
            Sparse::Auto if job.has_holes && self.by_extents(job)? => return Ok(()),
            _ => {}
        }
        if job.sparse != Sparse::Never && !is_small && self.hand_on(job, None)? {
            return Ok(());
        }
        self.read_and_write(&mut &*job.from, &mut &*job.to).map_err(Fault::from)
    }

    /// Copies all there is to read. @param from: where it is read; @param to: where it goes.
    pub(super) fn read_and_write(&mut self, from: &mut dyn Read, to: &mut dyn Write) -> Result<(), Failure> {
        self.told.handed_on = Done::No;
        self.told.holes = "no";
        self.room.resize(PIECE, 0);
        loop {
            stop::check();
            let read = read(from, &mut self.room).map_err(Failure::Read)?;
            if read == 0 {
                stop::check();
                return Ok(());
            }
            to.write_all(&self.room[..read]).map_err(Failure::Write)?;
        }
    }

    /// Copies a file, and leaves out every block that holds nothing but zeros. @param job: the two files.
    fn with_holes(&mut self, job: &Job<'_>) -> Result<(), Fault> {
        /// The least a hole can be, on nearly every file system.
        const BLOCK: usize = 4096;
        (self.told.handed_on, self.told.holes) = (Done::No, "zeros");
        self.room.resize(PIECE, 0);
        let mut end = 0;
        loop {
            stop::check();
            let mut held = 0;
            while held < PIECE {
                match read(&mut &*job.from, &mut self.room[held..]).map_err(Fault::Read)? {
                    0 => break,
                    read => held += read,
                }
            }
            if held == 0 {
                return job.to.set_len(end).map_err(Fault::Write);
            }
            let mut start = 0;
            while start < held {
                // @param at: where a block starts.
                let is_hole = |at: usize| self.room[at..held.min(at + BLOCK)].iter().all(|b| *b == 0);
                let mut next = start;
                while next < held && !is_hole(next) {
                    next += BLOCK;
                }
                let next = next.min(held);
                write_at(job.to, &self.room[start..next], end + start as u64).map_err(Fault::Write)?;
                start = next;
                while start < held && is_hole(start) {
                    start += BLOCK;
                }
            }
            end += held as u64;
        }
    }

    /// Makes the copy share what is in the file, if it may and can. @param job: the two files.
    fn is_cloned(&mut self, job: &Job<'_>) -> Result<bool, Fault> {
        let must = job.share == Share::Always;
        if job.share == Share::Never || (!must && (job.size == 0 || self.unshared == Some(job.systems))) {
            return Ok(false);
        }
        match share(job.from, job.to) {
            Ok(()) => {
                self.told = Told { handed_on: Done::Unknown, cloned: Done::Yes, holes: "" };
                Ok(true)
            }
            Err(e) if must => Err(Fault::Clone(e)),
            Err(_) => {
                self.unshared = Some(job.systems);
                self.told.cloned = Done::Unsupported;
                Ok(false)
            }
        }
    }
}

/// One read, again where a signal came in between. @param from: the input; @param room: gets the bytes.
fn read(from: &mut dyn Read, room: &mut [u8]) -> io::Result<usize> {
    loop {
        match from.read(room) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => stop::check(),
            read => return read,
        }
    }
}

/// @param to: a file. @param bytes: what goes into it. @param at: where.
#[cfg(unix)]
fn write_at(to: &File, bytes: &[u8], at: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(to, bytes, at)
}

/// @param to: a file. @param bytes: what goes into it. @param at: where.
#[cfg(windows)]
fn write_at(mut to: &File, bytes: &[u8], at: u64) -> io::Result<()> {
    use std::io::Seek;
    to.seek(io::SeekFrom::Start(at))?;
    to.write_all(bytes)
}

/// Makes a file share all that is in another. @param from: the other; @param to: the file.
#[cfg(unix)]
fn share(from: &File, to: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: two open descriptors.
    match unsafe { libc::ioctl(to.as_raw_fd(), libc::FICLONE as _, from.as_raw_fd()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Only some file systems of Windows can do it, and there the system's own copy of a whole file does. @param _from: unused; @param _to: unused.
#[cfg(windows)]
fn share(_from: &File, _to: &File) -> io::Result<()> {
    Err(io::Error::other("Operation not supported"))
}

#[cfg(unix)]
impl Data {
    /// Lets the system hand on what is in a file, or a part of it; gives whether it did. @param job: the two files; @param part: where the part begins and ends, the same in both.
    fn hand_on(&mut self, job: &Job<'_>, part: Option<(i64, i64)>) -> Result<bool, Fault> {
        use std::os::fd::AsRawFd;
        /// How much at once: little enough that a command told to stop does so.
        const MOST: usize = 64 << 20;
        let (mut from_at, mut to_at) = part.map_or((0, 0), |(start, _)| (start, start));
        let mut is_begun = false;
        loop {
            stop::check();
            let (from, to) = (job.from.as_raw_fd(), job.to.as_raw_fd());
            let left = part.map_or(MOST, |(_, end)| usize::try_from(end - from_at).unwrap_or(0).min(MOST));
            let (from_place, to_place) =
                if part.is_some() { (&raw mut from_at, &raw mut to_at) } else { (std::ptr::null_mut(), std::ptr::null_mut()) };
            // SAFETY: two open descriptors, and two offsets that outlive the call, or none.
            let done = unsafe { libc::copy_file_range(from, from_place, to, to_place, left, 0) };
            match usize::try_from(done) {
                Ok(0) => {
                    self.told.handed_on = if is_begun { Done::Yes } else { self.told.handed_on };
                    self.told.holes = "no";
                    return Ok(is_begun);
                }
                Ok(_) => is_begun = true,
                Err(_) => match io::Error::last_os_error() {
                    e if e.kind() == io::ErrorKind::Interrupted => {}
                    e if is_begun || matches!(e.raw_os_error(), Some(libc::EIO | libc::ENOSPC | libc::EDQUOT | libc::EFBIG)) => {
                        return Err(Fault::Both(e));
                    }
                    _ => {
                        self.told.handed_on = Done::Unsupported;
                        return Ok(false);
                    }
                },
            }
        }
    }

    /// Copies only those parts of a file that hold something; gives whether the file system could tell which. @param job: the two files.
    fn by_extents(&mut self, job: &Job<'_>) -> Result<bool, Fault> {
        use std::os::fd::AsRawFd;
        // @param at: where to look from; @param what: whether for something, or for a hole.
        let seek = |at: i64, what: i32| {
            // SAFETY: an open descriptor.
            let found = unsafe { libc::lseek(job.from.as_raw_fd(), at, what) };
            if found < 0 { Err(io::Error::last_os_error()) } else { Ok(found) }
        };
        let mut end = 0;
        loop {
            let start = match seek(end, libc::SEEK_DATA) {
                Ok(start) => start,
                Err(e) if e.raw_os_error() == Some(libc::ENXIO) => break,
                Err(_) if end == 0 => return Ok(false),
                Err(e) => return Err(Fault::Read(e)),
            };
            end = seek(start, libc::SEEK_HOLE).map_err(Fault::Read)?;
            if !self.hand_on(job, Some((start, end)))? {
                self.part(job, start, end)?;
            }
        }
        let size = seek(0, libc::SEEK_END).map_err(Fault::Read)?;
        self.told.holes = "SEEK_HOLE";
        job.to.set_len(size.unsigned_abs()).map_err(Fault::Write)?;
        Ok(true)
    }

    /// Reads and writes a part of a file. @param job: the two files; @param start: where the part begins; @param end: where it ends.
    fn part(&mut self, job: &Job<'_>, start: i64, end: i64) -> Result<(), Fault> {
        use std::os::unix::fs::FileExt;
        self.room.resize(PIECE, 0);
        let (mut at, end) = (start.unsigned_abs(), end.unsigned_abs());
        while at < end {
            stop::check();
            let most = usize::try_from(end - at).map_or(PIECE, |left| left.min(PIECE));
            match job.from.read_at(&mut self.room[..most], at) {
                Ok(0) => break,
                Ok(read) => {
                    write_at(job.to, &self.room[..read], at).map_err(Fault::Write)?;
                    at += read as u64;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(Fault::Read(e)),
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Data {
    /// Nothing hands on a part of a file there. @param _job: unused; @param _part: unused.
    fn hand_on(&mut self, _job: &Job<'_>, _part: Option<(i64, i64)>) -> Result<bool, Fault> {
        Ok(false)
    }

    /// Holes are not looked for there. @param _job: unused.
    fn by_extents(&mut self, _job: &Job<'_>) -> Result<bool, Fault> {
        Ok(false)
    }
}

/// Lets Windows copy a file to a place where there is none yet, with its attributes and the streams beside its content. @param from: the file; @param to: the copy.
#[cfg(windows)]
pub(super) fn copy_whole(from: &std::path::Path, to: &std::path::Path) -> io::Result<()> {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        COPY_FILE_FAIL_IF_EXISTS, COPYPROGRESSROUTINE_PROGRESS, CopyFileExW, PROGRESS_CANCEL, PROGRESS_CONTINUE,
    };

    /// Asked after each part of the file. @param _size: unused; @param _done: unused; @param _stream_size: unused; @param _stream_done: unused; @param _stream: unused; @param _why: unused; @param _from: unused; @param _to: unused; @param _data: unused.
    unsafe extern "system" fn is_going_on(
        _size: i64,
        _done: i64,
        _stream_size: i64,
        _stream_done: i64,
        _stream: u32,
        _why: u32,
        _from: HANDLE,
        _to: HANDLE,
        _data: *const core::ffi::c_void,
    ) -> COPYPROGRESSROUTINE_PROGRESS {
        if stop::is_told() { PROGRESS_CANCEL } else { PROGRESS_CONTINUE }
    }

    super::file::for_file(to)?;
    let (from, to) = (crate::builtin_io::wide(from), crate::builtin_io::wide(to));
    // SAFETY: two paths that end in a NUL and outlive the call, and a function that touches nothing it is given.
    let done = unsafe {
        CopyFileExW(from.as_ptr(), to.as_ptr(), Some(is_going_on), std::ptr::null(), std::ptr::null_mut(), COPY_FILE_FAIL_IF_EXISTS)
    };
    let done = if done == 0 { Err(io::Error::last_os_error()) } else { Ok(()) };
    stop::check();
    done
}
