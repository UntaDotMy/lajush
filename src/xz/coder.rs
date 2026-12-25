//! The symbols of LZMA, as liblzma writes them: each bit takes the room that its likeliness asks for, which is learnt on the way.

use super::finder::{Looks as _, Places};
use super::optimum::Seen;
use super::optimum::Step;
use super::quick::Plan;
use super::{CHUNK, Level};

/// How likely a zero is, of [`WHOLE`].
type Chance = u16;

/// The bits of a chance, a certain one, and how fast they are learnt.
const CHANCE_BITS: u32 = 11;
const WHOLE: Chance = 1 << CHANCE_BITS;
const LEARNT: u32 = 5;

/// The last distances, which can be named in few bits.
pub(super) const REPS: usize = 4;

/// The shortest match.
pub(super) const SHORTEST: usize = 2;

/// The states of the places in a text that are told apart, less one.
const PLACES: usize = 3;

/// The slots whose distances are written whole with learnt bits, and how many distances these are.
const SLOTS: (usize, usize) = (4, 14);
const NEAR: usize = 128;

/// The last bits of a far distance, which are learnt.
const LAST: usize = 16;

/// How much a price of a bit is, for one bit.
const PRICE_BITS: u32 = 4;

/// What a bit costs. @param: its chance, less the last four bits.
static PRICES: [u8; 128] = {
    let mut prices = [0; 128];
    let mut at = 0;
    while at < 128 {
        let (mut chance, mut bits, mut turn) = ((at as u32) << 4 | 8, 0, 0);
        while turn < PRICE_BITS {
            chance *= chance;
            bits <<= 1;
            while chance >= 1 << 16 {
                chance >>= 1;
                bits += 1;
            }
            turn += 1;
        }
        prices[at] = ((CHANCE_BITS << PRICE_BITS) - 15 - bits) as u8;
        at += 1;
    }
    prices
};

/// What it costs to write a bit. @param chance: that it is a zero. @param bit: it.
#[inline]
pub(super) fn price(chance: Chance, bit: usize) -> u32 {
    let of = usize::from(chance) ^ (0_usize.wrapping_sub(bit) & usize::from(WHOLE - 1));
    PRICES[of >> 4 & 127].into()
}

/// What a number costs. @param tree: the chances of its bits, the highest first. @param bits: how many it has. @param number: it.
#[inline]
fn tree_price(tree: &[Chance], bits: u32, number: usize) -> u32 {
    let (mut at, mut sum) = (number | 1 << bits, 0);
    while at != 1 {
        let bit = at & 1;
        at >>= 1;
        sum += price(tree[at], bit);
    }
    sum
}

/// As [`tree_price`], with the lowest bit first. @param tree: the chances. @param bits: how many bits. @param number: it.
fn turned_price(tree: &[Chance], bits: u32, mut number: usize) -> u32 {
    let (mut at, mut sum) = (1, 0);
    for _ in 0..bits {
        let bit = number & 1;
        number >>= 1;
        sum += price(tree[at], bit);
        at = at << 1 | bit;
    }
    sum
}

/// Writes bits into a range that gets smaller with each.
struct Range {
    out: Vec<u8>,
    low: u64,
    range: u32,
    kept: u8,
    waiting: usize,
}

impl Range {
    /// Starts anew behind what is written.
    const fn start(&mut self) {
        (self.low, self.range, self.kept, self.waiting) = (0, u32::MAX, 0, 1);
    }

    /// Writes the highest byte, once no carry can change it.
    fn shift(&mut self) {
        if (self.low as u32) < 0xFF00_0000 || self.low >> 32 != 0 {
            let carry = (self.low >> 32) as u8;
            self.out.push(self.kept.wrapping_add(carry));
            for _ in 1..self.waiting {
                self.out.push(0xFF_u8.wrapping_add(carry));
            }
            self.waiting = 0;
            self.kept = (self.low >> 24) as u8;
        }
        self.waiting += 1;
        self.low = (self.low & 0x00FF_FFFF) << 8;
    }

