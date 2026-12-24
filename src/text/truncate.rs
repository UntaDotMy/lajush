//! In-process `truncate`.

use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom};
use std::path::Path;

use crate::builtin_io::{gnu_quote, open_error, os_error_text, quote, unix_error};
use crate::count::{Wrong, decimal};
use crate::getopt::{Item, Spec, scan};
use crate::tool::{Io, tool};

tool!(Truncate, "truncate", "shrink or extend files to a size", run);

const SPEC: Spec = Spec {
    flags: "co",
    valued: "r:s",
    long: &[("no-create", false), ("io-blocks", false), ("reference", true), ("size", true), ("help", false), ("version", false)],
    optional: &[],
};

/// The letters that a size may end with.
const UNITS: &str = "EgGkKmMPQRtTYZ";

/// What a size says of the one that a file has.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    To,
    By,
    AtMost,
    AtLeast,
    DownTo,
    UpTo,
}

/// Runs `truncate`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let (mut creates, mut in_blocks, mut like, mut size, mut change) = (true, false, None, None, Change::To);
    let mut names = Vec::new();
    for item in scan(args, &SPEC) {
        match item {
            Ok(Item::Short('c', _) | Item::Long("no-create", _)) => creates = false,
            Ok(Item::Short('o', _) | Item::Long("io-blocks", _)) => in_blocks = true,
            Ok(Item::Short('r', name) | Item::Long("reference", name)) => like = name,
            Ok(Item::Short(_, text) | Item::Long("size", text)) => match read_size(&text.unwrap_or_default(), &mut change) {
                Ok(number) => size = Some(number),
                Err((message, true)) => return io.misused("truncate", message.as_str()),
                Err((message, false)) => {
                    io.complain("truncate", &message);
                    return 1;
                }
            },
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(Item::Long(..)) => return io.say(&format!("truncate (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Ok(Item::Operand(name)) => names.push(name),
            Err(message) => return io.misused("truncate", &message),
        }
    }
    let [by_size, by_file, by_blocks] = ["--size", "--reference", "--io-blocks"].map(gnu_quote);
    let misuse = match (&like, size) {
        (None, None) => Some(format!("you must specify either {by_size} or {by_file}")),
        (Some(_), Some(_)) if change == Change::To => Some(format!("you must specify a relative {by_size} with {by_file}")),
        (_, None) if in_blocks => Some(format!("{by_blocks} was specified but {by_size} was not")),
        _ if names.is_empty() => Some("missing file operand".to_owned()),
        _ => None,
    };
    if let Some(message) = misuse {
        return io.misused("truncate", &message);
    }
    let mut base = None;
    if let Some(name) = like {
        match length_of(&io.followed(&name)) {
            Ok(length) => base = Some(length),
            Err((what, e)) => {
                io.complain("truncate", &format!("{what} {}: {}", quote(&name), os_error_text(&e)));
                return 1;
            }
        }
    }
    let wanted = Wanted { size: size.or(base).unwrap_or_default(), base: base.filter(|_| size.is_some()), change, in_blocks };
    let mut status = 0;
    for name in names {
        let path = io.followed(&name);
        let file = match open(&path, creates) {
            Ok(file) => file,
            Err(e) if !creates && e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                io.complain("truncate", &format!("cannot open {} for writing: {}", quote(&name), os_error_text(&open_error(&path, e))));
                status = 1;
                continue;
            }
        };
        if let Err(message) = wanted.apply(&file, &quote(&name)) {
            io.complain("truncate", &message);
            status = 1;
        }
    }
    status
}

/// Reads a size with what stands before it. @param text: it. @param change: gets what it says of the size a file has. @returns what is wrong with it, and whether the help is pointed to.
fn read_size(text: &str, change: &mut Change) -> Result<i64, (String, bool)> {
    // @param c: a character.
    let is_space = |c: char| c == ' ' || ('\t'..='\r').contains(&c);
    let text = text.trim_start_matches(is_space);
    let (rest, before) = match text.as_bytes().first() {
        Some(b'<') => (&text[1..], Some(Change::AtMost)),
        Some(b'>') => (&text[1..], Some(Change::AtLeast)),
        Some(b'/') => (&text[1..], Some(Change::DownTo)),
        Some(b'%') => (&text[1..], Some(Change::UpTo)),
        _ => (text, None),
    };
    *change = before.unwrap_or(*change);
    let rest = rest.trim_start_matches(is_space);
    if rest.starts_with(['+', '-']) {
        if *change != Change::To {
            return Err(("multiple relative modifiers specified".to_owned(), true));
        }
        *change = Change::By;
    }
    let told = format!("Invalid number: {}", gnu_quote(rest));
    let too_large = || (format!("{told}: Value too large for defined data type"), false);
    match decimal(rest, UNITS) {
        Ok(0) if matches!(*change, Change::DownTo | Change::UpTo) => Err(("division by zero".to_owned(), false)),
        Ok(size) => i64::try_from(size).map_err(|_| too_large()),
        Err(Wrong::Size) => Err(too_large()),
        Err(_) => Err((told, false)),
    }
}

