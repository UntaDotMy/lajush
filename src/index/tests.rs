//! The index with a disk that a test holds in its hand.

use std::collections::HashMap;
use std::path::PathBuf;

use super::block::Filling;
use super::routes::{Routes, recall, remembered_on};
use super::volume::reason;
use super::*;
use brush_core::pathsearch::{Outcome, Wanted};

/// A folder's number, and what is in it.
type Listed = (Id, Vec<(&'static str, Id, Kind)>);

/// What a test says of its disk, and how often it was asked.
#[derive(Default)]
struct Told {
    folders: HashMap<PathBuf, Listed>,
    files: HashMap<PathBuf, (Id, &'static str)>,
    links: HashMap<PathBuf, (Id, PathBuf)>,
    changes: Vec<Change>,
    is_gone: bool,
    lists: usize,
    reads: usize,
}

/// A disk whose files are what a test says.
struct Fake(&'static Mutex<Told>);

impl Disk for Fake {
    /// @param folder: which.
    fn place(&self, folder: &Path) -> Option<(u64, Id)> {
        Some((7, locked(self.0).folders.get(folder)?.0))
    }

    /// @param path: which.
    fn step(&self, path: &Path) -> Option<Step> {
        let told = locked(self.0);
        let link = told.links.get(path).map(|(id, target)| Step::Link(7, *id, target.clone()));
        let id = told.folders.get(path).map(|(id, _)| id).or_else(|| told.files.get(path).map(|(id, _)| id));
        Some(link.or_else(|| id.map(|id| Step::Here(7, *id))).unwrap_or(Step::Nothing))
    }

    /// @param _folder: any on it.
    fn journal(&self, _folder: &Path) -> Option<Box<dyn Journal>> {
        locked(self.0).is_gone = false;
        Some(Box::new(Fake(self.0)))
    }

    /// @param folder: which. @param serial: the volume.
    fn list(&self, folder: Spot<'_>, serial: u64) -> Option<Listing> {
        let mut told = locked(self.0);
        told.lists += 1;
        let Spot::At(folder) = folder else { return None };
        let (id, items) = told.folders.get(folder)?;
        let items =
            items.iter().map(|(name, id, kind)| Item { name: (*name).into(), id: *id, kind: *kind, size: 0, is_hidden: false }).collect();
        Some(Listing { serial, id: *id, items, open: None })
    }

    /// @param file: which. @param serial: the volume. @param most: how long it may be.
    fn read(&self, file: Spot<'_>, serial: u64, most: usize) -> Result<(u64, Id, Bytes), Unread> {
        let mut told = locked(self.0);
        told.reads += 1;
        let Spot::At(file) = file else { return Err(Unread::Never) };
        let (id, text) = told.files.get(file).filter(|(_, text)| text.len() <= most).ok_or(Unread::Never)?;
        Ok((serial, *id, text.as_bytes().into()))
    }
}

impl Journal for Fake {
    /// @param each: gets them.
    fn changes(&mut self, each: &mut dyn FnMut(Change)) -> bool {
        let mut told = locked(self.0);
        told.changes.drain(..).for_each(each);
        !told.is_gone
    }
}

/// A disk with the folder `/a` that holds `one` and `two`, and what is known of it.
fn new() -> (&'static Fake, Volumes) {
    let told: &'static Mutex<Told> = Box::leak(Box::default());
    {
        let mut told = locked(told);
        told.folders.insert("/a".into(), (1, vec![("one", 11, Kind::File), ("two", 12, Kind::File)]));
        told.files.insert("/a/one".into(), (11, "first text"));
        told.files.insert("/a/two".into(), (12, "second text"));
    }
    (Box::leak(Box::new(Fake(told))), Mutex::default())
}

/// Lists `/a` and reads all it holds. @param disk: the disk. @param volumes: what is known. @param meanwhile: done before the search is over. @returns the texts, and how often the disk was asked for names and texts.
fn search(disk: &'static Fake, volumes: &Volumes, meanwhile: impl FnOnce()) -> (Vec<String>, usize, usize) {
    let asked = || {
        let told = locked(disk.0);
        (told.lists, told.reads)
    };
    let before = asked();
    let (view, id) = View::on(disk, volumes, Path::new("/a")).unwrap();
    let folder = view.folder(id, Spot::At(Path::new("/a"))).unwrap();
    // @param item: a file.
    let text = |item: &Item| {
        let text = view.text(item.id).or_else(|| view.read(Spot::At(&Path::new("/a").join(&item.name))));
        String::from_utf8(text.unwrap().bytes().to_vec()).unwrap()
    };
    let texts = folder.items.iter().map(text).collect();
    meanwhile();
    drop(view);
    let after = asked();
    (texts, after.0 - before.0, after.1 - before.1)
}

/// Has the journal tell of a change. @param disk: the disk. @param id: what changed. @param parent: where it is. @param reason: how.
fn tell(disk: &Fake, id: Id, parent: Id, reason: u32) {
    locked(disk.0).changes.push(Change { id, parent, reason, is_dotted: false });
}

#[test]
fn the_disk_is_asked_once_and_again_for_what_changed() {
    let (disk, volumes) = new();
    let texts = vec!["first text".to_owned(), "second text".to_owned()];
    assert_eq!(search(disk, &volumes, || ()), (texts.clone(), 1, 2));
    assert_eq!(search(disk, &volumes, || ()), (texts, 0, 0));

    locked(disk.0).files.insert("/a/one".into(), (11, "written over"));
    tell(disk, 11, 1, reason::TEXT);
    let texts = vec!["written over".to_owned(), "second text".to_owned()];
    assert_eq!(search(disk, &volumes, || ()), (texts.clone(), 0, 1));
    tell(disk, 99, 98, reason::ALL & !reason::NAMES);
    assert_eq!(search(disk, &volumes, || ()), (texts.clone(), 0, 0));

    for reason in [reason::MADE, reason::REMOVED, reason::RENAMED, reason::LINK, reason::NAMES, reason::BASIC] {
        tell(disk, 13, 1, reason);
        assert_eq!(search(disk, &volumes, || ()), (texts.clone(), 1, 0), "{reason:x}");
    }
    tell(disk, 1, 0, reason::RIGHTS);
    assert_eq!(search(disk, &volumes, || ()), (texts.clone(), 1, 0));
    tell(disk, 12, 1, reason::RIGHTS);
    assert_eq!(search(disk, &volumes, || ()), (texts.clone(), 0, 1));
    tell(disk, 12, 1, reason::RENAMED);
    assert_eq!(search(disk, &volumes, || ()), (texts, 1, 1));
}

/// Nor where another search, begun and ended within, is the first to hear of it.
#[test]
fn what_changes_while_it_is_searched_is_not_kept() {
    let (disk, volumes) = new();
    let texts = vec!["first text".to_owned(), "second text".to_owned()];
    let change = || tell(disk, 12, 1, reason::TEXT);
    assert_eq!(search(disk, &volumes, change), (texts.clone(), 1, 2));
    let other = || {
        tell(disk, 12, 1, reason::TEXT | reason::RENAMED);
        search(disk, &volumes, || ());
        locked(disk.0).lists = 0;
        locked(disk.0).reads = 0;
    };
    assert_eq!(search(disk, &volumes, || ()), (texts.clone(), 0, 1));
    let (view, id) = View::on(disk, &volumes, Path::new("/a")).unwrap();
    other();
    view.folder(id, Spot::At(Path::new("/a"))).unwrap();
    drop(view);
    assert_eq!(search(disk, &volumes, || ()), (texts.clone(), 0, 0));
    tell(disk, 9, 9, reason::NAMES);
    let relinked = || tell(disk, 9, 9, reason::NAMES);
    assert_eq!(search(disk, &volumes, relinked), (texts.clone(), 1, 0));
    assert_eq!(search(disk, &volumes, || ()), (texts, 1, 0));
}

#[test]
fn all_is_forgotten_where_the_journal_cannot_tell() {
    let (disk, volumes) = new();
    search(disk, &volumes, || ());
    locked(disk.0).is_gone = true;
    let (_, lists, reads) = search(disk, &volumes, || ());
    assert_eq!((lists, reads), (1, 2));
    assert_eq!(locked(&volumes).len(), 1);
    let lost = || locked(disk.0).is_gone = true;
    tell(disk, 1, 0, reason::RIGHTS);
    tell(disk, 11, 1, reason::TEXT);
    assert_eq!(search(disk, &volumes, lost).1, 1);
    let (_, lists, reads) = search(disk, &volumes, || ());
    assert_eq!((lists, reads), (1, 2));
}

#[test]
fn what_a_search_kept_is_signed_after_it() {
    let (disk, volumes) = new();
    search(disk, &volumes, || ());
    // @returns how many texts are not signed.
    let left = || locked(&locked(&volumes)[0].1).unsigned().len();
    assert_eq!(left(), 2);
    sign(&volumes);
    assert_eq!(left(), 0);
}

/// The folder `/b` has the same files under further names: nobody would tell of it if one of them changed.
#[test]
fn one_look_tells_of_a_whole_folder() {
    let (disk, volumes) = new();
    for (name, id, text) in [("three", 13, "third text"), ("four", 14, "fourth text")] {
        locked(disk.0).folders.get_mut(Path::new("/a")).unwrap().1.push((name, id, Kind::File));
        locked(disk.0).files.insert(Path::new("/a").join(name), (id, text));
    }
    // @param string: is looked for. @returns whether no file of the folder holds it, as far as one look tells.
    let holds_none = |string: &str| View::on(disk, &volumes, Path::new("/a")).unwrap().0.holds_none(1, &[string.as_bytes().to_vec()]);
    search(disk, &volumes, || ());
    assert!(!holds_none("needle"));
    sign(&volumes);
    assert!(holds_none("needle") && !holds_none("fourth"));
    locked(disk.0).files.insert("/a/two".into(), (12, "a needle"));
    tell(disk, 12, 1, reason::TEXT);
    assert!(!holds_none("needle") && !holds_none("nowhere"));
    search(disk, &volumes, || ());
    sign(&volumes);
    assert!(!holds_none("needle") && holds_none("nowhere"));
    let other = locked(disk.0).folders[Path::new("/a")].1.clone();
    locked(disk.0).folders.insert("/b".into(), (2, other));
    let (view, id) = View::on(disk, &volumes, Path::new("/b")).unwrap();
    view.folder(id, Spot::At(Path::new("/b"))).unwrap();
    drop(view);
    sign(&volumes);
    let (view, _) = View::on(disk, &volumes, Path::new("/b")).unwrap();
    let nowhere = [b"nowhere".to_vec()];
    assert!(view.holds_none(1, &nowhere) && !view.holds_none(2, &nowhere));
    drop(view);
    tell(disk, 13, 1, reason::RENAMED);
    assert!(!holds_none("nowhere"));
}

#[test]
fn the_last_texts_of_a_block_are_moved_out_of_it() {
    let volumes: Volumes = Mutex::default();
    let mut volume = Volume::new(Box::new(Fake(Box::leak(Box::default()))));
    let (start, known) = volume.begin().unwrap();
    drop(known);
    let mut filling = Filling::default();
    let texts = (0..4_u8).map(|id| (Id::from(id), Arc::new(Text::new(filling.copy(&[id; 1_000]))))).collect();
    volume.end(start, Fresh { folders: Vec::new(), texts });
    locked(&volumes).push((7, Arc::new(Mutex::new(volume))));
    // @returns the texts that are kept, each with the size of its block.
    let kept = || {
        let (start, known) = locked(&locked(&volumes)[0].1).begin().unwrap();
        let mut texts: Vec<_> = known.texts.iter().map(|(id, text)| (*id, text.bytes().to_vec(), text.bytes.block().1)).collect();
        drop(known);
        locked(&locked(&volumes)[0].1).end(start, Fresh::default());
        texts.sort();
        texts
    };
    assert!(kept().iter().all(|(.., size)| *size == 1 << 20));
    tidy(&volumes);
    assert_eq!(kept(), (0..4).map(|id| (Id::from(id), vec![id; 1_000], 4_000)).collect::<Vec<_>>());
    rest(&volumes);
    assert_eq!(kept().len(), 4, "what rests is still there");
}

#[test]
fn what_nobody_asks_for_is_forgotten() {
    let (disk, volumes) = new();
    search(disk, &volumes, || ());
    let (now, idle) = (Instant::now(), Duration::from_mins(1));
    let is_told = std::cell::Cell::new(false);
    assert!(!forget(&volumes, now, idle, || is_told.set(true)) && !is_told.get());
    assert!(forget(&volumes, now + idle, idle, || is_told.set(true)) && is_told.get());
    let (_, lists, reads) = search(disk, &volumes, || ());
    assert_eq!((lists, reads), (1, 2));
}

#[test]
fn a_text_without_what_is_needed_is_told() {
    // @param bytes: what it holds. @param is_signed: whether there was time to sign it.
    let text = |bytes: &[u8], is_signed: bool| {
        let text = Text::new(Bytes::from(bytes));
        if is_signed {
            text.sign();
        }
        text
    };
    let quick = text(b"The Quick brown fox\njumps over", true);
    // @param pattern: a pattern. @returns what each match holds.
    let needs = |pattern: &str| needed(&regex_syntax::parse(pattern).unwrap());
    let cases = [
        ("quick", Some(true)),
        ("QUICK", Some(true)),
        ("slow", Some(false)),
        ("br.wn fox", Some(true)),
        ("br.wn cat", Some(false)),
        ("(?i)JUMPS", Some(true)),
        ("(?i)HARDLY", Some(false)),
        ("(slow|quick)", Some(true)),
        ("(slow|quiet)", Some(false)),
        (r"\bfox\b", Some(true)),
        ("(over)+", Some(true)),
        ("(under)+", Some(false)),
        ("(over)*", None),
        ("ab|slow", None),
        ("[a-z]+", None),
        ("fo", None),
        ("", None),
    ];
    for (pattern, may) in cases {
        assert_eq!(needs(pattern).map(|strings| quick.may_hold(&strings)), may, "{pattern}");
    }
    assert_eq!(needs("ab.cdef.ghijk"), Some(vec![b"ghijk".to_vec()]));
    for bytes in [&b"ab"[..], b""] {
        assert!(!text(bytes, true).may_hold(&[b"abc".to_vec()]) && text(bytes, false).may_hold(&[b"abc".to_vec()]));
    }
}

#[test]
fn no_more_is_kept_than_there_is_room_for() {
    let mut volume = Volume::new(Box::new(Fake(Box::leak(Box::default()))));
    let count = 2 * MOST / LARGE;
    for id in 0..count as Id {
        let (start, known) = volume.begin().unwrap();
        drop(known);
        let text = Text::new(Bytes::from(&*vec![b'a'; LARGE]));
        text.used.store(start, Relaxed);
        volume.end(start, Fresh { folders: Vec::new(), texts: vec![(id, Arc::new(text))] });
    }
    let (_, known) = volume.begin().unwrap();
    let mut kept: Vec<_> = known.texts.keys().copied().collect();
    kept.sort_unstable();
    assert_eq!(kept, (count as Id / 2..count as Id).collect::<Vec<_>>());
}

/// What a test asks for programs.
struct Shell {
    disk: &'static Fake,
    volumes: Volumes,
    routes: Routes,
}

impl Shell {
    /// A disk with the folders `one` and `two/bin`, a link `now` to `two`, and nothing else.
    fn new() -> Self {
        let (disk, volumes) = new();
        let mut told = locked(disk.0);
        for (at, id) in [("", 1), ("one", 2), ("two", 3), ("two/bin", 4), ("three", 5)] {
            told.folders.insert(Self::path(at), (id, Vec::new()));
        }
        told.links.insert(Self::path("now"), (6, Self::path("two")));
        told.links.insert(Self::path("round"), (7, "round".into()));
        drop(told);
        Self { disk, volumes, routes: Mutex::default() }
    }

    /// @param at: a place on the disk.
    fn path(at: &str) -> PathBuf {
        Path::new(if cfg!(windows) { r"C:\" } else { "/" }).join(at)
    }

    /// Looks for a program. @param folders: those of `PATH`. @param name: its name. @param found: what a search finds. @param meanwhile: done while that is on. @returns whether there was one.
    fn look(&self, folders: &[&str], name: &str, found: (Option<&str>, bool), meanwhile: impl Fn()) -> bool {
        let path = std::env::join_paths(folders.iter().map(|at| if at.starts_with('.') { at.into() } else { Self::path(at) })).unwrap();
        let has_searched = std::cell::Cell::new(false);
        let outcome = Outcome { path: found.0.map(PathBuf::from), is_lasting: found.1 };
        let asked = (name.to_owned(), Wanted::Executable);
        let result = recall(self.disk, &self.volumes, &self.routes, path.to_str().unwrap(), asked, &|| {
            has_searched.set(true);
            meanwhile();
            outcome.clone()
        });
        assert_eq!(result, outcome.path);
        has_searched.get()
    }

    /// How many searches there are until none is needed, of ten. @param folders: those of `PATH`.
    fn needed(&self, folders: &[&str]) -> usize {
        (0..10).take_while(|_| self.look(folders, "a", (Some("a"), true), || ())).count()
    }
}

#[test]
fn a_program_is_looked_for_until_its_place_is_known() {
    let shell = Shell::new();
    assert_eq!(shell.needed(&["one", "now/bin", "none/bin"]), 2);
    for (name, found) in [("b", Some("b")), ("c", None)] {
        assert!(shell.look(&["one", "now/bin", "none/bin"], name, (found, true), || ()));
        assert!(!shell.look(&["one", "now/bin", "none/bin"], name, (found, true), || ()));
    }
    for _ in 0..3 {
        assert!(shell.look(&["one", "now/bin", "none/bin"], "link", (Some("x"), false), || ()));
    }
    assert_eq!(shell.needed(&["one"]), 2);
    assert_eq!(shell.needed(&["one", "now/bin", "none/bin"]), 0);
    for odd in [&["one", "."][..], &["round/bin"]] {
        assert_eq!(shell.needed(odd), 10, "{odd:?}");
    }
}

#[test]
fn a_change_where_programs_are_has_them_looked_for_again() {
    let folders = ["one", "now/bin", "none/bin"];
    let any = [reason::TEXT, reason::MADE, reason::REMOVED, reason::RIGHTS, reason::RENAMED, reason::LINK, reason::BASIC];
    let made = [reason::MADE, reason::RENAMED];
    let shell = Shell::new();
    assert_eq!(shell.needed(&folders), 2);
    // @param change: what the journal says. @returns whether there was a search after it.
    let is_heard = |change: (Id, Id, u32)| {
        let (id, parent, reason) = change;
        tell(shell.disk, id, parent, reason);
        let needed = shell.needed(&folders);
        assert!(needed <= 2, "{needed}");
        needed > 0
    };
    for reason in any {
        for (id, parent) in [(90, 2), (90, 4), (2, 1), (3, 1), (4, 3), (6, 1), (1, 0)] {
            assert!(is_heard((id, parent, reason)), "{id} {parent} {reason:x}");
        }
        for (id, parent) in [(90, 3), (5, 1), (90, 5), (90, 91)] {
            assert_eq!(is_heard((id, parent, reason)), parent == 1 && made.contains(&reason), "{id} {parent} {reason:x}");
        }
    }
    assert!(is_heard((90, 91, reason::NAMES)));
}

#[test]
fn what_is_found_while_something_changes_is_not_kept() {
    let shell = Shell::new();
    let change = || tell(shell.disk, 90, 2, reason::MADE);
    assert!(shell.look(&["one"], "a", (None, true), || ()));
    for _ in 0..9 {
        assert!(shell.look(&["one"], "a", (None, true), change));
    }
    assert!((1..=9).contains(&shell.needed(&["one"])));
    assert_eq!(shell.needed(&["one"]), 0);
    assert!(shell.look(&["one"], "b", (None, true), change));
    assert!(shell.look(&["one"], "b", (None, true), || ()));
    assert_eq!(shell.needed(&["one"]), 1);
    locked(shell.disk.0).is_gone = true;
    assert_eq!(shell.needed(&["one"]), 2);
}

#[test]
fn what_comes_of_files_is_kept_until_one_of_them_changes() {
    let shell = Shell::new();
    locked(shell.disk.0).files.insert(Shell::path("two/.rules"), (8, "text"));
    let files = ["two/.rules", "two/bin/.rules", "three/none", "three/none/.rules", "now/.rules"];
    let memos = Mutex::default();
    // @param key: what else it depends on. @param is_lasting: whether it may be kept. @returns how often it is made until it is kept, of ten times.
    let made = |key: u8, is_lasting: bool| {
        let made = std::cell::Cell::new(0);
        for turn in 1..=10 {
            let paths = || files.iter().map(|at| Shell::path(at)).collect();
            // @param _is_kept: whether it is wanted for longer.
            let make = |_is_kept: bool| {
                made.set(turn);
                ("rules", is_lasting)
            };
            assert_eq!(remembered_on(shell.disk, &shell.volumes, &memos, key, paths, make), "rules");
        }
        made.get()
    };
    assert_eq!((made(1, true), made(1, true), made(2, true), made(1, true)), (2, 0, 2, 0));
    assert_eq!((made(3, false), made(3, false)), (10, 10));
    // @param change: what the journal says, and whether the name begins with a dot. @returns whether it is made again.
    let is_heard = |change: (Id, Id, u32, bool)| {
        let (id, parent, reason, is_dotted) = change;
        locked(shell.disk.0).changes.push(Change { id, parent, reason, is_dotted });
        let needed = made(1, true);
        assert!(needed <= 2, "{needed}");
        needed > 0
    };
    for change in [
        (8, 3, reason::TEXT, true),
        (8, 3, reason::REMOVED, true),
        (3, 1, reason::RENAMED, false),
        (6, 1, reason::LINK, false),
        (90, 4, reason::MADE, true),
        (90, 4, reason::RENAMED, true),
        (90, 5, reason::MADE, false),
        (90, 91, reason::NAMES, false),
    ] {
        assert!(is_heard(change), "{change:?}");
    }
    for change in [
        (90, 4, reason::MADE, false),
        (90, 4, reason::TEXT, true),
        (90, 3, reason::MADE, true),
        (90, 2, reason::MADE, true),
        (90, 1, reason::MADE, true),
        (90, 5, reason::TEXT, false),
    ] {
        assert!(!is_heard(change), "{change:?}");
    }
}
