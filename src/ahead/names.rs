//! What a folder on Linux says of what is in it, read in long steps.

use std::ffi::CStr;
use std::fs::File;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd};

/// What a folder says of something in it.
pub(crate) struct Name<'a> {
    pub(crate) number: u64,
    /// One of `DT_…`.
    pub(crate) kind: u8,
    pub(crate) text: &'a CStr,
}

/// Opens a folder. @param from: a folder that the path starts from, or `AT_FDCWD`. @param path: where it is. @param follows: whether it may be a link to one.
pub(crate) fn open(from: i32, path: &CStr, follows: bool) -> io::Result<File> {
    let how = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | if follows { 0 } else { libc::O_NOFOLLOW };
    // SAFETY: only reads the path.
    let fd = unsafe { libc::openat(from, path.as_ptr(), how) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the descriptor is new and nobody else's.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Goes through what is in a folder. @param folder: it, open. @param take: gets each entry.
pub(crate) fn each(folder: &File, mut take: impl FnMut(&Name)) -> io::Result<()> {
    /// Where the parts of an entry stand behind its number: its length, its kind, and its name.
    const PARTS: [usize; 3] = [8, 10, 11];
    let mut room = MaybeUninit::<[u64; 4096]>::uninit();
    loop {
        // SAFETY: the system writes at most the size it is told, and the buffer is aligned for its entries.
        let read = unsafe { libc::syscall(libc::SYS_getdents64, folder.as_raw_fd(), room.as_mut_ptr(), size_of_val(&room)) };
        let read = match usize::try_from(read) {
            Ok(0) => return Ok(()),
            Ok(read) => read,
            Err(_) => return Err(io::Error::last_os_error()),
        };
        // SAFETY: the system wrote this much, and every bit pattern is a byte.
        let mut entries = unsafe { std::slice::from_raw_parts(room.as_ptr().cast::<u8>(), read) };
        while let Some((number, rest)) = entries.split_first_chunk::<8>() {
            let length = usize::from(u16::from_ne_bytes([rest[PARTS[0]], rest[PARTS[0] + 1]]));
            let text = CStr::from_bytes_until_nul(&entries[8 + PARTS[2]..length]).unwrap_or_default();
            if !matches!(text.to_bytes(), b"." | b"..") {
                take(&Name { number: u64::from_ne_bytes(*number), kind: rest[PARTS[1]], text });
            }
            entries = &entries[length..];
        }
    }
}
