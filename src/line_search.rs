//! Finds the lines of a text that a pattern matches, 64 bytes of the text at a time.
//!
//! Most patterns that are searched for are a few characters or classes in a row, perhaps at a line's start or end. For each block of the text, one
//! comparison per character says where that character stands, as one bit per byte; shifted by its place in the pattern and combined, they say where
//! the pattern does. Which lines hold a match then comes from one addition: see [`Lines::add`].

use regex_automata::dfa::{Automaton, StartKind, dense};
use regex_automata::util::primitives::StateID;
use regex_automata::util::{start, syntax};
use regex_automata::{Anchored, MatchKind, nfa::thompson};
use regex_syntax::hir::{Class, ClassBytes, ClassBytesRange, ClassUnicode, ClassUnicodeRange, Hir, HirKind, Look};

/// The search with the instructions of one kind of processor. @param $features: their names. The module it is used in has the bytes that are compared at once, `Many`, how many of these a block is, `PARTS`, and what is done with them.
macro_rules! search {
    ($features:literal) => {
        /// A place of a row, ready to be compared.
        struct Ready {
            at: usize,
            test: Test,
            /// What the bytes are compared with, or are taken from first, and what with then.
            with: [(Many, Many); MOST_RANGES],
        }

        impl Ready {
            /// @param place: a place that has a test.
            #[target_feature(enable = $features)]
            fn new(place: &Place) -> Option<Self> {
                let test = place.test?;
                let with = match test {
                    Test::Byte(byte) | Test::Not(byte) => [(all(byte), all(0)); MOST_RANGES],
                    Test::Letter(small) => [(all(small), all(0x20)); MOST_RANGES],
                    Test::Ranges(ranges, _) => ranges.map(|(first, more)| (all(first), all(more))),
                };
                Some(Self { at: place.at, test, with })
            }

            /// Where the bytes of a block are that it is for, one bit for each. @param block: them.
            #[target_feature(enable = $features)]
            #[inline]
            fn mask(&self, block: [Many; PARTS]) -> u64 {
                let ((first, second), mut found) = (self.with[0], block);
                // A function such as `map` is compiled without these instructions, and calls one that has them for each part.
                match self.test {
                    Test::Byte(_) | Test::Not(_) => {
                        for part in &mut found {
                            *part = same(*part, first);
                        }
                    }
                    Test::Letter(_) => {
                        for part in &mut found {
                            *part = same(either(*part, second), first);
                        }
                    }
                    Test::Ranges(_, 1) => {
                        for part in &mut found {
                            *part = within(*part, first, second);
                        }
                    }
                    Test::Ranges(_, number) => {
                        for part in &mut found {
                            let bytes = *part;
                            *part = within(bytes, first, second);
                            for (first, more) in &self.with[1..number] {
                                *part = either(*part, within(bytes, *first, *more));
                            }
                        }
                    }
                }
                let found = bits(found);
                if matches!(self.test, Test::Not(_)) { !found } else { found }
            }
        }

        /// How many lines hold one of some rows. @param rows: them. @param text: whole lines; the last need not have an end.
        #[target_feature(enable = $features)]
        pub(super) fn count(rows: &[Row], text: &[u8]) -> u64 {
            let mut lines = Lines::default();
            each_block(rows, text, |_, found, ends| {
                if found != 0 || lines.is_held {
                    lines.add(found, ends.mask());
                }
                true
            });
            lines.count
        }

        /// Where some row starts first in each line that has one. @param rows: them. @param text: whole lines; the last need not have an end. @param take: gets the places, each with how many lines end before it, and some behind the text's end. @returns how many lines end in it.
        #[target_feature(enable = $features)]
        pub(super) fn places(rows: &[Row], text: &[u8], take: &mut dyn FnMut(usize, u64)) -> u64 {
            let (mut is_held, mut count) = (false, 0);
            each_block(rows, text, |at, mut found, ends| {
                let mut ends = ends.mask();
                if at + BLOCK > text.len() {
                    // What stands behind the text are no lines.
                    ends &= !(u64::MAX << (text.len() - at.min(text.len())));
                }
                if is_held {
                    found &= !super::up_to_first(ends);
                    is_held = ends == 0;
                }
                while found != 0 {
                    let first = found.isolate_lowest_one();
                    take(at + first.trailing_zeros() as usize, count + u64::from((ends & (first - 1)).count_ones()));
                    // Where lines end from there on.
                    let behind = ends & first.wrapping_neg();
                    is_held = behind == 0;
                    found &= !super::up_to_first(behind);
                }
                count += u64::from(ends.count_ones());
                true
            });
            count
        }

        /// Where one of some bytes stands, each time. @param row: a row of nothing but these. @param text: the text. @param take: gets the places.
        #[target_feature(enable = $features)]
        pub(super) fn each(row: &[Row; 1], text: &[u8], take: &mut dyn FnMut(usize)) {
            each_block(row, text, |at, mut found, _| {
                while found != 0 {
                    let place = at + found.trailing_zeros() as usize;
                    if place < text.len() {
                        take(place);
                    }
                    found &= found - 1;
                }
                true
            });
        }

        /// Where so many lines end, or those that there are. @param text: whole lines. @param most: how many. @returns the place behind the last of them, and how many.
        #[target_feature(enable = $features)]
        pub(super) fn lines_until(text: &[u8], most: u64) -> (usize, u64) {
            let (mut count, mut to) = (0, None);
            each_block(&[], text, |at, _, ends| {
                let mut ends = ends.mask();
                if at + BLOCK > text.len() {
                    ends &= !(u64::MAX << (text.len() - at.min(text.len())));
                }
                let here = u64::from(ends.count_ones());
                if count + here >= most {
                    for _ in count + 1..most {
                        ends &= ends - 1;
                    }
                    to = Some(at + ends.trailing_zeros() as usize + 1);
                    return false;
                }
                count += here;
                true
            });
            to.map_or((text.len(), count), |to| (to, most))
        }

        /// Where lines end in a block.
        struct Ends([Many; PARTS], Many);

        impl Ends {
            /// One bit for each byte.
            #[target_feature(enable = $features)]
            #[inline]
            fn mask(&self) -> u64 {
                let mut ends = self.0;
                for part in &mut ends {
                    *part = same(*part, self.1);
                }
                bits(ends)
            }
        }

        /// Goes through a text, 64 bytes at a time, until it is told to stop.
        /// @param rows: what to look for. @param text: whole lines; the last need not have an end. @param take: gets where a block starts, where in it a row does, and where its lines end; says whether to go on.
        #[target_feature(enable = $features)]
        #[inline]
        fn each_block(rows: &[Row], text: &[u8], mut take: impl FnMut(usize, u64, Ends) -> bool) {
            let reach = rows.iter().map(|row| row.reach).max().unwrap_or(0);
            let is_bound = rows.iter().any(|row| row.at_start);
            let ready = rows.iter().map(|row| (row, row.places.iter().map_while(|place| Ready::new(place)).collect()));
            let ready: Vec<(&Row, Vec<Ready>)> = ready.collect();
            let newline = all(b'\n');
            let mut is_start = true;
            // @param text: holds the block, and as much behind it as a row reaches. @param at: where the block starts. @param before: how much of the text was before that.
            let mut block = |text: &[u8], at: usize, before: usize| {
                let ends = Ends(load(&text[at..at + BLOCK]), newline);
                let mut starts = u64::MAX;
                if is_bound {
                    let ends = ends.mask();
                    starts = ends << 1 | u64::from(is_start);
                    is_start = ends >> (BLOCK - 1) == 1;
                }
                let mut all = 0;
                for (row, places) in &ready {
                    let mut found = if row.at_start { starts } else { u64::MAX };
                    for place in places {
                        found &= place.mask(load(&text[at + place.at..at + place.at + BLOCK]));
                        if found == 0 {
                            break;
                        }
                    }
                    if found != 0 && places.len() < row.places.len() {
                        found = row.checked(places.len(), text, at, found);
                    }
                    all |= found;
                }
                take(before + at, all, ends)
            };
            let mut at = 0;
            while at + BLOCK + reach <= text.len() {
                if !block(text, at, 0) {
                    return;
                }
                at += BLOCK;
            }
            // The rest with line ends behind it, and a block of these alone, for the last line has none.
            let mut tail = [b'\n'; TAIL];
            let rest = &text[at..];
            tail[..rest.len()].copy_from_slice(rest);
            for number in 0..=rest.len() / BLOCK {
                if !block(&tail, number * BLOCK, at) {
                    return;
                }
            }
        }
    };
}

