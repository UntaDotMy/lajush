//! In-process `join`.

use std::cmp::Ordering;
use std::io::Write;

use crate::builtin_io::{gnu_quote, maybe_quote, os_error_text, quote};
use crate::count::plain;
use crate::getopt::{Item, Spec, scan_with_end, scan_with_origins};
use crate::text::comm::{Check, wrong_count};
use crate::text::{Records, Stop, open, status_of};
use crate::tool::{Io, tool};
use crate::utf8::{Chars, blank};

tool!(Join, "join", "join lines of two files on a common field", run);

const SPEC: Spec = Spec {
    flags: "iz",
    valued: "a:e:1:2:j:o:t:v",
    long: &[
        ("ignore-case", false),
        ("check-order", false),
        ("nocheck-order", false),
        ("zero-terminated", false),
        ("header", false),
        ("help", false),
        ("version", false),
    ],
    optional: &[],
};

/// Runs `join`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let options = match Options::read(args, Chars::of_input(io.counts_bytes)) {
        Ok(options) => options,
        Err(Refusal::Say(text)) => return io.say(&text),
        Err(Refusal::Fault(message)) => {
            io.complain("join", &message);
            return 1;
        }
        Err(Refusal::Misuse(message)) => return io.misused("join", &message),
    };
    let result = join(io, &options);
    status_of(io, "join", result)
}

/// Why nothing is joined.
enum Refusal {
    Say(String),
    Fault(String),
    Misuse(String),
}

/// What parts the fields of a line.
#[derive(Clone, PartialEq, Eq)]
enum Between {
    Blanks,
    /// Nothing: a line is one field.
    Nothing,
    Mark(Vec<u8>),
}

/// One field of the output: of the file it names, or, for none, the one that the lines were joined on.
type Shown = (Option<usize>, usize);

/// What was asked for.
struct Options {
    names: [String; 2],
    /// The field each file is joined on, from 0.
    fields: [usize; 2],
    /// Whether the lines of a file that go with none are shown.
    alone: [bool; 2],
    pairs: bool,
    /// Stands for an empty field.
    filler: Vec<u8>,
    ignores_case: bool,
    shown: Vec<Shown>,
    /// Whether each line shows as many fields as the first of its file.
    is_auto: bool,
    between: Between,
    separator: Vec<u8>,
    end: u8,
    check: Check,
    header: bool,
    chars: Chars,
}

/// What an operand may turn out to be, once there are more than two.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    File,
    /// The field of a file, after an old `-j1` or `-j2`.
    Field(usize),
    /// More of the list of an `-o`.
    List,
}

/// The number of a field, from 0. @param text: it, from 1.
fn field(text: &str) -> Result<usize, Refusal> {
    match plain(text) {
        None | Some(0) => Err(Refusal::Fault(format!("invalid field number: {}", gnu_quote(text)))),
        Some(number) => Ok(usize::try_from(number).unwrap_or(usize::MAX).min(isize::MAX as usize) - 1),
    }
}

/// Sets the field that a file is joined on, which it may be only one. @param set: where. @param number: it, from 0.
fn choose(set: &mut Option<usize>, number: usize) -> Result<(), Refusal> {
    match set.replace(number) {
        Some(before) if before != number => Err(Refusal::Fault(format!("incompatible join fields {before}, {number}"))),
        _ => Ok(()),
    }
}

/// Reads a list of fields to be shown. @param list: it. @param shown: gets them.
fn read_list(list: &str, shown: &mut Vec<Shown>) -> Result<(), Refusal> {
    // @param c: a character of the list.
    let parts = |c: char| c == ',' || blank(Some(c));
    let list = list.strip_suffix(parts).unwrap_or(list);
    for item in list.split(parts) {
        // @param what: the part that is wrong.
        let wrong = |what: &str| Refusal::Fault(format!("invalid {what}: {}", gnu_quote(item)));
        shown.push(match item.as_bytes() {
            b"0" => (None, 0),
            [file @ (b'1' | b'2'), b'.', ..] => (Some(usize::from(file - b'1')), field(&item[2..])?),
            [b'0'..=b'2', ..] => return Err(wrong("field specifier")),
            _ => return Err(wrong("file number in field spec")),
        });
    }
    Ok(())
}

