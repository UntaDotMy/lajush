//! The MCP core's shell, in the core process itself. A [`CoreSession`] keeps one warm shell engine ready: a runtime, a template shell cloned fresh for every call, output readers, and the next call's shell copy prepared while it waits. The engine builds on a thread of its own when the session is made, so `initialize` and the client's first messages overlap the build instead of waiting on it. Programs the shell starts are contained per engine ([`crate::psub::Containment`]): a timeout, a cancellation or the end of the core ends them and their trees. The engine of a call that leaves work running goes to the core ([`Left`]), which keeps it until that work ends, and a replacement builds at once, so the next call is warm. A recoverable panic in the shell reports that the shell died, and the next call runs in a fresh engine.
//! What cannot be contained in one process, accepted by the owner when the worker was removed: a hard crash, an abort, or a program ending the core (`/bin/kill -9 $$`, `taskkill /F /PID $$`; the shell's own `kill -9 $$` ends only its command) ends the whole MCP session and every call running beside it, where a worker's death was one call's outcome. A command that is busy in this process looks for itself whether it is to end ([`crate::stop`]). What never looks (one very large brace expansion) cannot be stopped from outside: its call still times out or cancels and the next call runs in a fresh engine, but the abandoned thread keeps its processor at the lowest priority until the core ends, and each such timeout leaves one. Programs that break out of their containment in the moment they start are named in [`crate::psub::Containment`].

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use crate::config::{CallTimeout, Config};
use crate::driver::Own;
use crate::exec_core::{Call, Others, Prepared, Readers, Reads};
use crate::output::Room;
use crate::proto::chunk_capacity;
use crate::psub::{Containment, Launcher};
use crate::session::{Outcome, Status, Stream, Taken, death_status_at};

/// Replies queued between an engine's readers and its session; small,
/// so a command that writes faster than the session reads waits, as it
/// waited on the worker's frames.
const EVENT_QUEUE: usize = 64;

/// How long a command may take before threads read what it writes: until then it can wait for room in a pipe. Most are over sooner, and the thread one ran on reads its output (see [`Reads::WhenTold`]).
const SOON: Duration = Duration::from_micros(300);

/// How often a waiting call looks at its cancel flag.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// How often a retired engine checks whether its background work ended.
const IDLE_POLL: Duration = Duration::from_millis(100);

/// The engines whose command is over but left work running, of all sessions of a core. Each goes on until its work has ended or the core ends, however many there are: a server that a client started with `&` is one of them, and no later call may end it.
#[derive(Default)]
pub(crate) struct Left(Mutex<Vec<Engine>>);

impl Left {
    fn engines(&self) -> MutexGuard<'_, Vec<Engine>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps an engine, whose later output is dropped: without the receiver its readers drop what they read. @param engine: it.
    fn keep(&self, mut engine: Engine) {
        engine.shared.drop_output.store(true, Ordering::Release);
        engine.requests = None;
        engine.events = None;
        engine.readers = None;
        self.engines().push(engine);
    }

    /// Lets go of the engines whose work has ended.
    pub(crate) fn reap(&self) {
        self.engines().retain(|engine| !(engine.shared.done.load(Ordering::Acquire) && !engine.shared.containment.has_live()));
    }

    /// Stops them all and the work they still have, without waiting for a thread that cannot be stopped (see the module documentation).
    pub(crate) fn end(&self) {
        let engines = std::mem::take(&mut *self.engines());
        engines.into_iter().for_each(|mut engine| engine.stop());
    }
}

/// Runs MCP commands in shell engines in this process.
pub(crate) struct CoreSession {
    config: Config,
    current: Option<Engine>,
    /// Where an engine goes whose command left work running.
    left: Arc<Left>,
    next_id: u64,
}

impl CoreSession {
    /// Starts the first engine building right away, so it is warm by the first call. @param config: the settings. @param left: where an engine goes whose command left work running.
    pub(crate) fn new(config: Config, left: Arc<Left>) -> Self {
        let current = Some(Engine::spawn(config.clone()));
        Self { current, ..Self::cold(config, left) }
    }

    /// A session with no engine yet: one builds with the first call, so an HTTP session's `initialize` never waits on a shell build. @param config: the settings. @param left: where an engine goes whose command left work running.
    pub(crate) fn cold(config: Config, left: Arc<Left>) -> Self {
        Self { config, current: None, left, next_id: 1 }
    }

