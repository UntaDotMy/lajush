//! Edits one table of a TOML file in place, keeping every byte it does not
//! change.
//!
//! `lajush install` adds a `[mcp_servers.lajush]` table to the TOML file a
//! client keeps its settings in, and `lajush uninstall` takes it out; the
//! rest of the file stays byte for byte. This is not a TOML parser: it reads
//! lines, knows which ones are table headers (outside multi-line strings),
//! and refuses a file where the table could be defined some other way.

use std::ops::Range;

/// One line of the file.
struct Line {
    /// The line without its line end.
    text: Range<usize>,
    /// Where the next line starts.
    next: usize,
    /// The keys of the table header on this line, if it is one; `array` for
    /// `[[...]]`.
    header: Option<(Vec<String>, bool)>,
    /// The key of a `key = value` line.
    key: Option<Vec<String>>,
    /// Whether a multi-line string is still open at the end of the line.
    open: bool,
}

/// Splits `text` into lines, finding headers and keys.
fn lines(text: &str) -> Result<Vec<Line>, String> {
    let mut out = Vec::new();
    let mut at = if text.starts_with('\u{feff}') { 3 } else { 0 };
    let mut in_string: Option<&str> = None;
    let mut depth = 0;
    while at < text.len() {
        let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
        let next = (end + 1).min(text.len());
        let body = text[at..end].strip_suffix('\r').unwrap_or(&text[at..end]);
        let mut header = None;
        let mut key = None;
        if let Some(quote) = in_string {
            if let Some(i) = body.find(quote) {
                in_string = scan(&body[i + 3..], &mut depth);
            }
        } else if depth > 0 {
            in_string = scan(body, &mut depth);
        } else {
            let trimmed = body.trim_start();
            if trimmed.starts_with('[') {
                header = Some(parse_header(trimmed).ok_or_else(|| format!("cannot read the table header `{}`", body.trim()))?);
            } else if !trimmed.is_empty() && !trimmed.starts_with('#') {
                let eq = find_outside_quotes(trimmed, '=').ok_or_else(|| format!("cannot read the line `{}`", body.trim()))?;
                key = Some(parse_key(&trimmed[..eq]).ok_or_else(|| format!("cannot read the key in `{}`", body.trim()))?);
                in_string = scan(&trimmed[eq + 1..], &mut depth);
            }
        }
        out.push(Line { text: at..at + body.len(), next, header, key, open: in_string.is_some() || depth > 0 });
        at = next;
    }
    if in_string.is_some() || depth != 0 {
        return Err("the file ends inside a value".to_owned());
    }
    Ok(out)
}

/// Reads value text `s`, counting open brackets and braces in `depth`;
/// returns the multi-line string delimiter left open at its end, if any.
fn scan(s: &str, depth: &mut i32) -> Option<&'static str> {
    let mut i = 0;
    while i < s.len() {
        let c = &s[i..];
        if c.starts_with('#') {
            return None;
        }
        if let Some(multi) = ["\"\"\"", "'''"].into_iter().find(|m| c.starts_with(m)) {
            match c[3..].find(multi) {
                Some(j) => i += 3 + j + 3,
                None => return Some(multi),
            }
            continue;
        }
        let close = match c.as_bytes()[0] {
            b'"' => find_basic_end(&c[1..]),
            b'\'' => c[1..].find('\''),
            b'[' | b'{' => {
                *depth += 1;
                Some(0)
            }
            b']' | b'}' => {
                *depth -= 1;
                Some(0)
            }
            _ => Some(c.chars().next().map_or(1, char::len_utf8) - 1),
        };
        i += 1 + close?;
        if matches!(c.as_bytes()[0], b'"' | b'\'') {
            i += 1;
        }
    }
    None
}

/// Where a basic string's closing quote is in `s` (the text after its opening quote).
fn find_basic_end(s: &str) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return Some(i),
            _ => {}
        }
    }
    None
}

