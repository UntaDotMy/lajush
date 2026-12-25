//! Where the results of a search come together: several threads search, and what they find is written in the order of the files.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::mem::take;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use brush_core::commands::ExecutionContext;
use brush_core::extensions::ShellExtensions;
use brush_core::openfiles::{OpenFile, OpenFiles};
use termcolor::{Ansi, ColorSpec, WriteColor};

use crate::patient::{Patient, is_left};
use crate::stop::Watched;

/// So much is put together before it is written, unless the results have waited long enough.
const PIECE: usize = 1 << 15;
/// How long results wait for more: the first not at all, as whoever reads them may want no others, those after them for this time, and then twice as long each time, up to [`SOON`].
const FIRST: Duration = Duration::from_micros(10);
const SOON: Duration = Duration::from_millis(20);
/// A thread with this much from one file waits for the file's turn.
const LARGE: usize = 1 << 22;
/// Threads wait while the results of files whose turn has not come take up this much.
const HELD: usize = 1 << 26;
/// A thread hands in the results of so many files together, or what it has after so long: the threads would wait for each other over every small file.
const SHEETS: usize = 16;
const KEPT: Duration = Duration::from_millis(1);
/// How often a thread looks whether anybody still reads the results: what comes next may be a long way off.
const LOOK: Duration = Duration::from_micros(100);
/// The room of results is used again if it is no larger, and so many times: to take it from the allocator in one thread and give it back in another has threads wait too.
const ROOM: usize = 1 << 16;
const ROOMS: usize = 64;

/// What came of one file.
#[derive(Default)]
pub(crate) struct Sheet {
    pub(crate) bytes: Vec<u8>,
    pub(crate) message: Option<String>,
    /// Whether there is a group of lines, be it empty: what stands between two files is for these.
    pub(crate) has_group: bool,
    /// The status of the command, if this file is its last.
    pub(crate) ends: Option<u8>,
    /// So many files behind this one have nothing to show.
    pub(crate) silent: usize,
}

impl Sheet {
    /// Whether nothing came of the file.
    const fn is_silent(&self) -> bool {
        self.bytes.is_empty() && self.message.is_none() && !self.has_group && self.ends.is_none()
    }
}

/// Where the results go.
pub(crate) struct Outlet {
    out: Patient<Box<dyn Write + Send>>,
    /// The same, to ask whether anybody reads it; nothing for a command that goes on without.
    asked: Option<OpenFile>,
}

impl Outlet {
    /// The standard output of a command. @param context: the command. @param block: as [`Patient`] has it: what the program puts together, if it is to go on when its reader has left.
    pub(crate) fn of<SE: ShellExtensions>(context: &ExecutionContext<'_, SE>, block: Option<u64>) -> Self {
        let out = Patient::new(Box::new(Watched(context.stdout())) as _, block);
        let asked = if out.is_patient() { None } else { context.try_fd(OpenFiles::STDOUT_FD) };
        Self { out, asked }
    }
}

struct State {
    out: Patient<Box<dyn Write + Send>>,
    err: Box<dyn Write + Send>,
    pending: Vec<u8>,
    written: Instant,
    /// How long results wait now.
    gap: Duration,
    /// The number of the file whose turn it is, and what waits for a later one.
    turn: usize,
    ready: BTreeMap<usize, Sheet>,
    held: usize,
    rooms: Vec<Vec<u8>>,
    /// So many threads wait for the turn to move on.
    waiting: usize,
    /// Whether anything was printed, and whether that was of the file whose turn it is.
    printed: bool,
    begun: bool,
    failed: Option<io::Error>,
    ended: Option<u8>,
}