/// Opens a file for writing; a pipe is not waited for. @param path: the file. @param creates: whether it is made if there is none.
fn open(path: &Path, creates: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(creates).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    options.open(path)
}

/// How long the file is that others are to be like. @param path: it. @returns what failed, if something did.
fn length_of(path: &Path) -> Result<i64, (&'static str, io::Error)> {
    let meta = std::fs::metadata(path).map_err(|e| ("cannot stat", unix_error(path, e)))?;
    let length = if meta.is_file() {
        meta.len()
    } else {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
        options.open(path).and_then(|mut file| file.seek(SeekFrom::End(0))).map_err(|e| ("cannot get the size of", open_error(path, e)))?
    };
    Ok(i64::try_from(length).unwrap_or(i64::MAX))
}

/// The size that files are to get.
struct Wanted {
    size: i64,
    /// The size that it is counted from, if not a file's own.
    base: Option<i64>,
    change: Change,
    in_blocks: bool,
}

impl Wanted {
    /// Gives a file its size. @param file: it. @param name: its name, in quotes. @returns what went wrong.
    fn apply(&self, file: &File, name: &str) -> Result<(), String> {
        let mut size = self.size;
        if self.in_blocks {
            let block = block_size(file).map_err(|e| format!("cannot fstat {name}: {}", os_error_text(&e)))?;
            size = size.checked_mul(block).ok_or_else(|| format!("overflow in {size} * {block} byte blocks for file {name}"))?;
        }
        if self.change != Change::To {
            let base = match self.base {
                Some(base) => base,
                None => own_length(file).map_err(|e| format!("cannot get the size of {name}: {}", os_error_text(&e)))?,
            };
            let over = || format!("overflow extending size of file {name}");
            size = match self.change {
                Change::AtMost => base.min(size),
                Change::AtLeast => base.max(size),
                Change::DownTo => base - base.wrapping_rem(size),
                Change::UpTo if base.wrapping_rem(size) == 0 => base,
                Change::UpTo => (base - base.wrapping_rem(size)).checked_add(size).ok_or_else(over)?,
                _ => base.checked_add(size).ok_or_else(over)?,
            };
        }
        let size = size.max(0);
        file.set_len(size.unsigned_abs()).map_err(|e| format!("failed to truncate {name} at {size} bytes: {}", os_error_text(&e)))
    }
}

/// How long an open file is. @param file: it.
fn own_length(mut file: &File) -> io::Result<i64> {
    let meta = file.metadata()?;
    let length = if meta.is_file() { meta.len() } else { file.seek(SeekFrom::End(0))? };
    Ok(i64::try_from(length).unwrap_or(i64::MAX))
}

/// How much of a file is best written at once. @param file: it.
#[cfg(unix)]
fn block_size(file: &File) -> io::Result<i64> {
    let size = std::os::unix::fs::MetadataExt::blksize(&file.metadata()?);
    Ok(i64::try_from(size).unwrap_or(512))
}

/// Windows names none; its file systems keep 4,096 bytes together. @param _file: any file.
#[cfg(windows)]
fn block_size(_file: &File) -> io::Result<i64> {
    Ok(4096)
}

const USAGE: &str = "Usage: truncate OPTION... FILE...
Shrink or extend each FILE to a size. What is cut off is lost; what is added
reads as zero bytes. A FILE that does not exist is made.

  -c, --no-create        do not make files
  -o, --io-blocks        SIZE counts blocks, not bytes
  -r, --reference=FILE   take the size of FILE
  -s, --size=SIZE        the size, or how it changes
      --help             display this help and exit
      --version          output version information and exit

SIZE is a number, with K, M, G and so on for powers of 1024, or KB, MB, GB for
those of 1000. Before it may stand + (longer by), - (shorter by), < (at most),
> (at least), / (down to a multiple of) or % (up to a multiple of).
";
