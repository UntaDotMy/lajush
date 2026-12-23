//! Environment support for shell.

use std::borrow::Cow;

use crate::{ShellVariable, error, rawbytes};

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

    /// Has POSIX mode be on while `POSIXLY_CORRECT` is set, which any command may have changed.
    pub(crate) fn follow_posix_variable(&mut self) {
        self.options.follow_posix(self.env.asks_for_posix());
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
