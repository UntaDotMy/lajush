//! Input that's read no further than it's asked for: whatever runs next may want the rest.

use std::collections::{BTreeMap, VecDeque};
use std::io::{ErrorKind, Read};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Poll, Waker};
use std::time::{Duration, Instant};

use crate::{openfiles::OpenFile, rawbytes, signals::Signals, sys};

/// How much of a file is read at once.
const BLOCK: usize = 4096;

/// How much of a line is read first: most are shorter.
const SHORT: usize = 512;

/// The longest line that [`with_line`] gives.
const LONG: usize = 1 << 16;

/// What looking ahead takes, one at a time: those that read the same input beside each other each
/// get whole lines then.
static AHEAD: Mutex<Option<Ahead>> = Mutex::new(None);

/// What [`with_line`] and [`Input`] look ahead with.
#[derive(Default)]
struct Ahead {
    peeker: sys::poll::Peeker,
    bytes: Vec<u8>,
}

/// What some input is, as far as looking ahead in it goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    /// A file: what's read of it too much is given back by setting its position back.
    Regular,
    /// A pipe: there may be a way to look at what is in it.
    Pipe,
    /// Anything else.
    Other,
}

/// Takes a line of some input if all of it is there already, and work is found to do with it.
/// Returns what comes of the work, or nothing if there's no such line or work, with nothing taken.
///
/// # Arguments
///
/// * `file` - The input.
/// * `work` - Is given the line, without its newline.
pub fn with_line<T>(file: &OpenFile, work: impl FnOnce(&[u8]) -> Option<T>) -> Option<T> {
    let kind = sys::poll::kind_of(file);
    if kind == InputKind::Other {
        return None;
    }
    let mut ahead = AHEAD.lock().unwrap_or_else(PoisonError::into_inner);
    let done = ahead.get_or_insert_default().line(file, kind, work);
    drop(ahead);
    done
}

impl Ahead {
    /// Takes a line, as [`with_line`] does.
    ///
    /// # Arguments
    ///
    /// * `file` - The input.
    /// * `kind` - What it is.
    /// * `work` - Is given the line, without its newline.
    fn line<T>(
        &mut self,
        file: &OpenFile,
        kind: InputKind,
        work: impl FnOnce(&[u8]) -> Option<T>,
    ) -> Option<T> {
        if self.bytes.is_empty() {
            self.bytes.resize(LONG, 0);
        }
        if kind == InputKind::Pipe {
            let count = sys::poll::peek(&mut self.peeker, file, &mut self.bytes)?;
            let line = line_of(&self.bytes, 0, count)?;
            let done = work(self.bytes.get(..line)?)?;
            take(file, &mut self.bytes, line + 1);
            return Some(done);
        }

        let mut input = file.clone();
        let mut count = 0;
        let line = loop {
            let end = if count == 0 { SHORT } else { LONG };
            let read = self.bytes.get_mut(count..end).map(|rest| input.read(rest));
            let Some(Ok(read @ 1..)) = read else {
                break None;
            };
            count += read;
            if let Some(line) = line_of(&self.bytes, count - read, count) {
                break Some(line);
            }
        };
        let done = line.and_then(|line| work(self.bytes.get(..line)?));
        let taken = line.filter(|_| done.is_some()).map_or(0, |line| line + 1);
        // It was read from there just now: there's no reason for that to fail.
        let _ = sys::poll::step_back(file, count - taken);
        done
    }
}

/// Reads some input a line at a time, and nothing of the line after it: of a program that a shell
/// gets through a pipe the rest may be for its commands to read.
pub(crate) struct Lines {
    file: OpenFile,
    kind: InputKind,
    peeker: sys::poll::Peeker,
    /// Whether all that was in the pipe has been taken: more is waited for then, and not looked for.
    is_drained: bool,
}

impl Lines {
    /// Creates a reader.
    ///
    /// # Arguments
    ///
    /// * `file` - The input.
    pub(crate) fn new(file: OpenFile) -> Self {
        Self {
            kind: sys::poll::kind_of(&file),
            peeker: sys::poll::Peeker::default(),
            file,
            is_drained: false,
        }
    }
}