    /// Whether an engine is ready or building for the next call.
    pub(crate) fn is_warm(&self) -> bool {
        self.current.as_ref().is_some_and(|engine| !engine.shared.done.load(Ordering::Acquire))
    }

    /// Stops the engine kept for the next call.
    pub(crate) fn shutdown(&mut self) {
        if let Some(mut engine) = self.current.take() {
            engine.stop();
        }
    }

    /// @param command: command line; @param cwd: folder; @param timeout: limit.
    /// @param cancel: stop flag; @param room: how much of each stream is shown.
    pub(crate) fn run_capped(
        &mut self,
        command: &str,
        cwd: Option<&str>,
        timeout: Option<CallTimeout>,
        cancel: &Arc<AtomicBool>,
        room: Room,
    ) -> Outcome {
        let mut taken = Taken::new(&self.config, room);
        let (status, start) = self.run_raw(command, cwd, timeout, cancel, &mut |stream, bytes| taken.push(stream, bytes));
        taken.outcome(status, start.elapsed())
    }

    /// Runs one command. @param command: the command line. @param cwd: its folder. @param timeout: its limit. @param cancel: tells it to stop. @param sink: gets its output.
    /// @returns how it ended, and when it began.
    fn run_raw(
        &mut self,
        command: &str,
        cwd: Option<&str>,
        timeout: Option<CallTimeout>,
        cancel: &Arc<AtomicBool>,
        sink: &mut dyn FnMut(Stream, &[u8]),
    ) -> (Status, Instant) {
        let start = Instant::now();
        let deadline = start + timeout.unwrap_or(self.config.timeout).get();
        let id = self.next_id;
        self.next_id += 1;
        // The frame limit still bounds the command, as it did when the
        // command travelled to a worker in a frame: the same check,
        // the same message, before the command runs.
        let request_len = 1 + 8 + 4 + cwd.map_or(0, str::len) + command.len();
        if request_len > self.config.frame_limit as usize {
            let message = format!("the command is {request_len} bytes; the most is {} (LAJUSH_FRAME_LIMIT)", self.config.frame_limit);
            return (Status::Error(message), start);
        }
        // An engine that died while idle (its build failed, a panic
        // preparing the next shell) is replaced before the call, once:
        // the command has not run, so nothing is repeated. A fresh
        // engine that cannot build is the call's error.
        let mut replaced = false;
        let mut engine = loop {
            let mut engine = self.current.take().unwrap_or_else(|| Engine::spawn(self.config.clone()));
            let ready_by = Instant::now() + self.config.ready;
            match engine.wait_ready(deadline.min(ready_by)) {
                Ok(()) => break engine,
                // The call's own deadline came first: the engine is
                // kept, it may just be slow to build.
                Err(NotReady::TimedOut) if deadline < ready_by => {
                    self.current = Some(engine);
                    return (Status::Timeout, start);
                }
                Err(NotReady::Ended) if !replaced => {
                    replaced = true;
                    engine.stop();
                }
                Err(e) => {
                    engine.stop();
                    self.replace();
                    let message = match e {
                        NotReady::TimedOut => {
                            format!("the shell did not start within {} ms (LAJUSH_READY_MS)", self.config.ready.as_millis())
                        }
                        NotReady::Ended => "the shell ended while starting".into(),
                    };
                    return (Status::Error(message), start);
                }
            }
        };
        crate::startup_trace::mark("core-shell-ready");
        let request = Request { id, cwd: cwd.map(str::to_owned), command: command.to_owned(), deadline, cancel: cancel.clone() };
        if engine.requests.as_ref().is_none_or(|requests| requests.send(request).is_err()) {
            engine.stop();
            self.replace();
            return (Status::WorkerDied, start);
        }
        let mut soon = true;
        let status = loop {
            let now = Instant::now();
            if now >= deadline {
                break Status::Timeout;
            }
            if cancel.load(Ordering::Acquire) {
                break Status::Cancelled;
            }
            match engine.next((deadline - now).min(CANCEL_POLL), soon) {
                Ok(Event::Chunk { id: i, stream, bytes }) if i == id => sink(stream, &bytes),
                Ok(Event::Done { id: i, exit, pipes_closed, background }) if i == id => {
                    crate::startup_trace::mark("core-shell-done-received");
                    let clean = pipes_closed && background == 0 && !engine.shared.containment.has_live();
                    break if clean { Status::Done { exit } } else { Status::Background { exit } };
                }
                Ok(Event::Died) | Ok(Event::Ended) | Err(RecvTimeoutError::Disconnected) => {
                    break death_status_at(Instant::now(), deadline, cancel.load(Ordering::Acquire));
                }
                // Output of an earlier request, or a stray Ready.
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {
                    if std::mem::take(&mut soon)
                        && let Some(readers) = &engine.readers
                    {
                        readers.start(id);
                    }
                }
            }
        };
        match status {
            Status::Done { .. } => self.current = Some(engine),
            Status::Background { .. } => self.left.keep(engine),
            _ => engine.stop_and_wait(),
        }
        self.replace();
        (status, start)
    }