    #[inline]
    fn widen(&mut self) {
        if self.range < 1 << 24 {
            self.shift();
            self.range <<= 8;
        }
    }

    /// @param chance: that the bit is a zero; learns from it. @param bit: it.
    #[inline]
    fn bit(&mut self, chance: &mut Chance, bit: usize) {
        self.widen();
        let bound = (self.range >> CHANCE_BITS) * u32::from(*chance);
        if bit == 0 {
            self.range = bound;
            *chance += (WHOLE - *chance) >> LEARNT;
        } else {
            self.low += u64::from(bound);
            self.range -= bound;
            *chance -= *chance >> LEARNT;
        }
    }

    /// Writes a number, the highest bit first. @param tree: the chances. @param bits: how many bits. @param number: it.
    #[inline]
    fn tree(&mut self, tree: &mut [Chance], bits: u32, number: usize) {
        let mut at = 1;
        for shift in (0..bits).rev() {
            let bit = number >> shift & 1;
            self.bit(&mut tree[at], bit);
            at = at << 1 | bit;
        }
    }

    /// As [`Self::tree`], with the lowest bit first. @param tree: the chances. @param bits: how many bits. @param number: it.
    fn turned(&mut self, tree: &mut [Chance], bits: u32, mut number: usize) {
        let mut at = 1;
        for _ in 0..bits {
            let bit = number & 1;
            number >>= 1;
            self.bit(&mut tree[at], bit);
            at = at << 1 | bit;
        }
    }

    /// Writes bits that are as likely as not. @param bits: how many. @param number: them.
    fn plain(&mut self, bits: u32, number: usize) {
        for shift in (0..bits).rev() {
            self.widen();
            self.range >>= 1;
            if number >> shift & 1 == 1 {
                self.low += u64::from(self.range);
            }
        }
    }

    /// Writes all that is left.
    fn finish(&mut self) {
        self.widen();
        for _ in 0..5 {
            self.shift();
        }
    }
}

/// What the symbols before were, as far as it matters.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct State(u8);

impl State {
    /// Whether the last was a byte by itself.
    #[inline]
    pub(super) const fn is_byte(self) -> bool {
        self.0 < 7
    }

    /// After a byte by itself.
    #[inline]
    pub(super) const fn byte(self) -> Self {
        Self(match self.0 {
            0..=3 => 0,
            4..=9 => self.0 - 3,
            _ => self.0 - 6,
        })
    }

    /// After a match.
    #[inline]
    pub(super) const fn matched(self) -> Self {
        Self(if self.is_byte() { 7 } else { 10 })
    }

    /// After a match with one of the last distances.
    #[inline]
    pub(super) const fn again(self) -> Self {
        Self(if self.is_byte() { 8 } else { 11 })
    }

    /// After a byte that is the same as the last distance back.
    #[inline]
    pub(super) const fn one_again(self) -> Self {
        Self(if self.is_byte() { 9 } else { 11 })
    }

    #[inline]
    const fn at(self) -> usize {
        (self.0 & 15) as usize
    }
}

/// How many states there are, with those that no number may name.
const STATES: usize = 16;

/// The chances of the lengths of matches, and what these cost.
struct Lengths {
    choice: [Chance; 2],
    low: [[Chance; 8]; PLACES + 1],
    mid: [[Chance; 8]; PLACES + 1],
    high: [Chance; 256],
    prices: [[u32; 272]; PLACES + 1],
    /// How many lengths have a price, and how many more are written before it is seen to anew.
    priced: usize,
    left: [usize; PLACES + 1],
}

impl Lengths {
    /// @param level: says how long a match is that is taken at once, and if prices are of use at all.
    fn new(level: Level) -> Self {
        const EVEN: Chance = WHOLE / 2;
        let mut new = Self {
            choice: [EVEN; 2],
            low: [[EVEN; 8]; PLACES + 1],
            mid: [[EVEN; 8]; PLACES + 1],
            high: [EVEN; 256],
            prices: [[0; 272]; PLACES + 1],
            priced: if level.is_fast { 0 } else { level.nice + 1 - SHORTEST },
            left: [0; PLACES + 1],
        };
        (0..=PLACES).for_each(|place| new.see_to(place));
        new
    }

