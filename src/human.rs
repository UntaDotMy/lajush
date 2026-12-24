//! Sizes as the GNU commands show them: in blocks, or for people (`1.5K`), and the ways to ask for that.

use crate::count::{self, Wrong};
use crate::getopt::argmatch;

/// The letters of the powers of 1000 and 1024, from the first on; the first is a small one for 1000.
const LETTERS: &[u8] = b"KMGTPEZYRQ";

/// What stands behind a size.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// Nothing.
    Plain,
    /// The unit it is in (`12K`, `12KiB`, `12kB`).
    Named(Name),
    /// The unit that suits it (`1.5K`).
    People(Name),
}

/// How a unit is called.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Name {
    /// How many of one unit the next has: 1000 or 1024.
    base: u64,
    /// Whether its name ends in a `B`.
    is_full: bool,
}

impl Name {
    /// The name of a power of the base. @param power: which.
    fn of(self, power: usize) -> String {
        let letter = power.checked_sub(1).and_then(|at| LETTERS.get(at)).map(|&letter| match letter {
            b'K' if self.base == 1000 => 'k',
            _ => char::from(letter),
        });
        let binary = letter.filter(|_| self.is_full && self.base == 1024).map(|_| 'i');
        letter.into_iter().chain(binary).chain(self.is_full.then_some('B')).collect()
    }

    /// Shows an amount in the largest unit that it has one of, rounded up: with a tenth while it is below ten. @param amount: the amount; @param shows_zero: whether a tenth of 0 is shown.
    fn suit(self, amount: u128, shows_zero: bool) -> String {
        let base = u128::from(self.base);
        let (mut unit, mut power) = (1, 0);
        while power < LETTERS.len() && amount / unit >= base {
            (unit, power) = (unit * base, power + 1);
        }
        let mut whole = amount.div_ceil(unit);
        let mut tenth = None;
        if power > 0 && whole == base && power < LETTERS.len() {
            (whole, tenth, power) = (1, Some(0), power + 1);
        } else if power > 0 {
            let tenths = amount.saturating_mul(10).div_ceil(unit);
            if tenths < 100 {
                (whole, tenth) = (tenths / 10, Some(tenths % 10));
            }
        }
        let tenth = tenth.filter(|&tenth| shows_zero || tenth > 0).map_or_else(String::new, |tenth| format!(".{tenth}"));
        format!("{whole}{tenth}{}", self.of(power))
    }
}

/// How sizes are shown.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Unit {
    /// The bytes of one.
    pub(crate) size: u64,
    kind: Kind,
}

impl Unit {
    /// As `-h` shows them.
    pub(crate) const PEOPLE: Self = Self { size: 1, kind: Kind::People(Name { base: 1024, is_full: false }) };
    /// As `--si` does.
    pub(crate) const PEOPLE_SI: Self = Self { size: 1, kind: Kind::People(Name { base: 1000, is_full: false }) };

    /// Plain numbers of blocks. @param size: the bytes of one.
    pub(crate) const fn blocks(size: u64) -> Self {
        Self { size, kind: Kind::Plain }
    }

    /// The same way to show numbers of files, which are counted one by one.
    pub(crate) const fn of_ones(self) -> Self {
        Self { size: 1, ..self }
    }

    /// Reads a block size (`1K`, `MB`, `human-readable`). A `'` before it asks for digits in groups, which the C locale does not have. @param spec: the text.
    pub(crate) fn read(spec: &str) -> Result<Self, Wrong> {
        let spec = spec.strip_prefix('\'').unwrap_or(spec);
        if let Ok(unit) = argmatch("", spec, &[("human-readable", Self::PEOPLE), ("si", Self::PEOPLE_SI)]) {
            return Ok(unit);
        }
        let size = count::whole(spec, "eEgGkKmMpPtTyYzZ")?;
        let size = u64::try_from(size).map_err(|_| if size < 0 { Wrong::Text } else { Wrong::Size })?;
        if size == 0 {
            return Err(Wrong::Text);
        }
        if spec.contains(|c: char| c.is_ascii_digit()) {
            return Ok(Self::blocks(size));
        }
        let is_full = spec.ends_with('B');
        let base = if is_full && !spec.ends_with("iB") { 1000 } else { 1024 };
        Ok(Self { size, kind: Kind::Named(Name { base, is_full }) })
    }

