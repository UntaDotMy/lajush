//! Where the programs of `PATH` were found, kept for as long as nothing changes in its folders nor on the way to them, and in the same way whatever else comes from some files. To look for a program takes a question for each folder: on Windows a millisecond, as often as one starts.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use brush_core::pathsearch::{Memory, Outcome, Wanted};
use brush_core::sys::fs::split_paths;

use super::volume::Way;
use super::*;

/// So many values of `PATH`, and names of each, are kept.
const PATHS: usize = 8;
const NAMES: usize = 1 << 9;
/// A way that leads over more links leads nowhere.
const LINKS: usize = 32;
/// After so many searches it is tried again whether a `PATH` can be watched that could not be, and most of them that go by after changes.
const HOPELESS: u32 = 256;
const SOON: u32 = 64;

/// What a name was looked up as, by the name.
pub(super) type Asked = (String, Wanted);
/// What is kept, the last asked for at the end.
pub(super) type Routes = Mutex<Vec<Route>>;

static ROUTES: Routes = Mutex::new(Vec::new());

/// What stands at a path itself, whatever it leads to, with its volume and its number there.
#[cfg_attr(not(windows), allow(dead_code, reason = "only Windows' disks are asked"))]
#[derive(Clone)]
pub(super) enum Step {
    /// Nothing.
    Nothing,
    Here(u64, Id),
    /// A link, and where that leads.
    Link(u64, Id, PathBuf),
}

/// One value of `PATH`.
pub(super) struct Route {
    path: String,
    known: Option<Known>,
    /// So many searches more are done as if there were no memory, and so many after the next change.
    wait: u32,
    patience: u32,
}

/// What was found for one, and how to tell that it still is so.
struct Known {
    signs: Signs,
    found: HashMap<Asked, Option<PathBuf>>,
}

/// The roots that the folders are below, with their places, and the state of each volume: as long as these are the same, nothing has changed.
#[derive(Clone, PartialEq, Eq)]
struct Signs {
    roots: Vec<(PathBuf, (u64, Id))>,
    states: Vec<(u64, u64)>,
}

impl Signs {
    /// Whether all is as it was. @param disk: the system. @param volumes: what is known of its volumes.
    fn are_true(&self, disk: &dyn Disk, volumes: &Volumes) -> bool {
        // @param serial: a volume.
        let volume = |serial: u64| locked(volumes).iter().find(|(other, _)| *other == serial).map(|(_, volume)| Arc::clone(volume));
        self.roots.iter().all(|(root, place)| disk.place(root).as_ref() == Some(place))
            && self.states.iter().all(|(serial, state)| volume(*serial).is_some_and(|volume| locked(&volume).state() == Some(*state)))
    }
}

/// The server's memory of where programs are.
pub(super) struct Programs;

impl Memory for Programs {
    /// @param path: the value of `PATH`. @param name: the program's. @param wanted: what counts. @param search: looks for it.
    fn recall(&self, path: &str, name: &str, wanted: Wanted, search: &dyn Fn() -> Outcome) -> Option<PathBuf> {
        match disk::system().filter(|_| KEEPS.load(Relaxed)) {
            Some(disk) => recall(disk, &VOLUMES, &ROUTES, path, (name.to_owned(), wanted), search),
            None => search().path,
        }
    }
}

/// Looks for a program, unless it is known where it is. @param disk: the system. @param volumes: what is known of its volumes. @param routes: what is kept. @param path: the value of `PATH`. @param asked: what is looked for. @param search: looks for it.
pub(super) fn recall(
    disk: &'static dyn Disk,
    volumes: &Volumes,
    routes: &Routes,
    path: &str,
    asked: Asked,
    search: &dyn Fn() -> Outcome,
) -> Option<PathBuf> {
    let signs = {
        let mut routes = locked(routes);
        let route = latest(&mut routes, path);
        if route.known.as_ref().is_some_and(|known| !known.signs.are_true(disk, volumes)) {
            route.known = None;
            route.wait = route.patience;
            route.patience = (route.patience * 2).min(SOON);
        }
        match &route.known {
            Some(known) => {
                if let Some(found) = known.found.get(&asked) {
                    route.patience = 1;
                    return found.clone();
                }
                Some(known.signs.clone())
            }
            None if route.wait > 0 => {
                route.wait -= 1;
                drop(routes);
                return search().path;
            }
            None => None,
        }
    };
    let is_new = signs.is_none();
    let signs = signs.or_else(|| survey(disk, volumes, &split_paths(path).collect::<Vec<_>>(), Goal::Folders));
    let Outcome { path: found, is_lasting } = search();
    let mut routes = locked(routes);
    let route = latest(&mut routes, path);
    let Some(signs) = signs else {
        route.wait = HOPELESS;
        return found;
    };
    if is_new {
        route.known = Some(Known { signs: signs.clone(), found: HashMap::new() });
    }
    if let Some(known) = route.known.as_mut().filter(|known| is_lasting && known.signs == signs) {
        if known.found.len() >= NAMES {
            known.found.clear();
        }
        known.found.insert(asked, found.clone());
    }
    found
}

