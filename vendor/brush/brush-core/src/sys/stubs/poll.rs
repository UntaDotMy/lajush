//! Stub file descriptor polling utilities for platforms without poll support.

use std::time::Duration;

use crate::openfiles::OpenFile;
use crate::reading::InputKind;

/// Stub implementation: reading may wait, but whether it would can't be told.
pub const fn may_wait(_file: &OpenFile) -> bool {
    false
}

/// Stub implementation that always returns an unsupported error.
///
/// Timeout-based reading is not supported on this platform.
pub fn poll_for_input(_file: &OpenFile, _timeout: Duration) -> std::io::Result<bool> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "poll-based timeout is not supported on this platform",
    ))
}

/// Stub implementation: reads, though it may have to wait.
pub fn read_at_once(file: &OpenFile, into: &mut [u8]) -> std::io::Result<usize> {
    std::io::Read::read(&mut file.clone(), into)
}

/// Stub implementation: what is in a pipe can't be looked at.
#[derive(Default)]
pub struct Peeker(());

/// Stub implementation: what is in a pipe can't be looked at.
pub const fn peek(_peeker: &mut Peeker, _file: &OpenFile, _into: &mut [u8]) -> Option<usize> {
    None
}

/// Stub implementation: what a file is can't be told.
pub const fn kind_of(_file: &OpenFile) -> InputKind {
    InputKind::Other
}

/// Stub implementation: a position can't be set.
pub fn step_back(_file: &OpenFile, _count: usize) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}
