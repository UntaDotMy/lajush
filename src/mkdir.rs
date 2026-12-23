//! `mkdir` after GNU coreutils 9.12: options, messages, statuses, and going on after a folder that cannot be made. See `docs/file-tools.md`.

use std::io::{self, Write};
use std::path::Path;

use crate::builtin_io::{gnu_quote, is_separator, last_name, unix_error};
use crate::copy::has_marks;
use crate::getopt::{Item, Spec, scan};
use crate::ls::quoteaf;
use crate::mode::{self, Change};
use crate::tool::{Io, tool};

tool!(Mkdir, "mkdir", "make folders", run);

const SPEC: Spec = Spec {
    flags: "pvZ",
    valued: "m",
    long: &[("context", false), ("mode", true), ("parents", false), ("verbose", false), ("help", false), ("version", false)],
    optional: &["context"],
};

const USAGE: &str = "Usage: mkdir [OPTION]... DIRECTORY...
Make folders.

  -p, --parents        make the folders above it too; one that is there is no error
  -m, --mode=MODE      the mode, as chmod reads it; not for the folders above
  -v, --verbose        name each folder that is made
  -Z, --context[=CTX]  set the SELinux mark, where the system has any
      --help           show this help
      --version        show the version
";

/// What was asked for.
#[derive(Default)]
struct Options {
    has_parents: bool,
    is_verbose: bool,
    mode: Option<Vec<Change>>,
}

/// Runs `mkdir`; returns its status.
/// @param io: the command's streams. @param args: its arguments.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let mut o = Options::default();
    let (mut mode, mut names) = (None, Vec::new());
    for item in scan(args, &SPEC) {
        match item {
            Err(message) => return io.misused("mkdir", &message),
            Ok(Item::Short('p', _) | Item::Long("parents", _)) => o.has_parents = true,
            Ok(Item::Short('v', _) | Item::Long("verbose", _)) => o.is_verbose = true,
            Ok(Item::Short('m', text) | Item::Long("mode", text)) => mode = text,
            Ok(Item::Short('Z', _) | Item::Long("context", _)) if has_marks() && io.leave_to_system() => return 0,
            Ok(Item::Long("context", Some(_))) => {
                io.complain("mkdir", "warning: ignoring --context; it requires an SELinux/SMACK-enabled kernel");
            }
            Ok(Item::Short(..) | Item::Long("context", None)) => {}
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(Item::Long(..)) => return io.say(concat!("mkdir (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Ok(Item::Operand(name)) => names.push(name),
        }
    }
    if names.is_empty() {
        return io.misused("mkdir", "missing operand");
    }
    if let Some(text) = mode {
        o.mode = mode::read(&text);
        if o.mode.is_none() {
            io.complain("mkdir", &format!("invalid mode {}", gnu_quote(&text)));
            return 1;
        }
    }
    let mut status = 0;
    for name in &names {
        if let Err((name, e)) = make(io, name, &o) {
            io.complain_io("mkdir", &format!("cannot create directory {}", gnu_quote(name)), &e);
            status = 1;
        }
    }
    status
}

/// Makes a folder; with `-p` those above it first, where they are not there. An error comes with the name it is about.
/// @param io: the command's streams. @param name: the folder. @param o: what was asked for.
fn make<'n>(io: &mut Io, name: &'n str, o: &Options) -> Result<(), (&'n str, io::Error)> {
    if name.is_empty() {
        return Err((name, io::ErrorKind::NotFound.into()));
    }
    let mut made = make_one(io, name, o);
    if made.is_err() && o.has_parents && !io.path(name).is_dir() {
        make_above(io, name, o)?;
        made = make_one(io, name, o);
    }
    match made {
        Ok(()) => tell(io, name, o),
        Err(_) if o.has_parents && io.path(name).is_dir() => {}
        Err(e) => return Err((name, e)),
    }
    Ok(())
}