/// Where `c` first is in `s` outside quotes.
fn find_outside_quotes(s: &str, c: char) -> Option<usize> {
    let mut i = 0;
    while i < s.len() {
        let ch = s[i..].chars().next()?;
        match ch {
            '"' => i += 1 + find_basic_end(&s[i + 1..])? + 1,
            '\'' => i += 1 + s[i + 1..].find('\'')? + 1,
            _ if ch == c => return Some(i),
            _ => i += ch.len_utf8(),
        }
    }
    None
}

/// The parts of a dotted key (`a."b.c".d`).
fn parse_key(s: &str) -> Option<Vec<String>> {
    let mut parts = Vec::new();
    let mut rest = s.trim();
    loop {
        let (part, after) = if let Some(r) = rest.strip_prefix('"') {
            let end = find_basic_end(r)?;
            (unescape(&r[..end])?, &r[end + 1..])
        } else if let Some(r) = rest.strip_prefix('\'') {
            let end = r.find('\'')?;
            (r[..end].to_owned(), &r[end + 1..])
        } else {
            let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')).unwrap_or(rest.len());
            if end == 0 {
                return None;
            }
            (rest[..end].to_owned(), &rest[end..])
        };
        parts.push(part);
        let after = after.trim_start();
        if after.is_empty() {
            return Some(parts);
        }
        rest = after.strip_prefix('.')?.trim_start();
    }
}

/// A basic string's text with its escapes read.
fn unescape(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        out.push(match chars.next()? {
            'b' => '\u{8}',
            't' => '\t',
            'n' => '\n',
            'f' => '\u{c}',
            'r' => '\r',
            'e' => '\u{1b}',
            '"' => '"',
            '\\' => '\\',
            u @ ('u' | 'U') => {
                let len = if u == 'u' { 4 } else { 8 };
                let hex: String = chars.by_ref().take(len).collect();
                char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?
            }
            _ => return None,
        });
    }
    Some(out)
}

/// The keys of a `[a.b]` or `[[a.b]]` header, and whether it is the second kind.
fn parse_header(line: &str) -> Option<(Vec<String>, bool)> {
    let array = line.starts_with("[[");
    let inner = &line[if array { 2 } else { 1 }..];
    let close = find_outside_quotes(inner, ']')?;
    let after = &inner[close..];
    let after = after.strip_prefix(if array { "]]" } else { "]" })?.trim_start();
    if !(after.is_empty() || after.starts_with('#')) {
        return None;
    }
    Some((parse_key(&inner[..close])?, array))
}

