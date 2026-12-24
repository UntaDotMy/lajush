//! What `ls --color` puts around names: `$LS_COLORS` as `ls.c` reads it, the colours that hold without it, and which of them a file gets.

use std::cell::Cell;
use std::path::Path;

use super::{FileType, Link, S_IFBLK, S_IFCHR, S_IFDIR, S_IFIFO, S_IFLNK, S_IFMT, S_IFREG, S_IFSOCK, Stat, fnmatch, quote_arg};

/// What has a sequence of its own, by its place in [`PARTS`]; the doors that `do` stands for are only on Solaris.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Part {
    Left,
    Right,
    End,
    Reset,
    Normal,
    File,
    Folder,
    Link,
    Fifo,
    Socket,
    Block,
    Char,
    Missing,
    Orphan,
    Program,
    SetUser = 16,
    SetGroup,
    Sticky,
    OthersWrite,
    StickyOthersWrite,
    Capability,
    HardLinks,
    ClearLine,
}

/// The parts in their order, each with its name in `$LS_COLORS` and what it is without that.
const PARTS: [(&[u8; 2], Option<&[u8]>); 24] = [
    (b"lc", Some(b"\x1b[")),
    (b"rc", Some(b"m")),
    (b"ec", None),
    (b"rs", Some(b"0")),
    (b"no", None),
    (b"fi", None),
    (b"di", Some(b"01;34")),
    (b"ln", Some(b"01;36")),
    (b"pi", Some(b"33")),
    (b"so", Some(b"01;35")),
    (b"bd", Some(b"01;33")),
    (b"cd", Some(b"01;33")),
    (b"mi", None),
    (b"or", None),
    (b"ex", Some(b"01;32")),
    (b"do", Some(b"01;35")),
    (b"su", Some(b"37;41")),
    (b"sg", Some(b"30;43")),
    (b"st", Some(b"37;44")),
    (b"ow", Some(b"34;42")),
    (b"tw", Some(b"30;42")),
    (b"ca", None),
    (b"mh", None),
    (b"cl", Some(b"\x1b[K")),
];

/// The terminals that `dircolors` knows to have colours.
const TERMINALS: [&str; 26] = [
    "Eterm",
    "ansi",
    "*color*",
    "con[0-9]*x[0-9]*",
    "cons25",
    "console",
    "cygwin",
    "*direct*",
    "dtterm",
    "gnome",
    "hurd",
    "jfbterm",
    "konsole",
    "kterm",
    "linux",
    "linux-c",
    "mlterm",
    "putty",
    "rxvt*",
    "screen*",
    "st",
    "terminator",
    "tmux*",
    "vt100",
    "xterm*",
    "vt48",
];

/// The sequence for names that end in some way.
struct Ending {
    text: Vec<u8>,
    sequence: Vec<u8>,
    /// Whether capital and small letters differ, as where the list has both with sequences of their own.
    is_exact: bool,
}

/// The sequences that names are printed with.
pub(super) struct Colors {
    parts: [Option<Vec<u8>>; 24],
    endings: Vec<Ending>,
    /// Whether a link gets what the file it leads to would.
    pub(super) follows: bool,
    /// Whether any has been written.
    is_used: Cell<bool>,
}

/// What of a file decides its sequence.
pub(super) struct Shown<'a> {
    pub(super) name: &'a [u8],
    pub(super) kind: FileType,
    /// Its mode and how many names it has, where that was asked for.
    pub(super) mode: Option<(u32, u64)>,
    pub(super) has_capability: bool,
    /// Whether it leads somewhere, for a link; not set for what a link leads to and is not there.
    pub(super) leads: Option<bool>,
}

impl Colors {
    /// Reads the environment. @param env: gives a variable. @param complaints: gets what there is to say about it. @returns nothing where names are to be printed without.
    pub(super) fn read(env: &dyn Fn(&str) -> Option<String>, complaints: &mut Vec<String>) -> Option<Self> {
        let mut colors = Self {
            parts: PARTS.map(|(_, sequence)| sequence.map(<[u8]>::to_vec)),
            endings: Vec::new(),
            follows: false,
            is_used: Cell::new(false),
        };
        // @param name: the variable.
        let given = |name| env(name).filter(|value| !value.is_empty());
        let Some(list) = given("LS_COLORS") else {
            let term = env("TERM").unwrap_or_default();
            let is_known = given("COLORTERM").is_some() || TERMINALS.iter().any(|known| fnmatch(known.as_bytes(), term.as_bytes()));
            return is_known.then_some(colors);
        };
        if colors.add(&brush_core::rawbytes::encode(&list), complaints).is_none() {
            complaints.push("unparsable value for LS_COLORS environment variable".to_owned());
            return None;
        }
        colors.settle();
        colors.follows = colors.part(Part::Link) == Some(b"target");
        Some(colors)
    }

