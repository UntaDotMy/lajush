//! Several threads search for one `grep`: the one that calls finds the files, others help once there are enough, and [`Desk`] puts what they found in the order of the files.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use brush_core::commands::ExecutionContext;
use brush_core::extensions::ShellExtensions;

use super::{Failure, Files, Globs, Matcher, Mode, Options, Said, Search, open_input, write_failed};
use crate::builtin_io::named_stream;
use crate::desk::{Desk, Outlet, Page, Sheet};
use crate::helpers;
use crate::index::{Spot, View};
use crate::input::Source;
use crate::patient::is_status_asked;
use crate::stop::{Here, caught, check};
use crate::text_out::TextOut;

/// So many files, if they are no larger than [`SMALL`] together, are searched by one thread: others cost more than they save.
pub(super) const FEW: usize = 16;
const SMALL: u64 = 1 << 19;
/// Files are given to the others so many at a time, or after [`SOON`]: to wake a thread takes longer than to search a small file.
const BATCH: usize = 16;
const SOON: Duration = Duration::from_millis(1);
/// The caller searches itself while so many batches wait.
const MANY: usize = 1 << 10;
/// And so long at first, one file and then twice as many each time, for who wants no more than the first matches, as `| head` does, has them by then.
const ALONE: Duration = Duration::from_micros(400);
/// Twice as long before `head`, and longer once something was found: the rest of what it wants is then not far, and would only wait for the threads that wake.
const BRIEFLY: Duration = Duration::from_micros(800);
const FOUND: Duration = Duration::from_millis(3);

/// Files to search, and the number of the first of them.
struct Found {
    number: usize,
    files: Files,
}

impl Files {
    /// How many they are.
    fn count(&self) -> usize {
        match self {
            Self::One(..) => 1,
            Self::Some(_, files) => files.len(),
        }
    }

    /// The first of them. @param most: so many at most. @returns the others too, if there are any.
    fn split(self, most: usize) -> (Self, Option<Self>) {
        match self {
            Self::Some(below, files) if files.len() > most => {
                let at = files.start + most;
                (Self::Some(Arc::clone(&below), files.start..at), Some(Self::Some(below, at..files.end)))
            }
            few => (few, None),
        }
    }

    /// Adds up how large they are, until that is more than [`SMALL`]. @param sum: the size of others.
    fn add_size(&self, sum: u64) -> Option<u64> {
        let sum = match self {
            Self::One(path, _) => sum.saturating_add(path.metadata().map_or(0, |data| data.len())),
            Self::Some(below, files) => below.folder.items[files.clone()].iter().fold(sum, |sum, item| sum.saturating_add(item.size)),
        };
        (sum <= SMALL).then_some(sum)
    }
}

/// The files that wait, and whether there will be no more.
#[derive(Default)]
struct Waiting {
    batches: VecDeque<Vec<Found>>,
    /// So many files are in them.
    count: usize,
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
    /// The patterns for those who help, one for each.
    matchers: Mutex<Vec<Matcher>>,
    waiting: Mutex<Waiting>,
    arrived: Condvar,
    error: AtomicBool,
    success: AtomicBool,
}

type Searcher<'a> = Search<'a, TextOut<Page<'a>>>;

impl<'a> Crew<'a> {
    /// What one thread searches with. @param m: the patterns, its own.
    fn searcher<'b>(&'b self, m: &'b Matcher) -> Searcher<'b> {
        Search::new(self.o, m, TextOut::with_capacity(0, Page::new(&self.desk, false)), self.with_filename, self.globs, Said::Kept(None))
    }