#[cfg(target_arch = "x86_64")]
#[path = "line_search/avx2.rs"]
mod avx2;
#[cfg(target_arch = "aarch64")]
#[path = "line_search/neon.rs"]
mod neon;
#[cfg(target_arch = "x86_64")]
#[path = "line_search/sse2.rs"]
mod sse2;

/// The bytes looked at at a time.
const BLOCK: usize = 64;

/// The most bytes a pattern may be long, and the most that may stand for one another.
const MOST: (usize, usize) = (32, 4);

/// The most ranges of bytes that are compared at once.
const MOST_RANGES: usize = 3;

/// The most memory for an automaton, and for making it.
const MOST_MEMORY: (usize, usize) = (1 << 18, 1 << 20);

/// The text that is left at the end, with line ends behind it.
const TAIL: usize = 2 * BLOCK + 2 * MOST.0;

/// Finds the lines that a pattern matches.
#[derive(Clone)]
pub(crate) struct LineSearch {
    /// The way in any text.
    any: Option<Way>,
    /// The way in a text that is all ASCII, if that is another.
    in_ascii: Option<Way>,
}

/// How lines are found.
#[derive(Clone)]
pub(crate) enum Way {
    /// The pattern matches every line.
    All,
    /// It is one of some rows of bytes.
    Rows(Vec<Row>),
    /// An automaton runs it; it starts in this state at each line's start.
    Automaton(Box<dense::DFA<Vec<u32>>>, StateID),
}