impl Read for Lines {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        let room = into.len().min(SHORT);
        let into = into.get_mut(..room).unwrap_or_default();
        if self.kind == InputKind::Regular {
            let count = self.file.read(into)?;
            let taken = line_of(into, 0, count).map_or(count, |line| line + 1);
            sys::poll::step_back(&self.file, count - taken)?;
            return Ok(taken);
        }
        let mut most = room.min(1);
        if self.kind == InputKind::Pipe
            && !std::mem::take(&mut self.is_drained)
            && let Some(count @ 1..) = sys::poll::peek(&mut self.peeker, &self.file, into)
        {
            most = line_of(into, 0, count).map_or(count, |line| line + 1);
            self.is_drained = most == count && count < room;
        }
        self.file.read(into.get_mut(..most).unwrap_or_default())
    }
}

/// Finds the end of a line.
///
/// # Arguments
///
/// * `bytes` - Where it is.
/// * `from` - Where it can be, as there is none before that.
/// * `to` - Where the bytes end.
fn line_of(bytes: &[u8], from: usize, to: usize) -> Option<usize> {
    let end = memchr::memchr(b'\n', bytes.get(from..to)?)?;
    Some(from + end)
}

/// Takes from a pipe what has been looked at.
///
/// # Arguments
///
/// * `file` - The pipe.
/// * `bytes` - Gets it once more.
/// * `count` - How much it is.
fn take(file: &OpenFile, bytes: &mut [u8], count: usize) {
    let mut input = file.clone();
    let mut left = count;
    while left > 0
        && let Some(rest) = bytes.get_mut(..left)
    {
        match input.read(rest) {
            Ok(0) => break,
            Ok(read) => left -= read,
            Err(err) if err.kind() == ErrorKind::Interrupted => (),
            Err(_) => break,
        }
    }
}

/// How long to wait for input before looking around: whether a signal came, and whether whoever
/// runs the command has given it up.
const PATIENCE: Duration = Duration::from_millis(20);

/// How much longer each waits for every one that waits: thousands that looked around as often as
/// one does would have the processor to themselves.
const PATIENCE_EACH: Duration = Duration::from_micros(50);

/// How many wait for input now.
static WAITING: AtomicU32 = AtomicU32::new(0);

/// Waits for input as long as those that wait have patience for, and returns whether it came.
///
/// # Arguments
///
/// * `file` - What the input comes from.
/// * `left` - The time there is, if it's limited.
fn wait_a_while(file: &OpenFile, left: Option<Duration>) -> std::io::Result<bool> {
    let others = WAITING.fetch_add(1, Ordering::Relaxed);
    let patience = PATIENCE.max(PATIENCE_EACH.saturating_mul(others));
    let came = sys::poll::poll_for_input(file, left.map_or(patience, |left| left.min(patience)));
    WAITING.fetch_sub(1, Ordering::Relaxed);
    came
}

/// What comes next in some input.
pub enum Next {
    /// A byte.
    Byte(u8),
    /// The end.
    End,
    /// Nothing came in time.
    TimedOut,
    /// A signal came that the shell hasn't acted on yet. Reading can go on after that.
    Signal,
}

/// Those that wait for some input, by what it is, first come first served.
///
/// Whatever comes wakes everybody that looks out for it, so only the first does. The others wait
/// until the one before them has read or given up: thousands can wait for the lines of one pipe.
static QUEUES: Mutex<BTreeMap<usize, Queue>> = Mutex::new(BTreeMap::new());

/// Tickets of those that wait for the same input, with what wakes them.
type Queue = VecDeque<(u64, Option<Waker>)>;

/// A place in one of the [`QUEUES`], until it's dropped.
struct Turn {
    /// Which queue it's in.
    queue: usize,
    /// Tells it from others: those that came later have higher ones.
    ticket: u64,
}

impl Turn {
    /// Takes the last place in the queue for some input.
    ///
    /// # Arguments
    ///
    /// * `file` - What the input comes from.
    fn new(file: &OpenFile) -> Self {
        static TICKETS: AtomicU64 = AtomicU64::new(0);

        let queue = file.address();
        let mut queues = QUEUES.lock().unwrap_or_else(PoisonError::into_inner);
        let ticket = TICKETS.fetch_add(1, Ordering::Relaxed);
        queues.entry(queue).or_default().push_back((ticket, None));
        drop(queues);
        Self { queue, ticket }
    }

