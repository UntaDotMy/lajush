//! Finds what stood in a text before: for each place, the longest matches and how far back they are, as liblzma's match finders do.
//! Places with the same first bytes make a list or a tree of their own, so several threads can each see to some of these, without a word to one another.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::Scope;

use super::Level;

/// The longest match there is.
pub(super) const LONGEST: usize = 273;

/// So much must stand behind a text, for eight bytes are read at once.
pub(super) const SLACK: usize = 8;

/// How many lists there are for two bytes, and for three.
const FEW: (usize, usize) = (1 << 10, 1 << 16);

/// How many places the threads look at before they hand over what they found.
const SPAN: usize = 1 << 14;

/// So many matches are copied at once.
const FEWEST: usize = 8;

/// How many such spans may wait for the packer, for each thread.
const WAITING: usize = 4;

/// The same bytes as at some place, further back in the text.
#[derive(Clone, Copy, Default)]
pub(super) struct Match {
    /// How many bytes.
    pub(super) len: u32,
    /// How far back, less one.
    pub(super) back: u32,
}

/// The matches at one place, the longest last.
pub(super) struct Matches {
    pub(super) all: [Match; LONGEST + 1],
    pub(super) count: usize,
}

/// How many bytes two places have in common. @param text: with [`SLACK`] behind it. @param one: a place. @param other: one before it. @param len: so many are known to be. @param most: not more than so many.
#[inline]
pub(super) fn in_common(text: &[u8], one: usize, other: usize, mut len: usize, most: usize) -> usize {
    while len < most {
        let differs = eight(text, one + len) ^ eight(text, other + len);
        if differs != 0 {
            return (len + differs.trailing_zeros() as usize / 8).min(most);
        }
        len += 8;
    }
    most
}

/// Eight bytes as a number. @param text: the text. @param at: where they start.
#[inline]
fn eight(text: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(text[at..at + 8].try_into().unwrap_or_default())
}

/// What liblzma mixes the bytes with: the CRC32 of each.
static MIXED: [u32; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let (mut crc, mut bit) = (byte as u32, 0);
        while bit < 8 {
            crc = if crc & 1 == 1 { crc >> 1 ^ 0xEDB8_8320 } else { crc >> 1 };
            bit += 1;
        }
        table[byte] = crc;
        byte += 1;
    }
    table
};

/// The lists that a place belongs to: by its first two bytes, by three, and by as many as the finder looks at.
struct Lists {
    two: usize,
    three: usize,
    most: usize,
}

impl Lists {
    /// @param text: the text. @param at: the place. @param level: says how many bytes the finder looks at. @param mask: the bits of the number of its list.
    #[inline]
    fn of(text: &[u8], at: usize, level: Level, mask: u32) -> Self {
        let four = eight(text, at).to_le_bytes();
        let two = MIXED[usize::from(four[0])] ^ u32::from(four[1]);
        let three = two ^ u32::from(four[2]) << 8;
        let most = if level.bytes == 3 { three } else { three ^ MIXED[usize::from(four[3])] << 5 };
        Self { two: two as usize & (FEW.0 - 1), three: three as usize & (FEW.1 - 1), most: (most & mask) as usize }
    }
}

/// The bits of the number of a list of the finder. @param level: how much is remembered.
fn mask(level: Level) -> u32 {
    let mask = (level.window - 1) >> 1 | 0xFFFF;
    match (mask > 1 << 24, level.bytes) {
        (false, _) => mask,
        (true, 3) => (1 << 24) - 1,
        (true, _) => mask >> 1,
    }
}

/// The part of all lists that one thread has: those from a number on, so many.
#[derive(Clone, Copy)]
struct Part {
    from: usize,
    lists: usize,
}

impl Part {
    /// @param number: which part. @param of: how many there are. @param mask: the bits of a list's number.
    fn new(number: usize, of: usize, mask: u32) -> Self {
        let all = mask as usize + 1;
        // @param part: a part. @returns its first list.
        let first = |part: usize| (all * part).div_ceil(of);
        Self { from: first(number), lists: first(number + 1) - first(number) }
    }
}

/// Which part a list is in. @param list: its number. @param of: how many parts there are. @param mask: the bits of a list's number.
#[inline]
const fn part_of(list: usize, of: usize, mask: u32) -> usize {
    (list * of) >> mask.count_ones()
}

/// A text, and what leads from its places to those before them.
#[derive(Clone, Copy)]
pub(super) struct Search<'t> {
    pub(super) text: &'t [u8],
    pub(super) end: usize,
    level: Level,
    /// For each place, the one before it in its list, or the two below it in its tree.
    links: &'t [AtomicU32],
}

