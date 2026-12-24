//! The file names that a pattern stands for.

use std::cell::OnceCell;
use std::fs::{DirEntry, FileType};
use std::path::{Path, PathBuf};

use super::plain::Plain;
use super::{FilenameExpansionOptions, Pattern, PatternPiece, PatternWord, requires_expansion};
use crate::rawbytes::{self, os_text};
use crate::sys;

/// The parts of a pattern: what's between its slashes.
///
/// # Arguments
///
/// * `pattern` - The pattern.
pub(super) fn parts_of(pattern: &Pattern) -> Vec<PatternWord> {
    let mut parts: Vec<PatternWord> = vec![vec![]];
    for piece in &pattern.pieces {
        for (i, text) in sys::fs::split_path_for_pattern(piece.as_str()).enumerate() {
            if i > 0 {
                parts.push(vec![]);
            }
            let text = match piece {
                PatternPiece::Pattern(_) => PatternPiece::Pattern(text.to_owned()),
                PatternPiece::Literal(_) => PatternPiece::Literal(text.to_owned()),
            };
            if let Some(part) = parts.last_mut() {
                part.push(text);
            }
        }
    }
    parts
}

/// The name that a part stands for in which nothing is special.
fn name_of(part: &PatternWord) -> String {
    part.iter().map(PatternPiece::to_unescaped_str).collect()
}

/// What a part of a pattern stands for.
enum Part {
    /// Names in a folder.
    Names(Pattern),
    /// `**`: everything in a folder, however deep.
    Tree,
    /// The name that it is, or several with slashes between them.
    Name(String),
}

/// A pattern of names, ready to be held against many.
struct Wanted<'a> {
    pattern: &'a Pattern,
    /// The pattern without a regular expression, if it needs none.
    plain: Option<Plain<'a>>,
    regex: OnceCell<Option<fancy_regex::Regex>>,
    /// The pattern for names in which every byte counts by itself.
    of_bytes: OnceCell<Option<fancy_regex::Regex>>,
    goes_by_bytes: bool,
}

impl<'a> Wanted<'a> {
    /// Prepares a pattern.
    ///
    /// # Arguments
    ///
    /// * `pattern` - The pattern.
    /// * `counts_bytes` - Whether every byte of a name is a character.
    fn new(pattern: &'a Pattern, counts_bytes: bool) -> Self {
        Self {
            pattern,
            plain: Plain::of(pattern, ""),
            regex: OnceCell::new(),
            of_bytes: OnceCell::new(),
            goes_by_bytes: counts_bytes || pattern.holds_bytes(),
        }
    }

    /// Whether the pattern stands for a name. One that is malformed stands for none.
    fn takes(&self, name: &str) -> bool {
        let is_match = if self.goes_by_bytes || rawbytes::holds_stand_in(name) {
            let regex = self.of_bytes.get_or_init(|| {
                let pattern = self.pattern.clone().map_texts(rawbytes::split);
                pattern.to_regex(true, true).ok()
            });
            regex
                .as_ref()
                .map(|regex| regex.is_match(&rawbytes::split(name)))
        } else if let Some(plain) = &self.plain {
            return plain.matches(name);
        } else {
            let regex = self
                .regex
                .get_or_init(|| self.pattern.to_regex(true, true).ok());
            regex.as_ref().map(|regex| regex.is_match(name))
        };
        matches!(is_match, Some(Ok(true)))
    }

    /// Whether the pattern itself starts with a dot, and so stands for hidden names.
    fn starts_with_dot(&self) -> bool {
        // An empty piece (e.g. from `"".*`) has no start.
        let mut texts = self.pattern.pieces.iter().map(PatternPiece::as_str);
        texts
            .find(|text| !text.is_empty())
            .is_some_and(|text| text.starts_with('.'))
    }
}

/// Which files in a tree are asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// All of them.
    Any,
    /// The folders.
    Folder,
    /// The folders, and the links that lead to one.
    FolderOrLink,
}

/// Where the names that a pattern stands for are looked for.
struct Search<'a> {
    /// The folder that the pattern itself names, up to its first part with something special.
    folder: PathBuf,
    /// That part of the pattern, with which all names start.
    start: String,
    options: &'a FilenameExpansionOptions,
}

