//! Which symbols a text is best written with: the first good one, or the cheapest way through what comes, as liblzma chooses them.

use super::coder::{BYTE, Coder, REPS, SHORTEST, State, Symbol, again};
use super::finder::{LONGEST, Looks, Place, in_common, is_much_farther};

/// How many places are looked at at once for the cheapest way.
pub(super) const STEPS: usize = 4096;

/// A price that every way is cheaper than.
const DEAR: u32 = 1 << 30;

/// The cheapest way to a place that is known.
#[derive(Clone, Copy, Default)]
pub(super) struct Step {
    state: State,
    /// Whether a byte by itself comes before the last symbol, and whether another symbol does before that.
    after_byte: bool,
    after_other: bool,
    /// Where that other one starts, and what it is.
    other: (u32, u32),
    price: u32,
    /// Where the last symbol starts, and what it is; once the way is chosen, where the next one ends, and what that is.
    from: u32,
    back: u32,
    reps: [u32; REPS],
}

impl Step {
    /// Whether the last symbol is one byte, the same as the last distance back.
    const fn is_one_again(&self) -> bool {
        self.back == 0
    }

    /// Takes a way if it is cheaper. @param price: what it costs. @param from: where its last symbol starts. @param back: what that is.
    #[inline]
    fn take(&mut self, price: u32, from: usize, back: u32) {
        if price < self.price {
            (self.price, self.from, self.back, self.after_byte) = (price, from as u32, back, false);
        }
    }

    /// Takes a way that ends with a byte by itself and a match with the last distance, if it is cheaper. @param price: what it costs. @param from: where the match starts. @param other: the symbol before the byte: where it starts, and what it is.
    #[inline]
    fn take_after_byte(&mut self, price: u32, from: usize, other: Option<(usize, u32)>) {
        if price < self.price {
            (self.price, self.from, self.back, self.after_byte, self.after_other) = (price, from as u32, 0, true, other.is_some());
            if let Some((start, back)) = other {
                self.other = (start as u32, back);
            }
        }
    }
}

/// A place on the way, and how to go on from there.
struct Here {
    /// How many places that is from the first, and where it is in the text.
    step: usize,
    at: usize,
    state: State,
    /// What a match costs up to its name.
    far: u32,
    /// How much of the text there is, and how long a match may be.
    left: usize,
    most: usize,
}

/// A byte by itself.
const ALONE: Symbol = Symbol { back: BYTE, len: 1 };

/// The places that were looked at and whose symbols are not written yet.
#[derive(Default)]
pub(super) struct Seen {
    /// How many there are.
    pub(super) ahead: usize,
    /// What the last of them has.
    last: Place,
}

impl Seen {
    /// Looks at the next place. @param places: tells of it.
    #[inline]
    fn look(&mut self, places: &mut impl Looks) -> Place {
        self.last = places.look();
        self.ahead += 1;
        self.last
    }

    /// Takes a symbol, and passes over what else it holds. @param places: the text. @param back: what it is. @param len: how long. @param seen: how many of its places were looked at.
    fn at_once(&mut self, places: &mut impl Looks, back: u32, len: usize, seen: usize) -> Symbol {
        places.skip(len - seen);
        self.ahead += len - seen;
        Symbol { back, len }
    }

    /// The symbol to write where speed counts more than size. The next place may have a better one. @param places: the text. @param nice: a match so long is taken at once. @param reps: the last distances.
    pub(super) fn first_good(&mut self, places: &mut impl Looks, nice: usize, reps: [u32; REPS]) -> Symbol {
        let here = if self.ahead == 0 { self.look(places) } else { self.last };
        let at = places.next() - self.ahead;
        let left = (places.end() - at).min(LONGEST);
        if left < SHORTEST {
            return ALONE;
        }
        let (mut rep, mut rep_len) = (0, 0);
        for (number, back) in reps.into_iter().enumerate() {
            let (text, other) = (places.text(), at - back as usize - 1);
            if text[at..at + 2] != text[other..other + 2] {
                continue;
            }
            let len = in_common(text, at, other, 2, left);
            if len >= nice {
                return self.at_once(places, number as u32, len, 1);
            }
            if len > rep_len {
                (rep, rep_len) = (number as u32, len);
            }
        }
        if here.longest >= nice {
            return self.at_once(places, here.back + REPS as u32, here.longest, 1);
        }
        let Place { len, near: back, .. } = here;
        if rep_len >= 2 && (rep_len + 1 >= len || rep_len + 2 >= len && back > 1 << 9 || rep_len + 3 >= len && back > 1 << 15) {
            return self.at_once(places, rep, rep_len, 1);
        }
        if len < 2 || left <= 2 {
            return ALONE;
        }
        let Place { longest, back: next, .. } = self.look(places);
        if longest >= 2
            && (longest >= len && next < back
                || longest == len + 1 && !is_much_farther(back, next)
                || longest > len + 1
                || longest + 1 >= len && len >= 3 && is_much_farther(next, back))
        {
            return ALONE;
        }
        let (text, next, most) = (places.text(), at + 1, 2.max(len - 1));
        if reps.into_iter().any(|rep| text[next..next + most] == text[next - rep as usize - 1..][..most]) {
            return ALONE;
        }
        self.at_once(places, back + REPS as u32, len, 2)
    }
}

