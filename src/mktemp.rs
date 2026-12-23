//! `mktemp` after GNU coreutils 9.12: options, messages and statuses. See `docs/commands.md`.

use std::fs::OpenOptions;
use std::io::{self, BufWriter, Write};
use std::path::Path;

use crate::builtin_io::{gnu_quote, os_error_text, unix_error};
use crate::getopt::{Item, Spec, scan};
use crate::tool::{Io, tool};

tool!(Mktemp, "mktemp", "make a temporary file or folder", run);

const SPEC: Spec = Spec {
    flags: "dqtu",
    valued: "p",
    long: &[
        ("directory", false),
        ("quiet", false),
        ("dry-run", false),
        ("suffix", true),
        ("tmpdir", false),
        ("help", false),
        ("version", false),
    ],
    optional: &["tmpdir"],
};

const USAGE: &str = "Usage: mktemp [OPTION]... [TEMPLATE]
Create a temporary file or directory, safely, and print its name.
TEMPLATE must contain at least 3 consecutive 'X's in last component.
If TEMPLATE is not specified, use tmp.XXXXXXXXXX, and --tmpdir is implied.
Files are created u+rw, and directories u+rwx, minus umask restrictions.

  -d, --directory
         create a directory, not a file
  -u, --dry-run
         do not create anything; merely print a name (unsafe)
  -q, --quiet
         suppress diagnostics about file/dir-creation failure
      --suffix=SUFF
         append SUFF to TEMPLATE; SUFF must not contain a slash.
         This option is implied if TEMPLATE does not end in X
  -p DIR, --tmpdir[=DIR]
         interpret TEMPLATE relative to DIR;
         if DIR is not specified, use $TMPDIR if set, else /tmp.
         With this option, TEMPLATE must not be an absolute name;
         unlike with -t, TEMPLATE may contain slashes,
         but mktemp creates only the final component
  -t
         interpret TEMPLATE as a single file name component,
         relative to a directory: $TMPDIR, if set;
         else the directory specified via -p; else /tmp [deprecated]
      --help
         display this help and exit
      --version
         output version information and exit

";

/// What the names are made of.
const LETTERS: &[u8; 62] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// How many names are tried before giving up.
const TRIES: usize = 62 * 62 * 62;

/// What the command line asks for.
#[derive(Default)]
struct Options {
    makes_folder: bool,
    is_quiet: bool,
    is_dry: bool,
    /// Whether the name goes into a folder for temporary files.
    is_in_folder: bool,
    /// `-t`.
    is_one_name: bool,
    folder: Option<String>,
    suffix: Option<String>,
}

/// A name with a row of `X` in it.
struct Template {
    before: String,
    count: usize,
    suffix: String,
}

