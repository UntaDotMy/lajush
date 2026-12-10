//! Answers for read-only commands, kept while the files they name stay as
//! they were.
//!
//! Only a command made of plain words and single-quoted strings, joined by
//! `|`, whose every stage is one of lajush's own read-only built-ins with
//! flags from a short list, and whose every file operand is an existing
//! regular file, is cached: its answer depends on nothing but those files
//! (stdin is empty and nothing is expanded). Anything else runs as usual.
//!
//! An answer is used again only while each file keeps its size, last write
//! time and creation time, checked on every use. An answer is not kept when
//! a file was written within [`FRESH`] of the run (a rewrite inside one
//! clock tick could keep both size and time) or changed while it ran.
//!
//! Identical calls that arrive while one runs wait for it and take its
//! answer; when it keeps none (it failed, was stopped, or its files were
//! fresh), each runs on its own.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::session::{Outcome, Status};

/// How recently a file may have been written for an answer over it to be kept.
pub const FRESH: Duration = Duration::from_secs(2);

/// Most answers kept.
const ENTRIES: usize = 256;

/// Most answer bytes kept, over all answers.
const BYTES: usize = 8 * 1024 * 1024;

/// How often a waiting call looks at its cancel flag.
const WAIT_POLL: Duration = Duration::from_millis(20);

/// What identifies a file's content without reading it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    created: SystemTime,
}

fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    if !m.is_file() {
        return None;
    }
    Some(Stamp { len: m.len(), modified: m.modified().ok()?, created: m.created().ok()? })
}

/// A command line and the folder it runs in.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Key {
    command: String,
    cwd: PathBuf,
}

struct Entry {
    key: Key,
    files: Vec<(PathBuf, Stamp)>,
    outcome: Outcome,
}

impl Entry {
    fn size(&self) -> usize {
        self.key.command.len() + self.outcome.stdout.len() + self.outcome.stderr.len()
    }
}

#[derive(Default)]
struct Table {
    entries: VecDeque<Entry>,
    running: Vec<Key>,
}

/// Kept answers, and the cacheable commands running now.
pub struct Cache {
    on: bool,
    table: Mutex<Table>,
    done: Condvar,
}

impl Cache {
    /// A cache that keeps answers when `on`.
    pub fn new(on: bool) -> Self {
        Self { on, table: Mutex::new(Table::default()), done: Condvar::new() }
    }

