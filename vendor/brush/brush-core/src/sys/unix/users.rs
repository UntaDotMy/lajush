use crate::{error, trace_categories};
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use uzers::os::unix::UserExt;

pub(crate) fn is_root() -> bool {
    uzers::get_current_uid() == 0
}

pub(crate) fn get_user_home_dir(username: &str) -> Option<PathBuf> {
    if let Some(user_info) = uzers::get_user_by_name(username) {
        return Some(user_info.home_dir().to_path_buf());
    }

    None
}

pub(crate) fn get_current_user_home_dir() -> Option<PathBuf> {
    if let Some(username) = uzers::get_current_username()
        && let Some(user_info) = uzers::get_user_by_name(&username)
    {
        return Some(user_info.home_dir().to_path_buf());
    }

    None
}

pub(crate) fn get_current_user_default_shell() -> Option<PathBuf> {
    if let Some(username) = uzers::get_current_username()
        && let Some(user_info) = uzers::get_user_by_name(&username)
    {
        return Some(user_info.shell().to_path_buf());
    }

    None
}

#[expect(clippy::unnecessary_wraps)]
pub(crate) fn get_current_uid() -> Result<u32, error::Error> {
    Ok(uzers::get_current_uid())
}

#[expect(clippy::unnecessary_wraps)]
pub(crate) fn get_current_gid() -> Result<u32, error::Error> {
    Ok(uzers::get_current_gid())
}

#[expect(clippy::unnecessary_wraps)]
pub(crate) fn get_effective_uid() -> Result<u32, error::Error> {
    Ok(uzers::get_effective_uid())
}

#[expect(clippy::unnecessary_wraps)]
pub(crate) fn get_effective_gid() -> Result<u32, error::Error> {
    Ok(uzers::get_effective_gid())
}

pub(crate) fn get_current_username() -> Result<String, error::Error> {
    let username = uzers::get_current_username().ok_or_else(|| error::ErrorKind::NoCurrentUser)?;
    Ok(username.to_string_lossy().to_string())
}

pub(crate) fn get_user_group_ids() -> Result<Vec<u32>, error::Error> {
    let groups = get_current_user_groups()?;
    Ok(groups.into_iter().map(|g| g.gid()).collect())
}

/// Held by who goes through the system's users or groups: there's one place in each list for
/// the whole process.
static LISTING: Mutex<()> = Mutex::new(());

pub(crate) fn get_all_users() -> Vec<String> {
    let _one = LISTING.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: nothing else in the process goes through the list meanwhile.
    let users = unsafe { uzers::all_users() };
    users.map(|user| text(user.name())).collect()
}

pub(crate) fn get_all_groups() -> Vec<String> {
    let _one = LISTING.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: nothing else in the process goes through the list meanwhile.
    let groups = unsafe { uzers::all_groups() };
    groups.map(|group| text(group.name())).collect()
}

fn text(name: &OsStr) -> String {
    name.to_string_lossy().into_owned()
}

fn get_current_user_groups() -> Result<Vec<uzers::Group>, error::Error> {
    let username = uzers::get_current_username().ok_or_else(|| error::ErrorKind::NoCurrentUser)?;
    let gid = uzers::get_current_gid();
    let groups = uzers::get_user_groups(&username, gid).unwrap_or_default();
    Ok(groups)
}
