//! In-process `expand` and `unexpand`.

use std::io::{self, Write};

use memchr::memchr;

use crate::builtin_io::gnu_quote;
use crate::getopt::{Item, Spec, scan};
use crate::text::{Filter, Piece, cannot_write, columns, feed};
use crate::tool::{Io, tool};
use crate::utf8::{Chars, blank};

tool!(Expand, "expand", "convert tabs to spaces", expand);
tool!(Unexpand, "unexpand", "convert blanks to tabs", unexpand);

const EXPAND: Spec = Spec {
    flags: "i",
    valued: "t0::1::2::3::4::5::6::7::8::9::",
    long: &[("initial", false), ("tabs", true), ("help", false), ("version", false)],
    optional: &[],
};

const UNEXPAND: Spec = Spec {
    flags: "a0123456789,",
    valued: "t",
    long: &[("tabs", true), ("all", false), ("first-only", false), ("help", false), ("version", false)],
    optional: &[],
};

/// Where the tab stops are.
#[derive(Default)]
struct Stops {
    /// The stops that were named.
    named: Vec<u64>,
    /// `/N`: behind them, each multiple of N.
    every: Option<u64>,
    /// `+N`: behind them, each N columns on from the last.
    onward: Option<u64>,
}

/// What a number in a list of stops is for.
#[derive(Clone, Copy)]
enum Kind {
    Stop,
    Every,
    Onward,
}

impl Stops {
    /// Adds a stop, or what holds behind the last. @param kind: which of them. @param n: the number.
    fn add(&mut self, kind: Kind, n: u64) -> Result<(), String> {
        let (place, mark) = match kind {
            Kind::Stop => {
                self.named.push(n);
                return Ok(());
            }
            Kind::Every => (&mut self.every, '/'),
            Kind::Onward => (&mut self.onward, '+'),
        };
        let is_second = place.is_some_and(|before| before > 0);
        *place = Some(n);
        if is_second { Err(format!("'{mark}' specifier only allowed with the last value")) } else { Ok(()) }
    }

    /// Adds a list of stops. @param list: numbers with commas or blanks between them. @returns what is wrong with it, line by line.
    fn read(&mut self, list: &str) -> Result<(), Vec<String>> {
        let (mut kind, mut number, mut start) = (Kind::Stop, None::<Option<u64>>, 0);
        let mut wrong = Vec::new();
        for (at, c) in list.char_indices() {
            match c {
                ',' | ' ' | '\t' => {
                    if let Some(Some(n)) = number.take()
                        && let Err(e) = self.add(kind, n)
                    {
                        wrong.push(e);
                        return Err(wrong);
                    }
                }
                '/' | '+' => {
                    if number.is_some() {
                        wrong.push(format!("'{c}' specifier not at start of number: {}", gnu_quote(&list[at..])));
                    }
                    kind = if c == '/' { Kind::Every } else { Kind::Onward };
                }
                '0'..='9' => {
                    let before = *number.get_or_insert_with(|| {
                        start = at;
                        Some(0)
                    });
                    let after = before.and_then(|n| n.checked_mul(10)?.checked_add(u64::from(c) - u64::from('0')));
                    if before.is_some() && after.is_none_or(|n| n > i64::MAX.unsigned_abs()) {
                        let digits = list[start..].bytes().take_while(u8::is_ascii_digit).count();
                        wrong.push(format!("tab stop is too large {}", gnu_quote(&list[start..start + digits])));
                        number = Some(None);
                    } else {
                        number = Some(after);
                    }
                }
                _ => {
                    wrong.push(format!("tab size contains invalid character(s): {}", gnu_quote(&list[at..])));
                    return Err(wrong);
                }
            }
        }
        if let (true, Some(Some(n))) = (wrong.is_empty(), number)
            && let Err(e) = self.add(kind, n)
        {
            wrong.push(e);
        }
        if wrong.is_empty() { Ok(()) } else { Err(wrong) }
    }