    /// Finds the prices of the lengths at a place. @param place: which.
    fn see_to(&mut self, place: usize) {
        self.left[place] = self.priced;
        let [choice, other] = self.choice;
        let mid = price(choice, 1) + price(other, 0);
        let high = price(choice, 1) + price(other, 1);
        for (len, to) in self.prices[place][..self.priced].iter_mut().enumerate() {
            *to = match len {
                0..8 => price(choice, 0) + tree_price(&self.low[place], 3, len),
                8..16 => mid + tree_price(&self.mid[place], 3, len - 8),
                _ => high + tree_price(&self.high, 8, len - 16),
            };
        }
    }

    /// Writes a length. @param to: where to. @param place: the place in the text. @param len: it.
    fn write(&mut self, to: &mut Range, place: usize, len: usize) {
        if self.priced != 0 {
            self.left[place] -= 1;
            if self.left[place] == 0 {
                self.see_to(place);
            }
        }
        let len = len - SHORTEST;
        to.bit(&mut self.choice[0], usize::from(len >= 8));
        if len < 8 {
            return to.tree(&mut self.low[place], 3, len);
        }
        to.bit(&mut self.choice[1], usize::from(len >= 16));
        if len < 16 {
            to.tree(&mut self.mid[place], 3, len - 8);
        } else {
            to.tree(&mut self.high, 8, len - 16);
        }
    }

    /// What a length costs. @param place: the place in the text. @param len: it.
    #[inline]
    fn price(&self, place: usize, len: usize) -> u32 {
        self.prices[place][len - SHORTEST]
    }
}

/// The chances of a byte, by the one before it.
type Bytes = [[Chance; 0x300]; 8];

/// What each symbol so far has taught.
struct Chances {
    is_match: [[Chance; PLACES + 1]; STATES],
    is_rep: [Chance; STATES],
    is_other: [Chance; STATES],
    is_third: [Chance; STATES],
    is_fourth: [Chance; STATES],
    is_long: [[Chance; PLACES + 1]; STATES],
    slots: [[Chance; 64]; 4],
    near: [Chance; NEAR],
    last: [Chance; LAST],
    bytes: Bytes,
}

impl Chances {
    /// Nothing is known yet.
    const NONE: Self = {
        const EVEN: Chance = WHOLE / 2;
        Self {
            is_match: [[EVEN; PLACES + 1]; STATES],
            is_rep: [EVEN; STATES],
            is_other: [EVEN; STATES],
            is_third: [EVEN; STATES],
            is_fourth: [EVEN; STATES],
            is_long: [[EVEN; PLACES + 1]; STATES],
            slots: [[EVEN; 64]; 4],
            near: [EVEN; NEAR],
            last: [EVEN; LAST],
            bytes: [[EVEN; 0x300]; 8],
        }
    };
}

/// What distances cost.
struct Far {
    slots: [[u32; 64]; 4],
    near: [[u32; NEAR]; 4],
    last: [u32; LAST],
    /// How many slots a distance can have here.
    count: usize,
    /// How many were written since the prices were found.
    written: (u32, u32),
}

/// What a symbol is: a byte by itself, or bytes from before.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Symbol {
    /// One of the last distances, another with [`REPS`] added, or [`BYTE`].
    pub(super) back: u32,
    pub(super) len: usize,
}

/// What says that a symbol is a byte by itself.
pub(super) const BYTE: u32 = u32::MAX;

/// The slot of a distance: its two highest bits, and how many there are below. @param back: it.
#[inline]
pub(super) const fn slot(back: u32) -> usize {
    if back < 4 {
        return back as usize;
    }
    let highest = back.ilog2();
    (highest * 2 + (back >> (highest - 1) & 1)) as usize
}