    /// Takes in the entries of a list. @param list: `$LS_COLORS`. @param complaints: gets what there is to say about it. @returns nothing where it cannot be read.
    fn add(&mut self, list: &[u8], complaints: &mut Vec<String>) -> Option<()> {
        let mut rest = list;
        loop {
            match rest {
                [] => return Some(()),
                [b':', more @ ..] => rest = more,
                [b'*', more @ ..] => {
                    let (text, after) = sequence(more, true)?;
                    let (sequence, after) = sequence(after.strip_prefix(b"=")?, false)?;
                    self.endings.insert(0, Ending { text, sequence, is_exact: false });
                    rest = after;
                }
                [a, b, b'=', more @ ..] => {
                    let at = PARTS.iter().position(|(name, _)| **name == [*a, *b]);
                    let Some((at, (sequence, after))) = at.zip(sequence(more, false)) else {
                        let name = String::from_utf8_lossy(&[*a, *b]).into_owned();
                        complaints.push(format!("unrecognized prefix: {}", quote_arg(&name)));
                        return None;
                    };
                    self.parts[at] = Some(sequence);
                    rest = after;
                }
                _ => return None,
            }
        }
    }

    /// Drops the endings that later ones hide, and tells apart those that differ in their letters' case alone.
    fn settle(&mut self) {
        let mut is_kept = vec![true; self.endings.len()];
        for one in 0..self.endings.len() {
            let mut is_case_ignored = false;
            for other in one + 1..self.endings.len() {
                let (a, b) = (&self.endings[one], &self.endings[other]);
                if !is_kept[other] || !is_kept[one] || !a.text.eq_ignore_ascii_case(&b.text) {
                    continue;
                }
                if a.text == b.text || is_case_ignored {
                    is_kept[other] = false;
                } else if a.sequence == b.sequence {
                    is_kept[other] = false;
                    is_case_ignored = true;
                } else {
                    self.endings[one].is_exact = true;
                    self.endings[other].is_exact = true;
                }
            }
        }
        let mut is_kept = is_kept.into_iter();
        self.endings.retain(|_| is_kept.next().unwrap_or(true));
    }

    fn part(&self, part: Part) -> Option<&[u8]> {
        self.parts[part as usize].as_deref()
    }

    /// `is_colored`: whether a part has a sequence that changes anything. @param part: the part.
    pub(super) fn has(&self, part: Part) -> bool {
        !matches!(self.part(part), None | Some(b"" | b"0" | b"00"))
    }

    /// Whether a folder has to be asked about for its sequence.
    pub(super) fn needs_folder_mode(&self) -> bool {
        self.has(Part::OthersWrite) || self.has(Part::Sticky) || self.has(Part::StickyOthersWrite)
    }

    /// Whether a regular file has to be asked about for its sequence.
    pub(super) fn needs_file_mode(&self) -> bool {
        self.has(Part::Program) || self.has(Part::SetUser) || self.has(Part::SetGroup)
    }

    /// Whether links have to be followed for their sequence. @param is_long: whether where they lead is shown.
    pub(super) fn needs_link_target(&self, is_long: bool) -> bool {
        self.has(Part::Orphan) || self.has(Part::Program) && self.follows || self.has(Part::Missing) && is_long
    }

    /// `get_color_indicator`: the sequence of a file. @param file: the file.
    fn of(&self, file: &Shown<'_>) -> Option<&[u8]> {
        let mut part = self.part_of(file);
        if part == Part::File {
            // @param ending: one of the list.
            let holds = |ending: &&Ending| {
                let start = file.name.len().checked_sub(ending.text.len());
                start.is_some_and(|start| {
                    let end = &file.name[start..];
                    if ending.is_exact { end == ending.text } else { end.eq_ignore_ascii_case(&ending.text) }
                })
            };
            if let Some(ending) = self.endings.iter().find(holds) {
                return Some(&ending.sequence);
            }
        }
        if part == Part::Link && file.leads == Some(false) && (self.follows || self.has(Part::Orphan)) {
            part = Part::Orphan;
        }
        self.part(part)
    }

