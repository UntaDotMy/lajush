//! In-process `grep`: GNU `grep` with nothing started and no fallback.
//!
//! Patterns are GNU basic (`-G`, the default), extended (`-E`) or fixed
//! strings (`-F`), read by [`crate::gnu_regex`] and run by regex-automata,
//! or by [`crate::backtrack`] when one holds a back-reference.
//! Lines are found by searching each block of input as a whole and then
//! finding the line around a match, so a file costs one pass. Input is read
//! in blocks of whole lines, so a pipe's output appears as it comes and an
//! endless writer stops once the answer is known (`-q`, `-m`, `-l`).
//!
//! Options not handled yet (`-P`, and any option not in [`SPEC`]) are
//! errors naming them, before anything is read.

use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError};
use brush_core::commands::{CommandArg, ExecutionContext};
use brush_core::extensions::ShellExtensions;
use brush_core::ExecutionResult;
use regex_automata::nfa::thompson::{self, pikevm, pikevm::PikeVM};
use regex_automata::{Anchored, Input, MatchKind, hybrid, meta};
use regex_syntax::hir::{Hir, Look};
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};

use crate::backtrack::Backtrack;
use crate::builtin_io::{BROKEN_PIPE_STATUS, CHUNK, Failure, describe, os_error_text, read_some};
use crate::getopt::{Item, Spec, scan};
use crate::gnu_regex::{self, Syntax};

/// `grep`'s options.
const SPEC: Spec = Spec {
    flags: "EFGPiyvwxclLqsnhHo",
    valued: "efm",
    optional: &[],
    long: &[
        ("extended-regexp", false),
        ("fixed-strings", false),
        ("basic-regexp", false),
        ("perl-regexp", false),
        ("regexp", true),
        ("file", true),
        ("ignore-case", false),
        ("no-ignore-case", false),
        ("invert-match", false),
        ("word-regexp", false),
        ("line-regexp", false),
        ("count", false),
        ("files-with-matches", false),
        ("files-without-match", false),
        ("quiet", false),
        ("silent", false),
        ("no-messages", false),
        ("line-number", false),
        ("no-filename", false),
        ("with-filename", false),
        ("only-matching", false),
        ("max-count", true),
        ("help", false),
        ("version", false),
    ],
};

/// The name shown for standard input.
const STDIN_NAME: &str = "(standard input)";

/// How patterns are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Basic,
    Extended,
    Fixed,
}

/// What `grep` prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// The selected lines (or, with `-o`, their matches).
    Lines,
    /// `-c`: how many lines each file has selected.
    Count,
    /// `-l`: the files with a selected line.
    FilesWith,
    /// `-L`: the files without one.
    FilesWithout,
    /// `-q`: nothing; the status says whether any line was selected.
    Quiet,
}

/// Where patterns come from, in order.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PatternSource {
    Text(String),
    File(String),
}

/// A parsed `grep` command line.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Options {
    pub kind: Kind,
    pub patterns: Vec<PatternSource>,
    pub ignore_case: bool,
    pub invert: bool,
    pub word: bool,
    pub line: bool,
    pub mode: Mode,
    pub no_messages: bool,
    pub line_number: bool,
    /// `-H` (true) or `-h` (false); otherwise names show for several files.
    pub with_filename: Option<bool>,
    pub only_matching: bool,
    pub max_count: Option<u64>,
    pub files: Vec<String>,
}

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Parsed {
    Run(Options),
    Help,
    Version,
}

/// A command line `grep` cannot run.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ParseError {
    /// Followed by the usage line and a pointer to `--help`.
    Usage(String),
    /// Reported alone.
    Plain(String),
}

