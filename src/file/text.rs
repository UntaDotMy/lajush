//! Text in the words of `file`: its characters, the ends of its lines, and what it is written in.

/// A line longer than this makes text "with very long lines".
const LONG_LINE: usize = 300;

/// What a text is written in: the words for it, its MIME type, and whether it is called executable.
struct Written {
    words: String,
    mime: &'static str,
    is_script: bool,
}

/// The characters of a text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Characters {
    Ascii,
    Utf8,
    Marked,
    Latin,
    Other,
}

impl Characters {
    /// Which ones bytes are, or nothing if they are no text. @param body: the bytes. @param is_marked: whether the mark of UTF-8 stands before them. @param is_cut: whether more would follow.
    fn of(body: &[u8], is_marked: bool, is_cut: bool) -> Option<Self> {
        if body.iter().any(|&byte| byte < 0x20 && !matches!(byte, 7..=10 | 12 | 13 | 27) || byte == 0x7f) {
            return None;
        }
        let is_utf8 = std::str::from_utf8(body).map_or_else(|error| error.error_len().is_none() && is_cut, |_| true);
        Some(match is_utf8 {
            true if is_marked => Self::Marked,
            true if body.is_ascii() => Self::Ascii,
            true => Self::Utf8,
            false if body.iter().any(|byte| matches!(byte, 0x80..=0x84 | 0x86..=0x9f)) => Self::Other,
            false => Self::Latin,
        })
    }

    /// In words, and as a character set.
    const fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::Ascii => ("ASCII", "us-ascii"),
            Self::Utf8 => ("Unicode text, UTF-8", "utf-8"),
            Self::Marked => ("Unicode text, UTF-8 (with BOM)", "utf-8"),
            Self::Latin => ("ISO-8859", "iso-8859-1"),
            Self::Other => ("Non-ISO extended-ASCII", "unknown-8bit"),
        }
    }
}

/// What a `#!` line names. @param body: the text.
fn script(body: &[u8]) -> Option<Written> {
    let first = String::from_utf8_lossy(body.strip_prefix(b"#!")?.split(|byte| *byte == b'\n').next()?).into_owned();
    let mut words = first.split_whitespace();
    let path = words.next()?;
    let (named, program) = match path.rsplit('/').next()? {
        "env" => words.next().map(|name| (name, name))?,
        name => (path, name),
    };
    let known = program.trim_end_matches(|letter: char| letter.is_ascii_digit() || letter == '.');
    let (words, mime) = match known {
        "sh" if named == program => ("a sh script", "text/plain"),
        "sh" => ("POSIX shell script", "text/x-shellscript"),
        "bash" => ("Bourne-Again shell script", "text/x-shellscript"),
        "zsh" => ("Paul Falstad's zsh script", "text/x-shellscript"),
        "ksh" => ("Korn shell script", "text/x-shellscript"),
        "fish" => ("fish shell script", "text/x-shellscript"),
        "python" => ("Python script", "text/x-script.python"),
        "ruby" => ("Ruby script", "text/x-ruby"),
        "lua" => ("Lua script", "text/x-lua"),
        "awk" | "gawk" | "mawk" => ("awk script", "text/x-awk"),
        "tclsh" | "wish" => ("Tcl/Tk script", "text/x-tcl"),
        "perl" => return Some(Written { words: "Perl script text executable".to_owned(), mime: "text/x-perl", is_script: false }),
        "node" => {
            return Some(Written { words: "Node.js script executable".to_owned(), mime: "application/javascript", is_script: false });
        }
        _ => return Some(Written { words: format!("a {named} script"), mime: "text/plain", is_script: true }),
    };
    Some(Written { words: words.to_owned(), mime, is_script: true })
}