    /// Checks the stops together, and gives them their usual distance if there are none.
    fn settle(&mut self) -> Result<(), String> {
        let mut before = 0;
        for &stop in &self.named {
            if stop == 0 {
                return Err("tab size cannot be 0".to_owned());
            }
            if stop <= before {
                return Err("tab sizes must be ascending".to_owned());
            }
            before = stop;
        }
        self.every = self.every.filter(|&n| n > 0);
        self.onward = self.onward.filter(|&n| n > 0);
        if self.every.is_some() && self.onward.is_some() {
            return Err("'/' specifier is mutually exclusive with '+'".to_owned());
        }
        match (&self.named[..], self.every, self.onward) {
            ([], None, None) => self.every = Some(8),
            ([], None, Some(n)) => self.every = Some(n),
            (&[one], None, None) => {
                self.every = Some(one);
                self.named.clear();
            }
            _ => {}
        }
        Ok(())
    }

    /// The first stop past a column; none past the last of a list. @param column: it. @param at: how many of the named stops have been passed, which it moves on.
    fn after(&self, column: u64, at: &mut usize) -> Option<u64> {
        while let Some(&stop) = self.named.get(*at) {
            if column < stop {
                return Some(stop);
            }
            *at += 1;
        }
        if let Some(n) = self.every {
            return Some(column + n - column % n);
        }
        let last = self.named.last().copied().unwrap_or(0);
        self.onward.map(|n| column + n - (column - last) % n)
    }
}

/// Where a line stands, for either command.
struct Place {
    stops: Stops,
    /// Not only the blanks that a line begins with.
    is_whole: bool,
    chars: Chars,
    column: u64,
    at: usize,
    /// Whether this part of the line is still converted.
    converts: bool,
}

impl Place {
    /// Goes back to the start of a line.
    fn restart(&mut self) {
        (self.column, self.at, self.converts) = (0, 0, true);
    }

    /// Moves on past a character that is no tab. @param c: it.
    fn pass(&mut self, c: Option<char>) {
        if c == Some('\u{8}') {
            self.column = self.column.saturating_sub(1);
            self.at = self.at.saturating_sub(1);
        } else {
            self.column += columns(c);
        }
    }
}

/// Says what is wrong with the stops. @param io: the command's streams. @param tool: its name. @param wrong: what is. @returns the status.
fn wrong_stops(io: &mut Io, tool: &str, wrong: &[String]) -> u8 {
    for message in wrong {
        io.complain(tool, message);
    }
    1
}

/// Runs `expand`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn expand(io: &mut Io, args: &[&str]) -> u8 {
    let (mut stops, mut is_whole, mut names) = (Stops::default(), true, Vec::new());
    for item in scan(args, &EXPAND) {
        let list = match item {
            Ok(Item::Short('i', _) | Item::Long("initial", _)) => {
                is_whole = false;
                continue;
            }
            Ok(Item::Long("help", _)) => return io.say(EXPAND_USAGE),
            Ok(Item::Long("version", _)) => return io.say(&format!("expand (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Ok(Item::Operand(name)) => {
                names.push(name);
                continue;
            }
            Ok(Item::Short('t', value) | Item::Long(_, value)) => value.unwrap_or_default(),
            Ok(Item::Short(digit, rest)) => format!("{digit}{}", rest.unwrap_or_default()),
            Err(message) => return io.misused("expand", &message),
        };
        if let Err(wrong) = stops.read(&list) {
            return wrong_stops(io, "expand", &wrong);
        }
    }
    if let Err(message) = stops.settle() {
        return wrong_stops(io, "expand", &[message]);
    }
    let chars = Chars::of_input(io.counts_bytes);
    let mut spaces = Spaces(Place { stops, is_whole, chars, column: 0, at: 0, converts: true });
    feed(io, "expand", &names, &mut spaces).unwrap_or_else(|status| status)
}

/// Turns tabs into spaces.
struct Spaces(Place);

