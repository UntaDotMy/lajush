//! The names `du` leaves out: `--exclude` and `-X`.

use brush_core::rawbytes;

use crate::fnmatch::Wild;
use crate::utf8::Chars;

/// Patterns; a file is left out if one matches its path, or what is behind any `/` of it.
#[derive(Default)]
pub(super) struct Excludes(Vec<Wild>);

impl Excludes {
    pub(super) const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// @param pattern: one more; @param chars: what a character is.
    pub(super) fn add(&mut self, pattern: &str, chars: Chars) {
        self.0.push(Wild::new(pattern, false, chars));
    }

    /// Takes the patterns of a file, one on each line; blanks at the end of a line do not count. @param text: what is in the file; @param chars: what a character is.
    pub(super) fn add_lines(&mut self, text: &[u8], chars: Chars) {
        for line in text.split(|&byte| byte == b'\n') {
            let end = line.iter().rposition(|byte| !matches!(byte, b' ' | b'\t'..=b'\r'));
            if let Some(end) = end {
                self.add(&rawbytes::decode(&line[..=end]), chars);
            }
        }
    }

    /// Whether a file is left out. @param path: the file, as it is shown.
    pub(super) fn holds(&self, path: &str) -> bool {
        let behind = path.match_indices('/').map(|(at, _)| &path[at + 1..]).filter(|rest| !rest.starts_with('/'));
        !self.is_empty() && std::iter::once(path).chain(behind).any(|name| self.0.iter().any(|wild| wild.fits(name)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_match_from_any_slash_on() {
        for (pattern, path, want) in [
            ("b", "a/b", true),
            ("b", "a/bc", false),
            ("a", "a/b", false),
            ("a/b", "x/a/b", true),
            ("*.o", "x/y.o", true),
            ("x*c", "a/x/b/c", true),
            ("[ab]", "x/b", true),
            ("./b", "./b", true),
            ("\\b", "a/b", true),
        ] {
            let mut excludes = Excludes::default();
            excludes.add(pattern, Chars::default());
            assert_eq!(excludes.holds(path), want, "{pattern} {path}");
        }
    }

    #[test]
    fn files_of_patterns_lose_blanks_at_line_ends() {
        let mut excludes = Excludes::default();
        excludes.add_lines(b"a \t\r\n\n  \n b\nc", Chars::default());
        for (path, want) in [("a", true), ("", false), ("b", false), (" b", true), ("c", true)] {
            assert_eq!(excludes.holds(path), want, "{path:?}");
        }
    }
}
