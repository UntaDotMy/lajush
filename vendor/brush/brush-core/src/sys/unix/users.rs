use super::accounts;
use crate::error;
use std::ffi::OsStr;
use std::path::PathBuf;

pub(crate) fn is_root() -> bool {
    nix::unistd::getuid().is_root()
}

/// Returns the user this process is of, if the system lists them.
fn current_user() -> Option<accounts::User> {
    accounts::user_by_id(nix::unistd::getuid().as_raw())
}

pub(crate) fn get_user_home_dir(username: &str) -> Option<PathBuf> {
    accounts::user_by_name(OsStr::new(username)).map(|user| user.home)
}

/// As in bash the root folder is the home of a user that the system does not list.
#[expect(clippy::unnecessary_wraps)]
pub(crate) fn get_current_user_home_dir() -> Option<PathBuf> {
    Some(current_user().map_or_else(|| PathBuf::from("/"), |user| user.home))
}

/// As in bash `/bin/sh` is the shell of a user that the system does not list, or lists without one.
#[expect(clippy::unnecessary_wraps)]
pub(crate) fn get_current_user_default_shell() -> Option<PathBuf> {
    let shell = current_user().map(|user| user.shell);
    let shell = shell.filter(|shell| !shell.as_os_str().is_empty());
    Some(shell.unwrap_or_else(|| PathBuf::from("/bin/sh")))
}

#[expect(clippy::unnecessary_wraps)]
pub(crate) fn get_current_uid() -> Result<u32, error::Error> {
    Ok(nix::unistd::getuid().as_raw())
}

#[expect(clippy::unnecessary_wraps)]
pub(crate) fn get_current_gid() -> Result<u32, error::Error> {
    Ok(nix::unistd::getgid().as_raw())
}

#[expect(clippy::unnecessary_wraps)]
pub(crate) fn get_effective_uid() -> Result<u32, error::Error> {
    Ok(nix::unistd::geteuid().as_raw())
}

pub(crate) fn get_current_username() -> Result<String, error::Error> {
    let user = current_user().ok_or_else(|| error::ErrorKind::NoCurrentUser)?;
    Ok(text(&user.name))
}

#[expect(clippy::unnecessary_wraps)]
pub(crate) fn get_user_group_ids() -> Result<Vec<u32>, error::Error> {
    Ok(accounts::own_groups())
}

pub(crate) fn get_all_users() -> Vec<String> {
    let users = accounts::all_users();
    users.iter().map(|user| text(&user.name)).collect()
}

pub(crate) fn get_all_groups() -> Vec<String> {
    let groups = accounts::all_groups();
    groups.iter().map(|group| text(&group.name)).collect()
}

fn text(name: &OsStr) -> String {
    name.to_string_lossy().into_owned()
}