/// The places that came last in the lists of a place. A number is a place and one more than the window holds; 0 is none.
#[derive(Clone, Copy)]
pub(super) struct Before {
    pub(super) two: u32,
    pub(super) three: u32,
    most: u32,
}

/// The lists of one part, by what came last in each.
pub(super) struct Lasts {
    mask: u32,
    part: Part,
    /// The last place in each list, for two bytes and for three.
    few: (Box<[u32]>, Box<[u32]>),
    /// The last place in each of the finder's lists.
    last: Box<[u32]>,
}

/// Finds the matches at the places whose lists are of one part.
struct Finder<'t> {
    search: Search<'t>,
    lasts: Lasts,
}

/// How many links there must be. @param level: how much is remembered. @param len: how long the text is. @param ahead: how far one thread may be ahead of another, for it must not take the place of what that one still needs.
fn links(level: Level, len: usize, ahead: usize) -> usize {
    let places = len.min(level.window as usize + 1 + ahead);
    if level.is_tree { 2 * places } else { places }
}

impl Lasts {
    /// @param level: how hard to look. @param part: the lists it sees to.
    fn new(level: Level, part: Part) -> Self {
        // @param lists: how many. @returns them, all without a place.
        let none = |lists: usize| vec![0; lists].into_boxed_slice();
        let few = (none(FEW.0), none(if level.bytes == 3 { 0 } else { FEW.1 }));
        Self { mask: mask(level), part, few, last: none(part.lists) }
    }

    /// Those of all lists. @param level: how hard to look.
    pub(super) fn of_all(level: Level) -> Self {
        Self::new(level, Part::new(0, 1, mask(level)))
    }

    /// Puts the next place into its lists. @param search: the text. @param at: the place. @returns those before it, or nothing if the place is another's, or too near the end for a match.
    #[inline]
    pub(super) fn before(&mut self, search: Search<'_>, at: usize) -> Option<Before> {
        let Search { text, level, .. } = search;
        if search.most(at) < level.bytes {
            return None;
        }
        let now = at as u32 + level.window + 1;
        let lists = Lists::of(text, at, level, self.mask);
        let two = std::mem::replace(&mut self.few.0[lists.two], now);
        let three = if level.bytes == 3 { two } else { std::mem::replace(&mut self.few.1[lists.three], now) };
        let list = lists.most.wrapping_sub(self.part.from);
        let most = std::mem::replace(self.last.get_mut(list)?, now);
        if !level.is_tree {
            search.links[search.link(at)].store(most, Relaxed);
        }
        Some(Before { two, three, most })
    }
}

impl Finder<'_> {
    /// Looks at the next place, if it is of this part. @param at: the place. @param found: gets the matches. They are only told if `TELLS` is set. @returns nothing if the place is another's, or too near the end for a match.
    #[inline]
    fn look<const TELLS: bool>(&mut self, at: usize, found: &mut Matches) -> Option<()> {
        let before = self.lasts.before(self.search, at)?;
        if TELLS {
            self.search.tell(at, before, found);
        } else if self.search.level.is_tree {
            let most = self.search.most(at);
            self.search.tree::<false>(at, before.most, most, most, found);
        }
        Some(())
    }
}

impl<'t> Search<'t> {
    /// @param text: the text, with [`SLACK`] behind it. @param level: how hard to look. @param links: from [`room`].
    pub(super) const fn new(text: &'t [u8], level: Level, links: &'t [AtomicU32]) -> Self {
        Self { text, end: text.len() - SLACK, level, links }
    }

    /// How long a match may be. @param at: where it starts.
    #[inline]
    fn most(&self, at: usize) -> usize {
        (self.end - at).min(self.level.nice)
    }

    /// What a place has whose links are there already. @param at: the place. @param few: the places before it with the same two bytes, and the same three. @param found: gets the matches.
    pub(super) fn look(&self, at: usize, few: (u32, u32), found: &mut Matches) -> Place {
        if self.most(at) < self.level.bytes {
            return Place::default();
        }
        let most = self.links[self.link(at)].load(Relaxed);
        self.tell(at, Before { two: few.0, three: few.1, most }, found);
        Place::of(longest(*self, at, found), found)
    }

