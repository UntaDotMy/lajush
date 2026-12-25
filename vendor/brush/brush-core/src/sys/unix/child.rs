//! Programs that Linux starts without a copy of the shell's memory map.
//!
//! `std` starts a program through `posix_spawn`, but `fork`s where something is to be done in the
//! child before it becomes the program, such as ignoring a signal, as each program of a background
//! job does. `fork` copies the page tables of the whole process, and holds up its other threads:
//! in a shell with many jobs each start took longer than the one before. Here the child always
//! borrows the memory of the thread that starts it, which waits meanwhile, as in `posix_spawn`.

use std::{
    ffi::{CStr, CString, OsString},
    io,
    os::{
        fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
        unix::{ffi::OsStringExt as _, process::ExitStatusExt as _},
    },
    process::ExitStatus,
    sync::{
        Arc,
        atomic::{AtomicI32, Ordering},
    },
};

use libc::{c_char, c_int, c_void};
use tokio::io::{Interest, unix::AsyncFd};

use crate::{
    limits::Limit,
    openfiles::{OpenFile, OpenFiles},
    processes::{LaunchRequest, ProcessGroup},
    sys::{
        self,
        actions::{self, Action},
        fs::Place,
        process::ProcessId,
    },
};

/// The bytes of the stack that the child has until it becomes the program. It calls nothing but
/// the system.
const STACK: usize = 32 * 1024;

/// The bytes of the stack of a thread that only waits.
const WAITING_STACK: usize = 64 * 1024;

/// What the child calls a descriptor of the shell's.
struct Descriptor {
    /// The shell's. The child notes here where it has moved it to.
    from: AtomicI32,
    /// The child's.
    to: c_int,
    /// Whether another one comes to where this one is.
    is_in_the_way: bool,
}

/// What the child does before it becomes the program, made ready by the shell: the child must
/// not ask for memory.
struct Plan<'a> {
    program: &'a CStr,
    working_dir: &'a CStr,
    /// What to be in if that fails.
    place: &'a Place,
    /// The arguments, the name it's called by first, and a null pointer.
    args: &'a [*const c_char],
    /// The environment, and a null pointer.
    env: &'a [*const c_char],
    descriptors: &'a [Descriptor],
    /// The first number past those that the child's descriptors have.
    past_descriptors: c_int,
    /// The standard streams that the program has none for.
    closed: &'a [c_int],
    process_group: ProcessGroup,
    ignored_signals: &'a [c_int],
    heeded_signals: &'a [c_int],
    limits: &'a [(i32, Limit)],
    /// The system's number for why the program didn't start, noted by the child.
    error: AtomicI32,
}

/// Returns the system's error for a call that returned `result`, if it failed.
fn check(result: c_int) -> Result<c_int, c_int> {
    if result == -1 {
        let error = io::Error::last_os_error();
        Err(error.raw_os_error().unwrap_or(libc::EINVAL))
    } else {
        Ok(result)
    }
}