/// Reads `grep`'s arguments.
pub(crate) fn parse(args: &[&str]) -> Result<Parsed, ParseError> {
    let mut o = Options {
        kind: Kind::Basic,
        patterns: Vec::new(),
        ignore_case: false,
        invert: false,
        word: false,
        line: false,
        mode: Mode::Lines,
        no_messages: false,
        line_number: false,
        with_filename: None,
        only_matching: false,
        max_count: None,
        files: Vec::new(),
    };
    let mut operands = Vec::new();
    let (mut quiet, mut count) = (false, false);
    for item in scan(args, &SPEC) {
        match item.map_err(ParseError::Usage)? {
            Item::Operand(s) => operands.push(s),
            Item::Short('E', _) | Item::Long("extended-regexp", _) => o.kind = Kind::Extended,
            Item::Short('F', _) | Item::Long("fixed-strings", _) => o.kind = Kind::Fixed,
            Item::Short('G', _) | Item::Long("basic-regexp", _) => o.kind = Kind::Basic,
            Item::Short('P', _) | Item::Long("perl-regexp", _) => {
                return Err(ParseError::Plain("-P (Perl regular expressions) is not supported".into()));
            }
            Item::Short('e', Some(p)) | Item::Long("regexp", Some(p)) => o.patterns.push(PatternSource::Text(p)),
            Item::Short('f', Some(f)) | Item::Long("file", Some(f)) => o.patterns.push(PatternSource::File(f)),
            Item::Short('i' | 'y', _) | Item::Long("ignore-case", _) => o.ignore_case = true,
            Item::Long("no-ignore-case", _) => o.ignore_case = false,
            Item::Short('v', _) | Item::Long("invert-match", _) => o.invert = true,
            Item::Short('w', _) | Item::Long("word-regexp", _) => o.word = true,
            Item::Short('x', _) | Item::Long("line-regexp", _) => o.line = true,
            Item::Short('c', _) | Item::Long("count", _) => count = true,
            Item::Short('l', _) | Item::Long("files-with-matches", _) => o.mode = Mode::FilesWith,
            Item::Short('L', _) | Item::Long("files-without-match", _) => o.mode = Mode::FilesWithout,
            Item::Short('q', _) | Item::Long("quiet" | "silent", _) => quiet = true,
            Item::Short('s', _) | Item::Long("no-messages", _) => o.no_messages = true,
            Item::Short('n', _) | Item::Long("line-number", _) => o.line_number = true,
            Item::Short('h', _) | Item::Long("no-filename", _) => o.with_filename = Some(false),
            Item::Short('H', _) | Item::Long("with-filename", _) => o.with_filename = Some(true),
            Item::Short('o', _) | Item::Long("only-matching", _) => o.only_matching = true,
            Item::Short('m', Some(n)) | Item::Long("max-count", Some(n)) => {
                o.max_count = Some(n.trim().parse().map_err(|_| ParseError::Plain("invalid max count".into()))?);
            }
            Item::Long("help", _) => return Ok(Parsed::Help),
            Item::Long("version", _) => return Ok(Parsed::Version),
            other => unreachable!("{other:?} is in SPEC but not handled"),
        }
    }
    // As in GNU grep: quiet wins over the other output modes, and -l or -L
    // (the last given) over -c, whatever the order.
    if quiet {
        o.mode = Mode::Quiet;
    } else if count && o.mode == Mode::Lines {
        o.mode = Mode::Count;
    }
    let mut operands = operands.into_iter();
    if o.patterns.is_empty() {
        let Some(pattern) = operands.next() else {
            return Err(ParseError::Usage(String::new()));
        };
        o.patterns.push(PatternSource::Text(pattern));
    }
    o.files = operands.collect();
    Ok(Parsed::Run(o))
}

/// The compiled patterns.
pub(crate) struct Matcher {
    re: Engine,
    /// For `-o`: finds the longest match at a start, as POSIX asks (the
    /// regex crate prefers the first alternative).
    longest: Option<Longest>,
}

/// What runs the patterns.
enum Engine {
    Automata(meta::Regex),
    /// For back-references; its matches are already leftmost-longest.
    Backtrack(Backtrack),
}

