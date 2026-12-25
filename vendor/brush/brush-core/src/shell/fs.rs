//! Filesystem interaction in the shell.

use std::path::{Component, Path, PathBuf};

use normalize_path::NormalizePath as _;

use crate::rawbytes::{path_text, to_os};
use crate::sys::fs::PathExt as _;
use crate::{
    ExecutionParameters, ShellFd,
    env::{EnvironmentLookup, EnvironmentScope},
    error, openfiles, pathsearch,
    sys::users,
    variables,
};

impl<SE: crate::extensions::ShellExtensions> crate::Shell<SE> {
    /// Sets the shell's current working directory to the given path.
    ///
    /// # Arguments
    ///
    /// * `target_dir` - The path to set as the working directory.
    pub fn set_working_dir(&mut self, target_dir: impl AsRef<Path>) -> Result<(), error::Error> {
        let target_dir = target_dir.as_ref();
        let mut abs_path = written_path_in(self.working_dir(), target_dir);

        let mut dir = self.absolute_path(target_dir);
        // As in bash, the way out of a folder that's gone is the one that was written.
        if !self.working_dir().is_dir() && abs_path.normalize().is_dir() {
            abs_path = abs_path.normalize();
            dir.clone_from(&abs_path);
        }
        let problem = match std::fs::metadata(&dir) {
            Ok(m) if !m.is_dir() => Some(std::io::ErrorKind::NotADirectory.into()),
            Ok(_) if !abs_path.enterable() => Some(std::io::ErrorKind::PermissionDenied.into()),
            Ok(_) => None,
            Err(e) => Some(crate::scripts::unix_error(&dir, e)),
        };
        if let Some(problem) = problem {
            let name = target_dir.to_string_lossy().into_owned();
            let reason = crate::scripts::system_text(&problem);
            return Err(error::ErrorKind::UnusableDirectory(name, reason).into());
        }

        // Normalize the path (but don't canonicalize it).
        let cleaned_path = crate::sys::fs::shell_path(abs_path.normalize());

        let pwd = path_text(&cleaned_path).into_owned();
        self.place = crate::sys::fs::Place::of(&cleaned_path);
        let oldpwd = std::mem::replace(self.working_dir_mut(), cleaned_path);
        let oldpwd = path_text(&oldpwd).into_owned();

        // The shell is there also where a variable can't say so.
        let is_oldpwd_set = self.note_dir("OLDPWD", oldpwd);
        self.note_dir("PWD", pwd)?;
        is_oldpwd_set
    }

    /// Returns what the shell's current working directory is where its path doesn't lead to it any
    /// more.
    pub const fn dir_place(&self) -> &crate::sys::fs::Place {
        &self.place
    }

    /// Sets a variable that has a folder of the shell's.
    ///
    /// # Arguments
    ///
    /// * `name` - The variable's name.
    /// * `dir` - The folder.
    fn note_dir(&mut self, name: &str, dir: String) -> Result<(), error::Error> {
        self.env.update_or_add(
            name,
            variables::ShellValueLiteral::Scalar(dir),
            |_| Ok(()),
            EnvironmentLookup::Anywhere,
            EnvironmentScope::Global,
        )
    }

    /// Tilde-shortens the given string, replacing the user's home directory with a tilde.
    ///
    /// # Arguments
    ///
    /// * `s` - The string to shorten.
    pub fn tilde_shorten(&self, s: String) -> String {
        if let Some(home_dir) = self.home_dir().map(crate::sys::fs::shell_path)
            && let Some(stripped) = s.strip_prefix(home_dir.to_string_lossy().as_ref())
            // Home must match whole path components: /home/user is not a prefix of /home/users.
            && (stripped.is_empty() || stripped.starts_with(std::path::is_separator))
        {
            return format!("~{stripped}");
        }
        s
    }

    /// Returns the shell's current home directory, if available.
    pub(crate) fn home_dir(&self) -> Option<PathBuf> {
        if let Some(home) = self.env.get_str("HOME", self) {
            Some(PathBuf::from(home.to_string()))
        } else {
            // HOME isn't set, so let's sort it out ourselves.
            users::get_current_user_home_dir()
        }
    }

