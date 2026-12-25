//! Command timing, and formatting dates and times.

use std::fmt::Write as _;
use std::io::Write as _;
use std::time::Duration;

use crate::{ExecutionParameters, Shell, error, extensions};

struct StopwatchTime {
    now: std::time::SystemTime,
    self_user: Duration,
    self_system: Duration,
    children_user: Duration,
    children_system: Duration,
}

impl StopwatchTime {
    #[allow(clippy::unchecked_time_subtraction)]
    fn minus(&self, other: &Self) -> Result<StopwatchTiming, error::Error> {
        let user = (self.self_user - other.self_user) + (self.children_user - other.children_user);
        let system =
            (self.self_system - other.self_system) + (self.children_system - other.children_system);

        Ok(StopwatchTiming {
            wall: self.now.duration_since(other.now)?,
            user,
            system,
        })
    }
}

pub(crate) struct Stopwatch {
    start: StopwatchTime,
}

impl Stopwatch {
    pub fn stop(&self) -> Result<StopwatchTiming, error::Error> {
        let end = get_current_stopwatch_time()?;
        end.minus(&self.start)
    }
}
pub(crate) struct StopwatchTiming {
    pub wall: Duration,
    pub user: Duration,
    pub system: Duration,
}

pub(crate) fn start_timing() -> Result<Stopwatch, error::Error> {
    Ok(Stopwatch {
        start: get_current_stopwatch_time()?,
    })
}

fn get_current_stopwatch_time() -> Result<StopwatchTime, error::Error> {
    let now = std::time::SystemTime::now();
    let (self_user, self_system) = crate::sys::resource::get_self_user_and_system_time()?;
    let (children_user, children_system) =
        crate::sys::resource::get_children_user_and_system_time()?;

    Ok(StopwatchTime {
        now,
        self_user,
        self_system,
        children_user,
        children_system,
    })
}

/// What `time` says without `TIMEFORMAT`.
const FORMAT: &str = "\nreal\t%3lR\nuser\t%3lU\nsys\t%3lS";

/// What `time -p` says.
const POSIX_FORMAT: &str = "real %2R\nuser %2U\nsys %2S";

/// What `time` says of the shell itself, where no command follows, in POSIX mode.
const OWN_FORMAT: &str = "user\t%2lU\nsys\t%2lS";

/// The measuring of a command that `time` stands before.
pub(crate) struct Timer {
    stopwatch: Stopwatch,
    params: ExecutionParameters,
    is_posix: bool,
    is_of_shell: bool,
}

impl Timer {
    /// Starts measuring.
    ///
    /// # Arguments
    ///
    /// * `params` - The command's parameters, which lead to where the times are written.
    /// * `is_posix` - Whether it's `time -p`.
    /// * `is_of_shell` - Whether no command follows, which has POSIX mode tell of the shell.
    pub fn start(
        params: &ExecutionParameters,
        is_posix: bool,
        is_of_shell: bool,
    ) -> Result<Self, error::Error> {
        let mut stopwatch = start_timing()?;
        if is_of_shell {
            stopwatch.start.self_user = Duration::ZERO;
            stopwatch.start.self_system = Duration::ZERO;
            stopwatch.start.children_user = Duration::ZERO;
            stopwatch.start.children_system = Duration::ZERO;
        }
        Ok(Self {
            stopwatch,
            params: params.clone(),
            is_posix,
            is_of_shell,
        })
    }

    /// Writes the times up to now, as `TIMEFORMAT` has them.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    pub fn report(
        self,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> Result<(), error::Error> {
        let own = shell.env_str("TIMEFORMAT");
        let format = match &own {
            _ if self.is_posix => POSIX_FORMAT,
            Some(own) => own,
            None if self.is_of_shell => OWN_FORMAT,
            None => FORMAT,
        };
        if format.is_empty() {
            return Ok(());
        }
        match describe(format, &self.stopwatch.stop()?) {
            Ok(text) => {
                if let Some(mut file) = self.params.try_stderr(shell) {
                    let _ = file.write_all(&crate::rawbytes::encode(&text));
                }
            }
            Err(sign) => shell.complain(
                &self.params,
                None,
                format_args!("TIMEFORMAT: `{sign}': invalid format character"),
            ),
        }
        Ok(())
    }
}

