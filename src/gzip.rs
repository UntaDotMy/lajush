//! `gzip`, `xz` and `bzip2` and their unpacking names: files packed and unpacked in-process with GNU gzip's file handling.
//! The options, statuses and what is left to the system's programs: `docs/file-tools.md`.

use std::fs::{File, Metadata};
use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::builtin_io::{About, BROKEN_PIPE_STATUS, is_separator, move_over, os_error_text, remove};
use crate::clock;
use crate::tool::{Io, broken_pipe, tool};
use crate::xz;
use brush_core::{rawbytes, stack};
use packer::Packer;

pub(crate) mod blocks;
mod crew;
pub(crate) mod packer;

tool!(Gzip, "gzip", "compress or expand files", run_gzip);
tool!(Gunzip, "gunzip", "expand gzip files", run_gunzip);
tool!(Zcat, "zcat", "expand gzip files to standard output", run_zcat);
tool!(Xz, "xz", "compress or expand .xz files", run_xz);
tool!(Unxz, "unxz", "expand .xz files", run_unxz);
tool!(Xzcat, "xzcat", "expand .xz files to standard output", run_xzcat);
tool!(Bzip2, "bzip2", "compress or expand .bz2 files", run_bzip2);
tool!(Bunzip2, "bunzip2", "expand .bz2 files", run_bunzip2);
tool!(Bzcat, "bzcat", "expand .bz2 files to standard output", run_bzcat);

/// A compressed format, and the file names that hold it.
pub(crate) struct Codec {
    pub name: &'static str,
    /// The suffix a compressed file gets.
    pub suffix: &'static str,
    /// Suffixes that stand for `.tar` plus the format's own.
    pub tar_suffixes: &'static [&'static str],
    /// The first bytes of the format.
    pub magic: &'static [u8],
}

pub(crate) static GZIP: Codec = Codec { name: "gzip", suffix: ".gz", tar_suffixes: &[".tgz"], magic: &[0x1f, 0x8b] };

pub(crate) static XZ: Codec = Codec { name: "xz", suffix: ".xz", tar_suffixes: &[".txz"], magic: b"\xfd7zXZ\0" };

pub(crate) static BZIP2: Codec = Codec { name: "bzip2", suffix: ".bz2", tar_suffixes: &[".tbz", ".tbz2"], magic: b"BZh" };

/// Runs `gzip`; returns the status.
/// @param io: the command's streams. @param args: the command line.
fn run_gzip(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &GZIP, false, false)
}

/// Runs `gunzip`; returns the status.
/// @param io: the command's streams. @param args: the command line.
fn run_gunzip(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &GZIP, true, false)
}

/// Runs `zcat`; returns the status.
/// @param io: the command's streams. @param args: the command line.
fn run_zcat(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &GZIP, true, true)
}

fn run_xz(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &XZ, false, false)
}

fn run_unxz(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &XZ, true, false)
}

fn run_xzcat(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &XZ, true, true)
}

fn run_bzip2(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &BZIP2, false, false)
}

fn run_bunzip2(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &BZIP2, true, false)
}

fn run_bzcat(io: &mut Io, args: &[&str]) -> u8 {
    run(io, args, &BZIP2, true, true)
}

#[derive(Default)]
struct Options {
    stdout: bool,
    decompress: bool,
    keep: bool,
    force: bool,
    quiet: bool,
    verbose: bool,
    test: bool,
    list: bool,
    recursive: bool,
    /// The name the command runs by.
    called: &'static str,
    /// `-N` (`true`) or `-n`: whether name and time go in and come out.
    names: Option<bool>,
    suffix: Option<String>,
    level: Option<u32>,
    /// `-e` of `xz`: whether to try harder still than the level says.
    is_extreme: bool,
    /// `-T` of `xz`: how many threads there are to be, 0 for as many as there are processors.
    threads: Option<u32>,
    files: Vec<String>,
}

