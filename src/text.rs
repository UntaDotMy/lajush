//! The small commands that read text and write it otherwise, after GNU coreutils 9.12, and what they share.

pub mod basenc;
pub mod comm;
pub mod fmt;
pub mod fold;
pub mod join;
pub mod nl;
pub mod od;
pub mod paste;
pub mod shuf;
pub mod split;
pub mod sum;
pub mod tabs;
pub mod tac;
pub mod tee;
pub mod truncate;
pub mod yes;

use std::io::{self, Read, Write};

use crate::builtin_io::{BROKEN_PIPE_STATUS, CHUNK, Failure, maybe_quote, read_some};
use crate::input::Room;
use crate::tool::{Io, broken_pipe};
use crate::wc::display_width;

/// How much of a line without an end is held before it is handed on in parts.
const LONGEST: usize = 1 << 20;

/// What a filter is handed of its input.
enum Piece<'a> {
    /// Bytes that end where a line does, or, in a line that is very long, where a character does.
    Bytes(&'a [u8]),
    /// A file has ended.
    End,
}

/// Something that turns what it is handed into what it writes.
trait Filter {
    /// @param piece: the next of the input. @param out: where the result goes.
    fn take(&mut self, piece: Piece<'_>, out: &mut dyn Write) -> io::Result<()>;
}

/// Hands every file to a filter; one that cannot be read is told of, and the next follows. @param io: the command's streams. @param tool: its name. @param names: the files, or none for standard input. @param filter: gets them. @returns the status, as an error where nothing more can be written.
fn feed(io: &mut Io, tool: &str, names: &[String], filter: &mut impl Filter) -> Result<u8, u8> {
    let only = [String::from("-")];
    let mut status = 0;
    let mut room = Room::new();
    for name in if names.is_empty() { &only } else { names } {
        let read = match io.open_beside_out(name) {
            Ok((mut from, out)) => pump(&mut from, out, &mut room, filter),
            Err(e) => Err(Failure::Read(e)),
        };
        match read {
            Ok(()) => {}
            Err(Failure::Read(e)) => {
                io.complain_io(tool, &maybe_quote(name), &e);
                status = 1;
            }
            Err(Failure::Write(e)) => return Err(cannot_write(io, tool, &e)),
        }
    }
    Ok(status)
}

/// Says that a result cannot be written, unless its reader has gone. @param io: the command's streams. @param tool: its name. @param e: the error. @returns the status.
fn cannot_write(io: &mut Io, tool: &str, e: &io::Error) -> u8 {
    if broken_pipe(e) {
        return BROKEN_PIPE_STATUS;
    }
    io.complain_io(tool, "write error", e);
    1
}

/// Why a command that reads several files at once ends early.
enum Stop {
    /// Its result cannot be written.
    Out(io::Error),
    /// All is said: the status.
    Said(u8),
}

impl From<io::Error> for Stop {
    /// @param e: why the result cannot be written.
    fn from(e: io::Error) -> Self {
        Self::Out(e)
    }
}

/// The status of a command that may have ended early. @param io: its streams. @param tool: its name. @param result: how it went.
fn status_of(io: &mut Io, tool: &str, result: Result<u8, Stop>) -> u8 {
    match result {
        Ok(status) | Err(Stop::Said(status)) => status,
        Err(Stop::Out(e)) => cannot_write(io, tool, &e),
    }
}

/// Reads one file through a filter. @param from: the file. @param out: where the result goes. @param room: is read into. @param filter: gets the pieces.
fn pump(from: &mut dyn Read, out: &mut dyn Write, room: &mut Room, filter: &mut impl Filter) -> Result<(), Failure> {
    let mut held = 0;
    let ended = loop {
        if held == room.len() {
            let twice = room.len() * 2;
            room.resize(twice, 0);
        }
        let got = match read_some(from, &mut room[held..]) {
            Ok(0) => break Ok(()),
            Ok(got) => got,
            Err(e) => break Err(e),
        };
        let end = held + got;
        let whole = match memchr::memrchr(b'\n', &room[held..end]) {
            Some(at) => held + at + 1,
            None if end < LONGEST => 0,
            None => whole_characters(&room[..end]),
        };
        if whole > 0 {
            filter.take(Piece::Bytes(&room[..whole]), out).map_err(Failure::Write)?;
            room.copy_within(whole..end, 0);
        }
        held = end - whole;
    };
    if held > 0 {
        filter.take(Piece::Bytes(&room[..held]), out).map_err(Failure::Write)?;
    }
    filter.take(Piece::End, out).map_err(Failure::Write)?;
    ended
}

/// How many bytes stand before a character that is cut off at the end. @param bytes: they.
fn whole_characters(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let first = bytes[bytes.len() - back];
        if first & 0xc0 != 0x80 {
            let length = first.leading_ones() as usize;
            return if (2..=4).contains(&length) && length > back { bytes.len() - back } else { bytes.len() };
        }
    }
    bytes.len()
}

