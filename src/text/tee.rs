//! In-process `tee`.

use std::io::{self, Write};

use crate::builtin_io::{About, BROKEN_PIPE_STATUS, Failure, maybe_quote, os_error_text, read_some};
use crate::getopt::{Item, Spec, argmatch, scan};
use crate::tool::{Io, broken_pipe, tool};

tool!(Tee, "tee", "copy standard input to files and to standard output", run);

const SPEC: Spec = Spec {
    flags: "aip",
    valued: "",
    long: &[("append", false), ("ignore-interrupts", false), ("output-error", false), ("help", false), ("version", false)],
    optional: &["output-error"],
};

/// What a failed write does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Without an option: a reader that goes ends the command, and anything else is told.
    Usual,
    Warn,
    WarnNoPipe,
    Exit,
    ExitNoPipe,
}

const MODES: [(&str, Mode); 4] =
    [("warn", Mode::Warn), ("warn-nopipe", Mode::WarnNoPipe), ("exit", Mode::Exit), ("exit-nopipe", Mode::ExitNoPipe)];

/// Runs `tee`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let (mut appends, mut mode, mut names) = (false, Mode::Usual, Vec::new());
    for item in scan(args, &SPEC) {
        match item {
            Ok(Item::Short('a', _) | Item::Long("append", _)) => appends = true,
            Ok(Item::Short('i', _) | Item::Long("ignore-interrupts", _)) => {}
            Ok(Item::Short(..) | Item::Long("output-error", None)) => mode = Mode::WarnNoPipe,
            Ok(Item::Long("output-error", Some(word))) => match argmatch("--output-error", &word, &MODES) {
                Ok(chosen) => mode = chosen,
                Err(message) => return io.misused("tee", &message),
            },
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(Item::Long(..)) => return io.say(&format!("tee (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Ok(Item::Operand(name)) => names.push(name),
            Err(message) => return io.misused("tee", &message),
        }
    }
    let is_strict = matches!(mode, Mode::Exit | Mode::ExitNoPipe);
    let mut status = 0;
    let mut files = Vec::with_capacity(names.len());
    for name in names {
        match create(io, &name, appends) {
            Ok(file) => files.push((name, file)),
            Err(e) => {
                io.complain_io("tee", &maybe_quote(&name), &e);
                status = 1;
                if is_strict {
                    return status;
                }
            }
        }
    }
    copy(io, files, mode).unwrap_or_else(|ended| ended).max(status)
}

/// Opens a file that gets a copy. @param io: the command's streams. @param name: the file. @param appends: whether what it holds is kept.
fn create(io: &Io, name: &str, appends: bool) -> io::Result<Box<dyn Write>> {
    if !appends || io.device(name).is_some() {
        return io.create(name);
    }
    let path = io.followed(name);
    Ok(Box::new(std::fs::OpenOptions::new().append(true).create(true).open(&path).about_file(&path)?))
}

/// Copies standard input. @param io: the command's streams. @param files: where to, beside standard output. @param mode: what a failed write does. @returns the status; `Err` where the command ended early.
fn copy(io: &mut Io, mut files: Vec<(String, Box<dyn Write>)>, mode: Mode) -> Result<u8, u8> {
    let mut from = io.take_stdin();
    let mut room = vec![0; 1 << 16];
    let (mut status, mut has_out) = (0, true);
    while has_out || !files.is_empty() {
        let got = match read_some(&mut *from, &mut room) {
            Ok(0) => break,
            Ok(got) => got,
            Err(Failure::Read(e) | Failure::Write(e)) => {
                io.complain("tee", &format!("read error: {}", os_error_text(&e)));
                return Ok(1);
            }
        };
        let piece = &room[..got];
        if has_out && let Err(e) = io.out.write_all(piece).and_then(|()| io.out.flush()) {
            io.let_go();
            has_out = false;
            status = status.max(failed(io, "'standard output'", &e, mode)?);
        }
        let mut left = Vec::with_capacity(files.len());
        for (name, mut file) in files {
            match file.write_all(piece) {
                Ok(()) => left.push((name, file)),
                Err(e) => status = status.max(failed(io, &maybe_quote(&name), &e, mode)?),
            }
        }
        files = left;
    }
    for (name, mut file) in files {
        if let Err(e) = file.flush() {
            io.complain_io("tee", &maybe_quote(&name), &e);
            status = 1;
        }
    }
    Ok(status)
}

/// Tells of a failed write, as the mode wants it. @param io: the command's streams. @param name: where it failed. @param e: the reason. @param mode: the mode. @returns the status; `Err` where the command ends for it.
fn failed(io: &mut Io, name: &str, e: &io::Error, mode: Mode) -> Result<u8, u8> {
    match mode {
        Mode::Usual if broken_pipe(e) => return Err(BROKEN_PIPE_STATUS),
        Mode::WarnNoPipe | Mode::ExitNoPipe if broken_pipe(e) => return Ok(0),
        _ => io.complain_io("tee", name, e),
    }
    if matches!(mode, Mode::Exit | Mode::ExitNoPipe) { Err(1) } else { Ok(1) }
}

const USAGE: &str = "Usage: tee [OPTION]... [FILE]...
Copy standard input to each FILE and to standard output.

  -a, --append               add to the FILEs, do not write them anew
  -i, --ignore-interrupts    go on when interrupted
  -p                         as --output-error=warn-nopipe
      --output-error[=MODE]  what a failed write does
      --help                 display this help and exit
      --version              output version information and exit

MODE is warn (tell of it, go on with the others) or exit (tell of it, end), each
also with -nopipe: then nothing is told of a pipe whose reader went away. Without
the option such a pipe ends the command, and any other failure is told.
";