impl Plan<'_> {
    /// Becomes the program, in the child. Returns only if that fails, with the system's number
    /// for why.
    fn become_program(&self) -> Result<std::convert::Infallible, c_int> {
        self.enter_dir()?;
        self.arrange_descriptors()?;
        self.enter_group()?;
        self.reset_signals()?;
        // Last, as what is done before may need more than they allow.
        for (resource, limit) in self.limits {
            sys::limits::set_process_limit(*resource, *limit)
                .map_err(|error| error.raw_os_error().unwrap_or(libc::EINVAL))?;
        }
        // SAFETY: the path ends with a NUL, and the lists of such texts with a null pointer.
        check(unsafe {
            libc::execve(self.program.as_ptr(), self.args.as_ptr(), self.env.as_ptr())
        })?;
        Err(libc::EINVAL)
    }

    /// Goes to the program's folder, while the shell's descriptors are where they were.
    fn enter_dir(&self) -> Result<(), c_int> {
        // SAFETY: the path ends with a NUL.
        let entered = check(unsafe { libc::chdir(self.working_dir.as_ptr()) });
        match self.place {
            Place::Held(dir) if entered.is_err() => {
                // SAFETY: the shell keeps it open.
                check(unsafe { libc::fchdir(dir.as_raw_fd()) })?;
            }
            // The child begins there.
            Place::Own => (),
            _ => {
                entered?;
            }
        }
        Ok(())
    }

    fn arrange_descriptors(&self) -> Result<(), c_int> {
        for descriptor in self.descriptors.iter().filter(|it| it.is_in_the_way) {
            let from = descriptor.from.load(Ordering::Relaxed);
            // SAFETY: it takes numbers.
            let moved =
                check(unsafe { libc::fcntl(from, libc::F_DUPFD_CLOEXEC, self.past_descriptors) })?;
            descriptor.from.store(moved, Ordering::Relaxed);
        }
        for descriptor in self.descriptors {
            let from = descriptor.from.load(Ordering::Relaxed);
            if from == descriptor.to {
                // Kept by the program.
                // SAFETY: it takes numbers.
                check(unsafe { libc::fcntl(from, libc::F_SETFD, 0) })?;
            } else {
                // SAFETY: it takes numbers, and what it closes is the child's.
                check(unsafe { libc::dup2(from, descriptor.to) })?;
            }
        }
        for fd in self.closed {
            // SAFETY: it's the child's, which doesn't use it.
            unsafe { libc::close(*fd) };
        }
        Ok(())
    }

    fn enter_group(&self) -> Result<(), c_int> {
        let group = match self.process_group {
            ProcessGroup::Inherit => return Ok(()),
            ProcessGroup::Join(group) | ProcessGroup::Placed(group) => group,
            ProcessGroup::New { .. } => 0,
            ProcessGroup::Apart => {
                // SAFETY: it takes nothing.
                check(unsafe { libc::setsid() })?;
                return Ok(());
            }
            ProcessGroup::NewSession => {
                // SAFETY: it takes nothing.
                check(unsafe { libc::setsid() })?;
                // SAFETY: it takes numbers.
                check(unsafe { libc::ioctl(0, libc::TIOCSCTTY, 0) })?;
                return Ok(());
            }
        };
        // SAFETY: it takes numbers.
        check(unsafe { libc::setpgid(0, group) })?;
        if matches!(
            self.process_group,
            ProcessGroup::New {
                take_foreground: true
            }
        ) {
            // It fails if standard input is no terminal, or not the one of the session.
            // SAFETY: it takes nothing.
            let group = unsafe { libc::getpgrp() };
            // SAFETY: it takes numbers.
            unsafe { libc::tcsetpgrp(0, group) };
        }
        Ok(())
    }

    /// Has no handler of the shell's run in the child, whose memory is the shell's, once signals
    /// can reach it.
    fn reset_signals(&self) -> Result<(), c_int> {
        for signal in 1..=libc::SIGRTMAX() {
            let action = if self.ignored_signals.contains(&signal) {
                Action::Ignore
            } else if signal == libc::SIGPIPE
                || sys::signal::STOPS.contains(&signal)
                || self.heeded_signals.contains(&signal)
                || is_caught(signal)
            {
                // Rust's runtime ignores `PIPE` for the shell's process, and a shell with a
                // terminal what would stop it.
                Action::Default
            } else {
                continue;
            };
            actions::set(signal, action);
        }
        let none = signal_set(false);
        // SAFETY: it reads the set.
        check(unsafe {
            libc::sigprocmask(libc::SIG_SETMASK, &raw const none, std::ptr::null_mut())
        })?;
        Ok(())
    }
}

/// Returns whether the shell's process has a handler for a signal.
fn is_caught(signal: c_int) -> bool {
    actions::get(signal).is_some_and(|action| ![libc::SIG_DFL, libc::SIG_IGN].contains(&action))
}

/// Returns the set of all signals or of none.
fn signal_set(is_full: bool) -> libc::sigset_t {
    // SAFETY: a number of zeros is a valid one.
    let mut set = unsafe { std::mem::zeroed() };
    if is_full {
        // SAFETY: it writes to a place that lives long enough.
        unsafe { libc::sigfillset(&raw mut set) };
    }
    set
}