/// The columns of a character: a NUL takes none; one that cannot be shown, or no character, takes one. @param c: it.
fn columns(c: Option<char>) -> u64 {
    c.filter(|c| *c == '\0' || !c.is_control()).map_or(1, display_width)
}

/// Records read one after another, each without what ended it.
struct Records {
    from: Box<dyn Read>,
    room: Vec<u8>,
    at: usize,
    end: usize,
    is_done: bool,
    sep: u8,
}

impl Records {
    /// @param from: what is read. @param sep: what ends a record.
    fn new(from: Box<dyn Read>, sep: u8) -> Self {
        Self { from, room: vec![0; CHUNK], at: 0, end: 0, is_done: false, sep }
    }

    /// Reads more behind what is held. @returns whether there was any.
    fn more(&mut self) -> io::Result<bool> {
        if self.is_done {
            return Ok(false);
        }
        self.room.copy_within(self.at..self.end, 0);
        self.end -= self.at;
        self.at = 0;
        if self.end == self.room.len() {
            let twice = self.room.len() * 2;
            self.room.resize(twice, 0);
        }
        match read_some(&mut self.from, &mut self.room[self.end..]) {
            Ok(got) => {
                self.end += got;
                self.is_done = got == 0;
                Ok(got > 0)
            }
            Err(Failure::Read(e) | Failure::Write(e)) => {
                self.is_done = true;
                Err(e)
            }
        }
    }

    /// The next record, and whether its end was there; the last may lack it.
    fn next(&mut self) -> io::Result<Option<(&[u8], bool)>> {
        let mut searched = 0;
        loop {
            if let Some(i) = memchr::memchr(self.sep, &self.room[self.at + searched..self.end]) {
                let record = self.at..self.at + searched + i;
                self.at = record.end + 1;
                return Ok(Some((&self.room[record], true)));
            }
            searched = self.end - self.at;
            if !self.more()? {
                let record = self.at..self.end;
                self.at = self.end;
                return Ok((!record.is_empty()).then(|| (&self.room[record], false)));
            }
        }
    }
}

/// Opens an operand to be kept open beside others. A folder opens as well, and refuses to be read. @param io: the command's streams. @param name: the file, or `-` for what is left of standard input.
fn open(io: &mut Io, name: &str) -> io::Result<Box<dyn Read>> {
    if name == "-" {
        return Ok(io.take_stdin());
    }
    match io.opener(name)() {
        Err(e) if e.kind() == io::ErrorKind::IsADirectory => Ok(Box::new(Refuses(Some(e)))),
        other => other,
    }
}

/// What opens but cannot be read: the reason, told once.
struct Refuses(Option<io::Error>);

impl Read for Refuses {
    /// @param _room: stays as it is.
    fn read(&mut self, _room: &mut [u8]) -> io::Result<usize> {
        self.0.take().map_or(Ok(0), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes down what it is handed, with a `|` after each piece and a `$` after each file.
    struct Pieces;

    impl Filter for Pieces {
        /// @param piece: the next of the input; @param out: where the result goes.
        fn take(&mut self, piece: Piece<'_>, out: &mut dyn Write) -> io::Result<()> {
            match piece {
                Piece::Bytes(bytes) => out.write_all(bytes).and_then(|()| out.write_all(b"|")),
                Piece::End => out.write_all(b"$"),
            }
        }
    }

    /// What [`Pieces`] is handed of an input. @param input: it. @param room: how much is read at once.
    fn pieces(input: &[u8], room: usize) -> String {
        let (mut out, mut read) = (Vec::new(), Room::new());
        read.resize(room, 0);
        assert!(pump(&mut &input[..], &mut out, &mut read, &mut Pieces).is_ok());
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_filter_gets_whole_lines() {
        assert_eq!(pieces(b"", 8), "$");
        assert_eq!(pieces(b"ab\ncd\nef", 8), "ab\ncd\n|ef|$");
        assert_eq!(pieces(b"abcdefghij\nk\n", 4), "abcdefghij\nk\n|$");
    }

    #[test]
    fn a_character_is_not_cut() {
        for (bytes, whole) in [
            (&b"ab"[..], 2),
            (b"a\xc3", 1),
            ("aé".as_bytes(), 3),
            (b"a\xe2\x82", 1),
            (b"\xf0\x9f\x98", 0),
            (b"a\xff", 2),
            (b"\x80\x80\x80\x80", 4),
        ] {
            assert_eq!(whole_characters(bytes), whole, "{bytes:?}");
        }
    }

    #[test]
    fn records_know_whether_they_ended() {
        let mut records = Records::new(Box::new(&b"a\n\nbc"[..]), b'\n');
        let mut all = Vec::new();
        while let Some((record, ended)) = records.next().unwrap() {
            all.push((String::from_utf8(record.to_vec()).unwrap(), ended));
        }
        assert_eq!(all, [("a".to_owned(), true), (String::new(), true), ("bc".to_owned(), false)]);
    }
}