    /// Waits until it's the first in its queue.
    async fn comes(&self) {
        std::future::poll_fn(|cx| {
            let mut queues = QUEUES.lock().unwrap_or_else(PoisonError::into_inner);
            let queue = queues.get_mut(&self.queue);
            let place = queue.as_ref().map_or(Ok(0), |queue| {
                queue.binary_search_by_key(&self.ticket, |(ticket, _)| *ticket)
            });
            let ahead_of_it = place.unwrap_or(0);
            let own = queue.and_then(|queue| queue.get_mut(ahead_of_it));
            if ahead_of_it > 0
                && let Some((_, waker)) = own
            {
                *waker = Some(cx.waker().clone());
            }
            drop(queues);
            if ahead_of_it > 0 {
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        })
        .await;
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut queues = QUEUES.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(queue) = queues.get_mut(&self.queue) else {
            return;
        };
        let place = queue.binary_search_by_key(&self.ticket, |(ticket, _)| *ticket);
        if let Ok(place) = place {
            queue.remove(place);
        }
        let next = queue.front_mut().filter(|_| place == Ok(0));
        let next = next.and_then(|(_, waker)| waker.take());
        if queue.is_empty() {
            queues.remove(&self.queue);
        }
        drop(queues);
        if let Some(next) = next {
            next.wake();
        }
    }
}

/// Where the bytes come from.
enum Source {
    /// A file: what's read of it too much is given back by setting its position back.
    File,
    /// A pipe, a socket or a terminal, with the place among those that wait for it.
    Waiting(Option<Turn>),
    /// Anything else, which has its bytes at once or says that it hasn't.
    Ready,
}

/// Input that's read a byte at a time.
pub struct Input {
    file: OpenFile,
    source: Source,
    signals: Arc<Signals>,
    deadline: Option<Instant>,
    /// What has been read of the source and not been asked for yet.
    ahead: Vec<u8>,
    /// Where in `ahead` the next byte is.
    next: usize,
    /// How many bytes were read since anything else had a chance to run.
    busy: usize,
    takes_all: bool,
    /// The byte that whoever asks reads no further than, if there is one.
    last: Option<u8>,
}

impl Input {
    /// Returns the input a file holds.
    ///
    /// # Arguments
    ///
    /// * `file` - The file.
    /// * `signals` - The signals of the shell that reads.
    /// * `timeout` - How long to wait for all of the input, if not for ever.
    pub fn new(file: OpenFile, signals: Arc<Signals>, timeout: Option<Duration>) -> Self {
        let source = match &file {
            OpenFile::Stream(_) => Source::Ready,
            file if sys::poll::kind_of(file) == InputKind::Regular => Source::File,
            file if sys::poll::may_wait(file) => Source::Waiting(None),
            _ => Source::Ready,
        };
        Self {
            file,
            source,
            signals,
            // A deadline too far off to represent is no deadline at all.
            deadline: timeout.and_then(|timeout| Instant::now().checked_add(timeout)),
            ahead: vec![],
            next: 0,
            busy: 0,
            takes_all: false,
            last: None,
        }
    }

    /// Has the input read in larger pieces, for whoever asks for all of it.
    #[must_use]
    pub const fn taking_all(mut self) -> Self {
        self.takes_all = true;
        self
    }

    /// Has the input looked through for a byte that whoever asks reads no further than: what is
    /// there up to that one is read at once.
    ///
    /// # Arguments
    ///
    /// * `last` - The byte, if there is one.
    #[must_use]
    pub const fn ending_with(mut self, last: Option<u8>) -> Self {
        self.last = last;
        self
    }

    /// Takes what has been read already, up to a byte and with it. That may be nothing.
    ///
    /// # Arguments
    ///
    /// * `last` - The byte to take no more than up to.
    pub fn at_hand(&mut self, last: u8) -> &[u8] {
        let from = self.next;
        let rest = self.ahead.get(from..).unwrap_or_default();
        self.next += memchr::memchr(last, rest).map_or(rest.len(), |end| end + 1);
        self.ahead.get(from..self.next).unwrap_or_default()
    }

