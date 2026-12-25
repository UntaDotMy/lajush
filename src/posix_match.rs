//! A GNU regular expression matched as POSIX asks: the leftmost-longest
//! match, as `sed` finds it.

use std::cell::OnceCell;

use memchr::memmem;
use regex_automata::nfa::thompson::{self, pikevm, pikevm::PikeVM};
use regex_automata::util::captures::Captures;
use regex_automata::{Anchored, Input, MatchKind, hybrid, meta};
use regex_syntax::hir::{Class, Hir, HirKind, Look};

use crate::backtrack::Backtrack;
use crate::gnu_regex;
use crate::line_search;
use crate::utf8::Chars;
use crate::ways::{Ways, has_short};

/// How many bytes an automaton may take: enough for `.{0,32767}`, the longest repetition there is.
const LARGEST: usize = 64 << 20;

/// The automata of a pattern. An empty match may stand before any byte, also one inside a character, as with GNU's, unless the text is the shell's own.
/// @param hir: the pattern. @param chars: what a character is.
pub(crate) fn automata(hir: &Hir, chars: Chars) -> Result<meta::Regex, String> {
    let config = meta::Regex::config().utf8_empty(chars.stand_in()).nfa_size_limit(Some(LARGEST));
    gnu_regex::compiling(hir, || meta::Regex::builder().configure(config).build_from_hir(hir).map_err(|e| e.to_string()))
}

/// A compiled regular expression.
pub(crate) struct Regex {
    /// The pattern as GNU keeps it (after its text conversions), and its
    /// flags, for `sed --debug`.
    pub(crate) source: Vec<u8>,
    pub(crate) icase: bool,
    pub(crate) multiline: bool,
    chars: Chars,
    hir: Hir,
    groups: usize,
    engine: Engine,
}

/// What runs a pattern.
enum Engine {
    /// A pattern that is only text: found by looking for it.
    Text(Box<memmem::Finder<'static>>),
    /// Text with `^` before it, `$` after it, or both.
    Bound {
        text: Vec<u8>,
        at_start: bool,
        at_end: bool,
    },
    Set(Set),
    Automata(Box<Automata>),
    /// For a pattern with a back-reference.
    Backtrack(Backtrack),
}

/// A pattern run by automata. Most texts are short and a match most often starts at one of the first places where it can, so those are
/// tried one by one; only then is the whole text searched, which costs a start of its own and a second pass back to where the match begins.
struct Automata {
    meta: meta::Regex,
    starts: Starts,
    /// How often [`Regex::fits`] was asked.
    asked: u32,
    /// Built when it is first worth it.
    longest: Option<Longest>,
    awk: Option<Awk>,
}

/// What a pattern of `awk`'s needs besides: its groups are not those of `sed`'s.
struct Awk {
    /// Whether it has repetitions that take as little as they can: then the match that the others find may end too late.
    is_short: bool,
    ways: OnceCell<Ways>,
}

/// How many places a match is tried at before the whole text is searched.
const TRIES: usize = 4;

/// How often a pattern is asked for before `longest` is built only to answer whether it matches.
const OFTEN: u32 = 16;

/// Where a match can start.
enum Starts {
    /// Only at the start of the text.
    First,
    /// Where this byte is.
    Byte(u8),
    /// Where one of the bytes marked is.
    Bytes(Box<[bool; 256]>),
    Anywhere,
}

/// Marks the bytes a match of `hir` can start with; true when it can also be empty, so that what follows it counts too.
/// @param hir: the pattern, or a part of it. @param bytes: the marks.
fn first_bytes(hir: &Hir, bytes: &mut [bool; 256]) -> bool {
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => true,
        HirKind::Literal(text) => {
            bytes[usize::from(text.0[0])] = true;
            false
        }
        HirKind::Class(Class::Unicode(class)) => {
            // @param c: a character.
            let first = |c: char| c.encode_utf8(&mut [0; 4]).as_bytes()[0];
            for range in class.iter() {
                bytes[usize::from(first(range.start()))..=usize::from(first(range.end()))].fill(true);
            }
            false
        }
        HirKind::Class(Class::Bytes(class)) => {
            for range in class.iter() {
                bytes[usize::from(range.start())..=usize::from(range.end())].fill(true);
            }
            false
        }
        HirKind::Repetition(repeated) => first_bytes(&repeated.sub, bytes) || repeated.min == 0,
        HirKind::Capture(group) => first_bytes(&group.sub, bytes),
        HirKind::Concat(parts) => parts.iter().all(|part| first_bytes(part, bytes)),
        HirKind::Alternation(parts) => {
            let mut can_be_empty = false;
            for part in parts {
                can_be_empty |= first_bytes(part, bytes);
            }
            can_be_empty
        }
    }
}