    /// Starts a new current engine building if there is none.
    fn replace(&mut self) {
        if self.current.is_none() {
            self.current = Some(Engine::spawn(self.config.clone()));
        }
    }
}

/// Why an engine is not ready.
enum NotReady {
    TimedOut,
    Ended,
}

/// One command for an engine thread.
struct Request {
    id: u64,
    cwd: Option<String>,
    command: String,
    deadline: Instant,
    /// The caller's cancel flag, read while the call runs.
    cancel: Arc<AtomicBool>,
}

/// What an engine thread passes back.
enum Event {
    /// The shell is built; its readers wait to be told when a command takes long.
    Ready(Arc<Readers>),
    Chunk {
        id: u64,
        stream: Stream,
        bytes: Vec<u8>,
    },
    Done {
        id: u64,
        exit: u8,
        pipes_closed: bool,
        background: u32,
    },
    /// The shell panicked, or exec'd a program that has ended.
    Died,
    /// The engine never built, or its thread ended.
    Ended,
}

/// What a session and its engine thread share.
struct Shared {
    containment: Arc<Containment>,
    /// Set when the engine is stopped for good: shell tasks that yield
    /// are dropped, no program starts, later output is dropped.
    stop: Arc<crate::spawner::StopGate>,
    drop_output: AtomicBool,
    /// The engine thread has ended.
    done: AtomicBool,
    /// Threads this engine runs work on, named so stopping it can
    /// lower the priority of one that cannot be stopped.
    threads: Arc<Mutex<Vec<u64>>>,
    /// Ends the session's first wait for a command, which is shorter than a channel can wait on Windows.
    #[cfg(windows)]
    moment: Option<crate::moment::Moment>,
}

impl Shared {
    /// When the readers of a command's output get its pipes.
    #[cfg(windows)]
    fn reads(&self) -> Reads {
        if self.moment.is_some() { Reads::WhenTold } else { Reads::AtOnce }
    }

    /// When the readers of a command's output get its pipes.
    #[cfg(not(windows))]
    #[expect(clippy::unused_self, reason = "it depends on the system on Windows")]
    fn reads(&self) -> Reads {
        Reads::WhenTold
    }
}

/// One shell engine: its thread, and the channels to it.
struct Engine {
    shared: Arc<Shared>,
    requests: Option<Sender<Request>>,
    events: Option<Receiver<Event>>,
    /// There once the engine is ready.
    readers: Option<Arc<Readers>>,
    stopped: bool,
}

impl Engine {
    /// Starts an engine building on a thread of its own. @param config: settings.
    fn spawn(config: Config) -> Self {
        let shared = Arc::new(Shared {
            containment: match Containment::new() {
                Ok(containment) => containment,
                Err(e) => {
                    // No job, no containment: the engine must not run
                    // programs it cannot end. It reports ended instead.
                    crate::mcp::trace(&format!("lajush: cannot make a job for the shell: {e}"));
                    Arc::new(Containment::uncontained())
                }
            },
            stop: Arc::new(crate::spawner::StopGate::new()),
            drop_output: AtomicBool::new(false),
            done: AtomicBool::new(false),
            threads: Arc::new(Mutex::new(Vec::new())),
            #[cfg(windows)]
            moment: crate::moment::Moment::new().ok(),
        });
        let (requests, requests_rx) = channel::<Request>();
        let (events_tx, events) = sync_channel::<Event>(EVENT_QUEUE);
        if shared.containment.stopped() {
            // The job could not be made: no thread, no shell, and the
            // dropped event sender says the engine ended while starting.
            shared.done.store(true, Ordering::Release);
            drop(events_tx);
            drop(requests_rx);
        } else {
            let thread_shared = shared.clone();
            let spawned = std::thread::Builder::new().name("lajush-core-shell".into()).spawn(move || {
                engine_main(config, thread_shared, requests_rx, events_tx);
            });
            if let Err(e) = spawned {
                crate::mcp::trace(&format!("lajush: the shell thread did not start: {e}"));
                shared.done.store(true, Ordering::Release);
            }
        }
        Self { shared, requests: Some(requests), events: Some(events), readers: None, stopped: false }
    }