/// Reads the options; `Err` says what is wrong with them. @param args: the command line. @param is_xz: whether it is one of `xz`.
fn parse(args: &[&str], is_xz: bool) -> Result<Options, String> {
    let mut o = Options::default();
    let mut options = true;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        i += 1;
        if !options || a == "-" || !a.starts_with('-') {
            o.files.push(a.to_owned());
            continue;
        }
        match a {
            "--" => options = false,
            "--stdout" | "--to-stdout" => o.stdout = true,
            "--decompress" | "--uncompress" => o.decompress = true,
            "--keep" => o.keep = true,
            "--force" => o.force = true,
            "--quiet" => o.quiet = true,
            "--verbose" => o.verbose = true,
            "--test" => o.test = true,
            "--list" => o.list = true,
            "--recursive" => o.recursive = true,
            "--name" => o.names = Some(true),
            "--no-name" => o.names = Some(false),
            "--fast" => o.level = Some(1),
            "--best" => o.level = Some(9),
            "--extreme" if is_xz => o.is_extreme = true,
            _ if is_xz && a.starts_with("--threads=") => o.threads = Some(a["--threads=".len()..].parse().map_err(|_| a.to_owned())?),
            _ if a.starts_with("--suffix=") => o.suffix = Some(a["--suffix=".len()..].to_owned()),
            _ if a.starts_with("--") => return Err(format!("unrecognized option '{a}'")),
            _ => {
                for (at, c) in a.char_indices().skip(1) {
                    match c {
                        'c' => o.stdout = true,
                        'd' => o.decompress = true,
                        'k' => o.keep = true,
                        'f' => o.force = true,
                        'q' => o.quiet = true,
                        'v' => o.verbose = true,
                        't' => o.test = true,
                        'l' => o.list = true,
                        'r' => o.recursive = true,
                        'N' => o.names = Some(true),
                        'n' => o.names = Some(false),
                        '0' if is_xz => o.level = Some(0),
                        '1'..='9' => o.level = c.to_digit(10),
                        'e' if is_xz => o.is_extreme = true,
                        'z' if is_xz => o.decompress = false,
                        'T' if is_xz => {
                            let inline = &a[at + 1..];
                            i += usize::from(inline.is_empty());
                            let count = if inline.is_empty() { args.get(i - 1).copied().unwrap_or_default() } else { inline };
                            o.threads = Some(count.parse().map_err(|_| format!("option -- 'T{count}'"))?);
                            break;
                        }
                        'S' => {
                            let inline = &a[at + 1..];
                            let value = if inline.is_empty() {
                                i += 1;
                                args.get(i - 1).copied()
                            } else {
                                Some(inline)
                            };
                            o.suffix = Some(value.ok_or("option requires an argument -- 'S'")?.to_owned());
                            break;
                        }
                        _ => return Err(format!("invalid option -- '{c}'")),
                    }
                }
            }
        }
    }
    match &o.suffix {
        Some(s) if s.is_empty() || s.contains(is_separator) => Err(format!("invalid suffix '{s}'")),
        _ => Ok(o),
    }
}

/// Why data could not be expanded.
enum Fault {
    /// What is wrong with it, as gzip says it.
    Data(String),
    Read(io::Error),
    Write(io::Error),
}

/// What the first member's header says.
#[derive(Default)]
struct Header {
    name: Option<String>,
    mtime: u32,
    crc: u32,
    /// Bytes of the header and the trailer, which no ratio counts.
    around: u64,
}

/// Copies `from` to `to`; returns how many bytes there were.
/// @param from: the bytes. @param to: where to. @param bad: turns a read error into a fault.
fn copy(from: &mut dyn Read, to: &mut dyn Write, bad: &dyn Fn(io::Error) -> Fault) -> Result<u64, Fault> {
    let mut buffer = vec![0; 64 * 1024];
    let mut total = 0;
    loop {
        crate::stop::check();
        let n = match from.read(&mut buffer) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(bad(e)),
        };
        to.write_all(&buffer[..n]).map_err(Fault::Write)?;
        total += n as u64;
    }
}

/// How gzip words what its decoder found.
/// @param e: the error.
fn gzip_fault(e: io::Error) -> Fault {
    let text = e.to_string();
    if e.kind() == io::ErrorKind::UnexpectedEof {
        Fault::Data("unexpected end of file".into())
    } else if text.contains("checksum") {
        Fault::Data("invalid compressed data--crc error".into())
    } else if text.contains("corrupt") || text.contains("invalid") {
        Fault::Data("invalid compressed data--format violated".into())
    } else {
        Fault::Read(e)
    }
}

/// How much `gzip` reads before it looks at any of it, so that whoever writes less than that to a pipe is done.
const LOOKED_AT: u64 = 1 << 18;

/// Expands every gzip member of `input` to `out`; returns the bytes written and whether something other than NUL padding follows the last one.
/// @param input: the packed bytes. @param out: where to. @param header: filled from the first member's.
fn gunzip(input: &mut dyn BufRead, out: &mut dyn Write, header: &mut Header) -> Result<(u64, bool), Fault> {
    let mut total = 0;
    let mut first = true;
    loop {
        let mut head = [0; 2];
        let mut got = 0;
        while got < 2 {
            match input.read(&mut head[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(Fault::Read(e)),
            }
        }
        if got < 2 || head != [0x1f, 0x8b] {
            if first {
                io::copy(&mut input.take(LOOKED_AT), &mut io::sink()).map_err(Fault::Read)?;
                return Err(Fault::Data(if got < 2 && head[0] == 0 { "unexpected end of file" } else { "not in gzip format" }.into()));
            }
            let mut rest = head[..got].iter().any(|&b| b != 0);
            while !rest {
                let more = input.fill_buf().map_err(Fault::Read)?;
                if more.is_empty() {
                    break;
                }
                rest = more.iter().any(|&b| b != 0);
                let n = more.len();
                input.consume(n);
            }
            return Ok((total, rest));
        }
        let mut decoder = flate2::bufread::GzDecoder::new(Cursor::new(head).chain(&mut *input));
        total += copy(&mut decoder, out, &gzip_fault)?;
        if first && let Some(h) = decoder.header() {
            let name = h.filename().map(rawbytes::decode);
            *header = Header { around: 18 + name.as_ref().map_or(0, |n| n.len() as u64 + 1), name, mtime: h.mtime(), crc: 0 };
        }
        first = false;
    }
}

/// Counts what is written to it and passes it on.
struct Tally<'a> {
    to: &'a mut dyn Write,
    bytes: u64,
    crc: flate2::Crc,
}

