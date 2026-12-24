//! `df` after GNU coreutils 9.12: how much room file systems have left. What is mounted, and how full it is, is read in `src/mounts.rs`.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::Path;

use brush_core::rawbytes;

use crate::builtin_io::{gnu_quote, os_error_text};
use crate::getopt::{Item, Spec, scan};
use crate::human::Unit;
use crate::ls::{quotef, text_width};
use crate::mounts::{Mount, Usage, mounts, usage};
use crate::tool::{Io, tool};

tool!(Df, "df", "how much room file systems have left", df);

const DF: Spec = Spec {
    flags: "aihHklmPTv",
    valued: "BFtx",
    long: &[
        ("all", false),
        ("block-size", true),
        ("inodes", false),
        ("human-readable", false),
        ("si", false),
        ("local", false),
        ("output", false),
        ("portability", false),
        ("print-type", false),
        ("sync", false),
        ("no-sync", false),
        ("total", false),
        ("type", true),
        ("exclude-type", true),
        ("help", false),
        ("version", false),
    ],
    optional: &["output"],
};

const USAGE: &str = "Usage: df [OPTION]... [FILE]...
Tell how much room the file system that holds each FILE has left. Without FILE, tell it of all that are mounted.

Which file systems:
  -a, --all                  also those without files of their own, those shown before and those nobody may look at
  -l, --local                only those of this machine
  -t, --type=TYPE            only those of a type, such as ext4; -t may be given several times
  -x, --exclude-type=TYPE    none of a type
      --total                a line with the sum of all at the end

What is shown:
  -i, --inodes               how many files there are and may be, not how much room
  -T, --print-type           the type too
  -P, --portability          the table as POSIX has it
      --output[=FIELDS]      the FIELDS, or all of them without FIELDS

How sizes are shown:
  -h, --human-readable       like 1K, 234M and 2G
  -H, --si                   the same, with 1000 for a K
  -B, --block-size=SIZE      in blocks of SIZE, such as 1M
  -k                         in blocks of 1K
      --sync                 write everything to the disks first
      --no-sync              do not; that is so without it
  -v                         nothing
      --help                 show this help
      --version              show the version

FIELDS is a list with commas between: source, fstype, itotal, iused, iavail, ipcent, size, used, avail, pcent, file, target.
SIZE is a number with K, M, G and so on (1024) or KB, MB and so on (1000). Without a block size, $DF_BLOCK_SIZE, $BLOCK_SIZE or $BLOCKSIZE count, else 1024, or 512 with $POSIXLY_CORRECT.
";

/// A column of the table.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Field {
    Source,
    Type,
    Files,
    UsedFiles,
    FreeFiles,
    FilesPercent,
    Size,
    Used,
    Available,
    Percent,
    File,
    Target,
}

/// The columns by the names `--output` knows them by, in the order it shows them in.
const FIELDS: [(&str, Field); 12] = [
    ("source", Field::Source),
    ("fstype", Field::Type),
    ("itotal", Field::Files),
    ("iused", Field::UsedFiles),
    ("iavail", Field::FreeFiles),
    ("ipcent", Field::FilesPercent),
    ("size", Field::Size),
    ("used", Field::Used),
    ("avail", Field::Available),
    ("pcent", Field::Percent),
    ("file", Field::File),
    ("target", Field::Target),
];

impl Field {
    /// The width it has at least, whether numbers stand to its right, and what its head says.
    const fn shape(self) -> (usize, bool, &'static str) {
        match self {
            Self::Source => (14, false, "Filesystem"),
            Self::Type => (4, false, "Type"),
            Self::Files => (5, true, "Inodes"),
            Self::UsedFiles => (5, true, "IUsed"),
            Self::FreeFiles => (5, true, "IFree"),
            Self::FilesPercent => (4, true, "IUse%"),
            Self::Size => (5, true, "Size"),
            Self::Used => (5, true, "Used"),
            Self::Available => (5, true, "Avail"),
            Self::Percent => (4, true, "Use%"),
            Self::File => (0, false, "File"),
            Self::Target => (0, false, "Mounted on"),
        }
    }
}

/// Which table is shown.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Table {
    Usual,
    Files,
    People,
    Posix,
    Chosen,
}