    /// Waits for the engine to say it is ready. @param by: until when.
    fn wait_ready(&mut self, by: Instant) -> Result<(), NotReady> {
        if self.readers.is_some() {
            return Ok(());
        }
        if self.shared.done.load(Ordering::Acquire) {
            return Err(NotReady::Ended);
        }
        let events = self.events.as_ref().expect("a live engine has its events");
        loop {
            match events.recv_timeout(by.saturating_duration_since(Instant::now())) {
                Ok(Event::Ready(readers)) => {
                    self.readers = Some(readers);
                    return Ok(());
                }
                Ok(Event::Ended) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(if Instant::now() >= by { NotReady::TimedOut } else { NotReady::Ended });
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => return Err(NotReady::TimedOut),
            }
        }
    }

    /// What the engine says next. @param wait: how long to wait for it at most. @param soon: whether the command has only just begun, so that the wait ends after [`SOON`].
    fn next(&self, wait: Duration, soon: bool) -> Result<Event, RecvTimeoutError> {
        let events = self.events.as_ref().expect("a live engine has its events");
        if !soon {
            return events.recv_timeout(wait);
        }
        let wait = wait.min(SOON);
        #[cfg(windows)]
        if let Some(moment) = &self.shared.moment {
            use std::sync::mpsc::TryRecvError;
            loop {
                match events.try_recv() {
                    Ok(event) => return Ok(event),
                    Err(TryRecvError::Disconnected) => return Err(RecvTimeoutError::Disconnected),
                    Err(TryRecvError::Empty) if !moment.wait(wait) => return Err(RecvTimeoutError::Timeout),
                    Err(TryRecvError::Empty) => {}
                }
            }
        }
        events.recv_timeout(wait)
    }

