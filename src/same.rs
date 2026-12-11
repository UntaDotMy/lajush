//! Notes for output an agent has already been sent.
//!
//! The command runs (or is answered from [`crate::cache`]) as usual. When it finishes with the same status
//! and the same output that the same command line in the same folder gave
//! last time, and that output is at least [`crate::config::Config::same_min`]
//! bytes, the reply carries a one-line note in its place: when it was given,
//! and a file holding it with the command that prints it. The note stands
//! alone, so a reader that never saw the first reply (another agent on the
//! same server, or one whose context was compacted) still gets the output.
//! A cut stream counts as the same only when both files hold all of it and
//! their bytes are equal.
//!
//! When the stdout differs instead, neither was cut, and the lines that
//! changed (with [`DELTA_CONTEXT`] lines around each, as unified-diff
//! hunks) are under half of it, the reply carries those lines under a line
//! naming a file that holds all of it ([`crate::config::Config::delta`]).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use crate::output::{self, KeptFile, OutputFiles};
use crate::session::{Outcome, Status};

/// Most commands remembered.
const ENTRIES: usize = 64;

/// Most output bytes remembered, over all commands.
const BYTES: usize = 4 * 1024 * 1024;

/// Lines of context around each change a changed output is sent as.
const DELTA_CONTEXT: usize = 2;

/// A note standing for output sent before.
#[derive(Debug, PartialEq, Eq)]
pub struct Note {
    pub text: String,
    /// The note's files hold stderr too; else stderr is sent as usual.
    pub covers_stderr: bool,
    /// The note holds the lines that changed, not a pointer to output sent before.
    pub delta: bool,
}

/// One stream as a reply gave it: its text, and its file when it was cut.
#[derive(Clone)]
struct Stream {
    text: String,
    file: Option<KeptFile>,
}

impl Stream {
    fn of(text: &str, file: Option<&KeptFile>) -> Self {
        Self { text: text.to_owned(), file: file.cloned() }
    }

    /// Whether `self` and `other` hold the same bytes: the text of a stream
    /// that was not cut, all of the file of one that was.
    fn same_as(&self, other: &Self) -> bool {
        match (&self.file, &other.file) {
            (None, None) => self.text == other.text,
            (Some(a), Some(b)) => a.whole && b.whole && same_bytes(&a.path, &b.path),
            _ => false,
        }
    }
}

/// What a command gave last time.
struct Last {
    command: String,
    cwd: Option<String>,
    exit: u8,
    stdout: Stream,
    stderr: Stream,
    at: Instant,
    /// The file a note named for this output, when it was not cut.
    note_file: Option<PathBuf>,
}

impl Last {
    fn size(&self) -> usize {
        self.command.len() + self.stdout.text.len() + self.stderr.text.len()
    }
}

/// The outputs commands gave last time, most recent last.
pub struct Same {
    min: Option<usize>,
    /// Send a changed output as the lines that changed.
    delta: bool,
    files: OutputFiles,
    last: Mutex<VecDeque<Last>>,
}

impl Same {
    /// Notes outputs of at least `min` bytes (none when `None`), keeping
    /// their files under `files`.
    pub fn new(min: Option<usize>, delta: bool, files: OutputFiles) -> Self {
        Self { min, delta, files, last: Mutex::new(VecDeque::new()) }
    }

    /// The note to send instead of `outcome`'s output, if the same command in
    /// the same folder gave the same output last time; remembers `outcome`
    /// either way.
    pub fn note(&self, command: &str, cwd: Option<&str>, outcome: &Outcome) -> Option<Note> {
        let min = self.min?;
        let previous = {
            let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
            let found = last.iter().position(|l| l.command == command && l.cwd.as_deref() == cwd);
            found.and_then(|i| last.remove(i))
        };
        let Status::Done { exit } = outcome.status else { return None };
        let stdout = Stream::of(&outcome.stdout, outcome.stdout_file.as_ref());
        let stderr = Stream::of(&outcome.stderr, outcome.stderr_file.as_ref());
        let size = outcome.stdout.len() + outcome.stderr.len();
        // Files are compared without the lock held.
        let same = previous.as_ref().is_some_and(|p| p.exit == exit && p.stdout.same_as(&stdout) && p.stderr.same_as(&stderr));
        let mut entry =
            Last { command: command.to_owned(), cwd: cwd.map(str::to_owned), exit, stdout, stderr, at: Instant::now(), note_file: None };
        let note = match previous {
            Some(p) if same && size >= min => {
                entry.at = p.at;
                entry.note_file = p.note_file.filter(|f| f.exists());
                self.write_note(outcome, &mut entry)
            }
            Some(p) if self.delta && !same && outcome.stdout.len() >= min => self.delta_note(&p, outcome),
            _ => None,
        };
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        last.push_back(entry);
        let mut bytes: usize = last.iter().map(Last::size).sum();
        while last.len() > ENTRIES || bytes > BYTES {
            let Some(old) = last.pop_front() else { break };
            bytes -= old.size();
        }
        note
    }