impl Matcher {
    /// Builds the matcher for `patterns` (each one line); GNU's warnings
    /// about them are added to `warnings`.
    pub(crate) fn new(o: &Options, patterns: &[String], warnings: &mut Vec<String>) -> Result<Matcher, String> {
        let mut branches = Vec::with_capacity(patterns.len());
        let mut backrefs = false;
        for p in patterns {
            let syntax = match o.kind {
                Kind::Fixed => {
                    branches.push(gnu_regex::literal(p, o.ignore_case));
                    continue;
                }
                Kind::Basic => Syntax::Basic,
                Kind::Extended => Syntax::Extended,
            };
            let parsed = gnu_regex::parse(p, syntax, o.ignore_case, warnings)?;
            backrefs |= parsed.backrefs;
            branches.push(parsed.hir);
        }
        let mut hir = if branches.is_empty() { Hir::fail() } else { Hir::alternation(branches) };
        if o.line {
            hir = Hir::concat(vec![Hir::look(Look::StartLF), hir, Hir::look(Look::EndLF)]);
        } else if o.word {
            // GNU's -w: no word character just before or just after.
            hir = Hir::concat(vec![Hir::look(Look::WordStartHalfUnicode), hir, Hir::look(Look::WordEndHalfUnicode)]);
        }
        if backrefs {
            return Ok(Matcher { re: Engine::Backtrack(Backtrack::new(&hir, o.ignore_case)), longest: None });
        }
        let re = Engine::Automata(meta::Regex::builder().build_from_hir(&hir).map_err(|e| e.to_string())?);
        let longest = if o.only_matching && !o.invert {
            let nfa = thompson::Compiler::new().build_from_hir(&hir).map_err(|e| e.to_string())?;
            let config = hybrid::dfa::Config::new().match_kind(MatchKind::All).unicode_word_boundary(true);
            let dfa = hybrid::dfa::DFA::builder().configure(config).build_from_nfa(nfa.clone()).map_err(|e| e.to_string())?;
            let pike = PikeVM::builder()
                .configure(PikeVM::config().match_kind(MatchKind::All))
                .build_from_nfa(nfa)
                .map_err(|e| e.to_string())?;
            Some(Longest { dfa, pike })
        } else {
            None
        };
        Ok(Matcher { re, longest })
    }

    /// The first match in `hay[range]`, as (start, end).
    fn find(&self, hay: &[u8], from: usize, to: usize) -> Option<(usize, usize)> {
        match &self.re {
            Engine::Automata(re) => re.search(&Input::new(hay).range(from..to)).map(|m| (m.start(), m.end())),
            Engine::Backtrack(b) => b.search(hay, from, to).and_then(|slots| slots[0].zip(slots[1])),
        }
    }

    /// Where some match in `hay[range]` ends, the first such place: enough
    /// to find the first line with a match, since none crosses a line end.
    /// One forward scan that stops early, with no search for the start.
    fn first_end(&self, hay: &[u8], from: usize, to: usize) -> Option<usize> {
        match &self.re {
            Engine::Automata(re) => re.search_half(&Input::new(hay).range(from..to).earliest(true)).map(|m| m.offset()),
            Engine::Backtrack(_) => self.find(hay, from, to).map(|(_, end)| end),
        }
    }

    fn is_match(&self, hay: &[u8], from: usize, to: usize) -> bool {
        match &self.re {
            Engine::Automata(re) => re.is_match(Input::new(hay).range(from..to)),
            Engine::Backtrack(_) => self.find(hay, from, to).is_some(),
        }
    }

    /// The end of the longest match starting at `start`, no later than `to`
    /// (`end` is where the first-alternative match ends).
    fn longest_end(&self, cache: &mut Option<LongestCache>, hay: &[u8], start: usize, end: usize, to: usize) -> usize {
        let Some(longest) = &self.longest else { return end };
        let cache = cache.get_or_insert_with(|| LongestCache { dfa: longest.dfa.create_cache(), pike: longest.pike.create_cache() });
        let input = Input::new(hay).range(start..to).anchored(Anchored::Yes);
        let found = match longest.dfa.try_search_fwd(&mut cache.dfa, &input) {
            Ok(m) => m.map(|m| m.offset()),
            // The lazy DFA gives up on Unicode word boundaries next to
            // non-ASCII text; the PikeVM handles them, more slowly.
            Err(_) => longest.pike.find(&mut cache.pike, input.clone()).map(|m| m.end()),
        };
        found.map_or(end, |e| e.max(end))
    }
}

/// Finds the longest match at a start: a lazy DFA, and a PikeVM for what the
/// DFA gives up on.
struct Longest {
    dfa: hybrid::dfa::DFA,
    pike: PikeVM,
}

/// Scratch space for [`Longest`].
struct LongestCache {
    dfa: hybrid::dfa::Cache,
    pike: pikevm::Cache,
}

/// One run of `grep` over its inputs.
struct Search<'a, W: Write> {
    o: &'a Options,
    m: &'a Matcher,
    cache: Option<LongestCache>,
    out: W,
    with_filename: bool,
    /// `-q` found a line: stop everything.
    quit: bool,
}

/// What one input gave.
struct InputResult {
    selected: u64,
}

