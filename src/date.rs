//! `date` after GNU coreutils 9.12: options, texts for a date, formats and messages. See `docs/file-tools.md`.

use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::time::SystemTime;

use brush_core::strftime::Moment;
use jiff::tz::TimeZone;

use crate::builtin_io::{About, gnu_quote};
use crate::getopt::{Item, Spec, argmatch, scan};
use crate::ls::quotef;
use crate::tool::{Io, tool};
use crate::{clock, when};

tool!(Date, "date", "show or set the date and time", run);

const SPEC: Spec = Spec {
    flags: "Ru",
    valued: "dfI::rs",
    long: &[
        ("date", true),
        ("debug", false),
        ("file", true),
        ("iso-8601", false),
        ("reference", true),
        ("resolution", false),
        ("rfc-email", false),
        ("rfc-822", false),
        ("rfc-2822", false),
        ("rfc-3339", true),
        ("set", true),
        ("uct", false),
        ("utc", false),
        ("universal", false),
        ("help", false),
        ("version", false),
    ],
    optional: &["iso-8601"],
};

const USAGE: &str = "Usage: date [OPTION]... [+FORMAT]
  or:  date [-u|--utc|--universal] [MMDDhhmm[[CC]YY][.ss]]
Show a date and time, or set the system's.

  -d, --date=TEXT       the time that TEXT means, not now
  -f, --file=FILE       the same for each line of FILE
  -r, --reference=FILE  the time FILE was last changed
      --resolution      how finely the system counts time
  -I[TO], --iso-8601[=TO]
                        like 2006-08-14T02:34:56-06:00; TO is date (as without it),
                        hours, minutes, seconds or ns
  -R, --rfc-email       like Mon, 14 Aug 2006 02:34:56 -0600
      --rfc-3339=TO     like 2006-08-14 02:34:56-06:00; TO is date, seconds or ns
  -s, --set=TEXT        set the system's clock to the time that TEXT means
  -u, --utc, --universal
                        show, read or set it in UTC
      --debug           explain how TEXT is read, which only the system's own date does
      --help            show this help
      --version         show the version

TEXT is like '2024-02-29 16:21:42', 'next friday', '3 days ago' or '@1700000000'.

In FORMAT these stand for:
  %Y %m %d  year, month, day        %F  %Y-%m-%d
  %H %M %S  hour, minute, second    %T  %H:%M:%S
  %y %C     year's last, first two  %D  %m/%d/%y
  %I %l %p  hour of 12, AM or PM    %R  %H:%M
  %a %A %u  weekday; 1 is Monday    %b %B  month's name
  %j %V %G  day of the year, week and its year by ISO 8601
  %s %N     seconds since 1970, nanoseconds
  %z %:z %Z time zone: +hhmm, +hh:mm, its name
  %n %t %%  a new line, a tab, a %
Between % and the letter: - no padding, _ spaces, 0 zeros, + zeros and a sign for
years beyond 9999, ^ capitals, # the other case; then a width.
";

/// The time to show or to set.
enum Source {
    Now,
    Resolution,
    Text(String),
    Lines(String),
    ChangeOf(String),
    /// `MMDDhhmm[[CC]YY][.ss]`.
    Stamp(String),
}

/// How a time is shown.
struct Style {
    format: String,
    zone: TimeZone,
}