/// The names that a pattern stands for, sorted; none if there are none.
///
/// # Arguments
///
/// * `pattern` - The pattern.
/// * `parts` - Its parts, of which at least one has something special in it.
/// * `working_dir` - The folder that relative names are in.
/// * `options` - What decides which names are meant.
pub(super) fn names(
    pattern: &Pattern,
    parts: &[PatternWord],
    working_dir: &Path,
    options: &FilenameExpansionOptions,
) -> Vec<String> {
    let is_special =
        |part: &PatternWord| requires_expansion(part, pattern.enable_extended_globbing);
    let first = parts.iter().position(is_special).unwrap_or(parts.len());
    let (start, rest) = parts.split_at(first);
    let search = Search::new(start, working_dir, options);

    let ends_with_slash = rest.last().is_some_and(|part| name_of(part).is_empty());
    let mut meant: Vec<Part> = vec![];
    let mut repeats_tree = false;
    for part in rest {
        if is_special(part) {
            let is_tree = options.goes_deep
                && part
                    .iter()
                    .all(|piece| matches!(piece, PatternPiece::Pattern(_)))
                && name_of(part) == "**";
            if !is_tree {
                let names = Pattern {
                    pieces: part.clone(),
                    ..pattern.clone()
                };
                meant.push(Part::Names(names));
            } else if matches!(meant.last(), Some(Part::Tree)) {
                repeats_tree = true;
            } else {
                meant.push(Part::Tree);
            }
            continue;
        }
        let name = name_of(part);
        match meant.last_mut() {
            _ if name.is_empty() => {}
            Some(Part::Name(before)) => {
                before.push('/');
                before.push_str(&name);
            }
            _ => meant.push(Part::Name(name)),
        }
    }

    let mut found = vec![search.start.clone()];
    let count = meant.len();
    for (i, part) in meant.iter().enumerate() {
        let is_last = i + 1 == count;
        let above = std::mem::take(&mut found);
        match part {
            Part::Name(name) => {
                found.extend(above.iter().map(|folder| below(folder, name)));
                let is_folder = is_last && ends_with_slash;
                found.retain(|name| {
                    if is_folder {
                        search.is_folder(name)
                    } else {
                        search.place(name).symlink_metadata().is_ok()
                    }
                });
            }
            Part::Names(names) => {
                let wanted = Wanted::new(names, options.counts_bytes);
                for folder in &above {
                    search.names_in(folder, &wanted, is_last, ends_with_slash, &mut found);
                }
            }
            Part::Tree => {
                // What's reached through a link counts, but not where the pattern starts with `**`.
                let kind = match (is_last, ends_with_slash) {
                    (true, false) => Kind::Any,
                    (false, _) if i == 0 && search.start.is_empty() => Kind::Folder,
                    _ => Kind::FolderOrLink,
                };
                for folder in above {
                    let top = match folder.strip_suffix('/') {
                        Some(top) if repeats_tree && kind == Kind::Any => top.to_owned(),
                        _ => folder.clone(),
                    };
                    if folder.is_empty() {
                        found.extend((!is_last).then_some(top));
                    } else if search.is_folder(&folder) {
                        found.push(top);
                    } else {
                        continue;
                    }
                    search.tree(folder, kind, &mut found);
                }
            }
        }
    }
    if ends_with_slash {
        for name in found.iter_mut().filter(|name| !name.ends_with('/')) {
            name.push('/');
        }
    }
    if !options.ignored.is_empty() {
        leave_out(&mut found, pattern, options);
    }
    sort(&mut found);
    found
}

/// A name in a folder.
///
/// # Arguments
///
/// * `folder` - The folder; nothing for the working directory.
/// * `name` - The name.
fn below(folder: &str, name: &str) -> String {
    let mut path = String::with_capacity(folder.len() + 1 + name.len());
    path.push_str(folder);
    if !folder.is_empty() && !folder.ends_with('/') {
        path.push('/');
    }
    path.push_str(name);
    path
}

/// Sorts names by their bytes.
fn sort(names: &mut [String]) {
    let is_text = |name: &String| name.is_ascii() || !rawbytes::holds_stand_in(name);
    if names.iter().all(is_text) {
        names.sort_unstable();
    } else {
        names.sort_by_cached_key(|name| rawbytes::encode(name).into_owned());
    }
}