    /// Lets files wait. @param batch: the files. @returns how many batches wait now.
    fn add(&self, batch: Vec<Found>) -> usize {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if !batch.is_empty() {
            waiting.count += batch.iter().map(|found| found.files.count()).sum::<usize>();
            waiting.batches.push_back(batch);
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
    fn take(&self, search: &mut Searcher<'_>) -> Option<Vec<Found>> {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if waiting.batches.is_empty() {
            drop(waiting);
            search.out.target().hand_in();
            waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        }
        while waiting.batches.is_empty() && !waiting.is_whole {
            waiting.idle += 1;
            waiting = self.arrived.wait(waiting).unwrap_or_else(PoisonError::into_inner);
            waiting.idle -= 1;
        }
        waiting.batches.pop_front()
    }

    /// Searches one input and hands in what came of it. @param search: this thread's. @param number: the input's place. @param one: searches it. @returns whether to go on.
    fn one<'b>(&self, search: &mut Searcher<'b>, number: usize, one: impl FnOnce(&mut Searcher<'b>) -> Result<(), Failure>) -> bool {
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
    fn clear(&self, search: &mut Searcher<'_>) {
        // @returns the next files, if any wait.
        let next = || self.waiting.lock().unwrap_or_else(PoisonError::into_inner).batches.pop_front();
        while let Some(batch) = next()
            && self.files(search, &batch)
        {}
        search.out.target().hand_in();
    }

    /// Searches files. @param search: this thread's. @param batch: the files. @returns whether to go on.
    fn files(&self, search: &mut Searcher<'_>, batch: &[Found]) -> bool {
        let mut name = String::new();
        batch.iter().all(|found| match &found.files {
            Files::One(path, name) if self.o.recursive.is_some() => {
                self.one(search, found.number, |search| search.opened(Source::open(path), name))
            }
            Files::One(path, name) => self.one(search, found.number, |search| search.operand(path, name)),
            Files::Some(below, files) => {
                let mut items = below.folder.items[files.clone()].iter().zip(found.number..);
                items.all(|(item, number)| self.one(search, number, |search| search.file(below, item, &mut name)))
            }
        })
    }

    /// Searches files as one of those who help. @param here: what the command does.
    fn help(&self, here: &Here) {
        let matcher = self.matchers.lock().unwrap_or_else(PoisonError::into_inner).pop();
        let _before = here.clone().enter();
        if let Some(m) = matcher
            && caught(|| self.work(&mut self.searcher(&m))).is_none()
        {
            self.desk.end();
        }
    }

    /// Searches files until there are no more. @param search: this thread's.
    fn work(&self, search: &mut Searcher<'_>) {
        while let Some(batch) = self.take(search)
            && self.files(search, &batch)
        {}
        search.out.target().hand_in();
    }

    /// Whether what waits is little.
    fn is_small(&self) -> bool {
        let waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.count < 2 || waiting.batches.iter().flatten().try_fold(0, |sum, found| found.files.add_size(sum)).is_some()
    }
}

/// Searches operands, and the folders among them with all below them where that is asked for; returns the status.
/// @param context: the running command. @param o: its options. @param m: the patterns. @param with_filename: whether names are shown. @param globs: what is left out. @param files: the operands; none is the working folder, unnamed. They are there whatever becomes of `grep`, where who writes to a pipe that it reads may have more to do.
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
    let is_input = files.is_some_and(|files| files.iter().any(|file| *file == "-" || named_stream(context, file).is_some()));
    let block = if is_input || is_status_asked(context.shell) { o.block() } else { None };
    let crew = Crew {
        o,
        with_filename,
        globs,
        desk: Desk::new("grep", Outlet::of(context, block), context.stderr(), between, false),
        matchers: Mutex::default(),
        waiting: Mutex::default(),
        arrived: Condvar::new(),
        error: AtomicBool::new(false),
        success: AtomicBool::new(false),
    };
    let next = Cell::new(0);
    // @param count: of so many inputs. @returns the number of the first.
    let number = |count: usize| next.replace(next.get() + count);
    let here = Here::now();
    helpers::with(&|| crew.help(&here), |call| {
        let is_helped = Cell::new(false);
        let help = || {
            if !is_helped.replace(true) {
                let matchers: Vec<_> = (1..crate::walk::threads()).map_while(|_| m.another()).collect();
                let count = matchers.len();
                *crew.matchers.lock().unwrap_or_else(PoisonError::into_inner) = matchers;
                call.help(count);
            }
        };
        let whole = caught(|| {
            let own = RefCell::new(crew.searcher(m));
            let began = Instant::now();
            let (batch, count, given) = (RefCell::new(Vec::new()), Cell::new(0), Cell::new(began));
            let most = Cell::new(1);
            let is_alone = || {
                let while_alone = match (context.shell.is_read_briefly(), crew.desk.has_begun()) {
                    (false, _) => ALONE,
                    (true, false) => BRIEFLY,
                    (true, true) => FOUND,
                };
                began.elapsed() < while_alone
            };
            // @param files: to be searched. @returns whether more are wanted.
            let hand_on = |files: Files| {
                let mut rest = Some(files);
                while let Some(files) = rest {
                    let (files, others) = files.split(most.get() - count.get());
                    rest = others;
                    count.set(count.get() + files.count());
                    batch.borrow_mut().push(Found { number: number(files.count()), files });
                    if count.get() < most.get() && given.get().elapsed() < SOON {
                        continue;
                    }
                    count.set(0);
                    given.set(Instant::now());
                    let waiting = crew.add(batch.take());
                    if !is_helped.get() && is_alone() && crew.is_small() {
                        crew.clear(&mut own.borrow_mut());
                        most.set(BATCH.min(most.get() * 2));
                        continue;
                    }
                    most.set(BATCH);
                    if next.get() > FEW {
                        help();
                    }
                    if waiting > MANY {
                        let own = &mut own.borrow_mut();
                        if let Some(batch) = crew.take(own) {
                            crew.files(own, &batch);
                        }
                    }
                }
                !crew.desk.is_over()
            };
            // @param message: what is wrong with a folder or an operand.
            let complain = |message: &str| crew.desk.hand_in(number(1), Sheet { message: Some(message.to_owned()), ..Sheet::default() });
            let mut walker = Search::new(o, m, io::sink(), with_filename, globs, Said::Written(&complain));
            walker.hand_on = Some(&hand_on);
            let is_found = match files {
                None => {
                    let here = context.absolute_path(".");
                    let view = View::of(&here);
                    walker.walk(&here, "", view.as_ref().map(|(view, id)| (view, *id, Spot::At(&here))), &mut Vec::new()).is_ok()
                }
                Some(files) => files.iter().all(|file| match open_input(context, file) {
                    Some(mut input) => {
                        let own = &mut own.borrow_mut();
                        count.set(0);
                        crew.add(batch.take());
                        crew.clear(own);
                        crew.one(own, number(1), |search| search.waiting_input(&mut input, file))
                    }
                    None if o.recursive.is_none() => hand_on(Files::One(context.absolute_path(file), (*file).to_owned())),
                    None => walker.operand(&context.absolute_path(file), file).is_ok() && !walker.quit,
                }),
            };
            crew.error.fetch_or(walker.error, Ordering::Relaxed);
            crew.add(batch.take());
            crew.finish();
            if is_found && !crew.is_small() {
                help();
            }
            crew.work(&mut own.borrow_mut());
        });
        if whole.is_none() {
            crew.desk.end();
        }
        crew.finish();
    });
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