    /// Stops the engine for good: its commands end where they wait or next look, the programs it started are ended and its later output is dropped.
    /// Never waits: a thread that cannot be stopped (see the module documentation) is left at the lowest priority until the core ends.
    fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        // The stop flag first, before any program is killed: a shell
        // task woken by its child's death must see the stop before it
        // can run its next command.
        self.shared.stop.stop();
        self.shared.drop_output.store(true, Ordering::Release);
        self.shared.containment.terminate();
        for id in self.shared.threads.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            crate::job::lower_thread_priority(*id);
        }
        self.requests = None;
        self.events = None;
        self.readers = None;
    }

    /// Stops, then waits a bounded moment for the engine thread to end: the reply of a timed-out or cancelled call should not leave the old engine's threads still ending beside its replacement, as the soak saw.
    /// What cannot be stopped outlasts the bound, and is left as [`Engine::stop`] leaves it.
    fn stop_and_wait(&mut self) {
        self.stop();
        let until = Instant::now() + Duration::from_millis(500);
        while !self.shared.done.load(Ordering::Acquire) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Engine thread: builds runtime, shell and readers, then runs requests on the runtime until stopped. Between two calls it sleeps on the channel and not in the runtime, which has nothing to do then: a call that left work running is this engine's last. The shell to copy and the copy made ahead are gone once the engine takes no more commands, for that work may go on for hours. The stop, the deadline and the caller's cancel are polled before the command: a command woken by its child's death at the same moment must not run its next step.
/// @param config: settings. @param shared: shared state. @param requests: request stream. @param events: event stream.
fn engine_main(config: Config, shared: Arc<Shared>, requests: Receiver<Request>, events: SyncSender<Event>) {
    crate::startup_trace::mark("core-shell-main");
    shared.threads.lock().unwrap_or_else(PoisonError::into_inner).push(crate::job::current_thread_id());
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| build(&config, &shared, &events)));
    let (own, spawner, template, readers) = match built {
        Ok(Ok(built)) => built,
        _ => {
            shared.done.store(true, Ordering::Release);
            let _ = events.send(Event::Ended);
            return;
        }
    };
    let mut template = Some(template);
    // @param template: the shell to copy. @returns the copy that the next command runs in.
    let prepare =
        |template: &Option<_>| template.as_ref().ok_or_else(String::new).and_then(|template| Prepared::from_template(template, None));
    let mut next = prepare(&template).ok();
    crate::startup_trace::mark("core-shell-prepared");
    let readers = Arc::new(readers);
    if events.send(Event::Ready(Arc::clone(&readers))).is_err() || shared.stop.is_stopped() {
        end_engine(own, &shared);
        return;
    }
    crate::startup_trace::mark("core-shell-ready-sent");
    let shared_loop = shared.clone();
    let _before = crate::stop::Here { work: None, gate: Some(shared.stop.clone()), ..Default::default() }.enter();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::stop::caught(|| {
            while let Ok(request) = requests.recv() {
                if shared_loop.stop.is_stopped() {
                    return;
                }
                let prepared = next.take().map_or_else(|| prepare(&template), Ok);
                let containment = &shared_loop.containment;
                let begun = crate::orphans::clock();
                let is_any = || containment.has_live() || crate::orphans::came_since(begun);
                let others = Others::Check { is_any: &is_any, programs: &|| containment.programs() };
                let call = Call { id: request.id, cwd: request.cwd.as_deref(), command: &request.command, others };
                let outcome = own.run(async {
                    let ended = Ended {
                        stop: &shared_loop.stop,
                        cancel: &request.cancel,
                        deadline: request.deadline,
                        look: tokio::time::interval(Duration::from_millis(5)),
                    };
                    tokio::select! {
                        biased;
                        () = ended => None,
                        outcome = crate::exec_core::run_one(prepared, config.drain, &readers, &spawner, call) => Some(outcome),
                    }
                });
                let Some(outcome) = outcome else { return };
                if let Some(note) = outcome.note {
                    send_chunk(&shared_loop, &events, request.id, Stream::Stderr, note.into_bytes());
                }
                let _ = events.send(Event::Done {
                    id: request.id,
                    exit: outcome.exit,
                    pipes_closed: outcome.pipes_closed,
                    background: outcome.background,
                });
                #[cfg(windows)]
                shared_loop.moment.iter().for_each(crate::moment::Moment::ring);
                crate::startup_trace::mark("core-shell-done-sent");
                // The next call's shell copy, made while this engine
                // waits — unless it was retired or stopped meanwhile.
                if !shared_loop.drop_output.load(Ordering::Acquire) && !shared_loop.stop.is_stopped() {
                    own.rest();
                    next = prepare(&template).ok();
                }
            }
            if !shared_loop.stop.is_stopped() {
                (next, template) = (None, None);
                #[cfg(target_os = "linux")]
                crate::memory::give_back();
                own.run(wait_until_idle(&readers, &spawner, &shared_loop));
            }
        });
    }));
    if outcome.is_err() {
        readers.start_held();
        let until = Instant::now() + Duration::from_millis(500);
        while readers.busy() > 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = events.send(Event::Died);
    }
    end_engine(own, &shared);
}