    fn table(&self) -> MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The answer to `command` in `cwd` (the server's folder when `None`):
    /// a kept one still valid, marked cached, or else `run`'s.
    pub fn answer(&self, command: &str, cwd: Option<&str>, cancel: &AtomicBool, run: impl FnOnce() -> Outcome) -> Outcome {
        let Some((key, files)) = self.plan(command, cwd) else { return run() };
        let start = Instant::now();
        let mut table = self.table();
        loop {
            if let Some(found) = valid(&mut table, &key) {
                return Outcome { cached: true, elapsed: start.elapsed(), ..found };
            }
            if !table.running.contains(&key) {
                break;
            }
            if cancel.load(Ordering::Acquire) {
                return cancelled(start);
            }
            table = self.done.wait_timeout(table, WAIT_POLL).unwrap_or_else(PoisonError::into_inner).0;
        }
        table.running.push(key.clone());
        drop(table);

        let before: Option<Vec<Stamp>> = files.iter().map(|f| stamp(f)).collect();
        let outcome = run();
        let after: Option<Vec<Stamp>> = files.iter().map(|f| stamp(f)).collect();
        let now = SystemTime::now();
        let keep = matches!(outcome.status, Status::Done { .. })
            && before.is_some()
            && before == after
            && before.iter().flatten().all(|s| now.duration_since(s.modified).is_ok_and(|age| age >= FRESH));

        let mut table = self.table();
        table.running.retain(|k| *k != key);
        if keep && let Some(stamps) = before {
            table.entries.retain(|e| e.key != key);
            table.entries.push_back(Entry { key, files: files.into_iter().zip(stamps).collect(), outcome: outcome.clone() });
            let mut bytes: usize = table.entries.iter().map(Entry::size).sum();
            while table.entries.len() > ENTRIES || bytes > BYTES {
                let Some(old) = table.entries.pop_front() else { break };
                bytes -= old.size();
            }
        }
        drop(table);
        self.done.notify_all();
        outcome
    }

    /// The key and the files `command` reads, if it can be cached.
    fn plan(&self, command: &str, cwd: Option<&str>) -> Option<(Key, Vec<PathBuf>)> {
        if !self.on {
            return None;
        }
        let cwd = match cwd {
            Some(dir) => PathBuf::from(dir),
            None => std::env::current_dir().ok()?,
        };
        if !cwd.is_absolute() || !cwd.is_dir() {
            return None;
        }
        let mut files = Vec::new();
        for stage in stages(command)? {
            for operand in operands(&stage)? {
                let path = cwd.join(&operand);
                std::fs::metadata(&path).ok().filter(std::fs::Metadata::is_file)?;
                files.push(path);
            }
        }
        Some((Key { command: command.to_owned(), cwd }, files))
    }
}

/// The kept answer for `key` while its files are unchanged; drops one that
/// is not.
fn valid(table: &mut Table, key: &Key) -> Option<Outcome> {
    let i = table.entries.iter().position(|e| e.key == *key)?;
    let entry = &table.entries[i];
    if entry.files.iter().all(|(path, was)| stamp(path).as_ref() == Some(was)) {
        let entry = table.entries.remove(i)?;
        let outcome = entry.outcome.clone();
        table.entries.push_back(entry);
        Some(outcome)
    } else {
        table.entries.remove(i);
        None
    }
}

fn cancelled(start: Instant) -> Outcome {
    Outcome {
        stdout: String::new(),
        stderr: String::new(),
        stdout_file: None,
        stderr_file: None,
        status: Status::Cancelled,
        elapsed: start.elapsed(),
        cached: false,
    }
}

/// The stages of a pipeline of plain words and single-quoted strings, or
/// `None` for anything else.
fn stages(command: &str) -> Option<Vec<Vec<String>>> {
    let mut stages = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => {
                if let Some(w) = word.take() {
                    stages.last_mut()?.push(w);
                }
            }
            '|' => {
                if let Some(w) = word.take() {
                    stages.last_mut()?.push(w);
                }
                if stages.last()?.is_empty() {
                    return None;
                }
                stages.push(Vec::new());
            }
            '\'' => {
                let w = word.get_or_insert_with(String::new);
                loop {
                    match chars.next()? {
                        '\'' => break,
                        c => w.push(c),
                    }
                }
            }
            c if c.is_ascii_alphanumeric() || "._-/:=,+%@^".contains(c) => word.get_or_insert_with(String::new).push(c),
            _ => return None,
        }
    }
    if let Some(w) = word.take() {
        stages.last_mut()?.push(w);
    }
    if stages.iter().any(Vec::is_empty) {
        return None;
    }
    Some(stages)
}

/// What a built-in takes: option letters with no value, option letters
/// that take one, and whether its operands are files.
struct Spec {
    flags: &'static str,
    valued: &'static str,
    files: bool,
}

/// The read-only built-ins that can be cached, and what each takes. Options
/// that write a file, follow one, read the clock or randomness, or name a
/// folder are left out, so a command using them is not cached.
fn spec(name: &str) -> Option<Spec> {
    let (flags, valued, files) = match name {
        "cat" => ("nbsAETvet", "", true),
        "head" => ("qv", "nc", true),
        "tail" => ("qv", "nc", true),
        "wc" => ("lwcmL", "", true),
        "grep" => ("nivclLwxFEhHoqs", "emABC", true),
        "sort" => ("nrufbgVhsdiMc", "kt", true),
        "uniq" => ("cdui", "fsw", true),
        "cut" => ("sn", "dfcb", true),
        "tr" => ("cdst", "", false),
        "seq" => ("w", "sf", false),
        "echo" => ("neE", "", false),
        _ => return None,
    };
    Some(Spec { flags, valued, files })
}

