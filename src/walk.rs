//! Finds the files below a folder for `rg` and `fd`, with the rules of ripgrep's own `ignore` crate for what is left out: in path order, and with
//! several threads where the folder is large.

use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::fs::{self, FileType, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use ignore::{DirEntry, Error, WalkState};

use crate::builtin_io::{is_separator_byte, os_error_text};
use crate::helpers;
use crate::index::{Book, Id, Item, Kind as Listed, Shelf, View};
use crate::stop::{Here, caught, check};

mod rules;

pub(crate) use rules::How;
use rules::{Common, Rules, Signs};

/// Others are asked to help once so many entries were read and more folders wait, or once so many folders do: to wake them costs more than they save on less.
const FEW: usize = 256;
const MANY: usize = if cfg!(windows) { 4 } else { 12 };

/// What something is.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Kind {
    File,
    Folder,
    /// As the system says it.
    Told(FileType),
}

impl From<FileType> for Kind {
    /// @param kind: what the system says.
    fn from(kind: FileType) -> Self {
        Self::Told(kind)
    }
}

impl Kind {
    pub(crate) fn is_file(self) -> bool {
        matches!(self, Self::File) || self.told().is_some_and(|kind| kind.is_file())
    }

    pub(crate) fn is_dir(self) -> bool {
        matches!(self, Self::Folder) || self.told().is_some_and(|kind| kind.is_dir())
    }

    pub(crate) fn is_symlink(self) -> bool {
        self.told().is_some_and(|kind| kind.is_symlink())
    }

    /// What the system says; nothing for what is just a file or a folder.
    pub(crate) const fn told(self) -> Option<FileType> {
        if let Self::Told(kind) = self { Some(kind) } else { None }
    }
}

/// Something below a folder.
pub(crate) struct Entry {
    path: PathBuf,
    kind: Kind,
    depth: usize,
    /// What the folder says of it.
    #[cfg(unix)]
    number: u64,
    #[cfg(windows)]
    data: Option<Metadata>,
    /// Whether the system hides it.
    #[cfg(windows)]
    is_hidden: bool,
    /// Whether it is what a link leads to.
    is_linked: bool,
    /// Where the index has it.
    book: Option<Book>,
}

impl Entry {
    /// @param entry: what a folder says of it. @param path: where it is. @param depth: how far below the first folder it is.
    fn of(entry: &fs::DirEntry, path: PathBuf, depth: usize) -> io::Result<Self> {
        #[cfg(unix)]
        let number = std::os::unix::fs::DirEntryExt::ino(entry);
        #[cfg(windows)]
        let data = entry.metadata()?;
        Ok(Self {
            path,
            kind: entry.file_type()?.into(),
            depth,
            #[cfg(unix)]
            number,
            #[cfg(windows)]
            is_hidden: hides(&data),
            #[cfg(windows)]
            data: Some(data),
            is_linked: false,
            book: None,
        })
    }

    /// The same for what the index has: only of links and the like the disk itself has to tell. @param book: where it has it. @param path: where it is. @param depth: how far below the first folder that is.
    fn listed(book: Book, path: PathBuf, depth: usize) -> io::Result<Self> {
        let item = book.item();
        let (kind, data) = match item.kind {
            Listed::File => (Kind::File, None),
            Listed::Folder => (Kind::Folder, None),
            Listed::Other => {
                let data = path.symlink_metadata()?;
                (data.file_type().into(), Some(data))
            }
        };
        #[cfg(unix)]
        let _ = data;
        Ok(Self {
            path,
            kind,
            depth,
            #[cfg(unix)]
            number: u64::try_from(item.id).unwrap_or_default(),
            #[cfg(windows)]
            is_hidden: item.is_hidden,
            #[cfg(windows)]
            data,
            is_linked: false,
            book: Some(book),
        })
    }

