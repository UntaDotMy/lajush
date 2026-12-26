//! What a walk leaves out: the rules of ripgrep's own `ignore` crate, read and matched by its parts, in a form that several threads share and that costs nothing in folders without rules.

use std::fs::{self, File, FileType};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use ignore::gitignore::{Gitignore, GitignoreBuilder, gitconfig_excludes_path};
use ignore::overrides::Override;
use ignore::types::Types;
use ignore::{Error, Match, WalkBuilder};

use crate::index::{Memo, remembered};

/// Says of a folder that nothing in it is wanted, nor the folder itself.
type Skip = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// How to walk, and what to leave out.
pub(crate) struct How {
    /// Whether hidden files are left out.
    pub(crate) hidden: bool,
    /// Which files of rules are heeded: `.ignore`, those of the folders above, git's in each folder, in the repository, and the user's own.
    pub(crate) dot: bool,
    pub(crate) parents: bool,
    pub(crate) git: bool,
    pub(crate) exclude: bool,
    pub(crate) global: bool,
    /// One more name of such files, which counts before the others.
    pub(crate) named: Option<&'static str>,
    pub(crate) ignore_case: bool,
    /// Whether git's rules count in a repository only.
    pub(crate) require_git: bool,
    pub(crate) globs: Override,
    pub(crate) types: Types,
    /// The shell's folder, which the user's own rules are relative to.
    pub(crate) cwd: PathBuf,
    pub(crate) follow: bool,
    pub(crate) one_file_system: bool,
    pub(crate) max_depth: Option<usize>,
    pub(crate) max_size: Option<u64>,
    pub(crate) skip: Option<Skip>,
    /// Files of rules that were asked for, and what stands in them.
    pub(crate) given: Vec<(PathBuf, Arc<Gitignore>)>,
}

/// Collects what is wrong with files of rules.
#[derive(Default)]
struct Faults(Vec<Error>);

impl Faults {
    /// @param fault: one more, if there is one.
    fn add(&mut self, fault: Option<Error>) {
        self.0.extend(fault);
    }

    /// All of them as one.
    fn whole(mut self) -> Option<Error> {
        if self.0.len() > 1 { Some(Error::Partial(self.0)) } else { self.0.pop() }
    }
}

impl How {
    /// Heeds every rule, below a folder of the shell. @param cwd: the shell's folder.
    pub(crate) fn new(cwd: &Path) -> Self {
        Self {
            hidden: true,
            dot: true,
            parents: true,
            git: true,
            exclude: true,
            global: true,
            named: None,
            ignore_case: false,
            require_git: true,
            globs: Override::empty(),
            types: Types::empty(),
            cwd: cwd.to_owned(),
            follow: false,
            one_file_system: false,
            max_depth: None,
            max_size: None,
            skip: None,
            given: Vec::new(),
        }
    }

    /// Heeds the rules of one more file. @param file: where it is. @returns what is wrong with it.
    pub(crate) fn heed(&mut self, file: &Path) -> Option<Error> {
        let mut builder = GitignoreBuilder::new(&self.cwd);
        let mut faults = Faults::default();
        faults.add(builder.add(file));
        match builder.build() {
            Ok(rules) => self.given.push((file.to_owned(), Arc::new(rules))),
            Err(e) => faults.add(Some(e)),
        }
        faults.whole()
    }