impl Coder<'_> {
    /// Looks at the next place.
    #[inline]
    fn look(&mut self) {
        self.longest = self.places.matches();
        self.seen.ahead += 1;
    }

    /// Takes a symbol, and passes over what else it holds. @param back: what it is. @param len: how long. @param seen: how many of its places were looked at.
    fn at_once(&mut self, back: u32, len: usize, seen: usize) -> Symbol {
        self.seen.at_once(&mut self.places, back, len, seen)
    }

    /// The symbol to write for the smallest size.
    pub(super) fn cheapest(&mut self) -> Symbol {
        let (now, last) = self.chosen;
        if now != last {
            let step = self.steps[now];
            self.chosen.0 = step.from as usize;
            return Symbol { back: step.back, len: step.from as usize - now };
        }
        if self.seen.ahead == 0 {
            self.see_to_prices();
        }
        let first = self.at();
        let mut end = match self.first_step() {
            Ok(end) => end,
            Err(symbol) => return symbol,
        };
        let mut step = 1;
        while step < end {
            self.look();
            if self.longest >= self.level.nice {
                break;
            }
            end = self.step(step, first + step, end);
            step += 1;
        }
        self.choose(step)
    }

    /// Turns the cheapest way to a place round, so that it can be gone. @param step: the place. @returns its first symbol.
    fn choose(&mut self, mut step: usize) -> Symbol {
        let steps = &mut self.steps;
        self.chosen.1 = step;
        let (mut from, mut back) = (steps[step].from as usize, steps[step].back);
        while step != 0 {
            let last = steps[step];
            if last.after_byte {
                steps[from].back = BYTE;
                steps[from].after_byte = false;
                steps[from].from = from as u32 - 1;
                if last.after_other {
                    steps[from - 1].after_byte = false;
                    (steps[from - 1].from, steps[from - 1].back) = last.other;
                }
            }
            let start = &mut steps[from];
            let next = (start.from as usize, start.back);
            (start.from, start.back) = (step as u32, back);
            step = from;
            (from, back) = next;
        }
        let first = steps[0];
        self.chosen.0 = first.from as usize;
        Symbol { back: first.back, len: first.from as usize }
    }

    /// Finds the ways from the first place. @returns how far they go, or the symbol if there is no choice.
    fn first_step(&mut self) -> Result<usize, Symbol> {
        if self.seen.ahead == 0 {
            self.look();
        }
        let (text, nice) = (self.places.text, self.level.nice);
        let at = self.at();
        let left = (self.places.end + 1 - self.places.next).min(LONGEST);
        if left < SHORTEST {
            return Err(ALONE);
        }
        let mut lens = [0; REPS];
        let mut best = 0;
        for (number, back) in self.reps.into_iter().enumerate() {
            let other = at - back as usize - 1;
            if text[at..at + 2] == text[other..other + 2] {
                lens[number] = in_common(text, at, other, 2, left);
                if lens[number] > lens[best] {
                    best = number;
                }
            }
        }
        if lens[best] >= nice {
            return Err(self.at_once(best as u32, lens[best], 1));
        }
        let longest = self.longest;
        if longest >= nice {
            return Err(self.at_once(self.places.found.all[self.places.found.count - 1].back + REPS as u32, longest, 1));
        }
        let is_same = text[at] == text[at - self.reps[0] as usize - 1];
        if longest < 2 && !is_same && lens[best] < 2 {
            return Err(ALONE);
        }
        let state = self.state;
        self.steps[0].state = state;
        self.steps[0].reps = self.reps;
        let alone = self.match_price(state, at, false) + self.byte_price(at, state, self.reps[0]);
        (self.steps[1].price, self.steps[1].back, self.steps[1].after_byte) = (alone, BYTE, false);
        let match_price = self.match_price(state, at, true);
        let rep_price = match_price + self.rep_price(state, true);
        if is_same {
            let price = rep_price + self.one_again_price(state, at);
            if price < self.steps[1].price {
                (self.steps[1].price, self.steps[1].back) = (price, 0);
            }
        }
        let end = longest.max(lens[best]);
        if end < 2 {
            return Err(Symbol { back: self.steps[1].back, len: 1 });
        }
        self.steps[1].from = 0;
        for step in &mut self.steps[2..=end] {
            step.price = DEAR;
        }
        for (rep, most) in lens.into_iter().enumerate().filter(|(_, len)| *len >= 2) {
            let price = rep_price + self.which_price(rep, state, at);
            for len in (2..=most).rev() {
                let price = price + self.rep_len_price(len, at);
                self.steps[len].take(price, 0, rep as u32);
            }
        }
        let price = match_price + self.rep_price(state, false);
        let start = if lens[0] > 2 { lens[0] + 1 } else { 2 };
        self.matches(0, at, price, start, longest);
        Ok(end)
    }

    /// Takes the matches with other distances that are cheaper. @param step: where they start. @param at: where that is in the text. @param price: what they cost up to the distance. @param start: the first length that is looked at. @param longest: the last.
    fn matches(&mut self, step: usize, at: usize, price: u32, start: usize, longest: usize) {
        let mut number = 0;
        for len in start..=longest {
            while len > self.places.found.all[number].len as usize {
                number += 1;
            }
            let back = self.places.found.all[number].back;
            let price = price + self.far_price(back, len, at);
            self.steps[step + len].take(price, step, back + REPS as u32);
        }
    }

    /// The state and the last distances after the cheapest way to a place. @param step: the place.
    #[inline]
    fn after(&self, step: usize) -> (State, [u32; REPS]) {
        let here = &self.steps[step];
        let mut from = here.from as usize;
        let mut state = if here.after_byte {
            from -= 1;
            let before = if here.after_other {
                let state = self.steps[here.other.0 as usize].state;
                if (here.other.1 as usize) < REPS { state.again() } else { state.matched() }
            } else {
                self.steps[from].state
            };
            before.byte()
        } else {
            self.steps[from].state
        };
        if from == step - 1 {
            state = if here.is_one_again() { state.one_again() } else { state.byte() };
            return (state, self.steps[from].reps);
        }
        let back = if here.after_byte && here.after_other {
            from = here.other.0 as usize;
            state = state.again();
            here.other.1
        } else {
            state = if (here.back as usize) < REPS { state.again() } else { state.matched() };
            here.back
        };
        let reps = self.steps[from].reps;
        let reps = if (back as usize) < REPS { again(reps, back as usize) } else { [back - REPS as u32, reps[0], reps[1], reps[2]] };
        (state, reps)
    }

    /// Makes ways as dear as can be up to a place. @param end: how far there are some. @param to: the place. @returns how far there are some now.
    #[inline]
    fn reach(&mut self, end: usize, to: usize) -> usize {
        if end >= to {
            return end;
        }
        for step in &mut self.steps[end + 1..=to] {
            step.price = DEAR;
        }
        to
    }

    /// Finds the ways on from a place. @param step: how many places that is from the first. @param at: where it is in the text. @param end: how far there are ways. @returns how far there are some now.
    fn step(&mut self, step: usize, at: usize, mut end: usize) -> usize {
        let (state, reps) = self.after(step);
        let text = self.places.text;
        let nice = self.level.nice;
        self.steps[step].state = state;
        self.steps[step].reps = reps;
        let so_far = self.steps[step].price;
        let is_same = text[at] == text[at - reps[0] as usize - 1];
        let alone = so_far + self.match_price(state, at, false) + self.byte_price(at, state, reps[0]);
        let mut is_next = false;
        if alone < self.steps[step + 1].price {
            self.steps[step + 1].take(alone, step, BYTE);
            is_next = true;
        }
        let match_price = so_far + self.match_price(state, at, true);
        let rep_price = match_price + self.rep_price(state, true);
        let next = &self.steps[step + 1];
        if is_same && !((next.from as usize) < step && next.back == 0) {
            let price = rep_price + self.one_again_price(state, at);
            let next = &mut self.steps[step + 1];
            if price <= next.price {
                (next.price, next.from, next.back, next.after_byte) = (price, step as u32, 0, false);
                is_next = true;
            }
        }
        let left = (self.places.end - at).min(STEPS - 1 - step);
        if left < 2 {
            return end;
        }
        let here = Here { step, at, state, far: match_price, left, most: left.min(nice) };
        if !is_next && !is_same {
            let len = in_common(text, at, at - reps[0] as usize - 1, 1, left.min(nice + 1)) - 1;
            if len >= 2 {
                end = self.after_byte(&here, 0, alone, state.byte(), len, None, end);
            }
        }
        let mut start = 2;
        for (rep, back) in reps.into_iter().enumerate() {
            let other = at - back as usize - 1;
            if text[at..at + 2] != text[other..other + 2] {
                continue;
            }
            let len = in_common(text, at, other, 2, here.most);
            end = self.reach(end, step + len);
            let price = rep_price + self.which_price(rep, state, at);
            for len in (2..=len).rev() {
                let price = price + self.rep_len_price(len, at);
                self.steps[step + len].take(price, step, rep as u32);
            }
            if rep == 0 {
                start = len + 1;
            }
            let price = price + self.rep_len_price(len, at);
            end = self.and_more(&here, (rep as u32, other), len, price, state.again(), end);
        }
        self.far_ways(&here, start, end)
    }

    /// Finds the ways on with matches of other distances. @param here: the place. @param start: the first length that is of use. @param end: how far there are ways. @returns how far there are some now.
    #[inline]
    fn far_ways(&mut self, here: &Here, start: usize, mut end: usize) -> usize {
        let longest = self.longest.min(here.most);
        if longest < start {
            return end;
        }
        let price = here.far + self.rep_price(here.state, false);
        end = self.reach(end, here.step + longest);
        let mut number = 0;
        while start > self.places.found.all[number].len as usize {
            number += 1;
        }
        let mut len = start;
        while len <= longest {
            let found = self.places.found.all[number];
            let (mut last, most) = (0, longest.min(found.len as usize));
            while len <= most {
                last = price + self.far_price(found.back, len, here.at);
                self.steps[here.step + len].take(last, here.step, found.back + REPS as u32);
                len += 1;
            }
            let other = here.at - found.back as usize - 1;
            end = self.and_more(here, (found.back + REPS as u32, other), len - 1, last, here.state.matched(), end);
            number += 1;
        }
        end
    }

    /// Finds the way on with a match, a byte by itself, and a match with the same distance. @param here: the place. @param matched: what the match is, and where its bytes stood before. @param len: how long it is. @param price: what it costs up to its end. @param state: what is behind it. @param end: how far there are ways. @returns how far there are some now.
    #[inline]
    fn and_more(&mut self, here: &Here, matched: (u32, usize), len: usize, price: u32, state: State, end: usize) -> usize {
        let text = self.places.text;
        let (at, (back, other)) = (here.at, matched);
        let most = here.left.min(len + 1 + self.level.nice);
        if len + 1 >= most {
            return end;
        }
        let more = in_common(text, at, other, len + 1, most) - (len + 1);
        if more < 2 {
            return end;
        }
        let behind = at + len;
        let price = price + self.match_price(state, behind, false) + self.other_byte_price(behind, text[other + len]);
        self.after_byte(here, len, price, state.byte(), more, Some((here.step, back)), end)
    }

    /// Takes the way with a match of the last distance behind a byte by itself. @param here: where the way goes on from. @param before: how much is before the byte. @param price: what it costs up to the byte's end. @param state: what is behind that. @param len: how long the match is. @param other: the symbol before the byte, if there is one. @param end: how far there are ways. @returns how far there are some now.
    #[inline]
    #[expect(clippy::too_many_arguments, reason = "all of them say which way it is")]
    fn after_byte(
        &mut self,
        here: &Here,
        before: usize,
        price: u32,
        state: State,
        len: usize,
        other: Option<(usize, u32)>,
        end: usize,
    ) -> usize {
        let (from, at) = (here.step + before + 1, here.at + before + 1);
        let end = self.reach(end, from + len);
        let price = price
            + self.match_price(state, at, true)
            + self.rep_price(state, true)
            + self.which_price(0, state, at)
            + self.rep_len_price(len, at);
        self.steps[from + len].take_after_byte(price, from, other);
        end
    }
}
