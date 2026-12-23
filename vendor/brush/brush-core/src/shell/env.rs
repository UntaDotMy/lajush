//! Environment support for shell.

use std::borrow::Cow;

use crate::{ShellVariable, error};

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

    /// Has POSIX mode be on while `POSIXLY_CORRECT` is set, which any command may have changed.
    pub(crate) fn follow_posix_variable(&mut self) {
        self.options.follow_posix(self.env.asks_for_posix());
    }

    /// Turns POSIX mode on or off, and `POSIXLY_CORRECT` with it.
    /// @param is_on: whether it's to be on.
    pub fn set_posix_mode(&mut self, is_on: bool) -> Result<(), error::Error> {
        self.options.follow_posix(is_on);
        if self.env.asks_for_posix() == is_on {
            return Ok(());
        }
        self.env.ask_for_posix(is_on)
    }

    /// Whether the locale the shell's variables name is the `C` one, where every byte is a
    /// character. Without any that names one, text is UTF-8.
    pub(crate) fn counts_bytes(&self) -> bool {
        ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .filter_map(|name| self.env_str(name))
            .find(|locale| !locale.is_empty())
            .is_some_and(|locale| matches!(&*locale, "C" | "POSIX"))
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
