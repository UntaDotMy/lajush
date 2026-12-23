//! `ln` and `link` after GNU coreutils 9.12: options, messages, questions, statuses, and going on after a link that cannot be made. See `docs/file-tools.md`.

use std::collections::HashSet;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::builtin_io::{move_over, remove, symbolic_link, unix_error};
use crate::getopt::{Item, Spec, argmatch, scan};
use crate::layout::same_file;
use crate::ls::{quoteaf, quotef};
use crate::rm::asks;
use crate::tool::{Io, tool};

tool!(Ln, "ln", "make links to files", ln);
tool!(Link, "link", "make one hard link", link);

const LN: Spec = Spec {
    flags: "bdfinrsvFLPT",
    valued: "tS",
    long: &[
        ("backup", false),
        ("directory", false),
        ("no-dereference", false),
        ("no-target-directory", false),
        ("force", false),
        ("interactive", false),
        ("suffix", true),
        ("target-directory", true),
        ("logical", false),
        ("physical", false),
        ("relative", false),
        ("symbolic", false),
        ("verbose", false),
        ("help", false),
        ("version", false),
    ],
    optional: &["backup"],
};

const LINK: Spec = Spec { flags: "", valued: "", long: &[("help", false), ("version", false)], optional: &[] };

const LN_USAGE: &str = "Usage: ln [OPTION]... [-T] TARGET LINK_NAME
  or:  ln [OPTION]... TARGET
  or:  ln [OPTION]... TARGET... DIRECTORY
  or:  ln [OPTION]... -t DIRECTORY TARGET...
Make links to each TARGET: LINK_NAME, or its name in this folder or in DIRECTORY.
The links are hard ones, and each TARGET must be there; with -s they hold TARGET as text, read from the folder the link is in.

  -s, --symbolic                    make symbolic links
  -r, --relative                    with -s, write the way from the link to TARGET
  -f, --force                       replace what is there
  -i, --interactive                 ask before that
  -b, --backup[=CONTROL]            keep what is there under another name
  -S, --suffix=SUFFIX               which ends in SUFFIX, not in '~'
  -n, --no-dereference              LINK_NAME that is a link to a folder is replaced, not gone into
  -T, --no-target-directory         LINK_NAME is never gone into
  -t, --target-directory=DIRECTORY  make the links in DIRECTORY
  -L, --logical                     link to what a TARGET that is a link leads to
  -P, --physical                    link to the link (default)
  -d, -F, --directory               try a hard link to a folder
  -v, --verbose                     name each link
      --help                        show this help
      --version                     show the version

CONTROL is none or off, numbered or t, simple or never, existing or nil (numbered if there are such copies); without one, $VERSION_CONTROL, else existing. $SIMPLE_BACKUP_SUFFIX stands for -S.
";

const LINK_USAGE: &str = "Usage: link FILE1 FILE2
Make FILE2 a hard link to FILE1.

      --help     show this help
      --version  show the version
";

/// How what is there is kept.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Backup {
    None,
    Simple,
    /// Numbered where there are numbered copies.
    Existing,
    Numbered,
}

const BACKUPS: [(&str, Backup); 8] = [
    ("none", Backup::None),
    ("off", Backup::None),
    ("simple", Backup::Simple),
    ("never", Backup::Simple),
    ("existing", Backup::Existing),
    ("nil", Backup::Existing),
    ("numbered", Backup::Numbered),
    ("t", Backup::Numbered),
];

/// What was asked for.
struct Options {
    is_symbolic: bool,
    is_relative: bool,
    is_forced: bool,
    asks: bool,
    follows: bool,
    links_folders: bool,
    is_verbose: bool,
    backup: Backup,
    suffix: String,
}