/// Takes out the names that the shell is told to leave out, and with them `.` and `..`.
///
/// # Arguments
///
/// * `names` - The names.
/// * `pattern` - The pattern they came from.
/// * `options` - What tells which to leave out.
fn leave_out(names: &mut Vec<String>, pattern: &Pattern, options: &FilenameExpansionOptions) {
    let like = |text: &String| Pattern {
        pieces: vec![PatternPiece::Pattern(text.clone())],
        ..pattern.clone()
    };
    let ignored: Vec<Vec<Pattern>> = options
        .ignored
        .iter()
        .map(|text| {
            let parts = parts_of(&like(text));
            parts
                .into_iter()
                .map(|pieces| Pattern {
                    pieces,
                    ..pattern.clone()
                })
                .collect()
        })
        .collect();
    let ignored: Vec<Vec<Wanted<'_>>> = ignored
        .iter()
        .map(|parts| {
            let wanted = |part| Wanted::new(part, options.counts_bytes);
            parts.iter().map(wanted).collect()
        })
        .collect();
    names.retain(|name| {
        let parts: Vec<&str> = name.split('/').collect();
        let is_ignored = |ignored: &Vec<Wanted<'_>>| {
            ignored.len() == parts.len()
                && ignored.iter().zip(&parts).all(|(w, part)| w.takes(part))
        };
        !matches!(parts.last(), Some(&("." | ".."))) && !ignored.iter().any(is_ignored)
    });
}

impl<'a> Search<'a> {
    /// Starts a search in the folder that the first parts of a pattern name.
    ///
    /// # Arguments
    ///
    /// * `parts` - The parts, none of which has anything special in it.
    /// * `working_dir` - The folder that relative names are in.
    /// * `options` - What decides which names are meant.
    fn new(
        parts: &[PatternWord],
        working_dir: &Path,
        options: &'a FilenameExpansionOptions,
    ) -> Self {
        let names: Vec<String> = parts.iter().map(name_of).collect();
        let mut start = names.join("/");
        let is_absolute = names
            .first()
            .is_some_and(|name| sys::fs::pattern_path_root(name).is_some());
        if !names.is_empty() {
            start.push('/');
        }
        let folder = if is_absolute {
            // `/c/` is a drive where MSYS-style paths mean one.
            sys::fs::msys_drive_path(Path::new(&start))
                .unwrap_or_else(|| PathBuf::from(rawbytes::to_os(&start).into_owned()))
        } else {
            let mut folder = working_dir.to_owned();
            if !start.is_empty() {
                sys::fs::push_path_for_pattern(&mut folder, rawbytes::to_os(&start));
            }
            folder
        };
        Self {
            folder,
            start,
            options,
        }
    }

    /// Where a file is.
    ///
    /// # Arguments
    ///
    /// * `name` - Its name as found, or nothing for the folder where the search starts.
    fn place(&self, name: &str) -> PathBuf {
        let mut path = self.folder.clone();
        if let Some(name) = name.get(self.start.len()..).filter(|name| !name.is_empty()) {
            sys::fs::push_path_for_pattern(&mut path, rawbytes::to_os(name));
        }
        path
    }

    /// Whether a file is a folder, or a link that leads to one.
    fn is_folder(&self, name: &str) -> bool {
        self.place(name).is_dir()
    }

    /// What is in a folder that can be read, with the name of each.
    ///
    /// # Arguments
    ///
    /// * `folder` - The folder's name as found.
    fn entries(&self, folder: &str) -> impl Iterator<Item = DirEntry> {
        self.place(folder)
            .read_dir()
            .into_iter()
            .flatten()
            .flatten()
    }

    /// Finds the names in a folder that a pattern stands for.
    ///
    /// # Arguments
    ///
    /// * `folder` - The folder's name as found.
    /// * `wanted` - The pattern.
    /// * `is_last` - Whether nothing follows it; else only what can be a folder is of use.
    /// * `is_folder` - Whether only folders are meant.
    /// * `found` - Gets the names.
    fn names_in(
        &self,
        folder: &str,
        wanted: &Wanted<'_>,
        is_last: bool,
        is_folder: bool,
        found: &mut Vec<String>,
    ) {
        let takes_hidden = self.options.takes_hidden || wanted.starts_with_dot();
        if self.options.shows_dots && wanted.starts_with_dot() {
            let dots = [".", ".."].into_iter().filter(|name| wanted.takes(name));
            if self.is_folder(folder) {
                found.extend(dots.map(|name| below(folder, name)));
            }
        }
        for entry in self.entries(folder) {
            let name = entry.file_name();
            let name = os_text(&name);
            if (!takes_hidden && name.starts_with('.')) || !wanted.takes(&name) {
                continue;
            }
            let path = below(folder, &name);
            let is_meant = match entry.file_type() {
                _ if is_last && !is_folder => true,
                Ok(kind) if kind.is_dir() => true,
                Ok(kind) if kind.is_symlink() => !is_last || self.is_folder(&path),
                _ => false,
            };
            if is_meant {
                found.push(path);
            }
        }
    }

