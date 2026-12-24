//! `rm`, `rmdir` and `unlink` after GNU coreutils 9.12: options, messages, questions, statuses, and going on after what cannot be removed. See `docs/file-tools.md`.

use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::Path;

use brush_core::rawbytes;

use crate::builtin_io::{is_separator, last_name, remove, remove_folder, unix_error};
use crate::getopt::{Item, Spec, argmatch, scan, scan_with_origins};
use crate::ls::quoteaf;
use crate::tool::{Io, tool};

tool!(Rm, "rm", "remove files, or folders with all they hold", rm);
tool!(Rmdir, "rmdir", "remove empty folders", rmdir);
tool!(Unlink, "unlink", "remove one file", unlink);

const RM: Spec = Spec {
    flags: "dfirvIR",
    valued: "",
    long: &[
        ("force", false),
        ("interactive", false),
        ("one-file-system", false),
        ("no-preserve-root", false),
        ("preserve-root", false),
        ("-presume-input-tty", false),
        ("recursive", false),
        ("dir", false),
        ("verbose", false),
        ("help", false),
        ("version", false),
    ],
    optional: &["interactive", "preserve-root"],
};

const RMDIR: Spec = Spec {
    flags: "pv",
    valued: "",
    long: &[
        ("ignore-fail-on-non-empty", false),
        ("path", false),
        ("parents", false),
        ("verbose", false),
        ("help", false),
        ("version", false),
    ],
    optional: &[],
};

const UNLINK: Spec = Spec { flags: "", valued: "", long: &[("help", false), ("version", false)], optional: &[] };

const RM_USAGE: &str = "Usage: rm [OPTION]... [FILE]...
Remove files, and with -r folders and all they hold.

  -f, --force                 never ask, and pass over what is not there
  -i, --interactive[=always]  ask before each removal
  -I, --interactive=once      ask once for more than three files, or for -r
      --interactive=never     never ask
  -r, -R, --recursive         remove folders and all they hold
  -d, --dir                   remove empty folders
  -v, --verbose               name what is removed
      --one-file-system       with -r, leave folders of other file systems
      --no-preserve-root      let -r remove '/'
      --preserve-root[=all]   do not (default); 'all' also leaves mount points
      --help                  show this help
      --version               show the version
";

const RMDIR_USAGE: &str = "Usage: rmdir [OPTION]... DIRECTORY...
Remove folders that are empty.

  -p, --parents                   then the folders above it, as DIRECTORY names them
      --ignore-fail-on-non-empty  leave a folder that is not empty without an error
  -v, --verbose                   name each folder first
      --help                      show this help
      --version                   show the version
";

const UNLINK_USAGE: &str = "Usage: unlink FILE
Remove one file.

      --help     show this help
      --version  show the version
";

/// What `rm` asks before it removes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asks {
    Nothing,
    /// Before what is write-protected, if somebody is there to answer.
    Protected,
    Everything,
}

/// When `--interactive` asks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum When {
    Never,
    Once,
    Always,
}

/// What was asked for.
#[derive(Clone, Copy)]
struct Options {
    asks: Asks,
    asks_once: bool,
    passes_missing: bool,
    is_recursive: bool,
    takes_empty: bool,
    is_verbose: bool,
    is_one_system: bool,
    keeps_root: bool,
    keeps_mounts: bool,
}

/// An answer to whether something is to go.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Answer {
    Unasked,
    Yes,
    No,
}

/// A name in a folder.
struct Entry {
    name: OsString,
    is_folder: bool,
}

/// A folder that is being emptied.
struct Level {
    folder: tree::Folder,
    names: tree::Names,
    name: OsString,
    /// How much of the path shown is this folder's.
    shown: usize,
    /// Whether something in it stays.
    is_kept: bool,
}

/// What came of a name.
enum Outcome {
    /// It is gone, or was left at the word of the user, who is still asked about the folders above it.
    Passed,
    /// It keeps the folders above it.
    Stays,
    /// It is a folder, to be emptied first.
    Entered(Level),
}

