//! The path lajush starts itself by: for a bundled command, `timeout`, a
//! worker or a core.
//!
//! [`std::env::current_exe`] names the file the program was started from.
//! That file can be renamed while the program runs: on Windows a running
//! program's file may be renamed but not deleted, which is how a binary is
//! replaced in place (move the running one aside, copy the new one in).
//! Between those two steps nothing is at the old path, and starting the
//! program there fails. [`path`] then gives where the running file is now.

use std::path::PathBuf;

#[cfg(windows)]
static OPENED: std::sync::OnceLock<Option<std::fs::File>> = std::sync::OnceLock::new();

/// Opens this program's own file, so that [`path`] can find it after a
/// rename. Call it first thing in `main`; elsewhere it does nothing.
pub fn remember() {
    #[cfg(windows)]
    let _ = OPENED.get_or_init(|| {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};
        let exe = std::env::current_exe().ok()?;
        // Attributes only, sharing everything: the file can still be
        // renamed, replaced or read by anyone.
        std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(exe)
            .ok()
    });
}

/// The path to start this program by: [`std::env::current_exe`] while a
/// file is there, else where this program's own file is now.
pub fn path() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    if exe.exists() {
        return Ok(exe);
    }
    Ok(moved().unwrap_or(exe))
}

/// Where this program's file is now, by the handle [`remember`] opened.
#[cfg(windows)]
fn moved() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let file = OPENED.get()?.as_ref()?;
    let mut buf = vec![0u16; 1024];
    loop {
        // SAFETY: the handle is open for the program's life; `buf` holds
        // `buf.len()` u16s.
        let n = unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0) } as usize;
        if n == 0 {
            return None;
        }
        if n < buf.len() {
            buf.truncate(n);
            break;
        }
        buf.resize(n + 1, 0);
    }
    let path = PathBuf::from(std::ffi::OsString::from_wide(&buf));
    Some(strip_verbatim(path))
}

/// `\\?\C:\x` as `C:\x`, and `\\?\UNC\host\share` as `\\host\share`: the
/// forms every program takes.
#[cfg(windows)]
fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path,
    }
}

/// Linux names the running file by `/proc/self/exe` even after it is
/// renamed or deleted, and starts it from there.
#[cfg(target_os = "linux")]
fn moved() -> Option<PathBuf> {
    Some(PathBuf::from("/proc/self/exe"))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn moved() -> Option<PathBuf> {
    None
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn verbatim_prefixes_are_taken_off() {
        assert_eq!(strip_verbatim(PathBuf::from(r"\\?\D:\a\b.exe")), PathBuf::from(r"D:\a\b.exe"));
        assert_eq!(strip_verbatim(PathBuf::from(r"\\?\UNC\h\s\b.exe")), PathBuf::from(r"\\h\s\b.exe"));
        assert_eq!(strip_verbatim(PathBuf::from(r"D:\b.exe")), PathBuf::from(r"D:\b.exe"));
    }
}