    /// Returns what has been read already, up to the last of a byte and with it, and takes nothing.
    /// It's only given if it is text that needs no stand-ins, without NUL bytes that end nothing.
    ///
    /// # Arguments
    ///
    /// * `last` - The byte.
    pub fn text_at_hand(&self, last: u8) -> Option<&str> {
        let rest = self.ahead.get(self.next..)?;
        let whole = rest.get(..=memchr::memrchr(last, rest)?)?;
        let is_plain = last == 0 || memchr::memchr(0, whole).is_none();
        rawbytes::plain(whole).filter(|_| is_plain)
    }

    /// Takes some of what has been read already.
    ///
    /// # Arguments
    ///
    /// * `count` - How many bytes.
    pub fn take(&mut self, count: usize) {
        self.next = self.ahead.len().min(self.next + count);
    }

    /// Takes what has been read already, as far as it's wanted. That may be nothing.
    ///
    /// # Arguments
    ///
    /// * `most` - The most to take.
    /// * `is_wanted` - Whether a byte is wanted.
    pub fn at_hand_while(&mut self, most: usize, is_wanted: impl Fn(u8) -> bool) -> &[u8] {
        let from = self.next;
        let rest = self.ahead.get(from..).unwrap_or_default();
        let wanted = rest.iter().take(most).take_while(|byte| is_wanted(**byte));
        self.next += wanted.count();
        self.ahead.get(from..self.next).unwrap_or_default()
    }

    /// Returns whether there's something to read at once, be it the end.
    pub fn is_ready(&self) -> bool {
        sys::poll::poll_for_input(&self.file, Duration::ZERO).unwrap_or(false)
    }

    /// Returns what comes next, once it has come.
    pub async fn next(&mut self) -> std::io::Result<Next> {
        if let Some(byte) = self.ahead.get(self.next) {
            self.next += 1;
            return Ok(Next::Byte(*byte));
        }
        let next = self.read().await;
        // Whoever gets it may have others read the same input before it goes on.
        if let Source::Waiting(turn) = &mut self.source {
            *turn = None;
        }
        next
    }

    /// Reads on, once there's something to read, and returns the first of it.
    async fn read(&mut self) -> std::io::Result<Next> {
        let block = if self.takes_all { LONG } else { BLOCK };
        loop {
            // Others get their turn now and then, and whoever runs this can end it there.
            if self.busy >= block {
                self.busy = 0;
                tokio::task::yield_now().await;
            }
            if self.signals.has_pending() {
                return Ok(Next::Signal);
            }
            if self
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                return Ok(Next::TimedOut);
            }

            self.next = 0;
            let read = match self.source {
                Source::File => self.read_some(block),
                Source::Ready => self.read_some(1),
                Source::Waiting(_) => {
                    let most = if self.takes_all { LONG } else { 1 };
                    take_what_is_there(&self.file, self.last, most, &mut self.ahead)
                }
            };
            match read {
                Ok(count) => {
                    self.busy += count;
                    self.next = count.min(1);
                    return Ok(self
                        .ahead
                        .first()
                        .map_or(Next::End, |byte| Next::Byte(*byte)));
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => (),
                // There's nothing yet, but there may be.
                Err(err) if err.kind() == ErrorKind::WouldBlock => self.wait().await?,
                Err(err) => return Err(err),
            }
        }
    }

    /// Reads some bytes, and returns how many came.
    ///
    /// # Arguments
    ///
    /// * `most` - The most there may be.
    fn read_some(&mut self, most: usize) -> std::io::Result<usize> {
        self.ahead.resize(most, 0);
        let read = self.file.read(&mut self.ahead);
        self.ahead.truncate(*read.as_ref().unwrap_or(&0));
        read
    }