/// See the module.
pub(crate) struct Desk {
    state: Mutex<State>,
    moved: Condvar,
    /// The command, whose name is before its messages.
    name: &'static str,
    /// What stands between the results of two files.
    between: Option<Vec<u8>>,
    at_once: bool,
    /// The output, to ask whether anybody reads it.
    asked: Option<OpenFile>,
    /// Whether nobody wants more results.
    over: AtomicBool,
    /// Whether more than [`HELD`] waits.
    is_full: AtomicBool,
    /// Whether results wait that would be written before [`KEPT`] is over, were it not for the files before them.
    is_urgent: AtomicBool,
    /// Whether results are written sooner than after [`KEPT`], as the first are.
    is_early: AtomicBool,
    /// Whether any results were handed in.
    has_begun: AtomicBool,
}

impl Desk {
    /// @param name: the command. @param out: where results go. @param err: where messages go. @param between: what stands between the results of two files.
    /// @param at_once: whether nothing waits for more.
    pub(crate) fn new(name: &'static str, out: Outlet, err: impl Write + Send + 'static, between: Option<Vec<u8>>, at_once: bool) -> Self {
        let state = State {
            out: out.out,
            err: Box::new(err),
            pending: Vec::new(),
            written: Instant::now(),
            gap: Duration::ZERO,
            turn: 0,
            ready: BTreeMap::new(),
            held: 0,
            rooms: Vec::new(),
            waiting: 0,
            printed: false,
            begun: false,
            failed: None,
            ended: None,
        };
        Self {
            state: Mutex::new(state),
            moved: Condvar::new(),
            name,
            between,
            at_once,
            asked: out.asked,
            over: AtomicBool::new(false),
            is_full: AtomicBool::new(false),
            is_urgent: AtomicBool::new(false),
            is_early: AtomicBool::new(true),
            has_begun: AtomicBool::new(false),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether nobody wants more results.
    pub(crate) fn is_over(&self) -> bool {
        self.over.load(Ordering::Relaxed)
    }

    /// Lets every thread stop.
    pub(crate) fn end(&self) {
        let state = self.state();
        self.over.store(true, Ordering::Relaxed);
        drop(state);
        self.moved.notify_all();
    }

    /// Ends the command if nobody reads its results any more.
    fn look(&self) {
        if self.asked.as_ref().is_some_and(is_left) {
            self.state().failed.get_or_insert_with(|| io::ErrorKind::BrokenPipe.into());
            self.end();
        }
    }

    /// Waits until the turn has moved on. @param state: the desk's.
    fn wait<'a>(&self, mut state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        state.waiting += 1;
        let mut state = self.moved.wait(state).unwrap_or_else(PoisonError::into_inner);
        state.waiting -= 1;
        state
    }

    /// Waits until there is room for the results of one more file. @param number: that of the file.
    fn wait_for_room(&self, number: usize) {
        let mut state = self.state();
        while state.held > HELD && state.turn != number && !self.is_over() {
            state = self.wait(state);
        }
    }

    /// Writes the first part of a file's results, or waits for its turn if they are many. @param number: that of the file. @param bytes: the results so far. @param now: whether they are not to wait for more.
    fn hand_in_part(&self, number: usize, bytes: &mut Vec<u8>, now: bool) -> io::Result<()> {
        let mut state = self.state();
        while bytes.len() >= LARGE && state.turn != number && !self.is_over() {
            state = self.wait(state);
        }
        if self.is_over() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if state.turn == number {
            self.write(&mut state, bytes, false);
            bytes.clear();
            if now {
                self.flush(&mut state);
            }
        }
        Ok(())
    }

    /// Hands in what came of a file. @param number: that of the file. @param sheet: its results.
    pub(crate) fn hand_in(&self, number: usize, sheet: Sheet) {
        self.take_in(&mut self.state(), number, sheet);
    }

    /// @param state: the desk's. @param number: that of a file. @param sheet: its results.
    fn take_in(&self, state: &mut State, number: usize, sheet: Sheet) {
        if state.turn != number {
            state.held += sheet.bytes.len();
            self.is_full.store(state.held > HELD, Ordering::Relaxed);
            self.is_urgent.store(state.held > 0 && state.gap < KEPT, Ordering::Relaxed);
            state.ready.insert(number, sheet);
            return;
        }
        let mut next = Some(sheet);
        while let Some(mut sheet) = next {
            self.write(state, &sheet.bytes, sheet.has_group);
            if let Some(message) = sheet.message.filter(|_| !self.is_over()) {
                self.flush(state);
                let _ = writeln!(state.err, "{}: {message}", self.name);
            }
            if sheet.ends.is_some() && !self.is_over() {
                self.flush(state);
                state.ended = sheet.ends;
                self.over.store(true, Ordering::Relaxed);
            }
            if state.rooms.len() < ROOMS && (1..=ROOM).contains(&sheet.bytes.capacity()) {
                sheet.bytes.clear();
                state.rooms.push(sheet.bytes);
            }
            state.turn += 1 + sheet.silent;
            state.begun = false;
            let turn = state.turn;
            next = state.ready.remove(&turn);
            state.held -= next.as_ref().map_or(0, |sheet| sheet.bytes.len());
        }
        if !state.pending.is_empty() && state.written.elapsed() >= state.gap {
            self.flush(state);
        }
        self.is_full.store(state.held > HELD, Ordering::Relaxed);
        self.is_urgent.store(state.held + state.pending.len() > 0 && state.gap < KEPT, Ordering::Relaxed);
        if state.waiting > 0 {
            self.moved.notify_all();
        }
    }

    /// @param state: the desk's. @param bytes: results of the file whose turn it is. @param has_group: whether they count although there are none.
    fn write(&self, state: &mut State, bytes: &[u8], has_group: bool) {
        if (bytes.is_empty() && !has_group) || self.is_over() {
            return;
        }
        if let Some(between) = &self.between
            && state.printed
            && !state.begun
        {
            state.pending.extend_from_slice(between);
        }
        (state.printed, state.begun) = (true, true);
        state.pending.extend_from_slice(bytes);
        if state.pending.len() >= PIECE || self.at_once || state.written.elapsed() >= state.gap {
            self.flush(state);
        }
    }

    /// @param state: the desk's.
    fn flush(&self, state: &mut State) {
        let bytes = take(&mut state.pending);
        if !bytes.is_empty() && !self.is_over() {
            state.gap = (state.gap * 2).clamp(FIRST, SOON);
            self.is_early.store(state.gap < KEPT, Ordering::Relaxed);
            if let Err(e) = state.out.write_all(&bytes) {
                state.failed = Some(e);
                self.over.store(true, Ordering::Relaxed);
            }
        }
        state.pending = bytes;
        state.pending.clear();
        state.written = Instant::now();
    }

    /// Writes what is left. @returns why nothing more could be written, if so.
    pub(crate) fn close(&self) -> Option<io::Error> {
        let mut state = self.state();
        self.flush(&mut state);
        let state = &mut *state;
        state.failed.take().or_else(|| state.out.end().err())
    }

    /// Whether there are results yet.
    pub(crate) fn has_begun(&self) -> bool {
        self.has_begun.load(Ordering::Relaxed)
    }

    /// The status of the command, if a file ended it.
    pub(crate) fn ended(&self) -> Option<u8> {
        self.state().ended
    }
}

/// The results of the file a thread searches, and of those before it that it did not hand in yet.
pub(crate) struct Page<'a> {
    desk: &'a Desk,
    number: usize,
    bytes: Vec<u8>,
    color: bool,
    sheets: Vec<(usize, Sheet)>,
    kept: usize,
    since: Instant,
    /// When it was last asked whether anybody reads the results.
    looked: Instant,
    rooms: Vec<Vec<u8>>,
}

