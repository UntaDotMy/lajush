//! `case`: its value and its patterns.

use brush_parser::ast;

use super::Mode;
use super::glob::Glob;
use super::words::{self, Piece};
use crate::{Shell, extensions};

/// What a `case` looks at, read once.
pub(crate) struct Choice {
    /// What it was read with.
    mode: Mode,
    /// Its text up to the first pattern, as `$BASH_COMMAND` has it.
    pub(crate) text: String,
    /// The value, unless that takes the long way.
    value: Option<Vec<Piece>>,
    /// The patterns of each item, but for those that take the long way.
    patterns: Vec<Vec<Option<Glob>>>,
}

impl Choice {
    /// Returns that of a command, or nothing if the shell's options have changed since it was
    /// read.
    ///
    /// # Arguments
    ///
    /// * `clause` - The command.
    /// * `shell` - The shell.
    pub(crate) fn of<'a>(
        clause: &'a ast::CaseClauseCommand,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> Option<&'a Self> {
        let mode = Mode::of(shell);
        let choice = clause.kept.get_or_init(|| {
            let options = shell.parser_options();
            let glob =
                |pattern: &ast::Word| words::glob(&words::read_text(&pattern.value, &options)?);
            let patterns = clause.cases.iter();
            Self {
                mode,
                text: std::format!("case {} in ", clause.value),
                value: words::read_text(&clause.value.value, &options),
                patterns: patterns
                    .map(|case| case.patterns.iter().map(glob).collect())
                    .collect(),
            }
        });
        choice.filter(|choice| choice.mode == mode)
    }

    /// Returns the value, or nothing if that takes the long way.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    pub(crate) fn value(&self, shell: &Shell<impl extensions::ShellExtensions>) -> Option<String> {
        let mut value = String::new();
        words::append_all(self.value.as_ref()?, &mut value, shell)?;
        Some(value)
    }

    /// Returns whether a pattern matches the value, or nothing if that takes the long way.
    ///
    /// # Arguments
    ///
    /// * `item` - The item that has the pattern.
    /// * `pattern` - The pattern's place there.
    /// * `value` - The value.
    /// * `shell` - The shell.
    pub(crate) fn matches(
        &self,
        item: usize,
        pattern: usize,
        value: &str,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> Option<bool> {
        if shell.options().case_insensitive_conditionals {
            return None;
        }
        self.patterns
            .get(item)?
            .get(pattern)?
            .as_ref()?
            .matches(value)
    }
}
