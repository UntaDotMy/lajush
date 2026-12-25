//! What Windows tells of its disks: a folder's names with their numbers, a file nobody else uses, and the change journal, which everybody may read of what they may see.

#[cfg(windows)]
#[path = "disk/windows.rs"]
mod windows;

/// The system's disks. @returns nothing where files open so fast that nothing is worth keeping.
pub(super) fn system() -> Option<&'static dyn super::Disk> {
    #[cfg(windows)]
    return Some(&windows::Windows);
    #[cfg(not(windows))]
    None
}

/// Lets this thread work only while nobody else wants to.
pub(super) fn step_back() {
    #[cfg(windows)]
    windows::step_back();
}

/// Has the system no longer count some memory as in use, whatever is in it. Whoever touches it next has it back. @param start: where it is. @param size: how much.
pub(super) fn rest_memory(start: *const u8, size: usize) {
    #[cfg(windows)]
    windows::rest_memory(start, size);
    #[cfg(not(windows))]
    let _ = (start, size);
}
