//! What `cp` and `mv` have in common, after GNU coreutils 9.12: the way of one file, or of a folder with all it holds, to its new place; what is there already, and what the copy keeps. See `docs/file-tools.md`.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use brush_core::openfiles::OpenFile;
use brush_core::rawbytes::os_text;
use brush_core::stack;

use crate::backup::{self, Backup};
use crate::builtin_io::{
    hard_link, is_link_loop, is_separator, last_name, link_text, make_over, remove, remove_folder, same_name, symbolic_link, system_file,
};
use crate::ls::{Quoted, filemode, quoteaf, quotef};
use crate::rm::asks;
use crate::stop::Watched;
use crate::tool::Io;

mod data;
mod file;
pub(crate) mod operands;
mod parents;

use data::{Data, Fault, Job};
use file::{At, Id, Kind, Meta};

/// Which links are copied as what they lead to.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Follow {
    Never,
    /// Those on the command line.
    Operands,
    #[default]
    Always,
}

/// What becomes of a file that is there already.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Update {
    /// It is replaced.
    #[default]
    All,
    /// It stays.
    None,
    /// It stays, and that is an error.
    NoneOrFail,
    /// It is replaced if it is older.
    Older,
}

impl Update {
    /// Whether what is there stays in any case.
    fn passes_over(self) -> bool {
        matches!(self, Self::None | Self::NoneOrFail)
    }
}

/// When somebody is asked before a file is replaced.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Asks {
    /// By `mv`, where it may not be written to and there is a terminal.
    #[default]
    Protected,
    Always,
    Never,
}

/// What is made at the new place.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Make {
    #[default]
    Copy,
    HardLink,
    SymbolicLink,
}

/// Whether something is kept, where that can be left open too.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Keep {
    #[default]
    Unsaid,
    No,
    Yes,
}

/// Whether a copy shares what is in the file, as some file systems can.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Share {
    Never,
    #[default]
    Auto,
    Always,
}

/// Whether a copy has holes, which take no room on the disk.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Sparse {
    Never,
    /// Where the file has them.
    #[default]
    Auto,
    /// Wherever there is nothing but zeros.
    Always,
}

/// What a copy keeps of the file.
#[derive(Clone, Copy, Default)]
pub(crate) struct Keeps {
    pub(crate) mode: Keep,
    pub(crate) owner: bool,
    pub(crate) times: bool,
    /// That two names are one file.
    pub(crate) links: bool,
    pub(crate) attributes: bool,
    /// Whether an attribute that cannot be kept is an error.
    pub(crate) must_attributes: bool,
    /// Whether the mark for SELinux is kept, and it is an error where it cannot be.
    pub(crate) mark: bool,
    /// Whether nothing is said of an attribute that cannot be kept.
    pub(crate) is_quiet: bool,
    /// Whether it is an error where the others cannot be kept.
    pub(crate) must: bool,
}

/// What was asked for.
#[derive(Default)]
pub(crate) struct Options {
    pub(crate) moves: bool,
    pub(crate) exchanges: bool,
    /// Whether a file only moves where it can by getting another name.
    pub(crate) only_renames: bool,
    pub(crate) is_recursive: bool,
    /// Whether what is no file is copied by what can be read from it.
    pub(crate) reads_all: bool,
    pub(crate) follow: Follow,
    pub(crate) make: Make,
    pub(crate) is_forced: bool,
    pub(crate) removes_first: bool,
    pub(crate) asks: Asks,
    pub(crate) update: Update,
    pub(crate) keeps: Keeps,
    pub(crate) backup: Backup,
    pub(crate) is_verbose: bool,
    pub(crate) is_debug: bool,
    pub(crate) is_one_system: bool,
    pub(crate) only_attributes: bool,
    pub(crate) share: Share,
    pub(crate) sparse: Sparse,
    /// Whether a link to a folder is gone into where a folder is copied to its place.
    pub(crate) enters_links: bool,
}

/// A file: how it is shown, and where it is.
#[derive(Clone)]
pub(crate) struct Name {
    shown: String,
    path: PathBuf,
}

impl Name {
    /// @param io: the command's streams, for the shell's folder. @param shown: the name as it was given.
    pub(crate) fn new(io: &Io, shown: String) -> Self {
        let path = io.path(&shown);
        Self { shown, path }
    }

    /// One that is followed where it is a link, such as `/dev/stdin`. @param io: the command's streams, for the shell's folder; @param shown: the name as it was given.
    pub(crate) fn followed(io: &Io, shown: String) -> Self {
        let path = io.followed(&shown);
        Self { shown, path }
    }

    /// The folder a file goes to, wherever a link leads that is itself moved into it. @param io: the command's streams, for the shell's folder; @param shown: the name as it was given.
    pub(crate) fn of_folder(io: &Io, shown: &str) -> PathBuf {
        let path = io.path(shown);
        path.canonicalize().map_or(path, brush_core::sys::fs::shell_path)
    }

    /// A name in such a folder. @param shown: how it is shown; @param folder: the folder; @param name: the name there.
    pub(crate) fn within(shown: String, folder: &Path, name: &str) -> Self {
        Self { shown, path: folder.join(brush_core::rawbytes::to_os(name)) }
    }

    /// A name in this folder. @param name: the name.
    fn child(&self, name: &OsStr) -> Self {
        let mut shown = String::with_capacity(self.shown.len() + 1 + name.len());
        shown.push_str(&self.shown);
        if !shown.ends_with(is_separator) {
            shown.push('/');
        }
        shown.push_str(&os_text(name));
        Self { shown, path: self.path.join(name) }
    }

    /// How it is shown.
    pub(crate) fn shown(&self) -> &str {
        &self.shown
    }

    /// How a message shows it: worked out only where one is written.
    pub(crate) fn quoted(&self) -> Quoted<'_> {
        Quoted(&self.shown)
    }

    /// Whether it ends in a `/`, and so can only be a folder.
    fn is_named_folder(&self) -> bool {
        self.shown.ends_with(is_separator)
    }
}

/// What came of a file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Came {
    /// There is nothing left to do: it was moved by getting another name, or left out.
    Settled,
    /// It was copied; if it is to be moved, the old one has still to go.
    Copied,
    Failed,
}

impl From<bool> for Came {
    /// @param is_done: whether it was copied.
    fn from(is_done: bool) -> Self {
        if is_done { Self::Copied } else { Self::Failed }
    }
}