impl Write for Tally<'_> {
    /// Writes and counts bytes.
    /// @param data: the bytes.
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = self.to.write(data)?;
        self.bytes += n as u64;
        self.crc.update(&data[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

/// Counts what is read through it.
struct Counted<'a> {
    from: &'a mut dyn Read,
    bytes: u64,
}

impl Read for Counted<'_> {
    /// Reads and counts bytes.
    /// @param buffer: filled with it.
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let n = self.from.read(buffer)?;
        self.bytes += n as u64;
        Ok(n)
    }
}

/// What one file's work came to: its size without compression, its
/// compressed size less header and trailer, and what followed the data.
struct Done {
    plain: u64,
    packed: u64,
    garbage: bool,
    header: Header,
}

/// Compresses or expands `from` to `to`.
/// @param c: the format; @param o: the options; @param from: the bytes. @param to: where to. @param name: the name, which may be empty, and time to put in a gzip header. @param len: how many bytes there are, if that is known.
fn convert(
    c: &Codec,
    o: &Options,
    from: &mut dyn Read,
    to: &mut dyn Write,
    name: Option<(&str, u32)>,
    len: Option<u64>,
) -> Result<Done, Fault> {
    let mut from = Counted { from, bytes: 0 };
    let mut to = Tally { to, bytes: 0, crc: flate2::Crc::new() };
    let level = o.level.unwrap_or(6);
    if !o.decompress {
        let mut header = Header { around: 18, ..Header::default() };
        match c.name {
            "gzip" => {
                header.around += name.filter(|(name, _)| !name.is_empty()).map_or(0, |(name, _)| name.len() as u64 + 1);
                let mut encoder = Packer::new(&mut to, level, name).map_err(Fault::Write)?;
                copy(&mut from, &mut encoder, &Fault::Read)?;
                encoder.finish().map_err(Fault::Write)?;
            }
            "xz" => {
                header.around = 0;
                let blocks = match o.threads {
                    None => xz::Blocks::AsNeeded,
                    Some(1) => xz::Blocks::One,
                    Some(_) => xz::Blocks::Sized,
                };
                let mut encoder = xz::Packer::new(&mut to, (level, o.is_extreme), blocks, len);
                copy(&mut from, &mut encoder, &Fault::Read)?;
                encoder.finish().map_err(Fault::Write)?;
            }
            _ => {
                header.around = 0;
                let mut encoder = blocks::Packer::new(&mut to, o.level.unwrap_or(9));
                copy(&mut from, &mut encoder, &Fault::Read)?;
                encoder.finish().map_err(Fault::Write)?;
            }
        }
        return Ok(Done { plain: from.bytes, packed: to.bytes.saturating_sub(header.around), garbage: false, header });
    }
    let mut header = Header::default();
    let mut input = BufReader::with_capacity(64 * 1024, &mut from);
    let starts = input.fill_buf().map_err(Fault::Read)?.starts_with(c.magic);
    let mut garbage = false;
    if !starts && o.force && o.stdout {
        copy(&mut input, &mut to, &Fault::Read)?;
    } else if c.name == "gzip" {
        (_, garbage) = gunzip(&mut input, &mut to, &mut header)?;
    } else if c.name == "bzip2" {
        garbage = blocks::Unpacker::new(&mut input).run(&mut to)?.ok_or_else(|| Fault::Data(blocks::OTHER.to_owned()))?;
    } else if !starts {
        return Err(Fault::Data(format!("not in {} format", c.name)));
    } else {
        let mut decoder = lzma_rust2::XzReader::new(&mut input, true);
        copy(&mut decoder, &mut to, &|e| Fault::Data(e.to_string()))?;
    }
    drop(input);
    header.crc = to.crc.sum();
    Ok(Done { plain: to.bytes, packed: from.bytes.saturating_sub(header.around), garbage, header })
}

/// How much smaller compression made `plain` bytes, as gzip prints it.
/// @param plain: the size before. @param packed: the size after.
fn ratio(plain: u64, packed: u64) -> String {
    #[allow(clippy::cast_precision_loss, reason = "a percentage with one decimal")]
    let share = if plain == 0 { 0.0 } else { (plain as f64 - packed as f64) * 100.0 / plain as f64 };
    format!("{share:5.1}%")
}

/// The names in the folder `name`, and in those it holds, for `-r`.
/// @param io: the command's streams. @param name: the folder. @param files: where the names go.
fn walk(io: &Io, name: &str, files: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(io.path(name)) else { return };
    let mut names: Vec<String> =
        entries.flatten().map(|e| format!("{}/{}", name.trim_end_matches('/'), rawbytes::os_text(&e.file_name()))).collect();
    names.sort();
    for name in names {
        match std::fs::symlink_metadata(io.path(&name)) {
            Ok(m) if m.is_dir() => stack::with_room(|| walk(io, &name, files)),
            _ => files.push(name),
        }
    }
}

