//! `lajush mcp` with `LAJUSH_RELAY=on`: a relay between the client and a
//! core of its own, a child `lajush core` that does the work.
//!
//! The relay passes every line through unchanged. Once a later program waits
//! beside this one (where [`crate::update::staged`] leaves a checked
//! download), the next request that comes while no request waits for its
//! reply goes to a new core, run from a copy of that program: the copy is
//! never renamed, so it stays the new core's own program file and the
//! workers the core starts are of its own release. The new core is first
//! told what the client said when it started (`initialize`, whose reply the
//! relay keeps, and `notifications/initialized`). The earlier core stays,
//! idle, until the relay ends, so the files its replies named stay readable
//! and work it left running goes on. A core that does not answer
//! `initialize` within `LAJUSH_READY_MS` is passed over and the running one
//! stays. An update that waits already when the relay starts (another
//! session's program kept it from its place) is moved to on `initialize`,
//! the new core's answer going to the client.
//!
//! Every core is in a job that ends it with the relay. When the client's
//! input ends, the relay ends the cores' input, waits for them, removes the
//! copies and ends with the status of the core it last used.

use crate::config::Config;
use crate::job::Job;
use serde_json::Value;
use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Write};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// What comes between a program's stem and the relay's process id in the
/// name of a copy a core runs from: `lajush.core-1234-1.exe` (no `.exe` on Unix).
const COPY: &str = ".core-";

/// One core: a child `lajush core`.
struct Core {
    process: Child,
    input: ChildStdin,
    /// The copy of a program it runs from, removed once it has ended.
    copy: Option<PathBuf>,
    output: JoinHandle<()>,
}

/// What the relay's threads share.
#[derive(Default)]
struct State {
    /// The ids of the client's requests that no core has answered yet.
    pending: HashSet<String>,
    /// The core the client's lines go to, by its place among the cores.
    current: Option<usize>,
    /// A new core's `initialize`: the core, the request's id and where its
    /// reply goes, instead of to the client.
    held: Option<(usize, String, Sender<Value>)>,
    /// Whether the client's input has ended, so the cores end too.
    ending: bool,
}

type Shared = Arc<Mutex<State>>;

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the client said when it started, said again to a new core.
#[derive(Default)]
struct Start {
    /// The `initialize` request and its id.
    initialize: Option<(Vec<u8>, String)>,
    initialized: Option<Vec<u8>>,
}

/// The relay: its cores and what it knows of the client and the updates.
struct Relay {
    /// This program: what the first core runs unless an update waits.
    program: PathBuf,
    job: Job,
    shared: Shared,
    /// How long a new core may take to answer `initialize`.
    ready: Duration,
    cores: Vec<Core>,
    /// The updates looked at already.
    known: Known,
    /// How many copies this relay has made; the next copy's number.
    made: usize,
    said: Start,
}

/// Relays this process's stdin and stdout to a core of its own until stdin
/// ends; returns the status to end with.
pub fn main(config: &Config) -> u8 {
    let program = match crate::self_exe::path() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("lajush: cannot find this program: {e}");
            return 1;
        }
    };
    remove_stale_copies(&program);
    let job = match Job::new() {
        Ok(j) => j,
        Err(e) => {
            eprintln!("lajush: cannot make a job for the core: {e}");
            return 1;
        }
    };
    let shared = Shared::default();
    let ready = config.ready;
    let mut relay = Relay { program, job, shared, ready, cores: Vec::new(), known: Known::default(), made: 0, said: Start::default() };
    match start(&relay.program, None, 0, &relay.job, &relay.shared) {
        Ok(core) => {
            relay.cores.push(core);
            lock(&relay.shared).current = Some(0);
        }
        Err(e) => {
            eprintln!("lajush: cannot start a core: {e}");
            return 1;
        }
    }
    let mut stdin = io::stdin().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        if !matches!(stdin.read_until(b'\n', &mut line), Ok(n) if n > 0) {
            break;
        }
        if !line.ends_with(b"\n") {
            line.push(b'\n');
        }
        relay.pass(&line);
    }
    relay.end()
}

