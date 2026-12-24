//! Environment variable retrieval for Unix platforms.

use crate::rawbytes::os_text;

/// Retrieves environment variables from the host process, as shell text.
pub(crate) fn get_host_env_vars() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os()
        .map(|(name, value)| (os_text(&name).into_owned(), os_text(&value).into_owned()))
}