/// Some bytes.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
struct Set([u64; 4]);

impl Set {
    /// @param byte: the only one in it.
    fn of(byte: u8) -> Self {
        let mut set = Self::default();
        set.add(byte, byte);
        set
    }

    /// @param first: the first of the bytes to add. @param last: the last.
    fn add(&mut self, first: u8, last: u8) {
        for byte in first..=last {
            self.0[usize::from(byte >> 6)] |= 1 << (byte & 63);
        }
    }

    /// @param byte: the byte asked for.
    fn has(self, byte: u8) -> bool {
        self.0[usize::from(byte >> 6)] >> (byte & 63) & 1 == 1
    }

    /// The bytes in it as ranges.
    fn ranges(self) -> Vec<(u8, u8)> {
        let mut ranges: Vec<(u8, u8)> = vec![];
        for byte in (0..=u8::MAX).filter(|byte| self.has(*byte)) {
            match ranges.last_mut() {
                Some((_, last)) if last.checked_add(1) == Some(byte) => *last = byte,
                _ => ranges.push((byte, byte)),
            }
        }
        ranges
    }

    /// How often its bytes are met in texts, roughly.
    fn weight(self) -> u32 {
        let weight = |byte: u8| match byte {
            b' ' | b'e' | b't' | b'a' | b'o' | b'i' | b'n' | b's' | b'r' => 8,
            b'a'..=b'z' | b'0'..=b'2' => 5,
            b'3'..=b'9' => 4,
            b'\n' => 3,
            b'!'..=b'~' => 2,
            _ => 1,
        };
        (0..=u8::MAX).filter(|byte| self.has(*byte)).map(weight).sum()
    }
}

/// How a set's bytes are found, 64 bytes of text at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Test {
    Byte(u8),
    /// Any byte but this.
    Not(u8),
    /// A letter in both cases; this is the small one.
    Letter(u8),
    /// The first of some bytes in a row, and how many follow it.
    Ranges([(u8, u8); MOST_RANGES], usize),
}

impl Test {
    /// @param set: the bytes. @param in_ascii: whether no byte past ASCII will be met. @returns nothing if they are too many ranges.
    fn new(set: Set, in_ascii: bool) -> Option<Self> {
        let mut others = Set(set.0.map(|bits| !bits));
        if in_ascii {
            others.0[2..].fill(0);
        }
        if let [(first, last)] = *others.ranges().as_slice()
            && first == last
        {
            return Some(Self::Not(first));
        }
        let ranges = set.ranges();
        match *ranges.as_slice() {
            [(first, last)] if first == last => return Some(Self::Byte(first)),
            [(large, last), (small, end)] if large == last && small == end && small == large | 0x20 && small != large => {
                return Some(Self::Letter(small));
            }
            _ => {}
        }
        let mut given = [(0, 0); MOST_RANGES];
        for (range, place) in ranges.iter().zip(given.iter_mut()) {
            *place = (range.0, range.1 - range.0);
        }
        (1..=MOST_RANGES).contains(&ranges.len()).then_some(Self::Ranges(given, ranges.len()))
    }
}

/// One place of a row.
#[derive(Clone, Debug)]
struct Place {
    /// How far it is behind the row's first.
    at: usize,
    set: Set,
    test: Option<Test>,
}

/// Bytes in a row, each one of a set.
#[derive(Clone, Debug)]
pub(crate) struct Row {
    /// Those that are met least come first.
    places: Vec<Place>,
    at_start: bool,
    /// How far the last place is behind the first.
    reach: usize,
}

/// A part of a pattern that matches one byte or none.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Part {
    Start,
    End,
    One(Set),
}

/// What a pattern matches, if that is a few rows of bytes. @param hir: the pattern. @param in_ascii: whether what it matches in a text that is all ASCII will do.
fn rows_of(hir: &Hir, in_ascii: bool) -> Option<Vec<Vec<Part>>> {
    Some(match hir.kind() {
        HirKind::Empty => vec![vec![]],
        HirKind::Literal(text) if !text.0.contains(&b'\n') => vec![text.0.iter().map(|byte| Part::One(Set::of(*byte))).collect()],
        HirKind::Class(class) => {
            let mut set = Set::default();
            match class {
                Class::Unicode(class) => {
                    for range in class.iter() {
                        if in_ascii && !range.start().is_ascii() {
                            break;
                        }
                        let last = if in_ascii { range.end().min('\x7f') } else { range.end() };
                        set.add(u8::try_from(range.start()).ok()?, u8::try_from(last).ok().filter(u8::is_ascii)?);
                    }
                }
                Class::Bytes(class) => class.iter().for_each(|range| set.add(range.start(), range.end())),
            }
            set.0[0] &= !(1 << b'\n');
            if set == Set::default() {
                return None;
            }
            vec![vec![Part::One(set)]]
        }
        HirKind::Look(Look::StartLF) => vec![vec![Part::Start]],
        HirKind::Look(Look::EndLF) => vec![vec![Part::End]],
        HirKind::Repetition(it) if it.max == Some(it.min) && it.min as usize <= MOST.0 => {
            let one = rows_of(&it.sub, in_ascii)?;
            let mut rows = vec![vec![]];
            for _ in 0..it.min {
                rows = joined(&rows, &one)?;
            }
            rows
        }
        HirKind::Capture(it) => rows_of(&it.sub, in_ascii)?,
        HirKind::Concat(parts) => {
            let mut rows = vec![vec![]];
            for part in parts {
                rows = joined(&rows, &rows_of(part, in_ascii)?)?;
            }
            rows
        }
        HirKind::Alternation(parts) => {
            let mut rows = vec![];
            for part in parts {
                rows.extend(rows_of(part, in_ascii)?);
                if rows.len() > MOST.1 {
                    return None;
                }
            }
            rows
        }
        _ => return None,
    })
}

