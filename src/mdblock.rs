//! Puts a marked block of text in a Markdown file, or takes it out, keeping
//! every other byte.
//!
//! `lajush install` adds its rule for agents to the instructions file a
//! client reads (an `AGENTS.md`, say) between [`START`] and [`END`] lines,
//! at the end of the file; `lajush uninstall` takes the block out and gives
//! back the file as it was.

/// The line a block starts with.
pub const START: &str = "<!-- lajush:start -->";
/// The line a block ends with.
pub const END: &str = "<!-- lajush:end -->";

fn newline(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// The block's text, from the start of its [`START`] line to the end of its
/// [`END`] line (without that line's line end), if it is there; an error if
/// the markers are not one pair in order.
fn find(text: &str) -> Result<Option<(usize, usize)>, String> {
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
        let line = text[at..end].strip_suffix('\r').unwrap_or(&text[at..end]);
        let line = line.trim_start_matches('\u{feff}').trim();
        if line == START {
            starts.push(at + text[at..].len() - text[at..].trim_start_matches('\u{feff}').len());
        } else if line == END {
            ends.push(at + text[at..end].strip_suffix('\r').unwrap_or(&text[at..end]).len());
        }
        at = end + 1;
    }
    match (starts.as_slice(), ends.as_slice()) {
        ([], []) => Ok(None),
        ([start], [end]) if start < end => Ok(Some((*start, *end))),
        _ => Err(format!("the lajush markers ({START} … {END}) are not one pair in order; fix them by hand")),
    }
}

/// The block holding `body` (lines separated by `\n`), with `nl` line ends.
fn block(body: &str, nl: &str) -> String {
    format!("{START}{nl}{}{nl}{END}", body.lines().collect::<Vec<_>>().join(nl))
}

/// Makes the file's block hold `body`: replaces the block that is there, or
/// adds one at the end. Returns the new text, which is `text` itself when
/// nothing needed to change.
pub fn set_block(text: &str, body: &str) -> Result<String, String> {
    let nl = newline(text);
    let new = block(body, nl);
    if let Some((start, end)) = find(text)? {
        let mut out = text.to_owned();
        out.replace_range(start..end, &new);
        return Ok(out);
    }
    Ok(if text.is_empty() {
        format!("{new}{nl}")
    } else if text.ends_with('\n') {
        format!("{text}{nl}{new}{nl}")
    } else {
        // No line end at the end: none after the block either, so taking it
        // out gives back the same bytes.
        format!("{text}{nl}{nl}{new}")
    })
}

/// Takes the block out. If it ran to the end of the file, the blank line
/// [`set_block`] put before it goes too. Returns the new text, which is
/// `text` itself when there is no block.
pub fn remove_block(text: &str) -> Result<String, String> {
    let Some((start, end)) = find(text)? else { return Ok(text.to_owned()) };
    let nl = newline(text);
    let line_end = if text[end..].starts_with(nl) { end + nl.len() } else { end };
    let mut out = text.to_owned();
    out.replace_range(start..line_end, "");
    if line_end == text.len() {
        let doubled = format!("{nl}{nl}");
        if out.ends_with(&doubled) {
            // One line end for the blank line, and the one install added when
            // the file had none at its end.
            let cut = if line_end == end { 2 * nl.len() } else { nl.len() };
            out.truncate(out.len() - cut);
        }
    }
    Ok(out)
}

/// Whether the file has a block.
pub fn has_block(text: &str) -> Result<bool, String> {
    Ok(find(text)?.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = "Use lajush.\nIt is fast.";

    fn round_trip(text: &str) -> String {
        let with = set_block(text, BODY).unwrap();
        assert!(has_block(&with).unwrap(), "{with:?}");
        assert_eq!(set_block(&with, BODY).unwrap(), with, "a second time changes nothing");
        assert_eq!(remove_block(&with).unwrap(), text, "taking it out gives back the text\nwith: {with:?}");
        with
    }

    #[test]
    fn adds_a_block_and_takes_it_out_unchanged() {
        assert_eq!(round_trip(""), "<!-- lajush:start -->\nUse lajush.\nIt is fast.\n<!-- lajush:end -->\n");
        assert_eq!(round_trip("# Mine\n"), "# Mine\n\n<!-- lajush:start -->\nUse lajush.\nIt is fast.\n<!-- lajush:end -->\n");
        round_trip("# Mine\n\n");
        assert_eq!(round_trip("# Mine"), "# Mine\n\n<!-- lajush:start -->\nUse lajush.\nIt is fast.\n<!-- lajush:end -->");
        let crlf = round_trip("\u{feff}# Mine\r\n");
        assert!(crlf.ends_with("\r\n<!-- lajush:start -->\r\nUse lajush.\r\nIt is fast.\r\n<!-- lajush:end -->\r\n"), "{crlf:?}");
    }

    #[test]
    fn replaces_a_block_with_other_text_and_keeps_what_is_around_it() {
        let text = "a\n<!-- lajush:start -->\nold\n<!-- lajush:end -->\nb\n";
        let with = set_block(text, BODY).unwrap();
        assert_eq!(with, "a\n<!-- lajush:start -->\nUse lajush.\nIt is fast.\n<!-- lajush:end -->\nb\n");
        assert_eq!(remove_block(&with).unwrap(), "a\nb\n");
        assert_eq!(remove_block("no block\n").unwrap(), "no block\n");
        assert!(!has_block("no block\n").unwrap());
    }

    #[test]
    fn refuses_markers_that_are_not_one_pair() {
        for bad in [
            "<!-- lajush:start -->\n",
            "<!-- lajush:end -->\n<!-- lajush:start -->\n",
            "<!-- lajush:start -->\n<!-- lajush:end -->\n<!-- lajush:start -->\n<!-- lajush:end -->\n",
        ] {
            assert!(set_block(bad, BODY).is_err(), "{bad:?}");
            assert!(remove_block(bad).is_err(), "{bad:?}");
        }
    }
}
