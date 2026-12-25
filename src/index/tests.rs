//! The index with a disk that a test holds in its hand.

use std::collections::HashMap;
use std::path::PathBuf;

use super::volume::reason;
use super::*;

/// A folder's number, and what is in it.
type Listed = (Id, Vec<(&'static str, Id, Kind)>);

/// What a test says of its disk, and how often it was asked.
#[derive(Default)]
struct Told {
    folders: HashMap<PathBuf, Listed>,
    files: HashMap<PathBuf, (Id, &'static str)>,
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
        let items = items.iter().map(|(name, id, kind)| Item { name: (*name).into(), id: *id, kind: *kind, size: 0 }).collect();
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
        String::from_utf8(text.unwrap().look().unwrap().to_vec()).unwrap()
    };
    let texts = folder.items.iter().map(text).collect();
    meanwhile();
    drop(view);
    let after = asked();
    (texts, after.0 - before.0, after.1 - before.1)
}

/// Has the journal tell of a change. @param disk: the disk. @param id: what changed. @param parent: where it is. @param reason: how.
fn tell(disk: &Fake, id: Id, parent: Id, reason: u32) {
    locked(disk.0).changes.push(Change { id, parent, reason });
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

    for reason in [reason::MADE, reason::REMOVED, reason::RENAMED, reason::LINK, reason::NAMES] {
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
    let texts: Vec<_> = (0..4_u8).map(|id| (Id::from(id), Arc::new(Text::new(filling.copy(&[id; 1_000])).unwrap()))).collect();
    // The memory of this one is used for something else before it can be moved.
    let lost = Arc::new(Text::new(Bytes::from(&b"lost"[..])).unwrap());
    let texts = texts.into_iter().chain([(4, Arc::clone(&lost))]).collect();
    volume.end(start, Fresh { folders: Vec::new(), texts });
    locked(&volumes).push((7, Arc::new(Mutex::new(volume))));
    // @returns the texts that are kept, each with the size of its block.
    let kept = || {
        let (start, known) = locked(&locked(&volumes)[0].1).begin().unwrap();
        let texts = known.texts.iter().filter_map(|(id, text)| Some((*id, text.look()?.to_vec(), text.bytes.block().1)));
        let mut texts: Vec<_> = texts.collect();
        drop(known);
        locked(&locked(&volumes)[0].1).end(start, Fresh::default());
        texts.sort();
        texts
    };
    assert_eq!(kept().iter().map(|(.., size)| *size).collect::<Vec<_>>(), [1 << 20, 1 << 20, 1 << 20, 1 << 20, 4]);
    lost.bytes.lose();
    tidy(&volumes);
    assert_eq!(kept(), (0..4).map(|id| (Id::from(id), vec![id; 1_000], 4_000)).collect::<Vec<_>>());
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
        let text = Text::new(Bytes::from(bytes)).unwrap();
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
        let text = Text::new(Bytes::from(&*vec![b'a'; LARGE])).unwrap();
        text.used.store(start, Relaxed);
        volume.end(start, Fresh { folders: Vec::new(), texts: vec![(id, Arc::new(text))] });
    }
    let (_, known) = volume.begin().unwrap();
    let mut kept: Vec<_> = known.texts.keys().copied().collect();
    kept.sort_unstable();
    assert_eq!(kept, (count as Id / 2..count as Id).collect::<Vec<_>>());
}