/// Runs one of the programs; returns the status.
/// Where the system's program is to say what is wrong with a file, it gets that and those after it. @param io: the command's streams. @param args: the command line. @param c: the format. @param decompress: whether it unpacks unless told otherwise. @param stdout: whether it writes to standard output.
fn run(io: &mut Io, args: &[&str], c: &Codec, decompress: bool, stdout: bool) -> u8 {
    let mut o = match parse(args, c.name == "xz") {
        Ok(o) => o,
        Err(message) => return io.refuse(1, &format!("{0}: {message}\nTry `{0} --help' for more information.", c.name)),
    };
    o.called = match (c.name, stdout, decompress) {
        ("bzip2", true, _) => "bzcat",
        ("bzip2", _, true) => "bunzip2",
        (name, ..) => name,
    };
    o.decompress |= decompress || o.test || o.list;
    o.stdout |= stdout;
    let says_no_more = !(o.test || o.list || o.verbose || o.recursive);
    // @param file: a name on the command line.
    let is_ordinary = |file: &String| file == "-" || file.ends_with(".gz") || file.ends_with(".tgz");
    let is_understood = if o.decompress { o.stdout || o.files.iter().all(is_ordinary) } else { !io.out_is_tty && io.env("GZIP").is_none() };
    let is_own = match c.name {
        "gzip" => says_no_more && is_understood,
        "bzip2" => says_no_more && is_plain(io, c, &o),
        "xz" => says_no_more && is_worth_it(io, &o) && is_plain(io, c, &o),
        _ => false,
    };
    let is_left = !is_own && if c.name == "xz" { io.leave_to_system_with(crewed(io, args, &o)) } else { io.leave_to_system() };
    if is_left {
        return 1;
    }
    let mut files = std::mem::take(&mut o.files);
    if files.is_empty() {
        files.push("-".to_owned());
    }
    if o.recursive {
        let given = std::mem::take(&mut files);
        for name in given {
            if name != "-" && io.path(&name).is_dir() { walk(io, &name, &mut files) } else { files.push(name) }
        }
    }
    let mut status = 0;
    let mut sums = Sums::default();
    let count = files.len();
    for (at, name) in files.iter().enumerate() {
        let result = if o.list { list(io, c, &o, name, &mut sums) } else { one(io, c, &o, name) };
        match result {
            Err(GIVEN_BACK) => {
                let options = args.iter().take_while(|arg| **arg != "--").filter(|arg| arg.len() > 1 && arg.starts_with('-'));
                let rest = options.copied().chain(["--"]).chain(files[at..].iter().map(String::as_str)).map(str::to_owned);
                io.leave_to_system_with(rest.collect());
                return 1;
            }
            Ok(0) => {}
            Ok(code) => status = if status == 1 || code == 1 { 1 } else { code },
            Err(code) => {
                if c.name == "bzip2" && code == 2 && at + 1 < count && !o.quiet {
                    let (name, left) = (o.called, count - at - 1);
                    let _ = writeln!(
                        io.err,
                        "{name}: WARNING: some files have not been processed:\n\
                         {name}:    {count} specified on command line, {left} not processed yet.\n"
                    );
                }
                return code;
            }
        }
    }
    if o.list && count > 1 && !o.quiet {
        let lead = if o.verbose { " ".repeat(27) } else { String::new() };
        let _ = writeln!(io.out, "{lead}{:>19} {:>19} {} (totals)", sums.file, sums.plain, ratio(sums.plain, sums.packed));
    }
    status
}

/// The status that stands for a file of which nothing was written, where the system's program is to say what is wrong with it.
const GIVEN_BACK: u8 = u8::MAX;

/// Whether more is won by packing here than by a start of the system's `xz`: unpacking is its work, and so is one block of whatever comes. @param io: the command's streams. @param o: the options.
fn is_worth_it(io: &Io, o: &Options) -> bool {
    /// How much goes into one block here: all of it is in memory.
    const MOST: u64 = 64 << 20;
    // @param name: a file. @returns whether it can be one block.
    let is_short = |name: &String| name != "-" && std::fs::metadata(io.path(name)).is_ok_and(|meta| meta.len() <= MOST);
    let can_be = o.threads != Some(1) || !o.files.is_empty() && o.files.iter().all(is_short);
    !o.decompress && can_be
}

