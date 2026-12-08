//! In-process `cat`: the common case runs without starting a process.
//!
//! Only plain operands, `-` and `--` run here. Anything else goes to the
//! bundled `cat`, so its options, errors and their wording stay those of the
//! bundled version: any option, and any operand that is not a regular file
//! or is the output file itself (`cat f >> f`). That check is made before
//! anything is written.

use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
use brush_core::commands::{CommandArg, ExecutionContext};
use brush_core::extensions::ShellExtensions;
use brush_core::openfiles::{OpenFile, OpenFiles};
use brush_core::ExecutionResult;
use std::fs::File;
use std::io::{self, Read, Write};

use crate::bundled;

/// Status of the bundled `cat` when its reader closes the pipe early.
const BROKEN_PIPE_STATUS: u8 = 13;

/// Bytes read and written at a time.
const CHUNK: usize = 64 * 1024;

/// The `cat` builtin.
pub struct Cat {
    args: Vec<CommandArg>,
}

impl ParseArgs for Cat {
    fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(match content_type {
            ContentType::ShortDescription => format!("{name} - concatenate files to standard output\n"),
            _ => String::new(),
        })
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.into_args() })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Cat {
    type Error = brush_core::Error;

    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        match plan(&context, &self.args) {
            Some(inputs) => Ok(copy_all(&context, inputs)),
            None => bundled::relaunch(context, self.args).await,
        }
    }
}

enum Input {
    Stdin,
    /// The opened file, and the operand as written for messages.
    File(File, String),
}

/// The inputs to copy, or `None` when the bundled `cat` must run instead.
fn plan<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, args: &[CommandArg]) -> Option<Vec<Input>> {
    let mut operands = Vec::new();
    let mut options_ended = false;
    for arg in args {
        let arg = arg.to_string();
        if !options_ended && arg == "--" {
            options_ended = true;
        } else if !options_ended && arg.starts_with('-') && arg != "-" {
            return None;
        } else {
            operands.push(arg);
        }
    }
    if operands.is_empty() {
        operands.push("-".into());
    }
    let output = regular_file_identity(context.try_fd(OpenFiles::STDOUT_FD));
    let mut inputs = Vec::with_capacity(operands.len());
    for operand in operands {
        if operand == "-" {
            let input = regular_file_identity(context.try_fd(OpenFiles::STDIN_FD));
            if output.is_some() && input == output {
                return None;
            }
            inputs.push(Input::Stdin);
            continue;
        }
        // Opened once here; type and identity come from the open handle.
        let file = File::open(context.shell.absolute_path(&operand)).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        if let Some(out) = &output
            && same_file::Handle::from_file(file.try_clone().ok()?).ok()? == *out
        {
            return None;
        }
        inputs.push(Input::File(file, operand));
    }
    Some(inputs)
}

/// The identity of `file` if it is a regular file; `None` for pipes,
/// consoles and devices.
fn regular_file_identity(file: Option<OpenFile>) -> Option<same_file::Handle> {
    let file = match file? {
        OpenFile::File(f) => f.try_clone().ok()?,
        OpenFile::Stdin(s) => clone_std(s)?,
        OpenFile::Stdout(s) => clone_std(s)?,
        _ => return None,
    };
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    same_file::Handle::from_file(file).ok()
}

#[cfg(windows)]
fn clone_std(handle: impl std::os::windows::io::AsHandle) -> Option<File> {
    handle.as_handle().try_clone_to_owned().ok().map(File::from)
}

#[cfg(unix)]
fn clone_std(fd: impl std::os::fd::AsFd) -> Option<File> {
    fd.as_fd().try_clone_to_owned().ok().map(File::from)
}

/// A failed copy, by side.
enum Failure {
    Read(io::Error),
    Write(io::Error),
}

/// Copies every input to standard output, then flushes it so the output
/// comes before anything the next command writes; returns the status.
fn copy_all<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, inputs: Vec<Input>) -> ExecutionResult {
    let mut out = context.stdout();
    let mut buf = vec![0u8; CHUNK];
    let mut status = 0;
    for input in inputs {
        let (result, name) = match input {
            Input::Stdin => (copy(&mut context.stdin(), &mut out, &mut buf), "-".to_string()),
            Input::File(mut file, name) => (copy(&mut file, &mut out, &mut buf), name),
        };
        match result {
            Ok(()) => {}
            Err(Failure::Write(e)) => return write_failed(context, &e),
            Err(Failure::Read(e)) => {
                let _ = writeln!(context.stderr(), "cat: {name}: {}", describe(&e));
                status = 1;
            }
        }
    }
    match out.flush() {
        Ok(()) => ExecutionResult::new(status),
        Err(e) => write_failed(context, &e),
    }
}

/// The status for a failed write: quiet when the reader went away, as the
/// bundled `cat` is, otherwise reported.
fn write_failed<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, e: &io::Error) -> ExecutionResult {
    if e.kind() == io::ErrorKind::BrokenPipe {
        return ExecutionResult::new(BROKEN_PIPE_STATUS);
    }
    let _ = writeln!(context.stderr(), "cat: write error: {}", describe(e));
    ExecutionResult::new(1)
}

fn copy(from: &mut impl Read, to: &mut impl Write, buf: &mut [u8]) -> Result<(), Failure> {
    loop {
        let n = match from.read(buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Failure::Read(e)),
        };
        to.write_all(&buf[..n]).map_err(Failure::Write)?;
    }
}

/// An I/O error's text without the trailing ` (os error N)`, as the bundled
/// commands print it.
fn describe(e: &io::Error) -> String {
    let text = e.to_string();
    match text.rfind(" (os error ") {
        Some(i) => text[..i].to_string(),
        None => text,
    }
}