/// Runs `date`; returns its status. @param io: the command's streams; @param args: its arguments.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let mut sources = [None, None, None, None];
    let (mut set, mut format) = (None, None);
    let (mut is_utc, mut is_debug) = (false, false);
    let mut operands = Vec::new();
    for item in scan(args, &SPEC) {
        let item = match item {
            Ok(item) => item,
            Err(message) => return io.misused("date", &message),
        };
        match item {
            Item::Short('d', text) | Item::Long("date", text) => sources[0] = text.map(Source::Text),
            Item::Short('f', name) | Item::Long("file", name) => sources[1] = name.map(Source::Lines),
            Item::Short('r', name) | Item::Long("reference", name) => sources[2] = name.map(Source::ChangeOf),
            Item::Long("resolution", _) => sources[3] = Some(Source::Resolution),
            Item::Short('s', text) | Item::Long("set", text) => set = text,
            Item::Short('u', _) | Item::Long("uct" | "utc" | "universal", _) => is_utc = true,
            Item::Short('R', _) | Item::Long("rfc-email" | "rfc-822" | "rfc-2822", _) => {
                format = Some("%a, %d %b %Y %H:%M:%S %z".to_owned())
            }
            Item::Short('I', to) | Item::Long("iso-8601", to) => match iso_8601(to.as_deref()) {
                Ok(text) => format = Some(text.to_owned()),
                Err(message) => return io.misused("date", &message),
            },
            Item::Long("rfc-3339", to) => match argmatch("--rfc-3339", &to.unwrap_or_default(), &RFC_3339) {
                Ok(text) => format = Some(text.to_owned()),
                Err(message) => return io.misused("date", &message),
            },
            Item::Long("debug", _) => is_debug = true,
            Item::Long("help", _) => return io.say(USAGE),
            Item::Short(..) | Item::Long(..) => return io.say(concat!("date (lajush) ", env!("CARGO_PKG_VERSION"), "\n")),
            Item::Operand(text) => operands.push(text),
        }
    }
    if is_debug && !io.leave_to_system() {
        io.complain("date", "--debug is only known to the system's own date, and there is none");
        return 1;
    }
    if is_debug {
        return 0;
    }
    let mut asked = sources.into_iter().flatten();
    let source = asked.next();
    if asked.next().is_some() {
        return io.misused("date", "the options to specify dates for printing are mutually exclusive");
    }
    if set.is_some() && source.is_some() {
        return io.misused("date", "the options to print and set the time may not be used together");
    }
    let mut operands = operands.into_iter();
    let first = operands.next();
    if let Some(extra) = operands.next() {
        return io.misused("date", &format!("extra operand {}", gnu_quote(&extra)));
    }
    let mut stamp = None;
    match first {
        Some(text) if text.starts_with('+') => {
            if format.is_some() {
                io.complain("date", "multiple output formats specified");
                return 1;
            }
            format = Some(text[1..].to_owned());
        }
        Some(text) if set.is_some() || source.is_some() => {
            let text = gnu_quote(&text);
            let rule = "when using an option to specify date(s), any non-option\nargument must be a format string beginning with '+'";
            return io.misused("date", &format!("the argument {text} lacks a leading '+';\n{rule}"));
        }
        text => stamp = text.map(Source::Stamp),
    }
    let is_set = set.is_some() || stamp.is_some();
    let source = source.or_else(|| set.map(Source::Text)).or(stamp).unwrap_or(Source::Now);
    let usual = if matches!(source, Source::Resolution) { "%s.%N" } else { "%a %b %e %H:%M:%S %Z %Y" };
    let zone = if is_utc { TimeZone::UTC } else { io.time_zone() };
    let style = Style { format: all_digits(&format.unwrap_or_else(|| usual.to_owned())), zone };
    let then = match source {
        Source::Lines(name) => return lines(io, &name, &style),
        Source::Now => now(),
        Source::Resolution => (0, 1),
        Source::ChangeOf(name) => {
            let path = io.followed(&name);
            match path.metadata().and_then(|meta| meta.modified()).about(&path) {
                Ok(time) => clock::since_1970(time),
                Err(e) => {
                    io.complain_io("date", &quotef(&name), &e);
                    return 1;
                }
            }
        }
        Source::Text(text) => match when::meant(&text, now(), &style.zone) {
            Some(then) => then,
            None => return invalid(io, &text),
        },
        Source::Stamp(text) => match when::stamp(&text, true, now().0, &style.zone) {
            Some(then) => (then, 0),
            None => return invalid(io, &text),
        },
    };
    let mut status = 0;
    if is_set && let Err(e) = set_clock(then) {
        io.complain_io("date", "cannot set date", &e);
        status = 1;
    }
    status | show(io, then, &style)
}

const RFC_3339: [(&str, &str); 3] = [("date", "%Y-%m-%d"), ("seconds", "%Y-%m-%d %H:%M:%S%:z"), ("ns", "%Y-%m-%d %H:%M:%S.%N%:z")];

