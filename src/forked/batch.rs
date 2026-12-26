//! `lajush run_batch` on Linux: each command has its shell in a copy of this process, as the one of `lajush run` has, and this process hears all of them from one thread.
//! What a command left running goes on until the batch ends, and what it writes is read until then, so that it does not end for want of a reader.

use std::io;
use std::time::{Duration, Instant};

use super::{FIRST_CHUNK, Forked, News, Parent, Task, end_all, end_command, over, wait_for};
use crate::config::Config;
use crate::mcp::{BatchArgs, Slot, exited_zero, next_ready};
use crate::output::Room;
use crate::pool::{PATIENCE, steady};
use crate::session::{Outcome, Status, Taken, death_status_at};

/// One command while it runs.
struct Running {
    /// Which of the batch it is.
    place: usize,
    forked: Forked,
    taken: Taken,
    /// Whether its shell is gone without a word.
    is_gone: bool,
    /// Whether it wrote something when nobody read the reply any more.
    is_unread: bool,
}

/// A batch while it runs.
struct Batch<'a> {
    args: &'a BatchArgs,
    config: &'a Config,
    room: Room,
    parent: Parent,
    running: Vec<Running>,
    /// Commands that are over but left something that runs.
    lingering: Vec<Forked>,
    /// Shells that have left nothing and end by themselves.
    leaving: Vec<libc::pid_t>,
    slots: Vec<Slot>,
    outcomes: Vec<Option<Outcome>>,
    /// How many may run at once: at first as many as [`steady`] says, and all that may once none of them has ended for [`PATIENCE`].
    allowed: usize,
    /// When a command ended last.
    ended: Instant,
}

/// Runs a batch, and returns how each command went and where it got to, once nothing of the batch is left. The calling thread is the only one of this process, and holds no lock.
/// @param args: the commands. @param config: the settings they run under. @param room: how much of each stream is shown. @param most: how many may run at once.
pub(crate) fn run(args: &BatchArgs, config: &Config, room: Room, most: usize) -> (Vec<Option<Outcome>>, Vec<Slot>) {
    let count = args.commands.len();
    let mut batch = Batch {
        args,
        config,
        room,
        parent: Parent::new(),
        running: Vec::new(),
        lingering: Vec::new(),
        leaving: Vec::new(),
        slots: vec![Slot::Waiting; count],
        outcomes: (0..count).map(|_| None).collect(),
        allowed: most.min(steady()),
        ended: Instant::now(),
    };
    let mut chunk = vec![0; FIRST_CHUNK];
    loop {
        batch.start_ready();
        if batch.running.is_empty() {
            break;
        }
        batch.hear(most, &mut chunk);
        batch.settle(&mut chunk);
    }
    batch.leaving.iter().for_each(|&shell| wait_for(shell));
    batch.lingering.iter_mut().for_each(|forked| forked.dismiss(&mut batch.parent));
    end_all(&batch.parent.others);
    (batch.outcomes, batch.slots)
}

