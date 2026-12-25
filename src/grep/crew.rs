//! Several threads search for one `grep`: the one that calls finds the files, others help once there are enough, and [`Desk`] puts what they found in the order of the files.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::thread::Scope;
use std::time::{Duration, Instant};

use brush_core::commands::ExecutionContext;
use brush_core::extensions::ShellExtensions;

use super::{Failure, Globs, Matcher, Mode, Options, Said, Search, open_input, write_failed};
use crate::desk::{Desk, Page, Sheet};
use crate::index::{Kept, Spot, View};
use crate::stop::{Here, Watched, caught, check};
use crate::text_out::TextOut;

/// So many files, if they are no larger than [`SMALL`] together, are searched by one thread: others cost more than they save.
pub(super) const FEW: usize = 16;
const SMALL: u64 = 1 << 19;
/// Files are given to the others so many at a time, or after [`SOON`]: to wake a thread takes longer than to search a small file.
const BATCH: usize = 16;
const SOON: Duration = Duration::from_millis(1);
/// The caller searches itself while so many batches wait.
const MANY: usize = 1 << 10;

/// A file to search.
struct Found {
    number: usize,
    path: PathBuf,
    name: String,
    /// What is known of it.
    kept: Option<Kept>,
}

/// The files that wait, and whether there will be no more.
#[derive(Default)]
struct Waiting {
    batches: VecDeque<Vec<Found>>,
    is_whole: bool,
    /// So many threads have nothing to do.
    idle: usize,
}

/// What the threads share.
struct Crew<'a> {
    o: &'a Options,
    with_filename: bool,
    globs: &'a Globs,
    desk: Desk,
    waiting: Mutex<Waiting>,
    arrived: Condvar,
    error: AtomicBool,
    success: AtomicBool,
}

type Searcher<'a> = Search<'a, TextOut<Page<'a>>>;

impl<'a> Crew<'a> {
    /// What one thread searches with. @param m: the patterns, its own.
    fn searcher(&'a self, m: &'a Matcher) -> Searcher<'a> {
        Search::new(self.o, m, TextOut::with_capacity(0, Page::new(&self.desk, false)), self.with_filename, self.globs, Said::Kept(None))
    }

    /// Lets files wait. @param batch: the files, which are taken out. @returns how many batches wait now.
    fn add(&self, batch: &mut Vec<Found>) -> usize {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if !batch.is_empty() {
            waiting.batches.push_back(std::mem::replace(batch, Vec::with_capacity(BATCH)));
            if waiting.idle > 0 {
                self.arrived.notify_one();
            }
        }
        waiting.batches.len()
    }

    /// Says that there are no more files.
    fn finish(&self) {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner).is_whole = true;
        self.arrived.notify_all();
    }

    /// The next files, waiting for them; nothing once there are no more. @param search: this thread's, which keeps nothing back while it waits.
    fn take(&self, search: &mut Searcher<'a>) -> Option<Vec<Found>> {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if waiting.batches.is_empty() {
            drop(waiting);
            search.out.target().hand_in();
            waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        }
        while waiting.batches.is_empty() && !waiting.is_whole {
            waiting.idle += 1;
            waiting = crate::laps::time(7, || self.arrived.wait(waiting).unwrap_or_else(PoisonError::into_inner));
            waiting.idle -= 1;
        }
        waiting.batches.pop_front()
    }

    /// Searches one input and hands in what came of it. @param search: this thread's. @param number: the input's place. @param one: searches it. @returns whether to go on.
    fn one(&self, search: &mut Searcher<'a>, number: usize, one: impl FnOnce(&mut Searcher<'a>) -> Result<(), Failure>) -> bool {
        check();
        search.out.target().begin(number);
        (search.used, search.error, search.success) = (false, false, false);
        let result = one(search);
        let mut sheet = Sheet { has_group: search.used, ..Sheet::default() };
        if let Said::Kept(message) = &mut search.said {
            sheet.message = message.take();
        }
        match result {
            Ok(()) if search.quit => sheet.ends = Some(0),
            Ok(()) => {}
            Err(Failure::Pattern(why)) => (sheet.message, sheet.ends) = (Some(why), Some(2)),
            Err(Failure::Read(_) | Failure::Write(_)) => return false,
        }
        self.error.fetch_or(search.error, Ordering::Relaxed);
        self.success.fetch_or(search.success, Ordering::Relaxed);
        search.out.target().end(sheet);
        !search.quit && !self.desk.is_over()
    }

    /// Searches the files that wait now. @param search: this thread's.
    fn clear(&self, search: &mut Searcher<'a>) {
        // @returns the next files, if any wait.
        let next = || self.waiting.lock().unwrap_or_else(PoisonError::into_inner).batches.pop_front();
        while let Some(batch) = next()
            && self.files(search, &batch)
        {}
        search.out.target().hand_in();
    }

    /// Searches files. @param search: this thread's. @param batch: the files. @returns whether to go on.
    fn files(&self, search: &mut Searcher<'a>, batch: &[Found]) -> bool {
        batch.iter().all(|file| {
            self.one(search, file.number, |search| {
                if self.o.recursive.is_some() {
                    search.file(&file.path, &file.name, file.kept.as_ref())
                } else {
                    search.operand(&file.path, &file.name)
                }
            })
        })
    }

    /// Searches files until there are no more. @param search: this thread's.
    fn work(&self, search: &mut Searcher<'a>) {
        while let Some(batch) = self.take(search)
            && self.files(search, &batch)
        {}
        search.out.target().hand_in();
    }

    /// Whether what waits is little.
    fn is_small(&self) -> bool {
        let waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        // @param sum: so many bytes were counted. @param file: the next.
        let add = |sum: u64, file: &Found| {
            let known = file.kept.as_ref().and_then(Kept::len);
            let sum = sum.saturating_add(known.unwrap_or_else(|| file.path.metadata().map_or(0, |data| data.len())));
            (sum <= SMALL).then_some(sum)
        };
        waiting.batches.iter().map(Vec::len).sum::<usize>() < 2 || waiting.batches.iter().flatten().try_fold(0, add).is_some()
    }
}

