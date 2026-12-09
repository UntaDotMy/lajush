//! A GNU regular expression matched as POSIX asks: the leftmost-longest
//! match, as `sed` finds it.

use regex_automata::nfa::thompson::{self, pikevm, pikevm::PikeVM};
use regex_automata::util::captures::Captures;
use regex_automata::{Anchored, Input, MatchKind, hybrid, meta};
use regex_syntax::hir::Hir;

use crate::backtrack::Backtrack;
use crate::gnu_regex;

/// A compiled regular expression.
pub(crate) struct Regex {
    /// The pattern as GNU keeps it (after its text conversions), and its
    /// flags, for `sed --debug`.
    pub(crate) source: Vec<u8>,
    pub(crate) icase: bool,
    pub(crate) multiline: bool,
    hir: Hir,
    groups: usize,
    engine: Engine,
}

/// What runs a pattern.
enum Engine {
    Automata {
        meta: meta::Regex,
        /// Built when a substitution first needs it.
        longest: Option<Box<Longest>>,
    },
    /// For a pattern with a back-reference.
    Backtrack(Backtrack),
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

impl Regex {
    pub(crate) fn new(parsed: gnu_regex::Parsed, source: Vec<u8>, icase: bool, multiline: bool) -> Result<Regex, String> {
        let engine = if parsed.backrefs {
            Engine::Backtrack(Backtrack::new(&parsed.hir, icase))
        } else {
            Engine::Automata { meta: meta::Regex::builder().build_from_hir(&parsed.hir).map_err(|e| e.to_string())?, longest: None }
        };
        Ok(Regex { source, icase, multiline, hir: parsed.hir, groups: parsed.groups as usize, engine })
    }

    pub(crate) fn is_match(&self, hay: &[u8]) -> bool {
        match &self.engine {
            Engine::Automata { meta, .. } => meta.is_match(hay),
            Engine::Backtrack(b) => b.search(hay, 0, hay.len()).is_some(),
        }
    }

    /// The leftmost-longest match at or after `from`, into `regs` (group 0
    /// first; every group when `groups`). False with no match.
    pub(crate) fn search(&mut self, hay: &[u8], from: usize, groups: bool, regs: &mut Vec<Option<(usize, usize)>>) -> Result<bool, String> {
        let count = if groups { self.groups + 1 } else { 1 };
        let (meta, longest) = match &mut self.engine {
            Engine::Automata { meta, longest } => (meta, longest),
            Engine::Backtrack(b) => {
                let Some(slots) = b.search(hay, from, hay.len()) else { return Ok(false) };
                regs.clear();
                regs.extend((0..count).map(|g| slots.get(2 * g).copied().flatten().zip(slots.get(2 * g + 1).copied().flatten())));
                return Ok(true);
            }
        };
        let Some(m) = meta.search(&Input::new(hay).range(from..hay.len())) else { return Ok(false) };
        if longest.is_none() {
            let nfa = thompson::Compiler::new().build_from_hir(&self.hir).map_err(|e| e.to_string())?;
            let config = hybrid::dfa::Config::new().match_kind(MatchKind::All).unicode_word_boundary(true);
            let dfa = hybrid::dfa::DFA::builder().configure(config).build_from_nfa(nfa.clone()).map_err(|e| e.to_string())?;
            let pike = PikeVM::builder()
                .configure(PikeVM::config().match_kind(MatchKind::All))
                .build_from_nfa(nfa)
                .map_err(|e| e.to_string())?;
            let (dfa_cache, pike_cache, caps) = (dfa.create_cache(), pike.create_cache(), pike.create_captures());
            *longest = Some(Box::new(Longest { dfa, dfa_cache, pike, pike_cache, caps }));
        }
        let longest = longest.as_mut().expect("built above");
        let input = Input::new(hay).range(m.start()..hay.len()).anchored(Anchored::Yes);
        regs.clear();
        let dfa_end = if groups { Err(()) } else { longest.dfa.try_search_fwd(&mut longest.dfa_cache, &input).map_err(drop) };
        match dfa_end {
            Ok(end) => regs.push(Some((m.start(), end.map_or(m.end(), |e| e.offset()).max(m.end())))),
            Err(()) => {
                longest.pike.search(&mut longest.pike_cache, &input, &mut longest.caps);
                if !longest.caps.is_match() {
                    regs.push(Some((m.start(), m.end())));
                } else {
                    regs.extend((0..count).map(|i| longest.caps.get_group(i).map(|s| (s.start, s.end))));
                }
            }
        }
        Ok(true)
    }
}