/// What the child runs. The status is one that nobody sees.
extern "C" fn run(plan: *mut c_void) -> c_int {
    // SAFETY: it's what `begin` passes, which waits until the child has become the program or
    // has ended.
    let plan = unsafe { &*plan.cast_const().cast::<Plan<'_>>() };
    let Err(error) = plan.become_program();
    plan.error.store(error, Ordering::Relaxed);
    127
}

/// Starts the child, and returns its process ID once it has become the program.
fn begin(plan: &Plan<'_>) -> io::Result<ProcessId> {
    let mut stack = Vec::<u128>::with_capacity(STACK / size_of::<u128>());
    let top = stack.spare_capacity_mut().as_mut_ptr_range().end;

    // No handler may run in the child: it would be one of the shell's, with the shell's memory.
    let all = signal_set(true);
    let mut before = signal_set(false);
    // SAFETY: it reads one set and writes the other.
    unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &raw const all, &raw mut before) };
    // SAFETY: the child has a stack of its own, aligned as it must be, and this thread waits
    // until the child needs neither that nor the plan.
    let pid = unsafe {
        libc::clone(
            run,
            top.cast(),
            libc::CLONE_VM | libc::CLONE_VFORK | libc::SIGCHLD,
            std::ptr::from_ref(plan).cast_mut().cast(),
        )
    };
    let started = check(pid);
    // SAFETY: it reads the set.
    unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &raw const before, std::ptr::null_mut()) };
    drop(stack);

    let pid = started.map_err(io::Error::from_raw_os_error)?;
    match plan.error.load(Ordering::Relaxed) {
        0 => Ok(pid),
        error => {
            let _ = reap(pid, 0);
            Err(io::Error::from_raw_os_error(error))
        }
    }
}

/// Collects a child that has ended. Returns `None` if it hasn't.
///
/// # Arguments
///
/// * `pid` - The child.
/// * `flags` - `WNOHANG` not to wait for its end.
fn reap(pid: ProcessId, flags: c_int) -> io::Result<Option<ExitStatus>> {
    loop {
        let mut status = 0;
        // SAFETY: it writes to a place that lives long enough.
        match check(unsafe { libc::waitpid(pid, &raw mut status, flags) }) {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(ExitStatus::from_raw(status))),
            Err(libc::EINTR) => {}
            Err(error) => return Err(io::Error::from_raw_os_error(error)),
        }
    }
}

/// Returns a descriptor that can be read once a child has ended, if the system has such ones.
fn watch(pid: ProcessId) -> Option<Arc<OwnedFd>> {
    // SAFETY: it takes numbers.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, libc::PIDFD_NONBLOCK) };
    let fd = c_int::try_from(fd).ok().filter(|fd| *fd >= 0)?;
    // SAFETY: it's a new one, that nobody else has.
    Some(Arc::new(unsafe { OwnedFd::from_raw_fd(fd) }))
}

/// A program that the shell has started. When it's dropped before the program has ended, the
/// program goes on, and is still collected once it ends.
pub(crate) struct Child {
    pid: ProcessId,
    /// Readable once the program has ended.
    end: Option<Arc<OwnedFd>>,
    /// Whether it has been collected.
    is_over: bool,
    /// Whether the program ends when this is dropped.
    is_killed_on_drop: bool,
}

impl Child {
    /// Starts a program.
    ///
    /// # Arguments
    ///
    /// * `request` - The program.
    pub(crate) fn start(request: LaunchRequest) -> io::Result<Self> {
        let text = |text: OsString| CString::new(text.into_vec()).map_err(io::Error::from);
        let texts = |texts: Vec<OsString>| {
            texts
                .into_iter()
                .map(text)
                .collect::<io::Result<Vec<CString>>>()
        };
        let pointers = |texts: &[CString]| -> Vec<*const c_char> {
            let texts = texts.iter().map(|text| text.as_ptr());
            texts.chain([std::ptr::null()]).collect()
        };

        let mut args = vec![request.argv0];
        args.extend(request.args);
        let args = texts(args)?;

        let mut duplicates = vec![];
        let descriptors = descriptors(&request.open_files, &mut duplicates)?;
        let closed: Vec<_> = (OpenFiles::STDIN_FD..=OpenFiles::STDERR_FD)
            .filter(|fd| request.open_files.try_fd(*fd).is_none())
            .collect();

        let plan = Plan {
            program: &text(request.program.into_os_string())?,
            working_dir: &text(request.working_dir.into_os_string())?,
            place: &request.place,
            args: &pointers(&args),
            env: &request.env.pointers()?,
            descriptors: &descriptors,
            past_descriptors: descriptors.iter().map(|it| it.to + 1).max().unwrap_or(0),
            closed: &closed,
            process_group: request.process_group,
            ignored_signals: &request.ignored_signals,
            heeded_signals: &request.heeded_signals,
            limits: request.limits.resources(),
            error: AtomicI32::new(0),
        };
        let pid = request.limits.with_file_mask(|| begin(&plan))?;
        Ok(Self {
            pid,
            end: watch(pid),
            is_over: false,
            is_killed_on_drop: request.kill_on_drop,
        })
    }