/// The file operands of one stage, or `None` when it cannot be cached.
fn operands(stage: &[String]) -> Option<Vec<String>> {
    let (name, args) = stage.split_first()?;
    if name.contains('=') {
        return None;
    }
    if name == "sed" {
        // Only `sed -n 'N[,M]p' FILE...`.
        let [n, script, files @ ..] = args else { return None };
        let lines: Vec<&str> = script.strip_suffix('p')?.split(',').collect();
        let ok = n == "-n" && lines.len() <= 2 && lines.iter().all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_digit()));
        return ok.then(|| files.to_vec()).filter(|f| f.iter().all(|f| !f.starts_with('-')));
    }
    let spec = spec(name)?;
    let mut operands = Vec::new();
    let mut options = true;
    let mut i = 0;
    let mut pattern_given = false;
    while i < args.len() {
        let arg = &args[i];
        i += 1;
        if options && arg == "--" {
            options = false;
        } else if options && arg.len() > 1 && arg.starts_with('-') && name != "echo" {
            if arg.starts_with("--") {
                return None;
            }
            let letters = &arg[1..];
            // `head -5`, `tail -5`.
            if matches!(name.as_str(), "head" | "tail") && letters.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            for (at, letter) in letters.char_indices() {
                if spec.valued.contains(letter) {
                    pattern_given |= name == "grep" && letter == 'e';
                    if at + 1 == letters.len() {
                        args.get(i)?;
                        i += 1;
                    }
                    break;
                }
                if !spec.flags.contains(letter) {
                    return None;
                }
            }
        } else {
            operands.push(arg.clone());
        }
    }
    if !spec.files {
        return Some(Vec::new());
    }
    if name == "grep" && !pattern_given {
        if operands.is_empty() {
            return None;
        }
        operands.remove(0);
    }
    if name == "uniq" && operands.len() > 1 {
        return None;
    }
    if operands.iter().any(|o| o == "-") {
        return None;
    }
    Some(operands)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(command: &str) -> Option<Vec<String>> {
        let mut all = Vec::new();
        for stage in stages(command)? {
            all.extend(operands(&stage)?);
        }
        Some(all)
    }

    #[test]
    fn only_plain_read_only_pipelines_are_planned() {
        let yes: [(&str, &[&str]); 12] = [
            ("cat f", &["f"]),
            ("sort f.txt | uniq -c", &["f.txt"]),
            ("grep -n 'a b' x y", &["x", "y"]),
            ("grep -e a -n x", &["x"]),
            ("head -5 f", &["f"]),
            ("tail -n 1 f", &["f"]),
            ("cut -d, -f1 f | sort -r", &["f"]),
            ("sed -n 2p f", &["f"]),
            ("sed -n '2,5p' f g", &["f", "g"]),
            ("seq 1 5 | tr 1 x", &[]),
            ("echo -n hi", &[]),
            ("wc -l a/b.txt", &["a/b.txt"]),
        ];
        for (command, want) in yes {
            assert_eq!(files(command), Some(want.iter().map(|s| s.to_string()).collect()), "{command}");
        }
        for command in [
            "cat f > g",
            "cat f; cat g",
            "cat $HOME",
            "cat \"f\"",
            "cat f*",
            "cat f && cat g",
            "cat f || cat g",
            "sort -o out f",
            "sort -R f",
            "sort --random-source=f f",
            "tail -f f",
            "grep -r x .",
            "uniq a b",
            "sed -i 2p f",
            "sed -n 2w f",
            "ls",
            "find .",
            "awk 1 f",
            "printf '%(%s)T'",
            "x=1 cat f",
            "cat -",
            "cat f |",
            "| cat f",
            "cat 'f",
            "cat ~/f",
            "findstr x f",
        ] {
            assert_eq!(files(command), None, "{command}");
        }
    }
}
