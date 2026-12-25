//! What is known of one volume, and how its journal takes back what is no longer so.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use foldhash::fast::FixedState;

use super::block::Lent;
use super::sign::Sign;
use super::{Change, Digest, Folder, Id, Journal, Kind, MOST, Text};

/// So many names are kept of a volume.
const NAMES: usize = 1 << 17;
/// A folder with fewer files is looked through as quickly without a [`Digest`].
const FEW: usize = 4;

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
    /// It may be hidden now, or not any more.
    pub(crate) const BASIC: u32 = 0x8000;
    #[cfg(any(windows, test))]
    pub(crate) const ALL: u32 = TEXT | MADE | REMOVED | RIGHTS | RENAMED | NAMES | LINK | BASIC;
}

/// Folders and files by their numbers.
#[derive(Clone, Default)]
pub(super) struct Known {
    pub(super) folders: HashMap<Id, Arc<Folder>, FixedState>,
    pub(super) texts: HashMap<Id, Arc<Text>, FixedState>,
    /// Of some of the folders, each as long as the folder and the texts of all its files stay as they are.
    pub(super) digests: HashMap<Id, Arc<Digest>, FixedState>,
}

impl Known {
    /// Forgets a text, and what was said of its folder. @param id: its number. @returns its size.
    fn drop_text(&mut self, id: Id) -> usize {
        self.texts.remove(&id).map_or(0, |text| self.gone(&text))
    }

    /// Forgets what was said of the folder of a text that is no longer kept. @param text: the text. @returns its size.
    fn gone(&mut self, text: &Text) -> usize {
        if let Some(home) = text.home.get() {
            self.digests.remove(home);
        }
        text.bytes.len()
    }

    /// Forgets all folders.
    fn drop_folders(&mut self) {
        (self.folders, self.digests) = (HashMap::default(), HashMap::default());
    }
}

/// A folder of which every file is kept and signed.
pub(super) struct Whole {
    id: Id,
    folder: Arc<Folder>,
    texts: Vec<(Id, Arc<Text>)>,
}

impl Whole {
    /// What its files hold between them.
    pub(super) fn digest(&self) -> Digest {
        let bytes = self.texts.iter().map(|(_, text)| text.bytes.len()).sum();
        let used = self.texts.iter().map(|(_, text)| text.used.load(Relaxed)).max().unwrap_or(0);
        Digest { sign: Sign::of(bytes, self.texts.iter().map(|(_, text)| text.bytes())), bytes, used: used.into() }
    }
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

/// The next state of any volume.
static STATES: AtomicU64 = AtomicU64::new(0);

/// What a search for a program looks at on a volume, or one for files of rules, by the numbers that all of that has there.
#[derive(Default)]
pub(super) struct Way {
    /// All that is on the way to the folders of `PATH`.
    pub(super) ids: HashSet<Id, FixedState>,
    /// These folders themselves, in which everything counts.
    pub(super) folders: HashSet<Id, FixedState>,
    /// The last that is there on the way to one that is not.
    pub(super) gaps: HashSet<Id, FixedState>,
    /// The same where the name that is not there begins with a dot: other names do not matter.
    pub(super) dotted: HashSet<Id, FixedState>,
}

impl Way {
    /// Whether a search may find something else after a change. @param change: what the journal says.
    fn is_hit(&self, change: &Change) -> bool {
        let is_new = change.reason & (reason::MADE | reason::RENAMED) != 0;
        self.ids.contains(&change.id)
            || self.folders.contains(&change.parent)
            || (is_new && self.gaps.contains(&change.parent))
            || (is_new && change.is_dotted && self.dotted.contains(&change.parent))
            || (change.reason & reason::NAMES != 0 && !(self.folders.is_empty() && self.gaps.is_empty() && self.dotted.is_empty()))
    }

    /// @param id: something on the volume.
    fn holds(&self, id: Id) -> bool {
        [&self.ids, &self.folders, &self.gaps, &self.dotted].iter().any(|all| all.contains(&id))
    }

