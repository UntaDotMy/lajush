//! Path cache

use crate::keyed::Keyed;
use std::path::{Path, PathBuf};

/// Where the shell found programs, by name, so that it needn't search for them again.
#[derive(Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PathCache {
    /// The programs.
    programs: Keyed<Program>,
    /// The value of `PATH` they were found with: another one leads to others.
    search_path: String,
    /// Whether there has ever been one.
    is_used: bool,
}

/// A program in the cache.
#[derive(Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct Program {
    path: PathBuf,
    /// How often it was run.
    hits: u64,
}

/// How many buckets bash's table of programs has at first.
const BUCKETS: usize = 256;

impl Default for PathCache {
    fn default() -> Self {
        Self {
            programs: Keyed::with_buckets(BUCKETS),
            search_path: String::new(),
            is_used: false,
        }
    }
}

impl PathCache {
    /// Returns whether a program has ever been in the cache.
    pub const fn is_used(&self) -> bool {
        self.is_used
    }

    /// Clears all elements from the cache.
    pub fn reset(&mut self) {
        self.programs.clear();
    }

    /// Returns whether what the cache holds was found with the given `PATH`.
    ///
    /// # Arguments
    ///
    /// * `search_path` - The value of `PATH`.
    pub(crate) fn is_for(&self, search_path: &str) -> bool {
        self.search_path == search_path
    }

    /// Forgets what was found with another `PATH` than the given one.
    ///
    /// # Arguments
    ///
    /// * `search_path` - The value of `PATH`.
    pub(crate) fn follow(&mut self, search_path: &str) {
        if !self.is_for(search_path) {
            self.reset();
            search_path.clone_into(&mut self.search_path);
        }
    }

    /// Returns the path associated with the given name.
    ///
    /// # Arguments
    ///
    /// * `name` - The name to lookup.
    pub fn get<S: AsRef<str>>(&self, name: S) -> Option<PathBuf> {
        let program = self.programs.get(name.as_ref())?;
        Some(program.path.clone())
    }

    /// Returns the programs, in the order in which bash lists them: the name and path of each, and how often it was run.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Path, u64)> {
        let programs = self.programs.iter();
        programs.map(|(name, program)| (name.as_str(), program.path.as_path(), program.hits))
    }

    /// Sets the path associated with the given name.
    ///
    /// # Arguments
    ///
    /// * `name` - The name to set.
    /// * `path` - The path to associate with the name.
    pub fn set<T: Into<String>>(&mut self, name: T, path: PathBuf) {
        self.programs.insert(name.into(), Program { path, hits: 0 });
        self.is_used = true;
    }

    /// Notes that a program is run.
    ///
    /// # Arguments
    ///
    /// * `name` - Its name.
    pub(crate) fn count_run(&mut self, name: &str) {
        if let Some(program) = self.programs.get_mut(name) {
            program.hits = program.hits.saturating_add(1);
        }
    }

    /// Returns the elements of `BASH_CMDS`.
    pub(crate) fn to_elements(&self) -> Keyed {
        let mut elements = Keyed::with_buckets(self.programs.buckets());
        elements.extend(self.iter().map(|(name, path, _)| {
            let path = crate::rawbytes::path_text(path);
            (name.to_owned(), path.into_owned())
        }));
        elements
    }

    /// Removes the path associated with the given name, if there is one.
    /// Returns whether or not an entry was removed.
    ///
    /// # Arguments
    ///
    /// * `name` - The name to remove.
    pub fn unset<S: AsRef<str>>(&mut self, name: S) -> bool {
        self.programs.remove(name.as_ref()).is_some()
    }
}
