//! Environment variable retrieval for Unix platforms.

use crate::rawbytes::from_os;

/// Retrieves environment variables from the host process, as shell text.
pub(crate) fn get_host_env_vars() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os().map(|(name, value)| (from_os(name), from_os(value)))
}
