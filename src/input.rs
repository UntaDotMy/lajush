//! Files that commands read, and the room they read them into.

use std::cell::Cell;
use std::fs::{File, Metadata};
use std::io::{self, Read};
use std::ops::{Deref, DerefMut};
use std::path::Path;

use crate::builtin_io::{About, CHUNK};

/// A file opened to be read. One question to the system after the opening tells what it is, and the size it gives spares the read that would find the end: over thousands of small files each call counts.
pub(crate) struct Source {
    file: File,
    meta: Metadata,
    passed: u64,
    ended: bool,
}

impl Source {
    /// Opens a file; a folder is an error of the kind `IsADirectory`. @param path: where it is.
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        Self::of(open(path)?)
    }

    /// Reads a file that is open; a folder is an error here too. @param file: it.
    pub(crate) fn of(file: File) -> io::Result<Self> {
        let meta = file.metadata()?;
        if meta.is_dir() { Err(folder()) } else { Ok(Self { file, meta, passed: 0, ended: false }) }
    }

    /// Whether it is a regular file, which has its bytes ready and ends where they do.
    pub(crate) fn is_regular(&self) -> bool {
        self.meta.is_file()
    }

    /// What the system said of it when it was opened.
    pub(crate) fn metadata(&self) -> &Metadata {
        &self.meta
    }

    /// The file, for what only that can do.
    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    /// The file, to be read or moved in past this reader's own count.
    pub(crate) fn file_mut(&mut self) -> &mut File {
        &mut self.file
    }

    /// The file, to be kept.
    pub(crate) fn into_file(self) -> File {
        self.file
    }
}

impl Read for Source {
    /// @param room: gets the bytes.
    fn read(&mut self, room: &mut [u8]) -> io::Result<usize> {
        if self.ended {
            return Ok(0);
        }
        let got = self.file.read(room)?;
        self.passed += got as u64;
        self.ended = (1..room.len()).contains(&got) && self.is_regular() && (1..=self.passed).contains(&self.meta.len());
        Ok(got)
    }

    /// @param out: gets the bytes, read straight into it.
    fn read_to_end(&mut self, out: &mut Vec<u8>) -> io::Result<usize> {
        if self.ended { Ok(0) } else { self.file.read_to_end(out) }
    }
}

/// The error for a folder where a file is wanted.
fn folder() -> io::Error {
    io::Error::new(io::ErrorKind::IsADirectory, "Is a directory")
}

/// Opens a file to read it; where it is a folder, that is what is said of it, on Windows too. @param path: where it is.
pub(crate) fn open(path: &Path) -> io::Result<File> {
    opened(path).about_file(path)
}

/// Opens a file with one question to the system, where the C library's own way asks two. @param path: where it is.
#[cfg(target_os = "linux")]
fn opened(path: &Path) -> io::Result<File> {
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    loop {
        // SAFETY: the name ends with a zero byte.
        let file = unsafe { libc::openat(libc::AT_FDCWD, name.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        if file >= 0 {
            // SAFETY: the system just gave this descriptor, which nobody else has.
            return Ok(unsafe { File::from_raw_fd(file) });
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// Opens a file. @param path: where it is.
#[cfg(not(target_os = "linux"))]
fn opened(path: &Path) -> io::Result<File> {
    File::open(path)
}

thread_local! {
    /// The room that the last reader of the thread left.
    static SPARE: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
}

/// Room for [`CHUNK`] bytes to read into, or more where it is made to grow. The next reader of the thread gets it again: to clear new room for each of thousands of small files took longer than to read them.
pub(crate) struct Room(Vec<u8>);

impl Room {
    pub(crate) fn new() -> Self {
        let mut room = SPARE.try_with(Cell::take).unwrap_or_default();
        room.resize(CHUNK, 0);
        Self(room)
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        if self.0.capacity() <= 2 * CHUNK {
            let _ = SPARE.try_with(|spare| spare.set(std::mem::take(&mut self.0)));
        }
    }
}

impl Deref for Room {
    type Target = Vec<u8>;

    fn deref(&self) -> &Vec<u8> {
        &self.0
    }
}

impl DerefMut for Room {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        &mut self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_ends_where_its_bytes_do() {
        let folder = new_folder("source");
        let path = folder.join("f");
        for (size, room, calls) in [(0, 8, 1), (5, 8, 1), (8, 8, 2), (20, 8, 3)] {
            std::fs::write(&path, vec![b'x'; size]).unwrap();
            let mut source = Source::open(&path).unwrap();
            assert!(source.is_regular());
            let (mut read, mut asked) = (0, 0);
            let mut room = vec![0; room];
            while !source.ended {
                asked += 1;
                match source.read(&mut room).unwrap() {
                    0 => break,
                    got => read += got,
                }
            }
            assert_eq!((read, asked), (size, calls), "{size}");
            assert_eq!(source.read(&mut room).unwrap(), 0);
        }
        std::fs::write(&path, "whole").unwrap();
        let mut whole = Vec::new();
        Source::open(&path).unwrap().read_to_end(&mut whole).unwrap();
        assert_eq!(whole, b"whole");
        assert_eq!(Source::open(&folder).err().map(|e| e.kind()), Some(io::ErrorKind::IsADirectory));
        assert_eq!(Source::open(&folder.join("none")).err().map(|e| e.kind()), Some(io::ErrorKind::NotFound));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn room_is_used_again_unless_it_grew() {
        let mut room = Room::new();
        room[0] = 7;
        drop(room);
        let mut room = Room::new();
        assert_eq!((room.len(), room[0]), (CHUNK, 7));
        room.resize(8 * CHUNK, 0);
        drop(room);
        assert_eq!((Room::new().len(), Room::new().capacity() <= 2 * CHUNK), (CHUNK, true));
    }

    /// Makes a folder for a test. @param name: what tells it from the folders of other tests. @returns its path.
    fn new_folder(name: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("lajush-input-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }
}