impl Options {
    /// Reads the command line. @param args: it. @param chars: what a character is.
    fn read(args: &[&str], chars: Chars) -> Result<Self, Refusal> {
        let mut o = Self {
            names: Default::default(),
            fields: [0; 2],
            alone: [false; 2],
            pairs: true,
            filler: Vec::new(),
            ignores_case: false,
            shown: Vec::new(),
            is_auto: false,
            between: Between::Blanks,
            separator: b" ".to_vec(),
            end: b'\n',
            check: Check::Late,
            header: false,
            chars,
        };
        let mut chosen = [None; 2];
        let (mut filler, mut mark) = (None::<String>, None::<Between>);
        let mut old = [0_u32; 2];
        let mut operands: Vec<(String, Role)> = Vec::new();
        let mut next = Role::File;
        let (items, behind) = crate::getopt::in_order(false, || (scan_with_origins(args, &SPEC), scan_with_end(args, &SPEC).1));
        for (at, item) in items.into_iter().enumerate() {
            if behind == Some(at) {
                next = Role::File;
            }
            let may_be = std::mem::replace(&mut next, Role::File);
            let (origin, item) = item.map_err(Refusal::Misuse)?;
            match item {
                Item::Operand(name) => {
                    if operands.len() == 2 {
                        let first = usize::from(operands[0].1 == Role::File);
                        let (value, role) = operands.remove(first);
                        match role {
                            Role::File => return Err(Refusal::Misuse(format!("extra operand {}", quote(&name)))),
                            Role::Field(file) => {
                                old[file] -= 1;
                                choose(&mut chosen[file], field(&value)?)?;
                            }
                            Role::List => read_list(&value, &mut o.shown)?,
                        }
                    }
                    operands.push((name, may_be));
                    if may_be == Role::List {
                        next = Role::List;
                    }
                }
                Item::Short(option, value) => {
                    let value = value.unwrap_or_default();
                    match option {
                        'a' | 'v' => {
                            o.pairs &= option == 'a';
                            match plain(&value) {
                                Some(file @ (1 | 2)) => o.alone[usize::from(file == 2)] = true,
                                _ => return Err(Refusal::Fault(format!("invalid file number: {}", gnu_quote(&value)))),
                            }
                        }
                        'e' => {
                            if filler.as_ref().is_some_and(|before| *before != value) {
                                return Err(Refusal::Fault("conflicting empty-field replacement strings".to_owned()));
                            }
                            filler = Some(value);
                        }
                        'i' => o.ignores_case = true,
                        'z' => o.end = 0,
                        '1' | '2' => choose(&mut chosen[usize::from(option == '2')], field(&value)?)?,
                        'j' if matches!(&value[..], "1" | "2") && args[origin].ends_with(['1', '2']) => {
                            let file = usize::from(value == "2");
                            old[file] += 1;
                            next = Role::Field(file);
                        }
                        'j' => {
                            for one in &mut chosen {
                                choose(one, field(&value)?)?;
                            }
                        }
                        'o' if value == "auto" => o.is_auto = true,
                        'o' => {
                            read_list(&value, &mut o.shown)?;
                            next = Role::List;
                        }
                        _ => o.part_by(&value, &mut mark)?,
                    }
                }
                Item::Long("ignore-case", _) => o.ignores_case = true,
                Item::Long("check-order", _) => o.check = Check::Always,
                Item::Long("nocheck-order", _) => o.check = Check::Never,
                Item::Long("zero-terminated", _) => o.end = 0,
                Item::Long("header", _) => o.header = true,
                Item::Long("help", _) => return Err(Refusal::Say(USAGE.to_owned())),
                Item::Long(..) => return Err(Refusal::Say(format!("join (lajush) {}\n", env!("CARGO_PKG_VERSION")))),
            }
        }
        let names: Vec<String> = operands.into_iter().map(|(name, _)| name).collect();
        o.names = names.try_into().map_err(|names: Vec<String>| Refusal::Misuse(wrong_count(&names, args)))?;
        for (number, _) in old.iter().enumerate().filter(|(_, count)| **count > 0) {
            for one in &mut chosen {
                choose(one, number)?;
            }
        }
        o.fields = chosen.map(Option::unwrap_or_default);
        o.filler = brush_core::rawbytes::encode(&filler.unwrap_or_default()).into_owned();
        Ok(o)
    }

