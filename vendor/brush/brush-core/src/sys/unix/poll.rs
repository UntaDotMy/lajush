//! File descriptor polling utilities for timeout support.

use std::os::fd::{AsRawFd as _, BorrowedFd};
use std::time::{Duration, Instant};

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

use crate::openfiles::OpenFile;
use crate::reading::InputKind;

/// Polls an open file for input readability with a timeout.
///
/// Returns `Ok(true)` if data is available for reading, `Ok(false)` if the timeout
/// elapsed without data becoming available.
///
/// For regular files, always returns `Ok(true)` immediately since they're always
/// "ready" (matching bash behavior where `-t` has no effect on regular files).
///
/// # Arguments
///
/// * `file` - The open file to poll.
/// * `timeout` - Maximum time to wait. Use `Duration::ZERO` to check without blocking.
///
/// # Errors
///
/// Returns an error if polling fails or the file descriptor cannot be borrowed.
pub fn poll_for_input(file: &OpenFile, timeout: Duration) -> std::io::Result<bool> {
    let fd = file
        .try_borrow_as_fd()
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    // Regular files are always ready - timeout has no effect (bash behavior).
    if is_regular_file(fd) {
        return Ok(true);
    }

    // Convert timeout to deadline for accurate time tracking across EINTR retries.
    let deadline = if timeout.is_zero() {
        // For zero timeout, use current instant so first check sees zero remaining.
        Some(Instant::now())
    } else {
        Some(Instant::now() + timeout)
    };

    poll_fd_for_input(fd, deadline)
}

/// Has this thread wait until a descriptor can be read, a signal comes, or the time is up.
///
/// # Arguments
///
/// * `fd` - The descriptor.
/// * `timeout` - The longest to wait.
#[cfg(target_os = "linux")]
pub(crate) fn wait_for_descriptor(fd: impl std::os::fd::AsFd, timeout: Duration) {
    let timeout = PollTimeout::try_from(timeout).unwrap_or(PollTimeout::ZERO);
    let _ = poll(&mut [PollFd::new(fd.as_fd(), PollFlags::POLLIN)], timeout);
}

/// Returns whether reading from a file may have to wait for what's read.
///
/// # Arguments
///
/// * `file` - The file.
pub fn may_wait(file: &OpenFile) -> bool {
    file.try_borrow_as_fd().is_ok_and(|fd| !is_regular_file(fd))
}

/// Reads what is there. Says that it would have to wait if there's nothing yet.
///
/// # Arguments
///
/// * `file` - What to read from.
/// * `into` - Gets the bytes.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[expect(unsafe_code)]
pub fn read_at_once(file: &OpenFile, into: &mut [u8]) -> std::io::Result<usize> {
    let from = file.try_borrow_as_fd().map_err(std::io::Error::other)?;
    let place = libc::iovec {
        iov_base: into.as_mut_ptr().cast(),
        iov_len: into.len(),
    };
    // SAFETY: the descriptor is open for as long as it's borrowed, and the system writes no more to
    // the place than there's room for.
    let count =
        unsafe { libc::preadv2(from.as_raw_fd(), &raw const place, 1, -1, libc::RWF_NOWAIT) };
    if let Ok(count) = usize::try_from(count) {
        return Ok(count);
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        // Neither every kind of file can be read so, nor every kernel do it.
        Some(libc::EOPNOTSUPP | libc::ENOSYS | libc::EINVAL | libc::ESPIPE) => {
            read_if_ready(file, into)
        }
        _ => Err(err),
    }
}

/// Reads what is there. Says that it would have to wait if there's nothing yet.
///
/// # Arguments
///
/// * `file` - What to read from.
/// * `into` - Gets the bytes.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn read_at_once(file: &OpenFile, into: &mut [u8]) -> std::io::Result<usize> {
    read_if_ready(file, into)
}

/// Reads from a file that the system says has something, be it the end.
///
/// # Arguments
///
/// * `file` - What to read from.
/// * `into` - Gets the bytes.
fn read_if_ready(file: &OpenFile, into: &mut [u8]) -> std::io::Result<usize> {
    use std::io::Read as _;

    if poll_for_input(file, Duration::ZERO)? {
        file.clone().read(into)
    } else {
        Err(std::io::ErrorKind::WouldBlock.into())
    }
}

/// A pipe of this program's own, for [`peek`].
#[cfg(any(target_os = "linux", target_os = "android"))]
#[derive(Default)]
pub struct Peeker(Option<(std::io::PipeReader, std::io::PipeWriter)>);

/// Where there is no way to look at what is in a pipe.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
#[derive(Default)]
pub struct Peeker(());

/// Copies what is in a pipe, as far as there's room, and leaves it there. Returns how much that is,
/// or nothing if there is no looking at it.
///
/// # Arguments
///
/// * `peeker` - What helps with it.
/// * `file` - The pipe.
/// * `into` - Gets the copy.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[expect(unsafe_code)]
pub fn peek(peeker: &mut Peeker, file: &OpenFile, into: &mut [u8]) -> Option<usize> {
    use std::io::Read as _;

    let from = file.try_borrow_as_fd().ok()?.as_raw_fd();
    let (mut reader, writer) = match peeker.0.take() {
        Some(pipe) => pipe,
        None => std::io::pipe().ok()?,
    };
    // SAFETY: both descriptors are open for the length of the call, which touches no memory of this
    // program.
    let count = unsafe {
        libc::tee(
            from,
            writer.as_raw_fd(),
            into.len(),
            libc::SPLICE_F_NONBLOCK,
        )
    };
    let count = usize::try_from(count).ok();
    if let Some(count) = count {
        reader.read_exact(into.get_mut(..count)?).ok()?;
    }
    peeker.0 = Some((reader, writer));
    count
}