/// The format of `--iso-8601`. @param to: how exact it is to be.
fn iso_8601(to: Option<&str>) -> Result<&'static str, String> {
    let formats = [
        ("hours", "%Y-%m-%dT%H%:z"),
        ("minutes", "%Y-%m-%dT%H:%M%:z"),
        ("date", "%Y-%m-%d"),
        ("seconds", "%Y-%m-%dT%H:%M:%S%:z"),
        ("ns", "%Y-%m-%dT%H:%M:%S,%N%:z"),
    ];
    to.map_or(Ok("%Y-%m-%d"), |to| argmatch("--iso-8601", to, &formats))
}

/// A format in which `%-N` stands for as many digits as the system counts: all nine. @param format: the format.
fn all_digits(format: &str) -> String {
    let parts: Vec<_> = format.split("%%").map(|part| part.replace("%-N", "%9N")).collect();
    parts.join("%%")
}

/// Refuses a text that is no date; returns the status. @param io: the command's streams; @param text: the text.
fn invalid(io: &mut Io, text: &str) -> u8 {
    io.complain("date", &format!("invalid date {}", gnu_quote(text)));
    1
}

/// Shows the time that each line of a file means; returns the status. @param io: the command's streams; @param name: the file; @param style: how to show them.
fn lines(io: &mut Io, name: &str, style: &Style) -> u8 {
    let shown = if name == "-" { "standard input".to_owned() } else { quotef(name) };
    let input: Box<dyn io::Read> = if name == "-" {
        io.take_stdin()
    } else {
        match io.opener(name)() {
            Ok(input) => input,
            Err(e) => {
                let what = if e.kind() == ErrorKind::IsADirectory { format!("{shown}: read error") } else { shown };
                io.complain_io("date", &what, &e);
                return 1;
            }
        }
    };
    let mut input = BufReader::new(input);
    let mut status = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        match input.read_until(b'\n', &mut line) {
            Ok(0) => return status,
            Ok(_) => {}
            Err(e) => {
                io.complain_io("date", &format!("{shown}: read error"), &e);
                return 1;
            }
        }
        let text = line.split(|b| matches!(b, b'\n' | 0)).next().unwrap_or_default();
        let text = String::from_utf8_lossy(text);
        status |= match when::meant(&text, now(), &style.zone) {
            Some(then) => show(io, then, style),
            None => invalid(io, &text),
        };
    }
}

/// Shows a time on a line of its own; returns the status. @param io: the command's streams; @param then: the time; @param style: how to show it.
fn show(io: &mut Io, then: (i64, u32), style: &Style) -> u8 {
    let moment = Moment::new(then.0, &style.zone);
    let is_shown = when::is_counted(moment.year);
    if is_shown {
        let _ = clock::show(&mut io.out, &style.format, &moment, then.1);
    } else {
        io.complain("date", &format!("time '{}' is out of range", then.0));
    }
    let _ = io.out.write_all(b"\n");
    u8::from(!is_shown)
}

/// The present: seconds since 1970 and nanoseconds.
fn now() -> (i64, u32) {
    clock::since_1970(SystemTime::now())
}

/// Sets the system's clock. @param then: seconds since 1970 and nanoseconds.
#[cfg(unix)]
fn set_clock(then: (i64, u32)) -> io::Result<()> {
    let time = libc::timespec { tv_sec: then.0, tv_nsec: i64::from(then.1) };
    // SAFETY: `time` is read during the call only.
    if unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &raw const time) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Sets the system's clock. @param then: seconds since 1970 and nanoseconds.
#[cfg(windows)]
fn set_clock(then: (i64, u32)) -> io::Result<()> {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::SetSystemTime;

    let utc = Moment::new(then.0, &TimeZone::UTC);
    // @param part: a year, a month, a day or a part of one.
    let word = |part: i64| u16::try_from(part).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput));
    let time = SYSTEMTIME {
        wYear: word(utc.year)?,
        wMonth: word(utc.month)?,
        wDayOfWeek: word(utc.weekday)?,
        wDay: word(utc.day)?,
        wHour: word(utc.second / 3600)?,
        wMinute: word(utc.second / 60 % 60)?,
        wSecond: word(utc.second % 60)?,
        wMilliseconds: word(i64::from(then.1 / 1_000_000))?,
    };
    // SAFETY: `time` is read during the call only.
    if unsafe { SetSystemTime(&raw const time) } != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}