    /// The folder that is walked. @param path: it. @param data: what the system says of it, if it was asked. @returns nothing where it is gone.
    fn root(path: &Path, data: Option<Metadata>) -> Option<Self> {
        let data = data.or_else(|| fs::metadata(path).ok())?;
        Some(Self {
            path: path.to_owned(),
            kind: data.file_type().into(),
            depth: 0,
            #[cfg(unix)]
            number: std::os::unix::fs::MetadataExt::ino(&data),
            #[cfg(windows)]
            is_hidden: hides(&data),
            #[cfg(windows)]
            data: Some(data),
            is_linked: false,
            book: None,
        })
    }

    /// The same for one of the crate's. @param entry: it. @returns nothing for standard input.
    fn from_crate(entry: DirEntry) -> Option<Self> {
        #[cfg(windows)]
        let data = entry.metadata().ok()?;
        Some(Self {
            kind: entry.file_type()?.into(),
            depth: entry.depth(),
            #[cfg(unix)]
            number: entry.ino().unwrap_or_default(),
            #[cfg(windows)]
            is_hidden: hides(&data),
            #[cfg(windows)]
            data: Some(data),
            is_linked: entry.path_is_symlink(),
            path: entry.into_path(),
            book: None,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn into_path(self) -> PathBuf {
        self.path
    }

    /// Takes it apart: where it is, and where the index has it.
    pub(crate) fn into_parts(self) -> (PathBuf, Option<Book>) {
        (self.path, self.book)
    }

    /// Where the index has it.
    pub(crate) const fn book(&self) -> Option<&Book> {
        self.book.as_ref()
    }

    pub(crate) const fn kind(&self) -> Kind {
        self.kind
    }

    pub(crate) const fn depth(&self) -> usize {
        self.depth
    }

    /// The file's number on its file system.
    #[cfg(unix)]
    pub(crate) const fn number(&self) -> u64 {
        self.number
    }

    /// What the system says of it, or of what a link that was followed leads to.
    #[cfg(unix)]
    pub(crate) fn metadata(&self) -> io::Result<Metadata> {
        if self.is_linked { self.path.metadata() } else { self.path.symlink_metadata() }
    }

    /// The same as the folder says it.
    #[cfg(windows)]
    pub(crate) fn metadata(&self) -> io::Result<Metadata> {
        match &self.data {
            _ if self.is_linked => self.path.metadata(),
            Some(data) => Ok(data.clone()),
            None => self.path.symlink_metadata(),
        }
    }

    /// Whether it is hidden. @param name: its name.
    fn is_hidden(&self, name: &OsStr) -> bool {
        #[cfg(windows)]
        if self.is_hidden {
            return true;
        }
        name.as_encoded_bytes().first() == Some(&b'.')
    }
}

/// Whether the system hides something. @param data: what it says of it.
#[cfg(windows)]
fn hides(data: &Metadata) -> bool {
    std::os::windows::fs::MetadataExt::file_attributes(data) & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN != 0
}

/// Something that a folder lists.
enum Line<'a> {
    /// As the disk has it.
    Read(OsString, Box<fs::DirEntry>),
    /// As the index has it, and its place there.
    Known(&'a Item, usize),
}

impl Line<'_> {
    fn name(&self) -> &OsStr {
        match self {
            Self::Read(name, _) => name,
            Self::Known(item, _) => &item.name,
        }
    }
}

/// What was found, and what was wrong: with a place, or, where the flag is set, only with a file that says what is left out.
#[derive(Default)]
pub(crate) struct Found {
    pub(crate) entries: Vec<Entry>,
    pub(crate) errors: Vec<(bool, Error)>,
}

impl Found {
    /// @param result: what the walk came to. @param keep: whether an entry is wanted.
    fn take(&mut self, result: Result<DirEntry, Error>, keep: impl Fn(&Entry) -> bool) {
        match result {
            Ok(entry) => {
                if let Some(e) = entry.error() {
                    self.errors.push((true, e.clone()));
                }
                self.entries.extend(Entry::from_crate(entry).filter(keep));
            }
            Err(e) => self.errors.push((false, e)),
        }
    }
}

/// @param e: an error, or one that says of another where it was. @returns its text, with the wording of Linux on Windows too.
pub(crate) fn error_text(e: &io::Error) -> String {
    let inner = e.get_ref().and_then(|e| e.source()).and_then(|e| e.downcast_ref::<io::Error>());
    if let Some(inner) = inner {
        return error_text(inner);
    }
    match e.raw_os_error() {
        Some(code) => format!("{} (os error {code})", os_error_text(e)),
        None => os_error_text(e),
    }
}

/// A folder of the command line: as it was given, or nothing if none was, and where it is.
pub(crate) struct Root {
    pub(crate) shown: Option<String>,
    pub(crate) path: PathBuf,
}

impl Root {
    /// Writes how a path is shown behind a text, where that is plain: that of the folder, and what comes behind it in the path. @param path: one below the folder. @param to: the text. @returns whether it was so.
    pub(crate) fn show(&self, path: &Path, to: &mut Vec<u8>) -> bool {
        // @param text: a path. @returns whether it ends so that a name can follow.
        let is_open = |text: &[u8]| text.last().is_some_and(|last| is_separator_byte(*last));
        let [own, path] = [&*self.path, path].map(|path| path.as_os_str().as_encoded_bytes());
        let Some(below) = path.strip_prefix(own) else { return false };
        let below = match below.split_first() {
            Some((first, below)) if is_separator_byte(*first) && !is_open(own) => below,
            Some(_) if !is_open(own) => return false,
            _ => below,
        };
        let shown = self.shown.as_deref().map(str::as_bytes);
        let is_odd = shown.is_some_and(|shown| shown.is_empty() || (cfg!(windows) && (shown.ends_with(b":") || shown.starts_with(br"\\"))));
        if is_odd || below.first().is_some_and(|first| is_separator_byte(*first)) || (cfg!(windows) && std::str::from_utf8(below).is_err())
        {
            return false;
        }
        let start = to.len();
        if let Some(shown) = shown {
            to.extend_from_slice(shown);
            if !below.is_empty() && !is_open(shown) {
                to.push(b'/');
            }
        }
        to.extend_from_slice(below);
        if cfg!(windows) {
            to[start..].iter_mut().filter(|byte| **byte == b'\\').for_each(|byte| *byte = b'/');
        }
        true
    }

    /// @param path: one below the folder. @returns how it is shown.
    pub(crate) fn shown(&self, path: &Path) -> PathBuf {
        let mut plain = Vec::with_capacity(path.as_os_str().len());
        if self.show(path, &mut plain) {
            #[cfg(unix)]
            return PathBuf::from(<OsString as std::os::unix::ffi::OsStringExt>::from_vec(plain));
            #[cfg(windows)]
            return PathBuf::from(String::from_utf8_lossy(&plain).into_owned());
        }
        let below = path.strip_prefix(&self.path).unwrap_or(path);
        let shown = match &self.shown {
            Some(root) if below.as_os_str().is_empty() => PathBuf::from(root),
            Some(root) => Path::new(root).join(below),
            None => below.to_owned(),
        };
        if cfg!(windows) { PathBuf::from(shown.to_string_lossy().replace('\\', "/")) } else { shown }
    }

    /// The same for a message, where a folder that was not given is `./`. @param path: one below the folder, or another.
    pub(crate) fn named(&self, path: &Path) -> PathBuf {
        let given = self.shown.is_some() || !path.starts_with(&self.path);
        if given { self.shown(path) } else { Path::new("./").join(self.shown(path)) }
    }

    /// @param e: what the walk says. @returns its text, with paths as they are shown.
    pub(crate) fn error(&self, e: &Error) -> String {
        match e {
            Error::Partial(all) => all.iter().map(|e| self.error(e)).collect::<Vec<_>>().join("\n"),
            Error::WithLineNumber { line, err } => format!("line {line}: {}", self.error(err)),
            Error::WithPath { path, err } => format!("{}: {}", self.named(path).display(), self.error(err)),
            Error::WithDepth { err, .. } => self.error(err),
            Error::Loop { ancestor, child } => {
                format!("File system loop found: {} points to an ancestor {}", self.named(child).display(), self.named(ancestor).display())
            }
            Error::Io(e) => error_text(e),
            other => other.to_string(),
        }
    }
}

/// A link to nothing, which cannot be followed but is there. @param e: what the walk says. @param path: what that is about, if an outer error says so.
/// @returns the link.
pub(crate) fn broken_link<'a>(e: &'a Error, path: Option<&'a Path>) -> Option<&'a Path> {
    match e {
        Error::WithDepth { err, .. } => broken_link(err, path),
        Error::WithPath { path, err } => broken_link(err, Some(path)),
        Error::Io(e) if e.kind() == io::ErrorKind::NotFound => path.filter(|path| path.is_symlink()),
        _ => None,
    }
}

/// How much of what is below a folder is wanted.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Want {
    All,
    /// The first so many in path order.
    First(usize),
    /// Any one: whether there is one is all that matters.
    Any,
}

/// How to look. `prune` leaves out what is below a folder that is wanted itself.
#[derive(Clone, Copy)]
pub(crate) struct Plan {
    pub(crate) threads: usize,
    pub(crate) want: Want,
    pub(crate) prune: bool,
}

impl Plan {
    /// So many entries are wanted at most.
    const fn most(self) -> usize {
        match self.want {
            Want::All => usize::MAX,
            Want::First(most) => most,
            Want::Any => 1,
        }
    }
}

/// The path of something in a folder, put together in one piece. @param folder: where that is. @param name: the name in it.
fn inside(folder: &Path, name: &OsStr) -> PathBuf {
    let folder = folder.as_os_str();
    let mut path = OsString::with_capacity(folder.len() + 1 + name.len());
    path.push(folder);
    if !folder.as_encoded_bytes().last().is_some_and(|last| is_separator_byte(*last)) {
        path.push(std::path::MAIN_SEPARATOR_STR);
    }
    path.push(name);
    path.into()
}

/// How two paths below one folder follow each other: name by name. @param a: a path. @param b: another. @param root: how long the folder's own is.
pub(crate) fn order(a: &Path, b: &Path, root: usize) -> Ordering {
    let [a, b] = [a, b].map(|path| &path.as_os_str().as_encoded_bytes()[root..]);
    let same = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    match (a.get(same), b.get(same)) {
        (Some(a), Some(b)) => (!is_separator_byte(*a)).cmp(&!is_separator_byte(*b)).then(a.cmp(b)),
        (a, b) => a.is_some().cmp(&b.is_some()),
    }
}

/// Finds what is below a folder. @param root: the folder. @param data: what the system says of it, if it was asked. @param how: how to walk it, and what to leave out. @param plan: how to look.
/// @param keep: whether an entry is wanted; it is asked of every one that is not left out, folders too.
pub(crate) fn below(root: &Path, data: Option<Metadata>, how: &How, plan: Plan, keep: impl Fn(&Entry) -> bool + Sync) -> Found {
    below_but(root, data, how, plan, keep, |_| false)
}

/// The same, but passes over files that the index tells apart sooner than the rules do. @param root: as there. @param data: as there. @param how: as there. @param plan: as there. @param keep: as there.
/// @param is_out: whether a file is not wanted, whatever the rules say.
pub(crate) fn below_but(
    root: &Path,
    data: Option<Metadata>,
    how: &How,
    plan: Plan,
    keep: impl Fn(&Entry) -> bool + Sync,
    is_out: impl Fn(&Book) -> bool + Sync,
) -> Found {
    if how.follow || how.one_file_system {
        return linked(root, how, plan, keep);
    }
    with(View::of(root), root, data, how, plan, keep, is_out)
}

/// Does the same, but for links and file systems. @param view: what the index has, and the folder's number there. @param root: the folder. @param data: what the system says of it, if it was asked. @param how: how to walk it. @param plan: how to look. @param keep: whether an entry is wanted. @param is_out: as in [`below_but`].
fn with(
    view: Option<(Arc<View>, Id)>,
    root: &Path,
    data: Option<Metadata>,
    how: &How,
    plan: Plan,
    keep: impl Fn(&Entry) -> bool + Sync,
    is_out: impl Fn(&Book) -> bool + Sync,
) -> Found {
    let (common, rules, fault) = Common::new(how, root);
    let first = Job { path: root.to_owned(), depth: 0, rules: Arc::new(rules), book: None };
    let mut steps = Vec::from_iter(fault.map(|e| Step::Fault(false, e)));
    let entry = Entry::root(root, data).filter(&keep);
    let ends = (entry.is_some() && (plan.prune || plan.want == Want::Any)) || how.max_depth == Some(0);
    steps.extend(entry.map(Step::Entry));
    if ends {
        return in_order(steps, plan.most(), |_| Vec::new());
    }
    steps.push(Step::Below(0));
    let crew = Crew {
        common,
        keep,
        is_out,
        plan,
        view,
        jobs: Mutex::new(Jobs { waiting: vec![(0, first)], next: 1, ..Jobs::default() }),
        arrived: Condvar::new(),
        lists: Mutex::default(),
    };
    if let Want::First(most) = plan.want {
        return in_order(steps, most, |number| {
            check();
            let mut jobs = crew.jobs();
            let at = jobs.waiting.iter().rposition(|(waiting, _)| *waiting == number);
            let Some((_, job)) = at.map(|at| jobs.waiting.swap_remove(at)) else { return Vec::new() };
            drop(jobs);
            crew.list(&job)
        });
    }
    let here = Here::now();
    helpers::with(&|| crew.help(&here), |call| {
        if caught(|| crew.work(Some(call))).is_none() {
            crew.end();
        }
    });
    check();
    let mut lists = crew.lists.into_inner().unwrap_or_else(PoisonError::into_inner);
    lists.sort_unstable_by_key(|(number, _)| *number);
    in_order(steps, plan.most(), |number| {
        let at = lists.binary_search_by_key(&number, |(number, _)| *number);
        at.map_or_else(|_| Vec::new(), |at| std::mem::take(&mut lists[at].1))
    })
}

/// What stands in a folder, in order: what is wanted, what is wrong, and folders, by the number of the list that says what is in them.
enum Step {
    Entry(Entry),
    Fault(bool, Error),
    Below(usize),
}

/// Puts lists of folders together. @param first: the steps of the first. @param most: so many entries are wanted. @param open: gives the list with a number.
fn in_order(first: Vec<Step>, most: usize, mut open: impl FnMut(usize) -> Vec<Step>) -> Found {
    let mut found = Found::default();
    let mut lists = vec![first.into_iter()];
    while let Some(list) = lists.last_mut()
        && found.entries.len() < most
    {
        match list.next() {
            Some(Step::Entry(entry)) => found.entries.push(entry),
            Some(Step::Fault(is_minor, e)) => found.errors.push((is_minor, e)),
            Some(Step::Below(number)) => lists.push(open(number).into_iter()),
            None => drop(lists.pop()),
        }
    }
    found
}

/// A folder to look in.
struct Job {
    path: PathBuf,
    depth: usize,
    /// Those that the folder itself was held against.
    rules: Arc<Rules>,
    /// Where the index has it.
    book: Option<Book>,
}

/// The folders that wait, and how far the walk is.
#[derive(Default)]
struct Jobs {
    waiting: Vec<(usize, Job)>,
    /// The number of the next one.
    next: usize,
    /// So many threads look in one, and so many wait for one.
    busy: usize,
    idle: usize,
    /// So many entries were read.
    read: usize,
    is_over: bool,
}

/// What the threads of one walk share.
struct Crew<'a, K, O> {
    common: Common<'a>,
    keep: K,
    is_out: O,
    plan: Plan,
    /// What the index has, and the number of the first folder there.
    view: Option<(Arc<View>, Id)>,
    jobs: Mutex<Jobs>,
    arrived: Condvar,
    lists: Mutex<Vec<(usize, Vec<Step>)>>,
}