    /// The lines of `outcome`'s stdout that changed since `previous` gave
    /// its own, under a line naming a file that holds all of it; `None` when
    /// either stdout was cut, they are the same, or the changed lines with
    /// their context are not under half of it.
    fn delta_note(&self, previous: &Last, outcome: &Outcome) -> Option<Note> {
        if previous.stdout.file.is_some() || outcome.stdout_file.is_some() || previous.stdout.text == outcome.stdout {
            return None;
        }
        let hunks = crate::diff::unified_hunks(previous.stdout.text.as_bytes(), outcome.stdout.as_bytes(), DELTA_CONTEXT);
        if hunks.is_empty() || hunks.len() * 2 >= outcome.stdout.len() {
            return None;
        }
        let path = output::slashed(&output::keep_text(&self.files, &outcome.stdout).ok()?);
        let (ago, lines) = (previous.at.elapsed().as_secs(), outcome.stdout.lines().count());
        let mut text = format!(
            "[stdout changed since this command ran in this folder {ago} s ago; all {lines} lines are in \"{path}\" (cat \"{path}\"); \
             the lines that changed:]\n"
        );
        text.push_str(&String::from_utf8_lossy(&hunks));
        Some(Note { text, covers_stderr: false, delta: true })
    }

    /// The note for `outcome`, first given at `entry.at`, naming the files
    /// that hold it; makes `entry.note_file` when no stream was cut.
    fn write_note(&self, outcome: &Outcome, entry: &mut Last) -> Option<Note> {
        let ago = entry.at.elapsed().as_secs();
        let head = format!("[same output as this command gave in this folder {ago} s ago");
        if outcome.stdout_file.is_some() || outcome.stderr_file.is_some() {
            let mut text = head;
            let mut sep = ';';
            for (name, file) in [("stdout", &outcome.stdout_file), ("stderr", &outcome.stderr_file)] {
                if let Some(file) = file {
                    let path = output::slashed(&file.path);
                    text.push_str(&format!("{sep} all of its {name} is in \"{path}\""));
                    sep = ',';
                }
            }
            text.push(']');
            // A stream that was not cut is sent as usual.
            let stdout_kept = outcome.stdout_file.is_some() || outcome.stdout.is_empty();
            if !stdout_kept {
                return None;
            }
            return Some(Note { text, covers_stderr: outcome.stderr_file.is_some(), delta: false });
        }
        let mut all = outcome.stdout.clone();
        if !outcome.stderr.is_empty() {
            if !all.is_empty() && !all.ends_with('\n') {
                all.push('\n');
            }
            all.push_str("[stderr]\n");
            all.push_str(&outcome.stderr);
        }
        if entry.note_file.is_none() {
            entry.note_file = output::keep_text(&self.files, &all).ok();
        }
        let path = output::slashed(entry.note_file.as_ref()?);
        let (lines, bytes, read) = (all.lines().count(), all.len(), format!("cat \"{path}\""));
        Some(Note { text: format!("{head}: {lines} lines, {bytes} bytes, in \"{path}\" ({read})]"), covers_stderr: true, delta: false })
    }
}

/// Whether files `a` and `b` hold the same bytes; sizes first.
fn same_bytes(a: &Path, b: &Path) -> bool {
    let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).ok();
    if size(a).is_none() || size(a) != size(b) {
        return false;
    }
    match (std::fs::read(a), std::fs::read(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}