/// How a length matters for a distance. @param len: it.
#[inline]
fn kind(len: usize) -> usize {
    (len - SHORTEST).min(3)
}

/// The last distances once one of them is used again. @param reps: them. @param rep: which.
#[inline]
pub(super) const fn again(reps: [u32; REPS], rep: usize) -> [u32; REPS] {
    let [first, second, third, fourth] = reps;
    match rep {
        0 => reps,
        1 => [second, first, third, fourth],
        2 => [third, first, second, fourth],
        _ => [fourth, first, second, third],
    }
}

/// Packs a text.
pub(super) struct Coder<'t> {
    pub(super) places: Places<'t>,
    /// What was looked at whose symbols are not written yet.
    pub(super) seen: Seen,
    /// How long the longest match at the last of these is.
    pub(super) longest: usize,
    /// Tells of the places if threads look at them, as they do for the quick levels.
    plan: Option<Plan<'t>>,
    pub(super) level: Level,
    pub(super) state: State,
    pub(super) reps: [u32; REPS],
    /// The cheapest ways to each of the next places.
    pub(super) steps: Box<[Step]>,
    /// Those of them that are to be written: from here to there.
    pub(super) chosen: (usize, usize),
    range: Range,
    chances: Box<Chances>,
    lengths: Box<[Lengths; 2]>,
    far: Box<Far>,
}

impl<'t> Coder<'t> {
    /// @param places: the text. @param level: how hard to try. @param plan: tells of the places if threads look at them.
    pub(super) fn new(places: Places<'t>, level: Level, plan: Option<Plan<'t>>) -> Self {
        let mut coder = Self {
            places,
            seen: Seen::default(),
            longest: 0,
            plan,
            level,
            state: State::default(),
            reps: [0; REPS],
            steps: vec![Step::default(); if level.is_fast { 0 } else { super::optimum::STEPS }].into_boxed_slice(),
            chosen: (0, 0),
            range: Range { out: Vec::with_capacity(CHUNK), low: 0, range: 0, kept: 0, waiting: 0 },
            chances: Box::new(Chances::NONE),
            lengths: Box::new([Lengths::new(level), Lengths::new(level)]),
            far: Box::new(Far {
                slots: [[0; 64]; 4],
                near: [[0; NEAR]; 4],
                last: [0; LAST],
                count: 2 * level.window.ilog2() as usize,
                written: (u32::MAX / 2, u32::MAX / 2),
            }),
        };
        coder.range.start();
        coder
    }

    /// Forgets what was learnt.
    pub(super) fn forget(&mut self) {
        self.state = State::default();
        self.reps = [0; REPS];
        self.chosen = (0, 0);
        *self.chances = Chances::NONE;
        *self.lengths = [Lengths::new(self.level), Lengths::new(self.level)];
        self.far.written = (u32::MAX / 2, u32::MAX / 2);
    }

    /// How much of the text is written.
    pub(super) fn at(&self) -> usize {
        self.places.next - self.seen.ahead
    }

    /// What the last chunk came to.
    pub(super) fn made(&self) -> &[u8] {
        &self.range.out
    }

    /// Goes on behind what was looked at, for it is not packed.
    pub(super) const fn drop_ahead(&mut self) {
        self.seen.ahead = 0;
    }

    /// Packs as much as one chunk holds. The first symbol is always a byte by itself.
    pub(super) fn chunk(&mut self) {
        /// The most of a text that is in one chunk.
        const MOST: usize = 1 << 21;
        let until = self.at() + MOST - super::finder::LONGEST;
        self.range.out.clear();
        self.range.start();
        if self.at() == 0 {
            self.places.skip(1);
            self.range.bit(&mut self.chances.is_match[0][0], 0);
            self.range.tree(&mut self.chances.bytes[0], 8, usize::from(self.places.text[0]));
        }
        while self.at() < until && self.range.out.len() + self.range.waiting + 5 < CHUNK - super::optimum::STEPS {
            if self.at() >= self.places.end {
                break;
            }
            let symbol = if let Some(plan) = &mut self.plan {
                let symbol = self.seen.first_good(plan, self.level.nice, self.reps);
                self.places.next = plan.next();
                symbol
            } else if self.level.is_fast {
                self.seen.first_good(&mut self.places, self.level.nice, self.reps)
            } else {
                self.cheapest()
            };
            self.write(symbol);
        }
        self.range.finish();
    }