    /// Waits a while for something to read, a signal or the deadline: whichever comes first.
    async fn wait(&mut self) -> std::io::Result<()> {
        let Source::Waiting(turn) = &mut self.source else {
            // Let whoever writes it run.
            tokio::task::yield_now().await;
            return Ok(());
        };
        let turn = turn.get_or_insert_with(|| Turn::new(&self.file));
        let deadline = self.deadline;
        let too_late = async {
            match deadline {
                Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            () = turn.comes() => (),
            () = self.signals.tells_something() => return Ok(()),
            () = too_late => return Ok(()),
        }
        let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
        if !wait_a_while(&self.file, left)? {
            tokio::task::yield_now().await;
        }
        Ok(())
    }
}

impl Drop for Input {
    /// Gives back what was read of a file and not asked for.
    fn drop(&mut self) {
        if matches!(self.source, Source::File) {
            let _ = sys::poll::step_back(&self.file, self.ahead.len() - self.next);
        }
    }
}

/// Takes what there is to read, and returns how much that is: nothing if the input has ended. Says
/// that it would have to wait if there's nothing yet.
///
/// # Arguments
///
/// * `file` - The pipe, socket or terminal.
/// * `last` - The byte to take no more than up to, if there is one: what's there of a pipe is
///   looked through for it.
/// * `most` - How much may be taken otherwise.
/// * `into` - Gets what was taken.
fn take_what_is_there(
    file: &OpenFile,
    last: Option<u8>,
    most: usize,
    into: &mut Vec<u8>,
) -> std::io::Result<usize> {
    let mut ahead = AHEAD.lock().unwrap_or_else(PoisonError::into_inner);
    let mut most = most;
    into.resize(most.max(BLOCK), 0);
    if let Some(last) = last {
        let peeker = &mut ahead.get_or_insert_default().peeker;
        if let Some(count @ 1..) = sys::poll::peek(peeker, file, into) {
            let end = into
                .get(..count)
                .and_then(|there| memchr::memchr(last, there));
            most = end.map_or(count, |end| end + 1);
        }
    }
    into.truncate(most);
    let read = sys::poll::read_at_once(file, into);
    drop(ahead);
    into.truncate(*read.as_ref().unwrap_or(&0));
    read
}

#[cfg(test)]
#[allow(clippy::panic_in_result_fn, reason = "assertions in a fallible test")]
mod tests {
    use std::io::{Seek as _, Write as _};

    use super::*;

    /// The bytes that come before anything else does.
    async fn bytes(input: &mut Input, most: usize) -> std::io::Result<Vec<u8>> {
        let mut bytes = vec![];
        while bytes.len() < most
            && let Next::Byte(byte) = input.next().await?
        {
            bytes.push(byte);
        }
        Ok(bytes)
    }

    #[tokio::test]
    async fn a_file_is_left_where_the_reading_ended() -> std::io::Result<()> {
        let mut file = tempfile::tempfile()?;
        file.write_all(b"one\ntwo\nthree\n")?;
        file.rewind()?;

        let mut input = Input::new(file.try_clone()?.into(), Arc::default(), None);
        assert_eq!(bytes(&mut input, 4).await?, b"one\n");
        drop(input);

        let mut rest = String::new();
        file.read_to_string(&mut rest)?;
        assert_eq!(rest, "two\nthree\n");
        Ok(())
    }

