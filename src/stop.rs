//! Where a command that is busy inside lajush ends: a time limit, a cancelled call or `kill %1` cannot end a thread from outside, so a command
//! looks for itself, each time it reads or writes and every so often in a loop that does neither, and the shell before each of its commands.

use std::cell::{Cell, RefCell};
use std::io::{self, Read, Write};
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use brush_core::signals::Within;

use crate::background::Work;
use crate::spawner::StopGate;

/// How many turns of a loop go by between two looks.
const TURNS: u32 = 1 << 10;

thread_local! {
    /// What this thread does.
    static HERE: RefCell<Here> = RefCell::default();
    static TURN: Cell<u32> = const { Cell::new(0) };
}

/// What a thread does: the job it is part of, the shell that can be stopped, and the shells whose command this is part of.
#[derive(Clone, Default)]
pub(crate) struct Here {
    pub(crate) work: Option<Arc<Work>>,
    pub(crate) gate: Option<Arc<StopGate>>,
    pub(crate) within: Within,
}

impl Here {
    /// What this thread does.
    pub(crate) fn now() -> Self {
        Self { within: Within::now(), ..HERE.with_borrow(Clone::clone) }
    }

    /// Makes this what the thread does, until the answer is dropped.
    pub(crate) fn enter(self) -> Before {
        let within = self.within.clone().enter();
        Before(HERE.replace(self), within)
    }

    /// Runs a future as what this thread does, until it is over or told to stop; that ends it wherever it waits, before the end of a killed program wakes it into its next command. What a stopped shell gives does not count: a part of it that was stopped first ends the rest with an error.
    /// @param future: the work. @param drive: runs a future on a runtime. @returns nothing where it was told.
    pub(crate) fn run<T>(
        self,
        future: impl Future<Output = T>,
        drive: impl FnOnce(Pin<Box<dyn Future<Output = Option<T>> + '_>>) -> Option<T>,
    ) -> Option<T> {
        let Here { work, gate, within } = self.clone();
        let shell = gate.clone();
        let _before = self.enter();
        let stopped = async {
            match gate {
                Some(gate) => gate.wait().await,
                None => std::future::pending().await,
            }
        };
        let cut = async {
            match work {
                Some(work) => work.cut().await,
                None => std::future::pending().await,
            }
        };
        let whole = async {
            tokio::select! {
                biased;
                () = stopped => None,
                () = cut => None,
                () = within.told() => None,
                output = future => Some(output),
            }
        };
        caught(|| drive(Box::pin(whole))).flatten().filter(|_| !shell.is_some_and(|gate| gate.is_stopped()))
    }

    /// Whether the thread was told to stop; for a thread that cannot leave by [`check`].
    pub(crate) fn is_told(&self) -> bool {
        self.gate.as_ref().is_some_and(|gate| gate.is_stopped()) || self.is_ended()
    }

    /// Whether a signal ended the job, or a shell this is part of.
    pub(crate) fn is_ended(&self) -> bool {
        self.work.as_ref().is_some_and(|work| work.is_cut()) || self.within.is_told()
    }
}

/// What a thread did before [`Here::enter`].
pub(crate) struct Before(Here, #[expect(dead_code, reason = "dropping it does it")] brush_core::signals::Before);

impl Drop for Before {
    fn drop(&mut self) {
        HERE.set(std::mem::take(&mut self.0));
    }
}

/// What a thread unwinds with that was told to stop: no error, and nothing to report.
struct Told;

/// Whether this thread was told to stop; for where it cannot leave by [`check`].
pub(crate) fn is_told() -> bool {
    HERE.with_borrow(Here::is_told) || brush_core::signals::is_told_to_stop()
}

/// Leaves the command if it was told to stop. Does nothing while it is already leaving, for that would end the process.
pub(crate) fn check() {
    if is_told() && !std::thread::panicking() {
        resume_unwind(Box::new(Told));
    }
}

/// [`check`] for each turn of a short loop: looks every [`TURNS`] of them.
#[inline]
pub(crate) fn turn() {
    let turn = TURN.get().wrapping_add(1);
    TURN.set(turn);
    if turn.is_multiple_of(TURNS) {
        check();
    }
}

/// The turns of one loop, for one so short that even [`turn`] is much of it.
#[derive(Default)]
pub(crate) struct Turns(u32);

impl Turns {
    /// Does as [`turn`] does.
    #[inline]
    pub(crate) fn next(&mut self) {
        self.0 = self.0.wrapping_add(1);
        if self.0.is_multiple_of(TURNS) {
            check();
        }
    }
}

/// Runs work that [`check`] may leave. @param work: the work. @returns nothing where it did.
pub(crate) fn caught<T>(work: impl FnOnce() -> T) -> Option<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
        Ok(done) => Some(done),
        Err(told) if told.is::<Told>() => None,
        Err(panic) => resume_unwind(panic),
    }
}

