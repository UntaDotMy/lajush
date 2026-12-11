//! A long text read in parts: first a map of its headings with their line
//! numbers, then only the part asked for (`--section`, `--find`,
//! `--query`, `--lines`). `peek FILE` and `fetch URL` show texts this way.
//!
//! Why: in coding agents most tokens go to reading whole files (SWE-Pruner,
//! arXiv 2601.16746, measured reads at 76% of them), and an agent pays for
//! a text again on every later call while it stays in its context. A map
//! and one part cost a fraction of the whole.
//!
//! A text up to [`WHOLE`] bytes is shown whole: its map would save little.

use std::fmt::Write;

/// Texts up to this many bytes are shown whole, longer ones as a map.
pub const WHOLE: usize = 3 * 1024;

/// The most bytes a map's list takes.
const MAP_BYTES: usize = 3 * 1024;

/// How a text's headings are found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// `#` headings, outside fenced code.
    Markdown,
    /// Lines that start an item (`fn`, `struct`, `class`, `def`, …), their
    /// depth from their indentation.
    Code,
}

impl Kind {
    /// The kind for a file name: markdown for `.md` and `.markdown`, code
    /// otherwise.
    pub fn of(name: &str) -> Kind {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".md") || lower.ends_with(".markdown") { Kind::Markdown } else { Kind::Code }
    }
}

/// A heading: its line (from 1), its depth (1 is outermost) and its text.
#[derive(Debug, PartialEq)]
pub struct Heading {
    pub line: usize,
    pub depth: usize,
    pub text: String,
}

/// What part of a text to show.
#[derive(Debug, Default, PartialEq)]
pub struct Ask {
    pub section: Option<String>,
    pub find: Option<String>,
    pub lines: Option<(usize, Option<usize>)>,
    /// The parts most about these words ([`query`]).
    pub query: Option<String>,
    /// All of it, however long.
    pub full: bool,
}

impl Ask {
    /// Whether anything but the default (whole or map) is asked.
    pub fn any(&self) -> bool {
        self.section.is_some() || self.find.is_some() || self.lines.is_some() || self.query.is_some() || self.full
    }

