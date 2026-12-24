//! `mv` after GNU coreutils 9.12: options, messages, questions and statuses. How a file gets to its place is in `copy.rs`. See `docs/file-tools.md`.

use crate::backup::Asked;
use crate::builtin_io::{join, last_name};
use crate::copy::operands::{Operands, Target, UPDATES};
use crate::copy::{Asks, Came, Copier, Follow, Keep, Keeps, Name, Options, Update, has_marks};
use crate::getopt::{Item, Spec, argmatch, scan};
use crate::rm::remove_moved;
use crate::tool::{Io, tool};

tool!(Mv, "mv", "move or rename files and folders", mv);

const MV: Spec = Spec {
    flags: "bfinuvTZ",
    valued: "tS",
    long: &[
        ("backup", false),
        ("context", false),
        ("debug", false),
        ("exchange", false),
        ("force", false),
        ("interactive", false),
        ("no-clobber", false),
        ("no-copy", false),
        ("no-target-directory", false),
        ("strip-trailing-slashes", false),
        ("suffix", true),
        ("target-directory", true),
        ("update", false),
        ("verbose", false),
        ("help", false),
        ("version", false),
    ],
    optional: &["backup", "update"],
};

const USAGE: &str = "Usage: mv [OPTION]... [-T] SOURCE DEST
  or:  mv [OPTION]... SOURCE... FOLDER
  or:  mv [OPTION]... -t FOLDER SOURCE...
Give SOURCE the name DEST, or move every SOURCE into FOLDER.

  -f, --force                     never ask
  -i, --interactive               ask before a file is replaced
  -n, --no-clobber                leave files that are there, like --update=none
      --update[=WHICH]            replace all, none, none-fail or older files; older without WHICH
  -u                              like --update=older
      --backup[=CONTROL]          keep what is replaced under another name
  -b                              like --backup
  -S, --suffix=SUFFIX             end the names of kept files with SUFFIX, not ~
      --exchange                  let SOURCE and DEST change places
      --no-copy                   fail where a new name is not enough, as on another file system
      --strip-trailing-slashes    take each SOURCE without a / at its end
  -t, --target-directory=FOLDER   move into FOLDER
  -T, --no-target-directory       DEST is a name, never a folder to move into
  -v, --verbose                   name each file
      --debug                     like -v, and tell how files are copied
  -Z, --context                   set the SELinux mark, where the system has any
      --help                      show this help
      --version                   show the version

The last of -f, -i and -n counts. CONTROL is none or off, numbered or t, simple or never, existing or nil (numbered if there are such copies); without one, $VERSION_CONTROL, else existing. $SIMPLE_BACKUP_SUFFIX stands for -S.
";

/// Runs `mv`; returns its status.
/// @param io: the command's streams. @param args: its arguments.
fn mv(io: &mut Io, args: &[&str]) -> u8 {
    let mut o = Options { moves: true, is_recursive: true, follow: Follow::Never, ..Options::default() };
    o.keeps = Keeps { mode: Keep::Yes, owner: true, times: true, links: true, attributes: true, ..Keeps::default() };
    let (mut operands, mut asked, mut leaves_all) = (Operands::default(), Asked::default(), false);
    for item in scan(args, &MV) {
        match item {
            Err(message) => return io.misused("mv", &message),
            Ok(Item::Short('Z', _) | Item::Long("context", _)) if has_marks() && io.leave_to_system() => return 0,
            Ok(Item::Short('f', _) | Item::Long("force", _)) => (o.asks, leaves_all) = (Asks::Never, false),
            Ok(Item::Short('i', _) | Item::Long("interactive", _)) => (o.asks, leaves_all) = (Asks::Always, false),
            Ok(Item::Short('n', _) | Item::Long("no-clobber", _)) => (o.asks, leaves_all) = (Asks::Never, true),
            Ok(Item::Short('u', _) | Item::Long("update", None)) => o.update = Update::Older,
            Ok(Item::Long("update", Some(which))) => match argmatch("--update", &which, &UPDATES) {
                Ok(update) => o.update = update,
                Err(message) => return io.misused("mv", &message),
            },
            Ok(Item::Short('b', _)) => asked.keep(None),
            Ok(Item::Long("backup", control)) => asked.keep(control),
            Ok(Item::Short('S', suffix) | Item::Long("suffix", suffix)) => asked.end_with(suffix),
            Ok(Item::Long("exchange", _)) => o.exchanges = true,
            Ok(Item::Long("no-copy", _)) => o.only_renames = true,
            Ok(Item::Long("strip-trailing-slashes", _)) => operands.is_stripped = true,
            Ok(Item::Short('t', folder) | Item::Long("target-directory", folder)) => {
                if let Err(message) = operands.go_into(folder) {
                    io.complain("mv", message);
                    return 1;
                }
            }
            Ok(Item::Short('T', _) | Item::Long("no-target-directory", _)) => operands.is_name = true,
            Ok(Item::Short('v', _) | Item::Long("verbose", _)) => o.is_verbose = true,
            Ok(Item::Long("debug", _)) => (o.is_verbose, o.is_debug) = (true, true),
            Ok(Item::Long("help", _)) => return io.say(USAGE),
            Ok(Item::Long("version", _)) => return io.say(concat!("mv (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Ok(Item::Operand(file)) => operands.files.push(file),
            Ok(Item::Short(..) | Item::Long(..)) => {}
        }
    }
    let target = match operands.target(io, "mv") {
        Ok(target) => target,
        Err(status) => return status,
    };
    if leaves_all {
        o.update = Update::None;
    }
    if asked.is_wanted() && (o.exchanges || matches!(o.update, Update::None | Update::NoneOrFail)) {
        return io.misused("mv", "cannot combine --backup with --exchange, -n, or --update=none-fail");
    }
    o.backup = match asked.settle(io) {
        Ok(backup) => backup,
        Err(message) => return io.misused("mv", &message),
    };
    let is_verbose = o.is_verbose;
    let found = match &target {
        Target::Folder(folder) if operands.files.len() > 1 => Some(Name::of_folder(io, folder)),
        _ => None,
    };
    let mut copier = Copier::new(io, o, operands.files.len() > 1);
    let mut is_done = true;
    for file in operands.files {
        let to = match (&target, &found) {
            (Target::Folder(folder), Some(found)) => Name::within(join(folder, last_name(&file)), found, last_name(&file)),
            (Target::Folder(folder), None) => Name::new(copier.io, join(folder, last_name(&file))),
            (Target::Name(name), _) => Name::new(copier.io, name.clone()),
        };
        let from = Name::new(copier.io, file);
        is_done &= match copier.operand(&from, &to, false) {
            Came::Settled => true,
            Came::Copied => remove_moved(copier.io, "mv", from.shown(), is_verbose),
            Came::Failed => false,
        };
    }
    u8::from(!is_done)
}