    /// The same for the crate's own walk, which also follows links and stays on one file system. @param root: the folder to walk.
    pub(super) fn builder(&self, root: &Path) -> WalkBuilder {
        let mut walk = WalkBuilder::new(root);
        walk.hidden(self.hidden)
            .ignore(self.dot)
            .parents(self.parents)
            .git_ignore(self.git)
            .git_exclude(self.exclude)
            .git_global(self.global)
            .ignore_case_insensitive(self.ignore_case)
            .require_git(self.require_git)
            .overrides(self.globs.clone())
            .types(self.types.clone())
            .current_dir(&self.cwd)
            .follow_links(self.follow)
            .same_file_system(self.one_file_system)
            .max_depth(self.max_depth)
            .max_filesize(self.max_size);
        if let Some(name) = self.named {
            walk.add_custom_ignore_filename(name);
        }
        if let Some(skip) = self.skip.clone() {
            walk.filter_entry(move |entry| !(entry.file_type().is_some_and(|kind| kind.is_dir()) && skip(entry.path())));
        }
        for (file, _) in &self.given {
            walk.add_ignore(file);
        }
        walk
    }

    /// Reads the user's own rules, if there are any.
    fn global(&self) -> Option<Arc<Gitignore>> {
        let mut builder = GitignoreBuilder::new(&self.cwd);
        let _ = builder.case_insensitive(self.ignore_case);
        Some(builder.build_global().0).filter(|rules| !rules.is_empty()).map(Arc::new)
    }

    /// Reads one file of rules. @param dir: the folder that they are for. @param file: the file. @param faults: gets what is wrong with it. @returns the rules, if there are any.
    fn read(&self, dir: &Path, file: &Path, faults: &mut Faults) -> Option<Arc<Gitignore>> {
        let text = match fs::read(file) {
            Ok(bytes) => String::from_utf8(bytes).ok(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
            Err(_) => None,
        };
        if let Some(rules) = text.as_ref().and_then(|text| kept(dir, file, self.ignore_case, text)) {
            return rules;
        }
        let mut builder = GitignoreBuilder::new(dir);
        let _ = builder.case_insensitive(self.ignore_case);
        let fault = match &text {
            Some(text) => add(&mut builder, file, text),
            None => builder.add(file).filter(|e| !e.is_io()),
        };
        let is_sound = fault.is_none();
        faults.add(fault);
        match builder.build() {
            Ok(rules) => {
                let rules = (!rules.is_empty()).then(|| Arc::new(rules));
                if let Some(text) = text.filter(|_| is_sound) {
                    keep(Made { dir: dir.to_owned(), file: file.to_owned(), ignore_case: self.ignore_case, text, rules: rules.clone() });
                }
                rules
            }
            Err(e) => {
                faults.add(Some(e));
                None
            }
        }
    }
}

/// Adds the lines of a file as [`GitignoreBuilder::add`] does. @param builder: what they are added to. @param file: where it is. @param text: what it holds. @returns what is wrong with it.
fn add(builder: &mut GitignoreBuilder, file: &Path, text: &str) -> Option<Error> {
    let mut faults = Faults::default();
    for (line, rule) in (1..).zip(text.trim_start_matches('\u{feff}').lines()) {
        if let Err(e) = builder.add_line(Some(file.to_owned()), rule) {
            let err = Box::new(Error::WithLineNumber { line, err: Box::new(e) });
            faults.add(Some(Error::WithPath { path: file.to_owned(), err }));
        }
    }
    faults.whole()
}

/// What came of the files of rules that were read last. They are read anew each time, but to make rules of what stands in them takes many times as long, and it is mostly the same.
static MADE: Mutex<Vec<Made>> = Mutex::new(Vec::new());
/// So many are kept, of files that are no longer than this.
const MOST: usize = 32;
const LONGEST: usize = 1 << 15;

/// The rules of one file.
struct Made {
    dir: PathBuf,
    file: PathBuf,
    ignore_case: bool,
    text: String,
    rules: Option<Arc<Gitignore>>,
}

/// The rules made of the same text before. @param dir: the folder that they are for. @param file: where it stands. @param ignore_case: how they were made. @param text: what stands there now. @returns nothing where none were.
fn kept(dir: &Path, file: &Path, ignore_case: bool, text: &str) -> Option<Option<Arc<Gitignore>>> {
    let mut made = MADE.lock().unwrap_or_else(PoisonError::into_inner);
    // @param one: rules that were made.
    let is_it = |one: &Made| one.text == text && one.ignore_case == ignore_case && one.file == file && one.dir == dir;
    let at = made.iter().rposition(is_it)?;
    made[at..].rotate_left(1);
    made.last().map(|one| one.rules.clone())
}

/// Keeps what was made of a file, in place of what was asked for longest ago. @param one: the rules.
fn keep(one: Made) {
    if one.text.len() > LONGEST {
        return;
    }
    let mut made = MADE.lock().unwrap_or_else(PoisonError::into_inner);
    made.retain(|other| (&other.file, &other.dir, other.ignore_case) != (&one.file, &one.dir, one.ignore_case));
    if made.len() >= MOST {
        made.remove(0);
    }
    made.push(one);
}

/// Which files of rules are in a folder, as far as its list says.
#[derive(Clone, Copy, Default)]
pub(super) struct Signs {
    named: bool,
    dot: bool,
    git: bool,
    repository: bool,
    jj: bool,
}

impl Signs {
    /// Any of them may be there.
    const UNKNOWN: Self = Self { named: true, dot: true, git: true, repository: true, jj: true };

