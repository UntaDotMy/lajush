//! `sleep`: the system's own where it has one, for what a signal does to a shell depends on whether the program it waits for ended by it too. In-process elsewhere.

use std::io::Write as _;
use std::time::Duration;

use brush_core::builtins::{Builtin, ContentOptions, ContentType, Invocation, ParseArgs, Successor, UsageError};
use brush_core::commands::{CommandArg, ExecutionContext};
use brush_core::extensions::ShellExtensions;
use brush_core::sys::signal::Signal;
use brush_core::traps::TrapSignal;
use brush_core::{ExecutionResult, Shell};

use crate::getopt::{Item, Spec, scan};

const SPEC: Spec = Spec { flags: "", valued: "", long: &[("help", false), ("version", false)], optional: &[] };

/// The `sleep` builtin: wait for a time.
pub struct Sleep {
    args: Vec<CommandArg>,
}

impl ParseArgs for Sleep {
    /// Its help. @param name: its name. @param content_type: which part. @param _options: how it is shown.
    fn content(name: &str, content_type: ContentType, _options: &ContentOptions) -> Result<String, brush_core::Error> {
        Ok(match content_type {
            ContentType::ShortDescription => format!("{name} - wait for a time\n"),
            _ => String::new(),
        })
    }

    /// Takes the arguments as they are. @param invocation: they.
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Self { args: invocation.into_args() })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Sleep {
    type Error = brush_core::Error;

    /// Waits. @param context: the running command.
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let status = match read(&crate::builtin_io::arg_texts(&self.args)) {
            Ask::Wait(time) => {
                wait(time).await;
                0
            }
            Ask::Never => std::future::pending().await,
            Ask::Say(text) => {
                context.stdout().write_all(text.as_bytes())?;
                0
            }
            Ask::Wrong(messages) => {
                let mut err = context.stderr();
                for message in messages {
                    writeln!(err, "sleep: {message}")?;
                }
                writeln!(err, "Try 'sleep --help' for more information.")?;
                1
            }
        };
        Ok(ExecutionResult::new(status))
    }
}

/// Waits as long as it is told to, and no longer: a timer of the runtime ends only with a tick of the clock on Windows, 15.6 milliseconds apart, so the last stretch is a thread's sleep there, which has a finer clock. @param time: how long.
async fn wait(time: Duration) {
    #[cfg(windows)]
    {
        const LAST: Duration = Duration::from_millis(40);
        const TICK: Duration = Duration::from_millis(16);
        let began = std::time::Instant::now();
        if time > LAST {
            tokio::time::sleep(time - TICK).await;
        }
        let rest = time.saturating_sub(began.elapsed());
        if !rest.is_zero() {
            let _ = tokio::task::spawn_blocking(move || std::thread::sleep(rest)).await;
        }
    }
    #[cfg(not(windows))]
    if !time.is_zero() {
        tokio::time::sleep(time).await;
    }
}

/// What sleeps in its place: the system's own program where it has one, and a process of lajush's where others can see that there is none. @param shell: the shell. @param args: the name `sleep` and its arguments.
pub(crate) fn successor<SE: ShellExtensions>(shell: &mut Shell<SE>, args: &[CommandArg]) -> Option<Successor<SE>> {
    let is_known = cfg!(unix) && shell.find_first_executable_in_path_using_cache("sleep").is_some();
    (is_known || is_seen(shell)).then(|| crate::bundled::successor(shell, args)).flatten()
}

/// Whether others can see that it is a process: in a job, under job control, and where the shell has a trap for an interrupt, which ends the program first. @param shell: the shell.
fn is_seen<SE: ShellExtensions>(shell: &Shell<SE>) -> bool {
    crate::background::current().is_some()
        || shell.options().enable_job_control
        || shell.signals().handles(TrapSignal::Signal(Signal::SIGINT))
}

/// What the arguments ask for.
#[derive(Debug, PartialEq)]
enum Ask {
    Wait(Duration),
    /// Longer than any time there is.
    Never,
    Say(String),
    Wrong(Vec<String>),
}

/// Reads the arguments: the times are added up. @param args: them.
fn read(args: &[String]) -> Ask {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (mut whole, mut wrong, mut count) = (0.0, Vec::new(), 0);
    for item in scan(&args, &SPEC) {
        match item {
            Ok(Item::Operand(text)) => {
                count += 1;
                match crate::timeout::seconds(&text) {
                    Ok(seconds) => whole += seconds,
                    Err(message) => wrong.push(message),
                }
            }
            Ok(Item::Long("help", _)) => return Ask::Say(USAGE.to_owned()),
            Ok(_) => return Ask::Say(format!("sleep (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Err(message) => return Ask::Wrong(vec![message]),
        }
    }
    if count == 0 {
        wrong.push("missing operand".to_owned());
    }
    if !wrong.is_empty() {
        return Ask::Wrong(wrong);
    }
    Duration::try_from_secs_f64(whole).map_or(Ask::Never, Ask::Wait)
}

const USAGE: &str = "Usage: sleep NUMBER[SUFFIX]...
Wait for NUMBER seconds, which may have a fraction. SUFFIX is s for seconds, m
for minutes, h for hours or d for days. Several times are added up.

      --help     display this help and exit
      --version  output version information and exit
";

#[cfg(test)]
mod tests {
    use super::*;

    /// What some arguments ask for. @param words: them, a space between two.
    fn asked(words: &str) -> Ask {
        read(&words.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
    }

    #[test]
    fn times_are_added_up() {
        assert_eq!(asked("1"), Ask::Wait(Duration::from_secs(1)));
        assert_eq!(asked("0.5 .25 1m 1h"), Ask::Wait(Duration::from_millis(3_660_750)));
        assert_eq!(asked("0 0d"), Ask::Wait(Duration::ZERO));
        assert_eq!(asked("0x1p-2"), Ask::Wait(Duration::from_millis(250)));
        assert_eq!(asked("1 infinity"), Ask::Never);
        assert_eq!(asked("1e300d"), Ask::Never);
    }

    #[test]
    fn every_wrong_time_is_told() {
        // @param messages: what is wrong.
        let wrong = |messages: &[&str]| Ask::Wrong(messages.iter().map(|&message| message.to_owned()).collect());
        assert_eq!(asked(""), wrong(&["missing operand"]));
        assert_eq!(asked("x 1 1y"), wrong(&["invalid time interval 'x'", "invalid time interval '1y'"]));
        assert_eq!(asked("-- -1"), wrong(&["invalid time interval '-1'"]));
        assert_eq!(asked("-1"), wrong(&["invalid option -- '1'"]));
    }
}