    /// Writes a symbol. @param symbol: it.
    fn write(&mut self, symbol: Symbol) {
        let (at, text) = (self.at(), self.places.text);
        let (place, state) = (at & PLACES, self.state.at());
        let (to, chances) = (&mut self.range, &mut *self.chances);
        to.bit(&mut chances.is_match[state][place], usize::from(symbol.back != BYTE));
        self.seen.ahead -= symbol.len;
        if symbol.back == BYTE {
            let tree = &mut chances.bytes[usize::from(text[at - 1] >> 5)];
            let byte = usize::from(text[at]);
            if self.state.is_byte() {
                to.tree(tree, 8, byte);
            } else {
                let mut other = usize::from(text[at - self.reps[0] as usize - 1]);
                let (mut rest, mut offset) = (byte | 0x100, 0x100);
                while rest < 1 << 16 {
                    other <<= 1;
                    let bit = rest >> 7 & 1;
                    to.bit(&mut tree[offset + (other & offset) + (rest >> 8)], bit);
                    rest <<= 1;
                    offset &= !(other ^ rest);
                }
            }
            self.state = self.state.byte();
            return;
        }
        let is_rep = (symbol.back as usize) < REPS;
        to.bit(&mut chances.is_rep[state], usize::from(is_rep));
        if is_rep {
            let rep = symbol.back as usize;
            to.bit(&mut chances.is_other[state], usize::from(rep != 0));
            if rep == 0 {
                to.bit(&mut chances.is_long[state][place], usize::from(symbol.len != 1));
            } else {
                to.bit(&mut chances.is_third[state], usize::from(rep != 1));
                if rep != 1 {
                    to.bit(&mut chances.is_fourth[state], rep - 2);
                }
                self.reps = again(self.reps, rep);
            }
            if symbol.len == 1 {
                self.state = self.state.one_again();
            } else {
                self.lengths[1].write(to, place, symbol.len);
                self.state = self.state.again();
            }
            return;
        }
        self.state = self.state.matched();
        self.lengths[0].write(to, place, symbol.len);
        let back = symbol.back - REPS as u32;
        let slot = slot(back);
        to.tree(&mut chances.slots[kind(symbol.len)], 6, slot);
        if slot >= SLOTS.0 {
            let bits = (slot >> 1) as u32 - 1;
            let base = (2 | slot & 1) << bits;
            let rest = back as usize - base;
            if slot < SLOTS.1 {
                to.turned(&mut chances.near[base - slot..], bits, rest);
            } else {
                to.plain(bits - 4, rest >> 4);
                to.turned(&mut chances.last, 4, rest & (LAST - 1));
                self.far.written.1 += 1;
            }
        }
        self.reps = [back, self.reps[0], self.reps[1], self.reps[2]];
        self.far.written.0 += 1;
    }

    /// Finds the prices of distances anew, if many were written since.
    pub(super) fn see_to_prices(&mut self) {
        let (far, chances) = (&mut *self.far, &*self.chances);
        if far.written.0 >= NEAR as u32 {
            for (slots, (tree, near)) in far.slots.iter_mut().zip(chances.slots.iter().zip(&mut far.near)) {
                for (slot, to) in slots[..far.count].iter_mut().enumerate() {
                    let plain = if slot < SLOTS.1 { 0 } else { (slot as u32 >> 1) - 1 - 4 };
                    *to = tree_price(tree, 6, slot) + (plain << PRICE_BITS);
                }
                near[..SLOTS.0].copy_from_slice(&slots[..SLOTS.0]);
            }
            for back in SLOTS.0..NEAR {
                let slot = slot(back as u32);
                let bits = (slot >> 1) as u32 - 1;
                let base = (2 | slot & 1) << bits;
                let rest = turned_price(&chances.near[base - slot..], bits, back - base);
                for (near, slots) in far.near.iter_mut().zip(&far.slots) {
                    near[back] = rest + slots[slot];
                }
            }
            far.written.0 = 0;
        }
        if far.written.1 >= LAST as u32 {
            for (back, to) in far.last.iter_mut().enumerate() {
                *to = turned_price(&chances.last, 4, back);
            }
            far.written.1 = 0;
        }
    }