impl Filter for Spaces {
    /// @param piece: the next of the input; @param out: where the result goes.
    fn take(&mut self, piece: Piece<'_>, out: &mut dyn Write) -> io::Result<()> {
        let (Piece::Bytes(mut rest), place) = (piece, &mut self.0) else { return Ok(()) };
        while !rest.is_empty() {
            if !place.converts {
                let end = memchr(b'\n', rest);
                let (as_it_is, after) = rest.split_at(end.map_or(rest.len(), |at| at + 1));
                out.write_all(as_it_is)?;
                rest = after;
                if end.is_some() {
                    place.restart();
                }
                continue;
            }
            let last = if place.is_whole { b'~' } else { b' ' };
            let plain = rest.iter().take_while(|b| (b' '..=last).contains(b)).count();
            if plain > 0 {
                let (as_it_is, after) = rest.split_at(plain);
                out.write_all(as_it_is)?;
                place.column += plain as u64;
                rest = after;
                continue;
            }
            let (length, c) = place.chars.step(rest);
            let (character, after) = rest.split_at(length);
            rest = after;
            place.converts &= place.is_whole || blank(c);
            match c {
                Some('\t') => {
                    let stop = place.stops.after(place.column, &mut place.at).unwrap_or(place.column + 1);
                    blanks(out, stop - place.column)?;
                    place.column = stop;
                    continue;
                }
                Some('\n') => place.restart(),
                c => place.pass(c),
            }
            out.write_all(character)?;
        }
        Ok(())
    }
}

/// Writes spaces. @param out: where they go. @param count: how many.
fn blanks(out: &mut dyn Write, mut count: u64) -> io::Result<()> {
    const SOME: [u8; 64] = [b' '; 64];
    while count > 0 {
        let now = count.min(SOME.len() as u64);
        out.write_all(&SOME[..usize::try_from(now).unwrap_or(SOME.len())])?;
        count -= now;
    }
    Ok(())
}

