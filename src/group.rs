//! The name that lines in a row start with (`src/a.rs:` before each hit of a search, `src/` before each file of a listing or before hits in several of its files), shown once above them.
//! Nothing is lost: the heading is the text that was taken off, and one line says so; `docs/mcp.md` ("What a reply shows") says why.

/// Longest output shown just as it is.
const PLAIN: usize = 4096;

/// Fewest hits in one file that get a heading.
const HITS: usize = 3;

/// Fewest lines that start with names in one folder that get a heading.
const NAMES: usize = 4;

/// Fewest bytes to save.
const WORTH: usize = 400;

/// How many lines of context before a file's first hit are looked at to find its name.
const CONTEXT: usize = 20;

/// What tells a reader how to read the headings.
const NOTE: &str = "[each line under a heading was printed with that heading in front of it, up to the next blank line]\n";

/// The text with its headings, if they save enough. @param text: what a reply shows of a stream.
pub(crate) fn grouped(text: &str) -> Option<String> {
    if text.len() <= PLAIN {
        return None;
    }
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut out = String::with_capacity(text.len());
    let (mut at, mut noted) = (0, false);
    while at < lines.len() {
        let Some((heading, count)) = group(&lines[at..]) else {
            out.push_str(lines[at]);
            at += 1;
            continue;
        };
        if !noted {
            out.push_str(NOTE);
            noted = true;
        }
        out.push_str(heading);
        out.push('\n');
        for line in &lines[at..at + count] {
            out.push_str(if *line == "--\n" { line } else { &line[heading.len()..] });
        }
        at += count;
        if at < lines.len() {
            out.push('\n');
        }
    }
    (noted && out.len() + WORTH <= text.len()).then_some(out)
}

/// The heading that `lines` start under, and for how many of them it is: a file for its hits, or a folder where that saves more. @param lines: the lines from here on.
fn group<'a>(lines: &[&'a str]) -> Option<(&'a str, usize)> {
    let file = hits(lines);
    let Some((folder, count)) = names(lines) else { return file };
    if file.is_some_and(|file| is_better(file, folder)) {
        return file;
    }
    let next =
        (1..count).find(|&at| !of_same_file(lines[at - 1], lines[at]) && hits(&lines[at..]).is_some_and(|file| is_better(file, folder)));
    let count = next.unwrap_or(count);
    if count >= NAMES { Some((folder, count)) } else { file }
}

/// Whether hits in one file save more under a heading of their own than among those of its folder, whose heading then comes once more. @param file: the file's heading, and how many hits it has. @param folder: the folder's heading.
fn is_better(file: (&str, usize), folder: &str) -> bool {
    let (heading, count) = file;
    heading.len().saturating_sub(folder.len()) * count > heading.len() + folder.len() + 4
}

/// Whether two lines are hits in one file. @param before: a line. @param line: the next one.
fn of_same_file(before: &str, line: &str) -> bool {
    hit(before).is_some_and(|name| of(line, name))
}

/// The heading of the hits in one file that `lines` start with, and how many lines they are: `name:12:text`, with the lines of context around them (`name-11-text`) and the `--` between them.
/// @param lines: the lines from here on.
fn hits<'a>(lines: &[&'a str]) -> Option<(&'a str, usize)> {
    let name = lines.iter().take(CONTEXT).find_map(|line| hit(line))?;
    if !of(lines[0], name) {
        return None;
    }
    let mut count = 0;
    let mut found = 0;
    for (i, line) in lines.iter().enumerate() {
        if of(line, name) {
            count = i + 1;
            found += 1;
        } else if *line != "--\n" {
            break;
        }
    }
    let heading = lines[..count].iter().find_map(|line| line.get(..=name.len()).filter(|h| h.ends_with(':')))?;
    (found >= HITS).then_some((heading, count))
}

/// The file a line is a hit in (`name:12:text`). @param line: the line.
fn hit(line: &str) -> Option<&str> {
    let name = line.get(..crate::output::file_named(line.as_bytes())?.len())?;
    of(line, name).then_some(name)
}

/// Whether a line is a hit in `name`, or context around one: the name, a `:` or `-`, a number, and the same mark again.
/// @param line: the line. @param name: the file.
fn of(line: &str, name: &str) -> bool {
    let Some(rest) = line.strip_prefix(name) else { return false };
    let Some(mark @ (':' | '-')) = rest.chars().next() else { return false };
    let number = rest[1..].bytes().take_while(u8::is_ascii_digit).count();
    number > 0 && rest[1 + number..].starts_with(mark)
}