/// What a command line asks for.
struct Line {
    unit: Option<Unit>,
    table: Table,
    is_posix: bool,
    shows_all: bool,
    is_local: bool,
    shows_type: bool,
    has_total: bool,
    syncs: bool,
    fields: Vec<Field>,
    types: Vec<String>,
    unwanted: Vec<String>,
    files: Vec<String>,
}

/// Why a command line cannot be followed.
enum Fault {
    /// It is misused: the help is pointed to.
    Misused(String),
    Plain(String),
}

/// How much is in use of something: of blocks, or of files.
#[derive(Clone, Copy, Default)]
struct Share {
    /// The bytes of one.
    unit: u64,
    all: Option<u64>,
    /// What is free, for the system too.
    free: Option<u64>,
    available: Option<i128>,
}

impl Share {
    /// What is in use; less than nothing where more is free than there is.
    fn used(self) -> Option<i128> {
        Some(i128::from(self.all?) - i128::from(self.free?))
    }

    /// How much of what a user may take is in use, in hundredths.
    fn percent(self) -> String {
        let (Some(used), Some(available)) = (self.used(), self.available) else { return "-".to_owned() };
        let all = used + available;
        let most = i128::from(u64::MAX);
        if used >= 0 && used <= most / 100 && all > 0 && all <= most {
            return format!("{}%", (used * 100 + all - 1) / all);
        }
        if all == 0 {
            return "-".to_owned();
        }
        let exact = used as f64 * 100.0 / all as f64;
        let whole = exact.trunc();
        let shown = if whole - 1.0 < exact && exact <= whole + 1.0 { if whole < exact { whole + 1.0 } else { whole } } else { exact };
        if shown < 0.0 { "-".to_owned() } else { format!("{shown:.0}%") }
    }

    /// Adds another, in bytes, or in files. @param more: the other.
    fn add(&mut self, more: Self) {
        // @param sum: what there is so far; @param n: how many more.
        let add =
            |sum: &mut Option<u64>, n: Option<u64>| *sum = Some(sum.unwrap_or(0).saturating_add(n.unwrap_or(0).saturating_mul(more.unit)));
        add(&mut self.all, more.all);
        add(&mut self.free, more.free);
        self.available = Some(self.available.unwrap_or(0) + more.available.unwrap_or(0) * i128::from(more.unit));
    }
}

/// A line of the table before it is written.
struct Row<'a> {
    source: &'a str,
    kind: &'a str,
    target: &'a str,
    file: &'a str,
    room: Share,
    files: Share,
}

