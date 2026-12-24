//! Init script support for shells.

use std::{
    ops::ControlFlow,
    path::{Path, PathBuf},
};

use crate::{ExecutionResult, Shell, error, extensions, interp};

/// Behavior for loading profile files.
#[derive(Default)]
pub enum ProfileLoadBehavior {
    /// Load the default profile files.
    #[default]
    LoadDefault,
    /// Skip loading profile files.
    Skip,
}

impl ProfileLoadBehavior {
    /// Returns whether profile loading should be skipped.
    pub const fn skip(&self) -> bool {
        matches!(self, Self::Skip)
    }
}

/// Behavior for loading rc files.
#[derive(Default)]
pub enum RcLoadBehavior {
    /// Load the default rc files.
    #[default]
    LoadDefault,
    /// Load a custom rc file; do not load defaults.
    LoadCustom(PathBuf),
    /// Skip loading rc files.
    Skip,
}

impl RcLoadBehavior {
    /// Returns whether rc loading should be skipped.
    pub const fn skip(&self) -> bool {
        matches!(self, Self::Skip)
    }
}

impl<SE: extensions::ShellExtensions> Shell<SE> {
    /// Runs the files that a shell reads when it starts, as bash does: a login shell the system's
    /// profile and the first of `~/.bash_profile`, `~/.bash_login` and `~/.profile` that can be
    /// read (`sh` the last one alone), any other interactive shell the system's rc file and
    /// `~/.bashrc`, one that is `sh` or in POSIX mode the file that `ENV` names, and a shell that
    /// isn't interactive the one that `BASH_ENV` names, which it then doesn't read again. Returns
    /// a result only if one of them ended the shell.
    ///
    /// # Arguments
    ///
    /// * `profile_behavior` - Behavior for loading profile files.
    /// * `rc_behavior` - Behavior for loading rc files.
    pub async fn load_config(
        &mut self,
        profile_behavior: &ProfileLoadBehavior,
        rc_behavior: &RcLoadBehavior,
    ) -> Result<Option<ExecutionResult>, error::Error> {
        let signals = std::sync::Arc::clone(self.signals());
        self.is_starting = true;
        let files = Box::pin(async {
            let files = self.load_config_files(profile_behavior, rc_behavior);
            Ok(match files.await? {
                ControlFlow::Break(result) => result,
                ControlFlow::Continue(()) => ExecutionResult::success(),
            })
        });
        let result = signals.run(files).await;
        self.is_starting = false;
        let result = result?;
        if self.take_interrupt() {
            return Ok(None);
        }
        Ok((result.is_exit() || signals.ending().is_some()).then_some(result))
    }

    async fn load_config_files(
        &mut self,
        profile_behavior: &ProfileLoadBehavior,
        rc_behavior: &RcLoadBehavior,
    ) -> Result<ControlFlow<ExecutionResult>, error::Error> {
        let mut params = self.default_exec_params();
        params.stay_in_process_group();
        let options = &self.options;
        let is_sh = options.sh_mode || !options.reads_env_file;
        let is_posix = options.posix_mode;
        let is_login = options.login_shell;

        if is_login && !is_posix && !profile_behavior.skip() {
            if let Some(system_profile) = crate::sys::fs::get_system_profile_path() {
                let ran = self.source_if_readable(system_profile, &params).await;
                if let ControlFlow::Break(result) = ran {
                    return Ok(ControlFlow::Break(result));
                }
            }
            let names: &[&str] = if is_sh {
                &[".profile"]
            } else {
                &[".bash_profile", ".bash_login", ".profile"]
            };
            for name in names {
                match self.source_from_home(name, &params).await {
                    ControlFlow::Break(result) => return Ok(ControlFlow::Break(result)),
                    ControlFlow::Continue(true) => break,
                    ControlFlow::Continue(false) => (),
                }
            }
        }

        if !self.options.interactive {
            let ended = self.run_env_file(&params).await?;
            self.options.reads_env_file = false;
            return Ok(ended.map_or(ControlFlow::Continue(()), ControlFlow::Break));
        }
        if is_sh || is_posix {
            if !self.options.real_effective_uid_mismatch
                && let Some(result) = self.run_file_named_by("ENV", &params).await?
            {
                return Ok(ControlFlow::Break(result));
            }
            return Ok(ControlFlow::Continue(()));
        }
        if is_login {
            return Ok(ControlFlow::Continue(()));
        }
        let ran = match rc_behavior {
            RcLoadBehavior::Skip => return Ok(ControlFlow::Continue(())),
            RcLoadBehavior::LoadCustom(rc_file) => self.source_if_readable(rc_file, &params).await,
            RcLoadBehavior::LoadDefault => {
                if let Some(system_rc) = crate::sys::fs::get_system_rc_path() {
                    let ran = self.source_if_readable(system_rc, &params).await;
                    if let ControlFlow::Break(result) = ran {
                        return Ok(ControlFlow::Break(result));
                    }
                }
                self.source_from_home(".bashrc", &params).await
            }
        };
        Ok(ran.map_continue(|_| ()))
    }