/// What is kept of a value of `PATH`, as the last asked for. @param routes: all. @param path: the value.
fn latest<'a>(routes: &'a mut Vec<Route>, path: &str) -> &'a mut Route {
    match routes.iter().position(|route| route.path == path) {
        Some(at) => routes[at..].rotate_left(1),
        None => {
            if routes.len() >= PATHS {
                routes.remove(0);
            }
            routes.push(Route { path: path.to_owned(), known: None, wait: 1, patience: 1 });
        }
    }
    let last = routes.len() - 1;
    &mut routes[last]
}

/// What some paths are watched for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Goal {
    /// All that is in these folders.
    Folders,
    /// What these files hold, or whether they are there at all.
    Files,
}

/// Something that comes from some files, kept for as long as none of them changes.
pub(crate) struct Memo<K, T> {
    key: K,
    known: Option<(Signs, T)>,
    /// As in [`Route`].
    wait: u32,
    patience: u32,
}

/// So many are kept in one place.
const MEMOS: usize = 16;

/// What comes from some files, unless it is known and still so. @param memos: what is kept. @param key: what it depends on besides the files. @param files: which may count, whether they are there or not. @param make: reads them, and is told whether that is to be kept; says too whether it may be.
pub(crate) fn remembered<K: PartialEq, T: Clone>(
    memos: &Mutex<Vec<Memo<K, T>>>,
    key: K,
    files: impl FnOnce() -> Vec<PathBuf>,
    make: impl FnOnce(bool) -> (T, bool),
) -> T {
    match disk::system().filter(|_| KEEPS.load(Relaxed)) {
        Some(disk) => remembered_on(disk, &VOLUMES, memos, key, files, make),
        None => make(false).0,
    }
}

/// The same on some system. @param disk: it. @param volumes: what is known of its volumes. @param memos: as there. @param key: as there. @param files: as there. @param make: as there.
pub(super) fn remembered_on<K: PartialEq, T: Clone>(
    disk: &'static dyn Disk,
    volumes: &Volumes,
    memos: &Mutex<Vec<Memo<K, T>>>,
    key: K,
    files: impl FnOnce() -> Vec<PathBuf>,
    make: impl FnOnce(bool) -> (T, bool),
) -> T {
    let mut memo = {
        let mut memos = locked(memos);
        let at = memos.iter().position(|memo| memo.key == key);
        at.map_or(Memo { key, known: None, wait: 1, patience: 1 }, |at| memos.remove(at))
    };
    // @param memo: what is kept from now on.
    let keep = |memo: Memo<K, T>| {
        let mut memos = locked(memos);
        memos.retain(|other| other.key != memo.key);
        if memos.len() >= MEMOS {
            memos.remove(0);
        }
        memos.push(memo);
    };
    match memo.known.take() {
        Some((signs, made)) if signs.are_true(disk, volumes) => {
            memo.patience = 1;
            memo.known = Some((signs, made.clone()));
            keep(memo);
            return made;
        }
        Some(_) => {
            memo.wait = memo.patience;
            memo.patience = (memo.patience * 2).min(SOON);
        }
        None => {}
    }
    if memo.wait > 0 {
        memo.wait -= 1;
        keep(memo);
        return make(false).0;
    }
    let signs = survey(disk, volumes, &files(), Goal::Files);
    let (made, is_lasting) = make(true);
    match signs.filter(|_| is_lasting) {
        Some(signs) => memo.known = Some((signs, made.clone())),
        None => memo.wait = HOPELESS,
    }
    keep(memo);
    made
}

/// Has the volumes watch all that a search looks at. @param disk: the system. @param volumes: what is known of its volumes. @param paths: where it looks. @param goal: for what. @returns nothing where a part of it can't be watched.
fn survey(disk: &'static dyn Disk, volumes: &Volumes, paths: &[PathBuf], goal: Goal) -> Option<Signs> {
    let mut views: Vec<(u64, Arc<View>)> = Vec::new();
    for root in paths.iter().map(|path| root(path)) {
        see(disk, volumes, &mut views, &root?)?;
    }
    loop {
        let mut survey = Survey { disk, goal, roots: Vec::new(), ways: Vec::new(), steps: HashMap::new() };
        paths.iter().try_for_each(|path| survey.walk(path))?;
        let Survey { roots, ways, .. } = survey;
        let has_all = views.len();
        for (serial, place, _) in &ways {
            if !views.iter().any(|(other, _)| other == serial) {
                see(disk, volumes, &mut views, place)?;
            }
        }
        if views.len() == has_all {
            // @param serial: a volume. @param way: what is to be watched there.
            let state = |(serial, _, way): (u64, PathBuf, Way)| {
                let (_, view) = views.iter().find(|(other, _)| *other == serial)?;
                Some((serial, locked(&view.volume).watch(view.start, way)?))
            };
            return Some(Signs { roots, states: ways.into_iter().map(state).collect::<Option<_>>()? });
        }
    }
}

