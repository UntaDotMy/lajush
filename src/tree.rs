//! `tree`: folders listed as a tree, as `tree` 2 (Steve Baker's)
//! lists them in a UTF-8 locale, instead of Windows' `tree.com`.
//!
//! Options: `-a` (hidden names too), `-d` (folders only), `-L LEVEL`, `-I
//! PATTERN` (names to leave out, `|` between globs), `-P PATTERN` (files to
//! keep), `-f` (full path), `-F` (`/` after folders), `-i` (no lines),
//! `--dirsfirst`, `--noreport`. Entries are sorted by name. Status: 0; 2
//! when a folder cannot be opened (`[error opening dir]`, as tree).

use std::ffi::OsStr;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use crate::builtin_io::{BROKEN_PIPE_STATUS, os_error_text};
use crate::fnmatch::fnmatch;
use crate::index::{Book, Kind as Listed, Shelf, View};
use crate::tool::{Io, broken_pipe, tool};
use brush_core::{rawbytes, stack};

tool!(Tree, "tree", "list folders as a tree", run);

const USAGE: &str = "usage: tree [-adfiF] [-L level] [-P pattern] [-I pattern] [--dirsfirst] [--noreport] [<directory list>]";

#[derive(Default)]
struct Options {
    all: bool,
    dirs_only: bool,
    level: Option<usize>,
    ignore: Vec<String>,
    keep: Vec<String>,
    full: bool,
    classify: bool,
    no_indent: bool,
    dirs_first: bool,
    no_report: bool,
    roots: Vec<String>,
}

fn parse(args: &[&str]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        i += 1;
        let mut value = || {
            i += 1;
            args.get(i - 1).map(|s| (*s).to_owned()).ok_or_else(|| format!("Missing argument to {a} option."))
        };
        match a {
            "-a" => o.all = true,
            "-d" => o.dirs_only = true,
            "-L" => {
                let v = value()?;
                o.level = Some(v.parse().ok().filter(|&n| n > 0).ok_or("Invalid level, must be greater than 0.")?);
            }
            "-I" => o.ignore.extend(value()?.split('|').map(str::to_owned)),
            "-P" => o.keep.extend(value()?.split('|').map(str::to_owned)),
            "-f" => o.full = true,
            "-F" => o.classify = true,
            "-i" => o.no_indent = true,
            "--dirsfirst" => o.dirs_first = true,
            "--noreport" => o.no_report = true,
            "--" => {
                o.roots.extend(args[i..].iter().map(|s| (*s).to_owned()));
                break;
            }
            _ if a.starts_with('-') && a.len() > 1 => return Err(format!("Invalid argument `{a}'.")),
            _ => o.roots.push(a.to_owned()),
        }
    }
    Ok(o)
}

struct Counts {
    dirs: usize,
    files: usize,
}

struct Entry {
    name: String,
    dir: bool,
    /// Where the index has it.
    book: Option<Book>,
}

/// Whether `name` matches the shell glob `pattern`.
fn glob(pattern: &str, name: &str) -> bool {
    fnmatch(&pattern.chars().collect::<Vec<_>>(), &name.chars().collect::<Vec<_>>(), false)
}

/// The entries of a folder to show, sorted.
/// @param o: what is asked for; @param dir: the folder; @param shelf: the same as the index has it.
fn entries(o: &Options, dir: &Path, shelf: Option<Arc<Shelf>>) -> std::io::Result<Vec<Entry>> {
    let mut list = Vec::new();
    // @param name: of something in the folder. @param is_dir: tells whether it is a folder or leads to one. @param book: where the index has it.
    let mut add = |name: &OsStr, is_dir: &dyn Fn() -> bool, book: &dyn Fn() -> Option<Book>| {
        let name = rawbytes::os_text(name).into_owned();
        if (!o.all && name.starts_with('.')) || o.ignore.iter().any(|p| glob(p, &name)) {
            return;
        }
        let dir = is_dir();
        if dir || (!o.dirs_only && (o.keep.is_empty() || o.keep.iter().any(|p| glob(p, &name)))) {
            list.push(Entry { name, dir, book: book() });
        }
    };
    match shelf {
        Some(shelf) => {
            for (at, item) in shelf.items().iter().enumerate() {
                let is_dir = || item.kind == Listed::Folder || (item.kind == Listed::Other && dir.join(&item.name).is_dir());
                add(&item.name, &is_dir, &|| Some(shelf.book(at)));
            }
        }
        None => {
            for e in std::fs::read_dir(dir)? {
                let e = e?;
                let is_dir = || e.file_type().is_ok_and(|kind| kind.is_dir() || (kind.is_symlink() && e.path().is_dir()));
                add(&e.file_name(), &is_dir, &|| None);
            }
        }
    }
    list.sort_by(|a, b| {
        let first = if o.dirs_first { b.dir.cmp(&a.dir) } else { std::cmp::Ordering::Equal };
        first.then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())).then_with(|| a.name.cmp(&b.name))
    });
    Ok(list)
}

