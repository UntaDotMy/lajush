//! `rev`: writes each line of the files (or stdin) with its characters in
//! reverse order, as util-linux's `rev` does. A line that is not UTF-8 is
//! reversed byte by byte.

use std::io::{self, Write};

use crate::builtin_io::{BROKEN_PIPE_STATUS, os_error_text};
use crate::tool::{Io, broken_pipe, tool};

tool!(Rev, "rev", "reverse lines characterwise", run);

/// @param io: its streams; @param args: the files. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let files: Vec<&str> = if args.is_empty() { vec!["-"] } else { args.to_vec() };
    let mut status = 0;
    for name in files {
        let bytes = match io.read_all(name) {
            Ok(b) => b,
            Err(e) => {
                io.warn("rev", &format!("cannot open {name}: {}", os_error_text(&e)));
                status = 1;
                continue;
            }
        };
        if let Err(e) = reverse(&mut io.out, &bytes) {
            if broken_pipe(&e) {
                return BROKEN_PIPE_STATUS;
            }
            io.complain("rev", &format!("write error: {}", os_error_text(&e)));
            return 1;
        }
    }
    status
}

/// Writes `bytes` with every line reversed; line ends stay where they are.
fn reverse(out: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        let (body, ended) = match line.strip_suffix(b"\n") {
            Some(body) => (body, true),
            None => (line, false),
        };
        match std::str::from_utf8(body) {
            Ok(text) => out.write_all(text.chars().rev().collect::<String>().as_bytes())?,
            Err(_) => out.write_all(&body.iter().rev().copied().collect::<Vec<u8>>())?,
        }
        if ended {
            out.write_all(b"\n")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::reverse;

    fn rev(input: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        reverse(&mut out, input).unwrap();
        out
    }

    #[test]
    fn lines_reverse_by_character() {
        assert_eq!(rev(b"abc\nxyz\n"), b"cba\nzyx\n");
        assert_eq!(rev("caf\u{e9}\n".as_bytes()), "\u{e9}fac\n".as_bytes());
        assert_eq!(rev(b"no end"), b"dne on");
        assert_eq!(rev(b"\xff\x01\n"), b"\x01\xff\n");
    }
}