    /// Takes the value of `-t`. @param value: it. @param before: what an earlier one said.
    fn part_by(&mut self, value: &str, before: &mut Option<Between>) -> Result<(), Refusal> {
        let mark = brush_core::rawbytes::encode(value).into_owned();
        let between = match value {
            "" => Between::Nothing,
            "\\0" => Between::Mark(vec![0]),
            _ if self.chars.step(&mark).0 < mark.len() => {
                return Err(Refusal::Fault(format!("multi-character tab {}", gnu_quote(value))));
            }
            _ => Between::Mark(mark),
        };
        if before.as_ref().is_some_and(|before| *before != between) {
            return Err(Refusal::Fault("incompatible tabs".to_owned()));
        }
        if let Between::Mark(mark) = &between {
            self.separator.clone_from(mark);
        }
        self.between = between.clone();
        *before = Some(between);
        Ok(())
    }

    /// Finds the fields of a line. @param text: the line. @param fields: gets where each begins and ends.
    fn split(&self, text: &[u8], fields: &mut Vec<(usize, usize)>) {
        fields.clear();
        if text.is_empty() {
            return;
        }
        match &self.between {
            Between::Nothing => fields.push((0, text.len())),
            Between::Mark(mark) => {
                let mut from = 0;
                if let [mark] = mark[..] {
                    for at in memchr::memchr_iter(mark, text) {
                        fields.push((from, at));
                        from = at + 1;
                    }
                } else {
                    for at in memchr::memmem::find_iter(text, mark) {
                        fields.push((from, at));
                        from = at + mark.len();
                    }
                }
                fields.push((from, text.len()));
            }
            Between::Blanks => {
                let (mut at, mut from) = (0, None);
                while at < text.len() {
                    let (length, is_blank) = match text[at] {
                        b' ' | b'\t' | b'\n' => (1, true),
                        0x21..=0x7e => (1, false),
                        _ => {
                            let (length, c) = self.chars.step(&text[at..]);
                            (length, blank(c))
                        }
                    };
                    if !is_blank {
                        from.get_or_insert(at);
                    } else if let Some(from) = from.take() {
                        fields.push((from, at));
                    }
                    at += length;
                }
                fields.extend(from.map(|from| (from, text.len())));
            }
        }
    }

    /// How two fields sort. An empty one comes first. @param a: one. @param b: the other.
    fn compare(&self, a: &[u8], b: &[u8]) -> Ordering {
        if self.ignores_case && !a.is_empty() && !b.is_empty() {
            a.iter().map(u8::to_ascii_uppercase).cmp(b.iter().map(u8::to_ascii_uppercase))
        } else {
            a.cmp(b)
        }
    }
}

/// A line with its fields.
#[derive(Default)]
struct Line {
    text: Vec<u8>,
    fields: Vec<(usize, usize)>,
}

impl Line {
    /// A field, empty if there is none. @param number: which, from 0.
    fn field(&self, number: usize) -> &[u8] {
        self.fields.get(number).map_or(&[], |(from, to)| &self.text[*from..*to])
    }
}

/// One of the two files.
struct Side<'a> {
    records: Records,
    o: &'a Options,
    file: usize,
    number: u64,
    /// The field that the last line was joined on, where its order counts.
    before: Option<Vec<u8>>,
    is_told: bool,
    /// Lines that are done with, to be filled again.
    spare: Vec<Line>,
}