    #[tokio::test]
    async fn what_was_read_already_is_taken_a_line_at_a_time() -> std::io::Result<()> {
        let mut file = tempfile::tempfile()?;
        file.write_all(b"one\n\ntwo")?;
        file.rewind()?;

        let mut input = Input::new(file.into(), Arc::default(), None).taking_all();
        assert_eq!(input.at_hand(b'\n'), b"");
        assert_eq!(bytes(&mut input, 1).await?, b"o");
        assert_eq!(input.at_hand(b'\n'), b"ne\n");
        assert_eq!(input.at_hand(b'\n'), b"\n");
        assert_eq!(input.at_hand(b'\n'), b"two");
        assert_eq!(input.at_hand(b'\n'), b"");
        assert!(matches!(input.next().await?, Next::End));
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[tokio::test]
    async fn no_more_of_a_pipe_is_taken_than_asked_for() -> std::io::Result<()> {
        let (reader, mut writer) = std::io::pipe()?;
        writer.write_all(b"abcdef")?;
        drop(writer);

        let mut rest = reader.try_clone()?;
        let mut input = Input::new(reader.into(), Arc::default(), None);
        assert_eq!(bytes(&mut input, 2).await?, b"ab");
        drop(input);

        let mut text = String::new();
        rest.read_to_string(&mut text)?;
        assert_eq!(text, "cdef");
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn nothing_is_read_of_the_line_after() -> std::io::Result<()> {
        let mut file = tempfile::tempfile()?;
        file.write_all(b"one\n\ntwo")?;
        file.rewind()?;
        let (reader, mut writer) = std::io::pipe()?;
        writer.write_all(b"one\n\ntwo")?;
        drop(writer);

        for (input, mut rest) in [
            (file.try_clone()?.into(), OpenFile::from(file)),
            (reader.try_clone()?.into(), OpenFile::from(reader)),
        ] {
            let mut lines = Lines::new(input);
            let mut line = vec![];
            while !line.ends_with(b"\n") {
                let mut some = [0; 16];
                let count = lines.read(&mut some)?;
                line.extend_from_slice(some.get(..count).unwrap_or_default());
            }
            assert_eq!(line, b"one\n");
            let mut text = String::new();
            rest.read_to_string(&mut text)?;
            assert_eq!(text, "\ntwo");
            assert_eq!(lines.read(&mut [0; 16])?, 0);
        }
        Ok(())
    }

    #[test]
    fn a_line_is_taken_only_if_there_is_work_to_do_with_it() -> std::io::Result<()> {
        let mut file = tempfile::tempfile()?;
        let long = "x".repeat(SHORT * 3);
        write!(file, "one\n{long}\n\nend")?;
        file.rewind()?;
        let input: OpenFile = file.try_clone()?.into();

        let text = |line: &[u8]| Some(String::from_utf8_lossy(line).into_owned());
        assert_eq!(with_line(&input, |_| None::<()>), None);
        assert_eq!(with_line(&input, text).as_deref(), Some("one"));
        assert_eq!(with_line(&input, text), Some(long));
        assert_eq!(with_line(&input, text).as_deref(), Some(""));
        // The end of the input isn't that of a line.
        assert_eq!(with_line(&input, text), None);

        let mut rest = String::new();
        file.read_to_string(&mut rest)?;
        assert_eq!(rest, "end");
        Ok(())
    }

    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn a_line_of_a_pipe_is_looked_at_before_it_is_taken() -> std::io::Result<()> {
        let (reader, mut writer) = std::io::pipe()?;
        writer.write_all(b"one\ntwo\nth")?;
        let mut rest = reader.try_clone()?;
        let input: OpenFile = reader.into();

        let text = |line: &[u8]| Some(String::from_utf8_lossy(line).into_owned());
        assert_eq!(with_line(&input, |_| None::<()>), None);
        assert_eq!(with_line(&input, text).as_deref(), Some("one"));
        assert_eq!(with_line(&input, text).as_deref(), Some("two"));
        assert_eq!(with_line(&input, text), None);

        writer.write_all(b"ree\n")?;
        drop(writer);
        let mut text = String::new();
        rest.read_to_string(&mut text)?;
        assert_eq!(text, "three\n");
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[tokio::test]
    async fn no_more_is_taken_than_up_to_the_last_byte_asked_for() -> std::io::Result<()> {
        let (reader, mut writer) = std::io::pipe()?;
        writer.write_all(b"ab\ncd")?;
        drop(writer);

        let mut rest = reader.try_clone()?;
        let mut input = Input::new(reader.into(), Arc::default(), None).ending_with(Some(b'\n'));
        assert_eq!(bytes(&mut input, 3).await?, b"ab\n");
        drop(input);

        let mut text = String::new();
        rest.read_to_string(&mut text)?;
        assert_eq!(text, "cd");
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[tokio::test]
    async fn waiting_ends_in_time_and_for_a_signal() -> std::io::Result<()> {
        let (reader, writer) = std::io::pipe()?;
        let signals = Arc::<Signals>::default();
        let short = Some(Duration::from_millis(50));
        let mut input = Input::new(reader.try_clone()?.into(), Arc::clone(&signals), short);
        assert!(matches!(input.next().await?, Next::TimedOut));

        let mut input = Input::new(reader.into(), Arc::clone(&signals), None);
        signals.send(crate::traps::TrapSignal::Signal(
            sys::signal::Signal::SIGTERM,
        ));
        assert!(matches!(input.next().await?, Next::Signal));
        drop(writer);
        Ok(())
    }
}
