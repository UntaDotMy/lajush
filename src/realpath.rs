//! `realpath` and `readlink` after GNU coreutils 9.12: options, messages, statuses, and going on with the next name after one that fails. On Windows a path is shown with `/`, as `pwd` shows it. See `docs/commands.md`.

use std::collections::{HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::builtin_io::{is_separator_byte, maybe_quote, os_error_text, unix_error};
use crate::getopt::{Item, Spec, scan};
use crate::tool::{Io, tool};

tool!(Realpath, "realpath", "print the absolute name of files, without links", realpath);
tool!(Readlink, "readlink", "print what links lead to", readlink);

const REALPATH: Spec = Spec {
    flags: "EemLPqsz",
    valued: "",
    long: &[
        ("canonicalize", false),
        ("canonicalize-existing", false),
        ("canonicalize-missing", false),
        ("relative-to", true),
        ("relative-base", true),
        ("quiet", false),
        ("strip", false),
        ("no-symlinks", false),
        ("zero", false),
        ("logical", false),
        ("physical", false),
        ("help", false),
        ("version", false),
    ],
    optional: &[],
};

const REALPATH_USAGE: &str = "Usage: realpath [OPTION]... FILE...
Print the resolved absolute file name.
  -E, --canonicalize           all but the last component must exist (default)
  -e, --canonicalize-existing  all components of the path must exist
  -m, --canonicalize-missing   no path components need exist or be a directory
  -L, --logical                resolve '..' components before symlinks
  -P, --physical               resolve symlinks as encountered (default)
  -q, --quiet                  suppress most error messages
      --relative-to=DIR        print the resolved path relative to DIR
      --relative-base=DIR      print absolute paths unless paths below DIR
  -s, --strip, --no-symlinks   don't expand symlinks
  -z, --zero                   end each output line with NUL, not newline
      --help                   display this help and exit
      --version                output version information and exit

";

const READLINK: Spec = Spec {
    flags: "efmnqsvz",
    valued: "",
    long: &[
        ("canonicalize", false),
        ("canonicalize-existing", false),
        ("canonicalize-missing", false),
        ("no-newline", false),
        ("quiet", false),
        ("silent", false),
        ("verbose", false),
        ("zero", false),
        ("help", false),
        ("version", false),
    ],
    optional: &[],
};

const READLINK_USAGE: &str = "Usage: readlink [OPTION]... FILE...
Print value of a symbolic link or canonical file name

  -f, --canonicalize
         canonicalize by following every symlink
         in every component of the given name recursively;
         all but the last component must exist
  -e, --canonicalize-existing
         canonicalize by following every symlink
         in every component of the given name recursively;
         all components must exist
  -m, --canonicalize-missing
         canonicalize by following every symlink
         in every component of the given name recursively,
         without requirements on components existence
  -n, --no-newline
         do not output the trailing delimiter
  -q, --quiet
  -s, --silent
         suppress most error messages
         (on by default if POSIXLY_CORRECT is not set)
  -v, --verbose
         report error messages
         (on by default if POSIXLY_CORRECT is set)
  -z, --zero
         end each output line with NUL, not newline
      --help
         display this help and exit
      --version
         output version information and exit

";

/// What of a path has to be there.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Need {
    /// All of it.
    All,
    /// All but the last name.
    Parents,
    Nothing,
}

/// How `realpath` reads a name.
#[derive(Clone, Copy)]
struct How {
    need: Need,
    /// Whether links are followed as they are met.
    follows: bool,
    /// Whether links are followed once each `..` is taken away.
    then_follows: bool,
}

/// A path without links: where it begins, and the names from there.
#[derive(Clone, Default)]
struct Real {
    root: PathBuf,
    names: Vec<OsString>,
}

/// The way to a path from a folder, without links, however little of either is there: what `ln -r` writes.
/// @param io: the command's streams; @param to: the path; @param from: the folder.
pub(crate) fn way(io: &Io, to: &str, from: &str) -> io::Result<PathBuf> {
    let how = How { need: Need::Nothing, follows: true, then_follows: false };
    let mut here = None;
    let from = resolve(io, &mut here, from, how)?;
    Ok(resolve(io, &mut here, to, how)?.relative(&from))
}