/// Every row of one kind with every row of another behind it. @param before: the first ones. @param behind: the others.
fn joined(before: &[Vec<Part>], behind: &[Vec<Part>]) -> Option<Vec<Vec<Part>>> {
    let rows: Vec<Vec<Part>> = before.iter().flat_map(|row| behind.iter().map(|more| [row.as_slice(), more].concat())).collect();
    (rows.len() <= MOST.1 && rows.iter().all(|row| row.len() <= MOST.0)).then_some(rows)
}

impl Row {
    /// @param rows: what each is made of. @param in_ascii: whether the text will be all ASCII. @returns nothing if there is none, or one cannot be searched for.
    fn all(rows: &[Vec<Part>], in_ascii: bool) -> Option<Vec<Self>> {
        rows.iter().map(|parts| Self::new(parts, in_ascii)).collect::<Option<Vec<Self>>>().filter(|rows| !rows.is_empty())
    }

    /// @param parts: what it is made of. @param in_ascii: whether the text will be all ASCII. @returns nothing if it holds no byte, or cannot be searched for.
    fn new(mut parts: &[Part], in_ascii: bool) -> Option<Self> {
        let mut at_start = false;
        while let [Part::Start, rest @ ..] = parts {
            (at_start, parts) = (true, rest);
        }
        let mut at_end = false;
        while let [rest @ .., Part::End] = parts {
            (at_end, parts) = (true, rest);
        }
        let end = at_end.then_some(Set::of(b'\n'));
        let sets = parts.iter().map(|part| if let Part::One(set) = part { Some(*set) } else { None });
        let sets: Vec<Set> = sets.collect::<Option<_>>()?;
        let reach = sets.len() + usize::from(at_end);
        let mut places: Vec<Place> =
            sets.iter().copied().chain(end).enumerate().map(|(at, set)| Place { at, set, test: Test::new(set, in_ascii) }).collect();
        places.sort_by_key(|place| (place.test.is_none(), place.set.weight()));
        let is_searchable = !sets.is_empty() && places[0].test.is_some();
        is_searchable.then_some(Self { places, at_start, reach })
    }

    /// Which of some places in a block the row starts at.
    /// @param from: its first place that is not known to fit. @param text: holds the block, and as much behind it as the row reaches. @param at: where the block starts. @param found: the places, one bit for each byte.
    fn checked(&self, from: usize, text: &[u8], at: usize, mut found: u64) -> u64 {
        let mut left = found;
        while left != 0 {
            let start = at + left.trailing_zeros() as usize;
            if !self.places[from..].iter().all(|place| place.set.has(text[start + place.at])) {
                found &= !left.isolate_lowest_one();
            }
            left &= left - 1;
        }
        found
    }
}

/// Counts the lines that hold a match.
#[derive(Default)]
struct Lines {
    count: u64,
    /// Whether the line that the last block ended in holds one so far.
    is_held: bool,
}

impl Lines {
    /// Takes the next block. Where no line ends, the bits of `!ends` are one run of ones for each line: a match added anywhere in a run carries over
    /// into the bit behind it, that of the line's end, and any more matches in the line stay in the run.
    /// @param found: where matches start. @param ends: where lines end.
    fn add(&mut self, found: u64, ends: u64) {
        let (sum, is_over) = (!ends).overflowing_add(found);
        let (sum, is_over_too) = sum.overflowing_add(u64::from(self.is_held));
        self.is_held = is_over || is_over_too;
        self.count += u64::from((sum & ends).count_ones());
    }
}

/// How many lines a text has; the last need not have an end. @param text: whole lines.
pub(crate) fn lines_in(text: &[u8]) -> u64 {
    let ends = memchr::memchr_iter(b'\n', text).count() as u64;
    ends + u64::from(text.last().is_some_and(|last| *last != b'\n'))
}

impl LineSearch {
    /// @param hir: the pattern, in which `^` and `$` are a line's. @param is_automaton: whether an automaton will do, for what is not a few rows of bytes. @returns nothing where another way is better.
    pub(crate) fn new(hir: &Hir, is_automaton: bool) -> Option<Self> {
        let rows = Way::rows(hir, false);
        if rows.is_some() {
            return Some(Self { any: rows, in_ascii: None });
        }
        let any = Some(if is_automaton { Way::automaton(hir)? } else { return None });
        Some(Self { any, in_ascii: Way::rows(hir, true) })
    }

