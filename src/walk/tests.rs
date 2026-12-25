use std::fs;
use std::path::{Path, PathBuf};

use ignore::overrides::OverrideBuilder;
use ignore::types::TypesBuilder;

use super::{How, Plan, View, Want, below, error_text, with};

/// A folder for one test, which goes with it.
struct Scratch(PathBuf);

impl Scratch {
    /// @param name: the test's.
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lajush-walk-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Numbers that look random and are the same in every run.
struct Dice(u64);

impl Dice {
    /// @param sides: how many there are to choose from.
    fn throw(&mut self, sides: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % sides
    }

    /// @param from: what to choose from.
    fn one<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.throw(from.len())]
    }
}

/// Makes a folder with files of rules in some places. @param dice: chooses. @param dir: the folder. @param depth: so many more may be below it.
fn grow(dice: &mut Dice, dir: &Path, depth: usize) {
    const RULES: [&str; 18] = [
        "*.txt",
        "!a.txt",
        "/b",
        "d/",
        "**/c",
        "a*",
        "!*/",
        "#x",
        "\\!a",
        "[",
        "b/c",
        "{a,b}",
        "!.h",
        "/d/*",
        "!/d/a.txt",
        "c/**",
        "*.r?",
        "!b",
    ];
    fs::create_dir_all(dir).unwrap();
    for _ in 0..dice.throw(9) {
        let name = dice.one(&["a.txt", "b", "c", "d", ".h", "e.rs", "B", "f-g", ".i"]);
        if depth > 0 && dice.throw(3) > 0 && !dir.join(name).is_file() {
            grow(dice, &dir.join(name), depth - 1);
        } else if !dir.join(name).exists() {
            fs::write(dir.join(name), vec![b'x'; dice.throw(20)]).unwrap();
        }
    }
    for name in [".gitignore", ".ignore", ".rgignore"] {
        if dice.throw(4) == 0 {
            let lines: Vec<_> = (0..dice.throw(4)).map(|_| dice.one(&RULES)).collect();
            fs::write(dir.join(name), lines.join("\n")).unwrap();
        }
    }
    match dice.throw(14) {
        0 | 1 if !dir.join(".git").is_file() => {
            fs::create_dir_all(dir.join(".git/info")).unwrap();
            fs::write(dir.join(".git/info/exclude"), dice.one(&RULES)).unwrap();
        }
        2 => fs::write(dir.join(".git"), dice.one(&["gitdir: /nothing", "x", ""])).unwrap_or_default(),
        3 => fs::create_dir_all(dir.join(".jj")).unwrap(),
        _ => {}
    }
}

/// @param dice: chooses. @param cwd: the folder that globs are relative to.
fn some_how(dice: &mut Dice, cwd: &Path) -> How {
    let mut globs = OverrideBuilder::new(cwd);
    if dice.throw(4) == 0 {
        globs.add(dice.one(&["*.txt", "!*.txt", "!d", "b/**", ".h"])).unwrap();
    }
    let mut types = TypesBuilder::new();
    types.add_defaults();
    if dice.throw(4) == 0 {
        if dice.throw(2) == 0 {
            types.select("txt")
        } else {
            types.negate("rust")
        };
    }
    let mut flag = || dice.throw(4) > 0;
    let mut how = How {
        hidden: flag(),
        dot: flag(),
        parents: flag(),
        git: flag(),
        exclude: flag(),
        global: false,
        named: flag().then_some(".rgignore"),
        ignore_case: !flag(),
        require_git: flag(),
        globs: globs.build().unwrap(),
        types: types.build().unwrap(),
        max_depth: (!flag()).then_some(2),
        max_size: (!flag()).then_some(10),
        ..How::new(cwd)
    };
    if dice.throw(4) == 0 {
        let file = cwd.join("given");
        fs::write(&file, dice.one(&["a.txt", "/b\n!b/c", "d", "["])).unwrap();
        how.heed(&file);
    }
    how
}

#[test]
fn a_walk_leaves_out_what_the_crate_does() {
    let mut dice = Dice(7);
    for round in 0..120 {
        let scratch = Scratch::new("rules");
        let top = scratch.path().canonicalize().unwrap();
        grow(&mut dice, &top, 4);
        let root = top.join(dice.one(&["", "d", "b/c", "d/b"]));
        fs::create_dir_all(&root).unwrap_or_default();
        if !root.is_dir() {
            continue;
        }
        let how = some_how(&mut dice, &top);
        let (mut entries, mut errors) = (Vec::<(PathBuf, usize, bool)>::new(), Vec::new());
        for result in how.builder(&root).sort_by_file_name(Ord::cmp).build() {
            match result {
                Ok(entry) => {
                    errors.extend(entry.error().map(|e| (true, e.to_string())));
                    entries.push((entry.path().to_owned(), entry.depth(), entry.file_type().unwrap().is_dir()));
                }
                Err(e) => errors.push((false, e.to_string())),
            }
        }
        for (threads, want) in [(1, Want::All), (4, Want::All), (4, Want::First(5)), (1, Want::First(usize::MAX))] {
            let found = with(View::of_test(&root), &root, &how, Plan { threads, want, prune: false }, |_| true);
            let own: Vec<_> =
                found.entries.into_iter().map(|entry| (entry.path().to_owned(), entry.depth(), entry.kind().is_dir())).collect();
            let most = if let Want::First(most) = want { most.min(entries.len()) } else { entries.len() };
            assert_eq!(own, entries[..most], "{round} {threads}");
            if most == entries.len() {
                let own: Vec<_> = found.errors.iter().map(|(is_minor, e)| (*is_minor, e.to_string())).collect();
                assert_eq!(own, errors, "{round} {threads}");
            }
        }
    }
}

#[test]
fn a_wanted_folder_is_not_looked_in_where_that_is_asked_for() {
    let scratch = Scratch::new("prune");
    for path in ["a/b/c", "b/a", "c/d/b"] {
        fs::create_dir_all(scratch.path().join(path)).unwrap();
    }
    let how = How::new(scratch.path());
    let plan = Plan { threads: 2, want: Want::All, prune: true };
    let found = below(scratch.path(), &how, plan, |entry| entry.path().ends_with("b"));
    let names: Vec<_> = found.entries.iter().map(|entry| entry.path().strip_prefix(scratch.path()).unwrap().to_owned()).collect();
    assert_eq!(names, ["a/b", "b", "c/d/b"].map(PathBuf::from));
    let any = below(scratch.path(), &how, Plan { want: Want::Any, ..plan }, |entry| entry.path().ends_with("d"));
    assert_eq!(any.entries.len(), 1);
}

#[test]
fn a_folder_that_is_not_there_is_told_of() {
    let scratch = Scratch::new("none");
    let path = scratch.path().join("none");
    let found = below(&path, &How::new(scratch.path()), Plan { threads: 1, want: Want::All, prune: false }, |_| true);
    assert!(found.entries.is_empty());
    let [(false, ignore::Error::WithPath { path: told, err })] = &found.errors[..] else { panic!("{:?}", found.errors) };
    assert_eq!(told, &path);
    assert!(matches!(&**err, ignore::Error::Io(e) if error_text(e).starts_with("No such file")));
}
