//! Who a file belongs to.

use std::ffi::c_void;
use std::io;
use std::os::windows::fs::OpenOptionsExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows_sys::Win32::Security::{
    EqualSid, GROUP_SECURITY_INFORMATION, GetKernelObjectSecurity, GetSecurityDescriptorGroup,
    GetSecurityDescriptorOwner, GetTokenInformation, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, TOKEN_QUERY, TokenOwner, TokenPrimaryGroup, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, READ_CONTROL};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::core::BOOL;

/// How the system gives one of the names in a security descriptor.
type Name = unsafe extern "system" fn(PSECURITY_DESCRIPTOR, *mut PSID, *mut BOOL) -> BOOL;

/// Returns whether a file belongs to the user this process runs as, or to whom the files it makes
/// belong: to the administrators, once it has their rights.
///
/// # Arguments
///
/// * `path` - The file, or a link to it.
pub(crate) fn is_users(path: &Path) -> io::Result<bool> {
    let owner = GetSecurityDescriptorOwner as Name;
    let descriptor = descriptor(path, OWNER_SECURITY_INFORMATION)?;
    Ok(is_named(&descriptor, owner, TokenUser)? || is_named(&descriptor, owner, TokenOwner)?)
}

/// Returns whether a file belongs to the group that the files this process makes belong to.
///
/// # Arguments
///
/// * `path` - The file, or a link to it.
pub(crate) fn is_groups(path: &Path) -> io::Result<bool> {
    let descriptor = descriptor(path, GROUP_SECURITY_INFORMATION)?;
    is_named(&descriptor, GetSecurityDescriptorGroup, TokenPrimaryGroup)
}

/// Returns the part of a file's security descriptor that tells what is asked for.
///
/// # Arguments
///
/// * `path` - The file, or a link to it.
/// * `part` - What is asked for.
#[expect(unsafe_code)]
fn descriptor(path: &Path, part: u32) -> io::Result<Vec<u64>> {
    let file = std::fs::File::options()
        .access_mode(READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    ask(|room, size, needed| {
        // SAFETY: the handle is open, and `room` holds `size` bytes, or is null and `size` 0.
        unsafe { GetKernelObjectSecurity(file.as_raw_handle(), part, room, size, needed) }
    })
}

/// Returns whether a security descriptor names one that this process's token names too.
///
/// # Arguments
///
/// * `descriptor` - The descriptor.
/// * `name` - Gives the name from it.
/// * `class` - What to take from the token; the answer must begin with a pointer to the name.
#[expect(unsafe_code)]
fn is_named(descriptor: &[u64], name: Name, class: i32) -> io::Result<bool> {
    let token = token()?;
    let known = ask(|room, size, needed| {
        // SAFETY: the token is open, and `room` holds `size` bytes, or is null and `size` 0.
        unsafe { GetTokenInformation(token.as_raw_handle(), class, room, size, needed) }
    })?;
    // SAFETY: the answer begins with a pointer, which leads into the answer itself.
    let ours: PSID = unsafe { *known.as_ptr().cast() };
    let (mut theirs, mut is_default) = (null_mut(), 0);
    let descriptor = descriptor.as_ptr().cast_mut().cast();
    // SAFETY: the descriptor is whole, and the system only reads it; it writes to the two others.
    if unsafe { name(descriptor, &raw mut theirs, &raw mut is_default) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if theirs.is_null() || ours.is_null() {
        return Ok(false);
    }
    // SAFETY: both lead to whole names, in `known` and in the descriptor, which are both alive.
    Ok(unsafe { EqualSid(theirs, ours) } != 0)
}

/// Opens this process's token, which tells who it runs as.
#[expect(unsafe_code)]
fn token() -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    // SAFETY: it only gives a constant.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: the system writes a handle to `token`.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the handle was just opened, and nothing else closes it.
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

/// Asks the system a question whose answer may be of any size: first for the size, then for it.
/// The room for it is aligned for the structures that answers are made of.
///
/// # Arguments
///
/// * `question` - Asks it: gets the room for the answer, its size, and where to write the size
///   that is needed; returns 0 if it did not succeed.
fn ask(question: impl Fn(*mut c_void, u32, *mut u32) -> BOOL) -> io::Result<Vec<u64>> {
    let mut size = 0;
    if question(null_mut(), 0, &raw mut size) == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER.cast_signed()) {
            return Err(error);
        }
    }
    let mut room = vec![0_u64; size.div_ceil(8).max(1) as usize];
    if question(room.as_mut_ptr().cast(), size, &raw mut size) == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(room)
}
