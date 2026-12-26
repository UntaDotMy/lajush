//! Anonymous pipes backed by the operating system.

#[cfg(not(windows))]
pub(crate) use std::io::pipe;
pub(crate) use std::io::{PipeReader, PipeWriter};

/// How much a pipe holds before whoever writes to it has to wait: as much as one on Linux does.
#[cfg(windows)]
const ROOM: u32 = 64 * 1024;

/// Makes a pipe that holds as much as one on Linux does; the size that Windows gives a pipe unasked is a
/// sixteenth of that, and has a program and its reader take turns for every 4 KiB.
///
/// # Errors
///
/// Those of the system.
#[cfg(windows)]
pub(crate) fn pipe() -> std::io::Result<(PipeReader, PipeWriter)> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use std::ptr::{null, null_mut};

    let (mut reader, mut writer) = (null_mut(), null_mut());
    // SAFETY: two valid places for the handles, and no attributes: no program inherits them.
    #[expect(unsafe_code)]
    let made = unsafe {
        windows_sys::Win32::System::Pipes::CreatePipe(
            &raw mut reader,
            &raw mut writer,
            null(),
            ROOM,
        )
    };
    if made == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    #[expect(unsafe_code)]
    let reader = unsafe { OwnedHandle::from_raw_handle(reader) };
    // SAFETY: as above.
    #[expect(unsafe_code)]
    let writer = unsafe { OwnedHandle::from_raw_handle(writer) };
    Ok((reader.into(), writer.into()))
}

#[cfg(test)]
mod tests {
    use super::pipe;
    use std::io::{Read as _, Write as _};

    #[test]
    fn a_pipe_holds_as_much_as_one_on_linux() {
        let (mut reader, mut writer) = pipe().unwrap();
        let written = vec![7; 64 * 1024];
        writer.write_all(&written).unwrap();
        drop(writer);
        let mut held = Vec::new();
        reader.read_to_end(&mut held).unwrap();
        assert_eq!(held, written);
    }
}