impl Starts {
    /// @param hir: the pattern.
    fn of(hir: &Hir) -> Self {
        if hir.properties().look_set_prefix().contains(Look::Start) {
            return Starts::First;
        }
        let mut bytes = [false; 256];
        if first_bytes(hir, &mut bytes) {
            return Starts::Anywhere;
        }
        let mut marked = (0..=u8::MAX).filter(|&byte| bytes[usize::from(byte)]);
        match (marked.next(), marked.next()) {
            (Some(byte), None) => Starts::Byte(byte),
            _ => Starts::Bytes(Box::new(bytes)),
        }
    }

    /// The first place at or after `from` where a match can start. @param hay: the text. @param from: from which byte.
    fn next(&self, hay: &[u8], from: usize) -> Option<usize> {
        let rest = hay.get(from..)?;
        match self {
            Starts::First => (from == 0).then_some(0),
            Starts::Byte(byte) => memchr::memchr(*byte, rest).map(|i| from + i),
            Starts::Bytes(bytes) => rest.iter().position(|&byte| bytes[usize::from(byte)]).map(|i| from + i),
            Starts::Anywhere => Some(from),
        }
    }
}

/// The text a pattern is, and whether `^` stands before it and `$` after it; nothing for any other pattern. @param hir: the pattern.
fn bound_text(hir: &Hir) -> Option<(&[u8], bool, bool)> {
    // @param hir: a part of the pattern; @param wanted: the assertion.
    let look = |hir: &Hir, wanted: Look| matches!(hir.kind(), HirKind::Look(look) if *look == wanted);
    let mut parts = if let HirKind::Concat(parts) = hir.kind() { parts.as_slice() } else { std::slice::from_ref(hir) };
    let at_start = parts.first().is_some_and(|part| look(part, Look::Start));
    parts = &parts[usize::from(at_start)..];
    let at_end = parts.last().is_some_and(|part| look(part, Look::End));
    parts = &parts[..parts.len() - usize::from(at_end)];
    match parts {
        [only] if let HirKind::Literal(text) = only.kind() => Some((&text.0, at_start, at_end)),
        _ => None,
    }
}

/// Where a [`Engine::Bound`] text is, at or after `from`. @param text: the text. @param at_start: whether only the start will do.
/// @param at_end: whether only the end will do. @param hay: where it is looked for. @param from: from which byte.
fn find_bound(text: &[u8], at_start: bool, at_end: bool, hay: &[u8], from: usize) -> Option<(usize, usize)> {
    let start = if at_start { 0 } else { hay.len().checked_sub(text.len())? };
    let end = start + text.len();
    (start >= from && (!at_end || end == hay.len()) && hay.get(start..end) == Some(text)).then_some((start, end))
}

/// A pattern that is one character of a set, or as many of them as stand together.
struct Set {
    /// Which bytes a character of the set starts with: the ASCII ones it holds and, when it holds all others, every byte those start with.
    bytes: Box<[bool; 256]>,
    is_run: bool,
}

/// How long the character is that starts with the byte at `at`, where one does. @param hay: the text. @param at: from which byte.
fn char_len(hay: &[u8], at: usize) -> Option<usize> {
    let len = match hay[at] {
        0..=0x7f => return Some(1),
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return None,
    };
    std::str::from_utf8(hay.get(at..at + len)?).is_ok().then_some(len)
}