/// Copies what is in a pipe and leaves it there: this system has no way to.
///
/// # Arguments
///
/// * `_peeker` - What would help with it.
/// * `_file` - The pipe.
/// * `_into` - Would get the copy.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub const fn peek(_peeker: &mut Peeker, _file: &OpenFile, _into: &mut [u8]) -> Option<usize> {
    None
}

/// What a file is, for reading it a line at a time.
///
/// # Arguments
///
/// * `file` - The file.
pub fn kind_of(file: &OpenFile) -> InputKind {
    use nix::sys::stat::{SFlag, mode_t};

    if matches!(file, OpenFile::PipeReader(_)) {
        return InputKind::Pipe;
    }
    let status = file.try_borrow_as_fd().ok().map(nix::sys::stat::fstat);
    let Some(Ok(status)) = status else {
        return InputKind::Other;
    };
    let mode = mode_t::try_from(status.st_mode).unwrap_or(0);
    match SFlag::from_bits_truncate(mode) & SFlag::S_IFMT {
        SFlag::S_IFREG => InputKind::Regular,
        SFlag::S_IFIFO => InputKind::Pipe,
        _ => InputKind::Other,
    }
}

/// Sets the position of a regular file back.
///
/// # Arguments
///
/// * `file` - The file.
/// * `count` - By how many bytes.
pub fn step_back(file: &OpenFile, count: usize) -> std::io::Result<()> {
    if count > 0 {
        let fd = file.try_borrow_as_fd().map_err(std::io::Error::other)?;
        let count = nix::libc::off_t::try_from(count).map_err(std::io::Error::other)?;
        nix::unistd::lseek(fd, -count, nix::unistd::Whence::SeekCur)?;
    }
    Ok(())
}

/// Polls a file descriptor for input readability with a deadline.
///
/// Returns `Ok(true)` if data is available, `Ok(false)` if deadline passed.
///
/// # Arguments
///
/// * `fd` - File descriptor to poll
/// * `deadline` - Optional deadline; `None` indicates no deadline.
fn poll_fd_for_input(fd: BorrowedFd<'_>, deadline: Option<Instant>) -> std::io::Result<bool> {
    let mut poll_fds = [PollFd::new(fd, PollFlags::POLLIN)];
    let mut first_iteration = true;

    loop {
        // Calculate remaining time on each iteration to handle EINTR correctly.
        let timeout_ms = match deadline {
            Some(d) => {
                let remaining = d.saturating_duration_since(Instant::now());
                // On first iteration, always do at least one poll even with zero timeout.
                // This allows `-t 0` to check if input is immediately available.
                if remaining.is_zero() && !first_iteration {
                    return Ok(false); // Deadline passed after initial poll.
                }
                i32::try_from(remaining.as_millis()).unwrap_or(i32::MAX)
            }
            None => -1, // Block indefinitely.
        };
        first_iteration = false;
        let poll_timeout = PollTimeout::try_from(timeout_ms).unwrap_or(PollTimeout::MAX);

        match poll(&mut poll_fds, poll_timeout) {
            Ok(0) => return Ok(false), // Timeout
            Ok(_) => {
                let revents = poll_fds[0].revents().unwrap_or(PollFlags::empty());
                // POLLIN means data available. POLLHUP/POLLERR without POLLIN means
                // EOF/error - return true so caller reads and gets the proper result.
                return Ok(
                    revents.intersects(PollFlags::POLLIN | PollFlags::POLLHUP | PollFlags::POLLERR)
                );
            }
            Err(nix::errno::Errno::EINTR) => (), // Retry on signal with recalculated timeout.
            Err(e) => return Err(std::io::Error::from_raw_os_error(e as i32)),
        }
    }
}

/// Checks if a file descriptor refers to a regular file.
///
/// Regular files are always "ready" for reading (poll has no effect).
///
/// # Arguments
///
/// * `fd` - File descriptor to check
fn is_regular_file(fd: BorrowedFd<'_>) -> bool {
    match nix::sys::stat::fstat(fd) {
        Ok(stat) => {
            use nix::sys::stat::{SFlag, mode_t};
            // By the whole file type: a socket's, for one, has the regular file's bit set.
            mode_t::try_from(stat.st_mode).is_ok_and(|mode| {
                (SFlag::from_bits_truncate(mode) & SFlag::S_IFMT) == SFlag::S_IFREG
            })
        }
        Err(_) => false,
    }
}

#[cfg(test)]
#[allow(clippy::panic_in_result_fn, reason = "assertions in a fallible test")]
mod tests {
    use std::os::fd::AsFd as _;

    use super::*;

    /// Only a regular file is one: a socket's file type has the regular file's bit set among
    /// others, and a read from one must poll, not take the input to be ready.
    #[test]
    fn only_a_regular_file_is_regular() -> std::io::Result<()> {
        let file = tempfile::tempfile()?;
        assert!(is_regular_file(file.as_fd()));

        let (socket, _other_end) = std::os::unix::net::UnixStream::pair()?;
        assert!(!is_regular_file(socket.as_fd()));

        let (reader, _writer) = std::io::pipe()?;
        assert!(!is_regular_file(reader.as_fd()));
        Ok(())
    }

    /// Polling a socket with nothing to read waits out the timeout, as `read -t` from one does.
    #[test]
    fn a_socket_without_input_times_out() -> std::io::Result<()> {
        let (socket, _other_end) = std::os::unix::net::UnixStream::pair()?;
        let socket: OpenFile = std::fs::File::from(std::os::fd::OwnedFd::from(socket)).into();

        assert!(!poll_for_input(&socket, Duration::from_millis(50))?);
        Ok(())
    }
}