/// Lets others help, once. @param scope: where threads live. @param crew: what they share. @param m: the patterns. @param is_helped: whether that was done.
fn help<'scope, 'a: 'scope>(scope: &'scope Scope<'scope, '_>, crew: &'a Crew<'a>, m: &Matcher, is_helped: &Cell<bool>) {
    if is_helped.replace(true) {
        return;
    }
    let here = Here::now();
    for _ in 1..crate::walk::threads() {
        let Some(m) = m.another() else { return };
        let here = here.clone();
        scope.spawn(move || {
            crate::laps::mark("helper");
            let _before = here.enter();
            if caught(|| crew.work(&mut crew.searcher(&m))).is_none() {
                crew.desk.end();
            }
            crate::laps::mark("helped");
        });
    }
    crate::laps::mark("called");
}

/// Searches operands, and the folders among them with all below them where that is asked for; returns the status.
/// @param context: the running command. @param o: its options. @param m: the patterns. @param with_filename: whether names are shown. @param globs: what is left out. @param files: the operands; none is the working folder, unnamed.
pub(super) fn search<SE: ShellExtensions>(
    context: &ExecutionContext<'_, SE>,
    o: &Options,
    m: &Matcher,
    with_filename: bool,
    globs: &Globs,
    files: Option<&[&str]>,
) -> u8 {
    let between = o.group_separator.as_ref().filter(|_| o.mode == Mode::Lines);
    let between = between.map(|text| [text.as_bytes(), b"\n"].concat());
    let crew = Crew {
        o,
        with_filename,
        globs,
        desk: Desk::new("grep", Watched(context.stdout()), context.stderr(), between, false),
        waiting: Mutex::default(),
        arrived: Condvar::new(),
        error: AtomicBool::new(false),
        success: AtomicBool::new(false),
    };
    let (next, is_helped) = (Cell::new(0), Cell::new(false));
    crate::laps::mark("begin");
    let number = || next.replace(next.get() + 1);
    std::thread::scope(|scope| {
        let whole = caught(|| {
            let own = RefCell::new(crew.searcher(m));
            let (batch, given) = (RefCell::new(Vec::new()), Cell::new(Instant::now()));
            // @param path: a file to search. @param name: how it is shown. @param kept: what is known of it. @returns whether more are wanted.
            let hand_on = |path: &Path, name: &str, kept: Option<Kept>| {
                let mut batch = batch.borrow_mut();
                batch.push(Found { number: number(), path: path.to_owned(), name: name.to_owned(), kept });
                if batch.len() < BATCH && given.get().elapsed() < SOON {
                    return true;
                }
                given.set(Instant::now());
                let waiting = crew.add(&mut batch);
                if next.get() > FEW {
                    help(scope, &crew, m, &is_helped);
                }
                if waiting > MANY {
                    let own = &mut own.borrow_mut();
                    if let Some(batch) = crew.take(own) {
                        crew.files(own, &batch);
                    }
                }
                !crew.desk.is_over()
            };
            // @param message: what is wrong with a folder or an operand.
            let complain = |message: &str| crew.desk.hand_in(number(), Sheet { message: Some(message.to_owned()), ..Sheet::default() });
            let mut walker = Search::new(o, m, io::sink(), with_filename, globs, Said::Written(&complain));
            walker.hand_on = Some(&hand_on);
            let is_found = match files {
                None => {
                    let here = context.absolute_path(".");
                    let view = View::of(&here);
                    crate::laps::mark("view");
                    walker.walk(&here, "", view.as_ref().map(|(view, id)| (view, *id, Spot::at(&here))), &mut Vec::new()).is_ok()
                }
                Some(files) => files.iter().all(|file| match open_input(context, file) {
                    Some(mut input) => {
                        let own = &mut own.borrow_mut();
                        crew.add(&mut batch.borrow_mut());
                        crew.clear(own);
                        crew.one(own, number(), |search| search.waiting_input(&mut input, file))
                    }
                    None if o.recursive.is_none() => hand_on(&context.absolute_path(file), file, None),
                    None => walker.operand(&context.absolute_path(file), file).is_ok() && !walker.quit,
                }),
            };
            crew.error.fetch_or(walker.error, Ordering::Relaxed);
            crew.add(&mut batch.borrow_mut());
            crew.finish();
            crate::laps::mark("walked");
            if is_found && !crew.is_small() {
                help(scope, &crew, m, &is_helped);
            }
            crew.work(&mut own.borrow_mut());
            crate::laps::mark("worked");
        });
        if whole.is_none() {
            crew.desk.end();
        }
        crew.finish();
    });
    crate::laps::mark("joined");
    check();
    if let Some(e) = crew.desk.close() {
        return write_failed(context, &e);
    }
    match (crew.desk.ended(), crew.error.into_inner(), crew.success.into_inner()) {
        (Some(status), ..) => status,
        (None, true, _) => 2,
        (None, false, true) => 0,
        (None, false, false) => 1,
    }
}