/// The folders above a file that is being copied, from the innermost.
struct Above<'a> {
    id: Id,
    outer: Option<&'a Self>,
}

/// Where in the work a file comes up.
#[derive(Clone, Copy)]
struct Turn<'a> {
    /// The folder it is in; none for an operand.
    above: Option<&'a Above<'a>>,
    /// Whether the folder it goes to was made just now, and so holds nothing yet.
    is_new: bool,
}

impl Turn<'_> {
    /// Whether it is an operand.
    fn is_operand(self) -> bool {
        self.above.is_none()
    }
}

/// One file on its way.
struct Case<'a> {
    from: &'a Name,
    to: &'a Name,
    turn: Turn<'a>,
    meta: Meta,
    /// What is at the new place, where something is and stays.
    old: Option<Meta>,
    /// Whether nothing is there, or nothing any more.
    is_new: bool,
    /// The name under which what was there is kept.
    kept: Option<Name>,
}

/// A file did not get to its new place, and what was moved aside for it goes back. Why was said.
struct Undone;

/// Whether a file is also what is to be replaced.
enum Clash {
    None,
    /// It is, and nothing is lost where nothing is done.
    Harmless,
    /// It is, and would be lost.
    Same,
}

/// An open file, or a stream of the shell's.
enum End {
    File(File),
    Stream(OpenFile),
}

/// Files by their numbers, and the names each was seen by.
#[derive(Default)]
struct Seen(HashMap<Id, Vec<PathBuf>>);

impl Seen {
    /// @param id: a file's number. @param path: its name.
    fn add(&mut self, id: Id, path: &Path) {
        self.0.entry(id).or_default().push(path.to_path_buf());
    }

    /// @param id: a file's number. @param path: its name.
    fn holds(&self, id: Id, path: &Path) -> bool {
        self.0.get(&id).is_some_and(|names| names.iter().any(|name| same_name(name, path)))
    }
}

/// One run of `cp` or `mv`.
pub(crate) struct Copier<'a, 'b> {
    pub(crate) io: &'a mut Io<'b>,
    pub(crate) o: Options,
    /// Whether there is more than one operand, which may get in each other's way.
    has_several: bool,
    sources: Seen,
    made: Seen,
    /// Where files went that may come up again by another name.
    went: HashMap<Id, Name>,
    /// The operand and its new place, as they are shown.
    top: (String, String),
    /// Whether a folder was made for this operand.
    has_folder: bool,
    /// Whether a folder came upon itself, which is told of once.
    is_inside_itself: bool,
    umask: Option<u32>,
    data: Data,
}

impl<'a, 'b> Copier<'a, 'b> {
    /// @param io: the command's streams. @param o: what was asked for. @param has_several: whether there is more than one operand.
    pub(crate) fn new(io: &'a mut Io<'b>, o: Options, has_several: bool) -> Self {
        Self {
            io,
            o,
            has_several,
            sources: Seen::default(),
            made: Seen::default(),
            went: HashMap::new(),
            top: Default::default(),
            has_folder: false,
            is_inside_itself: false,
            umask: None,
            data: Data::default(),
        }
    }