    /// @param name: what is in the folder. @param how: how to walk.
    pub(super) fn see(&mut self, name: &[u8], how: &How) {
        if name.first() != Some(&b'.') && how.named.is_none_or(|named| named.starts_with('.')) {
            return;
        }
        // @param own: a name that counts. @returns whether the system would open this one by it.
        let is = |own: &str| if cfg!(windows) { name.eq_ignore_ascii_case(own.as_bytes()) } else { name == own.as_bytes() };
        self.dot |= is(".ignore");
        self.git |= is(".gitignore");
        self.repository |= is(".git");
        self.jj |= is(".jj");
        self.named |= how.named.is_some_and(is);
    }

    /// Those of a folder above. Windows is asked once for all names that begin with a dot, as to look for each takes it as long. @param dir: the folder. @param how: how to walk.
    #[cfg(windows)]
    fn above(dir: &Path, how: &How) -> Self {
        use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
        use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, WIN32_FIND_DATAW,
        };
        if how.named.is_some_and(|named| !named.starts_with('.')) {
            return Self::UNKNOWN;
        }
        let pattern: Vec<u16> = dir.join(".*").as_os_str().encode_wide().chain([0]).collect();
        let mut found = WIN32_FIND_DATAW::default();
        let place = (&raw mut found).cast();
        // SAFETY: the pattern ends with a 0, and there is room for the answer.
        let search = unsafe { FindFirstFileExW(pattern.as_ptr(), FindExInfoBasic, place, FindExSearchNameMatch, std::ptr::null(), 0) };
        if search == INVALID_HANDLE_VALUE {
            let is_none = io::Error::last_os_error().raw_os_error() == Some(ERROR_FILE_NOT_FOUND.cast_signed());
            return if is_none { Self::default() } else { Self::UNKNOWN };
        }
        let mut signs = Self::default();
        loop {
            let name = found.cFileName.split(|unit| *unit == 0).next().unwrap_or_default();
            signs.see(std::ffi::OsString::from_wide(name).as_encoded_bytes(), how);
            // SAFETY: the search is open, and there is room for the answer.
            if unsafe { FindNextFileW(search, &raw mut found) } == 0 {
                break;
            }
        }
        // SAFETY: nothing uses the search after this.
        unsafe { FindClose(search) };
        signs
    }

    /// Those of a folder above, which are as quickly looked for one by one. @param _dir: the folder. @param _how: how to walk.
    #[cfg(not(windows))]
    const fn above(_dir: &Path, _how: &How) -> Self {
        Self::UNKNOWN
    }

    /// Whether there are none.
    const fn is_empty(self) -> bool {
        !(self.named || self.dot || self.git || self.repository || self.jj)
    }
}

/// How many kinds of files of rules there are in folders, and which of them are git's, the last ones.
const KINDS: usize = 4;
const GIT: usize = 2;