    /// What it costs to say whether a match follows. @param state: what was before. @param at: the place. @param is_match: whether one does.
    #[inline]
    pub(super) fn match_price(&self, state: State, at: usize, is_match: bool) -> u32 {
        price(self.chances.is_match[state.at()][at & PLACES], usize::from(is_match))
    }

    /// What it costs to say whether a match has one of the last distances. @param state: what was before. @param is_rep: whether it has.
    #[inline]
    pub(super) fn rep_price(&self, state: State, is_rep: bool) -> u32 {
        price(self.chances.is_rep[state.at()], usize::from(is_rep))
    }

    /// What a byte by itself costs. @param at: its place. @param state: what was before. @param back: the last distance, which matters after a match.
    #[inline]
    pub(super) fn byte_price(&self, at: usize, state: State, back: u32) -> u32 {
        let text = self.places.text;
        let tree = &self.chances.bytes[usize::from(text[at - 1] >> 5)];
        let byte = usize::from(text[at]);
        if state.is_byte() { tree_price(tree, 8, byte) } else { self.other_byte_price(at, text[at - back as usize - 1]) }
    }

    /// What a byte costs after a match. @param at: its place. @param other: the byte that would have gone on with the match.
    #[inline]
    pub(super) fn other_byte_price(&self, at: usize, other: u8) -> u32 {
        let text = self.places.text;
        let tree = &self.chances.bytes[usize::from(text[at - 1] >> 5)];
        let (mut rest, mut other, mut offset, mut sum) = (usize::from(text[at]) | 0x100, usize::from(other), 0x100, 0);
        while rest < 1 << 16 {
            other <<= 1;
            sum += price(tree[offset + (other & offset) + (rest >> 8)], rest >> 7 & 1);
            rest <<= 1;
            offset &= !(other ^ rest);
        }
        sum
    }

    /// What it costs to say that one byte is the same as the last distance back. @param state: what was before. @param at: the place.
    #[inline]
    pub(super) fn one_again_price(&self, state: State, at: usize) -> u32 {
        price(self.chances.is_other[state.at()], 0) + price(self.chances.is_long[state.at()][at & PLACES], 0)
    }

    /// What it costs to name one of the last distances for a match. @param rep: which. @param state: what was before. @param at: the place.
    #[inline]
    pub(super) fn which_price(&self, rep: usize, state: State, at: usize) -> u32 {
        let (chances, state) = (&self.chances, state.at());
        let other = price(chances.is_other[state], usize::from(rep != 0));
        other
            + match rep {
                0 => price(chances.is_long[state][at & PLACES], 1),
                1 => price(chances.is_third[state], 0),
                _ => price(chances.is_third[state], 1) + price(chances.is_fourth[state], rep - 2),
            }
    }

    /// What the length of a match with one of the last distances costs. @param len: it. @param at: the place.
    #[inline]
    pub(super) fn rep_len_price(&self, len: usize, at: usize) -> u32 {
        self.lengths[1].price(at & PLACES, len)
    }

    /// What the distance and the length of another match cost. @param back: the distance. @param len: the length. @param at: the place.
    #[inline]
    pub(super) fn far_price(&self, back: u32, len: usize, at: usize) -> u32 {
        let (far, kind) = (&self.far, kind(len));
        let price = match far.near[kind].get(back as usize) {
            Some(price) => *price,
            None => far.slots[kind][slot(back) & 63] + far.last[back as usize & (LAST - 1)],
        };
        price + self.lengths[0].price(at & PLACES, len)
    }
}