    /// The command's name.
    pub(crate) fn tool(&self) -> &'static str {
        if self.o.moves { "mv" } else { "cp" }
    }

    /// Says what is wrong; gives that this did not work. @param message: what is wrong; @param e: the error, if the system gave one.
    pub(crate) fn fail(&mut self, message: &str, e: Option<&io::Error>) -> bool {
        let tool = self.tool();
        match e {
            Some(e) => self.io.complain_io(tool, message, e),
            None => self.io.complain(tool, message),
        }
        false
    }

    /// Says what is wrong, and gives that the file did not get to its place. @param message: what is wrong; @param e: the error, if the system gave one.
    fn undo<T>(&mut self, message: &str, e: Option<&io::Error>) -> Result<T, Undone> {
        self.fail(message, e);
        Err(Undone)
    }

    /// Writes a line of what is done, if that was asked for. @param line: the line.
    fn tell(&mut self, line: &str) {
        if self.o.is_verbose {
            let _ = writeln!(self.io.out, "{line}");
        }
    }

    /// Writes from where to where, if that was asked for. @param what: a word before it; @param case: the file.
    fn tell_way(&mut self, what: &str, case: &Case<'_>) {
        if self.o.is_verbose {
            let kept = case.kept.as_ref().map_or_else(String::new, |kept| format!(" (backup: {})", kept.quoted()));
            self.tell(&format!("{what}{} -> {}{kept}", case.from.quoted(), case.to.quoted()));
        }
    }

    /// The bits that new files do not get.
    fn umask(&mut self) -> u32 {
        *self.umask.get_or_insert_with(file::umask)
    }

    /// Copies or moves an operand. @param from: the operand; @param to: its new place; @param is_new: whether nothing can be there, for its folder was made just now.
    pub(crate) fn operand(&mut self, from: &Name, to: &Name, is_new: bool) -> Came {
        self.top = (from.quoted().to_string(), to.quoted().to_string());
        (self.has_folder, self.is_inside_itself) = (false, false);
        self.one(from, to, Turn { above: None, is_new })
    }

    /// Whether links are copied as what they lead to. @param turn: where in the work the link comes up.
    fn follows(&self, turn: Turn<'_>) -> bool {
        self.o.follow == Follow::Always || (turn.is_operand() && self.o.follow == Follow::Operands)
    }

    /// Whether an operand may stand for a stream of the shell's (`/dev/stdin`). @param turn: where in the work it comes up.
    fn has_streams(&self, turn: Turn<'_>) -> bool {
        turn.is_operand() && self.o.make == Make::Copy && !self.o.moves && (cfg!(windows) || self.follows(turn))
    }

    /// The stream that is copied, if the operand stands for one that is no file. @param name: the operand; @param turn: where in the work it comes up.
    fn source(&self, name: &Name, turn: Turn<'_>) -> Option<OpenFile> {
        if self.has_streams(turn) { self.io.input_file(&name.shown) } else { None }
    }

    /// The stream that is copied to, if the operand stands for one. @param name: the operand; @param turn: where in the work it comes up.
    fn sink(&self, name: &Name, turn: Turn<'_>) -> Option<OpenFile> {
        if self.has_streams(turn) { self.io.shell_file(&name.shown) } else { None }
    }

    /// What a file is. @param name: the file; @param stream: the stream it stands for, if it does; @param follows: whether a link stands for what it leads to.
    fn look(name: &Name, stream: Option<OpenFile>, follows: bool) -> io::Result<Meta> {
        match stream {
            Some(stream) => system_file(stream).map_or_else(|| Ok(Meta::of_stream()), |file| file::look_at(&file)),
            None if name.shown.is_empty() => Err(io::ErrorKind::NotFound.into()),
            None => file::look(&name.path, follows),
        }
    }

    /// Copies or moves one file, or a folder with all it holds. @param from: the file; @param to: its new place; @param turn: where in the work it comes up.
    fn one(&mut self, from: &Name, to: &Name, turn: Turn<'_>) -> Came {
        let renames = self.o.moves && turn.is_operand();
        let mut hindrance = None;
        if renames && !self.o.exchanges {
            match self.rename(from, to, file::rename_new) {
                Ok(()) => return self.renamed(from, to, None),
                Err(e) if is_there(&e) && self.o.update.passes_over() => return self.pass_over(to),
                Err(e) => hindrance = Some(e),
            }
        }
        let mut case = match self.case(from, to, turn) {
            Ok(case) => case,
            Err(came) => return came,
        };
        if let Err(came) = self.take_place(&mut case) {
            return came;
        }
        if !self.o.moves && !case.meta.is_folder() {
            self.tell_way("", &case);
        }
        let earlier = self.earlier(&case);
        let is_first = earlier.is_none();
        let done = match earlier.map_or(Ok(None), |earlier| self.again(&case, &earlier)) {
            Ok(Some(came)) => return came,
            Ok(None) if renames => {
                if let Some(came) = self.replace(&mut case, hindrance) {
                    return came;
                }
                self.make(&mut case)
            }
            Ok(None) => {
                if self.o.moves && !case.meta.is_folder() {
                    self.tell_way("copied ", &case);
                }
                self.make(&mut case)
            }
            Err(undone) => Err(undone),
        };
        if done.is_ok() && turn.is_operand() && self.has_several {
            self.remember(to);
        }
        done.unwrap_or_else(|Undone| {
            if is_first {
                self.went.remove(&case.meta.id);
            }
            if let Some(kept) = &case.kept {
                self.put_back(kept, to);
            }
            Came::Failed
        })
    }

    /// Looks at a file and at its new place; or gives what came of it already. @param from: the file; @param to: its new place; @param turn: where in the work it comes up.
    fn case<'c>(&mut self, from: &'c Name, to: &'c Name, turn: Turn<'c>) -> Result<Case<'c>, Came> {
        let shown = from.quoted();
        let meta = match Self::look(from, self.source(from, turn), self.follows(turn)) {
            Ok(meta) => meta,
            Err(e) => return Err(self.fail(&format!("cannot stat {shown}"), Some(&e)).into()),
        };
        if meta.is_folder() && !self.o.is_recursive {
            return Err(self.fail(&format!("-r not specified; omitting directory {shown}"), None).into());
        }
        if turn.is_operand() && self.has_several && !self.o.moves {
            if !meta.is_folder() && !self.o.backup.is_on() && self.sources.holds(meta.id, &from.path) {
                self.fail(&format!("warning: source file {shown} specified more than once"), None);
                return Err(Came::Settled);
            }
            self.sources.add(meta.id, &from.path);
        }
        let mut case = Case { from, to, turn, meta, old: None, is_new: turn.is_new, kept: None };
        if case.is_new {
            return Ok(case);
        }
        let is_itself = self.is_replaced_itself(&case.meta);
        match Self::look(to, if is_itself { None } else { self.sink(to, turn) }, !is_itself) {
            Ok(there) => case.old = Some(there),
            Err(e) if e.kind() == io::ErrorKind::NotFound => case.is_new = true,
            Err(e) if is_link_loop(&e) && !is_itself && self.o.is_forced => {}
            Err(e) => return Err(self.fail(&format!("cannot stat {}", to.quoted()), Some(&e)).into()),
        }
        Ok(case)
    }

    /// Whether a link at the new place is itself what gets replaced, and not what it leads to. @param meta: what is to go there.
    fn is_replaced_itself(&self, meta: &Meta) -> bool {
        let is_put = match meta.kind {
            Kind::File => false,
            Kind::Folder => !self.o.enters_links || !self.o.reads_all,
            Kind::Link => true,
            Kind::Special => !self.o.reads_all,
        };
        is_put || self.o.moves || self.o.make != Make::Copy || self.o.backup.is_on() || self.o.removes_first
    }

    /// Makes sure that a file may go to its new place, and that nothing is in the way there; or gives what came of it already. @param case: the file.
    fn take_place(&mut self, case: &mut Case<'_>) -> Result<(), Came> {
        if let Some(old) = case.old.take() {
            self.may_replace(case, &old)?;
            if !self.make_way(case, &old)? {
                case.old = Some(old);
            }
        }
        let is_checked = case.turn.is_operand() && self.has_several && !self.o.moves && !self.o.backup.is_on();
        if is_checked && file::look(&case.to.path, false).is_ok_and(|to| to.is_link() && self.made.holds(to.id, &case.to.path)) {
            let (from, to) = (case.from.quoted(), case.to.quoted());
            return Err(self.fail(&format!("will not copy {from} through just-created symlink {to}"), None).into());
        }
        Ok(())
    }

    /// Whether what is there may be replaced; else gives what came of it. @param case: the file that is to go there; @param old: what is there.
    fn may_replace(&mut self, case: &Case<'_>, old: &Meta) -> Result<(), Came> {
        let (from, to) = (case.from.quoted(), case.to.quoted());
        if !self.o.update.passes_over() {
            match self.clash(case, old) {
                Clash::None => {}
                Clash::Harmless => return Err(Came::Settled),
                Clash::Same => return Err(self.fail(&format!("{from} and {to} are the same file"), None).into()),
            }
        }
        let is_folder = case.meta.is_folder();
        if self.o.update == Update::Older && !is_folder {
            let is_exact = !self.o.keeps.times || (self.o.moves && case.meta.id.0 == old.id.0);
            if !is_older(old.modified, case.meta.modified, is_exact) {
                return Err(self.is_new_enough(case));
            }
        }
        let is_asked = match self.o.asks {
            Asks::Never => false,
            Asks::Always => true,
            Asks::Protected => self.o.moves && self.io.in_is_tty && !file::is_writable(&case.to.path, old),
        };
        if (self.o.moves || !is_folder) && (self.o.update.passes_over() || (is_asked && !self.is_allowed(case, old))) {
            return Err(self.pass_over(case.to));
        }
        if is_folder != old.is_folder() && !self.o.backup.is_on() && !self.o.exchanges {
            let message = if is_folder {
                format!("cannot overwrite non-directory {to} with directory {from}")
            } else {
                format!("cannot overwrite directory {to} with non-directory {from}")
            };
            return Err(self.fail(&message, None).into());
        }
        let is_checked = case.turn.is_operand() && !old.is_folder() && self.o.backup.kind != backup::Kind::Numbered && !self.o.exchanges;
        if is_checked && self.made.holds(old.id, &case.to.path) {
            return Err(self.fail(&format!("will not overwrite just-created {to} with {from}"), None).into());
        }
        Ok(())
    }

    /// Leaves a file out that is not older than the one to go there; if it is another name of a file that was copied, it becomes that again. @param case: the file that is to go there.
    fn is_new_enough(&mut self, case: &Case<'_>) -> Came {
        let earlier = self.went.entry(case.meta.id).or_insert_with(|| case.to.clone()).clone();
        if !same_name(&earlier.path, &case.to.path) && self.link_again(case, &earlier).is_err() {
            return Came::Failed;
        }
        if self.o.is_debug {
            self.tell(&format!("skipped {}", case.to.quoted()));
        }
        Came::Settled
    }

    /// Leaves out a file where something is that is to stay; that is an error unless it was asked for. @param to: its new place.
    fn pass_over(&mut self, to: &Name) -> Came {
        let shown = to.quoted();
        if self.o.update == Update::NoneOrFail {
            self.fail(&format!("not replacing {shown}"), None);
        } else if self.o.is_debug {
            self.tell(&format!("skipped {shown}"));
        }
        if self.o.update == Update::None { Came::Settled } else { Came::Failed }
    }

    /// Asks whether a file may be replaced. @param case: the file that is to go there; @param old: what is there.
    fn is_allowed(&mut self, case: &Case<'_>, old: &Meta) -> bool {
        let (tool, to) = (self.tool(), case.to.quoted());
        let question = if file::is_writable(&case.to.path, old) {
            format!("{tool}: overwrite {to}? ")
        } else {
            let (mode, letters) = (old.rights(), filemode(old.mode));
            if self.o.moves || self.o.removes_first || self.o.is_forced {
                format!("{tool}: replace {to}, overriding mode {mode:04o} ({})? ", &letters[1..])
            } else {
                format!("{tool}: unwritable {to} (mode {mode:04o}, {}); try anyway? ", &letters[1..])
            }
        };
        asks(self.io, &question)
    }

    /// Whether a file and what it is to replace are one. @param case: the file; @param old: what is at its new place.
    fn clash(&self, case: &Case<'_>, old: &Meta) -> Clash {
        let (from, to) = (&case.from.path, &case.to.path);
        let (nofollow, moves, links) = (self.o.follow == Follow::Never, self.o.moves, self.o.make == Make::HardLink);
        let is_one = case.meta.id == old.id;
        // @param is_fine: whether nothing would be lost.
        let or_same = |is_fine: bool| if is_fine { Clash::None } else { Clash::Same };
        if is_one && links {
            return Clash::Harmless;
        }
        if nofollow && case.meta.is_link() && old.is_link() {
            return match () {
                () if same_name(from, to) => Clash::Same,
                () if !is_one || self.o.backup.is_on() => Clash::None,
                () if moves => Clash::Same,
                () => Clash::Harmless,
            };
        }
        if !is_one && !(nofollow && (case.meta.is_link() || old.is_link())) && !(nofollow && self.o.backup.is_on()) {
            return Clash::None;
        }
        let (Ok(source), Ok(target)) = (file::look(from, false), file::look(to, false)) else { return Clash::None };
        let is_one = source.id == target.id;
        if !nofollow && source.is_link() && target.is_link() && self.o.removes_first {
            return Clash::None;
        }
        if self.o.backup.is_on() {
            return or_same(if is_one { !same_name(from, to) } else { moves || nofollow || !source.is_link() || target.is_link() });
        }
        if moves || self.o.removes_first {
            if target.is_link() {
                return Clash::None;
            }
            if is_one && target.links > 1 && !same_name(from, to) {
                return or_same(!moves);
            }
        }
        if !source.is_link() && !target.is_link() && !is_one {
            return Clash::None;
        }
        if moves
            && source.is_link()
            && target.links > 1
            && let Ok(end) = from.canonicalize()
        {
            return or_same(!same_name(&end, to));
        }
        if self.o.make == Make::SymbolicLink && target.is_link() {
            return Clash::None;
        }
        let ends = (file::look(from, true), file::look(to, true));
        match ends {
            (Ok(source), Ok(target)) if source.id == target.id => match () {
                () if !links => Clash::Same,
                () if file::look(to, false).is_ok_and(|to| to.is_link()) => Clash::None,
                () => Clash::Harmless,
            },
            _ => or_same(nofollow),
        }
    }

    /// Moves what is there aside, or removes it, where that is to be done first; gives whether it did. @param case: the file that is to go there; @param old: what is there.
    fn make_way(&mut self, case: &mut Case<'_>, old: &Meta) -> Result<bool, Came> {
        let to = case.to.quoted();
        let name = last_name(&case.from.shown);
        if self.o.backup.is_on() && !matches!(name, "." | "..") && (self.o.moves || !old.is_folder()) {
            let simple = self.o.backup.simple(&case.to.shown);
            let is_kept_one = self.o.backup.kind != backup::Kind::Numbered
                && last_name(&simple) == name
                && file::look(&self.io.path(&simple), true).is_ok_and(|kept| kept.id == case.meta.id);
            if is_kept_one {
                let (from, done) = (case.from.quoted(), if self.o.moves { "moved" } else { "copied" });
                return Err(self.fail(&format!("backing up {to} might destroy source;  {from} not {done}"), None).into());
            }
            let kept = Name::new(self.io, self.o.backup.name(self.io, &case.to.shown));
            match file::rename_over(&case.to.path, &kept.path) {
                Ok(()) => case.kept = Some(kept),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(self.fail(&format!("cannot backup {to}"), Some(&e)).into()),
            }
            case.is_new = true;
            return Ok(true);
        }
        let is_no_file = self.o.follow == Follow::Never && case.meta.kind != Kind::File;
        let is_replaced = !self.o.only_attributes && ((self.o.keeps.links && old.links > 1) || is_no_file);
        if old.is_folder() || self.o.moves || !(self.o.removes_first || is_replaced) {
            return Ok(false);
        }
        match remove(&case.to.path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(self.fail(&format!("cannot remove {to}"), Some(&e)).into()),
            _ => self.tell(&format!("removed {to}")),
        }
        case.is_new = true;
        Ok(true)
    }

    /// Where a file went before by another name, if it did and that is to be kept; else notes where it goes now. @param case: the file.
    fn earlier(&mut self, case: &Case<'_>) -> Option<Name> {
        let (id, is_operand) = (case.meta.id, case.turn.is_operand());
        let is_noted = match () {
            () if self.o.exchanges => return None,
            () if case.meta.is_folder() => is_operand,
            () if self.o.moves && case.meta.links == 1 => false,
            () => {
                let may_come_again =
                    case.meta.links > 1 || self.o.follow == Follow::Always || (is_operand && self.o.follow == Follow::Operands);
                if !self.o.keeps.links || self.o.make == Make::HardLink || !may_come_again {
                    return None;
                }
                true
            }
        };
        if let Some(earlier) = self.went.get(&id) {
            return Some(earlier.clone());
        }
        if is_noted {
            self.went.insert(id, case.to.clone());
        }
        None
    }

    /// Does what is to be done with a file that was copied before; nothing if it is to be copied once more. @param case: the file; @param earlier: where it went.
    fn again(&mut self, case: &Case<'_>, earlier: &Name) -> Result<Option<Came>, Undone> {
        if !case.meta.is_folder() {
            return self.link_again(case, earlier).map(Some);
        }
        let (from, to) = self.top.clone();
        if same_name(&case.from.path, &earlier.path) {
            if !std::mem::replace(&mut self.is_inside_itself, true) {
                self.fail(&format!("cannot copy a directory, {from}, into itself, {to}"), None);
            }
            return Err(Undone);
        }
        if same_name(&case.to.path, &earlier.path) {
            self.fail(&format!("warning: source directory {from} specified more than once"), None);
            return Ok(Some(Came::Settled));
        }
        if self.follows(case.turn) {
            return Ok(None);
        }
        let (to, earlier) = (case.to.quoted(), earlier.quoted());
        self.undo(&format!("will not create hard link {to} to directory {earlier}"), None)
    }

    /// Makes a file a further name of what it was copied to before. @param case: the file; @param earlier: where it went.
    fn link_again(&mut self, case: &Case<'_>, earlier: &Name) -> Result<Came, Undone> {
        let to = case.to.quoted();
        match put(&case.to.path, true, |path| hard_link(&earlier.path, path)) {
            Ok(is_replaced) => {
                if is_replaced {
                    self.tell(&format!("removed {to}"));
                }
                Ok(Came::Copied)
            }
            Err(e) => self.undo(&format!("cannot create hard link {to} to {}", earlier.quoted()), Some(&e)),
        }
    }

    /// Gives a file another name. @param from: the file; @param to: the new name; @param how: does it.
    fn rename(&self, from: &Name, to: &Name, how: fn(&Path, &Path) -> io::Result<()>) -> io::Result<()> {
        if from.shown.is_empty() || to.shown.is_empty() { Err(io::ErrorKind::NotFound.into()) } else { how(&from.path, &to.path) }
    }

    /// Moves a file to where something is, or was: by its name. Gives nothing if it must be copied, for it goes to another file system. @param case: the file; @param hindrance: why that could not be done at once.
    /// Where that fails, what was moved aside for it stays aside, as GNU's `mv` leaves it.
    fn replace(&mut self, case: &mut Case<'_>, hindrance: Option<io::Error>) -> Option<Came> {
        let how = if self.o.exchanges { file::exchange } else { file::rename_over };
        let e = match hindrance.filter(|e| case.is_new && case.kept.is_none() && !is_there(e)) {
            Some(e) => e,
            None => match self.rename(case.from, case.to, how) {
                Ok(()) => return Some(self.renamed(case.from, case.to, case.kept.as_ref())),
                Err(e) => e,
            },
        };
        let (from, to) = (case.from.quoted(), case.to.quoted());
        if self.o.exchanges && !is_into_itself(&e) {
            return Some(self.stays(case, &format!("cannot exchange {from} and {to}"), &e));
        }
        if is_into_itself(&e) {
            let (from, to) = self.top.clone();
            return Some(self.fail(&format!("cannot move {from} to a subdirectory of itself, {to}"), None).into());
        }
        if e.kind() != io::ErrorKind::CrossesDevices || self.o.only_renames {
            let message = if is_about_target(&e) { format!("cannot overwrite {to}") } else { format!("cannot move {from} to {to}") };
            return Some(self.stays(case, &message, &e));
        }
        let removed = if case.meta.is_folder() { remove_folder(&case.to.path) } else { remove(&case.to.path) };
        if let Err(e) = removed
            && e.kind() != io::ErrorKind::NotFound
        {
            return Some(self.stays(case, &format!("inter-device move failed: {from} to {to}; unable to remove target"), &e));
        }
        if !case.meta.is_folder() {
            self.tell_way("copied ", case);
        }
        (case.old, case.is_new) = (None, true);
        None
    }

    /// Says why a file could not be moved. Its other names are not linked to a new place then. @param case: the file; @param message: what is wrong; @param e: the error.
    fn stays(&mut self, case: &Case<'_>, message: &str, e: &io::Error) -> Came {
        self.went.remove(&case.meta.id);
        self.fail(message, Some(e)).into()
    }

    /// Says that a file has another name now. @param from: the old one; @param to: the new one; @param kept: the name what was there is kept under.
    fn renamed(&mut self, from: &Name, to: &Name, kept: Option<&Name>) -> Came {
        if self.o.is_verbose {
            let kept = kept.map_or_else(String::new, |kept| format!(" (backup: {})", kept.quoted()));
            let (what, way) = if self.o.exchanges { ("exchanged", "<->") } else { ("renamed", "->") };
            self.tell(&format!("{what} {} {way} {}{kept}", from.quoted(), to.quoted()));
        }
        if self.has_several {
            self.remember(to);
        }
        Came::Settled
    }

    /// Notes what an operand became, which the next is not to replace. @param to: its new place.
    fn remember(&mut self, to: &Name) {
        if let Ok(meta) = file::look(&to.path, false) {
            self.made.add(meta.id, &to.path);
        }
    }

    /// Gives what was moved aside its name again. @param kept: the name it is kept under; @param to: its name.
    fn put_back(&mut self, kept: &Name, to: &Name) {
        let shown = to.quoted();
        match file::rename_over(&kept.path, &to.path) {
            Ok(()) => self.tell(&format!("{} -> {shown} (unbackup)", kept.quoted())),
            Err(e) => drop(self.fail(&format!("cannot un-backup {shown}"), Some(&e))),
        }
    }

    /// Makes the copy. @param case: the file.
    fn make(&mut self, case: &mut Case<'_>) -> Result<Came, Undone> {
        let (from, to) = (case.from.quoted(), case.to.quoted());
        let place = &case.to.path;
        let mut made = 0;
        match (self.o.make, case.meta.kind) {
            (_, Kind::Folder) => return self.folder(case),
            (Make::SymbolicLink, _) => {
                let is_here = Path::new(&case.from.shown).has_root() || is_in(place, &self.io.path("."));
                if !is_here {
                    let to = quotef(&case.to.shown);
                    return self.undo(&format!("{to}: can make relative symbolic links only in current directory"), None);
                }
                if let Err(e) = put(place, self.o.is_forced, |path| symbolic_link(&case.from.shown, path)) {
                    return self.undo(&format!("cannot create symbolic link {to} to {from}"), Some(&e));
                }
            }
            (Make::HardLink, _) => {
                let source = &case.from.path;
                let source = if self.follows(case.turn) { source.canonicalize() } else { Ok(source.clone()) };
                let replaces = self.o.is_forced || self.o.asks == Asks::Always;
                return match source.and_then(|source| put(place, replaces, |path| hard_link(&source, path))) {
                    Ok(_) => Ok(Came::Copied),
                    Err(e) => self.undo(&format!("cannot create hard link {to} to {from}"), Some(&e)),
                };
            }
            (Make::Copy, Kind::Link) => {
                let text = match link_text(&case.from.path) {
                    Ok(text) => text,
                    Err(e) => return self.undo(&format!("cannot read symbolic link {from}"), Some(&e)),
                };
                let done = put(place, self.o.is_forced, |path| symbolic_link(&text, path));
                // @param e: why the link could not be made.
                let is_same =
                    |e: &io::Error| self.o.update == Update::Older && is_there(e) && link_text(place).is_ok_and(|there| there == text);
                if let Err(e) = done
                    && !is_same(&e)
                {
                    return self.undo(&format!("cannot create symbolic link {to}"), Some(&e));
                }
            }
            (Make::Copy, Kind::Special) if !self.o.reads_all => {
                made = case.meta.rights() & !self.held_back(&case.meta);
                if let Err(e) = file::make_special(place, &case.meta, made) {
                    let what = if case.meta.is_fifo() { "fifo" } else { "special file" };
                    return self.undo(&format!("cannot create {what} {to}"), Some(&e));
                }
            }
            (Make::Copy, _) => return self.content(case),
        }
        case.is_new = true;
        let now = match file::look(place, false) {
            Ok(now) => now,
            Err(e) => return Ok(self.fail(&format!("cannot stat {to}"), Some(&e)).into()),
        };
        Ok(self.dress(case, At::Named(&case.from.path), At::Named(place), &now, made).into())
    }

    /// The bits of a mode that a copy does not have until it is whole and its owner's. @param meta: the file.
    fn held_back(&self, meta: &Meta) -> u32 {
        match () {
            () if self.o.keeps.owner => 0o077,
            () if meta.is_folder() => 0o022,
            () => 0,
        }
    }

    /// Copies a folder with all it holds. @param case: the folder.
    fn folder(&mut self, case: &mut Case<'_>) -> Result<Came, Undone> {
        let to = case.to.quoted();
        let mut outer = case.turn.above;
        while let Some(above) = outer {
            if above.id == case.meta.id {
                return self.undo(&format!("cannot copy cyclic symbolic link {}", case.from.quoted()), None);
            }
            outer = above.outer;
        }
        let made = case.meta.rights() & 0o1777 & !self.held_back(&case.meta);
        let now = match case.old.take().filter(Meta::is_folder) {
            Some(old) => old,
            None => {
                case.is_new = true;
                let now = match file::make_folder(&case.to.path, made) {
                    Ok(now) => now,
                    Err(e) => return self.undo(&format!("cannot create directory {to}"), Some(&e)),
                };
                if now.rights() & 0o700 != 0o700
                    && let Err(e) = At::Named(&case.to.path).set_mode(now.rights() | 0o700)
                {
                    return self.undo(&format!("setting permissions for {to}"), Some(&e));
                }
                if !self.has_folder {
                    self.went.entry(now.id).or_insert_with(|| case.to.clone());
                    self.has_folder = true;
                }
                if self.o.moves {
                    self.tell(&format!("created directory {to}"));
                } else {
                    self.tell_way("", case);
                }
                now
            }
        };
        let is_elsewhere = self.o.is_one_system && case.turn.above.is_some_and(|above| above.id.0 != case.meta.id.0);
        let is_whole = is_elsewhere || self.entries(case);
        let is_dressed = self.dress(case, At::Named(&case.from.path), At::Named(&case.to.path), &now, made);
        Ok((is_whole && is_dressed).into())
    }

    /// Copies what is in a folder, in the order of the files' numbers, in which a disk reads them best; gives whether all of it was. @param case: the folder.
    fn entries(&mut self, case: &Case<'_>) -> bool {
        let names = match file::names(&case.from.path) {
            Ok(names) => names,
            Err(e) => return self.fail(&format!("cannot access {}", case.from.quoted()), Some(&e)),
        };
        let above = Above { id: case.meta.id, outer: case.turn.above };
        let turn = Turn { above: Some(&above), is_new: case.is_new };
        let mut is_whole = true;
        for name in names {
            crate::stop::turn();
            let (from, to) = (case.from.child(&name), case.to.child(&name));
            is_whole &= stack::with_room(|| self.one(&from, &to, turn)) != Came::Failed;
        }
        is_whole
    }

    /// Copies what is in a file, but not to where only a link leads: Windows would follow it. @param case: the file.
    fn content(&mut self, case: &mut Case<'_>) -> Result<Came, Undone> {
        let (from, to) = (case.from.quoted(), case.to.quoted());
        let input = match self.source(case.from, case.turn) {
            Some(stream) => End::Stream(stream),
            None => match file::open_input(&case.from.path, self.o.follow != Follow::Never) {
                Ok(input) => End::File(input),
                Err(e) => return self.undo(&format!("cannot open {from} for reading"), Some(&e)),
            },
        };
        if let End::File(input) = &input
            && cfg!(unix)
        {
            match file::look_at(input) {
                Ok(now) if now.id == case.meta.id => case.meta = now,
                Ok(_) => return self.undo(&format!("skipping file {from}, as it was replaced while being copied"), None),
                Err(e) => return self.undo(&format!("cannot fstat {from}"), Some(&e)),
            }
        }
        if cfg!(windows) && case.is_new && !case.turn.is_new && case.to.path.is_symlink() && self.io.env("POSIXLY_CORRECT").is_none() {
            return self.undo(&format!("not writing through dangling symlink {to}"), None);
        }
        #[cfg(windows)]
        if case.is_new && matches!(input, End::File(_)) && !self.o.only_attributes && self.o.sparse != Sparse::Always {
            return self.whole(case, input);
        }
        let (output, made) = self.output(case)?;
        if !self.o.only_attributes {
            self.fill(case, &input, &output)?;
        }
        let (End::File(input), End::File(output)) = (&input, output) else { return Ok(Came::Copied) };
        let now = match file::look_at(&output) {
            Ok(now) => now,
            Err(e) => return self.undo(&format!("cannot fstat {to}"), Some(&e)),
        };
        let is_dressed = self.dress(case, At::Open(input), At::Open(&output), &now, made);
        if let Err(e) = file::close(output) {
            return self.undo(&format!("failed to close {to}"), Some(&e));
        }
        if is_dressed { Ok(Came::Copied) } else { Err(Undone) }
    }

    /// Opens the new place of a file; gives it with the mode it was made with. @param case: the file.
    fn output(&mut self, case: &mut Case<'_>) -> Result<(End, u32), Undone> {
        let (to, path) = (case.to.quoted(), &case.to.path);
        if !case.is_new {
            if let Some(stream) = self.sink(case.to, case.turn) {
                let _ = self.io.out.flush();
                return Ok((End::Stream(stream), 0));
            }
            match file::open_output(File::options().truncate(!self.o.only_attributes), path, 0) {
                Ok(file) => return Ok((End::File(file), 0)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) if self.o.is_forced => match remove(path) {
                    Ok(()) => self.tell(&format!("removed {to}")),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return self.undo(&format!("cannot remove {to}"), Some(&e)),
                },
                Err(e) => return self.undo(&format!("cannot create regular file {to}"), Some(&e)),
            }
            (case.old, case.is_new) = (None, true);
        }
        let for_attributes = if self.o.keeps.attributes && !file::is_admin() { 0o200 } else { 0 };
        let made = (case.meta.rights() & 0o777 & !self.held_back(&case.meta)) | for_attributes;
        let mut file = file::open_output(File::options().create_new(true), path, made);
        if file.as_ref().is_err_and(is_there) && !self.o.moves && path.is_symlink() {
            if self.io.env("POSIXLY_CORRECT").is_none() {
                return self.undo(&format!("not writing through dangling symlink {to}"), None);
            }
            file = file::open_output(File::options().create(true), path, made);
        }
        match file {
            Ok(file) => Ok((End::File(file), made)),
            Err(e) => {
                let e = if e.kind() == io::ErrorKind::IsADirectory && case.to.is_named_folder() {
                    io::ErrorKind::NotADirectory.into()
                } else {
                    e
                };
                self.undo(&format!("cannot create regular file {to}"), Some(&e))
            }
        }
    }

    /// Puts what is in a file into its copy. @param case: the file; @param input: the file, open; @param output: the copy, open and empty.
    fn fill(&mut self, case: &Case<'_>, input: &End, output: &End) -> Result<(), Undone> {
        let done = match (input, output) {
            (End::File(from), End::File(to)) => self.data.copy(&Job {
                from,
                to,
                size: case.meta.size,
                has_holes: case.meta.has_holes
                    && case.meta.kind == Kind::File
                    && case.old.as_ref().is_none_or(|old| old.kind == Kind::File),
                systems: (case.meta.id.0, case.old.as_ref().map_or(0, |old| old.id.0)),
                share: self.o.share,
                sparse: self.o.sparse,
            }),
            (input, output) => {
                let (mut from, mut to): (Box<dyn io::Read>, Box<dyn Write>);
                match input {
                    End::File(file) => from = Box::new(file),
                    End::Stream(stream) => from = Box::new(Watched(stream.clone())),
                }
                match output {
                    End::File(file) => to = Box::new(file),
                    End::Stream(stream) => to = Box::new(Watched(stream.clone())),
                }
                self.data.read_and_write(&mut from, &mut to).map_err(Fault::from)
            }
        };
        if self.o.is_debug {
            let line = self.data.told.line();
            self.tell(&line);
        }
        let (from, to) = (case.from.quoted(), case.to.quoted());
        match done {
            Ok(()) => Ok(()),
            Err(Fault::Write(e)) if e.kind() == io::ErrorKind::BrokenPipe => Err(Undone),
            Err(Fault::Read(e)) => self.undo(&format!("error reading {from}"), Some(&e)),
            Err(Fault::Write(e)) => self.undo(&format!("error writing {to}"), Some(&e)),
            #[cfg(unix)]
            Err(Fault::Both(e)) => self.undo(&format!("error copying {from} to {to}"), Some(&e)),
            Err(Fault::Clone(e)) => {
                self.fail(&format!("failed to clone {to} from {from}"), Some(&e));
                if case.is_new
                    && let Err(e) = remove(&case.to.path)
                {
                    self.fail(&format!("cannot remove {to}"), Some(&e));
                }
                Err(Undone)
            }
        }
    }

    /// Lets Windows copy a file to where there is none: it knows how best, and takes the streams beside the content too. @param case: the file; @param input: the file, open.
    #[cfg(windows)]
    fn whole(&mut self, case: &mut Case<'_>, input: End) -> Result<Came, Undone> {
        drop(input);
        let (to, path) = (case.to.quoted(), &case.to.path);
        if let Err(e) = data::copy_whole(&case.from.path, path) {
            return self.undo(&format!("cannot create regular file {to}"), Some(&crate::builtin_io::unix_error(path, e)));
        }
        if !self.o.keeps.times {
            let now = SystemTime::now();
            if let Err(e) = At::Named(path).set_times(now, now) {
                return self.undo(&format!("updating times for {to}"), Some(&e));
            }
        }
        let made = case.meta.rights() & 0o777;
        let now = case.meta.clone();
        if self.dress(case, At::Named(&case.from.path), At::Named(path), &now, made) { Ok(Came::Copied) } else { Err(Undone) }
    }

    /// Gives a copy what it is to have of the file but its content; gives whether all that must be was kept.
    /// @param case: the file; @param source: the file, open or not; @param copy: the copy; @param now: what the copy was as it was made or found; @param made: the mode it was made with.
    fn dress(&mut self, case: &Case<'_>, source: At<'_>, copy: At<'_>, now: &Meta, made: u32) -> bool {
        let (keeps, meta, to) = (self.o.keeps, &case.meta, case.to.quoted());
        if keeps.times
            && let Err(e) = copy.set_times(meta.accessed, meta.modified)
        {
            self.fail(&format!("preserving times for {to}"), Some(&e));
            if keeps.must {
                return false;
            }
        }
        let mut rights = meta.rights();
        let mut is_owned = false;
        if keeps.owner && now.owner != meta.owner {
            if !case.is_new && !now.is_link() && keeps.mode == Keep::Yes {
                let _ = copy.set_mode(now.rights() & rights & 0o700);
            }
            match copy.set_owner((Some(meta.owner.0), meta.owner.1)) {
                Ok(()) => is_owned = true,
                Err(e) if is_not_allowed(&e) && !file::is_admin() => {
                    let _ = copy.set_owner((None, meta.owner.1));
                    (rights, is_owned) = (rights & 0o777, true);
                }
                Err(e) => {
                    self.fail(&format!("failed to preserve ownership for {to}"), Some(&e));
                    if keeps.must {
                        return false;
                    }
                }
            }
        }
        if (keeps.attributes || keeps.mark) && !self.keep_attributes(source, copy, to) {
            return false;
        }
        if now.is_link() {
            return true;
        }
        let was = if meta.is_folder() && case.is_new { now.rights() | 0o700 } else { now.rights() };
        let wanted = match keeps.mode {
            Keep::Yes => rights,
            _ if !case.is_new => return true,
            Keep::No if meta.is_folder() => (0o777 & !self.umask()) | (now.rights() & 0o2000),
            Keep::No => 0o666 & !self.umask(),
            Keep::Unsaid => {
                let all = rights & if meta.is_folder() { 0o1777 } else { 0o777 };
                if made == all { now.rights() } else { (all & !self.umask()) | (now.rights() & 0o7000) }
            }
        };
        let mut done = if wanted == was && !is_owned { Ok(()) } else { copy.set_mode(wanted) };
        if keeps.mode == Keep::Yes && done.is_ok() {
            done = source.copy_lists(copy, case.is_new, meta.is_folder());
        }
        if let Err(e) = done {
            self.fail(&format!("preserving permissions for {to}"), Some(&e));
            return !keeps.must;
        }
        true
    }

    /// Gives a copy the attributes that some file systems keep beside a file; gives whether all that must be was kept. @param source: the file; @param copy: the copy; @param to: the copy's name, as it is shown.
    fn keep_attributes(&mut self, source: At<'_>, copy: At<'_>, to: Quoted<'_>) -> bool {
        let keeps = self.o.keeps;
        for (name, e) in source.copy_attributes(copy, !self.o.keeps.attributes) {
            let is_none = e.kind() == io::ErrorKind::Unsupported;
            if keeps.must_attributes || keeps.mark || self.o.only_attributes || !(is_none || keeps.is_quiet) {
                let what = if is_none { "attributes".to_owned() } else { format!("attribute {}", quoteaf(&name)) };
                self.fail(&format!("setting {what} for {to}"), Some(&e));
            }
            if (keeps.must_attributes || keeps.mark) && !self.o.moves {
                return false;
            }
            if is_none {
                break;
            }
        }
        true
    }
}