    /// Returns whether the shell runs the files it reads when it starts.
    pub(crate) const fn is_starting(&self) -> bool {
        self.is_starting
    }

    /// Runs the file `~/.bash_logout` for a login shell that is left, once.
    ///
    /// # Arguments
    ///
    /// * `params` - Execution parameters.
    pub(super) async fn run_logout_file(&mut self, params: &interp::ExecutionParameters) {
        if self.options.login_shell && !self.is_subshell() && !self.has_logged_out {
            self.has_logged_out = true;
            let _ = self.source_from_home(".bash_logout", params).await;
        }
    }

    /// Does what [`Self::source_if_readable`] does with a file of the home directory.
    ///
    /// # Arguments
    ///
    /// * `name` - The file's name.
    /// * `params` - Execution parameters.
    async fn source_from_home(
        &mut self,
        name: &str,
        params: &interp::ExecutionParameters,
    ) -> ControlFlow<ExecutionResult, bool> {
        let Some(home) = self.home_dir() else {
            return ControlFlow::Continue(false);
        };
        self.source_if_readable(&home.join(name), params).await
    }

    /// Runs a file that a shell reads when it starts or ends, if it can be read; an error in it is
    /// reported. Returns the result if the file ended the shell, and otherwise whether it was
    /// there.
    ///
    /// # Arguments
    ///
    /// * `path` - The file.
    /// * `params` - Execution parameters.
    async fn source_if_readable(
        &mut self,
        path: &Path,
        params: &interp::ExecutionParameters,
    ) -> ControlFlow<ExecutionResult, bool> {
        let path = self.absolute_path(path);
        if !path.is_file() || std::fs::File::open(&path).is_err() {
            return ControlFlow::Continue(false);
        }
        let result = self.source_script(path, std::iter::empty::<String>(), params);
        match result.await {
            Ok(result) if result.is_exit() => ControlFlow::Break(result),
            Ok(_) => ControlFlow::Continue(true),
            Err(err) => {
                let _ = self.display_error(&mut params.stderr(self), &err);
                ControlFlow::Continue(true)
            }
        }
    }

    /// Runs the file that `BASH_ENV` names, which a program follows in a shell that isn't
    /// interactive. Returns a result only if the file ended the shell.
    ///
    /// # Arguments
    ///
    /// * `params` - Execution parameters.
    pub(super) async fn run_env_file(
        &mut self,
        params: &interp::ExecutionParameters,
    ) -> Result<Option<ExecutionResult>, error::Error> {
        let options = &self.options;
        let is_read = options.reads_env_file
            && !options.interactive
            && !options.posix_mode
            && !options.real_effective_uid_mismatch;
        if !is_read {
            return Ok(None);
        }
        self.run_file_named_by("BASH_ENV", params).await
    }

    /// Runs the file that a variable names. Returns a result only if the file ended the shell.
    ///
    /// # Arguments
    ///
    /// * `variable` - The variable.
    /// * `params` - Execution parameters.
    async fn run_file_named_by(
        &mut self,
        variable: &str,
        params: &interp::ExecutionParameters,
    ) -> Result<Option<ExecutionResult>, error::Error> {
        let named = self.env_str(variable).unwrap_or_default().into_owned();
        if named.is_empty() {
            return Ok(None);
        }

        // The value is read as if in double quotes, which leaves a Windows path as it is; a
        // tilde counts in what that gives.
        let quoted = std::format!("\"{}\"", named.replace('"', "\\\""));
        let mut name = self.basic_expand_string(params, quoted).await?;
        if name.starts_with('~') {
            let end = name.find('/').unwrap_or(name.len());
            let (home, _) = name.split_at(end);
            let folder = self.basic_expand_string(params, home).await?;
            name.replace_range(..end, &folder);
        }
        if name.is_empty() || !self.absolute_path(&name).exists() {
            return Ok(None);
        }

        let result = self
            .source_script(name, std::iter::empty::<String>(), params)
            .await;
        let result = match result {
            Ok(result) => result,
            Err(err) => {
                self.display_error(&mut params.stderr(self), &err)?;
                return Ok(None);
            }
        };
        if result.is_exit() {
            return Ok(Some(result));
        }
        Ok(None)
    }
}