/// Builds an engine's runtime, spawner, template shell and readers. @param config: the settings. @param shared: what the engine shares with its session. @param events: takes what commands write.
fn build(
    config: &Config,
    shared: &Arc<Shared>,
    events: &SyncSender<Event>,
) -> Result<(Own, crate::spawner::ShellTaskSpawner, crate::engine::Shell, Readers), String> {
    // A current-thread runtime on the engine thread itself: shell
    // tasks all run on the blocking pool (see `crate::spawner`), so
    // the async side only drives timers, child waits and the call's
    // own select, and a dedicated engine thread needs no async
    // workers beside it. The worker's two async threads, multiplied
    // by every current and retired engine in the core, were the
    // soak's thread growth. A short blocking keep-alive too: the
    // pool grows to the deepest nesting a burst of calls reaches
    // and, at tokio's ten-second default, holds those threads (and
    // their stacks) long after the burst. Fifty milliseconds still
    // covers back-to-back calls; a thread that does lapse respawns
    // on the next task.
    let threads = shared.threads.clone();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .thread_name("lajush-core-rt")
        .thread_keep_alive(Duration::from_millis(50))
        .max_blocking_threads(crate::config::MAX_BLOCKING_THREADS)
        .on_thread_start(move || {
            threads.lock().unwrap_or_else(PoisonError::into_inner).push(crate::job::current_thread_id());
        })
        .build()
        .map_err(|e| format!("cannot start runtime: {e}"))?;
    crate::startup_trace::mark("core-shell-runtime");
    let own = Own::new(runtime);
    let spawner =
        crate::spawner::ShellTaskSpawner::with_stop(config.max_shell_tasks, shared.stop.clone(), shared.threads.clone(), own.helper());
    let launcher = Launcher::with_containment(shared.containment.clone());
    let template = own
        .runtime()
        .block_on(crate::engine::new_core_shell(spawner.clone(), launcher))
        .map_err(|e| format!("cannot create shell: {e}"))?;
    crate::startup_trace::mark("core-shell-shell");
    let sink_events = events.clone();
    let sink_shared = shared.clone();
    let sink: crate::exec_core::Sink = Arc::new(move |id, stream, bytes| {
        send_chunk(&sink_shared, &sink_events, id, stream, bytes.to_vec());
    });
    let readers = Readers::new(sink, chunk_capacity(config.frame_limit).min(64 * 1024), "core-shell-readers-ready", shared.reads());
    Ok((own, spawner, template, readers))
}

/// Sends one output chunk to the session, unless the engine's output
/// is being dropped (retired or stopped): then the reader keeps
/// draining the pipe and the bytes go nowhere, as a retired worker's
/// frames were read and dropped.
fn send_chunk(shared: &Shared, events: &SyncSender<Event>, id: u64, stream: Stream, bytes: Vec<u8>) {
    if shared.drop_output.load(Ordering::Acquire) {
        return;
    }
    // A full queue is the backpressure; a disconnected one means the
    // session has its outcome and later output is dropped.
    let _ = events.send(Event::Chunk { id, stream, bytes });
}

/// Ready once the engine is stopped, the caller cancels or the deadline passes.
struct Ended<'a> {
    stop: &'a crate::spawner::StopGate,
    cancel: &'a AtomicBool,
    deadline: Instant,
    /// Wakes the call's task to look, for flags set by threads that cannot.
    look: tokio::time::Interval,
}

impl Future for Ended<'_> {
    type Output = ();

    /// Looks on every wake, not only when `look` ticks: a killed child wakes the call's task too, and its command must not go on to the next step. What else the call has running is told before the runtime under it ends, for a failed wait would let it go on too.
    /// @param cx: the call's task.
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        loop {
            let told = self.stop.is_stopped() || self.cancel.load(Ordering::Acquire);
            if told || Instant::now() >= self.deadline {
                self.stop.stop();
                return Poll::Ready(());
            }
            if self.look.poll_tick(cx).is_pending() {
                return Poll::Pending;
            }
        }
    }
}

/// Waits until no in-process task is running and no output pipe is still held open, or the engine is stopped: a retired engine's background work goes on until it ends or the core does.
/// @param readers: the pipes. @param spawner: the tasks. @param shared: tells of the stop.
async fn wait_until_idle(readers: &Readers, spawner: &crate::spawner::ShellTaskSpawner, shared: &Shared) {
    while !shared.stop.is_stopped()
        && (crate::exec_core::background_work(tokio::runtime::Handle::current().metrics().num_alive_tasks(), spawner) > 0
            || readers.busy() > 0)
    {
        tokio::time::sleep(IDLE_POLL).await;
    }
}

/// Ends an engine thread: the runtime is shut down, waiting a bounded moment for its threads to end, for else they linger in the blocking pool's keep-alive and pile up in the core process, and the engine is marked done so its session can reap or replace it.
/// @param own: the engine's runtime; a task on it that cannot be stopped outlasts the bound and keeps its thread. @param shared: the engine.
fn end_engine(own: Own, shared: &Shared) {
    own.into_runtime().shutdown_timeout(Duration::from_millis(250));
    shared.done.store(true, Ordering::Release);
}