/// Runs `ln`; returns its status.
/// @param io: the command's streams. @param args: its arguments.
fn ln(io: &mut Io, args: &[&str]) -> u8 {
    let mut o = Options {
        is_symbolic: false,
        is_relative: false,
        is_forced: false,
        asks: false,
        follows: false,
        links_folders: false,
        is_verbose: false,
        backup: Backup::None,
        suffix: String::new(),
    };
    let (mut enters_links, mut is_name, mut folder) = (true, false, None);
    let (mut keeps, mut control, mut suffix) = (false, None, None);
    let mut files = Vec::new();
    for item in scan(args, &LN) {
        match item {
            Err(message) => return io.misused("ln", &message),
            Ok(Item::Short('b', _)) => keeps = true,
            Ok(Item::Long("backup", value)) => {
                keeps = true;
                control = value.or(control);
            }
            Ok(Item::Short('d' | 'F', _) | Item::Long("directory", _)) => o.links_folders = true,
            Ok(Item::Short('f', _) | Item::Long("force", _)) => (o.is_forced, o.asks) = (true, false),
            Ok(Item::Short('i', _) | Item::Long("interactive", _)) => (o.is_forced, o.asks) = (false, true),
            Ok(Item::Short('n', _) | Item::Long("no-dereference", _)) => enters_links = false,
            Ok(Item::Short('r', _) | Item::Long("relative", _)) => o.is_relative = true,
            Ok(Item::Short('s', _) | Item::Long("symbolic", _)) => o.is_symbolic = true,
            Ok(Item::Short('v', _) | Item::Long("verbose", _)) => o.is_verbose = true,
            Ok(Item::Short('L', _) | Item::Long("logical", _)) => o.follows = true,
            Ok(Item::Short('P', _) | Item::Long("physical", _)) => o.follows = false,
            Ok(Item::Short('T', _) | Item::Long("no-target-directory", _)) => is_name = true,
            Ok(Item::Short('S', value) | Item::Long("suffix", value)) => (keeps, suffix) = (true, value),
            Ok(Item::Short('t', value) | Item::Long("target-directory", value)) => {
                let name = value.unwrap_or_default();
                if let Err(why) = is_target(io, &name, folder.is_some()) {
                    io.complain("ln", &why);
                    return 1;
                }
                folder = Some(name);
            }
            Ok(Item::Long("help", _)) => return io.say(LN_USAGE),
            Ok(Item::Long(..)) => return io.say(concat!("ln (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Ok(Item::Operand(file)) => files.push(file),
            Ok(Item::Short(..)) => {}
        }
    }
    if files.is_empty() {
        return io.misused("ln", "missing file operand");
    }
    if o.is_relative && !o.is_symbolic {
        io.complain("ln", "cannot do --relative without --symbolic");
        return 1;
    }
    if is_name && folder.is_some() {
        io.complain("ln", "cannot combine --target-directory and --no-target-directory");
        return 1;
    }
    let mut name = None;
    match (&files[..], is_name) {
        (_, false) if folder.is_some() => {}
        ([file], true) => return io.misused("ln", &format!("missing destination file operand after {}", quoteaf(file.as_bytes()))),
        ([_, _, extra, ..], true) => return io.misused("ln", &format!("extra operand {}", quoteaf(extra.as_bytes()))),
        ([_], false) => folder = Some(".".to_owned()),
        _ => {
            let last = files.pop().unwrap_or_default();
            let path = io.path(&last);
            let meta = if enters_links { path.metadata() } else { path.symlink_metadata() };
            match meta.map_err(|e| unix_error(&path, e)) {
                Ok(meta) if meta.is_dir() && !is_name && !last.is_empty() => folder = Some(last),
                found if files.len() > 1 => {
                    let e = found.err().unwrap_or_else(|| io::ErrorKind::NotADirectory.into());
                    io.complain_io("ln", &format!("target {}", quoteaf(last.as_bytes())), &e);
                    return 1;
                }
                _ => name = Some(last),
            }
        }
    }
    if keeps {
        let (context, control) = match control.filter(|control| !control.is_empty()) {
            Some(control) => ("backup type", Some(control)),
            None => ("$VERSION_CONTROL", io.env("VERSION_CONTROL").filter(|control| !control.is_empty())),
        };
        o.backup = match control.map_or(Ok(Backup::Existing), |control| argmatch(context, &control, &BACKUPS)) {
            Ok(backup) => backup,
            Err(message) => return io.misused("ln", &message),
        };
        let suffix = suffix.or_else(|| io.env("SIMPLE_BACKUP_SUFFIX"));
        o.suffix = suffix.filter(|suffix| !suffix.is_empty() && !suffix.contains(is_separator)).unwrap_or_else(|| "~".to_owned());
    }
    let mut links = Links { io, o, made: HashSet::new(), is_nameless: false };
    let mut is_done = true;
    for file in &files {
        is_done &= match (&name, &folder) {
            (None, Some(folder)) => {
                let slash = if folder.ends_with(is_separator) { "" } else { "/" };
                links.is_nameless = last_name(file).is_empty();
                links.make(file, &format!("{folder}{slash}{}", last_name(file)))
            }
            (name, _) => links.make(file, name.as_deref().unwrap_or_default()),
        };
    }
    u8::from(!is_done)
}

/// Whether `-t` names a folder, or why it does not. @param io: the command's streams; @param name: the folder; @param is_second: whether one was named before.
fn is_target(io: &Io, name: &str, is_second: bool) -> Result<(), String> {
    if is_second {
        return Err("multiple target directories specified".to_owned());
    }
    let path = io.path(name);
    let quoted = quoteaf(name.as_bytes());
    match if name.is_empty() { Err(io::ErrorKind::NotFound.into()) } else { path.metadata() } {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(format!("target {quoted} is not a directory")),
        Err(e) => Err(format!("failed to access {quoted}: {}", crate::builtin_io::os_error_text(&unix_error(&path, e)))),
    }
}

/// @param path: a path. @returns its last name, without a `/` at the end.
fn last_name(path: &str) -> &str {
    let path = path.trim_end_matches(is_separator);
    path.rsplit(is_separator).next().unwrap_or(path)
}

/// @param c: a character of a path.
fn is_separator(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// One run of `ln`.
struct Links<'a, 'b> {
    io: &'a mut Io<'b>,
    o: Options,
    /// The hard links made so far: one of them is not to be replaced by the next.
    made: HashSet<PathBuf>,
    /// Whether what the link leads to, the root, gives it no name.
    is_nameless: bool,
}

impl Links<'_, '_> {
    /// Says what is wrong; returns that nothing was made. @param message: what is wrong; @param e: the error, if the system gave one.
    fn fail(&mut self, message: &str, e: Option<&io::Error>) -> bool {
        match e {
            Some(e) => self.io.complain_io("ln", message, e),
            None => self.io.complain("ln", message),
        }
        false
    }

    /// Makes one link; returns whether it is there. @param file: what it leads to; @param name: its name.
    fn make(&mut self, file: &str, name: &str) -> bool {
        let path = self.io.path(name);
        let relative = self.o.is_relative.then(|| self.relative(file, name));
        let file = relative.as_deref().unwrap_or(file);
        let made = self.link(file, name, &path);
        let made = match made {
            Err(_) if !self.o.is_symbolic => match self.source_fault(file) {
                Some((message, e)) => return self.fail(&message, e.as_ref()),
                None => made,
            },
            made => made,
        };
        let (made, kept) = match made {
            Err(e) if self.o.is_forced || self.o.asks || self.o.backup != Backup::None => match self.replace(file, name, &path, e) {
                Ok(replaced) => replaced,
                Err(message) => return message.is_some_and(|(message, e)| self.fail(&message, e.as_ref())),
            },
            made => (made, None),
        };
        let (to, from) = (quoteaf(name.as_bytes()), quoteaf(file.as_bytes()));
        let Err(e) = made else {
            if self.o.is_verbose {
                let kept = kept.map_or_else(String::new, |kept| format!("{} ~ ", quoteaf(kept.as_bytes())));
                let _ = writeln!(self.io.out, "{kept}{to} {}> {from}", if self.o.is_symbolic { '-' } else { '=' });
            }
            if !self.o.is_symbolic {
                self.made.insert(path);
            }
            return true;
        };
        use io::ErrorKind::{AlreadyExists, QuotaExceeded, ReadOnlyFilesystem, StorageFull, TooManyLinks};
        let message = match e.kind() {
            _ if self.o.is_symbolic && file.is_empty() => format!("failed to create symbolic link {to} -> {from}"),
            _ if self.o.is_symbolic => format!("failed to create symbolic link {to}"),
            TooManyLinks => format!("failed to create hard link to {from}"),
            AlreadyExists | QuotaExceeded | ReadOnlyFilesystem | StorageFull => format!("failed to create hard link {to}"),
            _ => format!("failed to create hard link {to} => {from}"),
        };
        self.fail(&message, Some(&e));
        if let Some(kept) = kept
            && let Err(e) = move_over(&self.io.path(&kept), &path)
        {
            self.fail(&format!("cannot un-backup {to}"), Some(&e));
        }
        false
    }

    /// The way from a link to a file; the file as it is written where there is none. @param file: the file; @param name: the link.
    fn relative(&self, file: &str, name: &str) -> String {
        let bare = name.trim_end_matches(is_separator);
        let folder = match bare.rfind(is_separator) {
            Some(0) => &bare[..1],
            Some(end) => &bare[..end],
            None => ".",
        };
        let way = if file.is_empty() { None } else { crate::realpath::way(self.io, file, folder).ok() };
        way.map_or_else(|| file.to_owned(), |way| brush_core::sys::fs::shell_path(way).to_string_lossy().into_owned())
    }

    /// Makes a link where nothing is yet. @param file: what it leads to; @param name: its name; @param path: where that is.
    fn link(&self, file: &str, name: &str, path: &Path) -> io::Result<()> {
        let is_unknown_to_windows = file.is_empty() || name.ends_with(is_separator);
        if name.is_empty() || self.is_nameless || (cfg!(windows) && is_unknown_to_windows) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let made = if self.o.is_symbolic {
            let drive = brush_core::sys::fs::msys_drive_path(Path::new(file));
            symbolic_link(drive.as_deref().map_or(file.into(), Path::to_string_lossy).as_ref(), path)
        } else if file.is_empty() {
            Err(io::ErrorKind::NotFound.into())
        } else {
            let from = self.io.path(file);
            if self.o.follows {
                from.canonicalize().and_then(|from| std::fs::hard_link(from, path))
            } else {
                std::fs::hard_link(from, path)
            }
        };
        made.map_err(|e| unix_error(path, e))
    }

    /// Why a file cannot have a hard link, if that is known. @param file: the file.
    fn source_fault(&self, file: &str) -> Option<(String, Option<io::Error>)> {
        let path = self.io.path(file);
        let meta = match file {
            "" => Err(io::ErrorKind::NotFound.into()),
            _ if self.o.follows => path.metadata(),
            _ => path.symlink_metadata(),
        };
        match meta {
            Err(e) => Some((format!("failed to access {}", quoteaf(file.as_bytes())), Some(unix_error(&path, e)))),
            Ok(meta) if meta.is_dir() && !self.o.links_folders => {
                Some((format!("{}: hard link not allowed for directory", quotef(file.as_bytes())), None))
            }
            Ok(_) => None,
        }
    }

    /// Makes a link in the place of what is there; gives what came of it, and the name under which the old one is kept.
    /// Where there is nothing to replace, or it must not be, gives why, if that is to be said. @param file: what the link leads to; @param name: its name; @param path: where that is; @param first: why it could not be made at once.
    #[expect(clippy::type_complexity, reason = "each part is said in the line above")]
    fn replace(
        &mut self,
        file: &str,
        name: &str,
        path: &Path,
        first: io::Error,
    ) -> Result<(io::Result<()>, Option<String>), Option<(String, Option<io::Error>)>> {
        let (to, from) = (quoteaf(name.as_bytes()), quoteaf(file.as_bytes()));
        let there = match if name.is_empty() { Err(io::ErrorKind::NotFound.into()) } else { path.symlink_metadata() } {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Err(first), None)),
            Err(e) => return Err(Some((format!("failed to access {to}"), Some(unix_error(path, e))))),
            Ok(there) => there,
        };
        if there.is_dir() {
            return Err(Some((format!("{}: cannot overwrite directory", quotef(name.as_bytes())), None)));
        }
        if self.o.backup != Backup::Numbered && self.made.contains(path) {
            return Err(Some((format!("will not overwrite just-created {to} with {from}"), None)));
        }
        let loses_file = if self.o.backup == Backup::None { self.o.is_forced } else { !self.o.is_symbolic };
        if loses_file && self.is_same_name(file, name, path) {
            return Err(Some((format!("{from} and {to} are the same file"), None)));
        }
        if first.kind() != io::ErrorKind::AlreadyExists {
            return Ok((Err(first), None));
        }
        if self.o.asks && !asks(self.io, &format!("ln: replace {to}? ")) {
            return Err(None);
        }
        let mut kept = None;
        if self.o.backup != Backup::None {
            let backup = self.backup_name(name);
            match std::fs::rename(path, self.io.path(&backup)) {
                Ok(()) => kept = Some(backup),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(Some((format!("cannot backup {to}"), Some(e)))),
            }
        }
        Ok((self.put(file, name, path), kept))
    }

    /// Makes a link beside its place, and then moves it there, so that there is always one of the two. @param file: what it leads to; @param name: its name; @param path: where that is.
    fn put(&self, file: &str, name: &str, path: &Path) -> io::Result<()> {
        let mut turn = 0;
        loop {
            let beside = path.with_file_name(format!(".ln{}.{turn}", std::process::id()));
            match self.link(file, name, &beside) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => turn += 1,
                Err(e) => return Err(e),
                Ok(()) => {
                    let moved = move_over(&beside, path);
                    let _ = remove(&beside);
                    return moved;
                }
            }
        }
    }

    /// Whether what is there is the file itself, not only another name of it. @param file: the file; @param name: what is there; @param path: where that is.
    fn is_same_name(&self, file: &str, name: &str, path: &Path) -> bool {
        let source = self.io.path(file);
        if file.is_empty() || path.is_symlink() != source.is_symlink() || !same_file(&source, path) {
            return false;
        }
        // @param path: a file.
        let folder = |path: &Path| path.parent().map(Path::to_path_buf).unwrap_or_default();
        let is_one_name =
            if cfg!(windows) { last_name(file).eq_ignore_ascii_case(last_name(name)) } else { last_name(file) == last_name(name) };
        is_one_name && same_file(&folder(&source), &folder(path))
    }

    /// The name under which what is there is kept. @param name: its name.
    fn backup_name(&self, name: &str) -> String {
        let name = name.trim_end_matches(is_separator);
        if self.o.backup == Backup::Simple {
            return format!("{name}{}", self.o.suffix);
        }
        let bare = last_name(name);
        let folder = &name[..name.len() - bare.len()];
        let entries = self.io.path(if folder.is_empty() { "." } else { folder }).read_dir();
        let numbers = entries.into_iter().flatten().flatten().filter_map(|entry| {
            let entry = entry.file_name();
            entry.to_str()?.strip_prefix(bare)?.strip_prefix(".~")?.strip_suffix('~')?.parse::<u64>().ok()
        });
        match numbers.max() {
            None if self.o.backup == Backup::Existing => format!("{name}{}", self.o.suffix),
            highest => format!("{name}.~{}~", highest.unwrap_or_default() + 1),
        }
    }
}