    /// What a command shows sizes in that was not told. @param env: reads a variable; @param own: the command's own variable.
    pub(crate) fn of_environment(env: &dyn Fn(&str) -> Option<String>, own: &str) -> Self {
        let asked = env(own).or_else(|| env("BLOCK_SIZE")).or_else(|| env("BLOCKSIZE"));
        let usual = Self::blocks(if env("POSIXLY_CORRECT").is_some() { 512 } else { 1024 });
        asked.and_then(|spec| Self::read(&spec).ok()).unwrap_or(usual)
    }

    /// Whether each size is shown in a unit of its own.
    pub(crate) const fn is_for_people(self) -> bool {
        matches!(self.kind, Kind::People(_))
    }

    /// The unit's own name, `1K` or `1MB`: with 1000 or 1024 for a K, whichever it is a round number of.
    pub(crate) fn name(self) -> String {
        // @param base: 1000 or 1024. @returns how often the size can be divided by it.
        let rounds = |base: u64| {
            std::iter::successors(Some(self.size), |&rest| (rest > 0 && rest.is_multiple_of(base)).then(|| rest / base)).count()
        };
        let asked = match self.kind {
            Kind::Plain => Name { base: 1000, is_full: false },
            Kind::Named(name) | Kind::People(name) => name,
        };
        let base = match rounds(1000).cmp(&rounds(1024)) {
            std::cmp::Ordering::Less => 1024,
            std::cmp::Ordering::Equal => asked.base,
            std::cmp::Ordering::Greater => 1000,
        };
        Name { base, is_full: asked.is_full || base == 1000 }.suit(self.size.into(), false)
    }

    /// Shows a size, rounded up. @param n: how many; @param from: the bytes of one.
    pub(crate) fn show(self, n: u64, from: u64) -> String {
        let amount = u128::from(n) * u128::from(from);
        let whole = amount.div_ceil(u128::from(self.size));
        match self.kind {
            Kind::Plain => whole.to_string(),
            Kind::Named(name) => format!("{whole}{}", name.of(self.size.checked_ilog(name.base).unwrap_or(0) as usize)),
            Kind::People(name) => name.suit(whole, true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_round_up() {
        for (spec, n, from, want) in [
            ("human", 1023, 1, "1023"),
            ("human", 1024, 1, "1.0K"),
            ("human", 1025, 1, "1.1K"),
            ("human", 10 * 1024, 1, "10K"),
            ("human", 10 * 1024 - 1, 1, "10K"),
            ("human", 10 * 1024 + 1, 1, "11K"),
            ("human", 1023 * 1024 + 1, 1, "1.0M"),
            ("human", u64::MAX, 1, "16E"),
            ("human", u64::MAX, 512, "8.0Z"),
            ("human", 0, 1, "0"),
            ("si", 1_000_000, 1, "1.0M"),
            ("si", 1_500, 1, "1.5k"),
            ("1024", 8, 512, "4"),
            ("1024", 3, 512, "2"),
            ("K", 3, 512, "2K"),
            ("KiB", 3, 512, "2KiB"),
            ("kB", 3, 512, "2kB"),
            ("MB", 1, 1, "1MB"),
            ("'1K", 2, 1024, "2"),
        ] {
            assert_eq!(Unit::read(spec).map(|unit| unit.show(n, from)).as_deref(), Ok(want), "{spec} {n}");
        }
    }

    #[test]
    fn block_sizes_are_read_as_by_gnu() {
        for (spec, want) in [
            ("1K", Ok("1K")),
            ("K", Ok("1K")),
            ("kB", Ok("1kB")),
            ("KiB", Ok("1KiB")),
            ("'1", Ok("1B")),
            ("512", Ok("512B")),
            ("1500", Ok("1.5kB")),
            ("1000000", Ok("1MB")),
            ("1024000", Ok("1.1MB")),
            ("10M", Ok("10M")),
            ("0", Err(Wrong::Text)),
            ("-1", Err(Wrong::Text)),
            ("1x", Err(Wrong::Unit)),
            ("1Q", Err(Wrong::Unit)),
            ("99E", Err(Wrong::Size)),
        ] {
            assert_eq!(Unit::read(spec).map(Unit::name).as_deref(), want.as_ref().copied(), "{spec}");
        }
    }
}