    /// For a pattern that says what is matched in a text that is all ASCII only. @param hir: as for [`Self::new`].
    pub(crate) fn in_ascii(hir: &Hir) -> Option<Self> {
        let way = Way::rows(hir, true).or_else(|| Way::automaton(hir));
        way.is_some().then_some(Self { any: None, in_ascii: way })
    }

    /// Finds the lines that some pattern of two matches. @param hirs: the patterns, as for [`Self::new`].
    pub(crate) fn any_of(hirs: Vec<Hir>) -> Option<Self> {
        Self::new(&Hir::alternation(hirs), true)
    }

    /// The way in a text. @param is_ascii: whether it is all ASCII, if that is asked.
    pub(crate) fn way(&self, is_ascii: impl FnOnce() -> bool) -> Option<&Way> {
        match &self.in_ascii {
            Some(way) if is_ascii() => Some(way),
            _ => self.any.as_ref(),
        }
    }
}

/// A pattern for a text that is one line without its end, as one for whole lines. @param hir: the pattern. @returns nothing if it asks for what is no part of the line.
pub(crate) fn of_lines(hir: &Hir) -> Option<Hir> {
    Some(match hir.kind() {
        HirKind::Empty => Hir::empty(),
        HirKind::Literal(text) => {
            if text.0.contains(&b'\n') {
                Hir::fail()
            } else {
                hir.clone()
            }
        }
        HirKind::Class(Class::Unicode(class)) => {
            let mut class = class.clone();
            class.difference(&ClassUnicode::new([ClassUnicodeRange::new('\n', '\n')]));
            Hir::class(Class::Unicode(class))
        }
        HirKind::Class(Class::Bytes(class)) => {
            let mut class = class.clone();
            class.difference(&ClassBytes::new([ClassBytesRange::new(b'\n', b'\n')]));
            Hir::class(Class::Bytes(class))
        }
        HirKind::Look(Look::Start | Look::StartLF) => Hir::look(Look::StartLF),
        HirKind::Look(Look::End | Look::EndLF) => Hir::look(Look::EndLF),
        HirKind::Look(_) => return None,
        HirKind::Repetition(it) => Hir::repetition(it.with(of_lines(&it.sub)?)),
        HirKind::Capture(it) => of_lines(&it.sub)?,
        HirKind::Concat(parts) => Hir::concat(parts.iter().map(of_lines).collect::<Option<_>>()?),
        HirKind::Alternation(parts) => Hir::alternation(parts.iter().map(of_lines).collect::<Option<_>>()?),
    })
}

impl Way {
    /// @param hir: the pattern. @param in_ascii: whether only what it matches in a text that is all ASCII counts. @returns nothing if it is not a few rows of bytes.
    fn rows(hir: &Hir, in_ascii: bool) -> Option<Self> {
        let rows = rows_of(hir, in_ascii)?;
        if rows.iter().any(Vec::is_empty) { Some(Self::All) } else { Row::all(&rows, in_ascii).map(Self::Rows) }
    }

    /// How many lines have a match. @param text: whole lines; the last need not have an end.
    pub(crate) fn count(&self, text: &[u8]) -> u64 {
        match self {
            Self::All => lines_in(text),
            Self::Rows(rows) => count_in(rows, text),
            Self::Automaton(..) => {
                let mut count = 0;
                self.each(text, &mut |_, _| count += 1);
                count
            }
        }
    }

    /// Finds the lines that have a match. @param text: whole lines; the last need not have an end. @param take: gets a place in each, or where it ends, and how many lines are before it. @returns how many lines end in the text.
    fn each(&self, text: &[u8], take: &mut dyn FnMut(usize, u64)) -> u64 {
        // Behind the last end there is no line.
        let is_open = text.last().is_some_and(|last| *last != b'\n');
        let is_in = |place: usize| place < text.len() || is_open && place == text.len();
        let ends = |text: &[u8]| memchr::memchr_iter(b'\n', text).count() as u64;
        let (mut at, mut count) = (0, 0);
        match self {
            Self::All => {
                while at < text.len() {
                    take(at, count);
                    at = memchr::memchr(b'\n', &text[at..]).map_or(text.len(), |end| at + end + 1);
                    count += 1;
                }
                count - u64::from(is_open)
            }
            Self::Rows(rows) => places_in(rows, text, &mut |place, number| {
                if is_in(place) {
                    take(place, number);
                }
            }),
            Self::Automaton(dfa, start) => {
                while at < text.len()
                    && let Some(place) = run(dfa, *start, text, at).filter(|place| is_in(*place))
                {
                    count += ends(&text[at..place]);
                    take(place, count);
                    let end = memchr::memchr(b'\n', &text[place..]);
                    count += u64::from(end.is_some());
                    at = end.map_or(text.len(), |end| place + end + 1);
                }
                count + ends(&text[at..])
            }
        }
    }

