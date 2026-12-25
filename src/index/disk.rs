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

/// Lets this thread work only while nobody else wants to, or as any other again. @param is_back: which of them.
#[cfg_attr(not(windows), allow(clippy::missing_const_for_fn, unused_variables, reason = "only Windows' disks are asked"))]
pub(super) fn step_back(is_back: bool) {
    #[cfg(windows)]
    windows::step_back(is_back);
}