/// Runs `unexpand`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn unexpand(io: &mut Io, args: &[&str]) -> u8 {
    let (mut stops, mut is_whole, mut only_first, mut names) = (Stops::default(), false, false, Vec::new());
    let mut number = None::<u64>;
    for item in scan(args, &UNEXPAND) {
        match item {
            Ok(Item::Short('a', _) | Item::Long("all", _)) => is_whole = true,
            Ok(Item::Long("first-only", _)) => only_first = true,
            Ok(Item::Short(',', _)) => stops.named.extend(number.take()),
            Ok(Item::Long("help", _)) => return io.say(UNEXPAND_USAGE),
            Ok(Item::Long("version", _)) => return io.say(&format!("unexpand (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Ok(Item::Operand(name)) => names.push(name),
            Ok(Item::Short('t', value) | Item::Long(_, value)) => {
                is_whole = true;
                if let Err(wrong) = stops.read(&value.unwrap_or_default()) {
                    return wrong_stops(io, "unexpand", &wrong);
                }
            }
            Ok(Item::Short(digit, _)) => {
                let digit = u64::from(digit) - u64::from('0');
                let grown = number.unwrap_or(0).checked_mul(10).and_then(|n| n.checked_add(digit));
                match grown.filter(|&n| n <= i64::MAX.unsigned_abs()) {
                    Some(n) => number = Some(n),
                    None => return wrong_stops(io, "unexpand", &["tab stop is too large".to_owned()]),
                }
            }
            Err(message) => return io.misused("unexpand", &message),
        }
    }
    stops.named.extend(number);
    if let Err(message) = stops.settle() {
        return wrong_stops(io, "unexpand", &[message]);
    }
    let chars = Chars::of_input(io.counts_bytes);
    let place = Place { stops, is_whole: is_whole && !only_first, chars, column: 0, at: 0, converts: true };
    let mut tabs = Tabs { place, held: Vec::new(), is_lone: false, after_blank: true };
    match feed(io, "unexpand", &names, &mut tabs) {
        Ok(status) => match tabs.release(&mut io.out) {
            Ok(()) => status,
            Err(e) => cannot_write(io, "unexpand", &e),
        },
        Err(status) => status,
    }
}

/// Turns blanks into tabs where a tab leads to the same column.
struct Tabs {
    place: Place,
    /// The blanks since the last stop, each of its own length: it is not known yet whether a tab takes their place.
    held: Vec<u8>,
    /// Whether the first of them stood alone when it reached a stop. A tab takes its place only if more blanks follow.
    is_lone: bool,
    /// Whether a blank, or the start of the line, came before.
    after_blank: bool,
}

impl Tabs {
    /// Writes the blanks held, for what follows them is no blank. @param out: where they go.
    fn release(&mut self, out: &mut dyn Write) -> io::Result<()> {
        if self.is_lone {
            self.is_lone = false;
            let (length, _) = self.place.chars.step(&self.held);
            if self.held.len() > length {
                self.held.splice(..length, *b"\t");
            }
        }
        out.write_all(&self.held)?;
        self.held.clear();
        Ok(())
    }

    /// Takes a blank. @param character: its bytes. @param c: it. @param out: where tabs go. @returns whether it is taken; none is behind the last stop.
    fn take_blank(&mut self, character: &[u8], c: Option<char>, out: &mut dyn Write) -> io::Result<bool> {
        let place = &mut self.place;
        let Some(stop) = place.stops.after(place.column, &mut place.at) else {
            place.converts = false;
            return Ok(false);
        };
        let is_tab = c == Some('\t');
        place.column = if is_tab { stop } else { place.column + columns(c) };
        if is_tab || self.after_blank && place.column >= stop {
            out.write_all(if self.is_lone { b"\t\t" } else { b"\t" })?;
            self.held.clear();
            self.is_lone = false;
        } else {
            self.is_lone |= place.column == stop;
            self.held.extend_from_slice(character);
        }
        self.after_blank = true;
        Ok(true)
    }
}

impl Filter for Tabs {
    /// @param piece: the next of the input; @param out: where the result goes.
    fn take(&mut self, piece: Piece<'_>, out: &mut dyn Write) -> io::Result<()> {
        let Piece::Bytes(mut rest) = piece else { return Ok(()) };
        while !rest.is_empty() {
            let end = if self.place.converts { None } else { Some(memchr(b'\n', rest)) };
            if let Some(end) = end {
                self.release(out)?;
                let (as_it_is, after) = rest.split_at(end.map_or(rest.len(), |at| at + 1));
                out.write_all(as_it_is)?;
                rest = after;
                if end.is_some() {
                    self.place.restart();
                    self.after_blank = true;
                }
                continue;
            }
            let plain = rest.iter().take_while(|b| b.is_ascii_graphic()).count();
            if plain > 0 {
                self.release(out)?;
                let (as_it_is, after) = rest.split_at(plain);
                out.write_all(as_it_is)?;
                self.place.column += plain as u64;
                self.after_blank = false;
                self.place.converts = self.place.is_whole;
                rest = after;
                continue;
            }
            let (length, c) = self.place.chars.step(rest);
            let (character, after) = rest.split_at(length);
            if blank(c) {
                if self.take_blank(character, c, out)? {
                    rest = after;
                }
                continue;
            }
            self.release(out)?;
            out.write_all(character)?;
            rest = after;
            self.after_blank = c == Some('\n');
            if c == Some('\n') {
                self.place.restart();
            } else {
                self.place.pass(c);
                self.place.converts = self.place.is_whole;
            }
        }
        Ok(())
    }
}

const EXPAND_USAGE: &str = "Usage: expand [OPTION]... [FILE]...
Write each FILE to standard output with spaces in place of its tabs. With no
FILE, or when FILE is -, read standard input.

  -i, --initial    only the tabs that a line begins with
  -t, --tabs=N     a tab stop every N columns, not every 8
  -t, --tabs=LIST  tab stops at these columns, with commas between them; the last
                   may be /N, a stop at each multiple of N behind the others, or
                   +N, a stop each N columns on from the last of them
      --help       display this help and exit
      --version    output version information and exit
";

const UNEXPAND_USAGE: &str = "Usage: unexpand [OPTION]... [FILE]...
Write each FILE to standard output with tabs in place of the blanks that its
lines begin with. With no FILE, or when FILE is -, read standard input.

  -a, --all         all blanks that a tab can stand for
      --first-only  only the blanks that a line begins with, whatever -a says
  -t, --tabs=N      a tab stop every N columns, not every 8; means -a
  -t, --tabs=LIST   tab stops at these columns, with commas between them; the last
                    may be /N, a stop at each multiple of N behind the others, or
                    +N, a stop each N columns on from the last of them
      --help        display this help and exit
      --version     output version information and exit
";
