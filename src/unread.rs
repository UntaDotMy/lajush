//! What a program does whose output nobody reads any more, where the shell ignores the signal that would end it (`trap '' PIPE`): it says so, in words of its own, and fails.

use std::io::Write;

use brush_core::signals::Signals;
use brush_core::sys::signal::Signal;
use brush_core::traps::TrapSignal;

/// Whether a program goes on after it wrote to a pipe that nobody reads. @param signals: those of its shell.
pub(crate) fn goes_on(signals: &Signals) -> bool {
    signals.ignores(TrapSignal::Signal(Signal::SIGPIPE))
}

/// Says that nobody reads the output, as the native command does. @param name: the command. @param err: where to. @returns its status.
pub(crate) fn tell(name: &str, err: &mut impl Write) -> u8 {
    let (what, status) = match name {
        "strings" | "rg" => return 0,
        "rev" | "wc" | "column" | "du" => ("write error", 1),
        "head" | "tail" => ("error writing 'standard output': Broken pipe", 1),
        "grep" | "egrep" | "fgrep" | "ls" => ("write error: Broken pipe", 2),
        "diff" => ("standard output: Broken pipe", 2),
        "find" => ("'standard output': Broken pipe\nfind: write error", 1),
        "sort" => ("write failed: 'standard output': Broken pipe\nsort: write error", 2),
        "sed" => ("couldn't flush stdout: Broken pipe", 4),
        "awk" => ("write failure (Broken pipe)", 2),
        "jq" | "yq" => ("error: writing output failed: Broken pipe", 2),
        "tar" => ("-: Cannot write: Broken pipe\ntar: Error is not recoverable: exiting now", 2),
        "gzip" | "gunzip" | "zcat" => ("stdout: Broken pipe", 1),
        _ => ("write error: Broken pipe", 1),
    };
    let name = if matches!(name, "egrep" | "fgrep") { "grep" } else { name };
    let _ = writeln!(err, "{name}: {what}");
    status
}
