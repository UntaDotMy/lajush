//! The names under which `cp`, `mv` and `ln` keep what they replace, after GNU coreutils 9.12: `--backup`, `-b`, `-S`, `VERSION_CONTROL` and `SIMPLE_BACKUP_SUFFIX`.

use crate::builtin_io::{is_separator, last_name};
use crate::getopt::argmatch;
use crate::tool::Io;

/// How the old file is kept.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Kind {
    #[default]
    None,
    /// `x~`.
    Simple,
    /// Numbered where there are numbered copies.
    Existing,
    /// `x.~1~`.
    Numbered,
}

const KINDS: [(&str, Kind); 8] = [
    ("none", Kind::None),
    ("off", Kind::None),
    ("simple", Kind::Simple),
    ("never", Kind::Simple),
    ("existing", Kind::Existing),
    ("nil", Kind::Existing),
    ("numbered", Kind::Numbered),
    ("t", Kind::Numbered),
];

/// What the options say of copies of the old files, as they are read.
#[derive(Default)]
pub(crate) struct Asked {
    is_wanted: bool,
    control: Option<String>,
    suffix: Option<String>,
}

impl Asked {
    /// Whether anything is to be kept, if not with `--backup=none`.
    pub(crate) fn is_wanted(&self) -> bool {
        self.is_wanted
    }

    /// Takes `-b` or `--backup`. @param control: its value, if it had one.
    pub(crate) fn keep(&mut self, control: Option<String>) {
        self.is_wanted = true;
        self.control = control.or_else(|| self.control.take());
    }

    /// Takes `-S`. @param suffix: its value.
    pub(crate) fn end_with(&mut self, suffix: Option<String>) {
        (self.is_wanted, self.suffix) = (true, suffix);
    }

    /// What that comes to, or what is wrong with it. @param io: the command's streams, for the variables.
    pub(crate) fn settle(self, io: &Io) -> Result<Backup, String> {
        if !self.is_wanted {
            return Ok(Backup::default());
        }
        let (context, control) = match self.control.filter(|control| !control.is_empty()) {
            Some(control) => ("backup type", Some(control)),
            None => ("$VERSION_CONTROL", io.env("VERSION_CONTROL").filter(|control| !control.is_empty())),
        };
        let kind = control.map_or(Ok(Kind::Existing), |control| argmatch(context, &control, &KINDS))?;
        let suffix = self.suffix.or_else(|| io.env("SIMPLE_BACKUP_SUFFIX"));
        let suffix = suffix.filter(|suffix| !suffix.is_empty() && !suffix.contains(is_separator));
        Ok(Backup { kind, suffix: suffix.unwrap_or_else(|| "~".to_owned()) })
    }
}

/// How what is replaced is kept.
#[derive(Default)]
pub(crate) struct Backup {
    pub(crate) kind: Kind,
    suffix: String,
}

impl Backup {
    /// Whether anything is kept.
    pub(crate) fn is_on(&self) -> bool {
        self.kind != Kind::None
    }

    /// The name with the suffix, whether or not it is the one that will be taken. @param name: the file's name.
    pub(crate) fn simple(&self, name: &str) -> String {
        format!("{}{}", name.trim_end_matches(is_separator), self.suffix)
    }

    /// The name under which a file is kept. @param io: the command's streams, for the folder; @param name: the file's name.
    pub(crate) fn name(&self, io: &Io, name: &str) -> String {
        let name = name.trim_end_matches(is_separator);
        if self.kind == Kind::Simple {
            return self.simple(name);
        }
        let bare = last_name(name);
        let folder = &name[..name.len() - bare.len()];
        let entries = io.path(if folder.is_empty() { "." } else { folder }).read_dir();
        let numbers = entries.into_iter().flatten().flatten().filter_map(|entry| {
            let entry = brush_core::rawbytes::os_text(&entry.file_name()).into_owned();
            entry.strip_prefix(bare)?.strip_prefix(".~")?.strip_suffix('~')?.parse::<u64>().ok()
        });
        match numbers.max() {
            None if self.kind == Kind::Existing => self.simple(name),
            highest => format!("{name}.~{}~", highest.unwrap_or_default() + 1),
        }
    }
}
