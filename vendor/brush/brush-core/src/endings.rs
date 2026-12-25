//! How programs, subshells and jobs ended, for what a shell says of those that signals ended.

use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;

use crate::results::ExecutionResult;

/// How a program or a subshell has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ending {
    /// The number of its process, if it had one of its own.
    pub pid: Option<i64>,
    /// Its status.
    pub status: u8,
    /// The signal that ended it, if one did.
    pub signal: Option<i32>,
    /// Whether the system wrote down its memory then.
    pub has_dumped_core: bool,
}

impl Ending {
    /// Returns how what has a result ended.
    ///
    /// # Arguments
    ///
    /// * `result` - The result.
    pub(crate) fn of(result: &ExecutionResult) -> Self {
        Self {
            pid: result.pid,
            status: result.exit_code.into(),
            signal: result.ended_by,
            has_dumped_core: result.has_dumped_core,
        }
    }

    /// Returns what bash calls it.
    pub fn text(&self) -> Cow<'static, str> {
        match (self.signal, self.status) {
            (Some(signal), _) => crate::signals::text_of(signal),
            (None, 0) => "Done".into(),
            (None, status) => std::format!("Exit {status}").into(),
        }
    }
}

/// A command that the shell waited for, or a job in the background, that a signal ended.
#[derive(Clone, Debug)]
pub struct EndedJob {
    /// How each command of its pipeline ended, and the command.
    pub commands: Vec<(Ending, Arc<str>)>,
    /// How the job as a whole did, which is as one of them did.
    pub ending: Ending,
    /// What to call it as a whole; nothing if the signal is no surprise, as `TERM` isn't.
    pub command_line: Option<Arc<str>>,
    /// The folder that a job in the background was started in.
    pub folder: Option<PathBuf>,
}

impl EndedJob {
    /// Returns the signal, and the name of what it ended where that is told.
    pub fn short_text(&self) -> String {
        let core = if self.ending.has_dumped_core {
            " (core dumped)"
        } else {
            ""
        };
        let text = self.ending.text();
        match &self.command_line {
            Some(command) => std::format!("{text}{core}: {command}"),
            None => std::format!("{text}{core}"),
        }
    }
}
