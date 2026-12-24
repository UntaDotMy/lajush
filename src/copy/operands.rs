//! What `cp` and `mv` are to copy, and where to: their operands.

use std::io;

use super::Update;
use crate::builtin_io::{is_separator, last_name, same_name, unix_error};
use crate::ls::quoteaf;
use crate::tool::Io;

/// The words of `--update`.
pub(crate) const UPDATES: [(&str, Update); 4] =
    [("all", Update::All), ("none", Update::None), ("none-fail", Update::NoneOrFail), ("older", Update::Older)];

/// The operands of a command line, and what its options say of them.
#[derive(Default)]
pub(crate) struct Operands {
    pub(crate) files: Vec<String>,
    /// The folder `-t` names.
    folder: Option<String>,
    /// Whether the last operand is a name in any case, not a folder to go into (`-T`).
    pub(crate) is_name: bool,
    /// Whether every `/` at the end of a file is left out.
    pub(crate) is_stripped: bool,
}

/// Where the files go.
pub(crate) enum Target {
    Folder(String),
    Name(String),
}

impl Operands {
    /// Takes `-t`; or gives what is wrong. @param folder: its value.
    pub(crate) fn go_into(&mut self, folder: Option<String>) -> Result<(), &'static str> {
        if self.folder.is_some() {
            return Err("multiple target directories specified");
        }
        self.folder = Some(folder.unwrap_or_default());
        Ok(())
    }

    /// Takes the target off the operands, so that only the files are left; else says what is wrong, and gives the status. @param io: the command's streams; @param tool: the command.
    /// A name that is no folder is left without `/` too, but only by `mv`; `cp` leaves both names as they are then, as GNU's does.
    pub(crate) fn target(&mut self, io: &mut Io, tool: &str) -> Result<Target, u8> {
        let mut target = self.sorted(io, tool)?;
        if self.is_stripped {
            match &mut target {
                Target::Folder(_) => {}
                Target::Name(name) if tool == "mv" => name.truncate(stripped(name).len()),
                Target::Name(_) => return Ok(target),
            }
            self.files.iter_mut().for_each(|file| file.truncate(stripped(file).len()));
        }
        Ok(target)
    }

    /// What [`Operands::target`] does, but for the files' names. @param io: the command's streams; @param tool: the command.
    fn sorted(&mut self, io: &mut Io, tool: &str) -> Result<Target, u8> {
        match &self.files[..] {
            [] => return Err(io.misused(tool, "missing file operand")),
            [file] if self.folder.is_none() => {
                return Err(io.misused(tool, &format!("missing destination file operand after {}", quoteaf(file))));
            }
            _ => {}
        }
        if self.is_name && self.folder.is_some() {
            io.complain(tool, "cannot combine --target-directory (-t) and --no-target-directory (-T)");
            return Err(1);
        }
        if let (true, [_, _, extra, ..]) = (self.is_name, &self.files[..]) {
            return Err(io.misused(tool, &format!("extra operand {}", quoteaf(extra))));
        }
        if let Some(folder) = self.folder.take() {
            return match is_folder(io, &folder) {
                Ok(()) => Ok(Target::Folder(folder)),
                Err(e) => {
                    io.complain_io(tool, &format!("target directory {}", quoteaf(&folder)), &e);
                    Err(1)
                }
            };
        }
        let last = self.files.pop().unwrap_or_default();
        if self.is_name {
            return Ok(Target::Name(last));
        }
        match is_folder(io, &last) {
            Ok(()) if tool == "mv" && self.is_other_spelling(io, &last) => Ok(Target::Name(stripped(&last).to_owned())),
            Ok(()) => Ok(Target::Folder(last)),
            Err(e) if self.files.len() > 1 => {
                io.complain_io(tool, &format!("target {}", quoteaf(&last)), &e);
                Err(1)
            }
            Err(_) => Ok(Target::Name(last)),
        }
    }

    /// Whether the target is the only file itself, written with other letters (`mv dir Dir`): Windows finds it by both. @param io: the command's streams; @param last: the target.
    fn is_other_spelling(&self, io: &Io, last: &str) -> bool {
        matches!(&self.files[..], [file] if cfg!(windows) && last_name(file) != last_name(last) && same_name(&io.path(file), &io.path(last)))
    }
}

/// Whether a name is that of a folder, or why not. @param io: the command's streams; @param name: the name.
fn is_folder(io: &Io, name: &str) -> io::Result<()> {
    if name.is_empty() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let path = io.followed(name);
    match path.metadata().map_err(|e| unix_error(&path, e)) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(io::ErrorKind::NotADirectory.into()),
        Err(e) => Err(e),
    }
}

/// A name without every `/` at its end, but for the root's. @param name: the name.
pub(crate) fn stripped(name: &str) -> &str {
    match name.trim_end_matches(is_separator) {
        "" => &name[..name.len().min(1)],
        bare => bare,
    }
}
