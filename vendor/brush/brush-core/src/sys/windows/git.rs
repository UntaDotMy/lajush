//! The git of Git for Windows.
//!
//! What it puts on the `PATH` is a small program in `cmd` that sets a few variables, starts the git
//! that works and waits for it: a process more for each command, some 8 ms. Git Bash has the other
//! git on its `PATH`, and so starts that. A shell here does as well, with the same variables.

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// The folders that Git for Windows has had its programs in; which one tells the kind.
const KINDS: [&str; 3] = ["ucrt64", "mingw64", "clangarm64"];

/// The git that works, and what it is told.
pub(crate) struct Git {
    /// Its program.
    pub program: PathBuf,
    /// The variables that it has besides, or in place of, those that it was to have.
    pub variables: Vec<(&'static str, OsString)>,
}

/// Returns the git that a program starts, if it is the small one that starts another.
///
/// # Arguments
///
/// * `program` - The program.
/// * `environment` - The variables that it was to have.
pub(crate) fn behind<'a>(
    program: &Path,
    environment: impl Iterator<Item = (Cow<'a, OsStr>, Cow<'a, OsStr>)>,
) -> Option<Git> {
    let is = |part: Option<&OsStr>, names: &[&str]| {
        part.is_some_and(|part| names.iter().any(|name| part.eq_ignore_ascii_case(name)))
    };
    let folder = program.parent()?;
    if !program.is_absolute()
        || !is(program.file_name(), &["git.exe", "git"])
        || !is(folder.file_name(), &["cmd", "bin"])
    {
        return None;
    }
    let top = PathBuf::from(folder.parent()?.to_str()?.replace('/', "\\"));
    let mut found = KINDS.iter().filter_map(|kind| {
        let folder = top.join(kind).join("bin");
        let program = folder.join("git.exe");
        program.is_file().then_some((*kind, folder, program))
    });
    let (kind, folder, program) = found.next()?;
    if found.next().is_some() {
        return None;
    }

    let mut had = Had::default();
    for (name, value) in environment {
        had.note(&name, value);
    }
    let home = had.home();
    let mut path = folder.into_os_string();
    path.push(";");
    path.push(top.join("usr").join("bin"));
    path.push(";");
    if let Some(home) = &home {
        path.push(Path::new(home).join("bin"));
        path.push(";");
    }
    path.push(had.path.unwrap_or_default());

    let mut variables = vec![
        ("MSYSTEM", OsString::from(kind.to_ascii_uppercase())),
        ("PATH", path),
    ];
    if had.plink.is_none() {
        variables.push(("PLINK_PROTOCOL", "ssh".into()));
    }
    if let (None, Some(home)) = (had.home, home) {
        variables.push(("HOME", home));
    }
    Some(Git { program, variables })
}

/// The variables that the small program looks at.
#[derive(Default)]
struct Had {
    path: Option<OsString>,
    plink: Option<OsString>,
    home: Option<OsString>,
    home_drive: Option<OsString>,
    home_path: Option<OsString>,
    profile: Option<OsString>,
}

impl Had {
    /// Keeps a variable if it is one of them.
    ///
    /// # Arguments
    ///
    /// * `name` - Its name, in any case.
    /// * `value` - Its value.
    fn note(&mut self, name: &OsStr, value: Cow<'_, OsStr>) {
        let places = [
            ("PATH", &mut self.path),
            ("PLINK_PROTOCOL", &mut self.plink),
            ("HOME", &mut self.home),
            ("HOMEDRIVE", &mut self.home_drive),
            ("HOMEPATH", &mut self.home_path),
            ("USERPROFILE", &mut self.profile),
        ];
        for (known, place) in places {
            if name.eq_ignore_ascii_case(known) {
                *place = (!value.is_empty()).then(|| value.into_owned());
                return;
            }
        }
    }

    /// Returns the user's folder: `HOME`, or what Windows calls it.
    fn home(&self) -> Option<OsString> {
        let on_drive = || {
            let mut whole = self.home_drive.clone()?;
            whole.push(self.home_path.as_ref()?);
            Path::new(&whole).is_dir().then_some(whole)
        };
        self.home
            .clone()
            .or_else(on_drive)
            .or_else(|| self.profile.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    type Variables = Vec<(OsString, OsString)>;

    /// Returns the variables that a program sees which a git starts.
    fn seen(git: &Path, variables: &Variables) -> Vec<String> {
        let output = Command::new(git)
            .args(["-c", "alias.seen=!env", "seen"])
            .env_clear()
            .envs(variables.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{git:?}: {output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        let mut lines: Vec<_> = text.lines().map(str::to_owned).collect();
        lines.sort();
        lines
    }

    #[test]
    fn git_is_told_what_its_wrapper_tells_it() {
        let top = Path::new("C:\\Program Files\\Git");
        if !top.join("cmd\\git.exe").is_file() {
            return;
        }
        let known = [
            "SystemRoot",
            "USERPROFILE",
            "HOMEDRIVE",
            "HOMEPATH",
            "TEMP",
            "TMP",
        ];
        let mut plain: Variables = known
            .iter()
            .filter_map(|name| Some(((*name).into(), std::env::var_os(name)?)))
            .collect();
        plain.push(("Path".into(), "C:\\Windows\\System32".into()));
        let with = |more: &[(&str, &str)]| {
            let mut variables = plain.clone();
            variables.retain(|(name, _)| more.iter().all(|(other, _)| name != other));
            variables.extend(more.iter().map(|(name, value)| (name.into(), value.into())));
            variables
        };
        let cases = [
            with(&[]),
            with(&[("HOME", "C:\\Users\\Public")]),
            with(&[("HOME", "C:/Users/Public")]),
            with(&[("HOMEDRIVE", ""), ("HOMEPATH", "")]),
            with(&[("HOMEPATH", "\\none1")]),
            with(&[("MSYSTEM", "MSYS"), ("PLINK_PROTOCOL", "raw")]),
            with(&[("TERM", "dumb"), ("LANG", "C")]),
        ];
        for wrapper in ["cmd\\git.exe", "bin\\git.exe"].map(|name| top.join(name)) {
            for variables in &cases {
                let environment = variables
                    .iter()
                    .map(|(name, value)| (Cow::from(name), Cow::from(value)));
                let git = behind(&wrapper, environment).unwrap();
                assert!(behind(&git.program, std::iter::empty()).is_none());
                let mut told = variables.clone();
                told.retain(|(name, _)| {
                    let is = |(other, _): &(&str, OsString)| name.eq_ignore_ascii_case(other);
                    !git.variables.iter().any(is)
                });
                told.extend(
                    git.variables
                        .iter()
                        .map(|(name, value)| (name.into(), value.clone())),
                );
                assert_eq!(seen(&git.program, &told), seen(&wrapper, variables));
            }
        }
    }

    #[test]
    fn another_program_is_left_as_it_is() {
        for program in [
            "C:\\Program Files\\Git\\cmd\\git-lfs.exe",
            "C:\\none1\\cmd\\git.exe",
            "cmd\\git.exe",
            "git.exe",
        ] {
            assert!(behind(Path::new(program), std::iter::empty()).is_none());
        }
    }
}