    /// Returns what can be read once the program has ended.
    pub(crate) const fn end(&self) -> Option<&Arc<OwnedFd>> {
        self.end.as_ref()
    }

    /// Returns the program's process ID.
    pub(crate) const fn pid(&self) -> ProcessId {
        self.pid
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = reap(self.pid, libc::WNOHANG);
        self.is_over = !matches!(status, Ok(None));
        status
    }

    /// Waits until the program has ended.
    pub(crate) async fn wait(mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.try_wait()? {
            return Ok(status);
        }
        // SAFETY: the descriptor is open until `AsyncFd` drops it.
        let end = self.end.take().and_then(|end| unsafe {
            AsyncFd::register_with_interest(end, Interest::READABLE).ok()
        });
        if let Some(end) = end {
            let _ = end.readable().await?;
        }
        // Heard from before the first look, so that no end is missed.
        let mut ends = None;
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            match &mut ends {
                None => {
                    ends = Some(sys::signal::chld_signal_listener().map_err(io::Error::other)?);
                }
                Some(ends) => _ = ends.recv().await,
            }
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if self.is_over {
            return;
        }
        if self.is_killed_on_drop {
            // SAFETY: it takes numbers. Nobody has collected the child, so that the ID is its.
            unsafe { libc::kill(self.pid, libc::SIGKILL) };
        }
        if matches!(self.try_wait(), Ok(None)) {
            let pid = self.pid;
            // Without a thread for it, it's collected once this process has ended.
            let _ = std::thread::Builder::new()
                .name("child".to_owned())
                .stack_size(WAITING_STACK)
                .spawn(move || reap(pid, 0));
        }
    }
}