    /// Finds what is in a folder, however deep. Links are not followed.
    ///
    /// # Arguments
    ///
    /// * `top` - The folder's name as found.
    /// * `kind` - What is asked for.
    /// * `found` - Gets the names.
    fn tree(&self, top: String, kind: Kind, found: &mut Vec<String>) {
        let mut left = vec![top];
        while let Some(folder) = left.pop() {
            for entry in self.entries(&folder) {
                let name = entry.file_name();
                let name = os_text(&name);
                if !self.options.takes_hidden && name.starts_with('.') {
                    continue;
                }
                let path = below(&folder, &name);
                let file_type = entry.file_type();
                let is_folder = file_type.as_ref().is_ok_and(FileType::is_dir);
                let is_link = file_type.is_ok_and(|file_type| file_type.is_symlink());
                let is_meant = match kind {
                    Kind::Any => true,
                    Kind::Folder => is_folder,
                    Kind::FolderOrLink => is_folder || (is_link && self.is_folder(&path)),
                };
                if is_folder {
                    left.push(path.clone());
                }
                if is_meant {
                    found.push(path);
                }
            }
        }
    }
}

/// The patterns that a list with `:` between them holds. One between brackets or in the
/// parentheses of an extended pattern separates nothing.
///
/// # Arguments
///
/// * `list` - The list.
pub(crate) fn split_list(list: &str) -> Vec<String> {
    let mut patterns = vec![String::new()];
    let mut chars = list.chars().peekable();
    let mut depth = 0_usize;
    let mut before = ' ';
    while let Some(c) = chars.next() {
        if c == ':' && depth == 0 {
            patterns.push(String::new());
            before = ' ';
            continue;
        }
        let Some(pattern) = patterns.last_mut() else {
            break;
        };
        pattern.push(c);
        match c {
            '\\' => pattern.extend(chars.next()),
            '(' if depth > 0 || matches!(before, '?' | '*' | '+' | '@' | '!') => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            '[' => {
                pattern.extend(chars.next_if(|c| matches!(c, '!' | '^')));
                pattern.extend(chars.next_if_eq(&']'));
                while let Some(c) = chars.next() {
                    pattern.push(c);
                    if c == ']' {
                        break;
                    }
                    // A class such as `[:alpha:]` ends with its own bracket.
                    if c == '['
                        && let Some(mark) = chars.next_if(|c| matches!(c, ':' | '.' | '='))
                    {
                        pattern.push(mark);
                        let mut last = ' ';
                        for c in chars.by_ref() {
                            pattern.push(c);
                            if last == mark && c == ']' {
                                break;
                            }
                            last = c;
                        }
                    }
                }
            }
            _ => {}
        }
        before = c;
    }
    patterns.retain(|pattern| !pattern.is_empty());
    patterns
}

#[cfg(test)]
mod tests {
    use super::split_list;

    #[test]
    fn a_list_is_split_only_where_a_colon_stands_by_itself() {
        let cases: [(&str, &[&str]); 9] = [
            ("*.o:b", &["*.o", "b"]),
            (":a::b:", &["a", "b"]),
            (":", &[]),
            (r"b\:c:d", &[r"b\:c", "d"]),
            ("[x:]*:z", &["[x:]*", "z"]),
            ("[]:]:z", &["[]:]", "z"]),
            ("[[:alpha:]].c:d", &["[[:alpha:]].c", "d"]),
            ("@(a:b):c", &["@(a:b)", "c"]),
            ("[:z", &["[:z"]),
        ];
        for (list, patterns) in cases {
            assert_eq!(split_list(list), patterns, "{list}");
        }
    }
}