/// Whether every line has as many fields as the first. @param body: the text.
fn is_table(body: &[u8]) -> bool {
    let (mut commas, mut first, mut lines, mut is_quoted) = (0, 0, 0, false);
    for byte in body {
        match byte {
            b'"' => is_quoted = !is_quoted,
            b',' if !is_quoted => commas += 1,
            b'\n' if !is_quoted => {
                lines += 1;
                if commas == 0 || (lines > 1 && commas != first) {
                    return false;
                }
                if lines == 10 {
                    return true;
                }
                (first, commas) = (commas, 0);
            }
            _ => {}
        }
    }
    lines >= 2
}

/// JSON, or lines of it. @param body: the text.
fn json(body: &[u8]) -> Option<(&'static str, &'static str)> {
    if !matches!(body.trim_ascii_start().first()?, b'{' | b'[') {
        return None;
    }
    let mut values = serde_json::Deserializer::from_slice(body).into_iter::<serde_json::Value>();
    values.next()?.ok()?;
    match values.next() {
        None => Some(("JSON text data", "application/json")),
        Some(Ok(_)) if values.all(|value| value.is_ok()) => Some(("New Line Delimited JSON text data", "application/x-ndjson")),
        Some(_) => None,
    }
}

/// What a text without a `#!` line is written in. @param body: it.
fn source(body: &[u8]) -> Option<Written> {
    let head = String::from_utf8_lossy(&body[..body.len().min(8192)]).into_owned();
    let lower = head.trim_start().to_ascii_lowercase();
    // @param starts: what a line may begin with. @returns whether one does.
    let has_line = |starts: &[&str]| head.lines().any(|line| starts.iter().any(|start| line.starts_with(start)));
    // @param words: those for it. @param mime: its MIME type. @returns it.
    let is = |words: &str, mime: &'static str| Some(Written { words: words.to_owned(), mime, is_script: false });
    if head.starts_with("diff ") {
        let lines: Vec<String> =
            head.lines().zip(["1st", "2nd", "3rd"]).map(|(line, which)| format!(", {which} line \"{line}\"")).collect();
        return is(&format!("unified diff output text{}", lines.concat()), "text/x-diff");
    }
    if lower.starts_with("<?xml") {
        return if lower.contains("<svg") {
            is("SVG Scalable Vector Graphics image", "image/svg+xml")
        } else {
            is("XML 1.0 document", "text/xml")
        };
    }
    let is_python = head.lines().any(|line| {
        let is_import = line.strip_prefix("from ").is_some_and(|rest| rest.contains(" import "));
        let is_block = (line.starts_with("def ") || line.starts_with("class ")) && line.trim_end().ends_with(':');
        is_import || is_block || line.starts_with("except ") || line.starts_with("\"\"\"")
    });
    match () {
        () if head.starts_with("--- ") && has_line(&["+++ "]) => is("unified diff output", "text/x-diff"),
        () if head.starts_with("*** ") && has_line(&["--- "]) => is("context diff output", "text/x-diff"),
        () if head.starts_with("Index:") => is("RCS/CVS diff output", "text/x-diff"),
        () if head.starts_with("<?php") => is("PHP script", "text/x-php"),
        () if head.starts_with("{\\rtf") => is("Rich Text Format data, version 1, ANSI", "text/rtf"),
        () if lower.starts_with("@echo off") => is("DOS batch file", "text/x-msdos-batch"),
        () if lower.starts_with("<svg") => is("SVG Scalable Vector Graphics image", "image/svg+xml"),
        () if ["<!doctype html", "<html", "<head", "<title", "<body"].iter().any(|start| lower.starts_with(start)) => {
            is("HTML document", "text/html")
        }
        () if has_line(&["namespace ", "class ", "template<", "template <", "using namespace "]) && head.contains(['{', ';']) => {
            is("C++ source", "text/x-c++")
        }
        () if has_line(&["#include"]) => is("C source", "text/x-c"),
        () if head.contains("\\documentclass") => is("LaTeX 2e document", "text/x-tex"),
        () if has_line(&["import java"]) => is("Java source", "text/x-java"),
        () if has_line(&["function ", "const ", "module.exports", "export default "]) && head.contains(['{', '(']) => {
            is("JavaScript source", "application/javascript")
        }
        () if is_python => Some(Written { words: "Python script".to_owned(), mime: "text/x-script.python", is_script: true }),
        () => None,
    }
}