impl Real {
    fn path(&self) -> PathBuf {
        let mut path = self.root.clone();
        path.extend(&self.names);
        path
    }

    /// Whether this is a folder that holds another path, or that path itself. @param other: the path.
    fn holds(&self, other: &Self) -> bool {
        self.names.len() <= other.names.len()
            && same(self.root.as_os_str(), other.root.as_os_str())
            && self.common(other) == self.names.len()
    }

    /// How many names two paths begin with alike. @param other: the other path.
    fn common(&self, other: &Self) -> usize {
        self.names.iter().zip(&other.names).take_while(|(a, b)| same(a, b)).count()
    }

    /// The way here from a folder, or the whole path where there is none, from one drive to another. @param from: the folder.
    fn relative(&self, from: &Self) -> PathBuf {
        if !same(self.root.as_os_str(), from.root.as_os_str()) {
            return self.path();
        }
        let common = self.common(from);
        let mut way = PathBuf::new();
        way.extend(from.names[common..].iter().map(|_| ".."));
        way.extend(&self.names[common..]);
        if way.as_os_str().is_empty() { PathBuf::from(".") } else { way }
    }
}

/// Whether two names are one to the system. @param a: a name; @param b: another.
fn same(a: &OsStr, b: &OsStr) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}

/// Runs `realpath`; returns its status.
/// @param io: the command's streams. @param args: its arguments.
fn realpath(io: &mut Io, args: &[&str]) -> u8 {
    let mut how = How { need: Need::Parents, follows: true, then_follows: false };
    let (mut is_quiet, mut end) = (false, b'\n');
    let (mut to, mut base) = (None, None);
    let mut files = Vec::new();
    for item in scan(args, &REALPATH) {
        match item {
            Err(message) => return io.misused("realpath", &message),
            Ok(Item::Short('E', _) | Item::Long("canonicalize", _)) => how.need = Need::Parents,
            Ok(Item::Short('e', _) | Item::Long("canonicalize-existing", _)) => how.need = Need::All,
            Ok(Item::Short('m', _) | Item::Long("canonicalize-missing", _)) => how.need = Need::Nothing,
            Ok(Item::Short('L', _) | Item::Long("logical", _)) => (how.follows, how.then_follows) = (false, true),
            Ok(Item::Short('s', _) | Item::Long("strip" | "no-symlinks", _)) => (how.follows, how.then_follows) = (false, false),
            Ok(Item::Short('P', _) | Item::Long("physical", _)) => (how.follows, how.then_follows) = (true, false),
            Ok(Item::Short('q', _) | Item::Long("quiet", _)) => is_quiet = true,
            Ok(Item::Short('z', _) | Item::Long("zero", _)) => end = b'\0',
            Ok(Item::Long("relative-to", value)) => to = value,
            Ok(Item::Long("relative-base", value)) => base = value,
            Ok(Item::Long("help", _)) => return io.say(REALPATH_USAGE),
            Ok(Item::Long(..)) => return io.say(concat!("realpath (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Ok(Item::Operand(file)) => files.push(file),
            Ok(Item::Short(..)) => {}
        }
    }
    if files.is_empty() {
        return io.misused("realpath", "missing operand");
    }
    let mut here = None;
    let (to, base) = match (to, base) {
        (None, None) => (None, None),
        (to, base) => match folders(io, &mut here, to.or_else(|| base.clone()), base, how) {
            Ok(folders) => folders,
            Err(message) => {
                io.complain("realpath", &message);
                return 1;
            }
        },
    };
    let mut status = 0;
    for file in &files {
        match resolve(io, &mut here, file, how) {
            Ok(real) => {
                let shown = match &to {
                    Some(to) if base.as_ref().is_none_or(|base| base.holds(&real)) => real.relative(to),
                    _ => real.path(),
                };
                print(io, &shown, Some(end));
            }
            Err(e) => {
                status = 1;
                if !is_quiet {
                    io.complain_io("realpath", &maybe_quote(file), &e);
                }
            }
        }
    }
    status
}

/// The folders of `--relative-to` and `--relative-base`, or why one is none; without the first where the second does not hold it, for then every path is absolute.
/// @param io: the command's streams; @param here: the folder it runs in, once known; @param to: the first; @param base: the second; @param how: how names are read.
fn folders(
    io: &Io,
    here: &mut Option<Real>,
    to: Option<String>,
    base: Option<String>,
    how: How,
) -> Result<(Option<Real>, Option<Real>), String> {
    // @param name: a folder; @param here: the folder the command runs in, once known.
    let folder = |name: String, here: &mut Option<Real>| {
        let real = resolve(io, here, &name, how)
            .and_then(|real| if how.need == Need::All && !real.path().is_dir() { Err(no_folder()) } else { Ok(real) });
        real.map_err(|e| format!("{}: {}", maybe_quote(&name), os_error_text(&e)))
    };
    let to = to.map(|name| folder(name, here)).transpose()?;
    let base = base.map(|name| folder(name, here)).transpose()?;
    let is_apart = matches!((&to, &base), (Some(to), Some(base)) if !base.holds(to));
    Ok((to.filter(|_| !is_apart), base))
}

/// Runs `readlink`; returns its status.
/// @param io: the command's streams. @param args: its arguments.
fn readlink(io: &mut Io, args: &[&str]) -> u8 {
    let mut need = None;
    let mut is_loud = false;
    let (mut is_bare, mut end) = (false, b'\n');
    let mut files = Vec::new();
    for item in scan(args, &READLINK) {
        match item {
            Err(message) => return io.misused("readlink", &message),
            Ok(Item::Short('f', _) | Item::Long("canonicalize", _)) => need = Some(Need::Parents),
            Ok(Item::Short('e', _) | Item::Long("canonicalize-existing", _)) => need = Some(Need::All),
            Ok(Item::Short('m', _) | Item::Long("canonicalize-missing", _)) => need = Some(Need::Nothing),
            Ok(Item::Short('n', _) | Item::Long("no-newline", _)) => is_bare = true,
            Ok(Item::Short('q' | 's', _) | Item::Long("quiet" | "silent", _)) => is_loud = false,
            Ok(Item::Short('v', _) | Item::Long("verbose", _)) => is_loud = true,
            Ok(Item::Short('z', _) | Item::Long("zero", _)) => end = b'\0',
            Ok(Item::Long("help", _)) => return io.say(READLINK_USAGE),
            Ok(Item::Long(..)) => return io.say(concat!("readlink (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Ok(Item::Operand(file)) => files.push(file),
            Ok(Item::Short(..)) => {}
        }
    }
    if files.is_empty() {
        return io.misused("readlink", "missing operand");
    }
    is_loud |= io.env("POSIXLY_CORRECT").is_some();
    if is_bare && files.len() > 1 {
        io.complain("readlink", "ignoring --no-newline with multiple arguments");
        is_bare = false;
    }
    let mut here = None;
    let mut status = 0;
    for file in &files {
        let found = match need {
            Some(need) => resolve(io, &mut here, file, How { need, follows: true, then_follows: false }).map(|real| real.path()),
            None => target(io, file),
        };
        match found {
            Ok(path) => print(io, &path, (!is_bare).then_some(end)),
            Err(e) => {
                status = 1;
                if is_loud {
                    io.complain_io("readlink", &maybe_quote(file), &e);
                }
            }
        }
    }
    status
}

/// What a link holds. @param io: the command's streams; @param file: the link.
fn target(io: &Io, file: &str) -> io::Result<PathBuf> {
    if file.is_empty() {
        return Err(missing());
    }
    let path = io.path(file);
    match link(&path)? {
        Some(target) => Ok(PathBuf::from(plain(target))),
        None => Err(io::Error::other("Invalid argument")),
    }
}

/// Writes a path as the shell shows one. @param io: the command's streams; @param path: the path; @param end: the byte after it, if any.
fn print(io: &mut Io, path: &Path, end: Option<u8>) {
    let shown = brush_core::sys::fs::shell_path(path.to_path_buf());
    let quoted = io.out_is_tty.then(|| shown.to_str().map(maybe_quote)).flatten();
    let _ = io.out.write_all(quoted.as_deref().map_or_else(|| shown.as_os_str().as_encoded_bytes(), str::as_bytes));
    let _ = io.out.write_all(end.as_slice());
}

fn missing() -> io::Error {
    io::Error::other("No such file or directory")
}

fn no_folder() -> io::Error {
    io::Error::other("Not a directory")
}

/// The path that a name stands for, without links.
/// @param io: the command's streams; @param here: the folder the command runs in, once known; @param name: the name; @param how: how it is read.
fn resolve(io: &Io, here: &mut Option<Real>, name: &str, how: How) -> io::Result<Real> {
    if name.is_empty() {
        return Err(missing());
    }
    let of_open = brush_core::descriptor_in(Path::new(name)).filter(|_| how.follows);
    let open = of_open.map(|_| io.followed(name).into_os_string());
    let name = open.map_or_else(|| brush_core::rawbytes::to_os(name), std::borrow::Cow::Owned);
    let name = brush_core::sys::fs::msys_drive_path(Path::new(&name)).map_or_else(|| name.into_owned(), PathBuf::into_os_string);
    let from = match rooted(&name) {
        Some((Some(_), _)) => Real::default(),
        _ => match here {
            Some(here) => here.clone(),
            None => here.insert(walk(Real::default(), io.path(".").as_os_str(), Need::All, true)?).clone(),
        },
    };
    let real = walk(from, &name, how.need, how.follows)?;
    if how.then_follows { walk(Real::default(), real.path().as_os_str(), how.need, true) } else { Ok(real) }
}

/// A path without links, however little of it is there. @param path: it, from the root on.
pub(crate) fn unlinked(path: &Path) -> PathBuf {
    walk(Real::default(), path.as_os_str(), Need::Nothing, true).map_or_else(|_| path.to_owned(), |real| real.path())
}

/// Goes through a path name by name. On Windows the names of what is there are then those that the folders have: `RUNNER~1` and other letters find it as well.
/// @param at: where a relative one begins; @param name: the path; @param need: what has to be there; @param follows: whether links are followed.
fn walk(mut at: Real, name: &OsStr, need: Need, follows: bool) -> io::Result<Real> {
    let mut left = VecDeque::new();
    enter(&mut at, &mut left, name);
    let mut seen = HashSet::new();
    while let Some(part) = left.pop_front() {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            at.names.pop();
            continue;
        }
        at.names.push(part);
        let path = at.path();
        if follows {
            match link(&path) {
                Ok(Some(target)) => {
                    let mut state = DefaultHasher::new();
                    (&at.names, &left).hash(&mut state);
                    if seen.insert(state.finish()) && seen.len() < MOST_LINKS {
                        at.names.pop();
                        enter(&mut at, &mut left, &plain(target));
                        continue;
                    }
                    if need != Need::Nothing {
                        return Err(io::Error::other("Too many levels of symbolic links"));
                    }
                }
                Ok(None) if !needs_folder(&left) => {}
                Err(e) if need != Need::Nothing && !needs_folder(&left) => allowed(need, &left, unix_error(&path, e))?,
                _ if need == Need::Nothing => {}
                _ => folder(&path).or_else(|e| allowed(need, &left, e))?,
            }
        } else if need != Need::Nothing {
            if needs_folder(&left) {
                folder(&path).or_else(|e| allowed(need, &left, e))?;
            } else if left.is_empty() {
                path.metadata().map(drop).or_else(|e| allowed(need, &left, unix_error(&path, e)))?;
            }
        }
    }
    #[cfg(windows)]
    if follows {
        name_truly(&mut at);
    }
    Ok(at)
}

/// Puts the names that the folders themselves have in the place of the short ones and those in other letters. @param real: a path without links, of which not all has to be there.
#[cfg(windows)]
fn name_truly(real: &mut Real) {
    for count in (1..=real.names.len()).rev() {
        let mut path = real.root.clone();
        path.extend(&real.names[..count]);
        let Ok(found) = path.canonicalize() else { continue };
        // @param part: a part of the path.
        let is_name = |part: &std::path::Component| matches!(part, std::path::Component::Normal(_));
        let names: Vec<OsString> = found.components().filter(is_name).map(|part| part.as_os_str().to_owned()).collect();
        if let Some(first) = names.len().checked_sub(count) {
            real.names.splice(..count, names.into_iter().skip(first));
        }
        return;
    }
}

/// How many links one path may lead through: a link to a path below itself has no end.
const MOST_LINKS: usize = 10_000;

/// Lets a name be missing where it is the last and may be. @param need: what has to be there; @param left: what follows the name; @param e: why it cannot be looked at.
fn allowed(need: Need, left: &VecDeque<OsString>, e: io::Error) -> io::Result<()> {
    if need == Need::Parents && e.kind() == io::ErrorKind::NotFound && left.iter().all(|part| part.is_empty()) { Ok(()) } else { Err(e) }
}

/// Whether what follows a name says that it is a folder: a `/` or a `.` at the end, or a `..`. @param left: what follows it.
fn needs_folder(left: &VecDeque<OsString>) -> bool {
    match left.iter().find(|part| !part.is_empty() && *part != ".") {
        Some(part) => part == "..",
        None => !left.is_empty(),
    }
}

/// @param path: what has to be a folder.
fn folder(path: &Path) -> io::Result<()> {
    match path.metadata() {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(no_folder()),
        Err(e) => Err(unix_error(path, e)),
    }
}

/// What a link holds; nothing for anything else that is there. @param path: the link.
fn link(path: &Path) -> io::Result<Option<OsString>> {
    match path.read_link() {
        Ok(target) => Ok(Some(target.into_os_string())),
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => Ok(None),
        Err(e) => match path.symlink_metadata() {
            Ok(_) if cfg!(windows) => Ok(None),
            _ => Err(e),
        },
    }
}

/// Puts the names of a path before what is left to go through, and goes to where it begins if it is absolute.
/// @param at: the way so far; @param left: what is left; @param name: the path.
fn enter(at: &mut Real, left: &mut VecDeque<OsString>, name: &OsStr) {
    let names = match rooted(name) {
        Some((root, names)) => {
            *at = Real { root: root.unwrap_or_else(|| std::mem::take(&mut at.root)), names: Vec::new() };
            names
        }
        None => name.as_encoded_bytes(),
    };
    for part in names.rsplit(|b| is_separator_byte(*b)) {
        // SAFETY: cut out of an `OsStr` at ASCII characters.
        left.push_front(unsafe { OsStr::from_encoded_bytes_unchecked(part) }.to_os_string());
    }
}

/// Where an absolute path begins, or nothing for the root of the drive it is read on, and its names. @param name: the path.
fn rooted(name: &OsStr) -> Option<(Option<PathBuf>, &[u8])> {
    let bytes = name.as_encoded_bytes();
    #[cfg(windows)]
    if let Some(std::path::Component::Prefix(prefix)) = Path::new(name).components().next() {
        let rest = &bytes[prefix.as_os_str().len()..];
        let root = match prefix.kind() {
            std::path::Prefix::Disk(drive) | std::path::Prefix::VerbatimDisk(drive) => {
                format!("{}:/", char::from(drive.to_ascii_uppercase()))
            }
            _ => format!("{}/", brush_core::rawbytes::os_text(prefix.as_os_str())),
        };
        return Some((Some(PathBuf::from(root)), rest));
    }
    if !bytes.first().is_some_and(|b| is_separator_byte(*b)) {
        return None;
    }
    Some((if cfg!(windows) { None } else { Some(PathBuf::from("/")) }, bytes))
}

/// The path that a link holds as a program writes one: Windows keeps it verbatim (`\\?\C:\dir`). @param target: what the link holds.
fn plain(target: OsString) -> OsString {
    #[cfg(windows)]
    if let Some(text) = target.to_str() {
        if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{share}").into();
        }
        if let Some(rest) =
            text.strip_prefix(r"\\?\").or_else(|| text.strip_prefix(r"\??\")).filter(|rest| rest.as_bytes().get(1) == Some(&b':'))
        {
            return rest.into();
        }
    }
    target
}
