//! `lajush run` and `lajush run_batch` on the command line: the MCP tools'
//! worker, output cap and summaries (see [`crate::mcp`]), for a caller that
//! runs lajush as a program.
//!
//! The command runs in a worker process of its own ([`Session::single`]),
//! so a command that ends its shell (`kill -9 $$`) ends the worker, not
//! lajush, and everything the command started ends when lajush does: nothing
//! is left running. `run` passes its own standard input on to the command;
//! `run_batch` gives its commands none, as the MCP tools do.
//!
//! Each output stream is kept to a cap: past it the first and last lines
//! stay, with a line naming the lines cut and the file holding all of them
//! ([`crate::output`]). Files older than a day are removed when lajush next
//! runs. `--cap 0` runs the command in this process instead, with this
//! process's own streams, uncut, as earlier releases did.

use std::io::Write;
use std::sync::Mutex;
use std::time::Instant;

use crate::config::{CallTimeout, Config};
use crate::mcp::{MIN_BATCH_SHARE, Slot, exited_zero, render_batch};
use crate::output;
use crate::session::{Outcome, Session, Status, WorkerProgram};

/// `lajush run --help`.
pub const RUN_HELP: &str = "usage: lajush run [option]... [--] <command>
       lajush run [option]... --file <path>
Runs a bash command line in a fresh shell and exits with its status.

  --cwd <dir>         run the command in <dir>
  --cap <bytes>       keep at most this much of stdout and of stderr each; past it
                      the first and last lines stay, with a line naming the file
                      that holds all of them (default: LAJUSH_OUTPUT_CAP, 4096).
                      0 keeps everything and runs the command in this process
  --timeout-ms <ms>   stop the command and everything it started after <ms>
                      milliseconds (default: one day)
  --file <path>       read the command line from <path> ('-': standard input),
                      for one longer than the system lets an argument be
  --help              show this text

The command gets this program's standard input. Exit status: the command's;
124 when it timed out; 125 when it could not run; 137 when its shell was killed.";

/// `lajush run_batch --help`.
pub const BATCH_HELP: &str = "usage: lajush run_batch [option]... [--] <command>...
       lajush run_batch [option]... --file <path>
Runs several bash command lines side by side, each in its own fresh shell,
and prints each one's part in the order given ([n] command, output, status),
then a [batch: ...] summary.

  --cwd <dir>         run the commands in <dir>
  --cap <bytes>       share twice this much of output among the commands (each
                      keeps at least 2048 bytes; default: LAJUSH_OUTPUT_CAP)
  --timeout-ms <ms>   stop each command after <ms> milliseconds (default: one day)
  --file <path>       read the commands from <path>, one per line ('-': standard
                      input); blank lines are skipped
  --help              show this text

The commands get no standard input. Exit status: 0 when every command exited 0,
else 1; 2 for a usage error.";

/// What `run` or `run_batch` was asked to do.
#[derive(Debug, Default, PartialEq, Eq)]
struct Args {
    cwd: Option<String>,
    cap: Option<usize>,
    timeout: Option<CallTimeout>,
    file: Option<String>,
    commands: Vec<String>,
    help: bool,
}