    /// Where the links of a place are. @param at: the place.
    #[inline]
    fn link(&self, at: usize) -> usize {
        if self.level.is_tree {
            let places = self.links.len() / 2;
            2 * if at < places { at } else { at % places }
        } else if at < self.links.len() {
            at
        } else {
            at % self.links.len()
        }
    }

    /// The matches at a place; in a tree, that becomes the root. @param at: the place. @param before: those before it in its lists. @param found: gets them.
    #[inline]
    fn tell(&self, at: usize, before: Before, found: &mut Matches) {
        let (text, level, most) = (self.text, self.level, self.most(at));
        let window = level.window + 1;
        let now = at as u32 + window;
        let (two, three, last) = (now - before.two, now - before.three, before.most);
        found.count = 0;
        let (mut best, mut back) = (level.bytes - 1, two);
        // @param back: how far back a place is. @returns whether it begins with the same byte.
        let is_same = |back: u32| back < window && text[at - back as usize] == text[at];
        let mut len = 0;
        if is_same(two) {
            len = 2;
            found.all[0] = Match { len: 2, back: two - 1 };
            found.count = 1;
        }
        if two != three && is_same(three) {
            len = 3;
            found.all[found.count].back = three - 1;
            found.count += 1;
            back = three;
        }
        if len != 0 {
            len = in_common(text, at, at - back as usize, len, most);
            found.all[found.count - 1].len = len as u32;
            best = best.max(len);
        }
        if level.is_tree {
            self.tree::<true>(at, last, if len == most { most } else { best }, most, found);
        } else if len != most {
            self.list(at, last, best, most, found);
        }
    }

    /// Goes back through a list. @param at: the place. @param last: the one before it in the list. @param best: only longer matches are of use. @param most: how long a match may be. @param found: gets the matches.
    fn list(&self, at: usize, mut last: u32, mut best: usize, most: usize, found: &mut Matches) {
        let (text, window) = (self.text, self.level.window + 1);
        let now = at as u32 + window;
        for _ in 0..self.level.depth {
            let back = now - last;
            if back >= window {
                return;
            }
            let other = at - back as usize;
            last = self.links[self.link(other)].load(Relaxed);
            if text[other + best] == text[at + best] && text[other] == text[at] {
                let len = in_common(text, at, other, 1, most);
                if len > best {
                    best = len;
                    found.all[found.count] = Match { len: len as u32, back: back - 1 };
                    found.count += 1;
                    if len == most {
                        return;
                    }
                }
            }
        }
    }

    /// Goes down a tree, whose root the place becomes. What is less than the text here is hung up at one link, what is more at the other. @param at: the place. @param last: the root until now. @param best: only longer matches are of use. @param most: how long a match may be. @param found: gets the matches.
    #[inline]
    fn tree<const TELLS: bool>(&self, at: usize, mut last: u32, mut best: usize, most: usize, found: &mut Matches) {
        let (text, window, links) = (self.text, self.level.window + 1, self.links);
        let now = at as u32 + window;
        let mut less = self.link(at);
        let mut more = less + 1;
        let (mut len_less, mut len_more) = (0, 0);
        for _ in 0..self.level.depth {
            let back = now - last;
            if back >= window {
                break;
            }
            let other = at - back as usize;
            let pair = self.link(other);
            let mut len = usize::min(len_less, len_more);
            if text[other + len] == text[at + len] {
                len = in_common(text, at, other, len + 1, most);
                if TELLS && len > best {
                    best = len;
                    found.all[found.count] = Match { len: len as u32, back: back - 1 };
                    found.count += 1;
                }
                if len == most {
                    links[less].store(links[pair].load(Relaxed), Relaxed);
                    links[more].store(links[pair + 1].load(Relaxed), Relaxed);
                    return;
                }
            }
            if text[other + len] < text[at + len] {
                links[less].store(last, Relaxed);
                less = pair + 1;
                last = links[less].load(Relaxed);
                len_less = len;
            } else {
                links[more].store(last, Relaxed);
                more = pair;
                last = links[more].load(Relaxed);
                len_more = len;
            }
        }
        links[less].store(0, Relaxed);
        links[more].store(0, Relaxed);
    }
}

/// What a thread found in a span: for each place of its part, how many matches, and these.
#[derive(Default)]
struct Found {
    counts: Vec<u16>,
    matches: Vec<Match>,
}

/// What comes from one thread.
struct Coming {
    spans: Receiver<Found>,
    used: SyncSender<Found>,
    now: Found,
    count: usize,
    first: usize,
}