/// Whether the files of a `bzip2` or an `xz` are as nearly all are, so that nothing has to be said about them. `xz` leaves a file alone that runs as its owner, or that only its owner may remove. @param io: the command's streams. @param c: its format. @param o: the options.
fn is_plain(io: &Io, c: &Codec, o: &Options) -> bool {
    if o.names.is_some() || o.suffix.is_some() || ["BZIP", "BZIP2", "XZ_DEFAULTS", "XZ_OPT"].iter().any(|name| io.env(name).is_some()) {
        return false;
    }
    let is_filter = o.files.is_empty() || o.files.iter().all(|file| file == "-");
    if is_filter {
        return if o.decompress { !io.in_is_tty } else { !io.out_is_tty };
    }
    // @param name: the file.
    let is_plain = |name: &String| {
        let Ok(meta) = std::fs::symlink_metadata(io.path(name)) else { return false };
        #[cfg(unix)]
        let is_alone = {
            use std::os::unix::fs::MetadataExt;
            meta.nlink() == 1 && meta.mode() & 0o7000 == 0
        };
        #[cfg(windows)]
        let is_alone = true;
        let ends = [&[c.suffix, ".bz"], c.tar_suffixes].concat();
        let end = ends.iter().find(|end| name.ends_with(**end) && name.len() > end.len());
        let target = match end {
            _ if o.stdout => return meta.is_file() && !(io.out_is_tty && !o.decompress),
            Some(_) if !o.decompress => return false,
            None if o.decompress => return false,
            None => format!("{name}{}", c.suffix),
            Some(&".bz") => return false,
            Some(end) => format!("{}{}", &name[..name.len() - end.len()], if *end == c.suffix { "" } else { ".tar" }),
        };
        meta.is_file() && is_alone && std::fs::symlink_metadata(io.path(&target)).is_err()
    };
    o.files.iter().all(is_plain)
}

/// The command line of an `xz` that works on several parts of a file at the same time where there are any, as those from 5.6 on do unasked; what the user says of it goes before. @param io: the command's streams. @param args: the command line. @param o: its options.
fn crewed(io: &Io, args: &[&str], o: &Options) -> Vec<String> {
    let is_told = ["XZ_DEFAULTS", "XZ_OPT"].iter().any(|name| io.env(name).is_some());
    let level = o.level.unwrap_or(6);
    // @param name: a file. @returns whether it may be more than one block.
    let is_long =
        |name: &String| name == "-" || std::fs::metadata(io.path(name)).is_ok_and(|meta| meta.len() > crate::xz::block_len(level));
    let is_worth_it = o.decompress || o.files.is_empty() || o.files.iter().any(is_long);
    let threads = if is_told || !is_worth_it { None } else { xz_threads(level) };
    threads.into_iter().chain(args.iter().map(|arg| (*arg).to_owned())).collect()
}

/// How much memory the machine has, in bytes; 0 if it does not say.
pub(crate) fn memory() -> u64 {
    #[cfg(unix)]
    {
        // SAFETY: asks the system for two numbers.
        let (pages, size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
        u64::try_from(pages).unwrap_or_default() * u64::try_from(size).unwrap_or_default()
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: a structure of plain numbers, which the call fills in and whose length it is told.
        unsafe {
            let mut memory: MEMORYSTATUSEX = std::mem::zeroed();
            memory.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&raw mut memory) == 0 { 0 } else { memory.ullTotalPhys }
        }
    }
}

/// The option that has `xz` start threads: as many as there are processors, and as a quarter of the memory is enough for. @param level: how hard it tries.
pub(crate) fn xz_threads(level: u32) -> Option<String> {
    /// What a thread needs for each level, in MiB: its own state, and three times its dictionary for a block and what comes of that.
    const NEEDS: [u64; 10] = [6, 15, 29, 56, 72, 142, 142, 282, 562, 1122];
    let room = (memory() / 4) >> 20;
    let most = usize::try_from(room / NEEDS[level.min(9) as usize]).unwrap_or(usize::MAX);
    let threads = std::thread::available_parallelism().map_or(1, usize::from).min(most);
    (threads > 1).then(|| format!("-T{threads}"))
}

/// The totals of `-l`.
#[derive(Default)]
struct Sums {
    listed: usize,
    file: u64,
    plain: u64,
    packed: u64,
}

/// `name` as an input to expand: itself, or with the format's suffix when only that is there.
/// @param io: the command's streams. @param c: the format. @param o: the options. @param name: as it was given.
fn found(io: &Io, c: &Codec, o: &Options, name: &str) -> String {
    let suffix = o.suffix.as_deref().unwrap_or(c.suffix);
    if name == "-" || !o.decompress || name.ends_with(suffix) || std::fs::symlink_metadata(io.path(name)).is_ok() {
        name.to_owned()
    } else {
        format!("{name}{suffix}")
    }
}

/// Reports `fault` with the file `name`; returns the status it gives.
/// @param io: the command's streams. @param c: the format. @param o: the options. @param name: the file. @param fault: what went wrong.
fn report(io: &mut Io, c: &Codec, o: &Options, name: &str, fault: &Fault) -> Result<u8, u8> {
    let name = if name == "-" { "stdin" } else { name };
    let _ = io.out.flush();
    match fault {
        Fault::Data(message) if c.name == "bzip2" => {
            let name = if name == "stdin" { "(stdin)" } else { name };
            let _ = io.err.write_all(blocks::complaint(o.called, name, message, o.quiet).as_bytes());
            return if message == blocks::OTHER { Ok(2) } else { Err(2) };
        }
        Fault::Data(message) if c.name == "gzip" => {
            let _ = writeln!(io.err, "\ngzip: {name}: {message}");
        }
        Fault::Data(message) => io.complain(c.name, &format!("{name}: {message}")),
        Fault::Read(e) => io.complain(c.name, &format!("{name}: {}", os_error_text(e))),
        Fault::Write(e) if broken_pipe(e) => return Err(BROKEN_PIPE_STATUS),
        Fault::Write(e) => {
            io.complain(c.name, &format!("write error: {}", os_error_text(e)));
            return Err(1);
        }
    }
    Ok(1)
}

