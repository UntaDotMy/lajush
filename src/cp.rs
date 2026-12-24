//! `cp` after GNU coreutils 9.12: options, messages, questions and statuses. How a file gets to its place is in `copy.rs`. See `docs/file-tools.md`.

use crate::backup::{Asked, Backup};
use crate::builtin_io::{join, last_name};
use crate::copy::operands::{Operands, Target, UPDATES, stripped};
use crate::copy::{Asks, Came, Copier, Follow, Keep, Keeps, Make, Name, Options, Share, Sparse, Update, has_marks};
use crate::getopt::{Item, Spec, argmatch, scan};
use crate::tool::{Io, tool};

tool!(Cp, "cp", "copy files, and folders with all they hold", cp);

const CP: Spec = Spec {
    flags: "abdfHilLnprsuvxPRTZ",
    valued: "tS",
    long: &[
        ("archive", false),
        ("attributes-only", false),
        ("backup", false),
        ("copy-contents", false),
        ("debug", false),
        ("dereference", false),
        ("force", false),
        ("interactive", false),
        ("link", false),
        ("no-clobber", false),
        ("no-dereference", false),
        ("no-preserve", true),
        ("no-target-directory", false),
        ("one-file-system", false),
        ("parents", false),
        ("path", false),
        ("preserve", false),
        ("recursive", false),
        ("remove-destination", false),
        ("sparse", true),
        ("reflink", false),
        ("strip-trailing-slashes", false),
        ("suffix", true),
        ("symbolic-link", false),
        ("target-directory", true),
        ("update", false),
        ("verbose", false),
        ("keep-directory-symlink", false),
        ("context", false),
        ("help", false),
        ("version", false),
    ],
    optional: &["backup", "preserve", "reflink", "update", "context"],
};

const USAGE: &str = "Usage: cp [OPTION]... [-T] SOURCE DEST
  or:  cp [OPTION]... SOURCE... FOLDER
  or:  cp [OPTION]... -t FOLDER SOURCE...
Copy SOURCE to DEST, or every SOURCE into FOLDER.

What is copied:
  -r, -R, --recursive             copy folders with all they hold
  -H                              follow links that are a SOURCE
  -L, --dereference               follow every link
  -P, --no-dereference            copy links as links, as -r does
  -x, --one-file-system           do not go into folders of other file systems
      --copy-contents             with -r, copy what can be read from fifos and devices
      --parents                   make the folders of SOURCE's path in FOLDER too
      --strip-trailing-slashes    take each SOURCE without a / at its end
      --attributes-only           copy no content, only what is kept beside it

What a copy keeps:
  -a, --archive                   everything, links as links: like -dR --preserve=all
  -d                              links as links, and names of one file as such
  -p                              like --preserve=mode,ownership,timestamps
      --preserve[=LIST]           keep what LIST names
      --no-preserve=LIST          do not keep it
      --reflink[=WHEN]            share the content: always, never, or auto where the file system can
      --sparse=WHEN               make holes: always where there are zeros, never, or auto where SOURCE has them
  -Z, --context[=CTX]             set the SELinux mark, where the system has any

What happens to files that are there:
  -f, --force                     remove one that cannot be written to, and try again
  -i, --interactive               ask before a file is replaced
  -n, --no-clobber                leave files that are there, like --update=none
      --update[=WHICH]            replace all, none, none-fail or older files; older without WHICH
  -u                              like --update=older
      --remove-destination        remove each file first
      --keep-directory-symlink    with --copy-contents, go into a folder that a link leads to
      --backup[=CONTROL]          keep what is replaced under another name
  -b                              like --backup
  -S, --suffix=SUFFIX             end the names of kept files with SUFFIX, not ~

  -l, --link                      make hard links, not copies
  -s, --symbolic-link             make symbolic links, not copies
  -t, --target-directory=FOLDER   copy into FOLDER
  -T, --no-target-directory       DEST is a name, never a folder to copy into
  -v, --verbose                   name each file
      --debug                     like -v, and tell how files are copied
      --help                      show this help
      --version                   show the version

