//! `cp --parents`: the folders of a file's path, made in the target as they are where the file is.

use std::io::Write;

use super::file::{self, At, Meta};
use super::{Came, Copier, Keep, Name};
use crate::builtin_io::is_separator;
use crate::ls::quoteaf;

/// A folder on the way to a file.
struct Parent {
    from: Name,
    to: Name,
    /// What the folder is that it is made like.
    meta: Meta,
    /// The mode it gets once what goes into it is there, if it has another until then.
    later: Option<u32>,
}

impl Copier<'_, '_> {
    /// Copies an operand below its whole path; gives whether that worked. @param file: the operand; @param place: its new place, which ends with the operand but for a `/` at its end.
    pub(crate) fn with_parents(&mut self, file: String, place: String) -> bool {
        let start = place.len() - super::operands::stripped(&file).len();
        let mut parents = Vec::new();
        let Some(is_new) = self.parents(&place, start, &mut parents) else { return false };
        let (from, to) = (Name::new(self.io, file), Name::new(self.io, place));
        let is_copied = self.operand(&from, &to, is_new) != Came::Failed;
        parents.iter().rev().all(|parent| self.finish(parent)) && is_copied
    }

    /// Makes the folders that are not there yet; gives whether the last one was made, or nothing where that did not work. @param place: the file's new place; @param start: where its path begins in that; @param parents: gets the folders that something is still to be done with.
    fn parents(&mut self, place: &str, start: usize, parents: &mut Vec<Parent>) -> Option<bool> {
        let bare = place.rfind(is_separator).map_or("", |end| place[..end].trim_end_matches(is_separator));
        if bare.len() <= start {
            return Some(false);
        }
        let to = Name::new(self.io, bare.to_owned());
        match file::look(&to.path, true) {
            Ok(meta) if meta.is_folder() => return Some(false),
            Ok(_) => return self.no_parent(&format!("{} exists but is not a directory", quoteaf(bare)), None),
            Err(_) => {}
        }
        let mut is_made = false;
        let path = &place[start..];
        let mut end = path.len() - path.trim_start_matches(is_separator).len();
        while let Some(length) = path[end..].find(is_separator) {
            end += length;
            is_made =
                self.parent(Name::new(self.io, path[..end].to_owned()), Name::new(self.io, place[..start + end].to_owned()), parents)?;
            end += path[end..].len() - path[end..].trim_start_matches(is_separator).len();
        }
        Some(is_made)
    }

    /// Makes one folder, if it is not there yet; gives whether it did, or nothing where that did not work. @param from: the folder it is made like; @param to: its place; @param parents: gets it.
    fn parent(&mut self, from: Name, to: Name, parents: &mut Vec<Parent>) -> Option<bool> {
        let keeps = self.o.keeps;
        let there = file::look(&to.path, true).ok();
        let shown = quoteaf(&to.shown);
        let mut later = None;
        if there.is_none() || keeps.owner || keeps.times || keeps.mode == Keep::Yes {
            let meta = match file::look(&from.path, true) {
                Ok(meta) if meta.is_folder() => meta,
                other => {
                    let e = other.err().unwrap_or_else(|| std::io::ErrorKind::NotADirectory.into());
                    return self.no_parent(&format!("failed to get attributes of {}", from.quoted()), Some(&e));
                }
            };
            if there.is_none() {
                let mut held_back = meta.mode
                    & if keeps.owner {
                        0o077
                    } else if keeps.mode == Keep::Yes {
                        0o022
                    } else {
                        0
                    };
                let mode = if keeps.mode == Keep::No { 0o777 } else { meta.rights() } & !held_back;
                let made = match file::make_folder(&to.path, mode) {
                    Ok(made) => made,
                    Err(e) => return self.no_parent(&format!("cannot make directory {shown}"), Some(&e)),
                };
                if self.o.is_verbose {
                    let _ = writeln!(self.io.out, "{} -> {}", from.shown, to.shown);
                }
                if keeps.mode != Keep::Yes {
                    if held_back & !made.mode != 0 {
                        held_back &= !self.umask();
                    }
                    if held_back & !made.mode != 0 || made.mode & 0o700 != 0o700 {
                        later = Some(made.rights() | held_back);
                    }
                }
                if made.mode & 0o700 != 0o700
                    && let Err(e) = At::Named(&to.path).set_mode(made.rights() | 0o700)
                {
                    return self.no_parent(&format!("setting permissions for {shown}"), Some(&e));
                }
            }
            parents.push(Parent { from, to, meta, later });
        }
        match there {
            Some(there) if !there.is_folder() => self.no_parent(&format!("{shown} exists but is not a directory"), None),
            there => Some(there.is_none()),
        }
    }

    /// Says what is wrong with a folder on the way; gives nothing. @param message: what is wrong; @param e: the error, if the system gave one.
    fn no_parent<T>(&mut self, message: &str, e: Option<&std::io::Error>) -> Option<T> {
        self.fail(message, e);
        None
    }

    /// Gives a folder on the way what it is to have of the one it was made like, now that what goes into it is there; gives whether that worked. @param parent: the folder.
    fn finish(&mut self, parent: &Parent) -> bool {
        let (keeps, meta, to) = (self.o.keeps, &parent.meta, parent.to.quoted());
        let place = At::Named(&parent.to.path);
        if keeps.times
            && let Err(e) = place.set_times(meta.accessed, meta.modified)
        {
            return self.fail(&format!("failed to preserve times for {to}"), Some(&e));
        }
        if keeps.owner
            && let Err(e) = place.set_owner((Some(meta.owner.0), meta.owner.1))
        {
            if !super::is_not_allowed(&e) || file::is_admin() {
                return self.fail(&format!("failed to preserve ownership for {to}"), Some(&e));
            }
            let _ = place.set_owner((None, meta.owner.1));
        }
        let done = match parent.later {
            _ if keeps.mode == Keep::Yes => {
                place.set_mode(meta.rights()).and_then(|()| At::Named(&parent.from.path).copy_lists(place, false, true))
            }
            Some(mode) => place.set_mode(mode),
            None => return true,
        };
        done.map_err(|e| self.fail(&format!("failed to preserve permissions for {to}"), Some(&e))).is_ok()
    }
}
