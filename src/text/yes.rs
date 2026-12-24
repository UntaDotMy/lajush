//! In-process `yes`.

use std::io::Write;

use crate::getopt::{Item, Spec, scan};
use crate::text::cannot_write;
use crate::tool::{Io, tool};

tool!(Yes, "yes", "write a line again and again", run);

const SPEC: Spec = Spec { flags: "", valued: "", long: &[("help", false), ("version", false)], optional: &[] };

/// How much is written at once.
const ROOM: usize = 1 << 16;

/// Runs `yes`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let mut words = Vec::new();
    for item in scan(args, &SPEC) {
        match item {
            Ok(Item::Operand(word)) => words.push(word),
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(_) => return io.say(&format!("yes (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Err(message) => return io.misused("yes", &message),
        }
    }
    let line = if words.is_empty() { "y\n".to_owned() } else { words.join(" ") + "\n" };
    let line = brush_core::rawbytes::encode(&line);
    let block = line.repeat((ROOM / line.len()).max(1));
    loop {
        if let Err(e) = io.out.write_all(&block) {
            return cannot_write(io, "yes", &e);
        }
    }
}

const USAGE: &str = "Usage: yes [TEXT]...
Write a line with each TEXT, or y, until it is stopped.

      --help     display this help and exit
      --version  output version information and exit
";
