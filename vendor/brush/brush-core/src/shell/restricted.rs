//! The restricted shell, as `bash -r` and `set -r` have it.

use crate::{
    Shell, ShellVariable, error, extensions,
    variables::{ShellValue, ShellValueUnsetType},
};

/// The variables that a restricted shell can't change.
const KEPT: [&str; 5] = ["PATH", "SHELL", "ENV", "BASH_ENV", "HISTFILE"];

impl<SE: extensions::ShellExtensions> Shell<SE> {
    /// Restricts the shell for good: it stays in its directory, writes to no file by itself, runs
    /// only what its `PATH` leads to, and can't change that.
    pub fn restrict(&mut self) -> Result<(), error::Error> {
        self.options.restricted_shell = true;
        for name in KEPT {
            if let Some((_, variable)) = self.env.get_mut(name) {
                variable.set_readonly();
                continue;
            }
            let mut variable = ShellVariable::new(ShellValue::Unset(ShellValueUnsetType::Untyped));
            variable.set_readonly();
            self.env.set_global(name, variable)?;
        }
        Ok(())
    }

    /// Returns why a restricted shell opens no file to write to, if this is one.
    ///
    /// # Arguments
    ///
    /// * `path` - The file, as written.
    pub(crate) fn check_output_to(&self, path: &str) -> Result<(), error::Error> {
        if !self.options.restricted_shell {
            return Ok(());
        }
        let reason = "restricted: cannot redirect output".to_owned();
        Err(error::ErrorKind::RedirectionFailure(path.to_owned(), reason).into())
    }
}