impl Relay {
    /// Passes one line of the client's to the current core, after moving to
    /// a new update if the line is a request and no request waits.
    fn pass(&mut self, line: &[u8]) {
        let message: Value = serde_json::from_slice(line).unwrap_or(Value::Null);
        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id").filter(|_| method.is_some()).map(Value::to_string);
        match (method, &id) {
            (Some("initialize"), Some(id)) => self.said.initialize = Some((line.to_vec(), id.clone())),
            (Some("notifications/initialized"), _) => self.said.initialized = Some(line.to_vec()),
            // A cancelled request may get no reply.
            (Some("notifications/cancelled"), _) => {
                if let Some(cancelled) = message.get("params").and_then(|p| p.get("requestId")) {
                    lock(&self.shared).pending.remove(&cancelled.to_string());
                }
            }
            _ => {}
        }
        let idle = id.is_some() && lock(&self.shared).pending.is_empty();
        // A core moved to on `initialize` has answered it already, to the client.
        if idle
            && let Some(greeting) = self.move_to_update()
            && method == Some("initialize")
        {
            let _state = lock(&self.shared);
            let mut stdout = io::stdout().lock();
            let _ = writeln!(stdout, "{greeting}").and_then(|()| stdout.flush());
            return;
        }
        let mut state = lock(&self.shared);
        if let Some(id) = id {
            state.pending.insert(id);
        }
        let Some(current) = state.current else { return };
        drop(state);
        let input = &mut self.cores[current].input;
        // A core that has gone is seen to by its output's thread.
        let _ = input.write_all(line).and_then(|()| input.flush());
    }

    /// Moves to the update waiting beside the program, if there is one not
    /// looked at yet and the client has said `initialize`, which the new
    /// core answers; returns that answer. A core that cannot start or
    /// answer is left, with the update, and the running core stays.
    fn move_to_update(&mut self) -> Option<Value> {
        self.said.initialize.as_ref()?;
        let update = new_update(&self.program, &mut self.known)?;
        match self.start_copy(&update) {
            Ok((core, greeting)) => {
                self.cores.push(core);
                lock(&self.shared).current = Some(self.cores.len() - 1);
                Some(greeting)
            }
            Err(e) => {
                eprintln!("lajush: cannot move to {}: {e}", update.display());
                None
            }
        }
    }

    /// A new core run from a copy of `update`, told what the client said
    /// when it started, and its answer to `initialize`.
    fn start_copy(&mut self, update: &Path) -> io::Result<(Core, Value)> {
        self.made += 1;
        let stem = self.program.file_stem().unwrap_or_default().to_string_lossy();
        let copy = self.program.with_file_name(format!("{stem}{COPY}{}-{}{}", std::process::id(), self.made, std::env::consts::EXE_SUFFIX));
        std::fs::copy(update, &copy)?;
        let place = self.cores.len();
        let mut core = match start(&copy, Some(copy.clone()), place, &self.job, &self.shared) {
            Ok(core) => core,
            Err(e) => {
                let _ = std::fs::remove_file(&copy);
                return Err(e);
            }
        };
        match greet(&mut core, &self.said, place, &self.shared, self.ready) {
            Ok(greeting) => Ok((core, greeting)),
            Err(e) => {
                lock(&self.shared).held = None;
                let _ = core.process.kill();
                let _ = core.process.wait();
                let _ = std::fs::remove_file(&copy);
                Err(e)
            }
        }
    }

    /// Ends every core and removes the copies; returns the status of the
    /// core last used.
    fn end(self) -> u8 {
        let current = {
            let mut state = lock(&self.shared);
            state.ending = true;
            state.current
        };
        let (mut status, mut copies) = (1, Vec::new());
        for (place, core) in self.cores.into_iter().enumerate() {
            let Core { mut process, input, copy, output } = core;
            drop(input);
            let code = process.wait().ok().and_then(|s| s.code());
            let _ = output.join();
            if Some(place) == current {
                status = code.and_then(|c| u8::try_from(c).ok()).unwrap_or(1);
            }
            copies.extend(copy);
        }
        // What the cores started ends with them; the copies are free once it has.
        let _ = self.job.terminate(0);
        let until = Instant::now() + self.ready;
        while self.job.active_processes().is_ok_and(|n| n > 0) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        // On Windows a program's file can stay open for a moment after its
        // last process ended (its image going away, a virus scanner reading
        // a new program): try again until the same deadline. A copy still
        // left is removed by the next relay (remove_stale_copies).
        for copy in copies {
            while std::fs::remove_file(&copy).is_err() && copy.exists() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        status
    }
}

/// The updates a relay has looked at.
#[derive(Default)]
struct Known {
    /// By write time and length: a file seen so is not read again.
    seen: HashSet<(SystemTime, u64)>,
    /// By content (SHA-256): the same release downloaded again, or the
    /// program itself, starts no new core.
    contents: HashSet<String>,
    /// Whether the program's own content is in `contents` yet.
    program_read: bool,
}

/// The update waiting beside `program`, unless there is none or one with
/// its content was looked at already (or is the program itself).
fn new_update(program: &Path, known: &mut Known) -> Option<PathBuf> {
    let update = crate::update::staged(program);
    let meta = std::fs::metadata(&update).ok()?;
    if !known.seen.insert((meta.modified().ok()?, meta.len())) {
        return None;
    }
    if !known.program_read {
        known.program_read = true;
        if let Ok(bytes) = std::fs::read(program) {
            known.contents.insert(crate::update::sha256_hex(&bytes));
        }
    }
    let bytes = std::fs::read(&update).ok()?;
    known.contents.insert(crate::update::sha256_hex(&bytes)).then_some(update)
}

/// Says to a new core what the client said when it started, keeping the
/// reply to `initialize` from the client: it is returned.
fn greet(core: &mut Core, said: &Start, place: usize, shared: &Shared, ready: Duration) -> io::Result<Value> {
    let Some((line, id)) = &said.initialize else { return Err(io::Error::other("the client has not said initialize")) };
    let (tx, rx) = channel();
    lock(shared).held = Some((place, id.clone(), tx));
    core.input.write_all(line)?;
    core.input.flush()?;
    let reply = rx.recv_timeout(ready).map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "no reply to initialize"))?;
    if reply.get("result").is_none() {
        return Err(io::Error::other(format!("initialize: {reply}")));
    }
    if let Some(line) = &said.initialized {
        core.input.write_all(line)?;
        core.input.flush()?;
    }
    Ok(reply)
}