/// A folder to list.
struct Place<'a> {
    dir: &'a Path,
    /// How its name is shown before those in it.
    shown: &'a str,
    /// Gives the same folder as the index has it.
    shelf: &'a dyn Fn() -> Option<Arc<Shelf>>,
}

/// Writes a folder's entries. @param o: the options. @param out: where to. @param place: the folder. @param lead: the prefix of each line.
/// @param depth: how deep it is. @param counts: counts what is written.
fn walk(o: &Options, out: &mut dyn Write, place: &Place<'_>, lead: &str, depth: usize, counts: &mut Counts) -> std::io::Result<()> {
    if o.level.is_some_and(|l| depth > l) {
        return Ok(());
    }
    let Place { dir, shown, shelf } = place;
    let Ok(list) = entries(o, dir, shelf()) else {
        return Ok(());
    };
    let last_index = list.len().saturating_sub(1);
    for (k, e) in list.iter().enumerate() {
        crate::stop::check();
        let last = k == last_index;
        let branch = if o.no_indent {
            ""
        } else if last {
            "└── "
        } else {
            "├── "
        };
        let path = if shown.is_empty() { e.name.clone() } else { format!("{shown}/{}", e.name) };
        let label = if o.full { path.as_str() } else { e.name.as_str() };
        let mark = if o.classify && e.dir { "/" } else { "" };
        writeln!(out, "{lead}{branch}{label}{mark}")?;
        if e.dir {
            counts.dirs += 1;
            let next = if o.no_indent { String::new() } else { format!("{lead}{}", if last { "    " } else { "│   " }) };
            let dir = dir.join(&e.name);
            let place = Place { dir: &dir, shown: &path, shelf: &|| e.book.as_ref()?.open(&dir) };
            stack::with_room(|| walk(o, out, &place, &next, depth + 1, counts))?;
        } else {
            counts.files += 1;
        }
    }
    Ok(())
}

/// Runs `tree`; returns the status.
/// @param io: the command's streams. @param args: the command line.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let mut o = match parse(args) {
        Ok(o) => o,
        Err(message) => {
            return io.refuse(2, &format!("tree: {message}\n{USAGE}"));
        }
    };
    if o.roots.is_empty() {
        o.roots.push(".".to_owned());
    }
    let mut counts = Counts { dirs: 0, files: 0 };
    let mut status = 0;
    let roots = std::mem::take(&mut o.roots);
    for root in &roots {
        let path = io.path(root);
        let written = match std::fs::read_dir(&path) {
            Ok(_) => {
                // tree 2 counts each root it lists, and marks it with -F too.
                counts.dirs += 1;
                let shown = if o.full { root.as_str() } else { "" };
                let mark = if o.classify { "/" } else { "" };
                let view = View::of(&path);
                let place = Place { dir: &path, shown, shelf: &|| view.as_ref().and_then(|(view, id)| Shelf::first(view, *id, &path)) };
                writeln!(io.out, "{root}{mark}").and_then(|()| walk(&o, &mut io.out, &place, "", 1, &mut counts))
            }
            Err(e) => {
                status = 2;
                let reason = if path.exists() { os_error_text(&e) } else { "error opening dir".to_owned() };
                writeln!(io.out, "{root}  [{reason}]")
            }
        };
        if let Err(e) = written {
            return if broken_pipe(&e) { BROKEN_PIPE_STATUS } else { 1 };
        }
    }
    if !o.no_report {
        let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let report = if o.dirs_only {
            plural(counts.dirs, "directory", "directories")
        } else {
            format!("{}, {}", plural(counts.dirs, "directory", "directories"), plural(counts.files, "file", "files"))
        };
        let _ = writeln!(io.out, "\n{report}");
    }
    status
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn options_and_roots() {
        let o = parse(&["-a", "-L", "2", "-I", "target|*.o", "src"]).unwrap();
        assert!(o.all);
        assert_eq!((o.level, o.ignore, o.roots), (Some(2), vec!["target".to_owned(), "*.o".to_owned()], vec!["src".to_owned()]));
        assert!(parse(&["-L", "0"]).is_err());
    }
}