impl Set {
    /// The set a pattern is; nothing for any other pattern, and for a set that holds only some of the characters past ASCII. @param hir: the pattern.
    fn of(hir: &Hir) -> Option<Self> {
        let (hir, is_run) = match hir.kind() {
            HirKind::Repetition(repeated) if repeated.min == 1 && repeated.max.is_none() && repeated.greedy => (&*repeated.sub, true),
            _ => (hir, false),
        };
        let mut bytes = Box::new([false; 256]);
        match hir.kind() {
            HirKind::Literal(text) if text.0.len() == 1 && text.0[0].is_ascii() => bytes[usize::from(text.0[0])] = true,
            HirKind::Class(Class::Unicode(class)) => {
                for range in class.iter() {
                    match (u32::from(range.start()), u32::from(range.end())) {
                        (start, end @ ..0x80) => bytes[start as usize..=end as usize].fill(true),
                        (start @ ..=0x80, 0x10_ffff) => bytes[start as usize..].fill(true),
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
        Some(Set { bytes, is_run })
    }

    /// The length of the character of the set that stands at `at`, if one does. @param hay: the text. @param at: from which byte.
    fn len_at(&self, hay: &[u8], at: usize) -> Option<usize> {
        let &byte = hay.get(at)?;
        if !self.bytes[usize::from(byte)] {
            return None;
        }
        if byte.is_ascii() { Some(1) } else { char_len(hay, at) }
    }

    /// The first match at or after `from`. @param hay: the text. @param from: from which byte.
    fn find(&self, hay: &[u8], from: usize) -> Option<(usize, usize)> {
        let mut start = from;
        let len = loop {
            start += hay.get(start..)?.iter().position(|&byte| self.bytes[usize::from(byte)])?;
            if let Some(len) = self.len_at(hay, start) {
                break len;
            }
            start += 1;
        };
        let mut end = start + len;
        while self.is_run
            && let Some(len) = self.len_at(hay, end)
        {
            end += len;
        }
        Some((start, end))
    }
}

/// What trying the first places came to.
enum Tried {
    Found(usize, usize),
    Nowhere,
    /// Nothing before this byte; the rest is still to be searched.
    From(usize),
}

impl Automata {
    /// Tries the first places where a match can start, each for the longest match there.
    /// @param hay: the text. @param from: from which byte. @param is_any: whether any match will do, however short. @param hir: the pattern.
    fn try_first(&mut self, hir: &Hir, hay: &[u8], from: usize, is_any: bool) -> Result<Tried, String> {
        if self.longest.is_none() {
            self.longest = Some(Longest::new(hir)?);
        }
        let longest = self.longest.as_mut().expect("built above");
        let mut at = from;
        for _ in 0..if matches!(self.starts, Starts::Anywhere) { 1 } else { TRIES } {
            let Some(start) = self.starts.next(hay, at) else { return Ok(Tried::Nowhere) };
            match longest.end(hay, start, is_any) {
                Ok(Some(end)) => return Ok(Tried::Found(start, end)),
                Ok(None) if matches!(self.starts, Starts::Anywhere) => return Ok(Tried::From(from)),
                Ok(None) => at = start + 1,
                Err(GaveUp) => return Ok(Tried::From(start)),
            }
        }
        Ok(Tried::From(at))
    }
}

/// Finds the longest match at a start: a lazy DFA for its end, a PikeVM
/// for its groups (and for what the DFA gives up on).
struct Longest {
    dfa: hybrid::dfa::DFA,
    dfa_cache: hybrid::dfa::Cache,
    pike: PikeVM,
    pike_cache: pikevm::Cache,
    caps: Captures,
}

/// The automaton cannot tell, as with a word boundary next to a character that is not ASCII.
struct GaveUp;

impl Longest {
    /// Where the longest match that starts at `start` ends: the automaton's own search, without what that prepares and keeps for a long text.
    /// @param hay: the text. @param start: the match's first byte. @param is_any: whether the end of the shortest will do.
    fn end(&mut self, hay: &[u8], start: usize, is_any: bool) -> Result<Option<usize>, GaveUp> {
        let (dfa, cache) = (&self.dfa, &mut self.dfa_cache);
        let input = Input::new(hay).range(start..hay.len()).anchored(Anchored::Yes);
        let mut state = dfa.start_state_forward(cache, &input).map_err(|_| GaveUp)?;
        let mut end = None;
        for (passed, &byte) in hay[start..].iter().enumerate() {
            state = dfa.next_state(cache, state, byte).map_err(|_| GaveUp)?;
            if state.is_tagged() {
                if state.is_match() {
                    end = Some(start + passed);
                    if is_any {
                        return Ok(end);
                    }
                } else if state.is_dead() {
                    return Ok(end);
                } else if state.is_quit() {
                    return Err(GaveUp);
                }
            }
        }
        let last = dfa.next_eoi_state(cache, state).map_err(|_| GaveUp)?;
        Ok(if last.is_match() { Some(hay.len()) } else { end })
    }

    /// The automaton of a pattern; it may stop before a byte that belongs to no character, where what follows does not start one. @param hir: the pattern.
    fn nfa(hir: &Hir) -> Result<thompson::NFA, String> {
        let config = thompson::Config::new().utf8(false);
        thompson::Compiler::new().configure(config).build_from_hir(hir).map_err(|e| e.to_string())
    }

    /// @param hir: the pattern.
    fn new(hir: &Hir) -> Result<Self, String> {
        let nfa = gnu_regex::compiling(hir, || Self::nfa(hir))?;
        let config = hybrid::dfa::Config::new().match_kind(MatchKind::All).unicode_word_boundary(true);
        let dfa = hybrid::dfa::DFA::builder().configure(config).build_from_nfa(nfa.clone()).map_err(|e| e.to_string())?;
        let pike =
            PikeVM::builder().configure(PikeVM::config().match_kind(MatchKind::All)).build_from_nfa(nfa).map_err(|e| e.to_string())?;
        let (dfa_cache, pike_cache, caps) = (dfa.create_cache(), pike.create_cache(), pike.create_captures());
        Ok(Longest { dfa, dfa_cache, pike, pike_cache, caps })
    }
}

impl Regex {
    /// @param parsed: the pattern. @param source: it as GNU keeps it. @param icase: whether it takes no notice of case. @param multiline: as `sed`'s `M`.
    pub(crate) fn new(parsed: gnu_regex::Parsed, source: Vec<u8>, icase: bool, multiline: bool) -> Result<Regex, String> {
        let engine = gnu_regex::compiling(&parsed.hir, || Self::engine(&parsed, icase))?;
        Ok(Regex { source, icase, multiline, chars: parsed.chars, hir: parsed.hir, groups: parsed.groups as usize, engine })
    }

    /// One of `awk`'s. @param parsed: the pattern. @param source: it as GNU keeps it. @param icase: whether it takes no notice of case.
    pub(crate) fn of_awk(parsed: gnu_regex::Parsed, source: Vec<u8>, icase: bool) -> Result<Regex, String> {
        let mut regex = Self::new(parsed, source, icase, false)?;
        if let Engine::Automata(automata) = &mut regex.engine {
            let is_short = gnu_regex::compiling(&regex.hir, || has_short(&regex.hir));
            automata.awk = (is_short || regex.groups > 0).then(|| Awk { is_short, ways: OnceCell::new() });
        }
        Ok(regex)
    }

    /// Chooses what runs a pattern, and makes it. @param parsed: the pattern. @param icase: whether it takes no notice of case.
    fn engine(parsed: &gnu_regex::Parsed, icase: bool) -> Result<Engine, String> {
        Ok(if parsed.backrefs {
            Engine::Backtrack(Backtrack::new(&parsed.hir, icase, parsed.chars))
        } else {
            match bound_text(&parsed.hir) {
                Some((text, false, false)) if parsed.groups == 0 => Engine::Text(Box::new(memmem::Finder::new(text).into_owned())),
                Some((text, at_start, at_end)) if parsed.groups == 0 => Engine::Bound { text: text.to_vec(), at_start, at_end },
                _ => match Set::of(&parsed.hir) {
                    Some(set) => Engine::Set(set),
                    None => Engine::Automata(Box::new(Automata {
                        meta: automata(&parsed.hir, parsed.chars)?,
                        starts: Starts::of(&parsed.hir),
                        asked: 0,
                        longest: None,
                        awk: None,
                    })),
                },
            }
        })
    }

    /// The pattern as one for whole lines, if there is such. The text it is matched against has to be one line without its end.
    pub(crate) fn of_lines(&self) -> Option<Hir> {
        if matches!(self.engine, Engine::Backtrack(_)) { None } else { line_search::of_lines(&self.hir) }
    }

    /// Whether there is a match. @param hay: the text.
    pub(crate) fn is_match(&self, hay: &[u8]) -> bool {
        match &self.engine {
            Engine::Text(text) => text.find(hay).is_some(),
            Engine::Bound { text, at_start, at_end } => find_bound(text, *at_start, *at_end, hay, 0).is_some(),
            Engine::Set(set) => set.find(hay, 0).is_some(),
            Engine::Automata(automata) => automata.meta.is_match(hay),
            Engine::Backtrack(b) => b.search(hay, 0, hay.len()).is_some(),
        }
    }

    /// [`Self::is_match`] for one asked about every line of an input: the first places are tried first. @param hay: the text.
    pub(crate) fn fits(&mut self, hay: &[u8]) -> bool {
        match &mut self.engine {
            Engine::Text(text) => text.find(hay).is_some(),
            Engine::Bound { text, at_start, at_end } => find_bound(text, *at_start, *at_end, hay, 0).is_some(),
            Engine::Set(set) => set.find(hay, 0).is_some(),
            Engine::Automata(automata) => {
                automata.asked = automata.asked.saturating_add(1);
                let mut from = 0;
                if automata.asked > OFTEN {
                    match automata.try_first(&self.hir, hay, 0, true) {
                        Ok(Tried::Found(..)) => return true,
                        Ok(Tried::Nowhere) => return false,
                        Ok(Tried::From(at)) => from = at,
                        Err(_) => automata.asked = 0,
                    }
                }
                automata.meta.is_match(Input::new(hay).range(from..hay.len()))
            }
            Engine::Backtrack(b) => b.search(hay, 0, hay.len()).is_some(),
        }
    }

    /// The leftmost-longest match at or after `from`. @param hay: the text. @param from: from which byte.
    pub(crate) fn find(&mut self, hay: &[u8], from: usize) -> Result<Option<(usize, usize)>, String> {
        let longest = self.find_longest(hay, from)?;
        let Some((start, end)) = longest else { return Ok(None) };
        let end = self.as_awk(hay, (start, end), false).and_then(|slots| slots[1]).unwrap_or(end);
        Ok(Some((start, end)))
    }

    /// The match as `awk` has it, where that is another. @param hay: the text. @param start: where the longest match starts. @param end: where that ends. @param groups: whether the groups are wanted. @returns where each group starts and ends, group 0 first.
    fn as_awk(&self, hay: &[u8], (start, end): (usize, usize), groups: bool) -> Option<Vec<Option<usize>>> {
        let Engine::Automata(automata) = &self.engine else { return None };
        let awk = automata.awk.as_ref().filter(|awk| awk.is_short || groups && self.groups > 0)?;
        awk.ways.get_or_init(|| Ways::of(&self.hir, self.groups, self.chars)).at(hay, start, end, groups)
    }

    /// [`Self::find`] as if every repetition took all it can. @param hay: the text. @param from: from which byte.
    fn find_longest(&mut self, hay: &[u8], from: usize) -> Result<Option<(usize, usize)>, String> {
        let automata = match &mut self.engine {
            Engine::Text(text) => return Ok(text.find(&hay[from..]).map(|i| (from + i, from + i + text.needle().len()))),
            Engine::Bound { text, at_start, at_end } => return Ok(find_bound(text, *at_start, *at_end, hay, from)),
            Engine::Set(set) => return Ok(set.find(hay, from)),
            Engine::Backtrack(b) => {
                let slots = b.search(hay, from, hay.len());
                return Ok(slots.and_then(|slots| slots.first().copied().flatten().zip(slots.get(1).copied().flatten())));
            }
            Engine::Automata(automata) => automata,
        };
        let from = match automata.try_first(&self.hir, hay, from, false)? {
            Tried::Found(start, end) => return Ok(Some((start, end))),
            Tried::Nowhere => return Ok(None),
            Tried::From(at) => at,
        };
        let Some(m) = automata.meta.search(&Input::new(hay).range(from..hay.len())) else { return Ok(None) };
        let longest = automata.longest.as_mut().expect("built by the tries");
        let input = Input::new(hay).range(m.start()..hay.len()).anchored(Anchored::Yes);
        let end = match longest.dfa.try_search_fwd(&mut longest.dfa_cache, &input) {
            Ok(end) => end.map_or(m.end(), |end| end.offset()),
            Err(_) => {
                longest.pike.search(&mut longest.pike_cache, &input, &mut longest.caps);
                longest.caps.get_group(0).map_or(m.end(), |all| all.end)
            }
        };
        Ok(Some((m.start(), end.max(m.end()))))
    }

    /// The leftmost-longest match at or after `from`, into `regs` (group 0 first; every group when `groups`). False with no match.
    /// A group that nothing can match any more, as in `(a){0}`, is told as well. @param hay: the text. @param from: from which byte. @param groups: whether the groups are wanted. @param regs: gets where they are.
    pub(crate) fn search(&mut self, hay: &[u8], from: usize, groups: bool, regs: &mut Vec<Option<(usize, usize)>>) -> Result<bool, String> {
        let count = if groups { self.groups + 1 } else { 1 };
        if let Engine::Backtrack(b) = &self.engine {
            let Some(slots) = b.search(hay, from, hay.len()) else { return Ok(false) };
            regs.clear();
            regs.extend((0..count).map(|g| slots.get(2 * g).copied().flatten().zip(slots.get(2 * g + 1).copied().flatten())));
            return Ok(true);
        }
        let Some((start, end)) = self.find_longest(hay, from)? else { return Ok(false) };
        regs.clear();
        if let Some(slots) = self.as_awk(hay, (start, end), groups) {
            regs.extend(slots.as_chunks::<2>().0.iter().map(|[start, end]| start.zip(*end)));
            return Ok(true);
        }
        regs.push(Some((start, end)));
        if count > 1
            && let Engine::Automata(automata) = &mut self.engine
            && let Some(longest) = &mut automata.longest
        {
            let input = Input::new(hay).range(start..end).anchored(Anchored::Yes);
            longest.pike.search(&mut longest.pike_cache, &input, &mut longest.caps);
            regs.extend((1..count).map(|i| longest.caps.get_group(i).map(|s| (s.start, s.end))));
        }
        regs.resize(count, None);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gnu_regex::{Syntax, parse_sed};
    use brush_core::rawbytes;

    /// Where a character starts, or a byte that belongs to none stands, and the end. @param hay: the text. @param from: the first such place.
    fn places(hay: &[u8], from: usize) -> impl Iterator<Item = usize> {
        std::iter::successors(Some(from), |&at| (at < hay.len()).then(|| at + char_len(hay, at).unwrap_or(1)))
    }

    /// The longest match at the first place that has one, by an automaton that takes no short cut. @param slow: it. @param hay: the text. @param from: from which byte.
    fn slowly(slow: &PikeVM, hay: &[u8], from: usize) -> Option<(usize, usize)> {
        let (mut cache, mut caps) = (slow.create_cache(), slow.create_captures());
        places(hay, from).find_map(|start| {
            slow.search(&mut cache, &Input::new(hay).range(start..hay.len()).anchored(Anchored::Yes), &mut caps);
            caps.get_match().map(|found| (found.start(), found.end()))
        })
    }

    /// Each pattern goes through the way made for it (text, a set, a first byte, an anchor); all have to find the same as the slow way.
    #[test]
    fn every_way_finds_the_leftmost_longest_match() {
        let patterns = [
            "a",
            "ab",
            "é",
            "^ab",
            "ab$",
            "^ab$",
            "^",
            "$",
            "^$",
            "[ab]",
            "[ab]+",
            "a+",
            "[^ab]",
            "[^ab]+",
            ".",
            ".+",
            ".*",
            "[0-9]+",
            "[é]",
            "[a-é]+",
            "[^é]",
            "x*",
            "(a|ab)(c|bcd)*",
            "a|ab|abc",
            "(ab)+",
            "b.*",
            " .*",
            "a?b",
            "\\<a",
            "b\\>",
            "\\ba",
            "\\Ba",
            "(^|b)a",
            "a($|b)",
            "[[:space:]]+",
            "ab{2,3}",
            "(a*)(b*)",
            "é|b+",
            "[^[:alpha:]]",
            "c$|^a",
        ];
        let texts: [&[u8]; 16] = [
            b"",
            b"a",
            b"b",
            b"ab",
            b"abab ab",
            b"xxabxx",
            b"aab12 b3",
            b"ab\nab\n",
            "éaéb é".as_bytes(),
            "語ab語".as_bytes(),
            b"\xffab\xc3",
            b"abbb abb ab",
            b"  a  b  ",
            b"abcbcd",
            b"zzzzzzzza",
            b"\xc3\xa9\xa9a",
        ];
        for (icase, multiline) in [(false, false), (true, false), (false, true)] {
            for pattern in patterns {
                let parsed = || parse_sed(pattern, Syntax::Extended, icase, multiline, Chars::Utf8).expect(pattern);
                let all = PikeVM::config().match_kind(MatchKind::All);
                let slow = PikeVM::builder().configure(all).build_from_nfa(Longest::nfa(&parsed().hir).expect(pattern)).expect(pattern);
                let mut quick = Regex::new(parsed(), pattern.into(), icase, multiline).expect(pattern);
                for hay in texts {
                    let told = || format!("{pattern:?} in {:?}, icase {icase}, multiline {multiline}", hay.escape_ascii().to_string());
                    for from in places(hay, 0) {
                        let want = slowly(&slow, hay, from);
                        assert_eq!(quick.find(hay, from).expect(pattern), want, "{} from {from}", told());
                        let mut regs = Vec::new();
                        assert_eq!(quick.search(hay, from, true, &mut regs).expect(pattern), want.is_some(), "{} from {from}", told());
                        assert_eq!(regs.first().copied().flatten(), want, "{} from {from}", told());
                    }
                    let want = slowly(&slow, hay, 0).is_some();
                    assert_eq!(quick.is_match(hay), want, "{}", told());
                    for _ in 0..=OFTEN {
                        assert_eq!(quick.fits(hay), want, "{}", told());
                    }
                }
            }
        }
    }

    /// Places in a text.
    type Places = &'static [(usize, usize)];

    /// Where bytes that are not UTF-8 match, as GNU sed 4.9 and grep 3.11 answer: patterns, each with its places in a UTF-8 locale and in the `C` one.
    /// The text is `x`, a byte that is no character, `y`, `é`, `€` and `z`.
    #[test]
    fn bytes_match_as_gnu_matches_them() {
        let text = b"x\xe9y\xc3\xa9\xe2\x82\xacz";
        let each: Places = &[(0, 1), (1, 2), (2, 3), (3, 4), (4, 5), (5, 6), (6, 7), (7, 8), (8, 9)];
        let cases: [(&[u8], Places, Places); 12] = [
            (b"\xe9", &[(1, 2)], &[(1, 2)]),
            (b"\xc3", &[(3, 4)], &[(3, 4)]),
            (b"\xa9", &[(4, 5)], &[(4, 5)]),
            ("é".as_bytes(), &[(3, 5)], &[(3, 5)]),
            (b".", &[(0, 1), (2, 3), (3, 5), (5, 8), (8, 9)], each),
            (b"[\xe9]", &[], &[(1, 2)]),
            (b"[\x80-\xff]", &[(3, 5)], &[(1, 2), (3, 4), (4, 5), (5, 6), (6, 7), (7, 8)]),
            ("[é]".as_bytes(), &[(3, 5)], &[(3, 4), (4, 5)]),
            (b"[^a-z]", &[(3, 5), (5, 8)], &[(1, 2), (3, 4), (4, 5), (5, 6), (6, 7), (7, 8)]),
            (b"y..", &[(2, 8)], &[(2, 5)]),
            (b"[[:alpha:]]{2}", &[(2, 5)], &[]),
            (b"\\w+", &[(0, 1), (2, 5), (8, 9)], &[(0, 1), (2, 3), (8, 9)]),
        ];
        for (pattern, characters, bytes) in cases {
            for (chars, want) in [(Chars::Utf8, characters), (Chars::Bytes, bytes)] {
                let written = rawbytes::decode(pattern);
                let parsed = parse_sed(&written, Syntax::Extended, false, false, chars).unwrap();
                let regex = automata(&parsed.hir, chars).unwrap();
                let found: Vec<_> = regex.find_iter(text).map(|found| (found.start(), found.end())).collect();
                assert_eq!(found, want, "{written:?} {chars:?}");
            }
        }
        for pattern in ["[\u{10fee0}-é]", "[a-\u{10fee0}\u{10feff}-é]"] {
            assert!(parse_sed(pattern, Syntax::Extended, false, false, Chars::Utf8).is_err(), "{pattern:?}");
        }
    }
}