/// Starts core number `place` from `program`, in `job`, its output passed on.
fn start(program: &Path, copy: Option<PathBuf>, place: usize, job: &Job, shared: &Shared) -> io::Result<Core> {
    let mut command = Command::new(program);
    command.arg("core").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    #[cfg(unix)]
    crate::job::prepare(&mut command);
    let mut process = command.spawn()?;
    if let Err(e) = job.assign(&process) {
        let _ = process.kill();
        let _ = process.wait();
        return Err(e);
    }
    let (Some(input), Some(out)) = (process.stdin.take(), process.stdout.take()) else {
        return Err(io::Error::other("the core has no pipes"));
    };
    let shared = shared.clone();
    let output = std::thread::spawn(move || pass_on(out, place, &shared));
    Ok(Core { process, input, copy, output })
}

/// Passes core number `place`'s lines to the client: replies to the
/// client's requests, and anything else while it is the current core.
fn pass_on(out: ChildStdout, place: usize, shared: &Shared) {
    let mut reader = BufReader::new(out);
    let mut line = Vec::new();
    loop {
        line.clear();
        if !matches!(reader.read_until(b'\n', &mut line), Ok(n) if n > 0) {
            break;
        }
        let message: Value = serde_json::from_slice(&line).unwrap_or(Value::Null);
        let reply = message.get("id").filter(|_| message.get("method").is_none()).map(Value::to_string);
        let mut state = lock(shared);
        let current = state.current == Some(place);
        if let Some(id) = reply {
            if state.held.as_ref().is_some_and(|(core, held, _)| *core == place && *held == id) {
                if let Some((_, _, tx)) = state.held.take() {
                    let _ = tx.send(message);
                }
                continue;
            }
            if !state.pending.remove(&id) && !current {
                continue;
            }
        } else if !current {
            continue;
        }
        // Written with the state held, so a reply leaves `pending` and
        // reaches the client in one step.
        let mut stdout = io::stdout().lock();
        let _ = stdout.write_all(&line).and_then(|()| stdout.flush());
    }
    let state = lock(shared);
    if state.current == Some(place) && !state.ending {
        eprintln!("lajush: the core ended");
        std::process::exit(1);
    }
}

/// Removes the copies left beside `program` by relays that have ended.
fn remove_stale_copies(program: &Path) {
    let (Some(dir), Some(stem)) = (program.parent(), program.file_stem()) else { return };
    let prefix = format!("{}{COPY}", stem.to_string_lossy()).to_lowercase();
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        let Some(rest) = name.strip_prefix(&prefix) else { continue };
        let owner = rest.split('-').next().and_then(|pid| pid.parse().ok());
        if owner.is_some_and(|pid| !crate::job::process_alive(pid)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An update is moved to once per content: written again with the same
    /// bytes (a new write time) or with the program's own, it is passed over.
    #[test]
    fn an_update_is_known_by_its_content() {
        let dir = std::env::temp_dir().join(format!("lajush_relay_known_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("lajush.bin");
        std::fs::write(&program, b"old").unwrap();
        let staged = crate::update::staged(&program);
        let mut known = Known::default();
        assert_eq!(new_update(&program, &mut known), None, "no update waits");
        let write = |bytes: &[u8], at: u64| {
            std::fs::write(&staged, bytes).unwrap();
            let file = std::fs::File::options().write(true).open(&staged).unwrap();
            file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(at)).unwrap();
        };
        write(b"old", 1);
        assert_eq!(new_update(&program, &mut known), None, "the program itself");
        write(b"new", 2);
        assert_eq!(new_update(&program, &mut known), Some(staged.clone()));
        assert_eq!(new_update(&program, &mut known), None, "looked at already");
        write(b"new", 3);
        assert_eq!(new_update(&program, &mut known), None, "the same bytes downloaded again");
        write(b"newer", 4);
        assert_eq!(new_update(&program, &mut known), Some(staged.clone()));
        let _ = std::fs::remove_dir_all(dir);
    }
}