    /// An automaton. @param hir: the pattern. @returns nothing if it would be large.
    fn automaton(hir: &Hir) -> Option<Self> {
        let config = thompson::Config::new().utf8(false).nfa_size_limit(Some(MOST_MEMORY.0));
        let nfa = thompson::Compiler::new().configure(config).build_from_hir(hir).ok()?;
        let config = dense::Config::new()
            .start_kind(StartKind::Unanchored)
            .match_kind(MatchKind::All)
            .dfa_size_limit(Some(MOST_MEMORY.0))
            .determinize_size_limit(Some(MOST_MEMORY.1));
        let dfa = dense::Builder::new().syntax(syntax::Config::new().utf8(false)).configure(config).build_from_nfa(&nfa).ok()?;
        let start = dfa.start_state(&start::Config::new().anchored(Anchored::No).look_behind(Some(b'\n'))).ok()?;
        (!dfa.is_special_state(start) || dfa.is_accel_state(start)).then(|| Self::Automaton(Box::new(dfa), start))
    }
}

/// About how much text is looked through at a time.
const PIECE: usize = 64 * 1024;

/// The lines with a match of a text that is read from its start to its end, found some at a time.
#[derive(Default)]
pub(crate) struct Hits {
    /// A place in each of them, or where it ends, and the line's number.
    places: Vec<(usize, u64)>,
    /// Which of these is next.
    next: usize,
    /// Up to where they were looked for.
    to: usize,
    /// The number of the line that starts there.
    number: u64,
}

/// What [`Hits::pass`] went over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Passed {
    /// The size of these lines.
    pub(crate) size: usize,
    /// How many they are.
    pub(crate) count: u64,
    /// Whether the line behind them is known to have a match.
    pub(crate) is_hit: bool,
}

impl Hits {
    /// Forgets them, for the text is another one or lies elsewhere.
    pub(crate) fn forget(&mut self) {
        self.places.clear();
        (self.next, self.to) = (0, 0);
    }

    /// A place in the next line that has a match, or where that line ends, and the line's number.
    /// @param way: finds it. @param text: the text, of whole lines; the last need not have an end. @param from: the start of one of them, which none asked for later is before. @param number: that line's number.
    pub(crate) fn next(&mut self, way: &Way, text: &[u8], from: usize, number: u64) -> Option<(usize, u64)> {
        if from >= text.len() || matches!(way, Way::All) {
            return (from < text.len()).then_some((from, number));
        }
        loop {
            while let Some(place) = self.places.get(self.next) {
                if place.0 >= from {
                    return Some(*place);
                }
                self.next += 1;
            }
            if from >= self.to {
                (self.to, self.number) = (from, number);
            }
            let piece = text.get(self.to..).filter(|rest| !rest.is_empty())?;
            let more = piece.get(PIECE..).and_then(|rest| memchr::memchr(b'\n', rest));
            let piece = more.map_or(piece, |more| &piece[..PIECE + more + 1]);
            self.places.clear();
            self.next = 0;
            let (base, before) = (self.to, self.number);
            self.number += way.each(piece, &mut |place, number| self.places.push((base + place, before + number)));
            self.to += piece.len();
        }
    }

    /// Goes over lines, up to the next that has a match. @param way: finds that; nothing where no line has one. @param text: as for [`Self::next`], but each line has its end. @param from: as there. @param number: as there. @param most: how many it may go over.
    pub(crate) fn pass(&mut self, way: Option<&Way>, text: &[u8], from: usize, number: u64, most: u64) -> Passed {
        let over = |to: usize, most: u64| {
            let (size, count) = lines_until(&text[from..to], most);
            Passed { size, count, is_hit: false }
        };
        let Some(way) = way else { return if most == 0 { Passed::default() } else { over(text.len(), most) } };
        match self.next(way, text, from, number) {
            Some((_, hit)) if hit == number => Passed { is_hit: true, ..Passed::default() },
            Some((place, hit)) if hit - number <= most => {
                let size = memchr::memrchr(b'\n', &text[from..place]).map_or(0, |at| at + 1);
                Passed { size, count: hit - number, is_hit: true }
            }
            _ if most == 0 => Passed::default(),
            Some((place, _)) => over(place, most),
            None => over(text.len(), most),
        }
    }
}

/// Finds some bytes in texts.
pub(crate) struct Finder([Row; 1]);

impl Finder {
    /// @param ranges: the first and the last of the bytes that are one behind the other. @returns nothing if they are too many ranges.
    pub(crate) fn new(ranges: &[(u8, u8)]) -> Option<Self> {
        let mut set = Set::default();
        for (first, last) in ranges {
            set.add(*first, *last);
        }
        Row::new(&[Part::One(set)], false).map(|row| Self([row]))
    }