/// The heading of the names in one folder that `lines` start with, and how many lines they are, with the `--` between them. @param lines: the lines from here on.
fn names<'a>(lines: &[&'a str]) -> Option<(&'a str, usize)> {
    let folder = folder(lines[0])?;
    let (mut count, mut found) = (0, 0);
    for (i, line) in lines.iter().enumerate() {
        if self::folder(line) == Some(folder) {
            count = i + 1;
            found += 1;
        } else if *line != "--\n" {
            break;
        }
    }
    (found >= NAMES).then_some((folder, count))
}

/// The folder of the path that a line starts with, with its `/` or `\`. The path ends at a space or a `:`. What has no letter in it is a date or a mark. @param line: the line.
fn folder(line: &str) -> Option<&str> {
    let is_drive = line.starts_with(|c: char| c.is_ascii_alphabetic()) && line.get(1..3).is_some_and(|mark| matches!(mark, ":/" | ":\\"));
    let start = if is_drive { 2 } else { 0 };
    let end = line[start..].find(|c: char| c == ':' || c.is_whitespace() || c.is_control()).map_or(line.len(), |at| start + at);
    let path = &line[..end];
    let name = path.strip_suffix(['/', '\\']).unwrap_or(path);
    let end = name.rfind(['/', '\\'])? + 1;
    (end < name.len() && name[..end].contains(char::is_alphabetic)).then(|| &line[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What was printed, from what is shown: the note taken away, and each heading put back in front of its lines.
    /// @param shown: the text with headings.
    fn printed(shown: &str) -> String {
        let (before, rest) = shown.split_once(NOTE).expect("a note");
        let mut out = before.to_owned();
        let mut heading: Option<&str> = None;
        let mut lines = rest.split_inclusive('\n').peekable();
        while let Some(line) = lines.next() {
            let bare = line.trim_end_matches('\n');
            match heading {
                Some(_) if bare.is_empty() => heading = None,
                Some(_) if line == "--\n" => out.push_str(line),
                Some(h) => {
                    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
                    let context = h.ends_with(':') && line[digits..].starts_with('-');
                    out.push_str(if context { &h[..h.len() - 1] } else { h });
                    out.push_str(if context { "-" } else { "" });
                    out.push_str(line);
                }
                None if lines.peek().is_some() && opens(bare) => heading = Some(bare),
                None => out.push_str(line),
            }
        }
        out
    }

    /// Whether a line outside a group is a heading: the tests' other lines never look like one. @param line: the line.
    fn opens(line: &str) -> bool {
        line.ends_with(['/', '\\']) || line.ends_with(".rs:")
    }

    /// @param n: how many hits. @param name: the file they are in.
    fn found(name: &str, n: usize) -> String {
        (0..n).map(|i| format!("{name}:{}:    let x = \"{i}\"; // a: b\n", i * 7 + 1)).collect()
    }

    #[test]
    fn hits_stand_under_their_file() {
        let text = format!("{}{}{}", found("src/deep/folder/a.rs", 60), found("b.rs", 2), found("C:\\work\\src\\c.rs", 60));
        let shown = grouped(&text).unwrap();
        let start = format!("{NOTE}src/deep/folder/a.rs:\n1:    let x = \"0\"; // a: b\n8:");
        assert!(shown.starts_with(&start), "{shown}");
        assert!(shown.contains("\n\nb.rs:1:    let x") && shown.contains("b\nC:\\work\\src\\c.rs:\n1:"), "{shown}");
        assert!(shown.len() * 5 < text.len() * 4, "{} of {}", shown.len(), text.len());
        assert_eq!(printed(&shown), text);
    }

    #[test]
    fn context_and_its_marks_stay_with_the_hits() {
        // @param name: the file. @param n: the number of the first line.
        let block = |name: &str, n: usize| format!("{name}-{}-before\n{name}:{}:hit\n{name}-{}-\n", n, n + 1, n + 2);
        let mut text = String::new();
        for name in ["crates/one/src/lib.rs", "crates/two/src/lib.rs"] {
            text.push_str(&(0..40).map(|i| block(name, i * 10 + 5)).collect::<Vec<_>>().join("--\n"));
            text.push_str(if name.contains("one") { "--\n" } else { "" });
        }
        let shown = grouped(&text).unwrap();
        assert!(shown.starts_with(&format!("{NOTE}crates/one/src/lib.rs:\n5-before\n6:hit\n7-\n--\n15-before\n")), "{shown}");
        assert_eq!(shown.matches("crates/").count(), 2);
        assert_eq!(printed(&shown), text);
    }

    #[test]
    fn names_stand_under_their_folder() {
        let mut text = String::from("./src\n");
        for folder in ["./src/some/folder", "./src/another/folder"] {
            text.push_str(&format!("{folder}\n"));
            text.push_str(&(0..80).map(|i| format!("{folder}/file{i}{}\n", if i == 9 { "/" } else { ".rs" })).collect::<String>());
        }
        let shown = grouped(&text).unwrap();
        assert!(shown.starts_with(&format!("./src\n./src/some/folder\n{NOTE}./src/some/folder/\nfile0.rs\nfile1.rs\n")), "{shown}");
        assert!(shown.contains("\nfile9/\n") && shown.contains("\n\n./src/another/folder\n./src/another/folder/\nfile0.rs\n"), "{shown}");
        assert!(shown.len() * 2 < text.len(), "{} of {}", shown.len(), text.len());
        assert!(shown.ends_with("\nfile79.rs\n"), "{shown}");
    }

    /// Hits in several files of a folder stand under the folder, those of a file with many under the file.
    #[test]
    fn hits_in_several_files_stand_under_their_folder() {
        let few: String = (0..40).map(|i| found(&format!("src/some/folder/f{i}.rs"), 1 + i % 2)).collect();
        let text = format!("{few}{}{few}src/other/a.rs:1:x\n", found("src/some/folder/many.rs", 30));
        let shown = grouped(&text).unwrap();
        assert!(shown.starts_with(&format!("{NOTE}src/some/folder/\nf0.rs:1:    let x = \"0\"; // a: b\nf1.rs:1:")), "{shown}");
        assert!(shown.contains("b\n\nsrc/some/folder/many.rs:\n1:") && shown.contains("b\n\nsrc/some/folder/\nf0.rs:1:"), "{shown}");
        assert!(shown.ends_with("b\n\nsrc/other/a.rs:1:x\n"), "{shown}");
        assert_eq!(printed(&shown), text);
    }

    /// So do lines that say more behind a path, with `--` between them or without.
    #[test]
    fn lines_that_start_with_a_path_stand_under_its_folder() {
        for (line, first) in [
            ("a/folder/with a name", "with a name0\n"),
            ("C:\\work\\a.rs: ASCII text", "a.rs: ASCII text0\n"),
            ("--\na/folder/b.rs-1-x", ""),
        ] {
            let text: String = (0..300).map(|i| format!("{line}{i}\n")).collect();
            let shown = grouped(&text).unwrap();
            assert!(shown.contains(first) && shown.len() < text.len(), "{shown}");
            assert_eq!(shown.matches("folder").count() + shown.matches("work").count(), 1, "{shown}");
        }
    }

    #[test]
    fn everything_else_comes_as_it_is() {
        let short = found("src/deep/folder/a.rs", 20);
        let dates: String = (0..300).map(|i| format!("2026/12/22 10:{:02}:07 did a/b\n", i % 60)).collect();
        let sites: String = (0..300).map(|i| format!("https://example.invalid/a/{i} 200\n")).collect();
        let log: String = (0..300).map(|i| format!("10.0.0.{}:8080: GET /a/b/{i}\n", i % 3)).collect();
        let clock: String = (0..300).map(|i| format!("2026-12-22 10:{:02}:07 did a/b\n", i % 60)).collect();
        let code = "fn a() {\n    let p = \"a/b/c\";\n}\n// see a/b/c.rs:12: there\n".repeat(100);
        let little = format!("{}{}", found("a.rs", 3), "text\n".repeat(1000));
        for text in [short, log, clock, dates, sites, code, little, String::new(), "x".repeat(9000), "/\n".repeat(3000)] {
            assert_eq!(grouped(&text), None, "{}", &text[..text.len().min(200)]);
        }
    }

    #[test]
    fn a_line_without_an_end_and_odd_letters_come_through() {
        let text = format!("{}src/é/ü.rs:9:…", found("src/é/ü.rs", 200));
        let shown = grouped(&text).unwrap();
        assert!(shown.ends_with("b\n9:…"), "{shown}");
        assert_eq!(printed(&shown), text);
    }
}