/// Does two things at the same time, both of them part of this command. @param first: done by a thread of its own. @param second: done by this one. @returns what each gives.
pub(crate) fn both<T: Send, U>(first: impl FnOnce() -> T + Send, second: impl FnOnce() -> U) -> (T, U) {
    let here = Here::now();
    std::thread::scope(|scope| {
        let first = scope.spawn(move || {
            let _before = here.enter();
            caught(first)
        });
        let second = second();
        match first.join() {
            Ok(Some(first)) => (first, second),
            Ok(None) => resume_unwind(Box::new(Told)),
            Err(panic) => resume_unwind(panic),
        }
    })
}

/// A file that [`check`]s whenever it is read or written, and at its end: a pipe also ends because its writer was told to stop, and what was read is not whole then.
pub(crate) struct Watched<T>(pub(crate) T);

impl<T: Read> Read for Watched<T> {
    /// @param buf: gets the bytes.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        check();
        let read = self.0.read(buf);
        if matches!(read, Ok(0) | Err(_)) {
            check();
        }
        read
    }

    /// @param buf: gets the bytes, read straight into it.
    fn read_to_end(&mut self, buf: &mut Vec<u8>) -> io::Result<usize> {
        const STEP: usize = 1 << 20;
        let before = buf.len();
        loop {
            check();
            if (&mut self.0).take(STEP as u64).read_to_end(buf)? < STEP {
                check();
                return Ok(buf.len() - before);
            }
        }
    }
}

impl<T: Write> Write for Watched<T> {
    /// Writes nothing for a command that is leaving. @param buf: the bytes.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        check();
        if std::thread::panicking() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// All of a file, as [`std::fs::read`] has it. @param path: the file.
pub(crate) fn read(path: &Path) -> io::Result<Vec<u8>> {
    let file = crate::input::open(path)?;
    let size = file.metadata().map_or(0, |m| m.len());
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(usize::try_from(size).unwrap_or(0))?;
    Watched(file).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The name of a file that is not whole yet: it goes with a command that leaves before then.
pub(crate) struct Unfinished(pub(crate) PathBuf);

impl std::ops::Deref for Unfinished {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::{Io, tool};

    /// Stops the shell that runs it, as a cancelled call does while a program starts. @param _io: unused. @param _args: unused.
    fn halt(_io: &mut Io, _args: &[&str]) -> u8 {
        HERE.with_borrow(|here| here.gate.iter().for_each(|gate| gate.stop()));
        0
    }
    tool!(Halt, "halt", "stop the shell", halt);

    #[test]
    fn a_stopped_shell_makes_no_file_for_its_next_command() {
        let shell_own = crate::driver::Own::new(tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap());
        let dir = std::env::temp_dir().join(format!("lajush-stopped-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (i, script) in [
            "halt; : > late",
            "halt; { :; } > late",
            "halt && (: > late)",
            "halt; echo > late",
            "f() { : > late; }; halt; f",
            "while halt; do : > late; done",
            "halt; [[ a ]] > late",
            "halt; ((1)) > late",
            "halt; cat > late < /dev/null",
            "echo > start; halt | cat; echo > late",
        ]
        .into_iter()
        .enumerate()
        {
            let own = dir.join(i.to_string());
            std::fs::create_dir_all(&own).unwrap();
            let gate = Arc::new(StopGate::new());
            let spawner = crate::spawner::ShellTaskSpawner::with_stop(8, Arc::clone(&gate), Arc::default(), shell_own.helper());
            let work = async {
                let mut shell = crate::engine::new_shell_with_spawner(spawner).await.unwrap();
                shell.builtins_mut().register("halt", brush_core::builtins::Registration::of::<Halt>());
                shell.set_working_dir(&own).unwrap();
                let params = shell.default_exec_params();
                shell.run_string(script, &brush_core::SourceInfo::from("test"), &params).await.unwrap()
            };
            let done = Here { gate: Some(gate), ..Here::default() }.run(work, |whole| shell_own.run(whole));
            assert!(done.is_none(), "{script}: went on to its end");
            assert!(!own.join("late").exists(), "{script}: went on");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