/// Makes the last folder of a path. Windows would make `x` for `x/.`, and what `x/..` stands for there is only known once there is an `x`; nor does it always say that something is in the way.
/// @param io: the command's streams. @param name: the folder. @param o: what was asked for.
fn make_one(io: &Io, name: &str, o: &Options) -> io::Result<()> {
    let path = io.path(name);
    if cfg!(unix) {
        return create(&path, o.mode.as_deref());
    }
    let last = last_name(name);
    if matches!(last, "." | "..") {
        let above = io.path(name.trim_end_matches(is_separator).strip_suffix(last).filter(|above| !above.is_empty()).unwrap_or("."));
        return Err(match above.metadata() {
            Ok(meta) if meta.is_dir() => io::ErrorKind::AlreadyExists.into(),
            Ok(_) => io::ErrorKind::NotADirectory.into(),
            Err(e) => unix_error(&above, e),
        });
    }
    create(&path, o.mode.as_deref())
        .map_err(|e| if path.symlink_metadata().is_ok() { io::ErrorKind::AlreadyExists.into() } else { unix_error(&path, e) })
}

/// Makes the folders above one, from the outermost. @param io: the command's streams; @param name: the folder; @param o: what was asked for.
fn make_above<'n>(io: &mut Io, name: &'n str, o: &Options) -> Result<(), (&'n str, io::Error)> {
    let name = name.trim_end_matches(is_separator);
    for (end, _) in name.char_indices().filter(|(_, c)| is_separator(*c)) {
        let above = &name[..end];
        if above.is_empty() || above.ends_with(is_separator) {
            continue;
        }
        let path = io.path(above);
        match create(&path, None).and_then(|()| keep_open(&path)) {
            Ok(()) => tell(io, above, o),
            Err(e) => match path.metadata() {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return Err((above, io::ErrorKind::NotADirectory.into())),
                Err(_) => return Err((above, e)),
            },
        }
    }
    Ok(())
}

/// Names a folder that was made, if that was asked for. @param io: the command's streams; @param name: the folder; @param o: what was asked for.
fn tell(io: &mut Io, name: &str, o: &Options) {
    if o.is_verbose {
        let _ = writeln!(io.out, "mkdir: created directory {}", quoteaf(name));
    }
}

/// Makes one folder, at no time open to more than was asked for. @param path: where; @param changes: its mode, if not what the umask leaves.
#[cfg(unix)]
fn create(path: &Path, changes: Option<&[Change]>) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let Some(changes) = changes else { return std::fs::create_dir(path) };
    let umask = crate::tar::rights().1;
    std::fs::DirBuilder::new().mode(mode::changed(0o777, true, umask, changes) & 0o777).create(path)?;
    let made = path.symlink_metadata()?.mode() & 0o7777;
    let wanted = mode::changed(0o777 | (made & 0o7000), true, umask, changes);
    if wanted == made { Ok(()) } else { set_mode(path, wanted) }
}

/// Makes one folder; Windows has no modes. @param path: where; @param _changes: unused.
#[cfg(windows)]
fn create(path: &Path, _changes: Option<&[Change]>) -> io::Result<()> {
    std::fs::create_dir(path)
}

/// Lets a folder be gone into and written to by its owner, whatever the umask, for there is more to make in it. @param path: the folder.
#[cfg(unix)]
fn keep_open(path: &Path) -> io::Result<()> {
    let made = std::os::unix::fs::MetadataExt::mode(&path.symlink_metadata()?) & 0o7777;
    if made & 0o300 == 0o300 { Ok(()) } else { set_mode(path, made | 0o300) }
}

/// Windows has no modes. @param _path: unused.
#[cfg(windows)]
fn keep_open(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Sets the mode of a folder, and never of what a link leads to. @param path: the folder; @param mode: its mode.
#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
    // SAFETY: only reads the path.
    match unsafe { libc::fchmodat(libc::AT_FDCWD, path.as_ptr(), mode, libc::AT_SYMLINK_NOFOLLOW) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}
