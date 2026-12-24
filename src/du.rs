//! `du` after GNU coreutils 9.12: how much room files take. One thread counts and prints in the order GNU's does; how folders are read is in `du/scan.rs`.

use std::io::{self, Write};
use std::sync::Arc;

use brush_core::rawbytes;
use foldhash::{HashSet, HashSetExt};
use jiff::tz::TimeZone;

use crate::builtin_io::{gnu_quote, os_error_text};
use crate::count::{Wrong, whole};
use crate::getopt::{Item, Spec, argmatch, scan as options};
use crate::human::Unit;
use crate::ls::{quoteaf, quotef, style_of_times};
use crate::stop::{Here, check, turn};
use crate::tool::{Io, tool};
use crate::utf8::Chars;

mod exclude;
mod scan;

use exclude::Excludes;
use scan::{Ask, Clock, Closing, Desk, Entry, Folder, Id, Plan, Sum, What, below, look};

tool!(Du, "du", "how much room files and folders take", du);

const DU: Spec = Spec {
    flags: "0aAbchHklmsxDLPS",
    valued: "dtBX",
    long: &[
        ("all", false),
        ("apparent-size", false),
        ("block-size", true),
        ("bytes", false),
        ("count-links", false),
        ("dereference", false),
        ("dereference-args", false),
        ("exclude", true),
        ("exclude-from", true),
        ("files0-from", true),
        ("human-readable", false),
        ("inodes", false),
        ("si", false),
        ("max-depth", true),
        ("null", false),
        ("no-dereference", false),
        ("one-file-system", false),
        ("separate-dirs", false),
        ("summarize", false),
        ("total", false),
        ("threshold", true),
        ("time", false),
        ("time-style", true),
        ("help", false),
        ("version", false),
    ],
    optional: &["time"],
};

const USAGE: &str = "Usage: du [OPTION]... [FILE]...
  or:  du [OPTION]... --files0-from=F
Tell how much room each FILE takes, and each folder below it. Without FILE, look at the current folder.

What is shown:
  -a, --all                  every file, not only folders
  -s, --summarize            each FILE alone, like -d0
  -d, --max-depth=N          nothing more than N levels below a FILE
  -t, --threshold=SIZE       nothing smaller than SIZE, or, if that is negative, nothing larger
  -c, --total                a line with all of it at the end
      --time[=WORD]          when the newest file in each was changed; with atime, access or use when it was read, with ctime or status when anything of it changed
      --time-style=STYLE     times as full-iso, long-iso, iso or +FORMAT, as date takes it
  -0, --null                 end each line with a NUL

What is counted:
  -A, --apparent-size        how long files are, not the room they take
  -l, --count-links          a file with several names once for each
  -S, --separate-dirs        folders without what is in the folders below them
  -x, --one-file-system      nothing on other file systems
      --inodes               the number of files, not their size
      --exclude=PATTERN      nothing that PATTERN fits, with *, ? and [ ]
  -X, --exclude-from=FILE    nothing that one of the patterns in FILE fits
      --files0-from=F        the files F names, with a NUL after each; - for standard input
  -D, -H, --dereference-args  what links that are a FILE lead to
  -L, --dereference          what any link leads to
  -P, --no-dereference       links themselves; that is so without it

How sizes are shown:
  -h, --human-readable       like 1K, 234M and 2G
      --si                   the same, with 1000 for a K
  -B, --block-size=SIZE      in blocks of SIZE, such as 1M
  -k, -m                     in blocks of 1K or 1M
  -b, --bytes                like --apparent-size --block-size=1
      --help                 show this help
      --version              show the version

SIZE is a number with K, M, G and so on (1024) or KB, MB and so on (1000). Without a block size, $DU_BLOCK_SIZE, $BLOCK_SIZE or $BLOCKSIZE count, else 1024, or 512 with $POSIXLY_CORRECT.
";

/// The words of `--time`.
const TIMES: [(&str, Clock); 5] = [
    ("atime", Clock::Accessed),
    ("access", Clock::Accessed),
    ("use", Clock::Accessed),
    ("ctime", Clock::Changed),
    ("status", Clock::Changed),
];