/// Returns what the child's descriptors are to be.
///
/// # Arguments
///
/// * `files` - The files the program starts with.
/// * `duplicates` - Gets descriptors that must stay open until it has started.
fn descriptors(files: &OpenFiles, duplicates: &mut Vec<OwnedFd>) -> io::Result<Vec<Descriptor>> {
    let mut found = vec![];
    for (to, file) in files.iter_fds() {
        let from = if matches!(file, OpenFile::Stream(_)) {
            let duplicate = file
                .clone()
                .try_clone_to_owned()
                .map_err(io::Error::other)?;
            let from = duplicate.as_raw_fd();
            duplicates.push(duplicate);
            from
        } else {
            let fd = file.try_borrow_as_fd().map_err(io::Error::other)?;
            fd.as_raw_fd()
        };
        found.push((from, to));
    }
    let is_target = |fd: c_int, own: c_int| found.iter().any(|(_, to)| *to == fd && *to != own);
    Ok(found
        .iter()
        .map(|(from, to)| Descriptor {
            from: AtomicI32::new(*from),
            to: *to,
            is_in_the_way: from != to && is_target(*from, *to),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::{
        fs::File,
        io::{Read as _, Write as _},
        path::PathBuf,
        sync::Arc,
    };

    use crate::limits::Limits;

    /// Returns a request for a shell that runs `script`, with nothing for its standard streams.
    fn request(script: &str) -> LaunchRequest {
        LaunchRequest {
            program: PathBuf::from("/bin/sh"),
            argv0: "a name".into(),
            args: vec!["-c".into(), script.into()],
            env: [("B", "2"), ("A", "1"), ("B", "3")]
                .map(|(name, value)| (name.into(), value.into()))
                .into_iter()
                .collect(),
            working_dir: PathBuf::from("/"),
            place: Place::default(),
            open_files: OpenFiles::default(),
            process_group: ProcessGroup::Inherit,
            ignored_signals: vec![],
            heeded_signals: vec![],
            limits: Limits::default(),
            kill_on_drop: false,
        }
    }

    /// Runs `request`, and returns what it writes to descriptor 1 and how it ends.
    async fn run(mut request: LaunchRequest) -> (String, ExitStatus) {
        let (mut reader, writer) = std::io::pipe().unwrap();
        request
            .open_files
            .set_fd(1, OpenFile::PipeWriter(Arc::new(writer)));
        let child = Child::start(request).unwrap();
        let mut text = String::new();
        reader.read_to_string(&mut text).unwrap();
        (text, child.wait().await.unwrap())
    }

    #[tokio::test]
    async fn a_program_starts_with_what_it_is_given() {
        let mut given = request("echo $0 $A $B; pwd; umask; ulimit -c; kill -INT $$; exit 7");
        given.working_dir = PathBuf::from("/usr");
        given.ignored_signals = vec![libc::SIGINT];
        given.limits.set_file_mask(0o27);
        let resource = nix::sys::resource::Resource::RLIMIT_CORE as c_int;
        let none = Limit { soft: 0, hard: 0 };
        given.limits.set_resource(resource, none).unwrap();
        let (text, status) = run(given).await;
        assert_eq!(text, "a name 1 3\n/usr\n0027\n0\n");
        assert_eq!(status.code(), Some(7));

        let (_, status) = run(request("kill -INT $$; exit 7")).await;
        assert_eq!(status.signal(), Some(libc::SIGINT));
    }

    #[tokio::test]
    async fn a_program_starts_in_a_folder_that_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let mut given = request("stat -c %h .; echo $0");
        given.working_dir = dir.path().to_owned();
        given.place = Place::of(dir.path());
        dir.close().unwrap();
        assert_eq!(run(given).await.0, "0\na name\n");
    }

    #[tokio::test]
    async fn descriptors_trade_places() {
        let file = |text: &str| {
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(text.as_bytes()).unwrap();
            io::Seek::rewind(&mut file).unwrap();
            file
        };
        let files: Vec<File> = ["a", "b", "c"].map(file).into();
        let numbers: Vec<_> = files.iter().map(|file| file.as_raw_fd()).collect();
        let mut given = request("");
        let mut script = String::new();
        for (at, file) in files.into_iter().enumerate() {
            let to = numbers[(at + 1) % 3];
            given.open_files.set_fd(to, OpenFile::File(Arc::new(file)));
            script.extend(["cat /dev/fd/", &to.to_string(), "; "]);
        }
        script.push_str("[ -e /proc/self/fd/0 ] || echo closed");
        given.args[1] = script.into();
        assert_eq!(run(given).await.0, "abcclosed\n");
    }

    #[tokio::test]
    async fn why_a_program_does_not_start_is_told() {
        let mut missing = request("");
        missing.program = PathBuf::from("/no/such/program");
        let mut no_folder = request("");
        no_folder.working_dir = PathBuf::from("/no/such/folder");
        let mut no_group = request("");
        no_group.process_group = ProcessGroup::Join(i32::MAX);
        let errors = [
            (missing, libc::ENOENT),
            (no_folder, libc::ENOENT),
            (no_group, libc::EPERM),
        ];
        for (request, expected) in errors {
            let error = Child::start(request).err().unwrap();
            assert!(
                [Some(expected), Some(libc::ESRCH)].contains(&error.raw_os_error()),
                "{error}"
            );
        }
        let error = Child::start(request("a\0b")).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[tokio::test]
    async fn a_dropped_child_is_collected() {
        let is_child = |pid| {
            // SAFETY: zeros are a valid value.
            let mut info = unsafe { std::mem::zeroed() };
            let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
            // SAFETY: it writes to a place that lives long enough, and leaves the child as it is.
            unsafe { libc::waitid(libc::P_PID, pid, &raw mut info, flags) == 0 }
        };
        for kill_on_drop in [false, true] {
            let mut given = request(if kill_on_drop { "sleep 60" } else { "sleep .2" });
            given.kill_on_drop = kill_on_drop;
            let child = Child::start(given).unwrap();
            let pid = child.pid().cast_unsigned();
            drop(child);
            let begun = std::time::Instant::now();
            while is_child(pid) {
                assert!(begun.elapsed().as_secs() < 20, "it's still there");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }
}