impl<W: Write> Search<'_, W> {
    /// Searches `input`, named `name` in output; reads no further than the
    /// answer needs.
    fn input(&mut self, input: &mut impl Read, name: &str) -> Result<InputResult, Failure> {
        let mut result = InputResult { selected: 0 };
        if self.o.max_count == Some(0) {
            return Ok(result);
        }
        let mut buf = vec![0u8; CHUNK];
        let mut len = 0;
        // Lines before `buf[0]`, for -n.
        let mut lines_before = 0u64;
        loop {
            if len == buf.len() {
                buf.resize(buf.len() * 2, 0);
            }
            let got = read_some(input, &mut buf[len..])?;
            let eof = got == 0;
            len += got;
            let end = if eof {
                len
            } else {
                match memchr::memrchr(b'\n', &buf[..len]) {
                    Some(at) => at + 1,
                    None => continue,
                }
            };
            if self.block(&buf[..end], name, &mut lines_before, &mut result)? || eof {
                return Ok(result);
            }
            // Pass on what this block found before waiting for more input.
            self.out.flush().map_err(Failure::Write)?;
            buf.copy_within(end..len, 0);
            len -= end;
        }
    }

    /// Searches whole lines; `true` when this input needs no more reading.
    fn block(&mut self, block: &[u8], name: &str, lines_before: &mut u64, result: &mut InputResult) -> Result<bool, Failure> {
        let numbered = self.o.line_number;
        if self.o.invert {
            let mut line_no = *lines_before;
            let mut start = 0;
            while start < block.len() {
                let end = memchr::memchr(b'\n', &block[start..]).map_or(block.len(), |i| start + i);
                line_no += 1;
                if !self.m.is_match(block, start, end) && self.select(block, start, end, line_no, name, result)? {
                    return Ok(true);
                }
                start = end + 1;
            }
            *lines_before = line_no;
            return Ok(false);
        }
        let mut pos = 0;
        let mut counted = 0;
        let mut line_no = *lines_before;
        while pos < block.len() {
            // The line holding a match end `e` (a non-empty match has its
            // last character at e-1, never a line end, so e is in its line).
            let Some(e) = self.m.first_end(block, pos, block.len()) else { break };
            if e == block.len() && block.last() == Some(&b'\n') {
                // An empty match after the last line end: no line there.
                break;
            }
            let start = memchr::memrchr(b'\n', &block[pos..e]).map_or(pos, |i| pos + i + 1);
            let end = memchr::memchr(b'\n', &block[e..]).map_or(block.len(), |i| e + i);
            if numbered {
                line_no += memchr::memchr_iter(b'\n', &block[counted..start]).count() as u64 + 1;
                counted = (end + 1).min(block.len());
            }
            if self.select(block, start, end, line_no, name, result)? {
                return Ok(true);
            }
            pos = end + 1;
        }
        if numbered {
            *lines_before = line_no + memchr::memchr_iter(b'\n', &block[counted..]).count() as u64;
        }
        Ok(false)
    }

    /// Handles a selected line; `true` when this input needs no more reading.
    fn select(&mut self, block: &[u8], start: usize, end: usize, line_no: u64, name: &str, result: &mut InputResult) -> Result<bool, Failure> {
        result.selected += 1;
        match self.o.mode {
            Mode::Quiet => {
                self.quit = true;
                return Ok(true);
            }
            Mode::FilesWith => {
                self.write_name_line(name)?;
                return Ok(true);
            }
            Mode::FilesWithout => return Ok(true),
            Mode::Count => {}
            Mode::Lines if self.o.only_matching => {
                if !self.o.invert {
                    self.print_matches(block, start, end, line_no, name)?;
                }
            }
            Mode::Lines => {
                self.prefix(name, line_no)?;
                self.out.write_all(&block[start..end]).map_err(Failure::Write)?;
                self.out.write_all(b"\n").map_err(Failure::Write)?;
            }
        }
        Ok(self.o.max_count == Some(result.selected))
    }

    /// `-o`: each non-empty match on the line, longest first-starting.
    fn print_matches(&mut self, block: &[u8], start: usize, end: usize, line_no: u64, name: &str) -> Result<(), Failure> {
        let mut at = start;
        while at <= end {
            let Some((s, e)) = self.m.find(block, at, end) else { break };
            // Longest first: the first alternative may match empty where a
            // later one matches more.
            let e = self.m.longest_end(&mut self.cache, block, s, e, end);
            if s == e {
                at = e + char_len(block, e);
                continue;
            }
            self.prefix(name, line_no)?;
            self.out.write_all(&block[s..e]).map_err(Failure::Write)?;
            self.out.write_all(b"\n").map_err(Failure::Write)?;
            at = e;
        }
        Ok(())
    }

    fn prefix(&mut self, name: &str, line_no: u64) -> Result<(), Failure> {
        if self.with_filename {
            write!(self.out, "{name}:").map_err(Failure::Write)?;
        }
        if self.o.line_number {
            write!(self.out, "{line_no}:").map_err(Failure::Write)?;
        }
        Ok(())
    }

    fn write_name_line(&mut self, name: &str) -> Result<(), Failure> {
        writeln!(self.out, "{name}").map_err(Failure::Write)
    }

    /// What follows an input: its count (`-c`) or its name (`-L`).
    fn finish_input(&mut self, name: &str, result: &InputResult) -> Result<(), Failure> {
        match self.o.mode {
            Mode::Count if self.with_filename => writeln!(self.out, "{name}:{}", result.selected).map_err(Failure::Write),
            Mode::Count => writeln!(self.out, "{}", result.selected).map_err(Failure::Write),
            Mode::FilesWithout if result.selected == 0 => self.write_name_line(name),
            _ => Ok(()),
        }
    }
}

