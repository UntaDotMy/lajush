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

/// Makes the file's block hold `body`: replaces the block that is there, or
/// adds one at the end. Returns the new text, which is `text` itself when
/// nothing needed to change.
pub fn set_block(text: &str, _body: &str) -> Result<String, String> {
    Ok(text.to_owned())
}

/// Takes the block out. If it ran to the end of the file, the blank line
/// [`set_block`] put before it goes too. Returns the new text, which is
/// `text` itself when there is no block.
pub fn remove_block(text: &str) -> Result<String, String> {
    Ok(text.to_owned())
}

/// Whether the file has a block.
pub fn has_block(_text: &str) -> Result<bool, String> {
    Ok(false)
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