impl Coming {
    /// The matches at the next place of the thread's part. There are few most of the time, and so many are copied at once. @param to: gets them. @returns how many.
    #[inline]
    fn next(&mut self, to: &mut [Match; LONGEST + 1]) -> usize {
        let count = usize::from(self.now.counts[self.count]);
        self.count += 1;
        let from = &self.now.matches[self.first..];
        self.first += count;
        if count <= FEWEST {
            to[..FEWEST].copy_from_slice(&from[..FEWEST]);
        } else {
            to[..count].copy_from_slice(&from[..count]);
        }
        count
    }

    /// Passes over the next place of the thread's part.
    #[inline]
    fn pass(&mut self) {
        self.first += usize::from(self.now.counts[self.count]);
        self.count += 1;
    }

    /// Goes on to what was found in the next span.
    fn turn(&mut self) {
        (self.count, self.first) = (0, 0);
        if let Ok(next) = self.spans.recv() {
            let used = std::mem::replace(&mut self.now, next);
            let _ = self.used.try_send(used);
        }
    }
}

/// Where the matches come from; nowhere if the text is looked at elsewhere.
enum Source<'t> {
    Own(Finder<'t>),
    Crew(Vec<Coming>),
    Nowhere,
}

/// What the quick levels want to know of the matches at a place.
#[derive(Clone, Copy, Default)]
pub(super) struct Place {
    /// How long the longest is, and how far back, less one.
    pub(super) longest: usize,
    pub(super) back: u32,
    /// The same of the one that is taken: one byte less if that is much nearer. It is no longer than one if none is worth it.
    pub(super) len: usize,
    pub(super) near: u32,
}

impl Place {
    /// @param longest: how long the longest is. @param found: the matches.
    #[inline]
    fn of(longest: usize, found: &Matches) -> Self {
        let Some(last) = found.all[..found.count].last() else { return Self::default() };
        let (mut len, mut near) = (longest, last.back);
        for shorter in found.all[..found.count - 1].iter().rev() {
            if len != shorter.len as usize + 1 || !is_much_farther(shorter.back, near) {
                break;
            }
            (len, near) = (shorter.len as usize, shorter.back);
        }
        if len == 2 && near >= 0x80 {
            len = 1;
        }
        Self { longest, back: last.back, len, near }
    }
}

/// Whether a distance is much farther than another. @param near: the other. @param far: it.
#[inline]
pub(super) const fn is_much_farther(near: u32, far: u32) -> bool {
    far >> 7 > near
}

/// What tells of one place of a text after another.
pub(super) trait Looks {
    /// The text, with [`SLACK`] behind it.
    fn text(&self) -> &[u8];
    /// Where it ends.
    fn end(&self) -> usize;
    /// The next place that is looked at.
    fn next(&self) -> usize;
    /// What the next place has.
    fn look(&mut self) -> Place;
    /// Passes over some places. @param count: how many.
    fn skip(&mut self, count: usize);
}

/// How long the longest of some matches is: one that is as long as is looked for may be longer. @param search: the text. @param at: where they are. @param found: the matches.
#[inline]
fn longest(search: Search<'_>, at: usize, found: &Matches) -> usize {
    let Some(longest) = found.all[..found.count].last() else { return 0 };
    let len = longest.len as usize;
    if len < search.level.nice {
        return len;
    }
    in_common(search.text, at, at - longest.back as usize - 1, len, LONGEST.min(search.end - at))
}

/// Goes through a text and tells the matches at each place.
pub(super) struct Places<'t> {
    pub(super) text: &'t [u8],
    pub(super) end: usize,
    /// The next place that is looked at.
    pub(super) next: usize,
    search: Search<'t>,
    mask: u32,
    source: Source<'t>,
    /// The matches at the last place that was looked at.
    pub(super) found: Matches,
}

impl Default for Matches {
    fn default() -> Self {
        Self { all: [Match::default(); LONGEST + 1], count: 0 }
    }
}

/// Room for the links that a text needs. @param level: how hard to look. @param len: how long the text is. @param threads: how many look, besides whoever asks.
pub(super) fn room(level: Level, len: usize, threads: usize) -> Box<[AtomicU32]> {
    let ahead = match (threads, level.is_tree) {
        (0, _) => 0,
        (_, true) => (WAITING + 3) * SPAN,
        (_, false) => super::quick::ahead(threads),
    };
    let none = vec![0_u32; links(level, len, ahead)].into_boxed_slice();
    // SAFETY: both kinds of number have the same size, alignment and values.
    unsafe { Box::from_raw(Box::into_raw(none) as *mut [AtomicU32]) }
}

