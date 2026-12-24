//! In-process `sum`.

use std::io::{Read, Write};

use crate::builtin_io::{maybe_quote, read_some};
use crate::getopt::{Item, Spec, scan};
use crate::text::{Stop, open, status_of};
use crate::tool::{Io, tool};

tool!(Sum, "sum", "print a short checksum of files", run);

const SPEC: Spec = Spec { flags: "rs", valued: "", long: &[("sysv", false), ("help", false), ("version", false)], optional: &[] };

/// Runs `sum`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let (mut is_sysv, mut names) = (false, Vec::new());
    for item in scan(args, &SPEC) {
        match item {
            Ok(Item::Short('r', _)) => is_sysv = false,
            Ok(Item::Short(..) | Item::Long("sysv", _)) => is_sysv = true,
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(Item::Long(..)) => return io.say(&format!("sum (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Ok(Item::Operand(name)) => names.push(name),
            Err(message) => return io.misused("sum", &message),
        }
    }
    let is_named = !names.is_empty();
    if !is_named {
        names.push("-".to_owned());
    }
    let result = sums(io, &names, is_named, is_sysv);
    status_of(io, "sum", result)
}

/// Prints a line for each file. @param io: the command's streams. @param names: the files. @param is_named: whether their names are shown. @param is_sysv: which sum it is.
fn sums(io: &mut Io, names: &[String], is_named: bool, is_sysv: bool) -> Result<u8, Stop> {
    let mut status = 0;
    for name in names {
        let (sum, length) = match open(io, name).and_then(|mut from| of_file(&mut *from, is_sysv)) {
            Ok(found) => found,
            Err(e) => {
                io.complain_io("sum", &maybe_quote(name), &e);
                status = 1;
                continue;
            }
        };
        if is_sysv {
            write!(io.out, "{sum} {}", length.div_ceil(512))?;
        } else {
            write!(io.out, "{sum:05} {:5}", length.div_ceil(1024))?;
        }
        if is_named {
            io.out.write_all(b" ")?;
            io.out.write_all(&brush_core::rawbytes::encode(name))?;
        }
        io.out.write_all(b"\n")?;
    }
    Ok(status)
}

/// A file's sum and how long it is. @param from: the file. @param is_sysv: which sum.
fn of_file(from: &mut dyn Read, is_sysv: bool) -> std::io::Result<(u32, u64)> {
    let mut room = vec![0; 1 << 16];
    let (mut sum, mut length) = (0_u32, 0);
    loop {
        let got = match read_some(from, &mut room) {
            Ok(got) => got,
            Err(crate::builtin_io::Failure::Read(e) | crate::builtin_io::Failure::Write(e)) => return Err(e),
        };
        if got == 0 {
            break;
        }
        length += got as u64;
        sum = if is_sysv {
            room[..got].iter().fold(sum, |sum, byte| sum.wrapping_add(u32::from(*byte)))
        } else {
            room[..got].iter().fold(sum, |sum, byte| ((sum >> 1) + ((sum & 1) << 15) + u32::from(*byte)) & 0xffff)
        };
    }
    if is_sysv {
        let once = (sum & 0xffff) + (sum >> 16);
        sum = (once & 0xffff) + (once >> 16);
    }
    Ok((sum, length))
}

const USAGE: &str = "Usage: sum [OPTION]... [FILE]...
Print the checksum and the number of blocks of each FILE. With no FILE, or when
FILE is -, read standard input.

  -r          the BSD sum, with blocks of 1024 bytes (as without an option)
  -s, --sysv  the System V sum, with blocks of 512 bytes
      --help     display this help and exit
      --version  output version information and exit
";