impl<K: Fn(&Entry) -> bool, O: Fn(&Book) -> bool> Crew<'_, K, O> {
    fn jobs(&self) -> MutexGuard<'_, Jobs> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets every thread stop.
    fn end(&self) {
        self.jobs().is_over = true;
        self.arrived.notify_all();
    }

    /// Looks in folders as one of those who help. @param here: what the command does.
    fn help(&self, here: &Here) {
        let _before = here.clone().enter();
        if caught(|| self.work(None)).is_none() {
            self.end();
        }
    }

    /// Looks in folders until there are no more. @param call: brings others, once there is enough to do.
    fn work(&self, mut call: Option<&helpers::Call<'_>>) {
        let mut lists = Vec::new();
        let mut jobs = self.jobs();
        while !jobs.is_over {
            let Some((number, job)) = jobs.waiting.pop() else {
                if jobs.busy == 0 {
                    break;
                }
                jobs.idle += 1;
                jobs = self.arrived.wait(jobs).unwrap_or_else(PoisonError::into_inner);
                jobs.idle -= 1;
                continue;
            };
            jobs.busy += 1;
            let is_much = jobs.waiting.len() >= MANY || (jobs.read > FEW && !jobs.waiting.is_empty());
            drop(jobs);
            if is_much && let Some(call) = call.take() {
                call.help(self.plan.threads.saturating_sub(1));
            }
            check();
            let steps = self.list(&job);
            let is_enough = self.plan.want == Want::Any && steps.iter().any(|step| matches!(step, Step::Entry(_)));
            lists.push((number, steps));
            jobs = self.jobs();
            jobs.busy -= 1;
            jobs.is_over |= is_enough;
            if jobs.is_over || (jobs.busy == 0 && jobs.waiting.is_empty()) {
                self.arrived.notify_all();
            }
        }
        drop(jobs);
        self.lists.lock().unwrap_or_else(PoisonError::into_inner).append(&mut lists);
    }

    /// The folder as the index has it. @param job: the folder. @returns nothing where the disk is to be asked.
    fn shelf(&self, job: &Job) -> Option<Arc<Shelf>> {
        let (view, root) = self.view.as_ref()?;
        match &job.book {
            Some(book) => book.open(&job.path),
            None if job.depth == 0 => Shelf::first(view, *root, &job.path),
            None => None,
        }
    }

    /// Looks in one folder; those in it wait then. @param job: the folder. @returns what is there, in order.
    fn list(&self, job: &Job) -> Vec<Step> {
        let how = self.common.how;
        // @param e: why something cannot be read. @returns it with the folder's name.
        let fault = |e: io::Error| Step::Fault(false, Error::WithPath { path: job.path.clone(), err: Box::new(Error::Io(e)) });
        let shelf = self.shelf(job);
        let (mut lines, mut signs, mut faults) = (Vec::new(), Signs::default(), Vec::new());
        match &shelf {
            Some(shelf) => lines.extend(shelf.items().iter().zip(0..).map(|(item, at)| Line::Known(item, at))),
            None => match fs::read_dir(&job.path) {
                Ok(entries) => {
                    for entry in entries {
                        match entry {
                            Ok(entry) => lines.push(Line::Read(entry.file_name(), Box::new(entry))),
                            Err(e) => faults.push(fault(e)),
                        }
                    }
                }
                Err(e) => faults.push(fault(e)),
            },
        }
        for line in &lines {
            signs.see(line.name().as_encoded_bytes(), how);
        }
        let count = lines.len();
        lines.sort_unstable_by(|a, b| a.name().cmp(b.name()));
        let (own, wrong) = self.common.below(&job.rules, &job.path, signs);
        let rules = own.map_or_else(|| Arc::clone(&job.rules), Arc::new);
        let mut steps = Vec::with_capacity(count + faults.len());
        steps.extend(wrong.map(|e| Step::Fault(true, e)));
        let mut below = Vec::new();
        for line in &lines {
            let entry = match (line, &shelf) {
                (Line::Read(_, entry), _) => Entry::of(entry, inside(&job.path, line.name()), job.depth + 1),
                (Line::Known(item, at), Some(shelf)) => {
                    let book = shelf.book(*at);
                    if item.kind == Listed::File && (self.is_out)(&book) {
                        continue;
                    }
                    Entry::listed(book, inside(&job.path, line.name()), job.depth + 1)
                }
                (Line::Known(..), None) => Err(io::ErrorKind::NotFound.into()),
            };
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    steps.push(fault(e));
                    continue;
                }
            };
            let is_dir = entry.kind.is_dir();
            if self.common.leave_out(&rules, &entry.path, is_dir, entry.is_hidden(line.name()))
                || (!is_dir && how.max_size.is_some_and(|most| entry.metadata().is_ok_and(|data| data.len() > most)))
                || (is_dir && how.skip.as_ref().is_some_and(|skip| skip(&entry.path)))
            {
                continue;
            }
            let is_wanted = (self.keep)(&entry);
            let is_open = is_dir && !(is_wanted && self.plan.prune) && how.max_depth.is_none_or(|most| entry.depth < most);
            if is_open {
                below.push(Job { path: entry.path.clone(), depth: entry.depth, rules: Arc::clone(&rules), book: entry.book.clone() });
            }
            if is_wanted {
                steps.push(Step::Entry(entry));
            }
            if is_open {
                steps.push(Step::Below(below.len() - 1));
            }
        }
        steps.append(&mut faults);
        self.add(below, count, &mut steps);
        steps
    }

    /// Lets folders wait. @param below: them. @param count: how much was read with them. @param steps: where they stand, by their place among them: they get their numbers.
    fn add(&self, below: Vec<Job>, count: usize, steps: &mut [Step]) {
        let mut jobs = self.jobs();
        let first = jobs.next;
        jobs.read += count;
        jobs.next += below.len();
        let wakes = jobs.idle.min(below.len());
        let below: Vec<_> = (first..).zip(below).collect();
        jobs.waiting.extend(below.into_iter().rev());
        drop(jobs);
        for step in steps {
            if let Step::Below(number) = step {
                *number += first;
            }
        }
        for _ in 0..wakes {
            self.arrived.notify_one();
        }
    }
}