    /// Takes `--section T`, `--find T`, `--lines A-B` or `--full` at
    /// `args[*i]`, moving `i` past it: `Ok(false)` when `args[*i]` is none
    /// of them.
    pub fn take(&mut self, args: &[&str], i: &mut usize) -> Result<bool, String> {
        let a = args[*i];
        let mut value = || -> Result<String, String> {
            let v = args.get(*i + 1).ok_or_else(|| format!("option '{a}' needs a value"))?;
            *i += 2;
            Ok((*v).to_owned())
        };
        match a {
            "--section" => self.section = Some(value()?),
            "--find" => self.find = Some(value()?),
            "--query" => self.query = Some(value()?),
            "--lines" => self.lines = Some(parse_range(&value()?)?),
            "--full" => {
                self.full = true;
                *i += 1;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

/// `A-B`, `A-` or `A`, lines counted from 1.
fn parse_range(text: &str) -> Result<(usize, Option<usize>), String> {
    let bad = || format!("--lines takes A-B, A- or A (lines from 1), not '{text}'");
    let number = |s: &str| s.trim().parse::<usize>().ok().filter(|n| *n > 0);
    match text.split_once('-') {
        Some((a, "")) => Ok((number(a).ok_or_else(bad)?, None)),
        Some((a, b)) => {
            let (a, b) = (number(a).ok_or_else(bad)?, number(b).ok_or_else(bad)?);
            if b < a { Err(bad()) } else { Ok((a, Some(b))) }
        }
        None => {
            let a = number(text).ok_or_else(bad)?;
            Ok((a, Some(a)))
        }
    }
}

/// Words that start an item, after any of [`PREFIXES`].
const ITEMS: &[&str] = &[
    "fn ",
    "struct ",
    "enum ",
    "trait ",
    "impl ",
    "impl<",
    "mod ",
    "macro_rules!",
    "type ",
    "union ",
    "class ",
    "def ",
    "function ",
    "interface ",
    "func ",
    "module ",
    "namespace ",
];

/// Words that may come before an item's word.
const PREFIXES: &[&str] = &[
    "pub ",
    "pub(crate) ",
    "pub(super) ",
    "export ",
    "default ",
    "async ",
    "unsafe ",
    "const ",
    "static ",
    "public ",
    "private ",
    "protected ",
    "abstract ",
    "extern \"C\" ",
];

/// The headings of `text`.
pub fn headings(text: &str, kind: Kind) -> Vec<Heading> {
    let mut found = Vec::new();
    let mut fenced = false;
    for (n, line) in text.lines().enumerate() {
        match kind {
            Kind::Markdown => {
                if line.trim_start().starts_with("```") {
                    fenced = !fenced;
                    continue;
                }
                let hashes = line.bytes().take_while(|b| *b == b'#').count();
                if !fenced && (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
                    found.push(Heading { line: n + 1, depth: hashes, text: line.trim_end().to_owned() });
                }
            }
            Kind::Code => {
                let indent: usize = line.chars().take_while(|c| c.is_whitespace()).map(|c| if c == '\t' { 4 } else { 1 }).sum();
                let mut rest = line.trim_start();
                while let Some(p) = PREFIXES.iter().find(|p| rest.starts_with(**p)) {
                    rest = &rest[p.len()..];
                }
                if indent < 12 && ITEMS.iter().any(|w| rest.starts_with(w)) {
                    let text: String = line.trim().chars().take(100).collect();
                    found.push(Heading { line: n + 1, depth: indent / 4 + 1, text });
                }
            }
        }
    }
    found
}

/// `text` as asked: `Err` says why nothing is shown (no such section, no
/// line found, lines past the end).
pub fn show(text: &str, kind: Kind, ask: &Ask) -> Result<String, String> {
    let lines: Vec<&str> = text.lines().collect();
    if let Some(name) = &ask.section {
        return section(&lines, &headings(text, kind), name);
    }
    if let Some(word) = &ask.find {
        return find(&lines, word);
    }
    if let Some(words) = &ask.query {
        return query(&lines, &headings(text, kind), words);
    }
    if let Some((a, b)) = ask.lines {
        if a > lines.len() {
            return Err(format!("line {a} is past the end ({} lines)", lines.len()));
        }
        let b = b.unwrap_or(lines.len()).min(lines.len());
        return Ok(part(&lines, a, b));
    }
    if ask.full || text.len() <= WHOLE {
        return Ok(text.to_owned());
    }
    Ok(map(&lines, text.len(), &headings(text, kind)))
}

/// Lines `a` to `b` (from 1), after a line saying where they are.
fn part(lines: &[&str], a: usize, b: usize) -> String {
    let mut out = format!("[lines {a}-{b} of {}]\n", lines.len());
    for line in &lines[a - 1..b] {
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// The first heading whose text holds `name` (case ignored), down to the
/// next heading as deep or less.
fn section(lines: &[&str], heads: &[Heading], name: &str) -> Result<String, String> {
    let want = name.to_lowercase();
    let matching: Vec<usize> = (0..heads.len()).filter(|&k| heads[k].text.to_lowercase().contains(&want)).collect();
    let &first = matching.first().ok_or_else(|| format!("no heading holds '{name}'"))?;
    let h = &heads[first];
    let end = heads[first + 1..].iter().find(|n| n.depth <= h.depth).map_or(lines.len(), |n| n.line - 1);
    let mut out = part(lines, h.line, end);
    if matching.len() > 1 {
        let others: Vec<String> = matching[1..].iter().map(|&k| heads[k].line.to_string()).collect();
        let _ = writeln!(out, "[also matched at lines {}]", others.join(", "));
    }
    Ok(out)
}

/// The lines that hold `word` (case ignored), each after its number.
fn find(lines: &[&str], word: &str) -> Result<String, String> {
    let want = word.to_lowercase();
    let mut out = String::new();
    for (n, line) in lines.iter().enumerate() {
        if line.to_lowercase().contains(&want) {
            let _ = writeln!(out, "{}: {line}", n + 1);
        }
    }
    if out.is_empty() { Err(format!("no line holds '{word}'")) } else { Ok(out) }
}

/// The most bytes `--query` shows: the best parts that fit, the best one
/// always.
const QUERY_BYTES: usize = 6 * 1024;

/// The most lines in one part `--query` ranks: a longer block is cut, so
/// one part never fills what is shown.
const PART_LINES: usize = 40;

/// How much more a word counts in the headings a part is under than in its
/// lines: a heading names what the part is about.
const HEADING_WEIGHT: f64 = 2.0;

/// The words of `text` for `--query`: runs of letters and digits, lowercased.
fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase)
}

/// A part of a text for `--query`: lines `first` to `last` (from 1), and
/// the headings it is under, outermost first.
struct Part {
    first: usize,
    last: usize,
    under: String,
}

/// `lines` cut into parts: a heading starts one, a blank line after text
/// ends one, and none is longer than [`PART_LINES`].
fn parts(lines: &[&str], heads: &[Heading]) -> Vec<Part> {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut start: Option<usize> = None;
    let mut text = false;
    let mut next_head = heads.iter().map(|h| h.line).peekable();
    for (k, line) in lines.iter().enumerate() {
        let n = k + 1;
        if next_head.next_if_eq(&n).is_some() {
            if let Some(a) = start {
                spans.push((a, n - 1));
            }
            (start, text) = (Some(n), false);
            continue;
        }
        if line.trim().is_empty() {
            if let (Some(a), true) = (start, text) {
                spans.push((a, n - 1));
                (start, text) = (None, false);
            }
            continue;
        }
        let a = *start.get_or_insert(n);
        text = true;
        if n + 1 - a >= PART_LINES {
            spans.push((a, n));
            (start, text) = (None, false);
        }
    }
    if let Some(a) = start {
        spans.push((a, lines.len()));
    }
    // Each part under the headings at or before its first line.
    let mut stack: Vec<&Heading> = Vec::new();
    let mut h = 0;
    spans
        .into_iter()
        .map(|(first, mut last)| {
            while last > first && lines[last - 1].trim().is_empty() {
                last -= 1;
            }
            while h < heads.len() && heads[h].line <= first {
                while stack.last().is_some_and(|s| s.depth >= heads[h].depth) {
                    stack.pop();
                }
                stack.push(&heads[h]);
                h += 1;
            }
            let under = stack.iter().map(|s| s.text.trim()).collect::<Vec<_>>().join(" > ");
            Part { first, last, under }
        })
        .collect()
}

/// The parts of `lines` most about `asked`, best first, ranked by BM25
/// (the ranking search engines use: a word counts more the rarer it is
/// among the parts, and less in a long part), a word in the headings a
/// part is under counting [`HEADING_WEIGHT`] times. As many as fit in
/// [`QUERY_BYTES`] are shown, each after its lines and headings; the
/// lines of the rest come last.
fn query(lines: &[&str], heads: &[Heading], asked: &str) -> Result<String, String> {
    const K1: f64 = 1.2;
    const B: f64 = 0.75;
    let mut terms: Vec<String> = Vec::new();
    for w in words(asked) {
        if !terms.contains(&w) {
            terms.push(w);
        }
    }
    if terms.is_empty() {
        return Err(format!("no word to look for in '{asked}'"));
    }
    let parts = parts(lines, heads);
    // How often each term is in each part, and each part's length in words.
    let mut counts = vec![vec![0.0f64; terms.len()]; parts.len()];
    let mut lengths = vec![0.0f64; parts.len()];
    for (p, part) in parts.iter().enumerate() {
        for line in &lines[part.first - 1..part.last] {
            for w in words(line) {
                lengths[p] += 1.0;
                if let Some(t) = terms.iter().position(|x| *x == w) {
                    counts[p][t] += 1.0;
                }
            }
        }
        for w in words(&part.under) {
            if let Some(t) = terms.iter().position(|x| *x == w) {
                counts[p][t] += HEADING_WEIGHT;
            }
        }
    }
    let n = parts.len() as f64;
    let average = (lengths.iter().sum::<f64>() / n.max(1.0)).max(1.0);
    let idf: Vec<f64> = (0..terms.len())
        .map(|t| {
            let df = counts.iter().filter(|c| c[t] > 0.0).count() as f64;
            (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
        })
        .collect();
    let mut ranked: Vec<(usize, f64)> = (0..parts.len())
        .map(|p| {
            let norm = K1 * (1.0 - B + B * lengths[p] / average);
            let score = (0..terms.len()).map(|t| idf[t] * counts[p][t] * (K1 + 1.0) / (counts[p][t] + norm)).sum();
            (p, score)
        })
        .filter(|&(_, score)| score > 0.0)
        .collect();
    if ranked.is_empty() {
        return Err(format!("no part holds a word of '{asked}'"));
    }
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut body = String::new();
    let mut shown = 0;
    for &(p, _) in &ranked {
        let part = &parts[p];
        let mut block = format!("[lines {}-{}", part.first, part.last);
        if !part.under.is_empty() {
            let _ = write!(block, ", under {}", part.under);
        }
        block.push_str("]\n");
        for line in &lines[part.first - 1..part.last] {
            block.push_str(line);
            block.push('\n');
        }
        if shown > 0 && body.len() + block.len() > QUERY_BYTES {
            break;
        }
        body.push_str(&block);
        shown += 1;
    }
    let mut out = format!("[{shown} of {} parts hold a word of '{asked}', best first]\n", ranked.len());
    out.push_str(&body);
    if shown < ranked.len() {
        let rest: Vec<String> = ranked[shown..].iter().take(20).map(|&(p, _)| format!("{}-{}", parts[p].first, parts[p].last)).collect();
        let more = if ranked.len() - shown > 20 { ", …" } else { "" };
        let _ = writeln!(out, "[not shown, best first: lines {}{more}; read one with --lines A-B]", rest.join(", "));
    }
    Ok(out)
}

/// The map of a long text: its size, how to read a part, and its headings
/// (the deepest left out until they fit in [`MAP_BYTES`]); with no
/// headings, its first lines.
fn map(lines: &[&str], bytes: usize, heads: &[Heading]) -> String {
    let mut out = format!(
        "[{} lines, {bytes} bytes; read a part with --section TEXT, --find TEXT, --query WORDS or --lines A-B, all of it with --full]\n",
        lines.len()
    );
    if heads.is_empty() {
        let mut used = 0;
        for (n, line) in lines.iter().enumerate() {
            used += line.len() + 1;
            if used > MAP_BYTES {
                let _ = writeln!(out, "[no headings; lines 1-{n} shown]");
                break;
            }
            out.push_str(line);
            out.push('\n');
        }
        return out;
    }
    let deepest = heads.iter().map(|h| h.depth).max().unwrap_or(1);
    let fits = |depth: usize| heads.iter().filter(|h| h.depth <= depth).map(|h| h.text.len() + 8).sum::<usize>() <= MAP_BYTES;
    let depth = (1..=deepest).rev().find(|&d| fits(d)).unwrap_or(1);
    let mut used = 0;
    let shown: Vec<&Heading> = heads.iter().filter(|h| h.depth <= depth).collect();
    for (k, h) in shown.iter().enumerate() {
        let row = format!("{}: {}\n", h.line, h.text);
        used += row.len();
        if used > MAP_BYTES {
            let _ = writeln!(out, "[{} more headings; --find TEXT searches them all]", shown.len() - k);
            break;
        }
        out.push_str(&row);
    }
    if depth < deepest {
        let _ = writeln!(out, "[headings deeper than {depth} left out]");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = "# Title\nintro\n## Install\nstep 1\n```\n# not a heading\n```\n### Linux\napt\n## Use\nrun it\n";

    #[test]
    fn markdown_headings_skip_fenced_code() {
        let h = headings(DOC, Kind::Markdown);
        let got: Vec<(usize, usize)> = h.iter().map(|h| (h.line, h.depth)).collect();
        assert_eq!(got, [(1, 1), (3, 2), (8, 3), (10, 2)]);
    }

    #[test]
    fn code_headings_are_items_with_their_depth() {
        let code =
            "use x;\npub(crate) fn a() {}\nimpl S {\n    pub async fn b(&self) {}\n    let fn_like = 1;\n}\nclass C:\n    def m(self):\n";
        let got: Vec<(usize, usize)> = headings(code, Kind::Code).iter().map(|h| (h.line, h.depth)).collect();
        assert_eq!(got, [(2, 1), (3, 1), (4, 2), (7, 1), (8, 2)]);
    }

    #[test]
    fn a_section_runs_to_the_next_heading_as_deep() {
        let ask = Ask { section: Some("install".into()), ..Ask::default() };
        assert_eq!(
            show(DOC, Kind::Markdown, &ask).unwrap(),
            "[lines 3-9 of 11]\n## Install\nstep 1\n```\n# not a heading\n```\n### Linux\napt\n"
        );
        let ask = Ask { section: Some("nope".into()), ..Ask::default() };
        assert_eq!(show(DOC, Kind::Markdown, &ask), Err("no heading holds 'nope'".into()));
    }

    #[test]
    fn find_and_lines_show_where_they_are() {
        let ask = Ask { find: Some("RUN".into()), ..Ask::default() };
        assert_eq!(show(DOC, Kind::Markdown, &ask).unwrap(), "11: run it\n");
        let ask = Ask { lines: Some((10, None)), ..Ask::default() };
        assert_eq!(show(DOC, Kind::Markdown, &ask).unwrap(), "[lines 10-11 of 11]\n## Use\nrun it\n");
        let ask = Ask { lines: Some((12, None)), ..Ask::default() };
        assert_eq!(show(DOC, Kind::Markdown, &ask), Err("line 12 is past the end (11 lines)".into()));
    }

    #[test]
    fn a_query_shows_the_parts_most_about_its_words_first() {
        // Scores (BM25, k1 1.2, b 0.75): Linux 2.33, Install 0.95, Windows
        // 0.82 (its heading is under Install), Use 0.57 (one word in 14).
        let doc = "# Guide\nintro text\n\n## Install\nget it\n\n### Linux\napt install it on linux\n\n### Windows\nrun the installer\n\n\
                   ## Use\nlinux users run it too, as do all the others who have it\n";
        let ask = Ask { query: Some("Linux install".into()), ..Ask::default() };
        assert_eq!(
            show(doc, Kind::Markdown, &ask).unwrap(),
            "[4 of 4 parts hold a word of 'Linux install', best first]\n\
             [lines 7-8, under # Guide > ## Install > ### Linux]\n### Linux\napt install it on linux\n\
             [lines 4-5, under # Guide > ## Install]\n## Install\nget it\n\
             [lines 10-11, under # Guide > ## Install > ### Windows]\n### Windows\nrun the installer\n\
             [lines 13-14, under # Guide > ## Use]\n## Use\nlinux users run it too, as do all the others who have it\n"
        );
        let ask = Ask { query: Some("nothing".into()), ..Ask::default() };
        assert_eq!(show(doc, Kind::Markdown, &ask), Err("no part holds a word of 'nothing'".into()));
        let ask = Ask { query: Some("--".into()), ..Ask::default() };
        assert_eq!(show(doc, Kind::Markdown, &ask), Err("no word to look for in '--'".into()));
    }

    #[test]
    fn a_query_shows_what_fits_and_where_the_rest_is() {
        // 300 parts of one line each, all holding the word.
        let long: String = (0..300).map(|n| format!("## Item {n}\nthe word {}\n\n", "x".repeat(40))).collect();
        let ask = Ask { query: Some("word".into()), ..Ask::default() };
        let got = show(&long, Kind::Markdown, &ask).unwrap();
        assert!(got.len() < QUERY_BYTES + 400, "{}", got.len());
        let shown = got.matches("\nthe word").count();
        assert!(got.starts_with(&format!("[{shown} of 300 parts hold a word of 'word', best first]\n")), "{got}");
        assert!(got.ends_with(", …; read one with --lines A-B]\n"), "{got}");
        assert!(got.lines().last().unwrap().starts_with(&format!("[not shown, best first: lines {}-{}, ", 3 * shown + 1, 3 * shown + 2)));
    }

    #[test]
    fn a_long_block_is_cut_into_parts() {
        let long: String = (1..=100).map(|n| format!("{n}\n")).collect();
        let lines: Vec<&str> = long.lines().collect();
        let got: Vec<(usize, usize)> = parts(&lines, &[]).iter().map(|p| (p.first, p.last)).collect();
        assert_eq!(got, [(1, 40), (41, 80), (81, 100)]);
    }

    #[test]
    fn ranges_parse_or_say_why_not() {
        assert_eq!(parse_range("3-5"), Ok((3, Some(5))));
        assert_eq!(parse_range("3-"), Ok((3, None)));
        assert_eq!(parse_range("7"), Ok((7, Some(7))));
        for bad in ["0", "5-3", "x", "-4"] {
            assert!(parse_range(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_short_text_is_whole_and_a_long_one_is_a_map() {
        assert_eq!(show(DOC, Kind::Markdown, &Ask::default()).unwrap(), DOC);
        let long: String = (0..400).map(|n| if n % 100 == 0 { format!("## Part {n}\n") } else { format!("line {n} of text\n") }).collect();
        let map = show(&long, Kind::Markdown, &Ask::default()).unwrap();
        assert!(map.starts_with("[400 lines, "), "{map}");
        assert!(map.ends_with("1: ## Part 0\n101: ## Part 100\n201: ## Part 200\n301: ## Part 300\n"), "{map}");
        assert_eq!(show(&long, Kind::Markdown, &Ask { full: true, ..Ask::default() }).unwrap(), long);
    }

    #[test]
    fn a_long_text_without_headings_shows_its_first_lines() {
        let long: String = (0..1000).map(|n| format!("{n}\n")).collect();
        let map = show(&long, Kind::Code, &Ask::default()).unwrap();
        assert!(map.contains("\n0\n1\n2\n"), "{map}");
        assert!(map.lines().last().unwrap().starts_with("[no headings; lines 1-"), "{map}");
        assert!(map.len() < MAP_BYTES + 200);
    }
}