/// Returns a line with times in it, as a format such as that of `TIMEFORMAT` has them, or the
/// character that it doesn't know. As in bash, a zero byte stands for the end of the format.
///
/// # Arguments
///
/// * `format` - The format.
/// * `timing` - The times.
fn describe(format: &str, timing: &StopwatchTiming) -> Result<String, char> {
    let mut text = String::with_capacity(format.len() + 32);
    let mut signs = format.chars().peekable();
    while let Some(sign) = signs.next() {
        if sign != '%' || signs.peek().is_none() {
            text.push(sign);
            continue;
        }
        let mut next = || signs.next().unwrap_or('\0');
        let mut kind = next();
        if kind == '%' {
            text.push(kind);
            continue;
        }
        if kind == 'P' {
            let share = share_used(timing);
            let _ = std::write!(text, "{}.{:02}", share / 100, share % 100);
            continue;
        }
        let mut digits = 3;
        if let Some(digit) = kind.to_digit(10) {
            digits = digit.min(3);
            kind = next();
        }
        let has_minutes = kind == 'l';
        if has_minutes {
            kind = next();
        }
        let time = match kind {
            'R' | 'E' => timing.wall,
            'U' => timing.user,
            'S' => timing.system,
            _ => return Err(kind),
        };
        push_time(&mut text, time, digits, has_minutes);
    }
    text.push('\n');
    Ok(text)
}

/// Returns how much of the time that has passed a processor was used, in hundredths of a percent.
fn share_used(timing: &StopwatchTiming) -> u128 {
    let used = (timing.user + timing.system).as_micros() * 10_000;
    used.checked_div(timing.wall.as_micros())
        .map_or(0, |share| share.min(10_000))
}

/// Writes a time, rounded to milliseconds, as bash does.
///
/// # Arguments
///
/// * `text` - Gets it.
/// * `time` - The time.
/// * `digits` - How many digits behind the point there are, up to three.
/// * `has_minutes` - Whether it's in minutes and seconds, each with its letter.
fn push_time(text: &mut String, time: Duration, digits: u32, has_minutes: bool) {
    let millis = (time.as_micros() + 500) / 1000;
    let (mut seconds, fraction) = (millis / 1000, millis % 1000);
    if has_minutes {
        let _ = std::write!(text, "{}m", seconds / 60);
        seconds %= 60;
    }
    let _ = std::write!(text, "{seconds}");
    let _ = match digits {
        0 => Ok(()),
        1 => std::write!(text, ".{}", fraction / 100),
        2 => std::write!(text, ".{:02}", fraction / 10),
        _ => std::write!(text, ".{fraction:03}"),
    };
    if has_minutes {
        text.push('s');
    }
}

/// Returns a time in minutes and seconds, as `times` shows it.
///
/// # Arguments
///
/// * `duration` - The time.
pub fn format_duration_non_posixly(duration: &Duration) -> String {
    let mut text = String::new();
    push_time(&mut text, *duration, 3, true);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_time() {
        assert_eq!(
            format_duration_non_posixly(&Duration::from_millis(0)),
            "0m0.000s"
        );
        assert_eq!(
            format_duration_non_posixly(&Duration::from_millis(1)),
            "0m0.001s"
        );
        assert_eq!(
            format_duration_non_posixly(&Duration::from_millis(123)),
            "0m0.123s"
        );
        assert_eq!(
            format_duration_non_posixly(&Duration::from_millis(1234)),
            "0m1.234s"
        );
        assert_eq!(
            format_duration_non_posixly(&Duration::from_millis(12345)),
            "0m12.345s"
        );
        assert_eq!(
            format_duration_non_posixly(&Duration::from_millis(123_456)),
            "2m3.456s"
        );
        assert_eq!(
            format_duration_non_posixly(&Duration::from_millis(1_234_567)),
            "20m34.567s"
        );

        assert_eq!(
            format_duration_non_posixly(&Duration::from_micros(1)),
            "0m0.000s"
        );
        assert_eq!(
            format_duration_non_posixly(&Duration::from_micros(499)),
            "0m0.000s"
        );
        assert_eq!(
            format_duration_non_posixly(&Duration::from_micros(59_999_500)),
            "1m0.000s"
        );
        assert_eq!(
            format_duration_non_posixly(&Duration::from_micros(1001)),
            "0m0.001s"
        );
    }

    #[test]
    fn a_format_says_what_is_shown_of_the_times() {
        let timing = StopwatchTiming {
            wall: Duration::from_millis(83_456),
            user: Duration::from_millis(1239),
            system: Duration::from_millis(5),
        };
        for (format, text) in [
            ("%R", "83.456"),
            ("%E|%U|%S", "83.456|1.239|0.005"),
            ("%0R|%1R|%2R|%9R", "83|83.4|83.45|83.456"),
            ("%lR|%0lU|%2lS", "1m23.456s|0m1s|0m0.00s"),
            ("%P%%", "1.49%"),
            ("a\tb%", "a\tb%"),
            ("$x", "$x"),
        ] {
            assert_eq!(
                describe(format, &timing),
                Ok(format!("{text}\n")),
                "{format}"
            );
        }
        for (format, sign) in [("%q", 'q'), ("%3", '\0'), ("%4lq", 'q'), ("%2P", 'P')] {
            assert_eq!(describe(format, &timing), Err(sign), "{format}");
        }
    }
}