/// Finds what is below a folder with the crate's own walk, which follows links and stays on one file system. @param root: the folder. @param how: how to walk it.
/// @param plan: how to look. @param keep: whether an entry is wanted.
fn linked(root: &Path, how: &How, plan: Plan, keep: impl Fn(&Entry) -> bool + Sync) -> Found {
    let mut found = Found::default();
    let mut walk = how.builder(root);
    if !plan.prune {
        for result in walk.sort_by_file_name(Ord::cmp).build() {
            check();
            found.take(result, &keep);
            if found.entries.len() >= plan.most() {
                break;
            }
        }
        return found;
    }
    let (all, here) = (Mutex::new(Found::default()), Here::now());
    walk.threads(1).build_parallel().run(|| {
        // @param result: what the walk came to.
        let each = |result: Result<ignore::DirEntry, Error>| {
            if here.is_told() {
                return WalkState::Quit;
            }
            let mut all = all.lock().unwrap_or_else(PoisonError::into_inner);
            let before = all.entries.len();
            all.take(result, &keep);
            if all.entries.len() > before { WalkState::Skip } else { WalkState::Continue }
        };
        Box::new(each)
    });
    check();
    found = all.into_inner().unwrap_or_else(PoisonError::into_inner);
    let length = root.as_os_str().len();
    found.entries.sort_by(|a, b| order(a.path(), b.path(), length));
    found.entries.truncate(plan.most());
    found.errors.sort_by_cached_key(|(_, e)| e.to_string());
    found
}

/// How many threads may look, where no option says so.
pub(crate) fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |threads| threads.get().min(12))
}

#[cfg(test)]
mod tests;