    /// The part a file is, before its name's ending counts. @param file: the file.
    fn part_of(&self, file: &Shown<'_>) -> Part {
        if file.leads.is_none() && self.has(Part::Missing) {
            return Part::Missing;
        }
        let Some((mode, names)) = file.mode else {
            return match file.kind {
                FileType::Unknown => Part::Orphan,
                FileType::Normal => Part::File,
                FileType::Directory | FileType::ArgDirectory => Part::Folder,
                FileType::Symlink => Part::Link,
                FileType::Fifo => Part::Fifo,
                FileType::Socket => Part::Socket,
                FileType::CharDevice => Part::Char,
                FileType::BlockDevice => Part::Block,
            };
        };
        // @param bits: those of the mode. @param part: what a file with all of them is.
        let is = |bits: u32, part: Part| mode & bits == bits && self.has(part);
        match mode & S_IFMT {
            S_IFREG if is(0o4000, Part::SetUser) => Part::SetUser,
            S_IFREG if is(0o2000, Part::SetGroup) => Part::SetGroup,
            S_IFREG if file.has_capability => Part::Capability,
            S_IFREG if mode & 0o111 != 0 && self.has(Part::Program) => Part::Program,
            S_IFREG if names > 1 && self.has(Part::HardLinks) => Part::HardLinks,
            S_IFREG => Part::File,
            S_IFDIR if is(0o1002, Part::StickyOthersWrite) => Part::StickyOthersWrite,
            S_IFDIR if is(0o2, Part::OthersWrite) => Part::OthersWrite,
            S_IFDIR if is(0o1000, Part::Sticky) => Part::Sticky,
            S_IFDIR => Part::Folder,
            S_IFLNK => Part::Link,
            S_IFIFO => Part::Fifo,
            S_IFSOCK => Part::Socket,
            S_IFCHR => Part::Char,
            S_IFBLK => Part::Block,
            _ => Part::Orphan,
        }
    }

    /// Adds a sequence to a line; the first of all resets what the terminal had. @param line: the line. @param text: the sequence.
    fn put(&self, line: &mut Vec<u8>, text: &[u8]) {
        if !self.is_used.replace(true) {
            self.end(line);
        }
        line.extend_from_slice(text);
    }

    /// Adds a sequence between what stands before and behind one. @param line: the line. @param text: the sequence.
    fn put_whole(&self, line: &mut Vec<u8>, text: &[u8]) {
        for text in [self.part(Part::Left).unwrap_or_default(), text, self.part(Part::Right).unwrap_or_default()] {
            self.put(line, text);
        }
    }

    /// Begins a name. @param line: the line. @param file: the file. @returns whether the name has a sequence, and so an end.
    pub(super) fn begin(&self, line: &mut Vec<u8>, file: &Shown<'_>) -> bool {
        let Some(sequence) = self.of(file) else { return self.has(Part::Normal) };
        if self.has(Part::Normal) {
            self.put_whole(line, b"");
        }
        self.put_whole(line, sequence);
        true
    }

    /// Ends a name. @param line: the line.
    pub(super) fn end(&self, line: &mut Vec<u8>) {
        match self.part(Part::End) {
            Some(end) => self.put(line, end),
            None => self.put_whole(line, self.part(Part::Reset).unwrap_or_default()),
        }
    }

    /// Clears the rest of a line of the screen, where a name goes on in the next. @param line: the line.
    pub(super) fn clear(&self, line: &mut Vec<u8>) {
        self.put(line, self.part(Part::ClearLine).unwrap_or_default());
    }

    /// Begins what is no name. @param line: the line.
    pub(super) fn normal(&self, line: &mut Vec<u8>) {
        if self.has(Part::Normal) {
            self.put_whole(line, self.part(Part::Normal).unwrap_or_default());
        }
    }

    /// Ends the listing: with the usual sequences there is nothing left to end. @param line: gets it.
    pub(super) fn finish(&self, line: &mut Vec<u8>) {
        let is_usual = self.part(Part::Left) == Some(b"\x1b[") && self.part(Part::Right) == Some(b"m");
        if self.is_used.get() && !is_usual {
            self.put_whole(line, b"");
        }
    }
}

