//! Pieces shared by the in-process builtins.

use std::io;

/// Bytes read and written at a time.
pub(crate) const CHUNK: usize = 64 * 1024;

/// An I/O error's text without the trailing ` (os error N)`, as the bundled
/// commands print it.
pub(crate) fn describe(e: &io::Error) -> String {
    let text = e.to_string();
    match text.rfind(" (os error ") {
        Some(i) => text[..i].to_string(),
        None => text,
    }
}