/// The length of the character starting at `at` (1 past the end or for a
/// byte that starts none).
fn char_len(hay: &[u8], at: usize) -> usize {
    let len = match hay.get(at) {
        Some(b) if *b >= 0xF0 => 4,
        Some(b) if *b >= 0xE0 => 3,
        Some(b) if *b >= 0xC0 => 2,
        _ => 1,
    };
    len.min(hay.len().saturating_sub(at)).max(1)
}

/// The `grep` builtin.
pub struct Grep {
    args: Vec<CommandArg>,
}

impl ParseArgs for Grep {
    fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(match content_type {
            ContentType::ShortDescription => format!("{name} - print lines that match patterns\n"),
            _ => String::new(),
        })
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.into_args() })
    }
}

const USAGE_LINE: &str = "Usage: grep [OPTION]... PATTERNS [FILE]...";

const HELP: &str = "Usage: grep [OPTION]... PATTERNS [FILE]...
Search for PATTERNS in each FILE.

Pattern selection and interpretation:
  -E, --extended-regexp     PATTERNS are extended regular expressions
  -F, --fixed-strings       PATTERNS are strings
  -G, --basic-regexp        PATTERNS are basic regular expressions
  -e, --regexp=PATTERNS     use PATTERNS for matching
  -f, --file=FILE           take PATTERNS from FILE
  -i, --ignore-case         ignore case distinctions in patterns and data
      --no-ignore-case      do not ignore case distinctions (default)
  -w, --word-regexp         match only whole words
  -x, --line-regexp         match only whole lines

Miscellaneous:
  -s, --no-messages         suppress error messages
  -v, --invert-match        select non-matching lines
      --help                display this help text and exit
      --version             display version information and exit

Output control:
  -m, --max-count=NUM       stop after NUM selected lines
  -n, --line-number         print line number with output lines
  -H, --with-filename       print file name with output lines
  -h, --no-filename         suppress the file name prefix on output
  -o, --only-matching       show only nonempty parts of lines that match
  -q, --quiet, --silent     suppress all normal output
  -L, --files-without-match  print only names of FILEs with no selected lines
  -l, --files-with-matches  print only names of FILEs with selected lines
  -c, --count               print only a count of selected lines per FILE

When FILE is '-', read standard input.  With no FILE, read standard input.
Exit status is 0 if any line is selected, 1 otherwise;
if any error occurs and -q is not given, the exit status is 2.
";

impl<SE: ShellExtensions> Builtin<SE> for Grep {
    type Error = brush_core::Error;

    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let args = crate::builtin_io::arg_texts(&self.args);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let status = match parse(&args) {
            Ok(Parsed::Run(o)) => run(&context, &o),
            Ok(Parsed::Help) => print(&context, HELP),
            Ok(Parsed::Version) => print(&context, &format!("grep (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Err(ParseError::Usage(message)) => {
                let mut err = context.stderr();
                if !message.is_empty() {
                    let _ = writeln!(err, "grep: {message}");
                }
                let _ = writeln!(err, "{USAGE_LINE}\nTry 'grep --help' for more information.");
                2
            }
            Err(ParseError::Plain(message)) => {
                let _ = writeln!(context.stderr(), "grep: {message}");
                2
            }
        };
        Ok(ExecutionResult::new(status))
    }
}