    /// Where one of them stands, each time. @param text: the text. @param take: gets the places.
    pub(crate) fn each(&self, text: &[u8], take: &mut dyn FnMut(usize)) {
        #[cfg(target_arch = "x86_64")]
        if has_avx2() {
            // SAFETY: the processor has these instructions.
            return unsafe { avx2::each(&self.0, text, take) };
        }
        // SAFETY: every processor of this kind has these instructions.
        #[cfg(target_arch = "x86_64")]
        return unsafe { sse2::each(&self.0, text, take) };
        // SAFETY: every processor of this kind has these instructions.
        #[cfg(target_arch = "aarch64")]
        return unsafe { neon::each(&self.0, text, take) };
    }
}

/// Where so many lines end, or those that there are. @param text: whole lines. @param most: how many. @returns the place behind the last of them, and how many.
fn lines_until(text: &[u8], most: u64) -> (usize, u64) {
    #[cfg(target_arch = "x86_64")]
    if has_avx2() {
        // SAFETY: the processor has these instructions.
        return unsafe { avx2::lines_until(text, most) };
    }
    // SAFETY: every processor of this kind has these instructions.
    #[cfg(target_arch = "x86_64")]
    return unsafe { sse2::lines_until(text, most) };
    // SAFETY: every processor of this kind has these instructions.
    #[cfg(target_arch = "aarch64")]
    return unsafe { neon::lines_until(text, most) };
}

/// Whether the processor compares 32 bytes at once, and counts bits; all that do the one do the other.
#[cfg(target_arch = "x86_64")]
fn has_avx2() -> bool {
    std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("bmi1") && std::is_x86_feature_detected!("popcnt")
}

/// The bits up to the first that is set, or all. @param bits: any.
const fn up_to_first(bits: u64) -> u64 {
    bits ^ bits.wrapping_sub(1)
}

/// Where some row starts first in each line that has one. @param rows: them. @param text: whole lines; the last need not have an end. @param take: gets the places, each with how many lines end before it, and some behind the text's end. @returns how many lines end in it.
fn places_in(rows: &[Row], text: &[u8], take: &mut dyn FnMut(usize, u64)) -> u64 {
    #[cfg(target_arch = "x86_64")]
    if has_avx2() {
        // SAFETY: the processor has these instructions.
        return unsafe { avx2::places(rows, text, take) };
    }
    // SAFETY: every processor of this kind has these instructions.
    #[cfg(target_arch = "x86_64")]
    return unsafe { sse2::places(rows, text, take) };
    // SAFETY: every processor of this kind has these instructions.
    #[cfg(target_arch = "aarch64")]
    return unsafe { neon::places(rows, text, take) };
}

/// How many lines hold one of some rows. @param rows: them. @param text: whole lines; the last need not have an end.
fn count_in(rows: &[Row], text: &[u8]) -> u64 {
    #[cfg(target_arch = "x86_64")]
    if has_avx2() {
        // SAFETY: the processor has these instructions.
        return unsafe { avx2::count(rows, text) };
    }
    // SAFETY: every processor of this kind has these instructions.
    #[cfg(target_arch = "x86_64")]
    return unsafe { sse2::count(rows, text) };
    // SAFETY: every processor of this kind has these instructions.
    #[cfg(target_arch = "aarch64")]
    return unsafe { neon::count(rows, text) };
}

