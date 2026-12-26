//! Folders and files as commands take them from the index: by number where the index knows them, and from the open folder that lists them where it does not.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use super::{Folder, Id, Item, Kind, Seen, Spot, Text, View};

/// A folder that the index has, for as long as a search needs what is in it.
pub(crate) struct Shelf {
    view: Arc<View>,
    id: Id,
    folder: Seen,
    /// Whether none of its files holds what is looked for, once that was asked.
    is_out: OnceLock<bool>,
}

impl Shelf {
    /// The folder that [`View::of`] was asked about. @param view: what is known. @param id: the folder's number. @param path: where it is. @returns nothing where the disk is to be asked as it always was.
    pub(crate) fn first(view: &Arc<View>, id: Id, path: &Path) -> Option<Arc<Self>> {
        Self::at(view, id, Spot::At(path))
    }

    /// @param view: what is known. @param id: the folder's number. @param spot: where it is.
    fn at(view: &Arc<View>, id: Id, spot: Spot<'_>) -> Option<Arc<Self>> {
        let folder = view.folder(id, spot)?;
        Some(Arc::new(Self { view: Arc::clone(view), id, folder, is_out: OnceLock::new() }))
    }

    /// What is in it.
    pub(crate) fn items(&self) -> &Folder {
        &self.folder.items
    }

    /// One of the names in it. @param at: the place among them.
    pub(crate) fn book(self: &Arc<Self>, at: usize) -> Book {
        Book { shelf: Arc::clone(self), at }
    }
}

/// A name in a [`Shelf`].
#[derive(Clone)]
pub(crate) struct Book {
    shelf: Arc<Shelf>,
    at: usize,
}

impl Book {
    /// What the folder says of it.
    pub(crate) fn item(&self) -> &Item {
        &self.shelf.folder.items[self.at]
    }

    /// Where it is. @param path: the same in words.
    fn spot<'a>(&'a self, path: &'a Path) -> Spot<'a> {
        self.shelf.folder.spot(self.item()).unwrap_or(Spot::At(path))
    }

    /// The folder that it is. @param path: where it is. @returns nothing where the disk is to be asked as it always was.
    pub(crate) fn open(&self, path: &Path) -> Option<Arc<Shelf>> {
        if self.item().kind == Kind::Folder { Shelf::at(&self.shelf.view, self.item().id, self.spot(path)) } else { None }
    }

    /// What the file holds. @param path: where it is. @returns nothing where it is to be read as it always was.
    pub(crate) fn text(&self, path: &Path) -> Option<Arc<Text>> {
        let view = &self.shelf.view;
        if self.item().kind != Kind::File {
            return None;
        }
        view.text(self.item().id).or_else(|| view.read(self.spot(path)))
    }

    /// Whether the file is known to hold none of some strings, which are the same in every call. @param needed: the strings, as [`super::needed`] gives them.
    pub(crate) fn lacks(&self, needed: &[Vec<u8>]) -> bool {
        let Shelf { view, id, folder, is_out } = &*self.shelf;
        folder.is_known()
            && (*is_out.get_or_init(|| view.holds_none(*id, needed))
                || view.text(self.item().id).is_some_and(|text| !text.is_wide() && !text.may_hold(needed)))
    }

    /// Whether it is a file that is open. @param number: that file's volume and number.
    pub(crate) fn is(&self, number: (u64, Id)) -> bool {
        number == (self.shelf.view.serial, self.item().id)
    }
}

/// The volume and the number of an open file. @param file: it. @returns nothing where files have no such numbers.
pub(crate) fn number(file: &File) -> Option<(u64, Id)> {
    super::disk::system()?.number(file)
}

/// For fewer files than this, to ask the index costs more than it saves.
const FEW: usize = 8;

/// Files that a command line names, looked up in the folders that the index has: a folder is asked for once, and names that follow each other as the folder lists them cost next to nothing.
pub(crate) struct Names {
    view: Option<Arc<View>>,
    /// Whether not to look: the index is of no use.
    is_shut: bool,
    /// The folder of the last file, and the place in it behind that file.
    last: Option<(PathBuf, Option<Arc<Shelf>>, usize)>,
}

impl Names {
    /// @param count: so many files are named.
    pub(crate) const fn new(count: usize) -> Self {
        Self { view: None, is_shut: count < FEW, last: None }
    }

    /// Finds a file by the very name that its folder lists. @param path: where it is. @returns nothing where the disk is to be asked.
    pub(crate) fn find(&mut self, path: &Path) -> Option<Book> {
        let (folder, name) = (path.parent()?, path.file_name()?);
        if self.is_shut {
            return None;
        }
        if self.last.as_ref().is_none_or(|(last, ..)| last != folder) {
            let shelf = self.shelf(folder);
            self.last = Some((folder.to_owned(), shelf, 0));
        }
        let (_, shelf, next) = self.last.as_mut()?;
        let shelf = shelf.as_ref()?;
        let items = shelf.items();
        let at = (*next..items.len()).chain(0..*next).find(|at| items[*at].name == name)?;
        *next = at + 1;
        Some(shelf.book(at))
    }

    /// What files hold, for a command that looks at each of them twice. @param paths: where they are. @returns the texts of those that the index has; none at all where it has none.
    pub(crate) fn texts(paths: impl ExactSizeIterator<Item = PathBuf>) -> Vec<Option<Arc<Text>>> {
        let mut names = Self::new(paths.len());
        if names.is_shut || !super::keeps() {
            return Vec::new();
        }
        paths.map(|path| names.find(&path)?.text(&path)).collect()
    }

    /// @param folder: where it is.
    fn shelf(&mut self, folder: &Path) -> Option<Arc<Shelf>> {
        let id = match &self.view {
            Some(view) => view.place(folder)?,
            None => {
                let Some((view, id)) = View::of(folder) else {
                    self.is_shut = true;
                    return None;
                };
                self.view = Some(view);
                id
            }
        };
        Shelf::first(self.view.as_ref()?, id, folder)
    }
}