impl<'t> Places<'t> {
    /// @param text: the text, with [`SLACK`] behind it. @param level: how hard to look. @param links: from [`room`]. @param threads: how many look; with none, whoever asks does so. @param scope: where they run.
    pub(super) fn new<'s>(text: &'t [u8], level: Level, links: &'t [AtomicU32], threads: usize, scope: &'s Scope<'s, 't>) -> Self {
        let (search, mask) = (Search::new(text, level, links), mask(level));
        // @param number: a part of the lists. @returns the finder for it.
        let finder = move |number| Finder { search, lasts: Lasts::new(level, Part::new(number, threads.max(1), mask)) };
        let source = if threads == 0 {
            Source::Own(finder(0))
        } else {
            Source::Crew((0..threads).map(|number| crew(scope, move || finder(number))).collect())
        };
        Self::from(search, source)
    }

    /// Those of a text that is looked at elsewhere. @param search: the text.
    pub(super) fn elsewhere(search: Search<'t>) -> Self {
        Self::from(search, Source::Nowhere)
    }

    /// @param search: the text. @param source: where the matches come from.
    fn from(search: Search<'t>, source: Source<'t>) -> Self {
        Self { text: search.text, end: search.end, next: 0, search, mask: mask(search.level), source, found: Matches::default() }
    }
}

impl Places<'_> {
    /// Finds the matches at the next place. @returns how long the longest is.
    #[inline]
    pub(super) fn matches(&mut self) -> usize {
        let found = &mut self.found;
        let at = self.next;
        self.next += 1;
        found.count = 0;
        match &mut self.source {
            Source::Own(finder) => {
                if finder.look::<true>(at, found).is_none() {
                    return 0;
                }
            }
            Source::Crew(crew) => {
                if at.is_multiple_of(SPAN) {
                    crew.iter_mut().for_each(Coming::turn);
                }
                if self.end - at < self.search.level.bytes {
                    return 0;
                }
                let of = crew.len();
                let list = Lists::of(self.text, at, self.search.level, self.mask).most;
                found.count = crew[part_of(list, of, self.mask)].next(&mut found.all);
            }
            Source::Nowhere => {}
        }
        longest(self.search, at, found)
    }
}

impl Looks for Places<'_> {
    fn text(&self) -> &[u8] {
        self.text
    }

    fn end(&self) -> usize {
        self.end
    }

    fn next(&self) -> usize {
        self.next
    }

    #[inline]
    fn look(&mut self) -> Place {
        let longest = self.matches();
        Place::of(longest, &self.found)
    }

    /// Passes over some places. @param count: how many.
    fn skip(&mut self, count: usize) {
        let until = self.next + count;
        match &mut self.source {
            Source::Own(finder) => {
                let mut none = Matches::default();
                for at in self.next..until {
                    finder.look::<false>(at, &mut none);
                }
            }
            Source::Crew(crew) => {
                let of = crew.len();
                for at in self.next..until {
                    if at.is_multiple_of(SPAN) {
                        crew.iter_mut().for_each(Coming::turn);
                    }
                    if self.end - at >= self.search.level.bytes {
                        let list = Lists::of(self.text, at, self.search.level, self.mask).most;
                        crew[part_of(list, of, self.mask)].pass();
                    }
                }
            }
            Source::Nowhere => {}
        }
        self.next = until;
    }
}

/// Starts a thread that looks for matches. @param scope: where it runs. @param finder: makes its finder. @returns what comes from it.
fn crew<'s, 't: 's>(scope: &'s Scope<'s, 't>, finder: impl FnOnce() -> Finder<'t> + Send + 's) -> Coming {
    let (spans, coming) = sync_channel(WAITING);
    let (used, again) = sync_channel::<Found>(WAITING + 2);
    scope.spawn(move || {
        let mut finder = finder();
        let mut matches = Matches::default();
        for from in (0..finder.search.end).step_by(SPAN) {
            let mut found = again.try_recv().unwrap_or_default();
            found.counts.clear();
            found.matches.clear();
            for at in from..finder.search.end.min(from + SPAN) {
                if finder.look::<true>(at, &mut matches).is_some() {
                    found.counts.push(matches.count as u16);
                    found.matches.extend_from_slice(&matches.all[..matches.count]);
                }
            }
            found.matches.extend([Match::default(); FEWEST]);
            if spans.send(found).is_err() {
                return;
            }
        }
    });
    Coming { spans: coming, used, now: Found::default(), count: 0, first: 0 }
}
