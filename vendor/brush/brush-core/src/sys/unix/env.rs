//! Environment variable retrieval for Unix platforms.

use std::sync::Arc;

/// Retrieves environment variables from the host process, as shell text.
pub(crate) fn get_host_env_vars() -> impl Iterator<Item = (Arc<str>, String)> {
    let mut found = Vec::new();
    for_each(|name, value| found.push((text(name).into(), text(value).into_owned())));
    found.into_iter()
}

/// Returns bytes from the system as shell text.
///
/// # Arguments
///
/// * `bytes` - The bytes.
fn text(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    use std::os::unix::ffi::OsStrExt as _;

    crate::rawbytes::os_text(std::ffi::OsStr::from_bytes(bytes))
}

/// Shows each environment variable that this process has, as [`std::env::vars_os`] lists them.
///
/// It shows them where they are: a copy of each takes longer than most small commands. To be
/// called where nothing changes them meanwhile, as [`std::env::set_var`] has it.
///
/// # Arguments
///
/// * `show` - Is given the name and the value of each.
#[cfg(target_os = "linux")]
pub fn for_each(mut show: impl FnMut(&[u8], &[u8])) {
    use std::ffi::{CStr, c_char};

    #[expect(unsafe_code, reason = "the C library has it")]
    // SAFETY: this is how the C library has it.
    unsafe extern "C" {
        static environ: *const *const c_char;
    }
    #[expect(unsafe_code, reason = "a plain read")]
    // SAFETY: whoever changes it promises that nothing reads it meanwhile.
    let mut entry = unsafe { environ };
    while !entry.is_null() {
        #[expect(unsafe_code, reason = "a plain read")]
        // SAFETY: the list goes on up to a null pointer, and that hasn't come.
        let variable = unsafe { *entry };
        if variable.is_null() {
            return;
        }
        #[expect(unsafe_code, reason = "a C string")]
        // SAFETY: each entry is a C string, which stays as it is while nothing changes it.
        let variable = unsafe { CStr::from_ptr(variable) }.to_bytes();
        // A name can begin with an equals sign.
        let rest = variable.get(1..).unwrap_or_default();
        if let Some(at) = rest.iter().position(|&byte| byte == b'=') {
            let (name, value) = variable.split_at(at + 1);
            show(name, value.get(1..).unwrap_or_default());
        }
        #[expect(unsafe_code, reason = "the next of a list")]
        // SAFETY: this entry wasn't the null pointer at the end.
        let next = unsafe { entry.add(1) };
        entry = next;
    }
}

/// Shows each environment variable that this process has.
///
/// # Arguments
///
/// * `show` - Is given the name and the value of each.
#[cfg(not(target_os = "linux"))]
pub fn for_each(mut show: impl FnMut(&[u8], &[u8])) {
    use std::os::unix::ffi::OsStrExt as _;

    for (name, value) in std::env::vars_os() {
        show(name.as_bytes(), value.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_variable_is_shown_as_it_is() {
        use std::os::unix::ffi::OsStrExt as _;

        let mut shown = vec![];
        for_each(|name, value| shown.push((name.to_vec(), value.to_vec())));
        let listed = std::env::vars_os();
        let listed = listed.map(|(name, value)| (name.as_bytes().into(), value.as_bytes().into()));
        assert_eq!(shown, listed.collect::<Vec<(Vec<u8>, Vec<u8>)>>());
        assert_eq!(get_host_env_vars().count(), shown.len());
        assert!(shown.iter().any(|(name, _)| name == b"PATH"));
    }
}