/// Runs an automaton until it matches; says where that ends. @param dfa: it. @param start: its state at a line's start. @param text: whole lines. @param from: where a line starts.
fn run(dfa: &dense::DFA<Vec<u32>>, start: StateID, text: &[u8], from: usize) -> Option<usize> {
    let (mut state, mut at) = (start, from);
    loop {
        if dfa.is_special_state(state) {
            if dfa.is_match_state(state) {
                // It says so one byte late.
                return Some(at - 1);
            }
            if dfa.is_accel_state(state) {
                let rest = &text[at..];
                let next = match *dfa.accelerator(state) {
                    [one] => memchr::memchr(one, rest),
                    [one, two] => memchr::memchr2(one, two, rest),
                    [one, two, three] => memchr::memchr3(one, two, three, rest),
                    _ => Some(0),
                };
                at = next.map_or(text.len(), |next| at + next);
            } else if dfa.is_dead_state(state) || dfa.is_quit_state(state) {
                return None;
            }
        }
        let Some(byte) = text.get(at) else { break };
        state = dfa.next_state(state, *byte);
        at += 1;
    }
    dfa.is_match_state(dfa.next_eoi_state(state)).then_some(text.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use regex_syntax::ParserBuilder;

    /// @param pattern: a pattern in the crate's own syntax.
    fn hir(pattern: &str) -> Hir {
        ParserBuilder::new().multi_line(true).utf8(false).build().parse(pattern).unwrap()
    }

    /// Texts of all lengths around a block's, with matches at all places.
    fn texts() -> Vec<Vec<u8>> {
        let mut texts = vec![b"".to_vec(), b"\n".to_vec(), b"\n\n\n".to_vec()];
        let words = ["", "a", "ab", "abc", "xabcx", "ABC", "7", "a7", "7b8", "-", "abcabc", "\u{e9}7", "a b"];
        let mut state = 1usize;
        for size in (0..140).chain([191, 192, 193, 255, 256, 257, 400, 1000]) {
            for _ in 0..3 {
                let mut text = String::new();
                while text.len() < size {
                    state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                    text += words[(state >> 33) % words.len()];
                    text += if (state >> 40).is_multiple_of(3) { "\n" } else { "" };
                }
                let mut text = text.into_bytes();
                text.truncate(size);
                texts.push(text);
            }
        }
        texts
    }

    #[test]
    fn lines_are_found_as_one_by_one() {
        let rows = [
            "7",
            "[0-9]",
            "abc",
            "(?i)abc",
            "^a",
            "c$",
            "^abc$",
            "[a-c][0-9]",
            "ab|7",
            "ABC|b8|^-",
            "[0-9]$",
            "x[a-c]{3}x",
            "(a)(b)",
            "-",
            "[ -]",
            "",
            "abcabcabc",
            "a|",
            "^7b8$|^ab$",
        ];
        let automata = ["a.b", "a+7", "7.*8", "(ab)*c$", "^$", "^.$", "a[^b]*b", "[^a]", "^(ab|7)+", "."];
        for (number, pattern) in rows.iter().chain(&automata).enumerate() {
            let hir = hir(pattern);
            let hir = of_lines(&hir).unwrap();
            let search = LineSearch::new(&hir, number >= rows.len()).unwrap_or_else(|| panic!("{pattern}"));
            let one = regex_automata::meta::Regex::builder().build_from_hir(&hir).unwrap();
            for text in texts() {
                let mut lines: Vec<&[u8]> = text.split(|byte| *byte == b'\n').collect();
                if lines.last().is_some_and(|last| last.is_empty()) {
                    lines.pop();
                }
                let matched: Vec<usize> = (0..lines.len()).filter(|line| one.is_match(lines[*line])).collect();
                let shown = String::from_utf8_lossy(&text);
                let way = search.way(|| text.is_ascii()).unwrap();
                assert_eq!(way.count(&text), matched.len() as u64, "{pattern}: {shown:?}");
                let (mut found, mut from, mut next, mut hits) = (vec![], 0, 0, Hits::default());
                while let Some((at, number)) = hits.next(way, &text, from, next) {
                    let line = memchr::memchr_iter(b'\n', &text[..at]).count();
                    assert_eq!(number, line as u64, "{pattern}: {shown:?}");
                    found.push(line);
                    next = number + 1;
                    from = memchr::memchr(b'\n', &text[at..]).map_or(text.len(), |end| at + end + 1);
                }
                assert_eq!(found, matched, "{pattern}: {shown:?}");
            }
        }
    }

    #[test]
    fn lines_are_gone_over_up_to_a_match() {
        let search = LineSearch::new(&hir("7"), false).unwrap();
        let way = search.way(|| false);
        for text in texts() {
            let whole = &text[..memchr::memrchr(b'\n', &text).map_or(0, |at| at + 1)];
            let lines: Vec<&[u8]> = whole.split_inclusive(|byte| *byte == b'\n').collect();
            for most in [0, 1, 2, 3, 10, 30, u64::MAX] {
                let size = |lines: &[&[u8]]| lines.iter().map(|line| line.len()).sum::<usize>();
                let count = lines.len().min(usize::try_from(most).unwrap_or(usize::MAX));
                let all = Hits::default().pass(None, whole, 0, 0, most);
                assert_eq!(all, Passed { size: size(&lines[..count]), count: count as u64, is_hit: false });
                let (mut hits, mut line) = (Hits::default(), 0);
                while line < lines.len() {
                    let left = &lines[line..];
                    let count = left.len().min(usize::try_from(most).unwrap_or(usize::MAX));
                    let hit = left.iter().position(|line| line.contains(&b'7')).filter(|hit| *hit <= count);
                    let count = hit.unwrap_or(count);
                    let passed = Passed { size: size(&left[..count]), count: count as u64, is_hit: hit.is_some() };
                    assert_eq!(hits.pass(way, whole, size(&lines[..line]), line as u64, most), passed);
                    line += count + 1;
                }
            }
        }
    }

    #[test]
    fn bytes_are_found_each_time() {
        let finder = Finder::new(&[(b'a', b'b'), (b'7', b'7'), (128, 255)]).unwrap();
        for text in texts() {
            let mut found = vec![];
            finder.each(&text, &mut |at| found.push(at));
            let is_one = |at: &usize| matches!(text[*at], b'a' | b'b' | b'7' | 128..);
            assert_eq!(found, (0..text.len()).filter(is_one).collect::<Vec<_>>());
        }
    }

    #[test]
    fn what_is_no_row_is_left_to_others() {
        for pattern in ["a*", "a+", "a.*b", r"\ba", "\u{e9}|[\u{e8}-\u{ea}]", "a|b|cd|ef|gh|ij|kl", "^$", "a^", "$a", "[ab]{40}"] {
            assert!(LineSearch::new(&hir(pattern), false).is_none(), "{pattern}");
        }
    }
}
