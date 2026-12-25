//! Waiting for input.

use std::io::Read as _;
use std::os::windows::io::{AsRawHandle as _, RawHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_CURRENT, FILE_TYPE_CHAR, FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType, SetFilePointerEx,
};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

use crate::openfiles::OpenFile;
use crate::reading::InputKind;

/// How long to wait before looking into a pipe again, at first and at most.
const PAUSES: (Duration, Duration) = (Duration::from_millis(1), Duration::from_millis(10));

/// Returns the handle that a file is read through.
pub(super) fn handle(file: &OpenFile) -> Option<RawHandle> {
    Some(match file {
        OpenFile::Stdin(stdin) => stdin.as_raw_handle(),
        OpenFile::Stdout(stdout) => stdout.as_raw_handle(),
        OpenFile::Stderr(stderr) => stderr.as_raw_handle(),
        OpenFile::File(file) => file.as_raw_handle(),
        OpenFile::PipeReader(reader) => reader.as_raw_handle(),
        OpenFile::PipeWriter(writer) => writer.as_raw_handle(),
        OpenFile::Stream(_) => return None,
    })
}

/// Returns the type of what a handle stands for.
#[expect(unsafe_code)]
pub(super) fn type_of(handle: RawHandle) -> u32 {
    // SAFETY: the file the handle is of is open.
    unsafe { GetFileType(handle) }
}

/// Returns how many bytes a pipe holds, or `None` where it has ended.
#[expect(unsafe_code)]
fn held(pipe: RawHandle) -> Option<usize> {
    let mut count = 0;
    // SAFETY: the pipe is open, and the system writes nothing but the count.
    let result = unsafe {
        PeekNamedPipe(
            pipe,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &raw mut count,
            std::ptr::null_mut(),
        )
    };
    (result != 0).then(|| usize::try_from(count).unwrap_or(usize::MAX))
}

/// Returns whether reading from a file may have to wait for what's read.
///
/// # Arguments
///
/// * `file` - The file.
pub fn may_wait(file: &OpenFile) -> bool {
    match handle(file).map(type_of) {
        Some(FILE_TYPE_PIPE) => true,
        Some(FILE_TYPE_CHAR) => file.is_terminal(),
        _ => false,
    }
}

/// Reads what is there. Says that it would have to wait if there's nothing yet.
///
/// # Arguments
///
/// * `file` - What to read from.
/// * `into` - Gets the bytes.
pub fn read_at_once(file: &OpenFile, into: &mut [u8]) -> std::io::Result<usize> {
    if poll_for_input(file, Duration::ZERO)? {
        file.clone().read(into)
    } else {
        Err(std::io::ErrorKind::WouldBlock.into())
    }
}

/// Waits until there's something to read from a file, be it its end. Returns whether that came
/// in time.
///
/// Of devices only a console is waited for: the null device has its end there at once, and the
/// system wouldn't ever tell of that.
///
/// # Arguments
///
/// * `file` - The file.
/// * `timeout` - How long to wait at most; zero only looks.
///
/// # Errors
///
/// Returns an error for a file that can't be waited for.
#[expect(unsafe_code)]
pub fn poll_for_input(file: &OpenFile, timeout: Duration) -> std::io::Result<bool> {
    let Some(handle) = handle(file) else {
        return Err(std::io::ErrorKind::Unsupported.into());
    };
    match type_of(handle) {
        FILE_TYPE_PIPE => {
            let deadline = Instant::now() + timeout;
            let mut pause = PAUSES.0;
            loop {
                if held(handle) != Some(0) {
                    return Ok(true);
                }
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Ok(false);
                }
                std::thread::sleep(pause.min(left));
                pause = (pause * 2).min(PAUSES.1);
            }
        }
        FILE_TYPE_CHAR if file.is_terminal() => {
            let milliseconds = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
            // SAFETY: the file the handle is of is open.
            Ok(unsafe { WaitForSingleObject(handle, milliseconds) } == WAIT_OBJECT_0)
        }
        _ => Ok(true),
    }
}

/// What helps to look at what is in a pipe: nothing is needed here.
#[derive(Default)]
pub struct Peeker(());

/// Copies what is in a pipe, as far as there's room, and leaves it there. Returns how much that is,
/// or nothing if there is no looking at it.
///
/// # Arguments
///
/// * `_peeker` - What helps with it.
/// * `file` - The pipe.
/// * `into` - Gets the copy.
#[expect(unsafe_code)]
pub fn peek(_peeker: &mut Peeker, file: &OpenFile, into: &mut [u8]) -> Option<usize> {
    let pipe = handle(file)?;
    let mut count = 0;
    // SAFETY: the pipe is open, and the system writes no more to the place than there's room for.
    let result = unsafe {
        PeekNamedPipe(
            pipe,
            into.as_mut_ptr().cast(),
            u32::try_from(into.len()).unwrap_or(u32::MAX),
            &raw mut count,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (result != 0).then(|| usize::try_from(count).unwrap_or(0))
}

/// What a file is, for reading it a line at a time.
///
/// # Arguments
///
/// * `file` - The file.
pub fn kind_of(file: &OpenFile) -> InputKind {
    match handle(file).map(type_of) {
        Some(FILE_TYPE_DISK) => InputKind::Regular,
        Some(FILE_TYPE_PIPE) => InputKind::Pipe,
        _ => InputKind::Other,
    }
}

/// Sets the position of a regular file back.
///
/// # Arguments
///
/// * `file` - The file.
/// * `count` - By how many bytes.
#[expect(unsafe_code)]
pub fn step_back(file: &OpenFile, count: usize) -> std::io::Result<()> {
    let Some(handle) = handle(file) else {
        return Err(std::io::ErrorKind::Unsupported.into());
    };
    let count = i64::try_from(count).map_err(std::io::Error::other)?;
    // SAFETY: the file is open, and there's no place for the system to write to.
    let result = unsafe {
        SetFilePointerEx(
            handle,
            count.wrapping_neg(),
            std::ptr::null_mut(),
            FILE_CURRENT,
        )
    };
    if result == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_null_device_has_its_end_at_once() {
        let null = OpenFile::from(std::fs::File::open("NUL").unwrap());
        assert!(!may_wait(&null));
        assert!(poll_for_input(&null, Duration::from_secs(20)).unwrap());
        assert_eq!(read_at_once(&null, &mut [0; 8]).unwrap(), 0);
    }

    #[test]
    fn a_pipe_has_something_once_it_was_written() {
        let (reader, writer) = std::io::pipe().unwrap();
        let (reader, mut writer) = (OpenFile::from(reader), OpenFile::from(writer));
        assert!(may_wait(&reader));
        assert!(!poll_for_input(&reader, Duration::from_millis(5)).unwrap());
        std::io::Write::write_all(&mut writer, b"a").unwrap();
        assert!(poll_for_input(&reader, Duration::from_secs(20)).unwrap());
        assert_eq!(read_at_once(&reader, &mut [0; 8]).unwrap(), 1);
        drop(writer);
        assert!(poll_for_input(&reader, Duration::from_secs(20)).unwrap());
    }
}