/// The rules in one folder.
struct Level {
    outer: Option<Arc<Level>>,
    /// By kind, those first that count first.
    own: [Option<Arc<Gitignore>>; KINDS],
    has_git: bool,
    /// Whether it is above the folder that is walked.
    is_above: bool,
}

/// What all folders of a walk have in common.
pub(super) struct Common<'a> {
    pub(super) how: &'a How,
    /// The folder that is walked, and where it really is: that is what the rules above it are for.
    root: &'a Path,
    real: Option<PathBuf>,
    /// The rules in the folder that is walked, if they are known already.
    own: Option<Arc<Level>>,
    /// The user's own rules, read once a repository is there that they count in.
    global: OnceLock<Option<Arc<Gitignore>>>,
}

/// What the rules in and above a folder come from besides the files that hold them.
#[derive(Clone, PartialEq, Eq)]
struct Ground {
    root: PathBuf,
    cwd: PathBuf,
    named: Option<&'static str>,
    /// Those of [`How`], in its order.
    flags: [bool; 7],
}

/// The rules in and above a folder, and the user's own.
#[derive(Clone, Default)]
struct Above {
    real: Option<PathBuf>,
    level: Option<Arc<Level>>,
    own: Option<Arc<Level>>,
    global: Option<Option<Arc<Gitignore>>>,
    fault: Option<Error>,
}

/// These for the folders that were walked last.
static GROUNDS: Mutex<Vec<Memo<Ground, Above>>> = Mutex::new(Vec::new());

impl Above {
    /// Reads the rules above a folder. @param how: how to walk. @param root: the folder.
    fn read(how: &How, root: &Path) -> Self {
        let real = root.canonicalize().ok();
        let mut faults = Faults::default();
        let mut level = None;
        for above in real.iter().flat_map(|real| real.ancestors().skip(1)).collect::<Vec<_>>().into_iter().rev() {
            let (mut next, fault) = Level::read(how, above, Signs::above(above, how), level.as_ref());
            faults.add(fault);
            next.is_above = true;
            next.has_git &= how.git;
            level = Some(Arc::new(next));
        }
        Self { real, level, own: None, global: None, fault: faults.whole() }
    }

    /// The same with those in the folder and the user's own, unless they are known and still so. @param how: how to walk. @param root: the folder.
    fn known(how: &How, root: &Path) -> Self {
        if how.named.is_some_and(|named| !named.starts_with('.')) {
            return Self::read(how, root);
        }
        let flags = [how.dot, how.parents, how.git, how.exclude, how.global, how.ignore_case, how.require_git];
        let ground = Ground { root: root.to_owned(), cwd: how.cwd.clone(), named: how.named, flags };
        let folders = || root.canonicalize().map_or_else(|_| Vec::new(), |real| real.ancestors().map(Path::to_owned).collect());
        // @returns the files that count, whether they are there or not.
        let files = || {
            let folders: Vec<PathBuf> = folders();
            let names = [".ignore", ".gitignore", ".git", ".git/info/exclude", ".jj"].into_iter().chain(how.named);
            let mut files: Vec<_> = names.flat_map(|name| folders.iter().map(move |folder| folder.join(name))).collect();
            files.push(root.to_owned());
            if how.global {
                files.extend(settings());
            }
            files
        };
        // @param is_kept: whether they are wanted for longer. @returns them, and whether they may be kept: not where something is wrong with them, nor where `.git` is a file that names another folder.
        let make = |is_kept: bool| {
            let mut all = Self::read(how, root);
            if !is_kept {
                return (all, false);
            }
            let (own, fault) = Level::read(how, root, Signs::UNKNOWN, all.level.as_ref());
            let is_plain = !folders().iter().any(|folder| folder.join(".git").is_file());
            let is_lasting = is_plain && all.fault.is_none() && fault.is_none();
            if is_lasting {
                all.own = Some(Arc::new(own));
                all.global = how.global.then(|| how.global());
            }
            (all, is_lasting)
        };
        remembered(&GROUNDS, ground, files, make)
    }
}

