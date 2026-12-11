//! `peek FILE`: a file read in parts ([`crate::outline`]). Up to 3 KiB it is
//! shown whole; longer, as a map of its headings (markdown `#` lines, or
//! the lines that start a `fn`, `struct`, `class`, `def`, … in code) with
//! their line numbers. Then `--section TEXT` shows the part under the first
//! heading holding TEXT, `--find TEXT` the lines holding it, `--query
//! WORDS` the parts most about those words (best first), `--lines A-B`
//! those lines, and `--full` all of it. Status: 0; 1 when the file cannot
//! be read or nothing matches; 2 for a bad command line.

use std::io::Write;

use crate::outline::{Ask, Kind};
use crate::tool::{Io, tool};

tool!(Peek, "peek", "read a long file in parts: its map, then a section", run);

const USAGE: &str = "usage: peek [--section TEXT | --find TEXT | --query WORDS | --lines A-B | --full] FILE";

fn run(io: &mut Io, args: &[&str]) -> u8 {
    let mut ask = Ask::default();
    let mut file = None;
    let mut i = 0;
    while i < args.len() {
        match ask.take(args, &mut i) {
            Ok(true) => {}
            Ok(false) if file.is_none() && !args[i].starts_with("--") => {
                file = Some(args[i]);
                i += 1;
            }
            Ok(false) => {
                io.complain("peek", &format!("unexpected '{}'", args[i]));
                let _ = writeln!(io.err, "{USAGE}");
                return 2;
            }
            Err(message) => {
                io.complain("peek", &message);
                return 2;
            }
        }
    }
    let Some(file) = file else {
        let _ = writeln!(io.err, "{USAGE}");
        return 2;
    };
    let bytes = match io.read_all(file) {
        Ok(b) => b,
        Err(e) => {
            io.complain_io("peek", file, &e);
            return 1;
        }
    };
    match crate::outline::show(&String::from_utf8_lossy(&bytes), Kind::of(file), &ask) {
        Ok(text) => match io.out.write_all(text.as_bytes()) {
            Ok(()) => 0,
            Err(e) if crate::tool::broken_pipe(&e) => crate::builtin_io::BROKEN_PIPE_STATUS,
            Err(_) => 1,
        },
        Err(message) => {
            io.complain("peek", &format!("{file}: {message}"));
            1
        }
    }
}