/// `get_funky_string`: a value of the list with its escapes read, and what follows it. @param text: it and what follows. @param ends_at_equals: whether a `=` ends it. @returns nothing where an escape is cut short.
fn sequence(text: &[u8], ends_at_equals: bool) -> Option<(Vec<u8>, &[u8])> {
    let mut read = Vec::new();
    let mut rest = text;
    loop {
        match rest {
            [] | [b':', ..] => return Some((read, rest)),
            [b'=', ..] if ends_at_equals => return Some((read, rest)),
            [b'\\', escape, more @ ..] => {
                rest = more;
                let is_octal = matches!(escape, b'0'..=b'7');
                let mut value = match escape {
                    b'0'..=b'7' => escape - b'0',
                    b'x' | b'X' => 0,
                    b'a' => 7,
                    b'b' => 8,
                    b'e' => 27,
                    b'f' => 12,
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'v' => 11,
                    b'?' => 127,
                    b'_' => b' ',
                    other => *other,
                };
                if is_octal || matches!(escape, b'x' | b'X') {
                    let base = if is_octal { 8 } else { 16 };
                    while let [digit, more @ ..] = rest
                        && let Some(digit) = char::from(*digit).to_digit(base)
                    {
                        value = value.wrapping_mul(base as u8).wrapping_add(digit as u8);
                        rest = more;
                    }
                }
                read.push(value);
            }
            [b'\\'] => return None,
            [b'^', key @ b'@'..=b'~', more @ ..] => {
                read.push(key & 0o37);
                rest = more;
            }
            [b'^', b'?', ..] => {
                // As GNU's reads it, the `?` stays to be read.
                read.push(127);
                rest = &rest[1..];
            }
            [b'^', ..] => return None,
            [byte, more @ ..] => {
                read.push(*byte);
                rest = more;
            }
        }
    }
}

/// What decides the sequence of the file a link leads to. @param link: the link. @param names: how many names the link itself has, which is what GNU's looks at. @param is_program: whether the file runs as one, where its mode does not say so.
pub(super) fn target<'a>(link: &'a Link, names: u64, is_program: impl Fn(&Stat) -> bool) -> Shown<'a> {
    let there = link.target.as_ref();
    Shown {
        name: &link.text,
        kind: there.map_or(FileType::Unknown, Stat::file_type),
        // One that is not there has no mode, which GNU's reads as 0.
        mode: Some((there.map_or(0, |stat| stat.mode_bits(is_program(stat))), names)),
        has_capability: false,
        leads: there.map(|_| true),
    }
}

/// Whether a file gives the program it holds more rights than its user has. @param path: the file.
#[cfg(target_os = "linux")]
pub(super) fn has_capability(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return false };
    // SAFETY: both texts end in a zero, and a buffer of no size is only asked how long it would have to be.
    unsafe { libc::getxattr(path.as_ptr(), c"security.capability".as_ptr(), std::ptr::null_mut(), 0) > 0 }
}

/// Only Linux has such files. @param _path: the file.
#[cfg(not(target_os = "linux"))]
pub(super) fn has_capability(_path: &Path) -> bool {
    false
}

/// The name of this machine, for the addresses of files.
pub(super) fn host() -> Vec<u8> {
    #[cfg(unix)]
    {
        let mut name = vec![0_u8; 256];
        // SAFETY: the buffer is as long as is said, and its last byte is left to be zero.
        let is_told = unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len() - 1) } == 0;
        name.truncate(name.iter().position(|&byte| byte == 0).filter(|_| is_told).unwrap_or(0));
        name
    }
    #[cfg(not(unix))]
    std::env::var("COMPUTERNAME").unwrap_or_default().into_bytes()
}

/// `file_escape`: a part of an address. @param line: gets it. @param text: the part. @param is_path: whether a `/` stays.
pub(super) fn add_address(line: &mut Vec<u8>, text: &[u8], is_path: bool) {
    for &byte in text {
        if byte.is_ascii_alphanumeric() || b"~-._".contains(&byte) || is_path && byte == b'/' {
            line.push(byte);
        } else {
            line.extend_from_slice(format!("%{byte:02x}").as_bytes());
        }
    }
}