fn print<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, text: &str) -> u8 {
    let mut out = context.stdout();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => 0,
        Err(e) => write_failed(context, &e),
    }
}

/// Runs a parsed command line; returns the status.
fn run<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, o: &Options) -> u8 {
    let complain = |message: &str| {
        let _ = writeln!(context.stderr(), "grep: {message}");
    };
    // Patterns: each source may hold several, one per line.
    let mut patterns = Vec::new();
    for source in &o.patterns {
        match source {
            PatternSource::Text(text) => patterns.extend(text.split('\n').map(String::from)),
            PatternSource::File(name) => {
                let read = if name == "-" {
                    let mut text = String::new();
                    context.stdin().read_to_string(&mut text).map(|_| text)
                } else {
                    std::fs::read_to_string(context.shell.absolute_path(name))
                };
                match read {
                    Ok(text) => patterns.extend(text.lines().map(String::from)),
                    Err(e) => {
                        complain(&format!("{name}: {}", os_error_text(&e)));
                        return 2;
                    }
                }
            }
        }
    }
    // Warnings show only when every pattern is valid, as in GNU grep.
    let mut warnings = Vec::new();
    let matcher = match Matcher::new(o, &patterns, &mut warnings) {
        Ok(m) => m,
        Err(message) => {
            complain(&message);
            return 2;
        }
    };
    for warning in &warnings {
        complain(&format!("warning: {warning}"));
    }
    let files: Vec<&str> = if o.files.is_empty() { vec!["-"] } else { o.files.iter().map(String::as_str).collect() };
    let mut search = Search {
        o,
        m: &matcher,
        cache: None,
        out: BufWriter::with_capacity(CHUNK, context.stdout()),
        with_filename: o.with_filename.unwrap_or(files.len() > 1),
        quit: false,
    };
    let (mut error, mut success) = (false, false);
    for &file in &files {
        let (name, result) = if file == "-" {
            (STDIN_NAME, search.input(&mut context.stdin(), STDIN_NAME))
        } else {
            let path = context.shell.absolute_path(file);
            let opened = match std::fs::metadata(&path) {
                Ok(m) if m.is_dir() => Err("Is a directory".to_string()),
                Ok(_) => File::open(&path).map_err(|e| os_error_text(&e)),
                Err(e) => Err(os_error_text(&e)),
            };
            match opened {
                Ok(mut f) => (file, search.input(&mut f, file)),
                Err(what) => {
                    if !o.no_messages {
                        complain(&format!("{file}: {what}"));
                    }
                    error = true;
                    continue;
                }
            }
        };
        let result = match result {
            Ok(r) => r,
            Err(Failure::Write(e)) => return write_failed(context, &e),
            Err(Failure::Read(e)) => {
                if !o.no_messages {
                    complain(&format!("{name}: {}", os_error_text(&e)));
                }
                error = true;
                continue;
            }
        };
        if search.quit {
            return 0;
        }
        if let Err(Failure::Write(e) | Failure::Read(e)) = search.finish_input(name, &result) {
            return write_failed(context, &e);
        }
        // Success is a selected line, with -L too (GNU grep 3.5 restored
        // this after 3.2-3.4 made it a listed file).
        success |= result.selected > 0;
    }
    if let Err(e) = search.out.flush() {
        return write_failed(context, &e);
    }
    match (error, success) {
        (true, _) => 2,
        (false, true) => 0,
        (false, false) => 1,
    }
}