impl Side<'_> {
    /// The next line. Tells of one that is not in its place. @param io: the command's streams. @param is_unpaired: whether some line went with none.
    fn next(&mut self, io: &mut Io, is_unpaired: bool) -> Result<Option<Line>, Stop> {
        let mut line = self.spare.pop().unwrap_or_default();
        match self.records.next() {
            Ok(Some((text, _))) => {
                line.text.clear();
                line.text.extend_from_slice(text);
            }
            Ok(None) => return Ok(None),
            Err(e) => {
                io.complain("join", &format!("read error: {}", os_error_text(&e)));
                return Err(Stop::Said(1));
            }
        }
        self.number += 1;
        self.o.split(&line.text, &mut line.fields);
        let own = line.field(self.o.fields[self.file]);
        if self.o.check == Check::Never {
            return Ok(Some(line));
        }
        if let Some(before) = &mut self.before {
            let is_checked = self.o.check == Check::Always || is_unpaired;
            if is_checked && !self.is_told && self.o.compare(before, own).is_gt() {
                let text = brush_core::rawbytes::decode(&line.text);
                io.complain("join", &format!("{}:{}: is not sorted: {text}", self.o.names[self.file], self.number));
                if self.o.check == Check::Always {
                    return Err(Stop::Said(1));
                }
                self.is_told = true;
            }
            before.clear();
            before.extend_from_slice(own);
        } else {
            self.before = Some(own.to_vec());
        }
        Ok(Some(line))
    }
}

/// Writes the lines of the result.
struct Writer<'a> {
    o: &'a Options,
    /// How many fields each file's lines show, where that is settled.
    counts: [Option<usize>; 2],
}

impl Writer<'_> {
    /// Writes a field, or what stands for an empty one. @param out: where to. @param field: it.
    fn field(&self, out: &mut dyn Write, field: &[u8]) -> std::io::Result<()> {
        out.write_all(if field.is_empty() { &self.o.filler } else { field })
    }

    /// Writes what two lines make. @param out: where to. @param lines: they; one of them may be missing.
    fn pair(&self, out: &mut dyn Write, lines: [Option<&Line>; 2]) -> std::io::Result<()> {
        let blank = Line::default();
        let file = usize::from(lines[0].is_none());
        let common = lines[file].unwrap_or(&blank).field(self.o.fields[file]);
        let lines = lines.map(|line| line.unwrap_or(&blank));
        if self.o.shown.is_empty() {
            self.field(out, common)?;
            for (file, line) in lines.iter().enumerate() {
                let all = self.counts[file].unwrap_or(line.fields.len());
                for number in (0..all).filter(|number| *number != self.o.fields[file]) {
                    out.write_all(&self.o.separator)?;
                    self.field(out, line.field(number))?;
                }
            }
        }
        for (at, (file, number)) in self.o.shown.iter().enumerate() {
            if at > 0 {
                out.write_all(&self.o.separator)?;
            }
            self.field(out, file.map_or(common, |file| lines[file].field(*number)))?;
        }
        out.write_all(&[self.o.end])
    }
}