LIST is a list of mode, ownership, timestamps, links, context, xattr or all, with commas. CONTROL is none or off, numbered or t, simple or never, existing or nil (numbered if there are such copies); without one, $VERSION_CONTROL, else existing. $SIMPLE_BACKUP_SUFFIX stands for -S. With -f and a backup, a file can be copied to itself: then the backup is the copy.
";

/// What `--preserve` can name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Mode,
    Times,
    Owner,
    Links,
    Mark,
    Attributes,
    All,
}

const PARTS: [(&str, Part); 7] = [
    ("mode", Part::Mode),
    ("timestamps", Part::Times),
    ("ownership", Part::Owner),
    ("links", Part::Links),
    ("context", Part::Mark),
    ("xattr", Part::Attributes),
    ("all", Part::All),
];

const SPARSE: [(&str, Sparse); 3] = [("never", Sparse::Never), ("auto", Sparse::Auto), ("always", Sparse::Always)];

const SHARE: [(&str, Share); 3] = [("auto", Share::Auto), ("always", Share::Always), ("never", Share::Never)];

/// What a command line asks for, as it is read.
#[derive(Default)]
struct Line {
    o: Options,
    operands: Operands,
    asked: Asked,
    /// Which links to follow, if that was said.
    follow: Option<Follow>,
    /// Whether every file that is there stays, which the last of `-i` and `-n` says.
    leaves_all: bool,
    /// Whether what is no file is copied by what can be read from it, also with `-r`.
    reads_all: bool,
    has_parents: bool,
    /// Whether a mark for SELinux is to be set.
    sets_mark: bool,
    is_hard: bool,
    is_symbolic: bool,
}

/// An operand. @param io: the command's streams; @param name: the operand; @param is_followed: whether it is followed where it is a link.
fn named(io: &Io, name: String, is_followed: bool) -> Name {
    if is_followed { Name::followed(io, name) } else { Name::new(io, name) }
}

