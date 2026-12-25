//! What is known of one volume, and how its journal takes back what is no longer so.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use foldhash::fast::FixedState;

use super::{Change, Folder, Id, Journal, MOST, Text};

/// So many names are kept of a volume.
const NAMES: usize = 1 << 17;

/// The reasons for a record of the change journal, as Windows numbers them, for which something kept may be wrong.
pub(super) mod reason {
    /// Written over, made longer, made shorter.
    #[cfg(any(windows, test))]
    pub(crate) const TEXT: u32 = 0x1 | 0x2 | 0x4;
    pub(crate) const MADE: u32 = 0x100;
    pub(crate) const REMOVED: u32 = 0x200;
    /// Who may read it.
    #[cfg(any(windows, test))]
    pub(crate) const RIGHTS: u32 = 0x800;
    /// From one name, and to another.
    pub(crate) const RENAMED: u32 = 0x1000 | 0x2000;
    /// A further name was made or removed: the record does not say in which folder.
    pub(crate) const NAMES: u32 = 0x1_0000;
    /// It became a link, or was one.
    pub(crate) const LINK: u32 = 0x10_0000;
    #[cfg(any(windows, test))]
    pub(crate) const ALL: u32 = TEXT | MADE | REMOVED | RIGHTS | RENAMED | NAMES | LINK;
}

/// Folders and files by their numbers.
#[derive(Clone, Default)]
pub(super) struct Known {
    pub(super) folders: HashMap<Id, Arc<Folder>, FixedState>,
    pub(super) texts: HashMap<Id, Arc<Text>, FixedState>,
}

/// What one search found itself.
#[derive(Default)]
pub(super) struct Fresh {
    pub(super) folders: Vec<(Id, Arc<Folder>)>,
    pub(super) texts: Vec<(Id, Arc<Text>)>,
}

impl Fresh {
    pub(super) const fn is_empty(&self) -> bool {
        self.folders.is_empty() && self.texts.is_empty()
    }
}

/// What is known of a volume.
pub(super) struct Volume {
    journal: Box<dyn Journal>,
    known: Arc<Known>,
    /// So many bytes of texts, and so many names, are in `known`.
    bytes: usize,
    names: usize,
    /// How often the journal was read: the time that `recent`, `relisted` and `lost` count in.
    time: u64,
    /// So many searches are on, and what changed since the first of them started.
    searches: usize,
    recent: Vec<(u64, Id)>,
    /// When any listing may have become wrong, and when anything.
    relisted: u64,
    lost: u64,
    is_dead: bool,
    /// When it was last asked for.
    pub(super) asked: Instant,
}

impl Volume {
    /// @param journal: tells of all that changes from now on.
    pub(super) fn new(journal: Box<dyn Journal>) -> Self {
        Self {
            journal,
            known: Arc::default(),
            bytes: 0,
            names: 0,
            time: 0,
            searches: 0,
            recent: Vec::new(),
            relisted: 0,
            lost: 0,
            is_dead: false,
            asked: Instant::now(),
        }
    }

    /// Starts a search. @returns when that is, and what is known then; nothing if the journal is of no more use.
    pub(super) fn begin(&mut self) -> Option<(u64, Arc<Known>)> {
        self.asked = Instant::now();
        self.sync();
        if self.is_dead {
            return None;
        }
        self.searches += 1;
        Some((self.time, Arc::clone(&self.known)))
    }

    /// Ends a search, and keeps what it found where that did not change meanwhile. @param start: when it started. @param fresh: what it found.
    pub(super) fn end(&mut self, start: u64, fresh: Fresh) {
        if !fresh.is_empty() {
            self.sync();
            if !self.is_dead && self.lost <= start {
                self.add(start, fresh);
            }
        }
        self.searches -= 1;
        if self.searches == 0 {
            self.recent = Vec::new();
        }
    }

    /// The texts that were kept without the time to sign them.
    pub(super) fn unsigned(&self) -> Vec<Arc<Text>> {
        self.known.texts.values().filter(|text| text.sign.get().is_none()).map(Arc::clone).collect()
    }

    /// Reads the journal, and forgets what it says is no longer so.
    fn sync(&mut self) {
        self.time += 1;
        let mut changes = Vec::new();
        if !self.journal.changes(&mut |change| changes.push(change)) {
            (self.known, self.bytes, self.names) = (Arc::default(), 0, 0);
            (self.lost, self.is_dead) = (self.time, true);
        }
        for change in changes {
            self.change(change);
        }
    }

    /// Forgets what a change is about. A file that was read by its name in an open folder is kept under the number that the folder gave for the name, so one that lost its name is forgotten too: another may have had it by then.
    /// @param change: what the journal says.
    fn change(&mut self, change: Change) {
        // @param reasons: some of them.
        let is_for = |reasons: u32| change.reason & reasons != 0;
        if is_for(reason::NAMES) {
            self.relisted = self.time;
            if !self.known.folders.is_empty() {
                (Arc::make_mut(&mut self.known).folders, self.names) = (HashMap::default(), 0);
            }
        }
        self.forget(change.id);
        if is_for(reason::MADE | reason::REMOVED | reason::RENAMED | reason::LINK) {
            self.forget(change.parent);
        }
    }

    /// Forgets a file or a folder. @param id: its number.
    fn forget(&mut self, id: Id) {
        if self.searches > 0 {
            self.recent.push((self.time, id));
        }
        if self.known.texts.contains_key(&id) || self.known.folders.contains_key(&id) {
            let known = Arc::make_mut(&mut self.known);
            self.bytes -= known.texts.remove(&id).map_or(0, |text| text.bytes.len());
            self.names -= known.folders.remove(&id).map_or(0, |folder| folder.len());
        }
    }

    /// Keeps what a search found. @param start: when it started. @param fresh: what it found.
    fn add(&mut self, start: u64, fresh: Fresh) {
        let changed: HashSet<Id, FixedState> = self.recent.iter().filter(|(time, _)| *time > start).map(|(_, id)| *id).collect();
        let known = Arc::make_mut(&mut self.known);
        if self.relisted <= start {
            for (id, folder) in fresh.folders.into_iter().filter(|(id, _)| !changed.contains(id)) {
                self.names += folder.len();
                self.names -= known.folders.insert(id, folder).map_or(0, |old| old.len());
            }
        }
        for (id, text) in fresh.texts.into_iter().filter(|(id, _)| !changed.contains(id)) {
            self.bytes += text.bytes.len();
            self.bytes -= known.texts.insert(id, text).map_or(0, |old| old.bytes.len());
        }
        if self.names > NAMES {
            (known.folders, self.names) = (HashMap::default(), 0);
        }
        if self.bytes > MOST {
            let mut all: Vec<_> = known.texts.iter().map(|(id, text)| (text.used.load(Relaxed), *id)).collect();
            all.sort_unstable();
            for (_, id) in all {
                if self.bytes <= MOST {
                    break;
                }
                self.bytes -= known.texts.remove(&id).map_or(0, |text| text.bytes.len());
            }
        }
    }
}