/// Runs `mktemp`; returns its status.
/// @param io: the command's streams. @param args: its arguments.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let mut options = Options::default();
    let mut names = Vec::new();
    for item in scan(args, &SPEC) {
        match item {
            Err(message) => return misused(io, &message),
            Ok(Item::Short('d', _) | Item::Long("directory", _)) => options.makes_folder = true,
            Ok(Item::Short('q', _) | Item::Long("quiet", _)) => options.is_quiet = true,
            Ok(Item::Short('u', _) | Item::Long("dry-run", _)) => options.is_dry = true,
            Ok(Item::Short('t', _)) => (options.is_in_folder, options.is_one_name) = (true, true),
            Ok(Item::Short('p', folder) | Item::Long("tmpdir", folder)) => (options.is_in_folder, options.folder) = (true, folder),
            Ok(Item::Long("suffix", suffix)) => options.suffix = suffix,
            Ok(Item::Long("help", _)) => return say(io, USAGE),
            Ok(Item::Long(..)) => return say(io, concat!("mktemp (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Ok(Item::Operand(name)) => names.push(name),
            Ok(Item::Short(..)) => {}
        }
    }
    if names.len() > 1 {
        return misused(io, "too many templates");
    }
    let name = names.pop().unwrap_or_else(|| {
        options.is_in_folder = true;
        "tmp.XXXXXXXXXX".to_owned()
    });
    let template = match template(io, name, &options) {
        Ok(template) => template,
        Err(message) => {
            io.complain("mktemp", &message);
            return 1;
        }
    };
    match make(io, &template, &options) {
        Ok(name) => tell(io, &name, &options),
        Err(e) => {
            if !options.is_quiet {
                let kind = if options.makes_folder { "directory" } else { "file" };
                let whole = format!("{}{}{}", template.before, "X".repeat(template.count), template.suffix);
                io.complain(
                    "mktemp",
                    &format!("failed to create {kind} via template {}: {}", gnu_quote(whole.as_bytes()), os_error_text(&e)),
                );
            }
            1
        }
    }
}

/// Reads the template and puts it into its folder, or says what is wrong with it.
/// @param io: the command's streams; @param name: the template as written; @param options: what was asked for.
fn template(io: &Io, name: String, options: &Options) -> Result<Template, String> {
    let (front, suffix) = match &options.suffix {
        Some(suffix) if name.ends_with('X') => (name.as_str(), suffix.as_str()),
        Some(_) => return Err(format!("with --suffix, template {} must end in X", gnu_quote(name.as_bytes()))),
        None => name.split_at(name.rfind('X').map_or(name.len(), |last| last + 1)),
    };
    let whole = format!("{front}{suffix}");
    if suffix.contains(is_separator) {
        return Err(format!("invalid suffix {}, contains directory separator", gnu_quote(suffix.as_bytes())));
    }
    let before = front.trim_end_matches('X');
    let count = front.len() - before.len();
    if count < 3 {
        return Err(format!("too few X's in template {}", gnu_quote(whole.as_bytes())));
    }
    let mut before = before.to_owned();
    if options.is_in_folder {
        let variable = io.env("TMPDIR").filter(|folder| !folder.is_empty());
        let option = options.folder.clone().filter(|folder| !folder.is_empty());
        let folder = if options.is_one_name { variable.or(option) } else { option.or(variable) };
        if options.is_one_name && before.contains(is_separator) {
            return Err(format!("invalid template, {}, contains directory separator", gnu_quote(whole.as_bytes())));
        }
        if before.starts_with(is_separator) || Path::new(&before).is_absolute() {
            return Err(format!("invalid template, {}; with --tmpdir, it may not be absolute", gnu_quote(whole.as_bytes())));
        }
        let folder = folder.unwrap_or_else(|| "/tmp".to_owned());
        let slash = if folder.ends_with(is_separator) { "" } else { "/" };
        before.insert_str(0, &format!("{folder}{slash}"));
    }
    Ok(Template { before, count, suffix: suffix.to_owned() })
}

/// @param c: a character of a path.
fn is_separator(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// Makes the file or the folder under a name that nothing has, and returns the name.
/// @param io: the command's streams; @param template: the name to fill in; @param options: what was asked for.
fn make(io: &Io, template: &Template, options: &Options) -> io::Result<String> {
    for _ in 0..TRIES {
        let name = format!("{}{}{}", template.before, letters(template.count)?, template.suffix);
        let path = io.path(&name);
        let made = if options.is_dry {
            match path.symlink_metadata() {
                Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            }
        } else if options.makes_folder {
            make_folder(&path)
        } else {
            make_file(&path)
        };
        match made {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            made => return made.map(|()| name).map_err(|e| unix_error(&path, e)),
        }
    }
    Err(io::Error::other("File exists"))
}

/// Letters and digits that nobody can foresee. @param count: how many.
fn letters(count: usize) -> io::Result<String> {
    let mut text = String::with_capacity(count);
    let mut bytes = [0; 64];
    while text.len() < count {
        getrandom::fill(&mut bytes).map_err(io::Error::from)?;
        let fair = bytes.iter().map(|b| usize::from(*b)).filter(|b| *b < 256 - 256 % LETTERS.len());
        text.extend(fair.map(|b| char::from(LETTERS[b % LETTERS.len()])).take(count - text.len()));
    }
    Ok(text)
}

/// Makes a file that only its owner may read and write. @param path: the file.
fn make_file(path: &Path) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path).map(drop)
}

/// Makes a folder that only its owner may use. @param path: the folder.
fn make_folder(path: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    #[cfg(windows)]
    builder.recursive(false);
    builder.create(path)
}

/// Prints the name, and takes back what was made if nobody can read it there. @param io: the command's streams; @param name: the name; @param options: what was asked for.
fn tell(io: &mut Io, name: &str, options: &Options) -> u8 {
    let shown = brush_core::sys::fs::normalize_path_separators(name);
    let Err(e) = writeln!(io.out, "{shown}").and_then(|()| io.out.flush()) else { return 0 };
    drop(std::mem::replace(&mut io.out, BufWriter::new(Box::new(io::sink()))).into_parts());
    if !options.is_dry {
        let path = io.path(name);
        let _ = if options.makes_folder { std::fs::remove_dir(path) } else { std::fs::remove_file(path) };
    }
    if !options.is_quiet {
        io.complain("mktemp", &format!("write error: {}", os_error_text(&e)));
    }
    1
}

/// Says what was asked for, and nothing else. @param io: the command's streams; @param text: the help or the version.
fn say(io: &mut Io, text: &str) -> u8 {
    let _ = io.out.write_all(text.as_bytes());
    0
}

/// Refuses a command line. @param io: the command's streams; @param message: what is wrong.
fn misused(io: &mut Io, message: &str) -> u8 {
    io.complain("mktemp", message);
    let _ = writeln!(io.err, "Try 'mktemp --help' for more information.");
    1
}
