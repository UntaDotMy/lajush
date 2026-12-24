//! What the system's errors are called. Programs and scripts look for these words ("Too many levels of symbolic links"), so they are those of GNU's C library on every Linux. musl, which the published programs are built with, has others for half of them.

/// The text of each error, by its number (the same on x86-64 and ARM); numbers that no error has are empty.
const TEXTS: [&str; 134] = [
    "Success",
    "Operation not permitted",
    "No such file or directory",
    "No such process",
    "Interrupted system call",
    "Input/output error",
    "No such device or address",
    "Argument list too long",
    "Exec format error",
    "Bad file descriptor",
    "No child processes",
    "Resource temporarily unavailable",
    "Cannot allocate memory",
    "Permission denied",
    "Bad address",
    "Block device required",
    "Device or resource busy",
    "File exists",
    "Invalid cross-device link",
    "No such device",
    "Not a directory",
    "Is a directory",
    "Invalid argument",
    "Too many open files in system",
    "Too many open files",
    "Inappropriate ioctl for device",
    "Text file busy",
    "File too large",
    "No space left on device",
    "Illegal seek",
    "Read-only file system",
    "Too many links",
    "Broken pipe",
    "Numerical argument out of domain",
    "Numerical result out of range",
    "Resource deadlock avoided",
    "File name too long",
    "No locks available",
    "Function not implemented",
    "Directory not empty",
    "Too many levels of symbolic links",
    "",
    "No message of desired type",
    "Identifier removed",
    "Channel number out of range",
    "Level 2 not synchronized",
    "Level 3 halted",
    "Level 3 reset",
    "Link number out of range",
    "Protocol driver not attached",
    "No CSI structure available",
    "Level 2 halted",
    "Invalid exchange",
    "Invalid request descriptor",
    "Exchange full",
    "No anode",
    "Invalid request code",
    "Invalid slot",
    "",
    "Bad font file format",
    "Device not a stream",
    "No data available",
    "Timer expired",
    "Out of streams resources",
    "Machine is not on the network",
    "Package not installed",
    "Object is remote",
    "Link has been severed",
    "Advertise error",
    "Srmount error",
    "Communication error on send",
    "Protocol error",
    "Multihop attempted",
    "RFS specific error",
    "Bad message",
    "Value too large for defined data type",
    "Name not unique on network",
    "File descriptor in bad state",
    "Remote address changed",
    "Can not access a needed shared library",
    "Accessing a corrupted shared library",
    ".lib section in a.out corrupted",
    "Attempting to link in too many shared libraries",
    "Cannot exec a shared library directly",
    "Invalid or incomplete multibyte or wide character",
    "Interrupted system call should be restarted",
    "Streams pipe error",
    "Too many users",
    "Socket operation on non-socket",
    "Destination address required",
    "Message too long",
    "Protocol wrong type for socket",
    "Protocol not available",
    "Protocol not supported",
    "Socket type not supported",
    "Operation not supported",
    "Protocol family not supported",
    "Address family not supported by protocol",
    "Address already in use",
    "Cannot assign requested address",
    "Network is down",
    "Network is unreachable",
    "Network dropped connection on reset",
    "Software caused connection abort",
    "Connection reset by peer",
    "No buffer space available",
    "Transport endpoint is already connected",
    "Transport endpoint is not connected",
    "Cannot send after transport endpoint shutdown",
    "Too many references: cannot splice",
    "Connection timed out",
    "Connection refused",
    "Host is down",
    "No route to host",
    "Operation already in progress",
    "Operation now in progress",
    "Stale file handle",
    "Structure needs cleaning",
    "Not a XENIX named type file",
    "No XENIX semaphores available",
    "Is a named type file",
    "Remote I/O error",
    "Disk quota exceeded",
    "No medium found",
    "Wrong medium type",
    "Operation canceled",
    "Required key not available",
    "Key has expired",
    "Key has been revoked",
    "Key was rejected by service",
    "Owner died",
    "State not recoverable",
    "Operation not possible due to RF-kill",
    "Memory page has hardware error",
];

/// The text of an error, as `strerror` gives it. @param number: the error's number.
fn text(number: i32) -> String {
    let known = usize::try_from(number).ok().and_then(|at| TEXTS.get(at)).filter(|text| !text.is_empty());
    known.map_or_else(|| format!("Unknown error {number}"), |text| (*text).to_owned())
}

/// Takes the place of the C library's own, which Rust asks for the text of each error. @param number: the error's number. @param buffer: where the text goes, with a NUL at its end. @param size: how much room there is.
/// `buffer` has to be writable for `size` bytes.
#[cfg(target_env = "musl")]
#[unsafe(no_mangle)]
unsafe extern "C" fn __xpg_strerror_r(number: libc::c_int, buffer: *mut libc::c_char, size: usize) -> libc::c_int {
    let Some(room) = size.checked_sub(1) else { return libc::ERANGE };
    let text = text(number);
    let taken = text.len().min(room);
    // SAFETY: the caller has room for `size` bytes, and `taken` leaves one of them for the NUL.
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), buffer.cast(), taken);
        *buffer.add(taken) = 0;
    }
    if taken < text.len() { libc::ERANGE } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::{TEXTS, text};

    #[test]
    fn errors_are_called_as_in_gnus_c_library() {
        assert_eq!(text(2), "No such file or directory");
        assert_eq!(text(40), "Too many levels of symbolic links");
        assert_eq!(text(41), "Unknown error 41");
        assert_eq!(text(-1), "Unknown error -1");
        for number in 0..=i32::try_from(TEXTS.len()).unwrap() {
            assert_eq!(std::io::Error::from_raw_os_error(number).to_string(), format!("{} (os error {number})", text(number)));
        }
    }
}
