//! Tells whether what a command left goes on working. The reply waits a moment for what that is about to write; a server that waits for calls would only hold it up, and a `sleep` is known to write nothing.

use std::time::{Duration, Instant};

/// For how long it has to have done next to nothing.
const CALM: Duration = Duration::from_millis(20);

/// The longest time between two looks at it.
const LOOK: Duration = Duration::from_millis(5);

/// The time before the first look, which finds what only sleeps. The next ones come twice as late each time.
const FIRST: Duration = Duration::from_micros(200);

/// So much later than asked for a look tells of a busy machine, on which what does nothing may only wait for its turn.
const LATE: Duration = Duration::from_millis(40);

/// The processor time that is next to nothing between two looks, a tenth of a millisecond: in nanoseconds, or in turns of the processor.
const LITTLE: u64 = if cfg!(windows) { 300_000 } else { 100_000 };

/// What the looks at it said so far.
#[derive(Default)]
pub(crate) struct Calm {
    /// The last look: when, and the processor time used by then.
    last: Option<(Instant, u64)>,
    /// Since when it has done next to nothing.
    since: Option<Instant>,
    /// How many looks there were.
    looks: u32,
}

/// Whether programs write nothing for longer than a reply would wait: each is a `sleep` with time left. @param programs: them.
fn are_asleep(programs: &[u32]) -> bool {
    !programs.is_empty() && programs.iter().all(|&pid| crate::sleep::left(pid).is_some_and(|left| left > CALM + LOOK))
}

impl Calm {
    /// How long to wait until the next look.
    pub(crate) fn pause(&self) -> Duration {
        LOOK.min(FIRST * (1 << self.looks.min(8)))
    }

    /// Has a look. @param programs: the programs that the command left; what goes on in this process is seen as well. @param is_inside: whether any of what it left runs in this process. @returns whether all of it has been calm for long enough. Programs that sleep are so at once where it is they who hold the pipe that is still open, and not one that is about to end; and if a list of commands in this process waits for them, one look later.
    pub(crate) fn look(&mut self, programs: &[u32], is_inside: bool) -> bool {
        self.looks += 1;
        let are_asleep = are_asleep(programs);
        if are_asleep && !is_inside && programs.iter().any(|&pid| crate::sleep::holds_pipe(pid)) {
            return true;
        }
        let others = programs.iter().filter_map(|&pid| crate::job::time_used(pid));
        let used = others.fold(crate::job::time_used_beside(), u64::wrapping_add);
        self.told(Instant::now(), used, if are_asleep && is_inside { LOOK } else { CALM })
    }

    /// Takes what a look said. @param now: when it was. @param used: the processor time used by then. @param enough: for how long it has to have been calm.
    fn told(&mut self, now: Instant, used: u64, enough: Duration) -> bool {
        let last = self.last.replace((now, used));
        let is_calm = last.is_some_and(|(then, before)| now - then < LATE && used.abs_diff(before) <= LITTLE);
        let since = self.since.filter(|_| is_calm).or(last.filter(|_| is_calm).map(|(then, _)| then));
        self.since = since;
        since.is_some_and(|since| now - since >= enough)
    }
}

#[cfg(test)]
mod tests {
    use super::{CALM, Calm, LATE, LITTLE, LOOK};
    use std::time::{Duration, Instant};

    /// The look at which it is found to be calm. @param used: the processor time used between two looks, in turn. @param every: the time between them.
    fn found(used: &[u64], every: Duration) -> Option<usize> {
        let (mut calm, mut now, mut total) = (Calm::default(), Instant::now(), 0);
        used.iter().position(|used| {
            now += every;
            total += used;
            calm.told(now, total, CALM)
        })
    }

    #[test]
    fn what_does_nothing_is_calm_once_it_has_done_so_for_a_while() {
        let looks = CALM.div_duration_f64(LOOK) as usize;
        assert_eq!(found(&[0; 9], LOOK), Some(looks));
        assert_eq!(found(&[LITTLE; 9], LOOK), Some(looks));
        assert_eq!(found(&[0, 0, LITTLE + 1, 0, 0, 0, 0, 0, 0], LOOK), Some(looks + 2));
        assert_eq!(found(&[LITTLE + 1; 99], LOOK), None);
        assert_eq!(found(&[0; 99], LATE), None);
    }

    /// A `sleep` is known by what it is, whatever else runs, and only while it has time left.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_sleep_with_time_left_is_known() {
        // @param program: the program. @param args: its arguments.
        let start = |program: &str, args: &[&str]| {
            let piped = std::process::Stdio::piped;
            std::process::Command::new(program)
                .args(args)
                .stdin(piped())
                .stdout(piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let mut long = [start("sleep", &["60"]), start("/bin/sleep", &["1m", "0.5"]), start("sleep", &["infinity"])];
        let mut short = [start("sleep", &["0.01"]), start("cat", &[]), start("sh", &["-c", "read x; exit 1", "sleep", "60"])];
        let long_ids: Vec<u32> = long.iter().map(std::process::Child::id).collect();
        let is_known = super::are_asleep(&long_ids);
        let at_first_sight = [false, true].map(|is_inside| Calm::default().look(&long_ids, is_inside));
        let mut silent = std::process::Command::new("sleep")
            .arg("60")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let is_silent_in_the_way = !Calm::default().look(&[silent.id()], false);
        silent.kill().unwrap();
        silent.wait().unwrap();
        let others: Vec<bool> = short.iter().map(|child| super::are_asleep(&[long_ids[0], child.id()])).collect();
        for child in long.iter_mut().chain(&mut short) {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        assert!(is_known && !super::are_asleep(&[]) && !super::are_asleep(&long_ids));
        assert_eq!(others, [false; 3]);
        assert_eq!((at_first_sight, is_silent_in_the_way), ([true, false], true));
    }

    /// The thread that looks does not count, but others of this process do.
    #[test]
    fn a_thread_that_works_is_seen() {
        let done = std::sync::atomic::AtomicBool::new(false);
        let begun = Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    std::hint::spin_loop();
                }
            });
            let mut calm = Calm::default();
            while begun.elapsed() < CALM * 3 {
                assert!(!calm.look(&[], true));
                std::thread::sleep(LOOK);
            }
            done.store(true, std::sync::atomic::Ordering::Relaxed);
        });
    }
}