/// Has a volume note what changes from now on, if it doesn't yet. @param disk: the system. @param volumes: what is known of its volumes. @param views: those that do. @param place: a folder on it.
fn see(disk: &'static dyn Disk, volumes: &Volumes, views: &mut Vec<(u64, Arc<View>)>, place: &Path) -> Option<()> {
    let (serial, _) = disk.place(place)?;
    if !views.iter().any(|(other, _)| *other == serial) {
        views.push((serial, View::on(disk, volumes, place)?.0));
    }
    Some(())
}

/// What a whole path starts with: a letter, or `/`. @param path: the path. @returns nothing for one that depends on where one is.
fn root(path: &Path) -> Option<PathBuf> {
    path.is_absolute().then(|| path.components().take_while(|part| matches!(part, Component::Prefix(_) | Component::RootDir)).collect())
}

/// The names of a path behind its root, the last first. @param path: the path. @returns nothing where one is `..`, which leads elsewhere behind a link.
fn names(path: &Path) -> Option<Vec<OsString>> {
    let mut names = Vec::new();
    for part in path.components() {
        match part {
            Component::Normal(name) => names.push(name.to_owned()),
            Component::ParentDir => return None,
            _ => {}
        }
    }
    names.reverse();
    Some(names)
}

/// What is on the ways to some folders or files.
struct Survey<'a> {
    disk: &'a dyn Disk,
    goal: Goal,
    roots: Vec<(PathBuf, (u64, Id))>,
    /// Each volume, a folder on it, and what counts there.
    ways: Vec<(u64, PathBuf, Way)>,
    steps: HashMap<PathBuf, Step>,
}

impl Survey<'_> {
    /// Goes to a folder or a file, link by link. @param path: where it is. @returns nothing where that can't be told.
    fn walk(&mut self, path: &Path) -> Option<()> {
        let mut at = root(path)?;
        let (mut last, mut rest, mut links) = (self.begin(&at)?, names(path)?, 0);
        while let Some(name) = rest.pop() {
            let is_dotted = name.as_encoded_bytes().first() == Some(&b'.');
            let next = at.join(name);
            let step = match self.steps.get(&next) {
                Some(step) => step.clone(),
                None => self.disk.step(&next)?,
            };
            self.steps.insert(next.clone(), step.clone());
            match step {
                Step::Nothing => {
                    let way = self.way(last.0, &at);
                    if is_dotted { &mut way.dotted } else { &mut way.gaps }.insert(last.1);
                    return Some(());
                }
                Step::Here(serial, id) => {
                    self.way(serial, &next).ids.insert(id);
                    (last, at) = ((serial, id), next);
                }
                Step::Link(serial, id, target) => {
                    self.way(serial, &at).ids.insert(id);
                    links += 1;
                    if links > LINKS {
                        return None;
                    }
                    if target.is_absolute() {
                        at = root(&target)?;
                        last = self.begin(&at)?;
                    } else if target.has_root() {
                        return None;
                    }
                    rest.extend(names(&target)?);
                }
            }
        }
        if self.goal == Goal::Folders {
            self.way(last.0, &at).folders.insert(last.1);
        }
        Some(())
    }

    /// Starts from a root. @param root: it. @returns its place.
    fn begin(&mut self, root: &Path) -> Option<(u64, Id)> {
        if let Some((_, place)) = self.roots.iter().find(|(other, _)| other == root) {
            return Some(*place);
        }
        let place = self.disk.place(root)?;
        self.roots.push((root.to_owned(), place));
        self.way(place.0, root).ids.insert(place.1);
        Some(place)
    }

    /// What counts on a volume. @param serial: the volume. @param place: a folder on it.
    fn way(&mut self, serial: u64, place: &Path) -> &mut Way {
        let at = self.ways.iter().position(|(other, ..)| *other == serial).unwrap_or_else(|| {
            self.ways.push((serial, place.to_owned(), Way::default()));
            self.ways.len() - 1
        });
        &mut self.ways[at].2
    }
}