    /// Finds executables with the given name in the shell's current PATH, yielding each match
    /// in search order.
    ///
    /// # Arguments
    ///
    /// * `filename` - The name of the executable to look for.
    pub fn find_executables_in_path<'a>(
        &'a self,
        filename: &'a str,
    ) -> impl Iterator<Item = PathBuf> + 'a {
        let path_var = self.env.get_str("PATH", self).unwrap_or_default();
        let path_var = to_os(&path_var);
        let paths = crate::sys::fs::split_paths(&path_var);

        pathsearch::search_for_executable(self.working_dir(), paths, to_os(filename))
    }

    /// Finds executables in the shell's current default PATH, with filenames matching the
    /// given prefix.
    ///
    /// # Arguments
    ///
    /// * `filename_prefix` - The prefix to match against executable filenames.
    pub fn find_executables_in_path_with_prefix(
        &self,
        filename_prefix: &str,
        case_insensitive: bool,
    ) -> impl Iterator<Item = PathBuf> {
        let path_var = self.env.get_str("PATH", self).unwrap_or_default();
        let paths = crate::sys::fs::split_paths(path_var.as_ref());

        pathsearch::search_for_executable_with_prefix(
            self.working_dir(),
            paths,
            filename_prefix,
            case_insensitive,
        )
    }

    /// Determines whether the given filename is the name of an executable in one of the
    /// directories in the shell's current PATH. If found, returns the path.
    ///
    /// # Arguments
    ///
    /// * `candidate_name` - The name of the file to look for.
    pub fn find_first_executable_in_path<S: AsRef<str>>(
        &self,
        candidate_name: S,
    ) -> Option<PathBuf> {
        let name = candidate_name.as_ref();
        let path_var = self.env.get_str("PATH", self).unwrap_or_default();
        pathsearch::recall(&path_var, name, pathsearch::Wanted::Executable, || {
            self.find_executables_in_path(name).next()
        })
    }

    /// Uses the shell's hash-based path cache to check whether the given filename is the name
    /// of an executable in one of the directories in the shell's current PATH. If found,
    /// ensures the path is in the cache and returns it.
    ///
    /// # Arguments
    ///
    /// * `candidate_name` - The name of the file to look for.
    pub fn find_first_executable_in_path_using_cache<S: AsRef<str>>(
        &mut self,
        candidate_name: S,
    ) -> Option<PathBuf>
    where
        String: From<S>,
    {
        if let Some(cached_path) = self.known_program(candidate_name.as_ref()) {
            Some(cached_path)
        } else if let Some(found_path) = self.find_first_executable_in_path(&candidate_name) {
            self.remember_program(candidate_name.into(), found_path.clone());
            Some(found_path)
        } else {
            None
        }
    }

    /// Resolves a command name by searching the shell's current PATH.
    ///
    /// Unlike [`Self::find_first_executable_in_path`], a non-executable entry in the PATH
    /// resolves as the command; the shell reports it as the command and then fails to run it.
    /// See [`pathsearch::resolve_command`].
    ///
    /// # Arguments
    ///
    /// * `candidate_name` - The name of the command to resolve.
    pub fn resolve_command_in_path<S: AsRef<str>>(&self, candidate_name: S) -> Option<PathBuf> {
        let name = candidate_name.as_ref();
        let path_var = self.env.get_str("PATH", self).unwrap_or_default();
        pathsearch::recall(&path_var, name, pathsearch::Wanted::Command, || {
            let path_var = to_os(&path_var);
            let paths = crate::sys::fs::split_paths(&path_var);
            pathsearch::resolve_command(self.working_dir(), paths, to_os(name))
        })
    }

    /// Finds a script in the folders of the shell's current PATH: the first file of that name
    /// that can be read, whether or not it can be run.
    ///
    /// # Arguments
    ///
    /// * `name` - The script's name.
    pub fn find_script_in_path(&self, name: &str) -> Option<PathBuf> {
        let path_var = self.env.get_str("PATH", self).unwrap_or_default();
        let path_var = to_os(&path_var);
        let paths = crate::sys::fs::split_paths(&path_var);
        pathsearch::find_readable(self.working_dir(), paths, to_os(name))
    }

    /// Returns where the shell found a program before. What it found in the current directory
    /// (`./program`) counts only while it's in the one that is current now.
    ///
    /// # Arguments
    ///
    /// * `name` - The program's name.
    pub fn known_program(&self, name: &str) -> Option<PathBuf> {
        use crate::sys::fs::PathExt as _;
        let path_var = self.env.get_str("PATH", self).unwrap_or_default();
        if !self.program_location_cache.is_for(&path_var) {
            return None;
        }
        let path = self.program_location_cache.get(name)?;
        let is_here = path.starts_with(".") && path.components().count() == 2;
        let is_checked = is_here || self.options.check_hashtable_before_command_exec;
        (!is_checked || self.absolute_path(&path).executable()).then_some(path)
    }

    /// Has the shell remember where it found a program, unless it's told not to (`set +h`).
    ///
    /// # Arguments
    ///
    /// * `name` - The program's name.
    /// * `path` - Where it is.
    fn remember_program(&mut self, name: String, path: PathBuf) {
        if self.options.remember_command_locations {
            self.program_location_cache_mut().set(name, path);
        }
    }

    /// Like [`Self::resolve_command_in_path`], but consults the shell's hash-based path cache
    /// first and caches whatever a search turns up.
    ///
    /// # Arguments
    ///
    /// * `candidate_name` - The name of the command to resolve.
    pub fn resolve_command_in_path_using_cache<S: AsRef<str>>(
        &mut self,
        candidate_name: S,
    ) -> Option<PathBuf>
    where
        String: From<S>,
    {
        if let Some(cached_path) = self.known_program(candidate_name.as_ref()) {
            return Some(cached_path);
        }

        let found_path = self.resolve_command_in_path(candidate_name.as_ref())?;
        self.remember_program(candidate_name.into(), found_path.clone());

        Some(found_path)
    }

    /// Resolves the name of an external command to the program to run, as running
    /// the command would: a name with a path separator is a path, relative to the
    /// working directory; any other is looked up in `PATH`, as
    /// [`Self::resolve_command_in_path_using_cache`] does.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the command.
    pub fn resolve_external_command(&mut self, name: &str) -> Option<PathBuf> {
        if crate::sys::fs::contains_path_separator(name) {
            let name = to_os(name);
            let path = Path::new(&name);
            let path = crate::sys::fs::msys_drive_path(path).unwrap_or_else(|| path.to_path_buf());
            Some(crate::sys::fs::resolve_executable_path(
                path,
                self.working_dir(),
            ))
        } else {
            let path = self.resolve_command_in_path_using_cache(name);
            self.program_location_cache.count_run(name);
            path
        }
    }

    /// Gets the absolute form of the given path.
    ///
    /// # Arguments
    ///
    /// * `path` - The path to get the absolute form of.
    pub fn absolute_path(&self, path: impl AsRef<Path>) -> PathBuf {
        path_in(self.working_dir(), path.as_ref())
    }

    /// Gets the absolute form of a path that a command names, as [`Self::absolute_path`] does. One
    /// that names an open file, such as `/dev/stdin`, is that of what the command has open there:
    /// for the system it would be what this process has.
    ///
    /// # Arguments
    ///
    /// * `path` - The path to get the absolute form of.
    /// * `params` - The parameters of the command.
    pub fn absolute_path_for(
        &self,
        path: impl AsRef<Path>,
        params: &ExecutionParameters,
    ) -> PathBuf {
        let path = self.absolute_path(path);
        match descriptor_in(&path).map(|fd| params.try_fd(self, fd)) {
            None => path,
            Some(None) => PathBuf::from("/dev/fd/-1"),
            Some(Some(file)) => crate::sys::fs::path_of_open_file(&file).unwrap_or(path),
        }
    }

    /// Opens the given file, using the context of this shell and the provided execution parameters.
    /// Where the path names a regular file that is open already, that is opened anew, as Linux does
    /// it: it's read from its start, or cut off if it's to be written anew.
    ///
    /// # Arguments
    ///
    /// * `options` - The options to use opening the file.
    /// * `path` - The path to the file to open; may be relative to the shell's working directory.
    /// * `params` - Execution parameters.
    pub(crate) fn open_file(
        &self,
        options: &std::fs::OpenOptions,
        path: impl AsRef<Path>,
        params: &ExecutionParameters,
    ) -> Result<openfiles::OpenFile, std::io::Error> {
        // Give platform-specific code a chance to handle special files
        // (e.g. /dev/null on Windows, which needs to open NUL instead).
        // This is checked before absolute_path so that paths like /dev/null
        // are intercepted on platforms where they aren't valid native paths.
        if let Some(result) = crate::sys::fs::try_open_special_file(path.as_ref()) {
            return result.map(openfiles::OpenFile::from);
        }

        let path_to_open = self.absolute_path_for(path.as_ref(), params);

        // See if this is a reference to a file descriptor. These paths should
        // reflect the shell's current execution fds, which can differ from the
        // host process fds after redirections like here-docs.
        if let Some(open_file) = params.named(self, path.as_ref())
            && !open_file.is_regular_file()
        {
            return Ok(open_file);
        }

        let file = self.limits.with_file_mask(|| options.open(&path_to_open));
        let file = file.map_err(|e| crate::scripts::open_error(&path_to_open, e))?;
        Ok(file.into())
    }

    /// Replaces the shell's currently configured open files with the given set.
    /// Typically only used by exec-like builtins.
    ///
    /// # Arguments
    ///
    /// * `open_files` - The new set of open files to use.
    pub fn replace_open_files(
        &mut self,
        open_fds: impl Iterator<Item = (ShellFd, openfiles::OpenFile)>,
    ) {
        self.open_files = openfiles::OpenFiles::from(open_fds);
    }

    /// Keeps a file open in the shell itself.
    ///
    /// # Arguments
    ///
    /// * `fd` - The descriptor it gets.
    /// * `file` - The file.
    pub(crate) fn keep_open_file(&mut self, fd: ShellFd, file: openfiles::OpenFile) {
        self.open_files.set_fd(fd, file);
    }

    pub(crate) const fn persistent_open_files(&self) -> &openfiles::OpenFiles {
        &self.open_files
    }
}

