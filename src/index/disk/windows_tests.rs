//! What Windows says of real files, and that no change goes untold.

use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::os::windows::fs::symlink_file;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use super::*;
use crate::index::volume::Volume;
use crate::index::{Seen, View, needed};

type Volumes = Mutex<Vec<(u64, Arc<Mutex<Volume>>)>>;

/// A folder of a test's own, with what is known of its volume.
struct Place {
    folder: PathBuf,
    volumes: Volumes,
}

impl Place {
    /// @param name: what tells it from those of other tests. @returns nothing where the volume has no journal, which only a machine of its own may lack.
    fn new(name: &str) -> Option<Self> {
        let folder = std::env::temp_dir().join(format!("lajush-index-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let has_journal = Windows.journal(&folder).is_some();
        assert!(has_journal || std::env::var_os("CI").is_none(), "{} has no change journal", folder.display());
        has_journal.then(|| Self { folder, volumes: Mutex::default() })
    }

    /// Lists the folder and reads its files, as a search does. @returns each name with its text, sorted; and which of the texts were known before.
    fn search(&self) -> (Vec<(String, String)>, Vec<String>) {
        let (view, id) = View::on(&Windows, &self.volumes, &self.folder).unwrap();
        let (mut found, mut known) = (Vec::new(), Vec::new());
        let folder: Seen = view.folder(id, Spot::at(&self.folder)).unwrap();
        for item in folder.items.iter().filter(|item| item.kind == Kind::File) {
            let name = item.name.to_str().unwrap().to_owned();
            let path = self.folder.join(&name);
            let text = view.text(item.id);
            if text.is_some() {
                known.push(name.clone());
            }
            let bytes =
                text.or_else(|| view.read(folder.spot(item, &path))).map_or_else(|| fs::read(&path).unwrap(), |text| text.bytes.to_vec());
            found.push((name, String::from_utf8(bytes).unwrap()));
        }
        found.sort();
        known.sort();
        (found, known)
    }

    /// Fails unless a search finds just what is there, twice. @param what: what was done before.
    fn check(&self, what: &str) {
        for _ in 0..2 {
            let mut there: Vec<_> = fs::read_dir(&self.folder)
                .unwrap()
                .map(Result::unwrap)
                .filter(|entry| entry.file_type().unwrap().is_file())
                .map(|entry| (entry.file_name().into_string().unwrap(), fs::read_to_string(entry.path()).unwrap()))
                .collect();
            there.sort();
            assert_eq!(self.search().0, there, "{what}");
        }
    }

    /// @param name: a file of the folder. @param text: what it is to hold.
    fn write(&self, name: &str, text: &str) {
        fs::write(self.folder.join(name), text).unwrap();
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

#[test]
fn a_folder_is_listed_as_std_does() {
    let Some(place) = Place::new("list") else { return };
    for name in ["b", "a", "Z", "ä ö", "漢字.txt", "a b.rs"] {
        place.write(name, name);
    }
    for at in 0..2_000 {
        place.write(&format!("file {at} with a long name"), "");
    }
    fs::create_dir(place.folder.join("folder")).unwrap();
    let _ = symlink_file("a", place.folder.join("link"));
    let Listing { serial, id, items, open } = Windows.list(Spot::at(&place.folder), 0).unwrap();
    assert_eq!(Windows.place(&place.folder), Some((serial, id)));
    let expected: Vec<_> = fs::read_dir(&place.folder)
        .unwrap()
        .map(Result::unwrap)
        .map(|entry| {
            let kind = entry.file_type().unwrap();
            let kind = if kind.is_symlink() {
                Kind::Other
            } else if kind.is_dir() {
                Kind::Folder
            } else {
                Kind::File
            };
            (entry.file_name(), kind)
        })
        .collect();
    let names: Vec<_> = items.iter().map(|item| (item.name.clone(), item.kind)).collect();
    assert_eq!(names, expected);
    let folder = open.unwrap();
    // @param name: something in the folder. @returns where it is, with and without the open folder.
    let ways = |name: &str| {
        let path = place.folder.join(name);
        let id = items.iter().find(|item| item.name == *name).map_or(0, |item| item.id);
        (path, id)
    };
    for name in ["漢字.txt", "ä ö", "Z", "file 7 with a long name"] {
        let (path, id) = ways(name);
        let text = if name.starts_with("file") { "" } else { name };
        let expected = Some((serial, id, text.as_bytes().into()));
        assert_eq!(Windows.read(Spot::at(&path), 0, 100), expected, "{name}");
        assert_eq!(Windows.read(Spot { path: &path, listed: Some((&folder, id)) }, serial, 100), expected, "{name}");
    }
    for (name, is_folder) in [("folder", true), ("none", false), ("a", false)] {
        let (path, id) = ways(name);
        for spot in [Spot::at(&path), Spot { path: &path, listed: Some((&folder, id)) }] {
            let listing = Windows.list(spot, serial);
            assert_eq!(
                listing.map(|listing| (listing.serial, listing.id, listing.items.len())),
                is_folder.then_some((serial, id, 0)),
                "{name}"
            );
            assert_eq!(Windows.read(spot, serial, 100).is_some(), name == "a", "{name}");
        }
    }
}

#[test]
fn a_file_is_read_whole_however_long_it_is() {
    let Some(place) = Place::new("long") else { return };
    let folder = Windows.list(Spot::at(&place.folder), 0).unwrap().open.unwrap();
    let path = place.folder.join("a");
    let text: Vec<u8> = (0..3 * ROOM + 5).map(|n| (n % 251) as u8).collect();
    for len in [0, 1, ROOM - 1, ROOM, ROOM + 1, 2 * ROOM, 3 * ROOM + 5] {
        fs::write(&path, &text[..len]).unwrap();
        for spot in [Spot::at(&path), Spot { path: &path, listed: Some((&folder, 1)) }] {
            // @param most: so much may be read.
            let read = |most: usize| Windows.read(spot, 1, most).map(|(_, _, bytes)| bytes);
            assert_eq!(read(len).as_deref(), Some(&text[..len]), "{len}");
            assert!(len == 0 || read(len - 1).is_none(), "{len}");
        }
    }
}

#[test]
fn a_file_that_somebody_uses_is_not_kept() {
    let Some(place) = Place::new("used") else { return };
    place.write("a", "text");
    let path = place.folder.join("a");
    // @returns whether it can be kept.
    let is_kept = || Windows.read(Spot::at(&path), 0, 100).is_some();
    assert!(is_kept() && Windows.read(Spot::at(&path), 0, 3).is_none() && Windows.read(Spot::at(&place.folder), 0, 100).is_none());
    let reader = File::open(&path).unwrap();
    assert!(!is_kept());
    drop(reader);
    assert!(is_kept());
    let writer = OpenOptions::new().append(true).open(&path).unwrap();
    assert!(!is_kept());
    drop(writer);
    let file = OpenOptions::new().read(true).write(true).open(&path).unwrap();
    // SAFETY: nobody else writes to the file.
    let map = unsafe { memmap2::MmapMut::map_mut(&file) }.unwrap();
    assert!(!is_kept());
    drop(file);
    assert!(!is_kept());
    drop(map);
    assert!(is_kept());
}

#[test]
fn every_change_is_told() {
    let Some(place) = Place::new("change") else { return };
    // @param name: a file's.
    let path = |name: &str| place.folder.join(name);
    let other = place.folder.join("other");
    fs::create_dir(&other).unwrap();
    for name in ["a", "b", "c"] {
        place.write(name, name);
    }
    place.check("nothing");
    assert_eq!(place.search().1, ["a", "b", "c"]);

    let mut held = OpenOptions::new().append(true).open(path("a")).unwrap();
    place.check("a file was opened");
    for turn in 0..3 {
        held.write_all(b" more").unwrap();
        place.check(&format!("a held file grew, {turn}"));
    }
    drop(held);
    place.check("it was closed");
    assert_eq!(place.search().1, ["a", "b", "c"]);

    let mut held = OpenOptions::new().write(true).open(path("a")).unwrap();
    for turn in 0..3 {
        held.seek(SeekFrom::Start(0)).unwrap();
        held.write_all(turn.to_string().as_bytes()).unwrap();
        place.check(&format!("a held file was written over, {turn}"));
    }
    held.set_len(1).unwrap();
    place.check("it was cut");
    drop(held);

    place.write("d", "new");
    place.check("a file was made");
    fs::rename(path("d"), path("e")).unwrap();
    place.check("it was renamed");
    fs::rename(path("e"), path("b")).unwrap();
    place.check("it took another's place");
    fs::rename(path("b"), other.join("b")).unwrap();
    place.check("it was moved away");
    fs::rename(other.join("b"), path("b")).unwrap();
    place.check("it was moved back");
    fs::hard_link(path("a"), path("a2")).unwrap();
    place.check("it got a further name");
    fs::hard_link(path("a"), other.join("a3")).unwrap();
    place.check("it got a name elsewhere");
    fs::hard_link(other.join("a3"), path("a4")).unwrap();
    place.check("it got one from there");
    fs::write(other.join("a3"), "by another name").unwrap();
    place.check("it was written by another name");
    fs::remove_file(path("a2")).unwrap();
    place.check("a name was removed");
    fs::remove_file(path("a")).unwrap();
    place.check("the first name was removed");
    fs::copy(path("c"), path("f")).unwrap();
    place.check("a file was copied");
    fs::remove_file(path("c")).unwrap();
    place.check("a file was removed");
}

#[test]
fn a_file_that_is_renamed_again_and_again_by_one_handle_is_told() {
    use windows_sys::Win32::Storage::FileSystem::{DELETE, FILE_RENAME_INFO, FileRenameInfo, SetFileInformationByHandle};
    let Some(place) = Place::new("rename") else { return };
    place.write("a", "text");
    place.check("nothing");
    let held = OpenOptions::new().access_mode(DELETE | SYNCHRONIZE).share_mode(7).open(place.folder.join("a")).unwrap();
    for name in ["b", "c", "d", "a", "b"] {
        let to: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(place.folder.join(name).as_os_str()).collect();
        let mut words = vec![0_u64; size_of::<FILE_RENAME_INFO>() / 8 + to.len()];
        let info = words.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        let bytes = u32::try_from(size_of_val(&*to)).unwrap();
        // SAFETY: the words have room for the structure with the whole name.
        let done = unsafe {
            (*info).FileNameLength = bytes;
            to.as_ptr().copy_to(std::ptr::addr_of_mut!((*info).FileName).cast(), to.len());
            SetFileInformationByHandle(held.as_raw_handle(), FileRenameInfo, info.cast(), u32::try_from(size_of_val(&*words)).unwrap())
        };
        assert_ne!(done, 0, "{name}: {}", io::Error::last_os_error());
        let names: Vec<String> = place.search().0.into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, [name]);
    }
}

#[test]
fn nothing_old_is_seen_while_others_write() {
    let Some(place) = Place::new("race") else { return };
    let is_over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for other in 0..2 {
            let (place, is_over) = (&place, &is_over);
            scope.spawn(move || {
                let mut turn = 0_u32;
                while !is_over.load(Relaxed) {
                    turn += 1;
                    let (from, to) = (format!("tmp{other}"), format!("other{other}"));
                    place.write(&from, &turn.to_string());
                    let _ = fs::rename(place.folder.join(&from), place.folder.join(&to));
                }
            });
        }
        let begun = std::time::Instant::now();
        let mut turn = 0_u32;
        while begun.elapsed().as_secs() < 3 {
            turn += 1;
            let (name, gone) = (format!("own{}", turn % 7), format!("own{}", (turn + 3) % 7));
            place.write(&name, &turn.to_string());
            let _ = fs::remove_file(place.folder.join(&gone));
            let (view, id) = View::on(&Windows, &place.volumes, &place.folder).unwrap();
            let folder = view.folder(id, Spot::at(&place.folder)).unwrap();
            assert!(folder.items.iter().all(|item| item.name != *gone), "{gone} is gone, {turn}");
            let own = folder.items.iter().find(|item| item.name == *name).unwrap_or_else(|| panic!("{name} is there, {turn}"));
            let path = place.folder.join(&name);
            let text = view.text(own.id).or_else(|| view.read(folder.spot(own, &path)));
            if let Some(text) = text {
                assert_eq!(*text.bytes, *turn.to_string().as_bytes(), "{name}");
            }
        }
        is_over.store(true, Relaxed);
    });
}

#[test]
fn a_long_text_is_told_without_being_read() {
    let Some(place) = Place::new("sign") else { return };
    place.write("a", &"some words in many lines\n".repeat(10_000));
    let (_, _, bytes) = Windows.read(Spot::at(&place.folder.join("a")), 0, 1 << 20).unwrap();
    let text = crate::index::Text::new(bytes);
    text.sign();
    // @param pattern: what is looked for.
    let holds = |pattern: &str| text.may_hold(&needed(&regex_syntax::parse(pattern).unwrap()).unwrap());
    assert!(holds("many lines") && !holds("needle"));
}