/// Runs `rm`; returns its status.
/// @param io: the command's streams. @param args: its arguments.
fn rm(io: &mut Io, args: &[&str]) -> u8 {
    let mut o = Options {
        asks: Asks::Protected,
        asks_once: false,
        passes_missing: false,
        is_recursive: false,
        takes_empty: false,
        is_verbose: false,
        is_one_system: false,
        keeps_root: true,
        keeps_mounts: false,
    };
    let (mut files, mut has_asker) = (Vec::new(), io.in_is_tty);
    for item in scan_with_origins(args, &RM) {
        let (origin, item) = match item {
            Ok(item) => item,
            Err(message) => return misused(io, args, &message),
        };
        let when = match item {
            Item::Short('f', _) | Item::Long("force", _) => {
                o.passes_missing = true;
                When::Never
            }
            Item::Short('i', _) | Item::Long("interactive", None) => When::Always,
            Item::Short('I', _) => When::Once,
            Item::Long("interactive", Some(when)) => match argmatch("--interactive", &when, &WHEN) {
                Ok(when) => when,
                Err(message) => return io.misused("rm", &message),
            },
            item => {
                match item {
                    Item::Short('r' | 'R', _) | Item::Long("recursive", _) => o.is_recursive = true,
                    Item::Short('d', _) | Item::Long("dir", _) => o.takes_empty = true,
                    Item::Short('v', _) | Item::Long("verbose", _) => o.is_verbose = true,
                    Item::Long("one-file-system", _) => o.is_one_system = true,
                    Item::Long("no-preserve-root", _) if args[origin] != "--no-preserve-root" => {
                        io.complain("rm", "you may not abbreviate the --no-preserve-root option");
                        return 1;
                    }
                    Item::Long("no-preserve-root", _) => o.keeps_root = false,
                    Item::Long("preserve-root", None) => o.keeps_root = true,
                    Item::Long("preserve-root", Some(what)) if what == "all" => (o.keeps_root, o.keeps_mounts) = (true, true),
                    Item::Long("preserve-root", Some(what)) => {
                        io.complain("rm", &format!("unrecognized --preserve-root argument: {}", quoteaf(&what)));
                        return 1;
                    }
                    Item::Long("-presume-input-tty", _) => has_asker = true,
                    Item::Long("help", _) => return io.say(RM_USAGE),
                    Item::Long(..) => return io.say(concat!("rm (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
                    Item::Operand(file) => files.push(file),
                    Item::Short(..) => {}
                }
                continue;
            }
        };
        o.asks_once = when == When::Once;
        (o.asks, o.passes_missing) = match when {
            When::Never => (Asks::Nothing, o.passes_missing),
            When::Once => (Asks::Protected, false),
            When::Always => (Asks::Everything, false),
        };
    }
    if files.is_empty() {
        return if o.passes_missing { 0 } else { io.misused("rm", "missing operand") };
    }
    if o.asks_once && (o.is_recursive || files.len() > 3) {
        let (many, how) = (if files.len() == 1 { "" } else { "s" }, if o.is_recursive { " recursively" } else { "" });
        if !asks(io, &format!("rm: remove {} argument{many}{how}? ", files.len())) {
            return 0;
        }
    }
    let mut removal = Removal { tool: "rm", has_asker, io, o, status: 0, system: 0 };
    files.iter().for_each(|file| removal.operand(file));
    removal.status
}

const WHEN: [(&str, When); 6] = [
    ("never", When::Never),
    ("no", When::Never),
    ("none", When::Never),
    ("once", When::Once),
    ("always", When::Always),
    ("yes", When::Always),
];

/// Refuses a command line, and says how to remove a file whose name begins with `-`.
/// @param io: the command's streams. @param args: its arguments. @param message: what is wrong.
fn misused(io: &mut Io, args: &[&str], message: &str) -> u8 {
    io.complain("rm", message);
    // @param arg: an argument.
    let is_file = |arg: &&&str| arg.len() > 1 && arg.starts_with('-') && io.path(arg).symlink_metadata().is_ok();
    if let Some(arg) = args.iter().find(is_file) {
        let shown = crate::ls::quotef(*arg);
        let _ = writeln!(io.err, "Try 'rm ./{shown}' to remove the file {}.", quoteaf(*arg));
    }
    let _ = writeln!(io.err, "Try 'rm --help' for more information.");
    1
}

/// Puts a question, and reads one line for the answer: yes if it begins with `y`. @param io: the command's streams; @param question: the question.
pub(crate) fn asks(io: &mut Io, question: &str) -> bool {
    let _ = io.err.write_all(question.as_bytes()).and_then(|()| io.err.flush());
    let mut line = Vec::new();
    let mut byte = [0];
    while io.stdin().read(&mut byte).is_ok_and(|n| n == 1) && byte[0] != b'\n' {
        line.push(byte[0]);
    }
    matches!(line.first(), Some(b'y' | b'Y'))
}

/// Removes what was moved elsewhere by copying it, a folder with all it holds; returns whether it is gone. @param io: the command's streams; @param tool: the command; @param name: the file; @param is_verbose: whether each removal is told.
pub(crate) fn remove_moved(io: &mut Io, tool: &'static str, name: &str, is_verbose: bool) -> bool {
    let o = Options {
        asks: Asks::Nothing,
        asks_once: false,
        passes_missing: false,
        is_recursive: true,
        takes_empty: false,
        is_verbose,
        is_one_system: false,
        keeps_root: true,
        keeps_mounts: false,
    };
    let mut removal = Removal { tool, has_asker: false, io, o, status: 0, system: 0 };
    removal.operand(name);
    removal.status == 0
}

/// One run of `rm`, or the removal at the end of `mv`.
struct Removal<'a, 'b> {
    /// The command's name.
    tool: &'static str,
    io: &'a mut Io<'b>,
    o: Options,
    /// Whether somebody is there to answer.
    has_asker: bool,
    status: u8,
    /// The file system of the operand.
    system: u64,
}

impl Removal<'_, '_> {
    /// Says why a file stays. @param shown: its name; @param e: the error.
    fn fail(&mut self, shown: &[u8], e: &io::Error) {
        self.status = 1;
        self.io.complain_io(self.tool, &format!("cannot remove {}", quoteaf(shown)), e);
    }

    /// Whether an error means that there is nothing, and that is no error. @param e: the error.
    fn passes(&self, e: &io::Error) -> bool {
        use io::ErrorKind::{InvalidFilename, InvalidInput, NotADirectory, NotFound};
        self.o.passes_missing && matches!(e.kind(), NotFound | NotADirectory | InvalidInput | InvalidFilename)
    }

    /// Removes what an operand names. @param name: the operand.
    fn operand(&mut self, name: &str) {
        let shown = if name.ends_with("//") { &name[..name.trim_end_matches('/').len() + 1] } else { name };
        let path = self.io.path(name).into_os_string();
        let found = if name.is_empty() { Err(io::ErrorKind::NotFound.into()) } else { tree::look(None, &path) };
        let meta = match found.map_err(|e| unix_error(Path::new(&path), e)) {
            Ok(meta) => meta,
            Err(e) if self.passes(&e) => return,
            Err(e) => return self.fail(&rawbytes::encode(shown), &e),
        };
        self.system = meta.system;
        if meta.is_folder && !self.may_go(shown, &path, &meta) {
            self.status = 1;
            return;
        }
        self.tree(Entry { name: path, is_folder: meta.is_folder }, rawbytes::encode(shown).into_owned());
    }

    /// Whether a folder that is an operand may be removed at all; says why not. @param shown: its name; @param path: where it is; @param meta: what it is.
    fn may_go(&mut self, shown: &str, path: &OsStr, meta: &tree::Meta) -> bool {
        if !self.o.is_recursive {
            if !self.o.takes_empty {
                self.fail(&rawbytes::encode(shown), &io::ErrorKind::IsADirectory.into());
            }
            return self.o.takes_empty;
        }
        if matches!(last_name(shown), "." | "..") {
            let skipped = quoteaf(shown);
            self.io.complain(self.tool, &format!("refusing to remove '.' or '..' directory: skipping {skipped}"));
            return false;
        }
        if self.o.keeps_root && tree::is_root(path, meta) {
            let same = if shown == "/" { "" } else { " (same as '/')" };
            self.io.complain(self.tool, &format!("it is dangerous to operate recursively on {}{same}", quoteaf(shown)));
            self.io.complain(self.tool, "use --no-preserve-root to override this failsafe");
            return false;
        }
        if self.o.keeps_mounts {
            let above = Path::new(path).join("..");
            if tree::look(None, above.as_os_str()).is_ok_and(|above| above.system != meta.system) {
                self.elsewhere(&rawbytes::encode(shown));
                self.io.complain(self.tool, "and --preserve-root=all is in effect");
                return false;
            }
        }
        true
    }

    /// Says that a folder of another file system stays. @param shown: its name.
    fn elsewhere(&mut self, shown: &[u8]) {
        self.status = 1;
        self.io.complain(self.tool, &format!("skipping {}, since it's on a different device", quoteaf(shown)));
    }

    /// Removes an entry, a folder after all it holds: without calling itself, for folders may nest as deep as they like.
    /// @param entry: the operand; @param shown: its path as it is shown.
    fn tree(&mut self, mut entry: Entry, mut shown: Vec<u8>) {
        let mut levels: Vec<Level> = Vec::new();
        loop {
            crate::stop::turn();
            match self.entry(levels.last(), entry, &shown) {
                Outcome::Entered(level) => {
                    if let Some(far) = levels.len().checked_sub(MOST_OPEN) {
                        levels[far].folder.close();
                    }
                    levels.push(level);
                }
                Outcome::Stays => levels.last_mut().into_iter().for_each(|level| level.is_kept = true),
                Outcome::Passed => {}
            }
            entry = loop {
                let Some(mut level) = levels.pop() else { return };
                shown.truncate(level.shown);
                if let Some(next) = level.names.next() {
                    if shown.last() != Some(&b'/') {
                        shown.push(b'/');
                    }
                    shown.extend_from_slice(next.name.as_encoded_bytes());
                    levels.push(level);
                    break next;
                }
                if let Some(Err(e)) = levels.last_mut().map(|above| above.folder.open_from(&level.folder)) {
                    return self.fail(&shown, &e);
                }
                if level.is_kept || !self.leave(levels.last(), &level.name, &shown) {
                    levels.last_mut().into_iter().for_each(|above| above.is_kept = true);
                }
            };
        }
    }

    /// Removes an entry, or goes into it. @param above: the folder it is in, if it is not the operand; @param entry: the entry; @param shown: its path.
    fn entry(&mut self, above: Option<&Level>, entry: Entry, shown: &[u8]) -> Outcome {
        let Entry { name, is_folder } = entry;
        let folder = above.map(|level| &level.folder);
        if !is_folder {
            let passes = self.allows(folder, &name, shown, false) == Answer::No || self.excise(folder, &name, shown, false, None);
            return if passes { Outcome::Passed } else { Outcome::Stays };
        }
        if !self.o.is_recursive {
            return if self.leave(above, &name, shown) { Outcome::Passed } else { Outcome::Stays };
        }
        if self.o.is_one_system && above.is_some() && tree::look(folder, &name).is_ok_and(|meta| meta.system != self.system) {
            self.elsewhere(shown);
            return Outcome::Stays;
        }
        let answer = self.allows(folder, &name, shown, true);
        if answer == Answer::No {
            return Outcome::Stays;
        }
        match tree::open(folder, &name).and_then(|opened| Ok((opened.names()?, opened))) {
            Ok((names, _)) if answer == Answer::Yes && names.is_empty() => {
                if self.excise(folder, &name, shown, true, None) {
                    Outcome::Passed
                } else {
                    Outcome::Stays
                }
            }
            Ok((names, folder)) => Outcome::Entered(Level { folder, names, name, shown: shown.len(), is_kept: false }),
            Err(e) => {
                let passes = self.allows(folder, &name, shown, false) == Answer::No || self.excise(folder, &name, shown, true, Some(e));
                if passes { Outcome::Passed } else { Outcome::Stays }
            }
        }
    }

    /// Removes a folder that has been emptied; returns whether it does not keep the folders above it. @param above: the folder it is in; @param name: its name there; @param shown: its path.
    fn leave(&mut self, above: Option<&Level>, name: &OsStr, shown: &[u8]) -> bool {
        let folder = above.map(|level| &level.folder);
        self.allows(folder, name, shown, false) == Answer::No || self.excise(folder, name, shown, true, None)
    }

    /// Removes an entry, and says so; returns whether it is gone.
    /// @param folder: where it is; @param name: its name there; @param shown: its path; @param is_folder: whether it is an empty folder; @param why: why it could not be read, if it is a folder that cannot.
    fn excise(&mut self, folder: Option<&tree::Folder>, name: &OsStr, shown: &[u8], is_folder: bool, why: Option<io::Error>) -> bool {
        use io::ErrorKind::{DirectoryNotEmpty, IsADirectory, NotADirectory};
        match tree::remove(folder, name, is_folder) {
            Ok(()) => {
                if self.o.is_verbose {
                    let what = if is_folder { "removed directory" } else { "removed" };
                    let _ = writeln!(self.io.out, "{what} {}", quoteaf(shown));
                }
                true
            }
            Err(e) if self.passes(&e) => true,
            Err(e) => {
                let is_vague = matches!(e.kind(), DirectoryNotEmpty | IsADirectory | NotADirectory);
                self.fail(shown, &why.filter(|_| is_vague).unwrap_or(e));
                false
            }
        }
    }

    /// Whether an entry may go, or be gone into; asks where that is to be asked.
    /// @param folder: where it is; @param name: its name there; @param shown: its path; @param goes_in: whether it is a folder that is still to be emptied.
    fn allows(&mut self, folder: Option<&tree::Folder>, name: &OsStr, shown: &[u8], goes_in: bool) -> Answer {
        let asks_all = self.o.asks == Asks::Everything;
        if !asks_all && (self.o.asks == Asks::Nothing || !self.has_asker) {
            return Answer::Unasked;
        }
        let (meta, is_protected) = match tree::look(folder, name).and_then(|meta| Ok((meta.is_protected(folder, name)?, meta))) {
            Ok((is_protected, meta)) => (meta, is_protected),
            Err(e) => {
                self.fail(shown, &e);
                return Answer::No;
            }
        };
        if !asks_all && !is_protected {
            return Answer::Unasked;
        }
        let protected = if is_protected { "write-protected " } else { "" };
        let quoted = quoteaf(shown);
        let question = if meta.is_folder && (goes_in || !self.o.is_recursive) {
            match tree::open(folder, name).and_then(|folder| folder.names()).map(|names| names.is_empty()) {
                Ok(false) if goes_in => format!("rm: descend into {protected}directory {quoted}? "),
                Ok(false) => {
                    self.fail(shown, &io::ErrorKind::IsADirectory.into());
                    return Answer::No;
                }
                Ok(true) => format!("rm: remove {protected}directory {quoted}? "),
                Err(e) if self.o.takes_empty && e.kind() == io::ErrorKind::PermissionDenied => {
                    if goes_in {
                        return Answer::Unasked;
                    }
                    format!("rm: attempt removal of inaccessible directory {quoted}? ")
                }
                Err(e) => {
                    self.fail(shown, &e);
                    return Answer::No;
                }
            }
        } else {
            format!("rm: remove {protected}{} {quoted}? ", meta.kind)
        };
        if asks(self.io, &question) { Answer::Yes } else { Answer::No }
    }
}

/// How many folders inside each other are held open; one further out is opened again through `..`.
const MOST_OPEN: usize = 64;

/// Runs `rmdir`; returns its status.
/// @param io: the command's streams. @param args: its arguments.
fn rmdir(io: &mut Io, args: &[&str]) -> u8 {
    let (mut has_parents, mut is_verbose, mut passes_full) = (false, false, false);
    let mut names = Vec::new();
    for item in scan(args, &RMDIR) {
        match item {
            Err(message) => return io.misused("rmdir", &message),
            Ok(Item::Short('p', _) | Item::Long("parents" | "path", _)) => has_parents = true,
            Ok(Item::Short('v', _) | Item::Long("verbose", _)) => is_verbose = true,
            Ok(Item::Long("ignore-fail-on-non-empty", _)) => passes_full = true,
            Ok(Item::Long("help", _)) => return io.say(RMDIR_USAGE),
            Ok(Item::Long(..)) => return io.say(concat!("rmdir (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Ok(Item::Operand(name)) => names.push(name),
            Ok(Item::Short(..)) => {}
        }
    }
    if names.is_empty() {
        return io.misused("rmdir", "missing operand");
    }
    let mut status = 0;
    for name in &names {
        let (mut name, mut is_first) = (name.as_str(), true);
        loop {
            let quoted = quoteaf(name);
            if is_verbose {
                let _ = writeln!(io.out, "rmdir: removing directory, {quoted}");
            }
            if let Err(e) = empty_folder_goes(io, name) {
                let is_full = e.kind() == io::ErrorKind::DirectoryNotEmpty || (is_refused(&e) && holds_something(io, name));
                if !(passes_full && is_full) {
                    let what = if is_first || e.kind() == io::ErrorKind::NotADirectory { "" } else { "directory " };
                    io.complain_io("rmdir", &format!("failed to remove {what}{quoted}"), &e);
                    status = 1;
                }
                break;
            }
            let above = name.trim_end_matches(is_separator).rfind(is_separator).map(|end| &name[..=end]);
            let Some(above) = above.filter(|_| has_parents) else { break };
            let above_name = above.trim_end_matches(is_separator);
            (name, is_first) = (if above_name.is_empty() { &above[..1] } else { above_name }, false);
        }
    }
    status
}

/// Removes an empty folder. @param io: the command's streams; @param name: the folder.
fn empty_folder_goes(io: &Io, name: &str) -> io::Result<()> {
    if name.is_empty() {
        return Err(io::ErrorKind::NotFound.into());
    }
    match last_name(name) {
        "." => return Err(io::ErrorKind::InvalidInput.into()),
        ".." => return Err(io::ErrorKind::DirectoryNotEmpty.into()),
        _ => {}
    }
    let path = io.path(name);
    let bare = io.path(name.trim_end_matches(is_separator));
    remove_folder(&path).map_err(|e| {
        let is_link = name.ends_with(is_separator) && bare.is_symlink() && bare.metadata().map_or(true, |meta| meta.is_dir());
        if is_link && e.kind() == io::ErrorKind::NotADirectory {
            io::Error::other("Symbolic link not followed")
        } else {
            unix_error(&path, e)
        }
    })
}

/// Whether an error may only hide that a folder is not empty. @param e: the error.
fn is_refused(e: &io::Error) -> bool {
    use io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem, ResourceBusy};
    matches!(e.kind(), PermissionDenied | ReadOnlyFilesystem | ResourceBusy)
}

/// @param io: the command's streams. @param name: a folder.
fn holds_something(io: &Io, name: &str) -> bool {
    io.path(name).read_dir().is_ok_and(|mut names| names.next().is_some())
}

/// Runs `unlink`; returns its status.
/// @param io: the command's streams. @param args: its arguments.
fn unlink(io: &mut Io, args: &[&str]) -> u8 {
    let mut names = Vec::new();
    for item in scan(args, &UNLINK) {
        match item {
            Err(message) => return io.misused("unlink", &message),
            Ok(Item::Long("help", _)) => return io.say(UNLINK_USAGE),
            Ok(Item::Long(..)) => return io.say(concat!("unlink (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Ok(Item::Operand(name)) => names.push(name),
            Ok(Item::Short(..)) => {}
        }
    }
    let name = match &names[..] {
        [] => return io.misused("unlink", "missing operand"),
        [name] => name,
        [_, extra, ..] => return io.misused("unlink", &format!("extra operand {}", quoteaf(extra))),
    };
    let path = io.path(name);
    let done = if name.is_empty() { Err(io::ErrorKind::NotFound.into()) } else { remove(&path) };
    match done.map_err(|e| unix_error(&path, e)) {
        Ok(()) => 0,
        Err(e) => {
            io.complain_io("unlink", &format!("cannot unlink {}", quoteaf(name)), &e);
            1
        }
    }
}

/// The folders `rm` goes through. Linux holds each one open and asks for the names in it, so that nobody can put a link to another folder in the way.
#[cfg(unix)]
mod tree {
    use std::ffi::{CString, OsStr, OsString};
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    use super::Entry;

    /// An open folder, or one closed for now.
    pub(super) struct Folder {
        file: Option<File>,
        id: (u64, u64),
    }

    /// The names in a folder: for each its kind, the name and a NUL.
    pub(super) struct Names {
        all: Vec<u8>,
        at: usize,
    }

    /// What a name stands for.
    pub(super) struct Meta {
        pub is_folder: bool,
        pub system: u64,
        pub kind: &'static str,
        inode: u64,
        is_link: bool,
    }

    /// No descriptor, for a folder that is closed: a name must never be looked for anywhere else.
    const NONE: i32 = -1;

    /// @param folder: a folder; none where the name is a whole path.
    fn fd(folder: Option<&Folder>) -> i32 {
        folder.map_or(libc::AT_FDCWD, |folder| folder.file.as_ref().map_or(NONE, AsRawFd::as_raw_fd))
    }

    /// @param done: what a system call returned.
    fn check(done: i32) -> io::Result<i32> {
        if done < 0 { Err(io::Error::last_os_error()) } else { Ok(done) }
    }

    /// @param name: a name for a system call.
    fn text(name: &OsStr) -> io::Result<CString> {
        Ok(CString::new(name.as_bytes())?)
    }

    /// @param folder: where it is. @param name: its name there. @returns what it is, itself where it is a link.
    pub(super) fn look(folder: Option<&Folder>, name: &OsStr) -> io::Result<Meta> {
        let name = text(name)?;
        // SAFETY: a zeroed `stat` is a valid one, and the call only writes to it.
        let (done, stat) = unsafe {
            let mut stat: libc::stat = std::mem::zeroed();
            (libc::fstatat(fd(folder), name.as_ptr(), &raw mut stat, libc::AT_SYMLINK_NOFOLLOW), stat)
        };
        check(done)?;
        let kind = stat.st_mode & libc::S_IFMT;
        Ok(Meta {
            is_folder: kind == libc::S_IFDIR,
            system: stat.st_dev,
            kind: match kind {
                libc::S_IFDIR => "directory",
                libc::S_IFLNK => "symbolic link",
                libc::S_IFIFO => "fifo",
                libc::S_IFSOCK => "socket",
                libc::S_IFCHR => "character special file",
                libc::S_IFBLK => "block special file",
                _ if stat.st_size == 0 => "regular empty file",
                _ => "regular file",
            },
            inode: stat.st_ino,
            is_link: kind == libc::S_IFLNK,
        })
    }

    impl Meta {
        /// Whether it may not be written to; root may write to everything, and a link has no rights. @param folder: where it is; @param name: its name there.
        pub fn is_protected(&self, folder: Option<&Folder>, name: &OsStr) -> io::Result<bool> {
            // SAFETY: only asks for this process's user.
            if self.is_link || unsafe { libc::geteuid() } == 0 {
                return Ok(false);
            }
            let name = text(name)?;
            // SAFETY: only reads the name.
            match check(unsafe { libc::faccessat(fd(folder), name.as_ptr(), libc::W_OK, libc::AT_EACCESS) }) {
                Ok(_) => Ok(false),
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok(true),
                Err(e) => Err(e),
            }
        }
    }

    /// @param folder: where it is. @param name: a folder there, not a link to one.
    pub(super) fn open(folder: Option<&Folder>, name: &OsStr) -> io::Result<Folder> {
        let name = text(name)?;
        let how = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: only reads the name; the descriptor is new and nobody else's.
        let file = unsafe { File::from_raw_fd(check(libc::openat(fd(folder), name.as_ptr(), how))?) };
        Ok(Folder { id: id(&file)?, file: Some(file) })
    }

    /// @param file: an open folder.
    fn id(file: &File) -> io::Result<(u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        Ok((meta.dev(), meta.ino()))
    }

    /// @param folder: where it is. @param name: its name there. @param is_folder: whether it is a folder.
    pub(super) fn remove(folder: Option<&Folder>, name: &OsStr, is_folder: bool) -> io::Result<()> {
        let name = text(name)?;
        // SAFETY: only reads the name.
        check(unsafe { libc::unlinkat(fd(folder), name.as_ptr(), if is_folder { libc::AT_REMOVEDIR } else { 0 }) }).map(drop)
    }

    /// Whether a folder is the root. @param _path: unused; @param meta: what it is.
    pub(super) fn is_root(_path: &OsStr, meta: &Meta) -> bool {
        look(None, OsStr::new("/")).is_ok_and(|root| (root.system, root.inode) == (meta.system, meta.inode))
    }

    impl Folder {
        /// Lets go of the folder until [`Folder::open_from`].
        pub fn close(&mut self) {
            self.file = None;
        }

        /// Opens the folder again if it was closed, through `..`. @param inner: a folder in it.
        pub fn open_from(&mut self, inner: &Self) -> io::Result<()> {
            if self.file.is_some() {
                return Ok(());
            }
            let above = open(Some(inner), OsStr::new(".."))?;
            if above.id != self.id {
                return Err(io::Error::other("Folder was moved"));
            }
            self.file = above.file;
            Ok(())
        }

        /// Reads the names in it, all but `.` and `..`.
        pub fn names(&self) -> io::Result<Names> {
            /// Where a name begins in what the system tells of an entry, and where its length and its kind are.
            const NAME: usize = 19;
            const LENGTH: usize = 16;
            const KIND: usize = 18;
            let mut all = Vec::new();
            let mut block = vec![0_u8; 32 * 1024];
            loop {
                // SAFETY: the call writes no more than the block's length to it.
                let read = unsafe { libc::syscall(libc::SYS_getdents64, fd(Some(self)), block.as_mut_ptr(), block.len()) };
                let mut left = &block[..usize::try_from(read).map_err(|_| io::Error::last_os_error())?];
                if left.is_empty() {
                    return Ok(Names { all, at: 0 });
                }
                while left.len() > NAME {
                    let (entry, rest) = left.split_at(usize::from(u16::from_ne_bytes([left[LENGTH], left[LENGTH + 1]])));
                    let name = entry[NAME..].split(|b| *b == 0).next().unwrap_or_default();
                    if !matches!(name, b"." | b"..") {
                        let is_folder = match entry[KIND] {
                            libc::DT_UNKNOWN => look(Some(self), OsStr::from_bytes(name)).is_ok_and(|meta| meta.is_folder),
                            kind => kind == libc::DT_DIR,
                        };
                        all.push(u8::from(is_folder));
                        all.extend_from_slice(name);
                        all.push(0);
                    }
                    left = rest;
                }
            }
        }
    }

    impl Names {
        pub fn is_empty(&self) -> bool {
            self.at == self.all.len()
        }
    }

    impl Iterator for Names {
        type Item = Entry;

        fn next(&mut self) -> Option<Entry> {
            let (is_folder, left) = self.all[self.at..].split_first()?;
            let name = left.split(|b| *b == 0).next()?;
            self.at += name.len() + 2;
            Some(Entry { is_folder: *is_folder != 0, name: OsString::from_vec(name.to_vec()) })
        }
    }
}

/// The folders `rm` goes through, by their paths.
#[cfg(windows)]
mod tree {
    use std::ffi::OsStr;
    use std::fs::Metadata;
    use std::io;
    use std::path::{Component, Path, PathBuf};

    use super::Entry;
    use crate::builtin_io;

    /// A folder.
    pub(super) struct Folder {
        path: PathBuf,
    }

    /// The names in a folder, the last first.
    pub(super) struct Names(Vec<Entry>);

    /// What a name stands for.
    pub(super) struct Meta {
        pub is_folder: bool,
        /// Not told apart: another file system in a folder is a link here, which nobody follows.
        pub system: u64,
        pub kind: &'static str,
        meta: Metadata,
    }

    /// @param folder: where it is; none for a whole path. @param name: its name there.
    fn place(folder: Option<&Folder>, name: &OsStr) -> PathBuf {
        folder.map_or_else(|| PathBuf::from(name), |folder| folder.path.join(name))
    }

    /// @param folder: where it is. @param name: its name there. @returns what it is, itself where it is a link; with a `/` at its end it is what the link leads to, and a folder.
    pub(super) fn look(folder: Option<&Folder>, name: &OsStr) -> io::Result<Meta> {
        let path = place(folder, name);
        let mut meta = path.symlink_metadata()?;
        if meta.is_symlink() && builtin_io::names_folder(&path) {
            meta = path.metadata()?;
            if !meta.is_dir() {
                return Err(io::ErrorKind::NotADirectory.into());
            }
        }
        let kind = match meta.file_type() {
            kind if kind.is_dir() => "directory",
            kind if kind.is_symlink() => "symbolic link",
            _ if meta.len() == 0 => "regular empty file",
            _ => "regular file",
        };
        Ok(Meta { is_folder: meta.is_dir(), system: 0, kind, meta })
    }

    impl Meta {
        /// Whether it is read-only. @param _folder: unused; @param _name: unused.
        pub fn is_protected(&self, _folder: Option<&Folder>, _name: &OsStr) -> io::Result<bool> {
            Ok(self.meta.is_file() && self.meta.permissions().readonly())
        }
    }

    /// @param folder: where it is. @param name: a folder there.
    pub(super) fn open(folder: Option<&Folder>, name: &OsStr) -> io::Result<Folder> {
        Ok(Folder { path: place(folder, name) })
    }

    /// Windows would remove the folder that a `.` at the end stands for. @param folder: where it is. @param name: its name there. @param is_folder: whether it is a folder.
    pub(super) fn remove(folder: Option<&Folder>, name: &OsStr, is_folder: bool) -> io::Result<()> {
        let path = place(folder, name);
        match builtin_io::last_name(&brush_core::rawbytes::path_text(&path)) {
            "." => Err(io::ErrorKind::InvalidInput.into()),
            ".." => Err(io::ErrorKind::DirectoryNotEmpty.into()),
            _ if is_folder => builtin_io::remove_folder(&path),
            _ => builtin_io::remove(&path),
        }
    }

    /// Whether a folder is the root of a drive. @param path: where it is; @param _meta: unused.
    pub(super) fn is_root(path: &OsStr, _meta: &Meta) -> bool {
        let real = Path::new(path).canonicalize();
        real.is_ok_and(|real| !real.components().any(|part| matches!(part, Component::Normal(_))))
    }

    impl Folder {
        /// Nothing is held open.
        pub fn close(&mut self) {}

        /// Nothing was closed. @param _inner: unused.
        pub fn open_from(&mut self, _inner: &Self) -> io::Result<()> {
            Ok(())
        }

        /// Reads the names in it.
        pub fn names(&self) -> io::Result<Names> {
            let mut names = Vec::new();
            for entry in self.path.read_dir()? {
                let entry = entry?;
                names.push(Entry { is_folder: entry.file_type()?.is_dir(), name: entry.file_name() });
            }
            names.reverse();
            Ok(Names(names))
        }
    }

    impl Names {
        pub fn is_empty(&self) -> bool {
            self.0.is_empty()
        }
    }

    impl Iterator for Names {
        type Item = Entry;

        fn next(&mut self) -> Option<Entry> {
            self.0.pop()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether `rm -r` takes a path for the root. @param path: a folder.
    fn is_root(path: &Path) -> bool {
        let meta = tree::look(None, path.as_os_str()).unwrap();
        tree::is_root(path.as_os_str(), &meta)
    }

    #[test]
    fn the_root_is_known_by_every_name() {
        let here = std::env::current_dir().unwrap();
        let root = here.ancestors().last().unwrap().to_path_buf();
        assert!(is_root(&root));
        assert!(is_root(&here.ancestors().nth(here.ancestors().count() - 2).unwrap().join("..")));
        assert!(!is_root(&here));
        assert!(!is_root(&here.join("src")));
    }
}
