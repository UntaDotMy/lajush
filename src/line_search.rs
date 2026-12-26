//! Finds the lines of a text that a pattern matches, 64 bytes of the text at a time.
//! Most patterns that are searched for are a few characters or classes in a row, perhaps at a line's start or end. For each block of the text, one comparison per character says where that character stands, as one bit per byte; shifted by its place in the pattern and combined, they say where the pattern does. Which lines hold a match then comes from one addition: see [`Lines::take`].

use regex_automata::dfa::{Automaton, StartKind, dense};
use regex_automata::util::primitives::StateID;
use regex_automata::util::{start, syntax};
use regex_automata::{Anchored, MatchKind, nfa::thompson};
use regex_syntax::hir::{Class, ClassBytes, ClassBytesRange, ClassUnicode, ClassUnicodeRange, Hir, HirKind, Look};

use crate::gnu_regex::compiling;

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

            /// Makes the bytes of a block 0xff that it is for, and the others 0. No `map` here: it is compiled without these instructions, and would call one that has them for each part. @param block: them.
            #[target_feature(enable = $features)]
            #[inline]
            fn fits(&self, block: [Many; PARTS]) -> [Many; PARTS] {
                let ((first, second), mut found) = (self.with[0], block);
                match self.test {
                    Test::Byte(_) => {
                        for part in &mut found {
                            *part = same(*part, first);
                        }
                    }
                    Test::Not(_) => {
                        for part in &mut found {
                            *part = same(same(*part, first), second);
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
                found
            }
        }

        /// One of the two places of a row that are looked at first: the bytes there are all in one run once some bits are set in them.
        #[derive(Clone, Copy)]
        struct Quick {
            at: usize,
            set: Many,
            first: Many,
            more: Many,
        }

        impl Quick {
            /// The two for a row. @param row: it, of which one place at least has a test.
            #[target_feature(enable = $features)]
            fn of(row: &Row) -> [Self; 2] {
                let one = Self::new(&row.places[0]).unwrap_or(Self { at: 0, set: all(0), first: all(0), more: all(u8::MAX) });
                [one, row.places.get(1).and_then(|place| Self::new(place)).unwrap_or(one)]
            }

            /// @param place: a place that has a test.
            #[target_feature(enable = $features)]
            fn new(place: &Place) -> Option<Self> {
                let (set, first, more) = place.test?.run();
                Some(Self { at: place.at, set: all(set), first: all(first), more: all(more) })
            }

            /// Where the bytes are that it is for, or some more. @param bytes: some of a text.
            #[target_feature(enable = $features)]
            #[inline]
            fn mask<const IS_BYTE: bool>(&self, bytes: Many) -> Many {
                if IS_BYTE { same(bytes, self.first) } else { within(either(bytes, self.set), self.first, self.more) }
            }

            /// As [`Self::mask`], one bit for each byte of a block. @param is_byte: whether it is for one byte. @param block: the bytes.
            #[target_feature(enable = $features)]
            #[inline]
            fn block(&self, is_byte: bool, mut block: [Many; PARTS]) -> u64 {
                for part in &mut block {
                    *part = if is_byte { self.mask::<true>(*part) } else { self.mask::<false>(*part) };
                }
                bits(block)
            }
        }

        /// Goes over blocks in which no row starts, faster than one is looked at.
        /// @param rows: two places of each. @param text: the text. @param at: where the first block starts. @param until: no block starts here or behind that. @returns where the first starts that may have a row, or that is left, and how many lines end in the others, if that is asked.
        #[target_feature(enable = $features)]
        fn pass_over<const ROWS: usize, const IS_BYTE: bool, const COUNTS: bool>(
            rows: &[[Quick; 2]; ROWS],
            text: &[u8],
            mut at: usize,
            until: usize,
        ) -> (usize, u64) {
            let (newline, mut count) = (all(b'\n'), 0);
            while at < until {
                let mut found = all(0);
                for [one, other] in rows {
                    let (some, more) = (load(&text[at + one.at..]), load(&text[at + other.at..]));
                    for part in 0..PARTS {
                        found = either(found, both(one.mask::<IS_BYTE>(some[part]), other.mask::<IS_BYTE>(more[part])));
                    }
                }
                if is_any(found) {
                    break;
                }
                if COUNTS {
                    count += u64::from(Ends(load(&text[at..]), newline).mask().count_ones());
                }
                at += BLOCK;
            }
            (at, count)
        }

        /// The places of some rows that are looked at first.
        struct First {
            /// Two places of each row; behind the last of these those of the first again.
            all: [[Quick; 2]; MOST.1],
            count: usize,
        }

        impl First {
            /// @param rows: the rows. @returns nothing if there is none.
            #[target_feature(enable = $features)]
            fn new(rows: &[Row]) -> Option<Self> {
                let mut all = [Quick::of(rows.first()?); MOST.1];
                for (row, place) in rows.iter().zip(&mut all) {
                    *place = Quick::of(row);
                }
                Some(Self { all, count: rows.len().min(MOST.1) })
            }

            /// Two places of each row.
            fn rows(&self) -> &[[Quick; 2]] {
                &self.all[..self.count]
            }

            /// As [`pass_over`]. @param text: as there. @param at: as there. @param until: as there. @param is_byte: whether all of the places are for one byte each.
            #[target_feature(enable = $features)]
            fn pass<const COUNTS: bool>(&self, text: &[u8], at: usize, until: usize, is_byte: bool) -> (usize, u64) {
                match (self.rows(), is_byte) {
                    (&[one], true) => pass_over::<1, true, COUNTS>(&[one], text, at, until),
                    (&[one], false) => pass_over::<1, false, COUNTS>(&[one], text, at, until),
                    (&[one, other], true) => pass_over::<2, true, COUNTS>(&[one, other], text, at, until),
                    (&[one, other], false) => pass_over::<2, false, COUNTS>(&[one, other], text, at, until),
                    (_, true) => pass_over::<{ MOST.1 }, true, COUNTS>(&self.all, text, at, until),
                    (_, false) => pass_over::<{ MOST.1 }, false, COUNTS>(&self.all, text, at, until),
                }
            }
        }

        /// A row, ready to be looked for in many blocks at once.
        struct Dense {
            /// Its first places.
            near: Vec<Quick>,
            /// Whether each of these is for one byte.
            is_byte: bool,
            /// What these leave open.
            rest: Vec<Ready>,
        }

        impl Dense {
            /// @param row: the row.
            #[target_feature(enable = $features)]
            fn new(row: &Row) -> Self {
                let (mut near, mut rest) = (Vec::with_capacity(NEAR), Vec::new());
                for place in &row.places {
                    let quick = if near.len() < NEAR { Quick::new(place) } else { None };
                    if quick.is_none() || !place.test.is_some_and(Test::is_run) {
                        rest.extend(Ready::new(place));
                    }
                    near.extend(quick);
                }
                let is_byte = row.places.iter().take(near.len()).all(|place| matches!(place.test, Some(Test::Byte(_))));
                Self { near, is_byte, rest }
            }

            /// Where the row starts in some blocks. @param row: it. @param text: holds them, and as much behind them as the row reaches. @param at: where they start. @param ends: where lines end in them. @param found: gets the places, with those that it has.
            #[target_feature(enable = $features)]
            fn look(&self, row: &Row, text: &[u8], at: usize, ends: &[u64; BLOCKS], found: &mut [u64; BLOCKS]) {
                let mut here = [0; BLOCKS];
                let behind = &text[at..];
                match (self.near.len(), self.is_byte) {
                    (1, true) => fit::<1, true>(&self.near, behind, &mut here),
                    (1, false) => fit::<1, false>(&self.near, behind, &mut here),
                    (2, true) => fit::<2, true>(&self.near, behind, &mut here),
                    (2, false) => fit::<2, false>(&self.near, behind, &mut here),
                    (3, true) => fit::<3, true>(&self.near, behind, &mut here),
                    (3, false) => fit::<3, false>(&self.near, behind, &mut here),
                    (_, true) => fit::<NEAR, true>(&self.near, behind, &mut here),
                    (_, false) => fit::<NEAR, false>(&self.near, behind, &mut here),
                }
                let known = row.places.iter().take_while(|place| place.test.is_some()).count();
                if row.at_start || !self.rest.is_empty() || known < row.places.len() {
                    let mut is_start = at == 0 || text[at - 1] == b'\n';
                    for (number, (here, ends)) in here.iter_mut().zip(ends).enumerate() {
                        let at = at + number * BLOCK;
                        if row.at_start {
                            *here &= ends << 1 | u64::from(is_start);
                            is_start = ends >> (BLOCK - 1) != 0;
                        }
                        for place in &self.rest {
                            if *here == 0 {
                                break;
                            }
                            *here &= bits(place.fits(load(&text[at + place.at..])));
                        }
                        *here = row.checked(known, text, at, *here);
                    }
                }
                for (found, here) in found.iter_mut().zip(here) {
                    *found |= here;
                }
            }
        }

        /// Where some places fit all at once in some blocks. @param places: them. @param text: the blocks, and as much behind them as the places reach. @param found: gets one bit for each byte.
        #[target_feature(enable = $features)]
        fn fit<const PLACES: usize, const IS_BYTE: bool>(places: &[Quick], text: &[u8], found: &mut [u64; BLOCKS]) {
            let places: &[Quick; PLACES] = places.first_chunk().expect("so many places");
            // @param place: one of them. @returns the blocks as it sees them.
            let blocks = |place: &Quick| text[place.at..].as_chunks::<BLOCK>().0.first_chunk::<BLOCKS>().expect("so many blocks");
            let mut texts = [blocks(&places[0]); PLACES];
            for (text, place) in texts.iter_mut().zip(places) {
                *text = blocks(place);
            }
            let ones = same(places[0].first, places[0].first);
            for (number, found) in found.iter_mut().enumerate() {
                let mut fits = [ones; PARTS];
                for (text, place) in texts.iter().zip(places) {
                    for (fit, bytes) in fits.iter_mut().zip(load(&text[number])) {
                        *fit = both(*fit, place.mask::<IS_BYTE>(bytes));
                    }
                }
                *found = bits(fits);
            }
        }

        /// How many lines hold one of some rows. @param rows: them. @param text: whole lines; the last need not have an end.
        #[target_feature(enable = $features)]
        pub(super) fn count(rows: &[Row], text: &[u8]) -> u64 {
            let mut lines = Lines::default();
            let mut count = 0;
            each_block::<false>(rows, text, |_, found, ends, _| {
                count += u64::from(lines.take(found, ends).count_ones());
                if lines.is_held { Next::Any } else { Next::Found }
            });
            count
        }

        /// Where some row starts first in each line that has one. @param rows: them. @param text: whole lines; the last need not have an end. @param take: gets the places, each with how many lines end before it, and some behind the text's end. @returns how many lines end in it; no number is right unless `COUNTS` is set.
        #[target_feature(enable = $features)]
        pub(super) fn places<const COUNTS: bool>(rows: &[Row], text: &[u8], take: &mut dyn FnMut(usize, u64)) -> u64 {
            let (mut is_held, mut count) = (false, 0);
            each_block::<COUNTS>(rows, text, |at, mut found, mut ends, passed| {
                if !COUNTS && !is_held && found == 0 {
                    return Next::Found;
                }
                count += passed;
                if at + BLOCK > text.len() {
                    ends &= !(u64::MAX << (text.len() - at.min(text.len())));
                }
                if is_held {
                    found &= !super::up_to_first(ends);
                    is_held = ends == 0;
                }
                while found != 0 {
                    let first = found.isolate_lowest_one();
                    take(at + first.trailing_zeros() as usize, count + u64::from((ends & (first - 1)).count_ones()));
                    let behind = ends & first.wrapping_neg();
                    is_held = behind == 0;
                    found &= !super::up_to_first(behind);
                }
                count += u64::from(ends.count_ones());
                if is_held { Next::Any } else { Next::Found }
            });
            count
        }

        /// The lines that hold none of some rows, those that follow each other at once: `from` is where the first of them starts that were not given yet, `line` where the last line starts that a block before `seen` begins; a line that holds a row is in neither. @param rows: them. @param text: whole lines; the last need not have an end. @param take: gets where the first of some lines starts, and where the last ends.
        #[target_feature(enable = $features)]
        pub(super) fn others(rows: &[Row], text: &[u8], take: &mut dyn FnMut(usize, usize)) {
            let mut lines = Lines::default();
            let (mut from, mut line, mut seen) = (0, 0, 0);
            each_block::<false>(rows, text, |at, mut found, mut ends, _| {
                if seen != at {
                    if found == 0 {
                        return Next::Found;
                    }
                    line = memchr::memrchr(b'\n', &text[from..at]).map_or(from, |end| from + end + 1);
                }
                if at + BLOCK > text.len() {
                    let inside = !(u64::MAX << (text.len() - at.min(text.len())));
                    (found, ends) = (found & inside, ends & inside);
                }
                let with = lines.take(found, ends);
                let is_any = with != 0 || lines.is_held;
                if with == ends {
                    if is_any && from < line {
                        take(from, line);
                    }
                    if ends != 0 {
                        line = at + BLOCK - ends.leading_zeros() as usize;
                    }
                } else {
                    let mut left = ends;
                    while left != 0 {
                        if with & left.isolate_lowest_one() != 0 {
                            if from < line {
                                take(from, line);
                            }
                            from = at + left.trailing_zeros() as usize + 1;
                        }
                        line = at + left.trailing_zeros() as usize + 1;
                        left &= left - 1;
                    }
                    if lines.is_held && from < line {
                        take(from, line);
                    }
                }
                if lines.is_held || with == ends && is_any {
                    from = line;
                }
                seen = at + BLOCK;
                if lines.is_held { Next::Any } else { Next::Found }
            });
            if !lines.is_held && from < text.len() {
                take(from, text.len());
            }
        }

        /// Where a row starts, each time. @param row: it. @param text: the text. @param take: gets the places.
        #[target_feature(enable = $features)]
        pub(super) fn each(row: &[Row; 1], text: &[u8], take: &mut dyn FnMut(usize)) {
            each_block::<false>(row, text, |at, mut found, _, _| {
                while found != 0 {
                    let place = at + found.trailing_zeros() as usize;
                    if place < text.len() {
                        take(place);
                    }
                    found &= found - 1;
                }
                Next::Found
            });
        }

        /// Where bytes are not 0, one bit for each. @param block: they. @param kinds: the bits of a byte that are looked at.
        #[target_feature(enable = $features)]
        #[inline]
        fn of_kinds(mut block: [Many; PARTS], kinds: Many) -> u64 {
            let none = all(0);
            for part in &mut block {
                *part = same(both(*part, kinds), none);
            }
            !bits(block)
        }

        /// As [`Pairs::next`]. @param pairs: them. @param text: as there. @param at: as there. @param until: as there. @param is_one: as there.
        #[target_feature(enable = $features)]
        pub(super) fn next_pair<const IS_STRICT: bool>(
            pairs: &Pairs<IS_STRICT>,
            text: &[u8],
            mut at: usize,
            until: usize,
            mut is_one: impl FnMut(usize) -> bool,
        ) -> Result<usize, usize> {
            let (letters, signs) = (pairs.letters.each_ref().map(|table| wide(table)), pairs.signs.each_ref().map(|table| wide(table)));
            let (first, second, word, twice) =
                (all(Pairs::<true>::FIRST), all(Pairs::<true>::SECOND), all(Pairs::<true>::WORD), all(Pairs::<true>::TWICE));
            let (key, sign, open) = (all(Pairs::<true>::KEY), all(Pairs::<true>::SIGN), all(Pairs::<true>::OPEN));
            // @param byte: the one before. @returns whether it is a letter or a digit, and whether a key may end with it.
            let ends = |byte: u8| (u64::from(pairs.is(0, byte, Pairs::<true>::WORD)), u64::from(pairs.is(1, byte, Pairs::<true>::KEY)));
            let mut before = at.checked_sub(1).and_then(|last| text.get(last)).map_or((0, 0), |byte| ends(*byte));
            while at < until && at + BLOCK < text.len() {
                let block = load(&text[at..]);
                let mut kinds = block;
                for part in &mut kinds {
                    *part = looked_up(*part, letters[0], letters[1]);
                }
                let next = text[at + BLOCK];
                let seconds = of_kinds(kinds, second) >> 1 | u64::from(pairs.is(0, next, Pairs::<true>::SECOND)) << (BLOCK - 1);
                let mut found = of_kinds(kinds, first) & seconds;
                if IS_STRICT {
                    let mut marks = block;
                    for part in &mut marks {
                        *part = looked_up(*part, signs[0], signs[1]);
                    }
                    let (words, twices, keys) = (of_kinds(kinds, word), of_kinds(kinds, twice), of_kinds(marks, key));
                    let twices_next = twices >> 1 | u64::from(pairs.is(0, next, Pairs::<true>::TWICE)) << (BLOCK - 1);
                    found &= !(words << 1 | before.0);
                    found |= twices & twices_next | of_kinds(marks, open);
                    found |= of_kinds(marks, sign) & (keys << 1 | before.1 | twices_next);
                    before = (words >> (BLOCK - 1), keys >> (BLOCK - 1));
                }
                while found != 0 {
                    let place = at + found.trailing_zeros() as usize;
                    if place >= until {
                        return Err(until);
                    }
                    if is_one(place) {
                        return Ok(place);
                    }
                    found &= found - 1;
                }
                at += BLOCK;
            }
            Err(at.min(until))
        }

        /// Where so many lines end, or those that there are. @param text: whole lines. @param most: how many. @returns the place behind the last of them, and how many.
        #[target_feature(enable = $features)]
        pub(super) fn lines_until(text: &[u8], most: u64) -> (usize, u64) {
            let (newline, mut count) = (all(b'\n'), 0);
            let (blocks, rest) = text.as_chunks::<BLOCK>();
            for (number, block) in blocks.iter().enumerate() {
                let mut ends = Ends(load(block), newline).mask();
                let here = u64::from(ends.count_ones());
                if count + here >= most {
                    for _ in count + 1..most {
                        ends &= ends - 1;
                    }
                    return (number * BLOCK + ends.trailing_zeros() as usize + 1, most);
                }
                count += here;
            }
            for (at, _) in rest.iter().enumerate().filter(|(_, byte)| **byte == b'\n') {
                count += 1;
                if count == most {
                    return (text.len() - rest.len() + at + 1, most);
                }
            }
            (text.len(), count)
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

        /// Goes through a text, 64 bytes at a time.
        /// Blocks in which no row can start are passed over, until that has not helped for some time, or lines begin with a row one after another: then many are looked at in one go. In the first blocks the other places of a row are looked at one by one, which asks for nothing to be made ready. @param rows: what to look for. @param text: whole lines; the last need not have an end. @param take: gets where a block starts, where in it a row does, where its lines end, and, if `COUNTS` is set, how many lines end in what was gone over just before; says what is next.
        #[target_feature(enable = $features)]
        #[inline]
        fn each_block<const COUNTS: bool>(rows: &[Row], text: &[u8], mut take: impl FnMut(usize, u64, u64, u64) -> Next) {
            let reach = rows.iter().map(|row| row.reach).max().unwrap_or(0);
            let first = First::new(rows);
            let is_byte = rows.iter().all(|row| row.places.iter().take(2).all(|place| matches!(place.test, Some(Test::Byte(_)))));
            let quick = first.as_ref().map_or(&[][..], First::rows);
            let (mut tried, mut ready) = (0, None);
            let (newline, whole) = (all(b'\n'), text);
            // @param text: holds the block, and as much behind it as a row reaches. @param at: where the block starts. @param before: how much of the text was before that.
            let mut block = |text: &[u8], at: usize, before: usize| {
                let ends = Ends(load(&text[at..]), newline).mask();
                let is_start = (before + at).checked_sub(1).is_none_or(|last| whole[last] == b'\n');
                let mut all = 0;
                for (number, row) in rows.iter().enumerate() {
                    let mut found = if row.at_start { ends << 1 | u64::from(is_start) } else { u64::MAX };
                    let mut known = 0;
                    if tried < MOST_TRIED {
                        let [one, other] = &quick[number];
                        found &= one.block(is_byte, load(&text[at + one.at..]));
                        if found != 0 {
                            found &= other.block(is_byte, load(&text[at + other.at..]));
                        }
                        tried += found.count_ones();
                    } else {
                        let ready: &Vec<Vec<Ready>> = ready.get_or_insert_with(|| {
                            rows.iter().map(|row| row.places.iter().map_while(|place| Ready::new(place)).collect()).collect()
                        });
                        for place in &ready[number] {
                            if found == 0 {
                                break;
                            }
                            found &= bits(place.fits(load(&text[at + place.at..])));
                        }
                        known = ready[number].len();
                    }
                    all |= row.checked(known, text, at, found);
                }
                (all, ends)
            };
            let line_end = Quick { at: 0, set: newline, first: newline, more: newline };
            let mut dense: Option<Vec<Dense>> = None;
            let until = (text.len() + 1).saturating_sub(BLOCK + reach);
            let (mut at, mut passed, mut next, mut lost) = (0, 0, Next::Found, 0);
            let (mut found, mut ends) = ([0; BLOCKS], [0; BLOCKS]);
            while at < until {
                let is_dense = lost >= MOST_LOST && at + (BLOCKS - 1) * BLOCK < until;
                if let (Next::Found, Some(first)) = (&next, &first)
                    && lost < MOST_LOST
                {
                    let (to, count) = first.pass::<COUNTS>(text, at, until, is_byte);
                    lost = if to == at { lost + 1 } else { lost.saturating_sub((to - at) / BLOCK) };
                    (at, passed) = (to, passed + count);
                    if at >= until {
                        break;
                    }
                }
                if is_dense {
                    let dense = dense.get_or_insert_with(|| rows.iter().map(|row| Dense::new(row)).collect());
                    fit::<1, true>(&[line_end], &text[at..], &mut ends);
                    found = [0; BLOCKS];
                    for (row, dense) in rows.iter().zip(dense) {
                        dense.look(row, text, at, &ends, &mut found);
                    }
                } else {
                    (found[0], ends[0]) = block(text, at, 0);
                    lost += usize::from(!matches!(next, Next::Found) && found[0] != 0);
                }
                for (found, ends) in found.iter().zip(&ends).take(if is_dense { BLOCKS } else { 1 }) {
                    next = take(at, *found, *ends, passed);
                    (at, passed) = (at + BLOCK, 0);
                }
                if is_dense && matches!(next, Next::Found) && found == [0; BLOCKS] {
                    lost = MOST_LOST - 1;
                }
            }
            let mut tail = [b'\n'; TAIL];
            let rest = &text[at..];
            tail[..rest.len()].copy_from_slice(rest);
            for number in 0..=rest.len() / BLOCK {
                let (found, ends) = block(&tail, number * BLOCK, at);
                take(at + number * BLOCK, found, ends, passed);
                passed = 0;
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

/// So many blocks may be looked at twice, for they may have a row, before each is looked at only once.
const MOST_LOST: usize = 16;

/// So many blocks are looked at in one go where many have a row: 1 KiB.
const BLOCKS: usize = 16;

/// So many places of a row are then looked at without asking whether those before fit anywhere: the processor would often guess that wrong.
const NEAR: usize = 4;

/// So many places that may start a row are looked at one by one before that is done for all of a block at once.
const MOST_TRIED: u32 = 64;

/// What is to be told of a text next.
enum Next {
    /// The block behind this one.
    Any,
    /// The next block that has a row.
    Found,
}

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
        // @param byte: a byte.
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

    /// Whether the run that [`Self::run`] gives holds no other byte.
    fn is_run(self) -> bool {
        !matches!(self, Self::Ranges(_, 2..))
    }

    /// A run that holds all of the bytes, once some bits are set in them: these bits, the first byte of it, and how many follow that.
    fn run(self) -> (u8, u8, u8) {
        match self {
            Self::Byte(byte) => (0, byte, 0),
            Self::Not(byte) => (0, byte.wrapping_add(1), u8::MAX - 1),
            Self::Letter(small) => (0x20, small, 0),
            Self::Ranges(ranges, number) => {
                let ((first, _), (last, more)) = (ranges[0], ranges[number - 1]);
                (0, first, last + more - first)
            }
        }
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

/// Tells the lines that hold a match.
#[derive(Default)]
struct Lines {
    /// Whether the line that the last block ended in holds one so far.
    is_held: bool,
}

impl Lines {
    /// Takes the next block. Where no line ends, the bits of `!ends` are one run of ones for each line: a match added anywhere in a run carries over into the bit behind it, that of the line's end, and any more matches in the line stay in the run. @param found: where matches start. @param ends: where lines end. @returns where those end that hold one.
    #[inline]
    fn take(&mut self, found: u64, ends: u64) -> u64 {
        let (sum, is_over) = (!ends).overflowing_add(found);
        let (sum, is_over_too) = sum.overflowing_add(u64::from(self.is_held));
        self.is_held = is_over || is_over_too;
        sum & ends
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
        compiling(hir, || {
            let rows = Way::rows(hir, false);
            if rows.is_some() {
                return Some(Self { any: rows, in_ascii: None });
            }
            let any = Some(if is_automaton { Way::automaton(hir)? } else { return None });
            Some(Self { any, in_ascii: Way::rows(hir, true) })
        })
    }

    /// For a pattern that says what is matched in a text that is all ASCII only. @param hir: as for [`Self::new`].
    pub(crate) fn in_ascii(hir: &Hir) -> Option<Self> {
        let way = compiling(hir, || Way::rows(hir, true).or_else(|| Way::automaton(hir)));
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
    compiling(hir, || line_by_line(hir))
}

/// [`of_lines`] with room enough on the stack. @param hir: the pattern, or a part of it.
fn line_by_line(hir: &Hir) -> Option<Hir> {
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
        HirKind::Repetition(it) => Hir::repetition(it.with(line_by_line(&it.sub)?)),
        HirKind::Capture(it) => line_by_line(&it.sub)?,
        HirKind::Concat(parts) => Hir::concat(parts.iter().map(line_by_line).collect::<Option<_>>()?),
        HirKind::Alternation(parts) => Hir::alternation(parts.iter().map(line_by_line).collect::<Option<_>>()?),
    })
}

impl Way {
    /// @param hir: the pattern. @param in_ascii: whether only what it matches in a text that is all ASCII counts. @returns nothing if it is not a few rows of bytes.
    fn rows(hir: &Hir, in_ascii: bool) -> Option<Self> {
        let rows = rows_of(hir, in_ascii)?;
        if rows.iter().any(Vec::is_empty) { Some(Self::All) } else { Row::all(&rows, in_ascii).map(Self::Rows) }
    }

    /// Whether there is a match in a text or none, wherever its lines end, and whatever stands where a byte is 0.
    pub(crate) fn ignores_lines(&self) -> bool {
        // @param place: a place of a row.
        let is_apart = |place: &Place| !place.set.has(b'\n') && !place.set.has(0);
        matches!(self, Self::Rows(rows) if rows.iter().all(|row| !row.at_start && row.places.iter().all(is_apart)))
    }

    /// How many lines have a match. @param text: whole lines; the last need not have an end.
    pub(crate) fn count(&self, text: &[u8]) -> u64 {
        match self {
            Self::All => lines_in(text),
            Self::Rows(rows) => count_in(rows, text),
            Self::Automaton(..) => {
                let mut count = 0;
                self.each::<false>(text, &mut |_, _| count += 1);
                count
            }
        }
    }

    /// The lines without a match, those that follow each other at once. @param text: whole lines; the last need not have an end. @param take: gets where the first of some lines starts, and where the last ends.
    pub(crate) fn others(&self, text: &[u8], take: &mut dyn FnMut(usize, usize)) {
        match self {
            Self::All => {}
            Self::Rows(rows) => others_in(rows, text, take),
            Self::Automaton(..) => {
                let mut from = 0;
                self.each::<false>(text, &mut |place, _| {
                    let start = memchr::memrchr(b'\n', &text[from..place]).map_or(from, |end| from + end + 1);
                    if from < start {
                        take(from, start);
                    }
                    from = memchr::memchr(b'\n', &text[place..]).map_or(text.len(), |end| place + end + 1);
                });
                if from < text.len() {
                    take(from, text.len());
                }
            }
        }
    }

    /// Finds the lines that have a match. @param text: whole lines; the last need not have an end. @param take: gets a place in each, or where it ends, and how many lines are before it. @returns how many lines end in the text; no number is right unless `COUNTS` is set.
    fn each<const COUNTS: bool>(&self, text: &[u8], take: &mut dyn FnMut(usize, u64)) -> u64 {
        let is_open = text.last().is_some_and(|last| *last != b'\n');
        // @param place: a place.
        let is_in = |place: usize| place < text.len() || is_open && place == text.len();
        // @param text: some of the text.
        let ends = |text: &[u8]| if COUNTS { memchr::memchr_iter(b'\n', text).count() as u64 } else { 0 };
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
            Self::Rows(rows) => places_in::<COUNTS>(rows, text, &mut |place, number| {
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

/// About how much text is looked through at first, how much more each time after that, and how much at most: who wants one line only is soon done.
const PIECES: (usize, usize, usize) = (2 << 10, 4, 64 << 10);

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
    /// How much was looked through last.
    piece: usize,
    /// Nobody asks for numbers of lines.
    is_uncounted: bool,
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
    /// For who does not ask for the numbers of the lines, which are then not right.
    pub(crate) fn uncounted() -> Self {
        Self { is_uncounted: true, ..Self::default() }
    }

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
            self.piece = (self.piece * PIECES.1).clamp(PIECES.0, PIECES.2);
            let more = piece.get(self.piece..).and_then(|rest| memchr::memchr(b'\n', rest));
            let piece = more.map_or(piece, |more| &piece[..self.piece + more + 1]);
            self.places.clear();
            self.next = 0;
            let (base, before) = (self.to, self.number);
            // @param place: where a row starts. @param number: how many lines end before it.
            let mut take = |place: usize, number: u64| self.places.push((base + place, before + number));
            self.number += if self.is_uncounted { way.each::<false>(piece, &mut take) } else { way.each::<true>(piece, &mut take) };
            self.to += piece.len();
        }
    }

    /// Goes over lines, up to the next that has a match. @param way: finds that; nothing where no line has one. @param text: as for [`Self::next`], but each line has its end. @param from: as there. @param number: as there. @param most: how many it may go over.
    pub(crate) fn pass(&mut self, way: Option<&Way>, text: &[u8], from: usize, number: u64, most: u64) -> Passed {
        // @param to: up to where. @param most: so many lines at the most.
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

/// Finds one of some bytes, or a few bytes in a row, in texts.
pub(crate) struct Finder([Row; 1]);

impl Finder {
    /// @param text: what to find. @returns nothing for an empty text, a long one, or one with a line's end.
    pub(crate) fn of(text: &[u8]) -> Option<Self> {
        let is_row = !text.is_empty() && text.len() <= MOST.0 && !text.contains(&b'\n');
        let parts: Vec<Part> = text.iter().map(|byte| Part::One(Set::of(*byte))).collect();
        if is_row { Row::new(&parts, false).map(|row| Self([row])) } else { None }
    }

    /// Where the first of them starts in each line that has one. @param text: whole lines. @param take: gets the places.
    pub(crate) fn first_in_lines(&self, text: &[u8], take: &mut dyn FnMut(usize)) {
        places_in::<false>(&self.0, text, &mut |place, _| {
            if place < text.len() {
                take(place);
            }
        });
    }

    /// @param ranges: the first and the last of the bytes that are one behind the other. @returns nothing if they are too many ranges.
    pub(crate) fn new(ranges: &[(u8, u8)]) -> Option<Self> {
        let mut set = Set::default();
        for (first, last) in ranges {
            set.add(*first, *last);
        }
        Row::new(&[Part::One(set)], false).map(|row| Self([row]))
    }

    /// Where one of them starts, each time. @param text: the text. @param take: gets the places.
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

/// Two letters in a row that some words begin with, to find these in a text; and where a secret may begin, if it `IS_STRICT`: then no letter or digit stands before the two, and `//`, `--`, `<` and a `:` or `=` behind what may end a key are looked for as well.
/// Each byte is looked up by its lower and its upper four bits; the kinds that both know are those that it is of.
pub(crate) struct Pairs<const IS_STRICT: bool> {
    letters: [[u8; 16]; 2],
    signs: [[u8; 16]; 2],
}

impl Pairs<true> {
    /// What the first letter may be, for `@` to `O` and `P` to DEL each a bit, as all kinds of letters.
    const FIRST: u8 = 0b11;
    /// What the second may be.
    const SECOND: u8 = 0b1100;
    /// Digits and letters.
    const WORD: u8 = 0b111_0000;
    /// `-` and `/`.
    const TWICE: u8 = 0b1000_0000;
    /// What a key may end with, or stands behind it.
    const KEY: u8 = 0b1111;
    /// `:` and `=`, and what is between them.
    const SIGN: u8 = 0b1_0000;
    /// `<`.
    const OPEN: u8 = 0b10_0000;
}

impl<const IS_STRICT: bool> Pairs<IS_STRICT> {
    /// @param first: the first letters, small ones, which stand for both cases. @param second: the second ones. @param keys: what stands before a `:` or `=`.
    pub(crate) const fn new(first: &[u8], second: &[u8], keys: &[u8]) -> Self {
        let letters = Self::with([[0; 16]; 2], first, [0, 0, 0b1, 0b10]);
        let letters = Self::with(letters, second, [0, 0, 0b100, 0b1000]);
        let letters = Self::with(letters, b"0123456789abcdefghijklmnopqrstuvwxyz", [0, 0b1_0000, 0b10_0000, 0b100_0000]);
        let letters = Self::with(letters, b"-/", [0b1000_0000, 0, 0, 0]);
        let signs = Self::with([[0; 16]; 2], keys, [0b100, 0, 0b1, 0b10]);
        let signs = Self::with(signs, b":;<=", [0, 0b1_0000, 0, 0]);
        let mut signs = Self::with(signs, b"<", [0, 0b10_0000, 0, 0]);
        signs[0][9] |= 0b1000;
        signs[1][0] |= 0b1000;
        Self { letters, signs }
    }

    /// Two tables with some more bytes. @param tables: they. @param bytes: the bytes. @param kinds: the bit for those from a space on, from `0`, from `@` and from `P`, the last two for small letters as well.
    const fn with(mut tables: [[u8; 16]; 2], bytes: &[u8], kinds: [u8; 4]) -> [[u8; 16]; 2] {
        let mut n = 0;
        while n < bytes.len() {
            let row = (bytes[n] >> 4) as usize;
            let kind = match row {
                2 | 3 => kinds[row - 2],
                4..8 => kinds[2 + row % 2],
                _ => 0,
            };
            tables[0][(bytes[n] & 15) as usize] |= kind;
            tables[1][row] |= kind;
            if row >= 4 {
                tables[1][row ^ 2] |= kind;
            }
            n += 1;
        }
        tables
    }

    /// Whether a byte is of one of some kinds. @param table: whether they are signs. @param byte: the byte. @param kinds: the kinds.
    #[inline]
    fn is(&self, table: usize, byte: u8, kinds: u8) -> bool {
        let [low, high] = if table == 0 { &self.letters } else { &self.signs };
        low[usize::from(byte & 15)] & high[usize::from(byte >> 4)] & kinds != 0
    }

    /// The next place where they stand and that is asked for. @param text: the text. @param at: where to look first; if it is strict not at its start, for the byte before is looked at. @param until: where to stop. @param is_one: whether a place is asked for. @returns the place; or how far there is none, for the last bytes of a text are left.
    pub(crate) fn next(&self, text: &[u8], at: usize, until: usize, is_one: impl FnMut(usize) -> bool) -> Result<usize, usize> {
        #[cfg(target_arch = "x86_64")]
        if has_avx2() {
            // SAFETY: the processor has these instructions.
            return unsafe { avx2::next_pair(self, text, at, until, is_one) };
        }
        // SAFETY: every processor of this kind has these instructions.
        #[cfg(target_arch = "x86_64")]
        return unsafe { sse2::next_pair(self, text, at, until, is_one) };
        // SAFETY: every processor of this kind has these instructions.
        #[cfg(target_arch = "aarch64")]
        return unsafe { neon::next_pair(self, text, at, until, is_one) };
    }
}

/// Where so many lines end, or those that there are. @param text: whole lines. @param most: how many. @returns the place behind the last of them, and how many.
pub(crate) fn lines_until(text: &[u8], most: u64) -> (usize, u64) {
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
fn places_in<const COUNTS: bool>(rows: &[Row], text: &[u8], take: &mut dyn FnMut(usize, u64)) -> u64 {
    #[cfg(target_arch = "x86_64")]
    if has_avx2() {
        // SAFETY: the processor has these instructions.
        return unsafe { avx2::places::<COUNTS>(rows, text, take) };
    }
    // SAFETY: every processor of this kind has these instructions.
    #[cfg(target_arch = "x86_64")]
    return unsafe { sse2::places::<COUNTS>(rows, text, take) };
    // SAFETY: every processor of this kind has these instructions.
    #[cfg(target_arch = "aarch64")]
    return unsafe { neon::places::<COUNTS>(rows, text, take) };
}

/// The lines that hold none of some rows, those that follow each other at once. @param rows: them. @param text: whole lines; the last need not have an end. @param take: gets where the first of some lines starts, and where the last ends.
fn others_in(rows: &[Row], text: &[u8], take: &mut dyn FnMut(usize, usize)) {
    #[cfg(target_arch = "x86_64")]
    if has_avx2() {
        // SAFETY: the processor has these instructions.
        return unsafe { avx2::others(rows, text, take) };
    }
    // SAFETY: every processor of this kind has these instructions.
    #[cfg(target_arch = "x86_64")]
    return unsafe { sse2::others(rows, text, take) };
    // SAFETY: every processor of this kind has these instructions.
    #[cfg(target_arch = "aarch64")]
    return unsafe { neon::others(rows, text, take) };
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

/// Runs an automaton until it matches; says where that ends. It says so one byte late. @param dfa: it. @param start: its state at a line's start. @param text: whole lines. @param from: where a line starts.
fn run(dfa: &dense::DFA<Vec<u32>>, start: StateID, text: &[u8], from: usize) -> Option<usize> {
    let (mut state, mut at) = (start, from);
    loop {
        if dfa.is_special_state(state) {
            if dfa.is_match_state(state) {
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

    /// Texts of all lengths around a block's, with matches at all places, and long ones where they are close to each other, far from each other, and close again.
    fn texts() -> Vec<Vec<u8>> {
        let mut texts = vec![b"".to_vec(), b"\n".to_vec(), b"\n\n\n".to_vec()];
        let words = ["", "a", "ab", "abc", "xabcx", "ABC", "7", "a7", "7b8", "-", "abcabc", "\u{e9}7", "a b"];
        let mut state = 1usize;
        for size in (0..140).chain([191, 192, 193, 255, 256, 257, 400, 1000, 2047, 2300, 9000]) {
            for _ in 0..3 {
                let mut text = String::new();
                while text.len() < size {
                    if (4000..4100).contains(&text.len()) {
                        text += &"none here\n".repeat(300);
                    }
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

    /// Processors of this kind that compare fewer bytes at once find the same. @param rows: what to look for. @param text: the text.
    #[cfg(target_arch = "x86_64")]
    fn older_ones_agree(rows: &[Row], text: &[u8]) {
        let (mut hits, mut others) = ([vec![], vec![]], [vec![], vec![]]);
        let counts = [places_in::<true>(rows, text, &mut |at, number| hits[0].push((at, number))), count_in(rows, text)];
        others_in(rows, text, &mut |from, to| others[0].push((from, to)));
        // SAFETY: every processor of this kind has these instructions.
        let older = unsafe {
            sse2::others(rows, text, &mut |from, to| others[1].push((from, to)));
            [sse2::places::<true>(rows, text, &mut |at, number| hits[1].push((at, number))), sse2::count(rows, text)]
        };
        assert!(counts == older && hits[0] == hits[1] && others[0] == others[1], "{:?}", String::from_utf8_lossy(text));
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
                #[cfg(target_arch = "x86_64")]
                if let Way::Rows(rows) = way {
                    older_ones_agree(rows, &text);
                }
                let ended: Vec<&[u8]> = text.split_inclusive(|byte| *byte == b'\n').collect();
                let others: Vec<u8> =
                    (0..lines.len()).filter(|line| !matched.contains(line)).flat_map(|line| ended[line]).copied().collect();
                let (mut gone, mut last) = (vec![], None);
                way.others(&text, &mut |start, end| {
                    assert!(start < end && last.is_none_or(|last| last < start), "{pattern}: {shown:?}");
                    gone.extend_from_slice(&text[start..end]);
                    last = Some(end);
                });
                assert_eq!(gone, others, "{pattern}: {shown:?}");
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
                // @param lines: some lines.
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
            // @param at: a place.
            let is_one = |at: &usize| matches!(text[*at], b'a' | b'b' | b'7' | 128..);
            assert_eq!(found, (0..text.len()).filter(is_one).collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_few_bytes_are_found_each_time_or_once_a_line() {
        for wanted in ["7", "ab", "abc", "bcab", "\u{e9}7", "cabcab"] {
            let finder = Finder::of(wanted.as_bytes()).unwrap();
            for text in texts() {
                let all: Vec<usize> = (0..text.len()).filter(|at| text[*at..].starts_with(wanted.as_bytes())).collect();
                let mut found = vec![];
                finder.each(&text, &mut |at| found.push(at));
                assert_eq!(found, all, "{wanted}");
                // @param at: a place.
                let line = |at: &usize| text[..*at].iter().filter(|byte| **byte == b'\n').count();
                let mut first = all;
                first.dedup_by_key(|at| line(at));
                found.clear();
                finder.first_in_lines(&text, &mut |at| found.push(at));
                assert_eq!(found, first, "{wanted}");
            }
        }
        for not in ["", "a\nb", "0123456789012345678901234567890123"] {
            assert!(Finder::of(not.as_bytes()).is_none());
        }
    }

    #[test]
    fn what_is_no_row_is_left_to_others() {
        for pattern in ["a*", "a+", "a.*b", r"\ba", "\u{e9}|[\u{e8}-\u{ea}]", "a|b|cd|ef|gh|ij|kl", "^$", "a^", "$a", "[ab]{40}"] {
            assert!(LineSearch::new(&hir(pattern), false).is_none(), "{pattern}");
        }
    }
}