/// Whether the system marks files for SELinux.
pub(crate) fn has_marks() -> bool {
    cfg!(unix) && Path::new("/sys/fs/selinux/enforce").exists()
}

/// Makes a link at a place, in that of another file if that may be; gives whether there was one. @param path: the place; @param replaces: whether a file there may be replaced; @param make: makes the link.
fn put(path: &Path, replaces: bool, make: impl Fn(&Path) -> io::Result<()>) -> io::Result<bool> {
    match make(path) {
        Err(e) if is_there(&e) && replaces => make_over(path, make).map(|()| true),
        done => done.map(|()| false),
    }
}

/// Whether a file is or would be in a folder, or its own folder cannot be found. @param path: the file; @param folder: the folder.
fn is_in(path: &Path, folder: &Path) -> bool {
    let above = path.parent().unwrap_or(path);
    above.metadata().is_err() || crate::layout::same_file(above, folder)
}

/// @param e: an error.
fn is_there(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::AlreadyExists
}

/// Whether a folder was to go into itself. @param e: the error it was not renamed for.
fn is_into_itself(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::InvalidInput
}

/// Whether what is in the new place is why a file could not get that name. @param e: the error.
fn is_about_target(e: &io::Error) -> bool {
    use io::ErrorKind::{AlreadyExists, DirectoryNotEmpty, ExecutableFileBusy, IsADirectory, QuotaExceeded, StorageFull, TooManyLinks};
    matches!(e.kind(), AlreadyExists | DirectoryNotEmpty | ExecutableFileBusy | IsADirectory | QuotaExceeded | StorageFull | TooManyLinks)
}

/// Whether only the administrator may do that. @param e: an error.
fn is_not_allowed(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidInput)
}

/// Whether a file was written before another one; if the first may be a copy with the other's time, on a file system that keeps it less exactly, that counts as the same time.
/// @param old: when the one was; @param new: when the other was; @param is_exact: whether it is no such copy.
fn is_older(old: SystemTime, new: SystemTime, is_exact: bool) -> bool {
    if old >= new || is_exact {
        return old < new;
    }
    // @param time: a time.
    let nanos = |time: SystemTime| time.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO).as_nanos();
    let (old, new) = (nanos(old), nanos(new));
    let steps = (0..=9).map(|digits| 10_u128.pow(digits)).chain([2_000_000_000]);
    let step = steps.take_while(|step| old.is_multiple_of(*step)).last().unwrap_or(1);
    old < new - new % step
}
