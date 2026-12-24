//! The relay of `LAJUSH_SHARED=on`: passes a client's lines to the one core that the clients of a user share, and starts that core where none serves its pipe. When the core ends while the client is there, which it does only when it is killed or crashes, what it had not answered is answered with that, and the client's next message goes to a new one.

use std::io::{self, BufRead, Write};
use std::time::{Duration, Instant};

use super::{Shared, Start, greet, lock, lost, pass_on};
use crate::config::Config;
use crate::pipe::PipeWriter;

/// A client of the shared core.
struct Client {
    /// The name of the core's pipe.
    name: String,
    /// How long a core may take to serve.
    ready: Duration,
    /// What each core is told first: where the client runs, and how many calls it may have at once.
    hello: String,
    said: Start,
    shared: Shared,
    /// Where the core reads.
    input: Option<PipeWriter>,
    /// The number of the next connection.
    next: usize,
}

/// Relays this client to the shared core. When standard input ends, so does the connection, as that ends a server. @param config: the settings. @returns the status to end with.
pub(crate) fn main(config: &Config) -> u8 {
    let name = match config.pipe.clone().map_or_else(crate::pipe::default_name, Ok) {
        Ok(name) => name,
        Err(e) => {
            eprintln!("lajush: cannot name the shared core's pipe: {e}");
            return 1;
        }
    };
    let cwd = std::env::current_dir().ok().map(|dir| dir.to_string_lossy().into_owned());
    let mut client = Client {
        name,
        ready: config.ready,
        hello: serde_json::json!({"lajush": "hello", "cwd": cwd, "max_calls": config.max_calls}).to_string(),
        said: Start::default(),
        shared: Shared::default(),
        input: None,
        next: 0,
    };
    if let Err(e) = client.connect(true) {
        eprintln!("lajush: cannot reach the shared core at {}: {e}", client.name);
        return 1;
    }
    let mut stdin = io::stdin().lock();
    let mut line = Vec::new();
    while matches!(stdin.read_until(b'\n', &mut line), Ok(n) if n > 0) {
        if !line.ends_with(b"\n") {
            line.push(b'\n');
        }
        client.pass(&line);
        line.clear();
    }
    // Ending the process closes the pipe: the core cancels this client's calls.
    lock(&client.shared).ending = true;
    0
}

impl Client {
    /// Connects to the core and has it take the client's lines from now on. @param is_first: whether the client's `initialize` is still to come, so that the core gets it as any other message.
    fn connect(&mut self, is_first: bool) -> io::Result<()> {
        let (output, mut input) = connect_or_start(&self.name, self.ready)?.split()?;
        writeln!(input, "{}", self.hello)?;
        let (place, shared) = (self.next, self.shared.clone());
        self.next += 1;
        std::thread::spawn(move || {
            pass_on(output, place, &shared);
            lost(place, &shared);
        });
        if !is_first && self.said.initialize.is_some() {
            greet(&mut input, &self.said, place, &self.shared, self.ready)?;
        }
        self.input = Some(input);
        lock(&self.shared).go_on_with(place);
        Ok(())
    }

    /// Passes one of the client's lines on, to a new core if the last one has ended. @param line: the line.
    fn pass(&mut self, line: &[u8]) {
        let (method, id) = self.said.hear(line, &self.shared);
        if lock(&self.shared).current.is_none()
            && let Err(e) = self.connect(method.as_deref() == Some("initialize"))
        {
            eprintln!("lajush: cannot reach the shared core at {}: {e}", self.name);
        }
        let mut state = lock(&self.shared);
        if let Some(id) = id {
            state.pending.insert(id, method.as_deref() == Some("tools/call"));
        }
        if state.current.is_none() {
            state.answer_all(super::NO_CORE);
            return;
        }
        drop(state);
        // A core that has gone is seen to by its output's thread.
        if let Some(input) = &mut self.input {
            let _ = input.write_all(line).and_then(|()| input.flush());
        }
    }
}

/// A connection to the core at `name`, started if none serves it.
fn connect_or_start(name: &str, ready: Duration) -> io::Result<crate::pipe::Connection> {
    match crate::pipe::connect(name, ready) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        other => return other,
    }
    let (mut core, log) = start_core(name)?;
    let until = Instant::now() + ready;
    let result = loop {
        match crate::pipe::connect(name, until.saturating_duration_since(Instant::now())) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && Instant::now() < until && matches!(core.try_wait(), Ok(None)) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => break other,
        }
    };
    // What the core wrote before it served, or before it ended: only kept
    // to explain a failure. Removed while the core still writes to it.
    let said = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(&log);
    result.map_err(|e| match core.try_wait() {
        Ok(Some(status)) => io::Error::new(e.kind(), format!("{e}; the core ended ({status}): {}", said.trim())),
        _ => e,
    })
}

/// Starts `lajush core <name>`, detached: no stdin or stdout, its program's folder (so no client's folder is held open), and out of this client's process tree (Windows: a hidden console and out of the client's job where the job allows it; Unix: a session of its own), so it outlives the client.
/// Its stderr goes to the file returned. @param name: the core's name.
fn start_core(name: &str) -> io::Result<(std::process::Child, std::path::PathBuf)> {
    use std::process::{Command, Stdio};
    let exe = crate::self_exe::path()?;
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let log = std::env::temp_dir().join(format!("lajush-core-{}-{nanos}.txt", std::process::id()));
    let mut command = Command::new(&exe);
    if let Some(folder) = exe.parent() {
        command.current_dir(folder);
    }
    command
        .args(crate::self_exe::before_arguments(&exe))
        .arg("core")
        .arg(name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log)?);
    #[cfg(windows)]
    let child = {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
        let flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
        // A job that does not allow breaking away refuses the flag.
        match crate::orphans::spawn(command.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB)) {
            Ok(child) => child,
            Err(_) => crate::orphans::spawn(command.creation_flags(flags))?,
        }
    };
    #[cfg(unix)]
    let child = {
        crate::job::prepare(&mut command);
        crate::orphans::spawn(&mut command)?
    };
    Ok((child, log))
}