/// The status for a failed write: quiet when the reader went away (as the
/// other builtins end), otherwise reported.
fn write_failed<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, e: &io::Error) -> u8 {
    if e.kind() == io::ErrorKind::BrokenPipe {
        return BROKEN_PIPE_STATUS;
    }
    let _ = writeln!(context.stderr(), "grep: write error: {}", describe(e));
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(args: &[&str]) -> Options {
        match parse(args) {
            Ok(Parsed::Run(o)) => o,
            other => panic!("{args:?}: {other:?}"),
        }
    }

    #[test]
    fn options_and_patterns() {
        let o = options(&["-inE", "a|b", "f", "g"]);
        assert_eq!((o.kind, o.ignore_case, o.line_number), (Kind::Extended, true, true));
        assert_eq!(o.patterns, [PatternSource::Text("a|b".into())]);
        assert_eq!(o.files, ["f", "g"]);
        let o = options(&["-e", "x", "-fpats", "f"]);
        assert_eq!(o.patterns, [PatternSource::Text("x".into()), PatternSource::File("pats".into())]);
        assert_eq!(o.files, ["f"]);
        assert_eq!(options(&["-c", "-q", "x"]).mode, Mode::Quiet);
        assert_eq!(options(&["-q", "-c", "x"]).mode, Mode::Quiet);
        assert_eq!(options(&["-qc", "x"]).mode, Mode::Quiet);
        let o = options(&["-e", "-q", "f"]);
        assert_eq!((o.mode, o.patterns), (Mode::Lines, vec![PatternSource::Text("-q".into())]));
        assert_eq!(options(&["-m", "3", "x"]).max_count, Some(3));
        assert_eq!(options(&["--max-count=0", "x"]).max_count, Some(0));
        assert_eq!(options(&["x", "-h"]).with_filename, Some(false));
        assert_eq!(options(&["-FG", "x"]).kind, Kind::Basic);
    }

    #[test]
    fn errors() {
        assert_eq!(parse(&[]), Err(ParseError::Usage(String::new())));
        assert_eq!(parse(&["-m", "x", "p"]), Err(ParseError::Plain("invalid max count".into())));
        assert!(matches!(parse(&["-P", "x"]), Err(ParseError::Plain(m)) if m.contains("-P")));
        assert_eq!(parse(&["-A", "1", "x"]), Err(ParseError::Usage("invalid option -- 'A'".into())));
    }

    /// Runs a search over `input` with `args`; returns the output.
    fn grep(args: &[&str], input: &[u8]) -> String {
        let o = options(args);
        let patterns: Vec<String> = o
            .patterns
            .iter()
            .flat_map(|p| match p {
                PatternSource::Text(t) => t.split('\n').map(String::from).collect::<Vec<_>>(),
                PatternSource::File(_) => unreachable!(),
            })
            .collect();
        let m = Matcher::new(&o, &patterns, &mut Vec::new()).unwrap();
        let mut s = Search { o: &o, m: &m, cache: None, out: Vec::new(), with_filename: false, quit: false };
        let r = s.input(&mut &input[..], "-").ok().unwrap();
        s.finish_input("-", &r).ok().unwrap();
        String::from_utf8(s.out).unwrap()
    }

    #[test]
    fn lines_numbers_and_matches() {
        let text = b"one\ntwo\nthree\n\nfour";
        assert_eq!(grep(&["o"], text), "one\ntwo\nfour\n");
        assert_eq!(grep(&["-n", "o"], text), "1:one\n2:two\n5:four\n");
        assert_eq!(grep(&["-vn", "o"], text), "3:three\n4:\n");
        assert_eq!(grep(&["-c", ""], text), "5\n");
        assert_eq!(grep(&["-n", "^$"], text), "4:\n");
        assert_eq!(grep(&["-n", "r$"], text), "5:four\n");
        assert_eq!(grep(&["-o", "[eo]"], text), "o\ne\no\ne\ne\no\n");
        assert_eq!(grep(&["-on", "e*"], b"xee\ny"), "1:ee\n");
        assert_eq!(grep(&["-oE", "a|ab|abc"], b"abcd"), "abc\n");
        assert_eq!(grep(&["-m", "2", "o"], text), "one\ntwo\n");
        assert_eq!(grep(&["-cm", "2", "o"], text), "2\n");
    }

    /// Lines longer than a read, and line numbers across reads.
    #[test]
    fn long_lines_and_many_reads() {
        let mut text = Vec::new();
        for i in 0..50_000 {
            text.extend_from_slice(format!("line {i}\n").as_bytes());
        }
        text.extend(std::iter::repeat_n(b'x', 3 * CHUNK));
        text.extend_from_slice(b"needle\nlast\n");
        assert_eq!(grep(&["-n", "^line 49999$"], &text), "50000:line 49999\n");
        assert_eq!(grep(&["-c", "needle"], &text), "1\n");
        assert_eq!(grep(&["-n", "last"], &text), "50002:last\n");
    }
}