/// Reads the options before the command; the rest are commands.
fn parse(args: &[&str]) -> Result<Args, String> {
    let mut out = Args::default();
    let mut i = 0;
    while let Some(&arg) = args.get(i) {
        i += 1;
        if arg == "--" {
            break;
        }
        if !arg.starts_with("--") {
            i -= 1;
            break;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        if name == "--help" && inline.is_none() {
            out.help = true;
            continue;
        }
        let value = match inline {
            Some(v) => v.to_owned(),
            None => {
                let v = args.get(i).ok_or_else(|| format!("{name} needs a value"))?;
                i += 1;
                (*v).to_owned()
            }
        };
        match name {
            "--cwd" => out.cwd = Some(value),
            "--cap" => out.cap = Some(value.parse().map_err(|_| format!("--cap must be a number of bytes, not {value:?}"))?),
            "--timeout-ms" => {
                let ms = value.parse().map_err(|_| format!("--timeout-ms must be a whole number of milliseconds, not {value:?}"))?;
                out.timeout = Some(CallTimeout::from_millis("--timeout-ms", ms).map_err(|e| e.0)?);
            }
            "--file" => out.file = Some(value),
            _ => return Err(format!("unknown option {name}")),
        }
    }
    out.commands = args[i..].iter().map(|s| (*s).to_owned()).collect();
    Ok(out)
}

/// The text `--file` names: a file, or standard input for `-`.
fn read_file(path: &str) -> Result<String, String> {
    let bytes = if path == "-" {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut std::io::stdin(), &mut bytes).map(|_| bytes)
    } else {
        std::fs::read(path)
    };
    let bytes = bytes.map_err(|e| format!("cannot read {path}: {e}"))?;
    String::from_utf8(bytes).map_err(|_| format!("{path} is not UTF-8 text"))
}

/// The settings, the worker program and the output folder swept, or the
/// status to exit with.
fn prepare() -> Result<(Config, WorkerProgram), u8> {
    let config = Config::from_env().map_err(|e| {
        eprintln!("lajush: {}", e.0);
        2
    })?;
    let program = WorkerProgram::this_exe().map_err(|e| {
        eprintln!("lajush: cannot find this program: {e}");
        125
    })?;
    output::sweep(&config.output_files.dir);
    Ok((config, program))
}

fn usage(message: &str, help: &str) -> u8 {
    eprintln!("lajush: {message}\n{help}");
    2
}

/// `lajush run`; returns the exit status.
pub fn run(args: &[&str]) -> u8 {
    let args = match parse(args) {
        Ok(a) => a,
        Err(e) => return usage(&e, RUN_HELP),
    };
    if args.help {
        println!("{RUN_HELP}");
        return 0;
    }
    let command = match (&args.file, args.commands.as_slice()) {
        (Some(path), []) => match read_file(path) {
            Ok(text) => text,
            Err(e) => {
                eprintln!("lajush: {e}");
                return 125;
            }
        },
        (None, [command]) => command.clone(),
        _ => return usage("give one command, or --file", RUN_HELP),
    };
    if args.cap == Some(0) {
        if let Some(dir) = &args.cwd
            && let Err(e) = std::env::set_current_dir(dir)
        {
            eprintln!("lajush: cannot use {dir} as the working directory: {e}");
            return 125;
        }
        return crate::engine::run(&command);
    }
    let (config, mut program) = match prepare() {
        Ok(p) => p,
        Err(code) => return code,
    };
    let cap = args.cap.unwrap_or(config.output_cap);
    // Standard input is passed on unless --file - has read it.
    let stdin = if args.file.as_deref() == Some("-") { None } else { crate::job::inheritable_stdin().ok() };
    if let Some((_, raw)) = &stdin {
        program.envs.push((crate::worker::STDIN_VAR.into(), raw.to_string().into()));
    }
    let mut session = Session::single(config, program);
    let outcome = session.run_capped(&command, args.cwd.as_deref(), Some(args.timeout.unwrap_or(MAX_TIMEOUT_CALL)), None, cap);
    // Ends everything the command left running.
    drop(session);
    drop(stdin);
    print_outcome(&outcome)
}

/// The longest a command runs on the command line unless told otherwise.
const MAX_TIMEOUT_CALL: CallTimeout = CallTimeout::MAX;

/// Writes a call's output to this process's own streams, and says how it
/// ended when the command did not end by itself; returns the exit status.
fn print_outcome(outcome: &Outcome) -> u8 {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(outcome.stdout.as_bytes());
    let _ = out.flush();
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(outcome.stderr.as_bytes());
    let ms = outcome.elapsed.as_millis();
    match &outcome.status {
        Status::Done { exit } => *exit,
        Status::Background { exit } => {
            let _ = writeln!(err, "lajush: work the command left running was stopped");
            *exit
        }
        Status::Timeout => {
            let _ = writeln!(err, "lajush: timed out after {ms} ms");
            124
        }
        Status::Cancelled => 130,
        Status::WorkerDied => {
            let _ = writeln!(err, "lajush: the shell process died after {ms} ms");
            137
        }
        Status::Error(message) => {
            let _ = writeln!(err, "lajush: {message}");
            125
        }
    }
}