/// Returns the descriptor that an absolute path names: `/dev/stdin`, `/dev/stdout`, `/dev/stderr`,
/// `/dev/fd/3` or, as Linux also has it, `/proc/self/fd/3`. On Windows a drive may stand before it.
///
/// # Arguments
///
/// * `path` - The path.
pub fn descriptor_in(path: &Path) -> Option<ShellFd> {
    let mut parts = path.components();
    if !parts.any(|part| part == Component::RootDir) {
        return None;
    }
    let mut names = parts.map(|part| match part {
        Component::Normal(name) => name.to_str().unwrap_or_default(),
        _ => "",
    });
    let number = match (names.next()?, names.next()?, names.next()) {
        ("dev", "stdin", None) => return Some(openfiles::OpenFiles::STDIN_FD),
        ("dev", "stdout", None) => return Some(openfiles::OpenFiles::STDOUT_FD),
        ("dev", "stderr", None) => return Some(openfiles::OpenFiles::STDERR_FD),
        ("dev", "fd", Some(number)) => number,
        ("proc", "self", Some("fd")) => names.next()?,
        _ => return None,
    };
    let is_number = number.bytes().all(|b| b.is_ascii_digit());
    let is_written_so = number == "0" || !number.starts_with('0');
    if is_number && is_written_so && names.next().is_none() {
        number.parse().ok()
    } else {
        None
    }
}

/// Returns the file that a path written in a script or an argument names, for a command that runs
/// in the given directory. An empty path stays empty.
///
/// # Arguments
///
/// * `dir` - The directory.
/// * `path` - The path as written.
pub fn path_in(dir: &Path, path: &Path) -> PathBuf {
    crate::sys::fs::with_real_parents(dir, written_path_in(dir, path))
}

/// Returns the absolute form of a path as written, with each `..` still in it.
///
/// # Arguments
///
/// * `dir` - The directory that a relative path starts from.
/// * `path` - The path as written.
fn written_path_in(dir: &Path, path: &Path) -> PathBuf {
    let text = path.to_str().map(to_os);
    let path = text.as_deref().map_or(path, Path::new);
    if let Some(drive_path) = crate::sys::fs::msys_drive_path(path) {
        drive_path
    } else if path.as_os_str().is_empty() || path.is_absolute() {
        path.to_owned()
    } else {
        dir.join(path)
    }
}
