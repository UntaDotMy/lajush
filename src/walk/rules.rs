//! What a walk leaves out: the rules of ripgrep's own `ignore` crate, read and matched by its parts, in a form that several threads share and that costs nothing in folders without rules.

use std::fs::{self, File, FileType};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::overrides::Override;
use ignore::types::Types;
use ignore::{Error, Match, WalkBuilder};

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

    /// Reads one file of rules. @param dir: the folder that they are for. @param file: the file. @param faults: gets what is wrong with it. @returns the rules, if there are any.
    fn read(&self, dir: &Path, file: &Path, faults: &mut Faults) -> Option<Arc<Gitignore>> {
        let mut builder = GitignoreBuilder::new(dir);
        let _ = builder.case_insensitive(self.ignore_case);
        faults.add(builder.add(file).filter(|e| !e.is_io()));
        match builder.build() {
            Ok(rules) => (!rules.is_empty()).then(|| Arc::new(rules)),
            Err(e) => {
                faults.add(Some(e));
                None
            }
        }
    }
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
        match name {
            b".ignore" => self.dot = true,
            b".gitignore" => self.git = true,
            b".git" => self.repository = true,
            b".jj" => self.jj = true,
            _ => {}
        }
        self.named |= how.named.is_some_and(|named| named.as_bytes() == name);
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
    global: Option<Arc<Gitignore>>,
}

/// Rules that count for what is in a folder, those first that count first; the flag says of which they come from above the walk.
pub(super) struct Rules {
    level: Option<Arc<Level>>,
    all: Vec<(Arc<Gitignore>, bool)>,
}

impl<'a> Common<'a> {
    /// Reads the rules above a folder. @param how: how to walk. @param root: the folder. @returns with them, and with what is wrong with their files.
    pub(super) fn new(how: &'a How, root: &'a Path) -> (Self, Rules, Option<Error>) {
        let mut builder = GitignoreBuilder::new(&how.cwd);
        let _ = builder.case_insensitive(how.ignore_case);
        let global = how.global.then(|| builder.build_global().0).filter(|rules| !rules.is_empty()).map(Arc::new);
        let is_deaf = !(how.parents || how.git || how.exclude || how.global);
        let real = if is_deaf { None } else { root.canonicalize().ok() };
        let mut faults = Faults::default();
        let mut level = None;
        for above in real.iter().flat_map(|real| real.ancestors().skip(1)).collect::<Vec<_>>().into_iter().rev() {
            let (mut next, fault) = Level::read(how, above, Signs::UNKNOWN, level.as_ref());
            faults.add(fault);
            next.is_above = true;
            next.has_git &= how.git;
            level = Some(Arc::new(next));
        }
        let common = Self { how, root, real, global };
        let rules = common.rules(level);
        (common, rules, faults.whole())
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
        all.extend(self.global.iter().filter(|_| has_git).map(|rules| (Arc::clone(rules), false)));
        all.extend(self.how.given.iter().rev().map(|(_, rules)| (Arc::clone(rules), false)));
        Rules { level, all }
    }

    /// The rules for what is in a folder. @param outer: those for the folder itself. @param dir: where it is. @param signs: which files of rules it has. @returns them, and what is wrong with the files; no rules if they are the same.
    pub(super) fn below(&self, outer: &Rules, dir: &Path, signs: Signs) -> (Option<Rules>, Option<Error>) {
        if signs.is_empty() {
            return (None, None);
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