    /// @param other: what counts too.
    fn add(&mut self, other: Self) {
        self.ids.extend(other.ids);
        self.folders.extend(other.folders);
        self.gaps.extend(other.gaps);
        self.dotted.extend(other.dotted);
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
    /// What is looked at for programs, and a number that becomes another when something about that changes.
    way: Way,
    state: u64,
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
            way: Way::default(),
            state: STATES.fetch_add(1, Relaxed),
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

    /// The state now: as long as it is the same, nothing has changed in what [`Volume::watch`] was told of. @returns nothing if the journal is of no more use.
    pub(super) fn state(&mut self) -> Option<u64> {
        self.asked = Instant::now();
        self.sync();
        (!self.is_dead).then_some(self.state)
    }

    /// Watches something more. @param start: when it was begun to look what that is. @param way: it. @returns the state since; nothing if some of it changed meanwhile.
    pub(super) fn watch(&mut self, start: u64, way: Way) -> Option<u64> {
        let state = self.state()?;
        if self.lost > start || self.recent.iter().any(|(time, id)| *time > start && way.holds(*id)) {
            return None;
        }
        self.way.add(way);
        Some(state)
    }

    /// The texts that were kept without the time to sign them.
    pub(super) fn unsigned(&self) -> Vec<Arc<Text>> {
        self.known.texts.values().filter(|text| text.sign.get().is_none()).map(Arc::clone).collect()
    }

    /// The folders that have no digest yet, and could have one.
    pub(super) fn undigested(&self) -> Vec<Whole> {
        let Known { folders, texts, digests } = &*self.known;
        // @param id: a folder's number. @param folder: what it holds.
        let whole = |(id, folder): (&Id, &Arc<Folder>)| {
            // @param text: one of a file that the folder holds. @returns whether it is signed, no other folder's too, and what its bytes say.
            let is_fit = |text: &&Arc<Text>| text.sign.get().is_some() && text.home.get().is_none_or(|home| home == id) && !text.is_wide();
            let files = folder.iter().filter(|item| item.kind == Kind::File);
            let texts: Option<Vec<_>> = files.map(|item| Some((item.id, Arc::clone(texts.get(&item.id).filter(is_fit)?)))).collect();
            texts.filter(|texts| texts.len() >= FEW).map(|texts| Whole { id: *id, folder: Arc::clone(folder), texts })
        };
        folders.iter().filter(|(id, _)| !digests.contains_key(id)).filter_map(whole).collect()
    }

    /// Keeps the digest of a folder, unless that is another by now. @param whole: the folder as it was. @param digest: what is to be kept.
    pub(super) fn digest(&mut self, whole: Whole, digest: Digest) {
        let Whole { id, folder, texts } = whole;
        let known = Arc::make_mut(&mut self.known);
        let is_same = known.folders.get(&id).is_some_and(|now| Arc::ptr_eq(now, &folder))
            && texts.iter().all(|(id, text)| known.texts.get(id).is_some_and(|now| Arc::ptr_eq(now, text)));
        if is_same && texts.iter().all(|(_, text)| *text.home.get_or_init(|| id) == id) {
            known.digests.insert(id, Arc::new(digest));
        }
    }

    /// The texts of blocks that hold little else that is still kept.
    pub(super) fn scattered(&self) -> Vec<(Id, Arc<Text>)> {
        let mut blocks: HashMap<usize, usize, FixedState> = HashMap::default();
        for text in self.known.texts.values() {
            *blocks.entry(text.bytes.block().0).or_default() += text.bytes.len();
        }
        // @param text: a text that is kept.
        let is_scattered = |text: &Text| {
            let (block, size) = text.bytes.block();
            blocks[&block] < size / 4 * 3
        };
        self.known.texts.iter().filter(|(_, text)| is_scattered(text)).map(|(id, text)| (*id, Arc::clone(text))).collect()
    }

    /// The memory that all texts are in, each part of it once.
    pub(super) fn memory(&self) -> Vec<Lent> {
        let mut seen: HashSet<usize, FixedState> = HashSet::default();
        self.known.texts.values().filter(|text| seen.insert(text.bytes.block().0)).map(|text| text.bytes.memory()).collect()
    }

    /// Keeps a text in place of the same one elsewhere, unless a search is on. @param id: its number. @param old: that one. @param new: this one.
    pub(super) fn replace(&mut self, id: Id, old: &Arc<Text>, new: Arc<Text>) {
        if let Some(kept) = Arc::get_mut(&mut self.known).and_then(|known| known.texts.get_mut(&id)).filter(|kept| Arc::ptr_eq(kept, old)) {
            *kept = new;
        }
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
        if self.way.is_hit(&change) {
            (self.way, self.state) = (Way::default(), STATES.fetch_add(1, Relaxed));
        }
        if is_for(reason::NAMES) {
            self.relisted = self.time;
            if !self.known.folders.is_empty() {
                Arc::make_mut(&mut self.known).drop_folders();
                self.names = 0;
            }
        }
        self.forget(change.id);
        if is_for(reason::MADE | reason::REMOVED | reason::RENAMED | reason::LINK | reason::BASIC) {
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
            self.bytes -= known.drop_text(id);
            self.names -= known.folders.remove(&id).map_or(0, |folder| folder.len());
            known.digests.remove(&id);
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
                known.digests.remove(&id);
            }
        }
        for (id, text) in fresh.texts.into_iter().filter(|(id, _)| !changed.contains(id)) {
            self.bytes += text.bytes.len();
            self.bytes -= known.texts.insert(id, text).map_or(0, |old| known.gone(&old));
        }
        if self.names > NAMES {
            known.drop_folders();
            self.names = 0;
        }
        if self.bytes > MOST {
            // @param text: a text that is kept. @returns when it was last asked for, by itself or with its folder.
            let used = |text: &Text| {
                let folder = text.home.get().and_then(|home| known.digests.get(home)).map_or(0, |digest| digest.used.load(Relaxed));
                text.used.load(Relaxed).max(folder)
            };
            let mut all: Vec<_> = known.texts.iter().map(|(id, text)| (used(text), *id)).collect();
            all.sort_unstable();
            for (_, id) in all {
                if self.bytes <= MOST {
                    break;
                }
                self.bytes -= known.drop_text(id);
            }
        }
    }
}