/// The status, and a message unless `-q`, for data followed by garbage.
/// @param io: the command's streams. @param o: the options. @param name: the file.
fn trailing(io: &mut Io, o: &Options, name: &str) -> u8 {
    let is_bzip2 = o.called.starts_with('b');
    if !o.quiet {
        let _ = io.out.flush();
        let _ = match name {
            _ if is_bzip2 => {
                writeln!(io.err, "\n{}: {}: trailing garbage after EOF ignored", o.called, if name == "-" { "(stdin)" } else { name })
            }
            _ => writeln!(io.err, "\ngzip: {}: decompression OK, trailing garbage ignored", if name == "-" { "stdin" } else { name }),
        };
    }
    if is_bzip2 { 0 } else { 2 }
}

/// `-l`: one file's sizes. `Err` holds the status to stop at.
/// @param io: the command's streams. @param c: the format. @param o: the options. @param name: the file. @param sums: added to.
fn list(io: &mut Io, c: &Codec, o: &Options, name: &str, sums: &mut Sums) -> Result<u8, u8> {
    let name = found(io, c, o, name);
    let mut size = 0;
    let mut time = None;
    if name != "-" {
        let path = io.followed(&name);
        match std::fs::metadata(&path).about(&path) {
            Ok(m) => (size, time) = (m.len(), m.modified().ok()),
            Err(e) => {
                io.complain(c.name, &format!("{name}: {}", os_error_text(&e)));
                return Ok(1);
            }
        }
    }
    let result = match io.open(&name) {
        Ok(mut from) => convert(c, o, &mut from, &mut io::sink(), None, None),
        Err(e) => Err(Fault::Read(e)),
    };
    let done = match result {
        Ok(done) => done,
        Err(fault) => return report(io, c, o, &name, &fault),
    };
    if name == "-" {
        size = done.packed + done.header.around;
    }
    if sums.listed == 0 && !o.quiet {
        let lead = if o.verbose { "method  crc     date  time  " } else { "" };
        let _ = writeln!(io.out, "{lead}         compressed        uncompressed  ratio uncompressed_name");
    }
    if o.verbose {
        let when = if done.header.mtime == 0 { time } else { Some(UNIX_EPOCH + Duration::from_secs(done.header.mtime.into())) };
        let when = when.and_then(|time| clock::text(clock::since_1970(time), "%b %e %H:%M", &io.time_zone())).unwrap_or_default();
        let _ = write!(io.out, "defla {:08x} {when:>12} ", done.header.crc);
    }
    let suffix = o.suffix.as_deref().unwrap_or(c.suffix);
    let shown = if name == "-" { "stdout" } else { name.strip_suffix(suffix).unwrap_or(&name) };
    let _ = writeln!(io.out, "{size:>19} {:>19} {} {shown}", done.plain, ratio(done.plain, done.packed));
    sums.listed += 1;
    sums.file += size;
    sums.plain += done.plain;
    sums.packed += done.packed;
    Ok(if done.garbage { trailing(io, o, &name) } else { 0 })
}

/// Why `name` is left alone, with the status that gives; `None` when it is not.
/// @param c: the format. @param o: the options. @param name: the file. @param meta: its metadata.
fn passed_over(c: &Codec, o: &Options, name: &str, meta: &Metadata) -> Option<(String, u8)> {
    if o.stdout || o.test || o.force {
        return None;
    }
    if meta.is_symlink() {
        return Some((format!("{}: {name}: Too many levels of symbolic links", c.name), 1));
    }
    #[cfg(unix)]
    {
        let others = std::os::unix::fs::MetadataExt::nlink(meta).saturating_sub(1);
        if others > 0 && meta.is_file() {
            let s = if others == 1 { "" } else { "s" };
            return Some((format!("{}: {name} has {others} other link{s} -- file ignored", c.name), 2));
        }
    }
    None
}

/// Gives the file at `path` the time, mode and owner of the one it stands for.
/// @param file: the new file. @param meta: the other's metadata. @param time: the time to give it.
fn dress(file: &File, meta: &Metadata, time: Option<SystemTime>) -> io::Result<()> {
    if let Some(time) = time.or_else(|| meta.modified().ok()) {
        let times = std::fs::FileTimes::new().set_modified(time);
        file.set_times(meta.accessed().map_or(times, |accessed| times.set_accessed(accessed)))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = std::os::unix::fs::fchown(file, Some(meta.uid()), Some(meta.gid()));
        file.set_permissions(meta.permissions())?;
    }
    Ok(())
}