/// Runs `df`; returns its status.
/// @param io: the command's streams. @param args: its arguments.
fn df(io: &mut Io, args: &[&str]) -> u8 {
    let mut line = Line::new();
    for item in scan(args, &DF) {
        let done = match item {
            Err(message) => Err(Fault::Misused(message)),
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(Item::Long("version", _)) => return io.say(concat!("df (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Ok(item) => line.take(item),
        };
        match done {
            Ok(()) => {}
            Err(Fault::Misused(message)) => return io.misused("df", &message),
            Err(Fault::Plain(message)) => {
                io.complain("df", &message);
                return 1;
            }
        }
    }
    Report::new(line.settle(io)).run(io)
}

impl Line {
    fn new() -> Self {
        Self {
            unit: None,
            table: Table::Usual,
            is_posix: false,
            shows_all: false,
            is_local: false,
            shows_type: false,
            has_total: false,
            syncs: false,
            fields: Vec::new(),
            types: Vec::new(),
            unwanted: Vec::new(),
            files: Vec::new(),
        }
    }

    /// Takes an option or an operand. @param item: the option.
    fn take(&mut self, item: Item) -> Result<(), Fault> {
        match item {
            Item::Operand(file) => self.files.push(file),
            Item::Short('a', _) | Item::Long("all", _) => self.shows_all = true,
            Item::Short('h', _) | Item::Long("human-readable", _) => self.unit = Some(Unit::PEOPLE),
            Item::Short('H', _) | Item::Long("si", _) => self.unit = Some(Unit::PEOPLE_SI),
            Item::Short('k', _) => self.unit = Some(Unit::blocks(1 << 10)),
            Item::Short('m', _) => self.unit = Some(Unit::blocks(1 << 20)),
            Item::Short('l', _) | Item::Long("local", _) => self.is_local = true,
            Item::Short('i', _) | Item::Long("inodes", _) => {
                self.beside_output("-i")?;
                self.table = Table::Files;
            }
            Item::Short('T', _) | Item::Long("print-type", _) => {
                self.beside_output("-T")?;
                self.shows_type = true;
            }
            Item::Short('P', _) | Item::Long("portability", _) => {
                self.beside_output("-P")?;
                self.is_posix = true;
            }
            Item::Long("sync", _) => self.syncs = true,
            Item::Long("no-sync", _) => self.syncs = false,
            Item::Long("total", _) => self.has_total = true,
            Item::Short('t' | 'F', kind) | Item::Long("type", kind) => self.types.extend(kind),
            Item::Short('x', kind) | Item::Long("exclude-type", kind) => self.unwanted.extend(kind),
            Item::Long("output", fields) => self.choose(fields.as_deref())?,
            Item::Short(_, Some(size)) => self.unit = Some(Unit::read(&size).map_err(|wrong| Fault::Plain(wrong.told("-B", &size)))?),
            Item::Long(_, Some(size)) => {
                self.unit = Some(Unit::read(&size).map_err(|wrong| Fault::Plain(wrong.told("--block-size", &size)))?)
            }
            Item::Short(..) | Item::Long(..) => {}
        }
        Ok(())
    }

    /// Refuses an option that `--output` leaves no room for. @param option: the option.
    fn beside_output(&self, option: &str) -> Result<(), Fault> {
        if self.table == Table::Chosen {
            Err(Fault::Misused(format!("options {option} and --output are mutually exclusive")))
        } else {
            Ok(())
        }
    }

    /// Takes the columns of `--output`. @param fields: their names, if there are any.
    fn choose(&mut self, fields: Option<&str>) -> Result<(), Fault> {
        let other = match () {
            () if self.table == Table::Files => Some("-i"),
            () if self.is_posix && self.table == Table::Usual => Some("-P"),
            () if self.shows_type => Some("-T"),
            () => None,
        };
        if let Some(option) = other {
            return Err(Fault::Misused(format!("options {option} and --output are mutually exclusive")));
        }
        self.table = Table::Chosen;
        for name in fields.into_iter().flat_map(|names| names.split(',')) {
            let field = FIELDS.iter().find(|(known, _)| *known == name).map(|&(_, field)| field);
            let field = field.ok_or_else(|| Fault::Misused(format!("option --output: field {} unknown", gnu_quote(name))))?;
            if self.fields.contains(&field) {
                return Err(Fault::Misused(format!("option --output: field {} used more than once", gnu_quote(name))));
            }
            self.fields.push(field);
        }
        Ok(())
    }

    /// Settles the unit, the table and its columns once all options are known. @param io: gives the environment.
    fn settle(mut self, io: &Io) -> Self {
        let blocks = Unit::blocks(if io.env("POSIXLY_CORRECT").is_some() { 512 } else { 1024 });
        let unit =
            self.unit.unwrap_or_else(|| if self.is_posix { blocks } else { Unit::of_environment(&|name| io.env(name), "DF_BLOCK_SIZE") });
        self.unit = Some(unit);
        if self.table == Table::Usual {
            self.table = match () {
                () if unit.is_for_people() => Table::People,
                () if self.is_posix => Table::Posix,
                () => Table::Usual,
            };
        }
        if self.table == Table::Chosen {
            if self.fields.is_empty() {
                self.fields.extend(FIELDS.iter().map(|&(_, field)| field));
            }
            return self;
        }
        self.fields.push(Field::Source);
        if self.shows_type {
            self.fields.push(Field::Type);
        }
        self.fields.extend(if self.table == Table::Files {
            [Field::Files, Field::UsedFiles, Field::FreeFiles, Field::FilesPercent]
        } else {
            [Field::Size, Field::Used, Field::Available, Field::Percent]
        });
        self.fields.push(Field::Target);
        self
    }

    /// Whether the options keep a file system. @param mount: the file system.
    fn wants(&self, mount: &Mount) -> bool {
        let is_shown = self.shows_all || !self.files.is_empty();
        !(mount.is_remote && self.is_local || mount.is_dummy && !is_shown) && self.wants_type(&mount.kind)
    }

    /// Whether `-t` and `-x` keep a type. @param kind: the type.
    fn wants_type(&self, kind: &str) -> bool {
        (self.types.is_empty() || self.types.iter().any(|wanted| wanted == kind)) && !self.unwanted.iter().any(|unwanted| unwanted == kind)
    }

    /// What stands over a column. @param field: the column.
    fn head(&self, field: Field) -> String {
        let unit = self.unit.unwrap_or(Unit::PEOPLE);
        match (field, self.table) {
            (Field::Size, Table::Usual) => format!("{}-blocks", unit.name()),
            (Field::Size, Table::Chosen) if !unit.is_for_people() => format!("{}-blocks", unit.name()),
            (Field::Size, Table::Posix) => format!("{}-blocks", unit.size),
            (Field::Available, Table::Usual | Table::Posix) => "Available".to_owned(),
            (Field::Percent, Table::Posix) => "Capacity".to_owned(),
            _ => field.shape().2.to_owned(),
        }
    }
}

/// The table while it grows.
struct Report {
    line: Line,
    rows: Vec<Vec<String>>,
    /// The sum of all rows: of room in bytes, and of files.
    total: (Share, Share),
    status: u8,
}

/// The file systems that were met, by what tells them apart.
#[derive(Default)]
struct Seen {
    /// The file system, and which one with the same `id` was met before it.
    met: Vec<(usize, Option<usize>)>,
    last: HashMap<u64, usize>,
}

impl Seen {
    /// Adds a file system. @param id: what tells it from others; @param mount: which it is; @param before: the one before it in the row of those that are alike.
    fn add(&mut self, id: u64, mount: usize, before: Option<usize>) {
        self.met.push((mount, before));
        self.last.insert(id, self.met.len() - 1);
    }
}

impl Report {
    /// @param line: what is asked for.
    fn new(line: Line) -> Self {
        let none = Share { unit: 1, all: Some(0), free: Some(0), available: Some(0) };
        Self { line, rows: Vec::new(), total: (none, none), status: 0 }
    }

    /// Writes the table; returns the status. @param io: the command's streams.
    fn run(mut self, io: &mut Io) -> u8 {
        let both = self.line.types.iter().rev().filter(|kind| self.line.unwanted.contains(kind));
        let both: Vec<_> = both.map(|kind| format!("file system type {} both selected and excluded", gnu_quote(&kind[..]))).collect();
        if !both.is_empty() {
            both.iter().for_each(|message| io.complain("df", message));
            return 1;
        }
        let files: Vec<_> = self.line.files.iter().map(|file| (file.clone(), io.followed(file))).collect();
        let mut found = Vec::new();
        for (name, path) in &files {
            match system::Operand::look_at(path) {
                Ok(operand) => found.push((&name[..], path.as_path(), operand)),
                Err(e) => self.fail(io, name, &e),
            }
        }
        let table = match mounts() {
            Ok(table) => table,
            Err(e) => {
                let narrows = files.is_empty()
                    || self.line.shows_all
                    || self.line.is_local
                    || !self.line.types.is_empty()
                    || !self.line.unwanted.is_empty();
                let warning = if narrows { "" } else { "Warning: " };
                io.complain("df", &format!("{warning}cannot read table of mounted file systems: {}", os_error_text(&e)));
                if narrows {
                    return 1;
                }
                Vec::new()
            }
        };
        if self.line.syncs {
            system::sync();
        }
        if files.is_empty() {
            self.all(io, &table);
        } else {
            for (name, path, operand) in found {
                self.operand(io, &table, name, path, &operand);
            }
        }
        if self.rows.is_empty() {
            if self.status == 0 {
                io.complain("df", "no file systems processed");
            }
            return 1;
        }
        if self.line.has_total {
            let target = if self.line.fields.contains(&Field::Source) { "-" } else { "total" };
            let (room, files) = self.total;
            self.push(&Row { source: "total", kind: "-", target, file: "-", room, files });
        }
        self.write(io)
    }

    /// Tells of a file that cannot be looked at. @param io: the command's streams; @param name: the file; @param e: why.
    fn fail(&mut self, io: &mut Io, name: &str, e: &std::io::Error) {
        io.complain("df", &format!("{}: {}", quotef(name), os_error_text(e)));
        self.status = 1;
    }

    /// Shows all file systems that are asked for. @param io: the command's streams; @param table: what is mounted.
    fn all(&mut self, io: &mut Io, table: &[Mount]) {
        let seen = self.once_each(table);
        let order: Vec<usize> =
            if self.line.shows_all { (0..table.len()).collect() } else { seen.met.iter().map(|&(mount, _)| mount).collect() };
        for mount in order {
            let mount = &table[mount];
            if !self.line.wants(mount) || !system::is_a_place(&mount.dir) {
                continue;
            }
            let dir = rawbytes::to_os(&mount.dir).into_owned();
            let dir = Path::new(&dir);
            // @param id: tells a file system from others. What is mounted there now may be another one.
            let is_covered = |id: u64| {
                let now = seen.last.get(&id).map(|&last| &table[seen.met[last].0]);
                now.is_some_and(|now| now.device != mount.device && !(now.is_remote && mount.is_remote))
            };
            let nothing = ("-", Usage::default());
            let (kind, room) = match usage(dir) {
                Ok(_) if self.line.shows_all && system::id_of(dir, mount).is_some_and(is_covered) => nothing,
                Ok(room) => (&mount.kind[..], room),
                Err(e) if system::is_out_of_reach(&e) => {
                    if !self.line.shows_all {
                        continue;
                    }
                    nothing
                }
                Err(e) => {
                    self.fail(io, &mount.dir, &e);
                    continue;
                }
            };
            let source = system::whole_name(&mount.device);
            self.add(&source, kind, &mount.dir, "-", &room);
        }
    }

    /// Leaves out what is mounted several times: the place nearest to the root is kept, and one that names a device rather than one that does not. @param table: what is mounted.
    fn once_each(&self, table: &[Mount]) -> Seen {
        let mut seen = Seen::default();
        for (number, mount) in table.iter().enumerate() {
            let id = if self.line.wants(mount) { system::id_of(Path::new(&*rawbytes::to_os(&mount.dir)), mount) } else { None };
            let before = id.and_then(|id| seen.last.get(&id).copied());
            let mut next = before;
            let mut is_double = false;
            while let Some(at) = next {
                let (other, before) = seen.met[at];
                let other = &table[other];
                let is_nearer = other.dir.len() > mount.dir.len();
                let is_below = other.root.len() < mount.root.len();
                let is_other = other.device != mount.device;
                if !self.line.has_total && mount.is_remote && other.is_remote && is_other {
                    next = before;
                    continue;
                }
                if (mount.device.contains('/') && !other.device.contains('/'))
                    || (is_nearer && !is_below)
                    || (is_other && other.dir == mount.dir)
                {
                    seen.met[at].0 = number;
                }
                is_double = true;
                break;
            }
            if !is_double {
                seen.add(id.unwrap_or(mount.id), number, before);
            }
        }
        seen
    }

    /// Shows the file system that holds an operand. @param io: the command's streams; @param table: what is mounted; @param name: the operand; @param path: where it is; @param operand: what is known of it.
    fn operand(&mut self, io: &mut Io, table: &[Mount], name: &str, path: &Path, operand: &system::Operand) {
        let (mount, room, asked) = match operand.mount(table, path) {
            #[cfg(unix)]
            Found::Covered => {
                io.complain("df", &format!("cannot access {}: over-mounted by another device", crate::ls::quoteaf(name)));
                self.status = 1;
                return;
            }
            Found::Unknown(dir) => (Mount { device: "-".to_owned(), dir, ..Mount::default() }, usage(path), name.to_owned()),
            Found::Holds(mount) => (mount, usage(path), name.to_owned()),
            #[cfg(unix)]
            Found::Device(mount) => {
                let dir = mount.dir.clone();
                (mount, usage(Path::new(&*rawbytes::to_os(&dir))), dir)
            }
        };
        if !mount.kind.is_empty() && !self.line.wants(&mount) {
            return;
        }
        let kind = if mount.kind.is_empty() { "-" } else { &mount.kind };
        match room {
            Ok(room) => self.add(&mount.device, kind, &mount.dir, name, &room),
            Err(e) => self.fail(io, &asked, &e),
        }
    }

    /// Adds a file system to the table, and to the sum. @param source: what is mounted; @param kind: its type; @param target: where; @param file: the operand; @param room: how much is in use.
    fn add(&mut self, source: &str, kind: &str, target: &str, file: &str, room: &Usage) {
        if room.blocks == Some(0) && !self.line.shows_all && self.line.files.is_empty() {
            return;
        }
        let blocks = Share { unit: room.block, all: room.blocks, free: room.free, available: room.available };
        let files = Share { unit: 1, all: room.files, free: room.free_files, available: room.free_files.map(i128::from) };
        self.total.0.add(blocks);
        self.total.1.add(files);
        self.push(&Row { source, kind, target, file, room: blocks, files });
    }

    /// Adds a line to the table. Files are counted one by one, and shown as sizes are. @param row: what is in it.
    fn push(&mut self, row: &Row) {
        if self.rows.is_empty() {
            self.rows.push(self.line.fields.iter().map(|&field| self.line.head(field)).collect());
        }
        let blocks = self.line.unit.unwrap_or(Unit::PEOPLE);
        let one = blocks.of_ones();
        // @param n: how many; @param share: of what; @param unit: how to show it.
        let shown = |n: Option<i128>, share: Share, unit: Unit| {
            n.map_or_else(
                || "-".to_owned(),
                |n| {
                    let size = unit.show(u64::try_from(n.unsigned_abs()).unwrap_or(u64::MAX), share.unit);
                    if n < 0 { format!("-{size}") } else { size }
                },
            )
        };
        // @param field: the column.
        let cell = |field: &Field| match *field {
            Field::Source => plain(row.source),
            Field::Type => plain(row.kind),
            Field::File => plain(row.file),
            Field::Target => plain(row.target),
            Field::Size => shown(row.room.all.map(i128::from), row.room, blocks),
            Field::Used => shown(row.room.used(), row.room, blocks),
            Field::Available => shown(row.room.available, row.room, blocks),
            Field::Percent => row.room.percent(),
            Field::Files => shown(row.files.all.map(i128::from), row.files, one),
            Field::UsedFiles => shown(row.files.used(), row.files, one),
            Field::FreeFiles => shown(row.files.available, row.files, one),
            Field::FilesPercent => row.files.percent(),
        };
        let cells = self.line.fields.iter().map(cell).collect();
        self.rows.push(cells);
    }

    /// Writes the table; returns the status. @param io: the command's streams.
    fn write(&self, io: &mut Io) -> u8 {
        // @param cell: a cell; nothing for one that no width is known of.
        let width = |cell: &str| Some(text_width(&rawbytes::encode(cell))).filter(|&width| width > 0 || cell.is_empty());
        let mut widths: Vec<_> = self.line.fields.iter().map(|field| field.shape().0).collect();
        for row in &self.rows {
            for (cell, most) in row.iter().zip(&mut widths) {
                *most = (*most).max(width(cell).unwrap_or(0));
            }
        }
        let mut text = String::new();
        for row in &self.rows {
            for (at, cell) in row.iter().enumerate() {
                if at > 0 {
                    text.push(' ');
                }
                let gap = " ".repeat(width(cell).map_or(0, |width| widths[at] - width));
                let is_last = at + 1 == row.len();
                match self.line.fields[at].shape().1 {
                    true => text.extend([&gap, &cell[..]]),
                    false if is_last => text.push_str(cell),
                    false => text.extend([&cell[..], &gap]),
                }
            }
            text.push('\n');
        }
        let _ = io.out.write_all(&rawbytes::encode(&text));
        self.status
    }
}

/// A name as it stands in the table, without control characters. @param text: the name.
fn plain(text: &str) -> String {
    text.chars().map(|c| if c.is_ascii_control() { '?' } else { c }).collect()
}

/// What an operand shows of file systems.
enum Found {
    /// The file system that holds it.
    Holds(Mount),
    /// It is a device, and what is on it is mounted.
    #[cfg(unix)]
    Device(Mount),
    /// It is a device that something else is mounted over.
    #[cfg(unix)]
    Covered,
    /// It is on a file system that the table does not have, mounted on this folder.
    Unknown(String),
}

#[cfg(unix)]
mod system {
    use std::fs::{Metadata, OpenOptions};
    use std::io;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};

    use brush_core::rawbytes;

    use super::{Found, Mount};
    use crate::mounts;

    /// Whether a mount has a place of its own. @param dir: the folder it is mounted on.
    pub(super) fn is_a_place(dir: &str) -> bool {
        dir.starts_with('/')
    }

    /// Writes everything to the disks.
    pub(super) fn sync() {
        // SAFETY: the call takes nothing and cannot fail.
        unsafe { libc::sync() };
    }

    /// Whether a file system cannot be looked at for reasons that are no fault where all are asked for. @param e: the error.
    pub(super) fn is_out_of_reach(e: &io::Error) -> bool {
        matches!(e.raw_os_error(), Some(libc::EACCES | libc::ENOENT))
    }

    /// What tells the file system that is mounted on a folder now, if it can be reached. @param dir: the folder; @param _mount: what the table says of it.
    pub(super) fn id_of(dir: &Path, _mount: &Mount) -> Option<u64> {
        mounts::id_of(dir).ok()
    }

    /// A device by its plain name, where it is named by a long number (`/dev/disk/by-uuid/…`). @param device: the device.
    pub(super) fn whole_name(device: &str) -> String {
        // @param tail: the end of its name.
        let is_number = |tail: &[u8]| tail.iter().all(|&byte| byte == b'-' || byte.is_ascii_hexdigit());
        let is_long = device.as_bytes().split_last_chunk::<36>().is_some_and(|(head, tail)| !head.is_empty() && is_number(tail));
        if is_long { canonical(Path::new(device)).unwrap_or_else(|| device.to_owned()) } else { device.to_owned() }
    }

    /// The path of a file without links, if there is such a file. @param path: the file.
    fn canonical(path: &Path) -> Option<String> {
        path.canonicalize().ok().map(|path| rawbytes::path_text(&path).into_owned())
    }

    /// The device of a mount, without links where it names a file. @param mount: the mount.
    fn device_of(mount: &Mount) -> String {
        let whole = mount.device.starts_with('/').then(|| canonical(&file(&mount.device))).flatten();
        whole.unwrap_or_else(|| mount.device.clone())
    }

    /// The path that a name of the table stands for. @param name: the name.
    fn file(name: &str) -> PathBuf {
        rawbytes::to_os(name).into_owned().into()
    }

    /// Whether a file system is still what the table says is mounted there. @param mount: the mount; @param id: what tells the file system.
    fn is_there(mount: &Mount, id: u64) -> bool {
        mounts::id_of(&file(&mount.dir)).is_ok_and(|now| now == id)
    }

    /// A file whose file system is asked for.
    pub(super) struct Operand(Metadata);

    impl Operand {
        /// Looks at a file; it is opened, for what is mounted only when it is needed. @param path: the file.
        pub(super) fn look_at(path: &Path) -> io::Result<Self> {
            let opened = OpenOptions::new().read(true).custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK).open(path);
            match opened {
                Ok(file) => file.metadata().map(Self),
                Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => Err(e),
                Err(_) => path.metadata().map(Self),
            }
        }

        /// The file system it shows. @param table: what is mounted; @param path: the file.
        pub(super) fn mount(&self, table: &[Mount], path: &Path) -> Found {
            let kind = self.0.file_type();
            let of_device = if kind.is_block_device() || kind.is_char_device() { on_device(table, path) } else { None };
            of_device.unwrap_or_else(|| self.holder(table, path))
        }

        /// The file system that holds it. @param table: what is mounted; @param path: the file.
        fn holder(&self, table: &[Mount], path: &Path) -> Found {
            let id = self.0.dev();
            let whole = path.canonicalize().ok();
            // @param best: the best so far; @param mount: another. One that holds no files does not take the place of one that does.
            let may_follow =
                |best: Option<&Mount>, mount: &Mount| mount.kind != "lofs" && best.is_none_or(|best| best.is_dummy || !mount.is_dummy);
            let mut best = None;
            for mount in table {
                let is_longer = best.is_none_or(|best: &Mount| best.dir.len() <= mount.dir.len());
                if may_follow(best, mount) && is_longer && whole.as_ref().is_some_and(|whole| whole.starts_with(file(&mount.dir))) {
                    best = Some(mount);
                }
            }
            best = best.filter(|mount| is_there(mount, id));
            if best.is_none() {
                for mount in table {
                    if mount.id == id && may_follow(best, mount) && is_there(mount, id) {
                        best = Some(mount);
                    }
                }
            }
            match best {
                Some(mount) => Found::Holds(mount.clone()),
                None => Found::Unknown(self.top(whole.as_deref().unwrap_or(path))),
            }
        }

        /// The highest folder above it that is on the same file system. @param path: the file.
        fn top(&self, path: &Path) -> String {
            let mut top = if self.0.is_dir() { path } else { path.parent().unwrap_or(path) };
            while let Some(above) = top.parent().filter(|above| mounts::id_of(above).is_ok_and(|id| id == self.0.dev())) {
                top = above;
            }
            rawbytes::path_text(top).into_owned()
        }
    }

    /// Where a device is mounted, if it is: the place nearest to the root that can be reached. @param table: what is mounted; @param path: the device.
    fn on_device(table: &[Mount], path: &Path) -> Option<Found> {
        let device = canonical(path).unwrap_or_else(|| rawbytes::path_text(path).into_owned());
        let mut best: Option<(&Mount, bool)> = None;
        let mut is_covered = false;
        for mount in table.iter().filter(|mount| device_of(mount) == device) {
            is_covered = table.iter().rfind(|last| last.dir == mount.dir).is_some_and(|last| device_of(last) != device);
            if is_covered || best.is_some_and(|(best, is_reached)| is_reached && best.dir.len() <= mount.dir.len()) {
                continue;
            }
            let is_reached = file(&mount.dir).metadata().is_ok();
            if is_reached || best.is_none_or(|(best, was_reached)| !was_reached && mount.dir.len() < best.dir.len()) {
                best = Some((mount, is_reached));
            }
        }
        match best {
            Some((mount, _)) => Some(Found::Device(mount.clone())),
            None => is_covered.then_some(Found::Covered),
        }
    }
}