impl Batch<'_> {
    /// Starts the commands that may run now. One that cannot be started has ended, and others may have waited for that.
    fn start_ready(&mut self) {
        while self.running.len() < self.allowed {
            let Some(Some(place)) = next_ready(&mut self.slots, self.args) else { return };
            let taken = Taken::new(self.config, self.room);
            match self.start(place) {
                Ok(forked) => {
                    self.parent.know(&forked);
                    self.running.push(Running { place, forked, taken, is_gone: false, is_unread: false });
                }
                Err(None) => {
                    self.slots[place] = Slot::Waiting;
                    self.allowed = self.running.len();
                }
                Err(Some(message)) => self.note(place, taken.outcome(Status::Error(message), Duration::ZERO)),
            }
        }
    }

    /// Starts one command, or says why it cannot run; nothing if it can once another one has ended. @param place: which.
    fn start(&self, place: usize) -> Result<Forked, Option<String>> {
        let task = Task { command: &self.args.commands[place], cwd: self.args.cwd.as_deref(), has_input: false };
        if let Some(message) = crate::single_process::too_long(task.cwd, task.command, self.config.frame_limit) {
            return Err(Some(message));
        }
        let timeout = self.args.timeout.unwrap_or(self.config.timeout).get();
        let others = self.running.iter().map(|one| &one.forked).chain(&self.lingering);
        Forked::start(&task, self.config, timeout, &self.parent, others).map_err(|error| {
            let is_busy = matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::OutOfMemory)
                || error.raw_os_error() == Some(libc::EMFILE);
            (!is_busy || self.running.is_empty()).then(|| format!("cannot start the shell: {error}"))
        })
    }

    /// Waits until something is heard of a command, or it is time to look at one or to start more, and takes the output. @param most: how many may run at once. @param chunk: holds what is read.
    fn hear(&mut self, most: usize, chunk: &mut Vec<u8>) {
        let more = (self.allowed < most && self.slots.contains(&Slot::Waiting)).then(|| self.ended + PATIENCE);
        let until = self.running.iter().map(|one| one.forked.until).chain(more).min();
        let mut asked: Vec<_> = self.running.iter().map(|one| &one.forked).chain(&self.lingering).flat_map(Forked::asked).collect();
        let now = Instant::now();
        match self.parent.wait(&mut asked, until.map_or(PATIENCE, |until| until.saturating_duration_since(now))) {
            Ok(true) => {
                let (running, lingering) = asked.split_at(self.running.len() * super::PIPES);
                for (one, answers) in self.running.iter_mut().zip(running.as_chunks::<{ super::PIPES }>().0) {
                    let Running { taken, is_unread, .. } = one;
                    let news = one.forked.hear(&mut self.parent, answers, chunk, &mut |stream, bytes| {
                        taken.push(stream, bytes);
                        *is_unread |= crate::patient::is_unread();
                    });
                    one.is_gone = !matches!(news, Ok(News::Some));
                }
                for (forked, answers) in self.lingering.iter_mut().zip(lingering.as_chunks::<{ super::PIPES }>().0) {
                    let _ = forked.hear(&mut self.parent, answers, chunk, &mut |_, _| {});
                }
            }
            Ok(false) => self.reap(),
            Err(_) => self.running.iter_mut().for_each(|one| one.is_gone = true),
        }
        for Running { forked, taken, is_gone, .. } in &mut self.running {
            let news = forked.look_at_program(&mut self.parent, chunk, &mut |stream, bytes| taken.push(stream, bytes));
            *is_gone |= news == News::Gone;
        }
        if more.is_some_and(|more| Instant::now() >= more) {
            self.allowed = most;
        }
    }

    /// Takes the ends of processes that are over: all but the shells of commands that run, whose numbers are to stay theirs.
    fn reap(&mut self) {
        let Self { parent, running, lingering, leaving, .. } = self;
        parent.reap(|pid| {
            if running.iter().any(|one| one.forked.shell == pid) {
                return true;
            }
            leaving.retain(|&shell| shell != pid);
            for forked in lingering.iter_mut().filter(|forked| forked.shell == pid) {
                forked.shell = 0;
            }
            false
        });
    }

    /// Takes down the commands that have ended. @param chunk: holds what is read.
    fn settle(&mut self, chunk: &mut [u8]) {
        let running = std::mem::take(&mut self.running);
        let shells = running.iter().map(|one| &one.forked).chain(&self.lingering).map(|forked| forked.shell);
        let shells: Vec<_> = shells.chain(self.leaving.iter().copied()).collect();
        for mut one in running {
            let status = if one.is_gone {
                Some(death_status_at(Instant::now(), one.forked.deadline, false))
            } else if one.is_unread {
                Some(Status::Cancelled)
            } else {
                one.forked.ended(&self.parent.others, |forked| {
                    forked.has_company(&self.parent, |pid| pid != forked.shell && shells.contains(&pid))
                })
            };
            match status {
                Some(status) => self.finish(one, status, chunk),
                None => self.running.push(one),
            }
        }
    }

    /// Takes down a command that has ended, and ends what is left of one that was stopped or lost its shell.
    /// @param one: the command. @param status: how it ended. @param chunk: holds what is read.
    fn finish(&mut self, one: Running, status: Status, chunk: &mut [u8]) {
        let Running { place, mut forked, mut taken, .. } = one;
        let has_left = matches!(status, Status::Background { .. });
        if has_left || status == Status::WorkerDied {
            forked.catch_up(chunk, &mut |stream, bytes| taken.push(stream, bytes));
        }
        let elapsed = forked.start.elapsed();
        let is_waited_for = forked.guard == Some(forked.shell);
        if !has_left {
            forked.dismiss(&mut self.parent);
        }
        if has_left {
            self.lingering.push(forked);
        } else if matches!(status, Status::Done { .. }) {
            if !is_waited_for {
                self.let_leave(forked.shell);
            }
        } else {
            end_command(&self.parent.others, forked.shell);
        }
        self.note(place, taken.outcome(status, elapsed));
    }

    /// Takes the end of a shell that ends by itself, now or later. @param shell: the shell.
    fn let_leave(&mut self, shell: libc::pid_t) {
        if over(libc::P_PID, shell.cast_unsigned(), libc::WNOHANG).is_some() {
            wait_for(shell);
        } else {
            self.leaving.push(shell);
        }
    }

    /// Writes down how a command went. @param place: which. @param outcome: how.
    fn note(&mut self, place: usize, outcome: Outcome) {
        self.slots[place] = if exited_zero(&outcome.status) { Slot::Ok } else { Slot::Failed };
        self.outcomes[place] = Some(outcome);
        self.ended = Instant::now();
    }
}