/// The files that git's own settings may say in which file the user's rules are, and that file, wherever they are given: as the `ignore` crate looks for them.
fn settings() -> Vec<PathBuf> {
    // @param name: a variable. @returns the path that it holds.
    let given = |name: &str| std::env::var_os(name).filter(|path| !path.is_empty()).map(PathBuf::from);
    let home = std::env::home_dir();
    let own = given("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|home| home.join(".config")));
    let system = given("GIT_CONFIG_SYSTEM").unwrap_or_else(|| PathBuf::from("/etc/gitconfig"));
    let files = [given("GIT_CONFIG_GLOBAL"), home.map(|home| home.join(".gitconfig")), own.map(|own| own.join("git/config")), Some(system)];
    files.into_iter().flatten().chain(gitconfig_excludes_path()).map(|file| std::path::absolute(&file).unwrap_or(file)).collect()
}

/// Rules that count for what is in a folder, those first that count first; the flag says of which they come from above the walk.
pub(super) struct Rules {
    level: Option<Arc<Level>>,
    all: Vec<(Arc<Gitignore>, bool)>,
}

impl<'a> Common<'a> {
    /// Reads the rules above a folder. @param how: how to walk. @param root: the folder. @returns with them, and with what is wrong with their files.
    pub(super) fn new(how: &'a How, root: &'a Path) -> (Self, Rules, Option<Error>) {
        let is_deaf = !(how.parents || how.git || how.exclude || how.global);
        let Above { real, level, own, global, fault } = if is_deaf { Above::default() } else { Above::known(how, root) };
        let common = Self { how, root, real, own, global: global.map_or_else(OnceLock::new, OnceLock::from) };
        let rules = common.rules(level);
        (common, rules, fault)
    }

    /// The user's own rules, if there are any.
    fn global(&self) -> Option<&Arc<Gitignore>> {
        self.global.get_or_init(|| self.how.global.then(|| self.how.global()).flatten()).as_ref()
    }

    /// The rules in a folder and in those around it, in one row. @param level: the folder's.
    fn rules(&self, level: Option<Arc<Level>>) -> Rules {
        // @returns the folder's own and those around it, from the inside.
        let around = || std::iter::successors(level.as_ref(), |level| level.outer.as_ref());
        let has_git = !self.how.require_git || around().any(|level| level.has_git);
        let mut all = Vec::new();
        for kind in 0..KINDS {
            let mut is_over = kind >= GIT && !has_git;
            for level in around().take_while(|level| !level.is_above || self.how.parents) {
                if is_over {
                    break;
                }
                all.extend(level.own[kind].iter().map(|rules| (Arc::clone(rules), level.is_above)));
                is_over = kind >= GIT && level.has_git;
            }
        }
        if has_git {
            all.extend(self.global().map(|rules| (Arc::clone(rules), false)));
        }
        all.extend(self.how.given.iter().rev().map(|(_, rules)| (Arc::clone(rules), false)));
        Rules { level, all }
    }

    /// The rules for what is in a folder. @param outer: those for the folder itself. @param dir: where it is. @param signs: which files of rules it has. @returns them, and what is wrong with the files; no rules if they are the same.
    pub(super) fn below(&self, outer: &Rules, dir: &Path, signs: Signs) -> (Option<Rules>, Option<Error>) {
        if signs.is_empty() {
            return (None, None);
        }
        if let Some(own) = self.own.as_ref().filter(|_| dir == self.root) {
            return (Some(self.rules(Some(Arc::clone(own)))), None);
        }
        let (level, fault) = Level::read(self.how, dir, signs, outer.level.as_ref());
        (Some(self.rules(Some(Arc::new(level)))), fault)
    }

    /// Whether rules leave something out. @param rules: those for the folder that it is in. @param path: where it is. @param is_dir: whether it is a folder. @param is_hidden: whether it is hidden.
    pub(super) fn leave_out(&self, rules: &Rules, path: &Path, is_dir: bool, is_hidden: bool) -> bool {
        match self.how.globs.matched(path, is_dir) {
            Match::Ignore(_) => return true,
            Match::Whitelist(_) => return false,
            Match::None => {}
        }
        let mut is_kept = false;
        let mut real = None;
        for (one, is_above) in &rules.all {
            let path = match &self.real {
                Some(root) if *is_above => real.get_or_insert_with(|| root.join(path.strip_prefix(self.root).unwrap_or(path))),
                _ => path,
            };
            match one.matched(path, is_dir) {
                Match::Ignore(_) => return true,
                Match::Whitelist(_) => {
                    is_kept = true;
                    break;
                }
                Match::None => {}
            }
        }
        match self.how.types.matched(path, is_dir) {
            Match::Ignore(_) => return true,
            Match::Whitelist(_) => is_kept = true,
            Match::None => {}
        }
        is_hidden && self.how.hidden && !is_kept
    }
}

impl Level {
    /// Reads the rules in one folder. @param how: how to walk. @param dir: the folder. @param signs: which files it has. @param outer: the folder around it. @returns them, and what is wrong with the files.
    fn read(how: &How, dir: &Path, signs: Signs, outer: Option<&Arc<Self>>) -> (Self, Option<Error>) {
        let is_watchful = how.require_git && (how.git || how.exclude);
        let git = dir.join(".git");
        let kind = if (is_watchful || how.exclude) && signs.repository { git.metadata().ok().map(|data| data.file_type()) } else { None };
        let has_git = is_watchful && (kind.is_some() || (signs.jj && dir.join(".jj").exists()));
        let mut faults = Faults::default();
        // @param is_wanted: whether to read it. @param name: a file in the folder. @returns its rules.
        let mut one = |is_wanted: bool, name: &str| is_wanted.then(|| how.read(dir, &dir.join(name), &mut faults)).flatten();
        let named = how.named.and_then(|name| one(signs.named, name));
        let own = [named, one(how.dot && signs.dot, ".ignore"), one(how.git && signs.git, ".gitignore"), None];
        let mut level = Self { outer: outer.cloned(), own, has_git, is_above: false };
        if how.exclude && signs.repository {
            match repository(&git, kind) {
                Ok(git) => level.own[KINDS - 1] = how.read(dir, &git.join("info/exclude"), &mut faults),
                Err(fault) => faults.add(fault),
            }
        }
        (level, faults.whole())
    }
}

/// Where a repository keeps what all its work trees share. @param git: its `.git`. @param kind: whether that is a folder or a file, if it is there. @returns nothing where that is not known, with what is wrong if something is.
fn repository(git: &Path, kind: Option<FileType>) -> Result<PathBuf, Option<Error>> {
    // @param file: what cannot be read. @param err: why.
    let fault = |file: &Path, err: io::Error| Some(Error::WithPath { path: file.to_owned(), err: Box::new(Error::Io(err)) });
    // @param file: an open file. @returns its first line, if it has one.
    let first = |file: File| BufReader::new(file).lines().next();
    if !kind.is_some_and(|kind| kind.is_file()) {
        return Ok(git.to_owned());
    }
    let line = first(File::open(git).map_err(|e| fault(git, e))?).ok_or(None)?.map_err(|e| fault(git, e))?;
    let own = PathBuf::from(line.strip_prefix("gitdir: ").ok_or(None)?);
    let common = own.join("commondir");
    let line = first(fs::File::open(&common).map_err(|_| None)?).ok_or(None)?.map_err(|e| fault(&common, e))?;
    Ok(if line.starts_with('.') { own.join(line) } else { PathBuf::from(line) })
}