/// How the lines of a text end, and what else it holds. @param body: it.
fn details(body: &[u8]) -> String {
    let (mut pairs, mut returns, mut feeds) = (0_usize, 0_usize, 0_usize);
    for (at, byte) in body.iter().enumerate() {
        match byte {
            b'\n' if at > 0 && body[at - 1] == b'\r' => pairs += 1,
            b'\n' => feeds += 1,
            b'\r' if body.get(at + 1) != Some(&b'\n') => returns += 1,
            _ => {}
        }
    }
    let mut words = String::new();
    // @param line: a line.
    let characters = |line: &[u8]| line.iter().filter(|byte| *byte & 0xc0 != 0x80).count();
    let longest = body.split(|byte| matches!(byte, b'\n' | b'\r')).map(characters).max().unwrap_or_default();
    if longest > LONG_LINE {
        words += &format!(", with very long lines ({longest})");
    }
    let ends: Vec<&str> =
        [(pairs, "CRLF"), (returns, "CR"), (feeds, "LF")].iter().filter(|(count, _)| *count > 0).map(|(_, end)| *end).collect();
    if ends.is_empty() {
        words += ", with no line terminators";
    } else if ends != ["LF"] {
        words += &format!(", with {} line terminators", ends.join(", "));
    }
    words += if body.contains(&0x1b) { ", with escape sequences" } else { "" };
    words + if body.contains(&8) { ", with overstriking" } else { "" }
}

/// UTF-16 in words. @param rest: what follows the mark. @param is_little: the order of its bytes.
fn wide(rest: &[u8], is_little: bool) -> Option<String> {
    let (pairs, _) = rest.as_chunks::<2>();
    let units = pairs.iter().map(|pair| if is_little { u16::from_le_bytes(*pair) } else { u16::from_be_bytes(*pair) });
    let text: String = char::decode_utf16(units).collect::<Result<_, _>>().ok()?;
    Characters::of(text.as_bytes(), false, false)?;
    let order = if is_little { "little" } else { "big" };
    Some(format!("Unicode text, UTF-16, {order}-endian text{}", details(text.as_bytes())))
}

/// Text in the words that `file` has for it, or nothing for what is no text. @param b: the bytes. @param mime: whether its MIME type is wanted. @param is_cut: whether there are more bytes.
pub(super) fn kind(b: &[u8], mime: bool, is_cut: bool) -> Option<String> {
    for (mark, is_little) in [(b"\xff\xfe", true), (b"\xfe\xff", false)] {
        if let Some(rest) = b.strip_prefix(mark) {
            let words = wide(rest, is_little)?;
            return Some(if mime { format!("text/plain; charset=utf-16{}", if is_little { "le" } else { "be" }) } else { words });
        }
    }
    let unmarked = b.strip_prefix(b"\xef\xbb\xbf");
    let body = unmarked.unwrap_or(b);
    let characters = Characters::of(body, unmarked.is_some(), is_cut)?;
    let (name, set) = characters.names();
    if let Some((words, kind)) = json(body).filter(|_| !is_cut) {
        return Some(if mime { format!("{kind}; charset={set}") } else { words.to_owned() });
    }
    let is_table = is_table(body);
    let written = script(body).or_else(|| source(body));
    if mime {
        let kind = written.map_or(if is_table { "text/csv" } else { "text/plain" }, |written| written.mime);
        return Some(format!("{kind}; charset={set}"));
    }
    let (before, after) = match written {
        Some(Written { words, .. }) if words.starts_with("SVG") || words.starts_with("Rich") || words.starts_with("Perl") => {
            return Some(words);
        }
        Some(Written { words, is_script, .. }) => (words + ", ", if is_script { " executable" } else { "" }),
        None => (if is_table { "CSV " } else { "" }.to_owned(), ""),
    };
    Some(format!("{before}{name} text{after}{}", details(body)))
}