/// `lajush run_batch`; returns the exit status.
pub fn run_batch(args: &[&str]) -> u8 {
    let args = match parse(args) {
        Ok(a) => a,
        Err(e) => return usage(&e, BATCH_HELP),
    };
    if args.help {
        println!("{BATCH_HELP}");
        return 0;
    }
    let commands: Vec<String> = match (&args.file, args.commands.is_empty()) {
        (Some(path), true) => match read_file(path) {
            Ok(text) => text.lines().filter(|l| !l.trim().is_empty()).map(str::to_owned).collect(),
            Err(e) => {
                eprintln!("lajush: {e}");
                return 2;
            }
        },
        (None, false) => args.commands.clone(),
        _ => return usage("give the commands, or --file", BATCH_HELP),
    };
    if commands.is_empty() {
        return usage("the file names no command", BATCH_HELP);
    }
    let (config, program) = match prepare() {
        Ok(p) => p,
        Err(code) => return code,
    };
    let cap = args.cap.unwrap_or(config.output_cap).max(1);
    let share = (cap.saturating_mul(2) / commands.len()).max(MIN_BATCH_SHARE);
    let timeout = Some(args.timeout.unwrap_or(MAX_TIMEOUT_CALL));
    let start = Instant::now();
    let outcomes: Mutex<Vec<Option<Outcome>>> = Mutex::new((0..commands.len()).map(|_| None).collect());
    std::thread::scope(|scope| {
        for (i, command) in commands.iter().enumerate() {
            let (config, program, outcomes, cwd) = (config.clone(), program.clone(), &outcomes, args.cwd.as_deref());
            scope.spawn(move || {
                let mut session = Session::single(config, program);
                let outcome = session.run_capped(command, cwd, timeout, None, share);
                drop(session);
                outcomes.lock().unwrap_or_else(std::sync::PoisonError::into_inner)[i] = Some(outcome);
            });
        }
    });
    let outcomes = outcomes.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    let slots: Vec<Slot> =
        outcomes.iter().map(|o| if o.as_ref().is_some_and(|o| exited_zero(&o.status)) { Slot::Ok } else { Slot::Failed }).collect();
    let notes: Vec<_> = (0..commands.len()).map(|_| None).collect();
    let (text, _) = render_batch(&commands, &outcomes, &slots, &notes, start.elapsed().as_millis());
    println!("{text}");
    u8::from(slots.iter().any(|s| *s != Slot::Ok))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MAX_TIMEOUT;

    #[test]
    fn options_come_before_the_command() {
        let a = parse(&["--cwd", "/tmp", "--cap=100", "--timeout-ms", "5", "echo --cap"]).unwrap();
        assert_eq!((a.cwd.as_deref(), a.cap, a.commands), (Some("/tmp"), Some(100), vec!["echo --cap".to_owned()]));
        assert_eq!(a.timeout.map(CallTimeout::get), Some(std::time::Duration::from_millis(5)));
        assert_eq!(parse(&["--", "--help"]).unwrap().commands, ["--help"]);
        assert!(parse(&["--help"]).unwrap().help);
        assert!(parse(&["--cap", "x", "true"]).unwrap_err().contains("--cap"));
        assert!(parse(&["--cwd"]).unwrap_err().contains("needs a value"));
        assert!(parse(&["--nope", "true"]).unwrap_err().contains("unknown option"));
        assert!(parse(&["--timeout-ms", "0", "true"]).is_err());
        assert_eq!(parse(&["a", "--cwd", "b"]).unwrap().commands, ["a", "--cwd", "b"]);
    }

    #[test]
    fn the_default_limit_is_the_longest_one() {
        assert_eq!(MAX_TIMEOUT_CALL.get(), MAX_TIMEOUT);
    }
}
