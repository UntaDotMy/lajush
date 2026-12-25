//! Limits of processes, where the system has none like these.

use std::io;

use crate::limits::Limit;

/// Returns the mode bits that this process's new files lack: those of most systems that have such
/// bits, for scripts that ask.
pub(crate) const fn process_file_mask() -> u32 {
    0o022
}

/// Runs `work` with a file mask.
pub(crate) fn with_file_mask<T>(_mask: Option<u32>, work: impl FnOnce() -> T) -> T {
    work()
}

/// Returns this process's limit on a resource.
pub(crate) fn process_limit(_resource: i32) -> io::Result<Limit> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Sets this process's limit on a resource; this platform has no limits.
///
/// # Arguments
///
/// * `_resource` - The resource's number.
/// * `_limit` - The limit.
pub(crate) fn set_process_limit(_resource: i32, _limit: Limit) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Checks whether a process may change its limit on a resource so.
pub(crate) fn check_limit(_resource: i32, _before: Limit, _limit: Limit) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Returns whether a resource is one that a process can use up at its work; this platform has no
/// limits.
///
/// # Arguments
///
/// * `_resource` - The resource's number.
pub(crate) const fn may_stop_a_program(_resource: i32) -> bool {
    false
}

/// Returns whether the system sends a signal to a process that has used up a resource; this
/// platform has no limits.
///
/// # Arguments
///
/// * `_resource` - The resource's number.
pub(crate) const fn is_enforced_by_signal(_resource: i32) -> bool {
    false
}