/// Makes the file at `path`, for its owner alone until it is whole.
/// @param path: where to.
fn make(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// One file: its status (0, 1 or 2), or `Err` with the status to stop at (a closed output).
/// @param io: the command's streams. @param c: the format. @param o: the options. @param name: the file.
fn one(io: &mut Io, c: &Codec, o: &Options, name: &str) -> Result<u8, u8> {
    let name = found(io, c, o, name);
    let name = name.as_str();
    let suffix = o.suffix.as_deref().unwrap_or(c.suffix);
    let filter = name == "-" || name.starts_with("/dev/");
    let mut meta = None;
    if !filter {
        let path = io.path(name);
        let looked = if o.stdout || o.force { std::fs::metadata(&path) } else { std::fs::symlink_metadata(&path) };
        match looked.about(&path) {
            Ok(m) if m.is_dir() => {
                if !o.quiet {
                    let _ = io.out.flush();
                    io.complain(c.name, &format!("{name} is a directory -- ignored"));
                }
                return Ok(2);
            }
            Ok(m) => meta = Some(m),
            Err(e) => return report(io, c, o, name, &Fault::Read(e)),
        }
    }
    if let Some((message, status)) = meta.as_ref().and_then(|m| passed_over(c, o, name, m)) {
        if status == 1 || !o.quiet {
            let _ = writeln!(io.err, "{message}");
        }
        return Ok(status);
    }
    let target = if filter || o.stdout || o.test {
        None
    } else if !o.decompress {
        if name.ends_with(suffix) {
            if !o.quiet {
                io.complain(c.name, &format!("{name} already has {suffix} suffix -- unchanged"));
            }
            return Ok(0);
        }
        Some(format!("{name}{suffix}"))
    } else if let Some(t) = name.strip_suffix(suffix).filter(|t| !t.is_empty()) {
        Some(t.to_owned())
    } else if let Some(t) = c.tar_suffixes.iter().find_map(|s| name.strip_suffix(s)).filter(|t| !t.is_empty()) {
        Some(format!("{t}.tar"))
    } else {
        if !o.quiet {
            io.complain(c.name, &format!("{name}: unknown suffix -- ignored"));
        }
        return Ok(2);
    };
    let piped = if name == "-" { io.stdin_file().and_then(|file| file.metadata().ok()).filter(Metadata::is_file) } else { None };
    let stamped = meta.as_ref().or(piped.as_ref());
    let len = stamped.map(Metadata::len);
    let since_1970 = stamped.and_then(|m| m.modified().ok()?.duration_since(UNIX_EPOCH).ok()).and_then(|d| u32::try_from(d.as_secs()).ok());
    let base = if meta.is_some() { name.rsplit(is_separator).next().unwrap_or(name) } else { "" };
    let stamp = if o.names == Some(false) { None } else { stamped.map(|_| (base, since_1970.unwrap_or(0))) };
    // @param io: the command's streams. @param done: the sizes. @param what: what became of the file.
    let say = |io: &mut Io, done: &Done, what: &str| {
        let _ = io.out.flush();
        let _ = writeln!(io.err, "{name}:\t{} -- {what}", ratio(done.plain, done.packed));
    };
    let Some(mut target) = target else {
        let test = o.test;
        let result = match io.open_beside_out(name) {
            Ok((mut from, _)) if test => convert(c, o, &mut from, &mut io::sink(), stamp, len),
            Ok((mut from, out)) => convert(c, o, &mut from, out, stamp, len),
            Err(e) => Err(Fault::Read(e)),
        };
        let done = match result {
            Ok(done) => done,
            Err(fault) => return report(io, c, o, name, &fault),
        };
        if o.verbose && test {
            let _ = writeln!(io.err, "{name}:\t OK");
        } else if o.verbose {
            say(io, &done, "replaced with stdout");
        }
        return Ok(if done.garbage { trailing(io, o, name) } else { 0 });
    };
    let gives_back = c.name != "gzip" && cfg!(unix);
    let meta = meta.expect("a named file was looked at");
    let mut path = io.path(&target);
    // @param io: the command's streams. @param target: the file that is there.
    let taken = |io: &mut Io, target: &str| {
        io.complain(c.name, &format!("{target} already exists;\tnot overwritten"));
        Ok(2)
    };
    if !o.force && std::fs::symlink_metadata(&path).is_ok() && o.names != Some(true) {
        return taken(io, &target);
    }
    let part = crate::stop::Unfinished(io.path(&format!("{target}.{}.part", std::process::id())));
    let made = match File::open(io.path(name)).map_err(Fault::Read) {
        Ok(mut from) => {
            make(&part).map_err(Fault::Write).and_then(|mut file| convert(c, o, &mut from, &mut file, stamp, len).map(|done| (file, done)))
        }
        Err(fault) => Err(fault),
    };
    let (file, done) = match made {
        Ok(made) => made,
        Err(fault) => {
            let _ = std::fs::remove_file(&*part);
            if gives_back {
                return Err(GIVEN_BACK);
            }
            let Fault::Write(e) = fault else { return report(io, c, o, name, &fault) };
            io.complain(c.name, &format!("{target}: {}", os_error_text(&e)));
            return Ok(1);
        }
    };
    let mut time = None;
    if o.names == Some(true) && o.decompress {
        if let Some(own) = done.header.name.as_deref().and_then(|n| n.rsplit(is_separator).next()).filter(|n| !n.is_empty() && *n != "..") {
            target = format!("{}{own}", &name[..name.len() - base.len()]);
            path = io.path(&target);
        }
        if done.header.mtime != 0 {
            time = Some(UNIX_EPOCH + Duration::from_secs(done.header.mtime.into()));
        }
    }
    if !o.force && std::fs::symlink_metadata(&path).is_ok() {
        let _ = std::fs::remove_file(&*part);
        return taken(io, &target);
    }
    let placed = dress(&file, &meta, time).and_then(|()| {
        drop(file);
        move_over(&part, &path)
    });
    if let Err(e) = placed {
        let _ = remove(&part);
        if gives_back {
            return Err(GIVEN_BACK);
        }
        io.complain(c.name, &format!("{target}: {}", os_error_text(&e)));
        return Ok(1);
    }
    if o.verbose {
        say(io, &done, &format!("{} {target}", if o.keep { "created" } else { "replaced with" }));
    }
    if !o.keep
        && let Err(e) = remove(&io.path(name))
    {
        io.complain(c.name, &format!("{name}: {}", os_error_text(&e)));
        return Ok(1);
    }
    Ok(if done.garbage { trailing(io, o, name) } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::{BZIP2, Codec, Done, Fault, GZIP, Options, XZ, convert, parse, ratio};

    /// Converts bytes in memory.
    /// @param c: the format. @param o: the options. @param data: the bytes. @param name: the name and time to put in the header.
    fn through(c: &Codec, o: &Options, data: &[u8], name: Option<(&str, u32)>) -> Result<(Vec<u8>, Done), String> {
        let mut out = Vec::new();
        match convert(c, o, &mut { data }, &mut out, name, None) {
            Ok(done) => Ok((out, done)),
            Err(Fault::Data(message)) => Err(message),
            Err(Fault::Read(e) | Fault::Write(e)) => Err(e.to_string()),
        }
    }

    fn expanding() -> Options {
        Options { decompress: true, ..Options::default() }
    }

    #[test]
    fn every_format_reads_what_it_writes_and_files_joined_together() {
        let text = b"hello ".repeat(20_000);
        for c in [&GZIP, &XZ, &BZIP2] {
            let (one, _) = through(c, &Options::default(), &text, None).unwrap();
            let (two, _) = through(c, &Options { level: Some(1), ..Options::default() }, b"world\n", None).unwrap();
            assert!(one.starts_with(c.magic) && one.len() < text.len() / 10, "{}", c.name);
            let (back, _) = through(c, &expanding(), &[one, two].concat(), None).unwrap();
            assert_eq!(back, [text.as_slice(), b"world\n"].concat(), "{}", c.name);
        }
    }

    #[test]
    fn a_gzip_header_keeps_the_name_and_time() {
        let (packed, done) = through(&GZIP, &Options::default(), b"aaaaaaaaaa", Some(("f.txt", 7))).unwrap();
        assert_eq!(packed[..10], [0x1f, 0x8b, 8, 8, 7, 0, 0, 0, 0, 3]);
        assert_eq!((done.plain, done.packed), (10, packed.len() as u64 - 18 - 6));
        let (_, back) = through(&GZIP, &expanding(), &packed, None).unwrap();
        assert_eq!((back.header.name.as_deref(), back.header.mtime, back.packed), (Some("f.txt"), 7, done.packed));
    }

    #[test]
    fn what_is_wrong_with_the_data_is_said_as_gzip_says_it() {
        let (packed, _) = through(&GZIP, &Options::default(), b"hello\n", None).unwrap();
        let end = packed.len();
        let mut crc = packed.clone();
        crc[end - 8] ^= 1;
        for (data, want) in [
            (&b""[..], "unexpected end of file"),
            (&b"plain text"[..], "not in gzip format"),
            (&packed[..end - 9], "unexpected end of file"),
            (&crc[..], "invalid compressed data--crc error"),
        ] {
            assert_eq!(through(&GZIP, &expanding(), data, None).err().as_deref(), Some(want));
        }
        for (tail, garbage) in [(&[0; 600][..], false), (&b"junk"[..], true)] {
            let (back, done) = through(&GZIP, &expanding(), &[&packed, tail].concat(), None).unwrap();
            assert_eq!((back.as_slice(), done.garbage), (&b"hello\n"[..], garbage));
        }
    }

    #[test]
    fn ratios_print_as_gzip_prints_them() {
        assert_eq!([ratio(0, 2), ratio(100, 46), ratio(2, 4)], ["  0.0%", " 54.0%", "-100.0%"]);
    }

    #[test]
    fn options_cluster() {
        let o = parse(&["-dkc9", "a.gz", "-S", ".z", "--", "-x"], false).unwrap();
        assert!(o.decompress && o.keep && o.stdout);
        assert_eq!((o.level, o.suffix.as_deref(), o.files), (Some(9), Some(".z"), vec!["a.gz".to_owned(), "-x".to_owned()]));
        assert_eq!(parse(&["-S", ""], false).err().as_deref(), Some("invalid suffix ''"));
        assert!(parse(&["-e"], false).is_err());
        let o = parse(&["-9eT0", "-T", "3", "--threads=2"], true).unwrap();
        assert_eq!((o.level, o.is_extreme, o.threads), (Some(9), true, Some(2)));
        assert!(parse(&["-Tx"], true).is_err());
    }
}