impl<'a> Page<'a> {
    /// @param desk: where results come together. @param color: whether they have colors.
    pub(crate) fn new(desk: &'a Desk, color: bool) -> Self {
        let now = Instant::now();
        Self { desk, number: 0, bytes: Vec::new(), color, sheets: Vec::new(), kept: 0, since: now, looked: now, rooms: Vec::new() }
    }

    /// Begins with a file, once there is room for its results. @param number: that of the file.
    pub(crate) fn begin(&mut self, number: usize) {
        self.number = number;
        if self.desk.is_full.load(Ordering::Relaxed) {
            self.hand_in();
            self.desk.wait_for_room(number);
        }
    }

    /// Ends a file; the first results of all go to whoever reads them at once. @param sheet: what came of it beside the bytes.
    pub(crate) fn end(&mut self, sheet: Sheet) {
        let room = self.rooms.pop().unwrap_or_default();
        let bytes = std::mem::replace(&mut self.bytes, room);
        self.kept += bytes.len();
        let is_last = sheet.ends.is_some();
        let sheet = Sheet { bytes, ..sheet };
        match self.sheets.last_mut() {
            Some((number, last)) if sheet.is_silent() && *number + last.silent + 1 == self.number => {
                last.silent += 1;
                self.rooms.push(sheet.bytes);
            }
            _ => self.sheets.push((self.number, sheet)),
        }
        let now = Instant::now();
        let is_enough = self.sheets.len() >= SHEETS || self.kept >= PIECE || now.duration_since(self.since) >= KEPT;
        let is_first = self.kept > 0 && self.desk.is_early.load(Ordering::Relaxed);
        if is_last || self.desk.at_once || is_enough || is_first || self.desk.is_urgent.load(Ordering::Relaxed) {
            self.hand_in();
        }
        if self.desk.has_begun.load(Ordering::Relaxed) && now.duration_since(self.looked) >= LOOK {
            self.looked = now;
            self.desk.look();
        }
    }