/// Runs `link`; returns its status.
/// @param io: the command's streams. @param args: its arguments.
fn link(io: &mut Io, args: &[&str]) -> u8 {
    let mut names = Vec::new();
    for item in scan(args, &LINK) {
        match item {
            Err(message) => return io.misused("link", &message),
            Ok(Item::Long("help", _)) => return io.say(LINK_USAGE),
            Ok(Item::Long(..)) => return io.say(concat!("link (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Ok(Item::Operand(name)) => names.push(name),
            Ok(Item::Short(..)) => {}
        }
    }
    let (from, to) = match &names[..] {
        [] => return io.misused("link", "missing operand"),
        [name] => return io.misused("link", &format!("missing operand after {}", quoteaf(name.as_bytes()))),
        [from, to] => (from, to),
        [_, _, extra, ..] => return io.misused("link", &format!("extra operand {}", quoteaf(extra.as_bytes()))),
    };
    let path = io.path(to);
    let done =
        if from.is_empty() || to.is_empty() { Err(io::ErrorKind::NotFound.into()) } else { std::fs::hard_link(io.path(from), &path) };
    match done.map_err(|e| unix_error(&path, e)) {
        Ok(()) => 0,
        Err(e) => {
            let (from, to) = (quoteaf(from.as_bytes()), quoteaf(to.as_bytes()));
            io.complain_io("link", &format!("cannot create link {to} to {from}"), &e);
            1
        }
    }
}