/// Which links are taken for what they lead to.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Follow {
    #[default]
    None,
    Operands,
    All,
}

/// What a command line asks for.
struct Line {
    unit: Unit,
    shows_all: bool,
    is_summary: bool,
    depth: Option<usize>,
    /// The least that is shown, or, if negative, the most.
    limit: i64,
    has_total: bool,
    /// The time that is shown.
    clock: Option<Clock>,
    time_style: Option<String>,
    end: char,
    is_apparent: bool,
    counts_names: bool,
    is_separate: bool,
    is_one_system: bool,
    counts_files: bool,
    excludes: Excludes,
    follow: Follow,
    /// The file that names the operands.
    from: Option<String>,
    files: Vec<String>,
    /// What is wrong with options that did not end the reading of the line.
    faults: Vec<String>,
}

/// Runs `du`; returns its status.
/// @param io: the command's streams. @param args: its arguments.
fn du(io: &mut Io, args: &[&str]) -> u8 {
    let mut line = Line::new(io);
    for item in options(args, &DU) {
        let done = match item {
            Err(message) => {
                line.faults.push(message);
                break;
            }
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(Item::Long("version", _)) => return io.say(concat!("du (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Ok(item) => line.take(io, item),
        };
        if let Err(message) = done {
            io.complain("du", &message);
            return 1;
        }
    }
    if let Some(last) = line.faults.pop() {
        line.faults.iter().for_each(|fault| io.complain("du", fault));
        return io.misused("du", &last);
    }
    let format = match line.settle(io) {
        Ok(format) => format,
        Err(message) => return io.misused("du", &message),
    };
    line.run(io, &format)
}

/// What an option that takes a size was called by. @param letter: its short name; @param name: its long name; @param item: the option as it was given.
fn called<'a>(letter: &'a str, name: &'a str, item: &Item) -> &'a str {
    if matches!(item, Item::Short(..)) { letter } else { name }
}

impl Line {
    /// @param io: gives the environment.
    fn new(io: &Io) -> Self {
        Self {
            unit: Unit::of_environment(&|name| io.env(name), "DU_BLOCK_SIZE"),
            shows_all: false,
            is_summary: false,
            depth: None,
            limit: 0,
            has_total: false,
            clock: None,
            time_style: None,
            end: '\n',
            is_apparent: false,
            counts_names: false,
            is_separate: false,
            is_one_system: false,
            counts_files: false,
            excludes: Excludes::default(),
            follow: Follow::None,
            from: None,
            files: Vec::new(),
            faults: Vec::new(),
        }
    }

    /// Takes an option or an operand; gives what is wrong if that ends the command at once. @param io: the command's streams; @param item: the option.
    fn take(&mut self, io: &mut Io, item: Item) -> Result<(), String> {
        let chars = if io.counts_bytes { Chars::TextOfBytes } else { Chars::Utf8 };
        match item {
            Item::Operand(file) => self.files.push(file),
            Item::Short('a', _) | Item::Long("all", _) => self.shows_all = true,
            Item::Short('A', _) | Item::Long("apparent-size", _) => self.is_apparent = true,
            Item::Short('b', _) | Item::Long("bytes", _) => (self.is_apparent, self.unit) = (true, Unit::blocks(1)),
            Item::Short('c', _) | Item::Long("total", _) => self.has_total = true,
            Item::Short('h', _) | Item::Long("human-readable", _) => self.unit = Unit::PEOPLE,
            Item::Long("si", _) => self.unit = Unit::PEOPLE_SI,
            Item::Short('k', _) => self.unit = Unit::blocks(1 << 10),
            Item::Short('m', _) => self.unit = Unit::blocks(1 << 20),
            Item::Short('l', _) | Item::Long("count-links", _) => self.counts_names = true,
            Item::Short('s', _) | Item::Long("summarize", _) => self.is_summary = true,
            Item::Short('x', _) | Item::Long("one-file-system", _) => self.is_one_system = true,
            Item::Short('H' | 'D', _) | Item::Long("dereference-args", _) => self.follow = Follow::Operands,
            Item::Short('L', _) | Item::Long("dereference", _) => self.follow = Follow::All,
            Item::Short('P', _) | Item::Long("no-dereference", _) => self.follow = Follow::None,
            Item::Short('S', _) | Item::Long("separate-dirs", _) => self.is_separate = true,
            Item::Short('0', _) | Item::Long("null", _) => self.end = '\0',
            Item::Long("inodes", _) => self.counts_files = true,
            Item::Long("files0-from", file) => self.from = file,
            Item::Long("time-style", style) => self.time_style = style,
            Item::Long("exclude", pattern) => self.excludes.add(&pattern.unwrap_or_default(), chars),
            Item::Long("time", word) => match word.map_or(Ok(Clock::Modified), |word| argmatch("--time", &word, &TIMES)) {
                Ok(clock) => self.clock = Some(clock),
                Err(message) => self.faults.push(message),
            },
            Item::Short('X', file) | Item::Long("exclude-from", file) => {
                let file = file.unwrap_or_default();
                match io.read_all(&file) {
                    Ok(text) => self.excludes.add_lines(&text, chars),
                    Err(e) => self.faults.push(format!("{}: {}", quotef(&file[..]), os_error_text(&e))),
                }
            }
            Item::Short('d', depth) | Item::Long("max-depth", depth) => {
                let depth = depth.unwrap_or_default();
                match whole(&depth, "").ok().and_then(|levels| isize::try_from(levels).ok()).and_then(|levels| usize::try_from(levels).ok())
                {
                    Some(levels) => self.depth = Some(levels),
                    None => self.faults.push(format!("invalid maximum depth {}", gnu_quote(&depth))),
                }
            }
            Item::Short(_, Some(ref size)) | Item::Long(_, Some(ref size)) => match item {
                Item::Short('B', _) | Item::Long("block-size", _) => {
                    self.unit = Unit::read(size).map_err(|wrong| wrong.told(called("-B", "--block-size", &item), size))?;
                }
                _ => {
                    let limit = whole(size, "kKmMGTPEZYRQ").and_then(|limit| i64::try_from(limit).map_err(|_| Wrong::Size));
                    self.limit = limit.map_err(|wrong| wrong.told(called("-t", "--threshold", &item), size))?;
                    if self.limit == 0 && size.starts_with('-') {
                        return Err("invalid --threshold argument '-0'".to_owned());
                    }
                }
            },
            Item::Short(..) | Item::Long(..) => {}
        }
        Ok(())
    }

    /// Checks what the options come to together; gives the format of times. @param io: the command's streams.
    fn settle(&mut self, io: &mut Io) -> Result<String, String> {
        if self.shows_all && self.is_summary {
            return Err("cannot both summarize and show all entries".to_owned());
        }
        match self.depth {
            Some(0) if self.is_summary => io.complain("du", "warning: summarizing is the same as using --max-depth=0"),
            Some(depth) if self.is_summary => return Err(format!("warning: summarizing conflicts with --max-depth={depth}")),
            _ => {}
        }
        if self.is_summary {
            self.depth = Some(0);
        }
        if self.counts_files {
            if self.is_apparent {
                io.complain("du", "warning: options --apparent-size and -b are ineffective with --inodes");
            }
            self.unit = self.unit.of_ones();
        }
        let format = self.time_format(io)?;
        if let (Some(_), Some(file)) = (&self.from, self.files.first()) {
            return Err(format!("extra operand {}\nfile operands cannot be combined with --files0-from", gnu_quote(&file[..])));
        }
        Ok(format)
    }

    /// The format of times. @param io: gives the environment.
    fn time_format(&mut self, io: &Io) -> Result<String, String> {
        if self.clock.is_none() {
            return Ok(String::new());
        }
        let style = self
            .time_style
            .take()
            .or_else(|| io.env("TIME_STYLE"))
            .filter(|style| style != "locale")
            .unwrap_or_else(|| "long-iso".to_owned());
        let style = style.trim_start_matches("posix-");
        if let Some(format) = style.strip_prefix('+') {
            return Ok(format.split('\n').next().unwrap_or_default().to_owned());
        }
        let styles = [("full-iso", "%Y-%m-%d %H:%M:%S.%N %z"), ("long-iso", "%Y-%m-%d %H:%M"), ("iso", "%Y-%m-%d")];
        style_of_times(style, "", &styles).map(str::to_owned)
    }

    /// Counts what is asked for; returns the status. @param io: the command's streams; @param format: the format of times.
    fn run(mut self, io: &mut Io, format: &str) -> u8 {
        let files = match &self.from {
            Some(from) => named_in(io, from),
            None if self.files.is_empty() => Ok(vec![Ok(".".to_owned())]),
            None => Ok(std::mem::take(&mut self.files).into_iter().map(Ok).collect()),
        };
        let files = match files {
            Ok(files) => files,
            Err(message) => {
                io.complain("du", &message);
                return 1;
            }
        };
        let depth = self.depth.unwrap_or(usize::MAX);
        let ask = Ask { is_apparent: self.is_apparent, clock: self.clock.unwrap_or(Clock::Modified), follows: self.follow == Follow::All };
        let of_operands = Ask { follows: self.follow != Follow::None, ..ask };
        let has_many = self.from.is_some() || files.len() > 1;
        let mut operands = HashSet::new();
        if has_many && !self.counts_names {
            let known = files
                .iter()
                .flatten()
                .filter_map(|file| look(of_operands.place(io, file), of_operands).ok())
                .filter(|(meta, _)| !meta.is_folder);
            operands.extend(known.map(|(meta, _)| meta.id));
        }
        let plan = Plan {
            ask,
            counts_names: self.counts_names,
            is_one_system: self.is_one_system,
            shows_files: self.shows_all.then_some(depth),
            excludes: std::mem::take(&mut self.excludes),
            operands,
        };
        let desk = Desk::new(&plan);
        let here = Here::now();
        let mut counter = Counter {
            line: &self,
            plan: &plan,
            desk: &desk,
            here: &here,
            of_operands,
            depth,
            knows_folders: !self.counts_names && (has_many || ask.follows),
            seen: HashSet::new(),
            all: Sum { latest: (0, 0), ..Sum::default() },
            status: 0,
            times: self.clock.map(|_| (format, io.time_zone())),
            path: String::new(),
            work: 0,
            is_over: false,
        };
        std::thread::scope(|scope| {
            let _closing = Closing(&desk);
            let mut helpers = 1..crate::walk::threads();
            let mut start = || {
                let is_started = helpers.all(|_| std::thread::Builder::new().spawn_scoped(scope, || desk.help(&here)).is_ok());
                if !is_started {
                    helpers = 0..0;
                }
            };
            for file in &files {
                match file {
                    _ if counter.is_over => break,
                    Ok(file) => counter.operand(io, file, &mut start),
                    Err(message) => counter.fail(io, message),
                }
            }
        });
        if self.has_total && !counter.is_over {
            counter.print(io, counter.all, "total");
        }
        counter.status
    }
}

/// The operands a file names, each or what is wrong with it; or why there are none. @param io: the command's streams; @param from: the file.
fn named_in(io: &mut Io, from: &str) -> Result<Vec<Result<String, String>>, String> {
    let mut text = Vec::new();
    let opened = if from == "-" { Ok(io.take_stdin()) } else { io.opener(from)() };
    let read = match opened {
        Ok(mut file) => file.read_to_end(&mut text).map(|_| ()),
        Err(e) if e.kind() == io::ErrorKind::IsADirectory => Err(e),
        Err(e) => return Err(format!("cannot open {} for reading: {}", quoteaf(from), os_error_text(&e))),
    };
    let names = text.strip_suffix(b"\0").unwrap_or(&text).split(|&byte| byte == 0).enumerate().filter(|_| !text.is_empty());
    let files = names.map(|(n, name)| match name {
        b"-" if from == "-" => Err("when reading file names from standard input, no file name of '-' allowed".to_owned()),
        b"" => Err(format!("{}:{}: invalid zero-length file name", quotef(from), n + 1)),
        name => Ok(rawbytes::decode(name)),
    });
    let fault = read.err().map(|e| Err(format!("{}: read error: {}", quotef(from), os_error_text(&e))));
    Ok(files.chain(fault).collect())
}

/// After how much work the helpers start: about a millisecond of it, for they need part of one to start.
const ALONE: usize = 1000;

/// What a folder is worth in files, as work.
const FOLDER: usize = 8;

/// The one who counts.
struct Counter<'a> {
    line: &'a Line,
    plan: &'a Plan,
    desk: &'a Desk<'a>,
    here: &'a Here,
    of_operands: Ask,
    /// Down to which level folders are shown.
    depth: usize,
    /// Whether folders count once as well.
    knows_folders: bool,
    /// What was counted and may come up again.
    seen: HashSet<Id>,
    all: Sum,
    status: u8,
    /// Whether nobody takes the output any more.
    is_over: bool,
    /// The format and the zone of times, if they are shown.
    times: Option<(&'a str, TimeZone)>,
    /// The folder that is counted, as it is shown.
    path: String,
    /// How much there was to do so far.
    work: usize,
}

/// A folder that is being counted.
struct Frame {
    folder: Arc<Folder>,
    names: String,
    entries: std::vec::IntoIter<Entry>,
    /// How many entries it had.
    len: usize,
    /// The files in it, and the folders with all they hold.
    files: Sum,
    folders: Sum,
    /// How long the path to the folder it is in is.
    before: usize,
}

impl Counter<'_> {
    /// Counts an operand. @param io: the command's streams; @param file: the operand; @param start: starts the helpers.
    fn operand(&mut self, io: &mut Io, file: &str, start: &mut dyn FnMut()) {
        if file.is_empty() {
            return self.fail(io, "invalid zero-length file name");
        }
        let shown = &file[..file.len().min(file.trim_end_matches('/').len() + 1)];
        if self.plan.excludes.holds(shown) {
            return;
        }
        let (meta, place) = match look(self.of_operands.place(io, file), self.of_operands) {
            Ok(found) => found,
            Err(e) => return self.unseen(io, shown, &e),
        };
        let may_come_again = self.knows_folders || (meta.has_names && !self.plan.counts_names);
        if may_come_again && !self.seen.insert(meta.id) {
            return;
        }
        if !meta.is_folder {
            self.all.add(meta.sum);
            return self.show(io, meta.sum, shown);
        }
        shown.clone_into(&mut self.path);
        let system = meta.id.0;
        let folder = Folder::new(place, &meta, shown.to_owned(), system);
        self.folder(io, Arc::new(folder), start);
    }

    /// Tells of a file that could not be looked at. As GNU's, it gives no reason for a link that leads nowhere. @param io: the command's streams; @param shown: the file; @param e: why.
    fn unseen(&mut self, io: &mut Io, shown: &str, e: &io::Error) {
        let is_link = e.kind() == io::ErrorKind::NotFound && std::fs::symlink_metadata(io.path(shown)).is_ok();
        let why = if is_link { String::new() } else { format!(": {}", os_error_text(e)) };
        self.fail(io, &format!("cannot access {}{why}", quoteaf(shown)));
    }

    /// Counts a folder that is an operand, and all below it. @param io: the command's streams; @param folder: the folder; @param start: starts the helpers.
    fn folder(&mut self, io: &mut Io, folder: Arc<Folder>, start: &mut dyn FnMut()) {
        let mut frames = Vec::new();
        frames.extend(self.enter(io, folder, self.path.len()));
        while let Some(frame) = frames.last_mut().filter(|_| !self.is_over) {
            turn();
            let Some(entry) = frame.entries.next() else {
                let sum = self.leave(io, frame);
                frames.pop();
                if let Some(above) = frames.last_mut() {
                    above.folders.add(sum);
                }
                continue;
            };
            let name = &frame.names[entry.name];
            match entry.what {
                What::Fault(e) => self.unseen(io, &below(&self.path, name), &e),
                What::File(_, Some(id)) if !self.seen.insert(id) => {}
                What::File(sum, _) => {
                    self.all.add(sum);
                    frame.files.add(sum);
                    if self.plan.shows_files.is_some_and(|most| frame.folder.level < most) {
                        self.show(io, sum, &below(&self.path, name));
                    }
                }
                What::Folder(folder) => {
                    let before = self.path.len();
                    if !self.path.ends_with('/') {
                        self.path.push('/');
                    }
                    self.path.push_str(name);
                    let is_new = if self.knows_folders {
                        self.seen.insert(folder.id)
                    } else {
                        frames.iter().all(|frame| frame.folder.id != folder.id)
                    };
                    let entered = if is_new { self.enter(io, folder, before) } else { None };
                    match entered {
                        Some(frame) => frames.push(frame),
                        None => self.path.truncate(before),
                    }
                    if self.work >= ALONE && !self.plan.ask.follows && self.desk.has_work() {
                        start();
                    }
                }
            }
        }
    }

    /// Starts to count a folder; gives nothing if it is gone. @param io: the command's streams; @param folder: the folder; @param before: how long the path to the one it is in is.
    fn enter(&mut self, io: &mut Io, folder: Arc<Folder>, before: usize) -> Option<Frame> {
        let listing = self.desk.listing(&folder, self.here);
        check();
        let len = listing.entries.len();
        self.work += FOLDER + len + usize::try_from(listing.rest.files).unwrap_or(0);
        if let Some(e) = listing.fault {
            if e.kind() == io::ErrorKind::NotFound && folder.level > 0 {
                return None;
            }
            self.fail(io, &format!("cannot read directory {}: {}", quoteaf(&self.path[..]), os_error_text(&e)));
        }
        self.all.add(folder.own);
        self.all.add(listing.rest);
        Some(Frame {
            folder,
            names: listing.names,
            entries: listing.entries.into_iter(),
            len,
            files: listing.rest,
            folders: Sum::default(),
            before,
        })
    }

    /// Shows a folder once all in it is counted; gives what it comes to. @param io: the command's streams; @param frame: the folder.
    fn leave(&mut self, io: &mut Io, frame: &Frame) -> Sum {
        let mut sum = frame.folder.own;
        sum.add(frame.files);
        let own = sum;
        sum.add(frame.folders);
        if frame.folder.level <= self.depth {
            let path = std::mem::take(&mut self.path);
            self.show(io, if self.line.is_separate { own } else { sum }, &path);
            self.path = path;
        }
        self.path.truncate(frame.before);
        self.desk.is_counted(frame.len);
        sum
    }

    /// Shows a line, unless it is too small, or too large. @param io: the command's streams; @param sum: what to show; @param name: of what.
    fn show(&mut self, io: &mut Io, sum: Sum, name: &str) {
        let limit = self.line.limit;
        let size = if self.line.counts_files { sum.files } else { sum.size };
        let is_wanted = if limit < 0 { size <= limit.unsigned_abs() } else { size >= limit.unsigned_abs() };
        if is_wanted {
            self.print(io, sum, name);
        }
    }

    /// Prints a line. @param io: the command's streams; @param sum: what to show; @param name: of what.
    fn print(&mut self, io: &mut Io, sum: Sum, name: &str) {
        let size = match if self.line.counts_files { sum.files } else { sum.size } {
            u64::MAX => "Infinity".to_owned(),
            size => self.line.unit.show(size, 1),
        };
        let time = self.times.as_ref().map(|(format, zone)| {
            crate::clock::text(sum.latest, format, zone).unwrap_or_else(|| {
                let seconds = sum.latest.0.to_string();
                io.complain("du", &format!("time '{seconds}' is out of range"));
                seconds
            })
        });
        let end = self.line.end;
        let is_written = match time {
            Some(time) => write!(io.out, "{size}\t{time}\t{name}{end}"),
            None => write!(io.out, "{size}\t{name}{end}"),
        };
        self.is_over = is_written.is_err();
    }

    /// Says what is wrong. @param io: the command's streams; @param message: that.
    fn fail(&mut self, io: &mut Io, message: &str) {
        io.complain("du", message);
        self.status = 1;
    }
}