/// Joins the files. @param io: the command's streams. @param o: the options. @returns the status.
fn join(io: &mut Io, o: &Options) -> Result<u8, Stop> {
    let mut sides = Vec::with_capacity(2);
    for (file, name) in o.names.iter().enumerate() {
        match open(io, name) {
            Ok(from) => {
                sides.push(Side { records: Records::new(from, o.end), o, file, number: 0, before: None, is_told: false, spare: Vec::new() })
            }
            Err(e) => {
                io.complain_io("join", &maybe_quote(name), &e);
                return Err(Stop::Said(1));
            }
        }
    }
    if o.names.iter().all(|name| name == "-") {
        io.complain("join", "both files cannot be standard input");
        return Err(Stop::Said(1));
    }
    let [mut one, mut two]: [Side<'_>; 2] = sides.try_into().map_err(|_| Stop::Said(1))?;
    let mut is_unpaired = false;
    let mut a = one.next(io, false)?;
    let mut b = two.next(io, false)?;
    let counts = [&a, &b].map(|line| o.is_auto.then(|| line.as_ref().map_or(0, |line| line.fields.len())));
    let writer = Writer { o, counts };
    if o.header && (a.is_some() || b.is_some()) {
        writer.pair(&mut io.out, [a.as_ref(), b.as_ref()])?;
        (one.before, two.before) = (None, None);
        a = if a.is_some() { one.next(io, false)? } else { None };
        b = if b.is_some() { two.next(io, false)? } else { None };
    }
    let (mut left, mut right) = (Vec::new(), Vec::new());
    while let (Some(first), Some(second)) = (&a, &b) {
        match o.compare(first.field(o.fields[0]), second.field(o.fields[1])) {
            Ordering::Less => {
                if o.alone[0] {
                    writer.pair(&mut io.out, [Some(first), None])?;
                }
                one.spare.extend(a.take());
                a = one.next(io, is_unpaired)?;
                is_unpaired = true;
            }
            Ordering::Greater => {
                if o.alone[1] {
                    writer.pair(&mut io.out, [None, Some(second)])?;
                }
                two.spare.extend(b.take());
                b = two.next(io, is_unpaired)?;
                is_unpaired = true;
            }
            Ordering::Equal => {
                gather(io, &mut one, &mut a, &mut left, is_unpaired)?;
                gather(io, &mut two, &mut b, &mut right, is_unpaired)?;
                if o.pairs {
                    for first in &left {
                        for second in &right {
                            writer.pair(&mut io.out, [Some(first), Some(second)])?;
                        }
                    }
                }
                one.spare.append(&mut left);
                two.spare.append(&mut right);
            }
        }
    }
    let is_checked = o.check != Check::Never;
    for (side, mut line) in [(&mut one, a), (&mut two, b)] {
        let is_shown = o.alone[side.file];
        while let Some(own) = line.take_if(|_| is_shown || is_checked && !side.is_told) {
            if is_shown {
                let lines = if side.file == 0 { [Some(&own), None] } else { [None, Some(&own)] };
                writer.pair(&mut io.out, lines)?;
            }
            side.spare.push(own);
            line = side.next(io, is_unpaired)?;
        }
    }
    if one.is_told || two.is_told {
        io.complain("join", "input is not in sorted order");
        return Ok(1);
    }
    Ok(0)
}

/// Moves a file's line and those behind it with the same field into a group. @param io: the command's streams. @param side: the file. @param line: its line, then the first that is not of the group. @param group: gets them. @param is_unpaired: whether some line went with none.
fn gather(io: &mut Io, side: &mut Side<'_>, line: &mut Option<Line>, group: &mut Vec<Line>, is_unpaired: bool) -> Result<(), Stop> {
    let number = side.o.fields[side.file];
    while let Some(own) =
        line.take_if(|own| group.first().is_none_or(|first| side.o.compare(first.field(number), own.field(number)).is_eq()))
    {
        group.push(own);
        *line = side.next(io, is_unpaired)?;
    }
    Ok(())
}

const USAGE: &str = "Usage: join [OPTION]... FILE1 FILE2
Write a line for each pair of lines, one of each FILE, that have the same join
field: this field, then the others of FILE1 and those of FILE2. The files must be
sorted on it. When one FILE is -, read standard input.

  -a FILENUM            show also the lines of file FILENUM, 1 or 2, that go with none
  -v FILENUM            as -a FILENUM, but do not show the pairs
  -e TEXT               put TEXT where a field is empty or missing
  -i, --ignore-case     take no notice of case when fields are compared
  -1 FIELD              join on this FIELD of file 1
  -2 FIELD              join on this FIELD of file 2
  -j FIELD              as -1 FIELD -2 FIELD
  -o LIST               show these fields: FILENUM.FIELD, or 0 for the join field,
                        with commas or blanks between them; or auto, for as many
                        as the first line of each file has
  -t CHAR               fields end at CHAR, not at blanks; with '' a line is a field
      --check-order     fail when a file is not sorted
      --nocheck-order   say nothing of files that are not sorted
      --header          join the first lines whatever they are
  -z, --zero-terminated a line ends with a NUL byte, not with a line end
      --help            display this help and exit
      --version         output version information and exit
";
