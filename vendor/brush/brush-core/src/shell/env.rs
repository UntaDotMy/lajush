//! Environment support for shell.

use std::borrow::Cow;

use crate::env::IGNORED_FILES_VARIABLE;
use crate::{ShellVariable, error, patterns, rawbytes};

/// The files that no pattern stands for, as `GLOBIGNORE` names them.
#[derive(Clone, Default)]
pub(crate) struct IgnoredFiles {
    /// The variable's text when it was last looked at.
    list: Option<String>,
    /// The patterns in it, if it was assigned by this shell.
    patterns: Vec<String>,
}

/// Whether the locale is one where every byte is a character: `C`, `POSIX`, or one whose
/// character set is named and isn't UTF-8.
///
/// # Arguments
///
/// * `variable` - Gives a variable's text by its name.
fn locale_counts_bytes<'a>(variable: impl Fn(&str) -> Option<Cow<'a, str>>) -> bool {
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .filter_map(|name| variable(name))
        .find(|locale| !locale.is_empty());
    locale.is_some_and(|locale| match locale.split_once('.') {
        Some((_, set)) => {
            let set = set.split('@').next().unwrap_or_default();
            !set.eq_ignore_ascii_case("utf-8") && !set.eq_ignore_ascii_case("utf8")
        }
        None => matches!(&*locale, "C" | "POSIX"),
    })
}

impl<SE: crate::extensions::ShellExtensions> crate::Shell<SE> {
    /// Tries to retrieve a variable from the shell's environment, converting it into its
    /// string form.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to retrieve.
    pub fn env_str(&self, name: &str) -> Option<Cow<'_, str>> {
        self.env.get_str(name, self)
    }

    /// The time zone that local times are in: the one an exported `TZ` names, else the system's.
    pub fn time_zone(&self) -> jiff::tz::TimeZone {
        let Some(value) = self.exported_str("TZ") else {
            return crate::strftime::system_zone();
        };
        crate::strftime::zone_named(&value)
    }

    /// A variable's text as a program started here would get it: nothing for one that isn't exported.
    /// @param name: the variable.
    pub fn exported_str(&self, name: &str) -> Option<Cow<'_, str>> {
        let variable = self
            .env_var(name)
            .filter(|variable| variable.is_exported())?;
        Some(variable.value().to_cow_str(self))
    }

    /// Has the shell go by the variables that steer it, which any command may have changed: POSIX
    /// mode is on while `POSIXLY_CORRECT` is set, and `GLOBIGNORE` names files that no pattern
    /// stands for.
    pub(crate) fn follow_variables(&mut self) {
        self.options.follow_posix(self.env.asks_for_posix());
        if self.env.may_ignore_files() {
            self.follow_ignored_files();
        }
    }

    /// Has patterns leave out what `GLOBIGNORE` says, if that has changed. With it hidden files
    /// are meant by any pattern, and without it only by one that starts with a dot.
    fn follow_ignored_files(&mut self) {
        let list = self.env_str(IGNORED_FILES_VARIABLE).map(Cow::into_owned);
        if list == self.ignored_files.list {
            return;
        }
        let patterns = list.as_deref().map(patterns::split_list);
        if patterns
            .as_ref()
            .is_none_or(|patterns| !patterns.is_empty())
        {
            self.options.glob_matches_dotfiles = patterns.is_some();
        }
        self.ignored_files = IgnoredFiles {
            list,
            patterns: patterns.unwrap_or_default(),
        };
    }

    /// Takes `GLOBIGNORE` as it is for no change: a value that came with the environment is of no
    /// meaning until it's assigned.
    pub(crate) fn note_ignored_files(&mut self) {
        self.ignored_files.list = self.env_str(IGNORED_FILES_VARIABLE).map(Cow::into_owned);
    }

    /// Unsets a variable as `unset` does; returns whether there was one.
    ///
    /// # Arguments
    ///
    /// * `name` - Its name.
    pub fn unset_variable(&mut self, name: &str) -> Result<bool, error::Error> {
        let keeps_places = self.options.localvar_unset;
        Ok(self.env.unset_as(name, keeps_places)?.is_some())
    }

    /// What decides which file names a pattern stands for.
    pub(crate) fn file_name_options(&self) -> patterns::FilenameExpansionOptions {
        patterns::FilenameExpansionOptions {
            takes_hidden: self.options.glob_matches_dotfiles,
            counts_bytes: self.counts_bytes(),
            goes_deep: self.options.enable_star_star_glob,
            shows_dots: !self.options.glob_skip_dots,
            ignored: self.ignored_files.patterns.clone(),
        }
    }

    /// Turns POSIX mode on or off, and `POSIXLY_CORRECT` with it.
    /// @param on: whether it's to be on.
    pub fn set_posix_mode(&mut self, on: bool) -> Result<(), error::Error> {
        self.options.follow_posix(on);
        if self.env.asks_for_posix() == on {
            return Ok(());
        }
        self.env.ask_for_posix(on)
    }

    /// Whether the locale the shell's variables name is one where every byte is a character, as
    /// in `C`. Without any that names one, text is UTF-8.
    pub fn counts_bytes(&self) -> bool {
        locale_counts_bytes(|name| self.env_str(name))
    }

    /// A text with the characters its locale sees in it: a byte each where every byte is one.
    ///
    /// # Arguments
    ///
    /// * `text` - The text.
    pub fn characters<'t>(&self, text: &'t str) -> Cow<'t, str> {
        if text.is_ascii() || !self.counts_bytes() {
            Cow::Borrowed(text)
        } else {
            Cow::Owned(rawbytes::split(text))
        }
    }

    /// Whether a program started here would be in such a locale, going by the variables it gets.
    pub fn programs_count_bytes(&self) -> bool {
        locale_counts_bytes(|name| self.exported_str(name))
    }

    /// Tries to retrieve a variable from the shell's environment.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to retrieve.
    pub fn env_var(&self, name: &str) -> Option<&ShellVariable> {
        self.env.get(name).map(|(_, var)| var)
    }

    /// Tries to set a global variable in the shell's environment.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to add.
    /// * `var` - The variable contents to add.
    pub fn set_env_global(&mut self, name: &str, var: ShellVariable) -> Result<(), error::Error> {
        self.env.set_global(name, var)
    }
}