#[cfg(windows)]
mod system {
    use std::io;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_NOT_READY, ERROR_PATH_NOT_FOUND, ERROR_UNRECOGNIZED_VOLUME, FVE_E_LOCKED_VOLUME,
    };

    use super::{Found, Mount};

    /// Whether a mount has a place of its own; all have. @param _dir: the folder it is mounted on.
    pub(super) fn is_a_place(_dir: &str) -> bool {
        true
    }

    /// Windows has nothing that writes all drives.
    pub(super) fn sync() {}

    /// Whether a drive has nothing in it, is locked, or is not for this user. @param e: the error.
    pub(super) fn is_out_of_reach(e: &io::Error) -> bool {
        let known = [ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_NOT_READY, ERROR_PATH_NOT_FOUND, ERROR_UNRECOGNIZED_VOLUME];
        e.raw_os_error().is_some_and(|code| code == FVE_E_LOCKED_VOLUME || known.iter().any(|&known| known.cast_signed() == code))
    }

    /// What tells a volume from others. @param _dir: where it is; @param mount: the volume.
    pub(super) fn id_of(_dir: &Path, mount: &Mount) -> Option<u64> {
        Some(mount.id)
    }

    /// The name of a device as it is. @param device: the device.
    pub(super) fn whole_name(device: &str) -> String {
        device.to_owned()
    }

    /// A file whose volume is asked for.
    pub(super) struct Operand;

    impl Operand {
        /// Looks whether there is such a file. @param path: the file.
        pub(super) fn look_at(path: &Path) -> io::Result<Self> {
            path.metadata().map(|_| Self).map_err(|e| crate::builtin_io::unix_error(path, e))
        }

        /// The volume that holds it. @param _table: what is mounted; @param path: the file.
        pub(super) fn mount(&self, _table: &[Mount], path: &Path) -> Found {
            crate::mounts::holding(path).map_or_else(|_| Found::Unknown("-".to_owned()), Found::Holds)
        }
    }
}