/// Runs `cp`; returns its status.
/// @param io: the command's streams. @param args: its arguments.
fn cp(io: &mut Io, args: &[&str]) -> u8 {
    let mut line = Line::default();
    for item in scan(args, &CP) {
        let done = match item {
            Err(message) => Err(message),
            Ok(Item::Operand(file)) => {
                line.operands.files.push(file);
                Ok(())
            }
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(Item::Long("version", _)) => return io.say(concat!("cp (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Ok(Item::Short('t', folder) | Item::Long("target-directory", folder)) => {
                if let Err(message) = line.operands.go_into(folder) {
                    io.complain("cp", message);
                    return 1;
                }
                Ok(())
            }
            Ok(Item::Short('Z', _) | Item::Long("context", None)) => {
                line.sets_mark = true;
                Ok(())
            }
            Ok(Item::Long("context", _)) => {
                line.sets_mark = true;
                if !has_marks() {
                    io.complain("cp", "warning: ignoring --context; it requires an SELinux-enabled kernel");
                }
                Ok(())
            }
            Ok(item) => line.take(item),
        };
        if let Err(message) = done {
            return io.misused("cp", &message);
        }
    }
    if let Err(message) = line.settle(io) {
        return io.misused("cp", &message);
    }
    let Line { o, operands, has_parents, sets_mark, .. } = line;
    if sets_mark && has_marks() && io.leave_to_system() {
        return 0;
    }
    if o.keeps.mark && !has_marks() {
        io.complain("cp", "cannot preserve security context without an SELinux-enabled kernel");
        return 1;
    }
    run(io, o, operands, has_parents)
}

impl Line {
    /// Takes an option that only says how to copy; or gives what is wrong with it. @param item: the option.
    fn take(&mut self, item: Item) -> Result<(), String> {
        let o = &mut self.o;
        match item {
            Item::Short('a', _) | Item::Long("archive", _) => {
                (self.follow, o.is_recursive) = (Some(Follow::Never), true);
                (o.keeps.mode, o.keeps.owner, o.keeps.times, o.keeps.links) = (Keep::Yes, true, true, true);
                (o.keeps.attributes, o.keeps.is_quiet, o.keeps.must) = (true, true, true);
            }
            Item::Short('d', _) => (self.follow, o.keeps.links) = (Some(Follow::Never), true),
            Item::Short('p', _) | Item::Long("preserve", None) => {
                (o.keeps.mode, o.keeps.owner, o.keeps.times, o.keeps.must) = (Keep::Yes, true, true, true);
            }
            Item::Long("preserve", Some(list)) => {
                keep(&mut o.keeps, "--preserve", &list, true)?;
                o.keeps.must = true;
            }
            Item::Long("no-preserve", list) => keep(&mut o.keeps, "--no-preserve", &list.unwrap_or_default(), false)?,
            Item::Short('H', _) => self.follow = Some(Follow::Operands),
            Item::Short('L', _) | Item::Long("dereference", _) => self.follow = Some(Follow::Always),
            Item::Short('P', _) | Item::Long("no-dereference", _) => self.follow = Some(Follow::Never),
            Item::Short('r' | 'R', _) | Item::Long("recursive", _) => o.is_recursive = true,
            Item::Short('x', _) | Item::Long("one-file-system", _) => o.is_one_system = true,
            Item::Long("copy-contents", _) => self.reads_all = true,
            Item::Long("parents" | "path", _) => self.has_parents = true,
            Item::Long("strip-trailing-slashes", _) => self.operands.is_stripped = true,
            Item::Short('T', _) | Item::Long("no-target-directory", _) => self.operands.is_name = true,
            Item::Long("attributes-only", _) => o.only_attributes = true,
            Item::Long("reflink", when) => o.share = when.map_or(Ok(Share::Always), |when| argmatch("--reflink", &when, &SHARE))?,
            Item::Long("sparse", when) => o.sparse = argmatch("--sparse", &when.unwrap_or_default(), &SPARSE)?,
            Item::Short('f', _) | Item::Long("force", _) => o.is_forced = true,
            Item::Short('i', _) | Item::Long("interactive", _) => (o.asks, self.leaves_all) = (Asks::Always, false),
            Item::Short('n', _) | Item::Long("no-clobber", _) => (o.asks, self.leaves_all) = (Asks::Never, true),
            Item::Short('u', _) | Item::Long("update", None) => o.update = Update::Older,
            Item::Long("update", Some(which)) => o.update = argmatch("--update", &which, &UPDATES)?,
            Item::Long("remove-destination", _) => o.removes_first = true,
            Item::Long("keep-directory-symlink", _) => o.enters_links = true,
            Item::Short('b', _) => self.asked.keep(None),
            Item::Long("backup", control) => self.asked.keep(control),
            Item::Short('S', suffix) | Item::Long("suffix", suffix) => self.asked.end_with(suffix),
            Item::Short('l', _) | Item::Long("link", _) => self.is_hard = true,
            Item::Short('s', _) | Item::Long("symbolic-link", _) => self.is_symbolic = true,
            Item::Short('v', _) | Item::Long("verbose", _) => o.is_verbose = true,
            Item::Long("debug", _) => (o.is_verbose, o.is_debug) = (true, true),
            Item::Short(..) | Item::Long(..) | Item::Operand(_) => {}
        }
        Ok(())
    }

    /// Puts together what the options say, once all are known; or gives why they do not go together. @param io: the command's streams, for the variables.
    fn settle(&mut self, io: &Io) -> Result<(), String> {
        let o = &mut self.o;
        if o.share == Share::Auto && o.sparse == Sparse::Never {
            o.share = Share::Never;
        }
        o.make = match (self.is_hard, self.is_symbolic) {
            (true, true) => return Err("cannot make both hard and symbolic links".to_owned()),
            (true, false) => Make::HardLink,
            (false, true) => Make::SymbolicLink,
            (false, false) => Make::Copy,
        };
        if self.leaves_all {
            o.update = Update::None;
        }
        if self.asked.is_wanted() && matches!(o.update, Update::None | Update::NoneOrFail) {
            return Err("--backup is mutually exclusive with -n or --update=none-fail".to_owned());
        }
        if o.share == Share::Always && o.sparse != Sparse::Auto {
            return Err("--reflink can be used only with --sparse=auto".to_owned());
        }
        o.backup = std::mem::take(&mut self.asked).settle(io)?;
        let follows = if o.is_recursive && !self.is_hard { Follow::Never } else { Follow::Always };
        o.follow = self.follow.unwrap_or(follows);
        o.reads_all = self.reads_all || !o.is_recursive;
        Ok(())
    }
}

/// Takes the list of an option that says what a copy keeps; or gives what is wrong with it. @param keeps: what a copy keeps; @param option: the option; @param list: its value; @param is_kept: whether it says what is kept, not what is not.
fn keep(keeps: &mut Keeps, option: &str, list: &str, is_kept: bool) -> Result<(), String> {
    for word in list.split(',') {
        let part = argmatch(option, word, &PARTS)?;
        let is_all = part == Part::All;
        if is_all || part == Part::Mode {
            keeps.mode = if is_kept { Keep::Yes } else { Keep::No };
        }
        if is_all || part == Part::Times {
            keeps.times = is_kept;
        }
        if is_all || part == Part::Owner {
            keeps.owner = is_kept;
        }
        if is_all || part == Part::Links {
            keeps.links = is_kept;
        }
        if is_all || part == Part::Attributes {
            keeps.attributes = is_kept;
        }
        if part == Part::Attributes {
            keeps.must_attributes = is_kept;
        }
        if part == Part::Mark {
            keeps.mark = is_kept;
        }
    }
    Ok(())
}

/// Copies every operand; returns the status. @param io: the command's streams; @param o: what was asked for; @param operands: the operands; @param has_parents: whether the folders of a file's path are made too.
fn run(io: &mut Io, mut o: Options, mut operands: Operands, has_parents: bool) -> u8 {
    let target = match operands.target(io, "cp") {
        Ok(target) => target,
        Err(status) => return status,
    };
    let copies = o.make == Make::Copy;
    let follows = copies && (cfg!(windows) || o.follow != Follow::Never);
    let folder = match target {
        Target::Folder(folder) => folder,
        Target::Name(_) if has_parents => return io.misused("cp", "with --parents, the destination must be a directory"),
        Target::Name(mut name) => {
            let file = operands.files.swap_remove(0);
            if o.is_forced
                && o.backup.is_on()
                && file == name
                && !name.is_empty()
                && io.path(&name).metadata().is_ok_and(|meta| meta.is_file())
            {
                name = o.backup.name(io, &name);
                o.backup = Backup::default();
            }
            let (from, to) = (named(io, file, follows), named(io, name, copies));
            return u8::from(Copier::new(io, o, false).operand(&from, &to, false) == Came::Failed);
        }
    };
    let mut copier = Copier::new(io, o, operands.files.len() > 1);
    let mut is_done = true;
    for file in operands.files {
        if has_parents {
            let place = join(&folder, stripped(&file));
            is_done &= copier.with_parents(file, place);
            continue;
        }
        let name = match last_name(&file) {
            ".." => ".",
            name => name,
        };
        let (to, from) = (Name::new(copier.io, join(&folder, name)), named(copier.io, file, follows));
        is_done &= copier.operand(&from, &to, false) != Came::Failed;
    }
    u8::from(!is_done)
}