fn newline(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// Whether `keys` starts with `prefix`.
fn under(keys: &[String], prefix: &[&str]) -> bool {
    keys.len() >= prefix.len() && keys.iter().zip(prefix).all(|(k, p)| k == p)
}

/// Whether `table` starts with `keys`.
fn above(keys: &[String], table: &[&str]) -> bool {
    keys.len() <= table.len() && keys.iter().zip(table).all(|(k, t)| k == t)
}

/// The lines of `text` and the header lines of table `table` (and of the
/// tables below it), refusing a file where `table` is defined any other way.
fn find(text: &str, table: &[&str]) -> Result<(Vec<Line>, Vec<usize>), String> {
    let all = lines(text)?;
    let name = table.join(".");
    let mut current: Vec<String> = Vec::new();
    let mut own = Vec::new();
    let mut exact = 0;
    for (n, line) in all.iter().enumerate() {
        if let Some((keys, array)) = &line.header {
            if *array && (under(keys, table) || above(keys, table)) {
                return Err(format!("`{}` is an array of tables there; edit it by hand", keys.join(".")));
            }
            if under(keys, table) {
                own.push(n);
                exact += usize::from(keys.len() == table.len());
            }
            current.clone_from(keys);
            continue;
        }
        if let Some(key) = &line.key {
            let full: Vec<String> = current.iter().chain(key).cloned().collect();
            if (under(&full, table) || above(&full, table)) && !under(&current, table) {
                return Err(format!("`{name}` is set by the line `{}`; edit it by hand", text[line.text.clone()].trim()));
            }
        }
    }
    if exact > 1 {
        return Err(format!("`[{name}]` is there more than once"));
    }
    Ok((all, own))
}

/// Makes table `table` hold `fields` (each a key and its value as TOML text):
/// a value already there for one of those keys is replaced, a missing one is
/// added, and anything else in the table stays. A missing table is added at
/// the end of the file. Returns the new text, which is `text` itself when
/// nothing needed to change.
pub fn set_table(text: &str, table: &[&str], fields: &[(&str, String)]) -> Result<String, String> {
    let (all, own) = find(text, table)?;
    let nl = newline(text);
    let header = own.iter().copied().find(|&n| all[n].header.as_ref().is_some_and(|(k, _)| k.len() == table.len()));
    let Some(header) = header else {
        let mut out = text.to_owned();
        // No line end at the end of the file: none after the table either, so
        // taking it out gives back the same bytes.
        let bare = !out.is_empty() && !out.ends_with('\n');
        if !out.is_empty() {
            if bare {
                out.push_str(nl);
            }
            out.push_str(nl);
        }
        out.push_str(&format!("[{}]{nl}", table.join(".")));
        for (key, value) in fields {
            out.push_str(&format!("{key} = {value}{nl}"));
        }
        if bare {
            out.truncate(out.len() - nl.len());
        }
        return Ok(out);
    };
    let body_end = all[header + 1..].iter().position(|l| l.header.is_some()).map_or(all.len(), |i| header + 1 + i);
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut missing = String::new();
    for (key, value) in fields {
        let found = (header + 1..body_end).find(|&n| all[n].key.as_ref().is_some_and(|k| k.len() == 1 && k[0] == *key));
        match found {
            Some(n) => {
                let line = &all[n];
                let body = &text[line.text.clone()];
                let eq = find_outside_quotes(body, '=').expect("a key line has `=`");
                let old = body[eq + 1..].trim();
                if line.open {
                    return Err(format!("`{key}` in `[{}]` runs over several lines; edit it by hand", table.join(".")));
                }
                if strip_comment(old) != value {
                    let indent = &body[..body.len() - body.trim_start().len()];
                    edits.push((line.text.clone(), format!("{indent}{key} = {value}")));
                }
            }
            None => missing.push_str(&format!("{key} = {value}{nl}")),
        }
    }
    if !missing.is_empty() {
        let at = all[header].next;
        // A header on the last line without a line end needs one first.
        let gap = if at == all[header].text.end { nl } else { "" };
        edits.push((at..at, format!("{gap}{missing}")));
    }
    edits.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
    let mut out = text.to_owned();
    for (range, with) in edits {
        out.replace_range(range, &with);
    }
    Ok(out)
}

/// The value text before a trailing comment.
fn strip_comment(value: &str) -> &str {
    find_outside_quotes(value, '#').map_or(value, |i| value[..i].trim_end())
}

/// Takes out table `table` and the tables below it. If what was taken out
/// ran to the end of the file, the blank line [`set_table`] put before a
/// table it added goes too (and the line end it added before that, when the
/// file ends without one). Returns the new text, which is `text` itself
/// when the table is not there.
pub fn remove_table(text: &str, table: &[&str]) -> Result<String, String> {
    let (all, own) = find(text, table)?;
    let mut out = text.to_owned();
    let mut at_end = false;
    for &n in own.iter().rev() {
        let end = all[n + 1..].iter().position(|l| l.header.is_some()).map_or(text.len(), |i| all[n + 1 + i].text.start);
        at_end |= end == text.len();
        out.replace_range(all[n].text.start..end, "");
    }
    if at_end {
        let nl = newline(text);
        let doubled = format!("{nl}{nl}");
        if out.ends_with(&doubled) {
            // The blank line, and the line end added when the file had none.
            let cut = if text.ends_with('\n') { nl.len() } else { 2 * nl.len() };
            out.truncate(out.len() - cut);
        }
    }
    Ok(out)
}

/// `s` as a TOML basic string.
pub fn string(s: &str) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Checks that `text` reads as lines this module understands.
pub fn check(text: &str) -> Result<(), String> {
    lines(text).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &[&str] = &["mcp_servers", "lajush"];

    fn fields() -> Vec<(&'static str, String)> {
        vec![("command", string(r"C:\it's here\lajush.exe")), ("args", r#"["mcp"]"#.to_owned())]
    }

    fn round_trip(text: &str) -> String {
        let with = set_table(text, TABLE, &fields()).unwrap();
        assert_eq!(set_table(&with, TABLE, &fields()).unwrap(), with, "a second time changes nothing");
        assert_eq!(remove_table(&with, TABLE).unwrap(), text, "taking it out gives back the text\nwith:\n{with}");
        with
    }

    #[test]
    fn adds_a_table_and_takes_it_out_unchanged() {
        let with = round_trip("model = \"x\"\n\n[mcp_servers.other]\ncommand = \"npx\"\n");
        assert!(
            with.ends_with("command = \"npx\"\n\n[mcp_servers.lajush]\ncommand = \"C:\\\\it's here\\\\lajush.exe\"\nargs = [\"mcp\"]\n"),
            "{with}"
        );
        assert_eq!(round_trip(""), "[mcp_servers.lajush]\ncommand = \"C:\\\\it's here\\\\lajush.exe\"\nargs = [\"mcp\"]\n");
        round_trip("a = 1\r\n[b]\r\nc = 2\r\n");
        // A file without a line end at its end gets none after the table either.
        round_trip("a = 1");
        round_trip("\u{feff}[mcp_servers]\nother = { command = \"x\" }\n\n");
        round_trip("s = '''\n[mcp_servers.lajush]\n'''\n");
        round_trip("[mcp_servers.other]\nargs = [\n  \"-y\", # first\n  \"[x]\",\n]\nenv = { A = \"}\" }\n");
    }

    #[test]
    fn updates_only_the_keys_it_owns() {
        let text = "[mcp_servers.lajush]\ncommand = \"old.exe\" # mine\nenv = { LAJUSH_MAX_CALLS = \"4\" }\n\n[other]\nx = 1\n";
        let with = set_table(text, TABLE, &fields()).unwrap();
        assert_eq!(
            with,
            "[mcp_servers.lajush]\nargs = [\"mcp\"]\ncommand = \"C:\\\\it's here\\\\lajush.exe\"\nenv = { LAJUSH_MAX_CALLS = \"4\" }\n\n[other]\nx = 1\n"
        );
        assert_eq!(set_table(&with, TABLE, &fields()).unwrap(), with);
        // Taking it out takes the whole table, and only it.
        assert_eq!(remove_table(&with, TABLE).unwrap(), "[other]\nx = 1\n");
    }

    #[test]
    fn knows_quoted_and_spaced_headers_name_the_same_table() {
        let text = "[ mcp_servers . \"lajush\" ]\ncommand = \"x\"\n[mcp_servers.lajush.env]\nA = \"1\"\n";
        let with = set_table(text, TABLE, &fields()).unwrap();
        assert!(with.starts_with("[ mcp_servers . \"lajush\" ]\nargs = [\"mcp\"]\ncommand = \"C:"), "{with}");
        assert_eq!(remove_table(&with, TABLE).unwrap(), "");
    }

    #[test]
    fn refuses_what_it_cannot_edit_safely() {
        for bad in [
            "mcp_servers = { lajush = { command = \"x\" } }\n",
            "mcp_servers.lajush.command = \"x\"\n",
            "[mcp_servers]\nlajush = { command = \"x\" }\n",
            "[mcp_servers]\nlajush.command = \"x\"\n",
            "[[mcp_servers]]\nx = 1\n",
            "[mcp_servers.lajush]\n[mcp_servers.\"lajush\"]\n",
            "[mcp_servers.lajush]\nargs = [\n  \"mcp\",\n]\n",
            "[broken\n",
            "just words\n",
            "a = [\n  1,\n",
            "s = '''\nopen\n",
        ] {
            assert!(set_table(bad, TABLE, &fields()).is_err(), "{bad}");
        }
    }

    #[test]
    fn checks_the_whole_file() {
        assert!(check("[a]\nb = [\n  1,\n]\n").is_ok());
        assert!(check("b = { c = 1\n").is_err());
    }

    #[test]
    fn writes_basic_strings() {
        assert_eq!(string(r#"C:\a "b"\c"#), r#""C:\\a \"b\"\\c""#);
        assert_eq!(string("\u{1}"), "\"\\u0001\"");
    }
}