    /// Hands in what is kept, as a thread does before it waits.
    pub(crate) fn hand_in(&mut self) {
        if !self.sheets.is_empty() {
            let mut state = self.desk.state();
            if self.kept > 0 {
                self.desk.has_begun.store(true, Ordering::Relaxed);
            }
            self.sheets.drain(..).for_each(|(number, sheet)| self.desk.take_in(&mut state, number, sheet));
            let from = state.rooms.len().saturating_sub(SHEETS - self.rooms.len().min(SHEETS));
            self.rooms.extend(state.rooms.drain(from..));
        }
        self.kept = 0;
        self.since = Instant::now();
    }

    /// Hands in the first part of the file's results. @param now: whether they are not to wait for more.
    fn hand_in_part(&mut self, now: bool) -> io::Result<()> {
        self.hand_in();
        self.desk.hand_in_part(self.number, &mut self.bytes, now)
    }
}

impl Write for Page<'_> {
    /// @param buf: more results.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(buf);
        if self.bytes.len() >= PIECE && self.bytes.len() / PIECE != (self.bytes.len() - buf.len()) / PIECE {
            self.hand_in_part(false)?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.bytes.is_empty() { Ok(()) } else { self.hand_in_part(true) }
    }
}

impl WriteColor for Page<'_> {
    fn supports_color(&self) -> bool {
        self.color
    }

    fn supports_hyperlinks(&self) -> bool {
        self.color
    }

    /// @param spec: the color.
    fn set_color(&mut self, spec: &ColorSpec) -> io::Result<()> {
        if self.color { Ansi::new(&mut self.bytes).set_color(spec) } else { Ok(()) }
    }

    /// @param link: where to.
    fn set_hyperlink(&mut self, link: &termcolor::HyperlinkSpec) -> io::Result<()> {
        if self.color { Ansi::new(&mut self.bytes).set_hyperlink(link) } else { Ok(()) }
    }

    fn reset(&mut self) -> io::Result<()> {
        if self.color { Ansi::new(&mut self.bytes).reset() } else { Ok(()) }
    }

    fn is_synchronous(&self) -> bool {
        false
    }
}
