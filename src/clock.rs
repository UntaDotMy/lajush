//! Shows a moment by a format such as `%Y-%m-%d`, as GNU's `date` and `ls` do in the C locale. See `docs/file-tools.md`.

use std::io::{self, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use brush_core::rawbytes;
use brush_core::strftime::Moment;
use jiff::tz::TimeZone;

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// @param time: a time; @returns the seconds since 1970, rounded down, and nanoseconds.
pub(crate) fn since_1970(time: SystemTime) -> (i64, u32) {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => (after.as_secs().cast_signed(), after.subsec_nanos()),
        Err(e) => {
            let before = e.duration();
            let nanos = before.subsec_nanos();
            let more = u32::from(nanos > 0);
            (-before.as_secs().cast_signed() - i64::from(more), more * 1_000_000_000 - nanos)
        }
    }
}

/// @param then: seconds since 1970 and nanoseconds; @returns the time, if the system can tell it.
#[cfg(windows)]
pub(crate) fn system_time(then: (i64, u32)) -> Option<SystemTime> {
    let seconds = std::time::Duration::from_secs(then.0.unsigned_abs());
    let whole = if then.0 < 0 { UNIX_EPOCH.checked_sub(seconds) } else { UNIX_EPOCH.checked_add(seconds) };
    whole?.checked_add(std::time::Duration::from_nanos(then.1.into()))
}

/// A time shown by a format; nothing in a year that no system can count. @param then: seconds since 1970 and nanoseconds; @param format: the format; @param zone: the time zone to show it in.
pub(crate) fn text(then: (i64, u32), format: &str, zone: &TimeZone) -> Option<String> {
    let moment = Moment::new(then.0, zone);
    let mut text = Vec::new();
    show(&mut text, format, &moment, then.1).ok()?;
    String::from_utf8(text).ok().filter(|_| crate::when::is_counted(moment.year))
}

/// What stands before a value that is shorter than its place.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fill {
    /// Zeros before a number and spaces before a text.
    Usual,
    Spaces,
    Zeros,
    /// Zeros, and a sign before a year that is longer than usual.
    Signed,
    Nothing,
}

/// What the flags and the width of a conversion ask for.
#[derive(Clone, Copy)]
struct Shape {
    fill: Fill,
    width: Option<usize>,
    is_upper: bool,
    is_lower: bool,
}

impl Shape {
    /// As it is without flags.
    const PLAIN: Self = Self { fill: Fill::Usual, width: None, is_upper: false, is_lower: false };

    /// Writes what stands before a value. @param out: gets it; @param count: how many characters are missing.
    fn pad(self, out: &mut dyn Write, count: usize) -> io::Result<()> {
        let with = match self.fill {
            Fill::Nothing => return Ok(()),
            Fill::Zeros | Fill::Signed => b'0',
            Fill::Usual | Fill::Spaces => b' ',
        };
        let piece = [with; 256];
        (0..count.div_ceil(piece.len())).try_for_each(|n| out.write_all(&piece[..piece.len().min(count - n * piece.len())]))
    }

    /// Writes a text. @param out: gets it; @param text: the text.
    fn text(self, out: &mut dyn Write, text: &[u8]) -> io::Result<()> {
        self.pad(out, self.width.unwrap_or(0).saturating_sub(text.len()))?;
        match self {
            Self { is_lower: true, .. } => out.write_all(&text.to_ascii_lowercase()),
            Self { is_upper: true, .. } => out.write_all(&text.to_ascii_uppercase()),
            _ => out.write_all(text),
        }
    }

    /// Writes a number. @param out: gets it; @param number: the number; @param digits: how many characters it usually has, its sign included; @param sign: its sign, if it is to have one; @param colons: how many pairs of digits are set off by a colon.
    fn number(mut self, out: &mut dyn Write, number: u64, digits: usize, sign: &str, colons: usize) -> io::Result<()> {
        let mut text = format!("{number:0least$}", least = 2 * colons + 1);
        (1..=colons).for_each(|pair| text.insert(text.len() - 3 * pair + 1, ':'));
        let missing = self.width.unwrap_or(digits).saturating_sub(text.len() + sign.len());
        if self.fill == Fill::Spaces {
            self.pad(out, missing)?;
        }
        out.write_all(sign.as_bytes())?;
        if self.fill != Fill::Spaces {
            self.fill = if self.fill == Fill::Usual { Fill::Zeros } else { self.fill };
            self.pad(out, missing)?;
        }
        out.write_all(text.as_bytes())
    }

    /// Writes a year or a part of one. @param out: gets it; @param year: the year; @param digits: how many digits it usually has; @param is_negative: whether it is before the year 0.
    fn year(self, out: &mut dyn Write, year: i64, digits: usize, is_negative: bool) -> io::Result<()> {
        let is_long = year.unsigned_abs() >= 10_u64.pow(digits as u32) || self.width.is_some_and(|width| width > digits);
        let sign = match is_negative {
            true => "-",
            false if self.fill == Fill::Signed && is_long => "+",
            false => "",
        };
        self.number(out, year.unsigned_abs(), digits, sign, 0)
    }
}

/// A conversion such as `%-d`, taken apart.
struct Conversion {
    shape: Shape,
    /// Whether `#` asks for the other case.
    is_other_case: bool,
    /// Whether an `E` asks for the years of the language's own era: in English the usual ones, which the system shows a little differently.
    is_of_era: bool,
    /// The colons before `z`.
    colons: usize,
    /// What it stands for; nothing where it is shown as it is written.
    letter: Option<u8>,
}

impl Conversion {
    /// Takes a conversion apart. @param format: a format that begins with `%`; @param is_upper: whether all of it is in capitals; @returns the conversion and its length.
    fn read(format: &[u8], is_upper: bool) -> (Self, usize) {
        let mut found = Self { shape: Shape { is_upper, ..Shape::PLAIN }, is_other_case: false, is_of_era: false, colons: 0, letter: None };
        let mut at = 1;
        while let Some(flag) = format.get(at) {
            match flag {
                b'_' => found.shape.fill = Fill::Spaces,
                b'-' => found.shape.fill = Fill::Nothing,
                b'+' => found.shape.fill = Fill::Signed,
                b'0' => found.shape.fill = Fill::Zeros,
                b'^' => found.shape.is_upper = true,
                b'#' => found.is_other_case = true,
                _ => break,
            }
            at += 1;
        }
        while let Some(digit @ b'0'..=b'9') = format.get(at) {
            let width = found.shape.width.unwrap_or(0).saturating_mul(10).saturating_add(usize::from(digit - b'0'));
            found.shape.width = Some(width.min(i32::MAX as usize));
            at += 1;
        }
        let modifier = format.get(at).copied().filter(|c| matches!(c, b'E' | b'O'));
        at += usize::from(modifier.is_some());
        found.is_of_era = modifier == Some(b'E');
        found.colons = format[at..].iter().take_while(|c| **c == b':').count();
        let Some(letter) = format.get(at + found.colons) else { return (found, format.len().min(at + 1)) };
        let is_known = match (letter, modifier) {
            (b'z', _) => found.colons <= 3,
            _ if found.colons > 0 => return (found, at + 1),
            (b'%', _) if at > 1 => return (found, at),
            (b'%' | b'n' | b't' | b'C' | b'P' | b'p' | b'q' | b'R' | b'r' | b's' | b'T' | b'u' | b'y' | b'Y' | b'Z', _) => true,
            (b'c' | b'x' | b'X', modifier) => modifier != Some(b'O'),
            (b'a' | b'A' | b'D' | b'F', modifier) => modifier.is_none(),
            (
                b'b' | b'B' | b'h' | b'd' | b'e' | b'G' | b'g' | b'H' | b'I' | b'j' | b'k' | b'l' | b'M' | b'm' | b'N' | b'S' | b'U' | b'V'
                | b'W' | b'w',
                modifier,
            ) => modifier != Some(b'E'),
            _ => false,
        };
        found.letter = is_known.then_some(*letter);
        let end = at + found.colons + 1;
        (found, end)
    }
}

/// Writes a moment by a format. @param out: gets it; @param format: the format; @param then: the moment; @param nanos: its nanoseconds.
pub fn show(out: &mut dyn Write, format: &str, then: &Moment, nanos: u32) -> io::Result<()> {
    let clock = Clock { then, nanos };
    clock.show(out, &rawbytes::encode(format), Shape::PLAIN)
}

/// The moment to be shown.
struct Clock<'m> {
    then: &'m Moment,
    nanos: u32,
}

impl Clock<'_> {
    /// Writes the moment by a format. @param out: gets it; @param format: the format; @param whole: how years in it are filled, and whether all of it is in capitals.
    fn show(&self, out: &mut dyn Write, format: &[u8], whole: Shape) -> io::Result<()> {
        let mut rest = format;
        while !rest.is_empty() {
            let plain = rest.iter().position(|c| *c == b'%').unwrap_or(rest.len());
            out.write_all(&rest[..plain])?;
            rest = &rest[plain..];
            if rest.is_empty() {
                break;
            }
            let (conversion, length) = Conversion::read(rest, whole.is_upper);
            match conversion.letter {
                Some(letter) => self.convert(out, &conversion, letter, whole)?,
                None => conversion.shape.text(out, &rest[..length])?,
            }
            rest = &rest[length..];
        }
        Ok(())
    }

    /// Writes what one conversion stands for. @param out: gets it; @param conversion: the conversion; @param letter: what it stands for; @param whole: how years are filled where it doesn't say so itself.
    fn convert(&self, out: &mut dyn Write, conversion: &Conversion, letter: u8, whole: Shape) -> io::Result<()> {
        let &Conversion { shape, is_other_case, is_of_era, colons, .. } = conversion;
        let then = self.then;
        let (hour, minute, second) = (then.second / 3600, then.second / 60 % 60, then.second % 60);
        let is_before = then.year < 0;
        let of_year =
            if shape.fill == Fill::Usual { Shape { fill: whole.fill, width: shape.width.or(whole.width), ..shape } } else { shape };
        // @param spaced: whether spaces usually stand before it. @param value: the number. @param digits: how many digits it usually has.
        let mut number = |spaced: bool, value: i64, digits: usize| {
            let fill = if spaced && shape.fill == Fill::Usual { Fill::Spaces } else { shape.fill };
            Shape { fill, ..shape }.number(out, value.unsigned_abs(), digits, if value < 0 { "-" } else { "" }, 0)
        };
        match letter {
            b'd' => number(false, then.day, 2),
            b'e' => number(true, then.day, 2),
            b'H' => number(false, hour, 2),
            b'I' => number(false, (hour + 11) % 12 + 1, 2),
            b'k' => number(true, hour, 2),
            b'l' => number(true, (hour + 11) % 12 + 1, 2),
            b'j' => number(false, then.year_day + 1, 3),
            b'M' => number(false, minute, 2),
            b'm' => number(false, then.month, 2),
            b'S' => number(false, second, 2),
            b's' => number(false, then.timestamp, 1),
            b'q' => number(false, (then.month + 2) / 3, 1),
            b'u' => number(false, (then.weekday + 6) % 7 + 1, 1),
            b'w' => number(false, then.weekday, 1),
            b'U' => number(false, (then.year_day - then.weekday + 7) / 7, 2),
            b'W' => number(false, (then.year_day - (then.weekday + 6) % 7 + 7) / 7, 2),
            b'V' => number(false, then.iso_week().1, 2),
            b'N' => self.nanos(out, shape),
            b'Y' | b'C' if is_of_era => {
                shape.text(out, (if letter == b'Y' { then.year } else { then.year.div_euclid(100) }).to_string().as_bytes())
            }
            b'y' if is_of_era => number(false, then.year.rem_euclid(100), 2),
            b'Y' => of_year.year(out, then.year, 4, is_before),
            b'C' => of_year.year(out, then.year / 100, 2, is_before),
            b'y' => of_year.year(out, then.year % 100, 2, false),
            b'G' => of_year.year(out, then.iso_week().0, 4, then.iso_week().0 < 0),
            b'g' => of_year.year(out, then.iso_week().0 % 100, 2, false),
            b'z' => self.offset(out, shape, colons),
            b'Z' => Shape { is_lower: is_other_case, ..shape }.text(out, then.zone.as_bytes()),
            b'P' => Shape { is_lower: true, ..shape }.text(out, if hour < 12 { b"am" } else { b"pm" }),
            b'p' => Shape { is_lower: is_other_case, ..shape }.text(out, if hour < 12 { b"AM" } else { b"PM" }),
            b'a' | b'A' | b'b' | b'B' | b'h' => {
                let name =
                    if matches!(letter, b'a' | b'A') { DAYS[then.weekday as usize % 7] } else { MONTHS[(then.month as usize + 11) % 12] };
                let length = if matches!(letter, b'A' | b'B') { name.len() } else { 3 };
                Shape { is_upper: shape.is_upper || is_other_case, ..shape }.text(out, &name.as_bytes()[..length])
            }
            b'%' => shape.text(out, b"%"),
            b'n' => shape.text(out, b"\n"),
            b't' => shape.text(out, b"\t"),
            _ => self.several(out, shape, letter),
        }
    }

    /// Writes what stands for several conversions; only the year of `%F` takes its flags and what is left of its width. @param out: gets it; @param shape: the flags and the width; @param letter: the conversion.
    fn several(&self, out: &mut dyn Write, shape: Shape, letter: u8) -> io::Result<()> {
        let format = match letter {
            b'c' => "%a %b %e %H:%M:%S %EY",
            b'F' => "%Y-%m-%d",
            b'R' => "%H:%M",
            b'r' => "%I:%M:%S %p",
            b'T' | b'X' => "%H:%M:%S",
            b'x' => "%m/%d/%Ey",
            _ => "%m/%d/%y",
        };
        let within = match shape {
            Shape { fill: Fill::Usual, width: None, .. } if letter == b'F' => Shape { fill: Fill::Signed, width: Some(4), ..shape },
            _ if letter == b'F' => Shape { width: Some(shape.width.unwrap_or(0).saturating_sub(6)), ..shape },
            _ => Shape { is_upper: shape.is_upper, ..Shape::PLAIN },
        };
        let mut text = Vec::new();
        self.show(&mut text, format.as_bytes(), within)?;
        Shape { is_upper: false, ..shape }.text(out, &text)
    }

    /// Writes the nanoseconds, or as many of their digits as the width says. @param out: gets them; @param shape: the flags and the width.
    fn nanos(&self, out: &mut dyn Write, shape: Shape) -> io::Result<()> {
        let width = shape.width.filter(|width| *width > 0).unwrap_or(9);
        let digits = format!("{:09}", self.nanos);
        let shown = digits[..width.min(9)].trim_end_matches('0');
        let shown = if shown.is_empty() { "0" } else { shown };
        out.write_all(shown.as_bytes())?;
        let fill = if shape.fill == Fill::Usual { Fill::Zeros } else { shape.fill };
        Shape { fill, ..shape }.pad(out, width - shown.len())
    }

    /// Writes how far the clocks are from UTC. @param out: gets it; @param shape: the flags and the width; @param colons: 0 for `+hhmm`, 1 for `+hh:mm`, 2 for `+hh:mm:ss`, 3 for the shortest that says it all.
    fn offset(&self, out: &mut dyn Write, shape: Shape, colons: usize) -> io::Result<()> {
        let offset = self.then.offset;
        let is_negative = offset < 0 || (offset == 0 && self.then.zone.starts_with('-'));
        let offset = offset.unsigned_abs();
        let (hours, minutes, seconds) = (offset / 3600, offset / 60 % 60, offset % 60);
        let parts = match colons {
            3 if seconds != 0 => 2,
            3 => usize::from(minutes != 0),
            _ => colons,
        };
        let (number, digits) = match (colons, parts) {
            (0, _) => (hours * 100 + minutes, 5),
            (_, 0) => (hours, 3),
            (_, 1) => (hours * 100 + minutes, 6),
            _ => (hours * 10_000 + minutes * 100 + seconds, 9),
        };
        shape.number(out, number, digits, if is_negative { "-" } else { "+" }, parts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What GNU date 9.4 shows for the same moment and formats.
    #[test]
    fn a_format_shows_what_gnu_shows() {
        let zone = brush_core::strftime::zone_named("America/St_Johns");
        for (format, expected) in [
            ("%Y-%m-%d %H:%M:%S.%N %z %Z", "2024-02-29 08:15:09.012000000 -0330 NST"),
            ("%a|%A|%b|%B|%h|%p|%P", "Thu|Thursday|Feb|February|Feb|AM|am"),
            ("%C|%y|%G|%g|%V|%U|%W|%j|%u|%w", "20|24|2024|24|09|08|09|060|4|4"),
            ("%e|%k|%I|%l|%s|%q", "29| 8|08| 8|1709207109|1"),
            ("%c|%D|%F|%r|%R|%T|%x|%X", "Thu Feb 29 08:15:09 2024|02/29/24|2024-02-29|08:15:09 AM|08:15|08:15:09|02/29/24|08:15:09"),
            ("%-d|%_d|%05d|%-5d|%_5H|%+d", "29|29|00029|29|    8|29"),
            ("%^a|%#a|%#Z|%#p|%^b|%_9a|%09a|%-9a", "THU|THU|nst|am|FEB|      Thu|000000Thu|Thu"),
            ("%+Y|%+4Y|%+5Y|%7Y|%_7Y|%+F|%12F|%-F", "2024|2024|+2024|0002024|   2024|2024-02-29|002024-02-29|2024-02-29"),
            ("%:z|%::z|%:::z|%::::z|%-z|%_z|%9z|%_9z|%-:z", "-03:30|-03:30:00|-03:30|%::::z|-330| -330|-00000330|     -330|-3:30"),
            ("%3N|%_3N|%012N|%1N", "012|012|012000000000|0"),
            ("%Ey|%EY|%Od|%Ez|%Ed|%OD|%Ox", "24|2024|29|-0330|%Ed|%OD|%Ox"),
            ("%|", "%|"),
            ("%5", "   %5"),
            ("%E", "%E"),
            ("%J|%i|%:d|%^%|x", "%J|%i|%:d|%^%|x"),
            ("%n%t%%", "\n\t%"),
        ] {
            assert_eq!(text((1_709_207_109, 12_000_000), format, &zone).as_deref(), Some(expected), "{format}");
        }
    }

    #[test]
    fn far_years_are_shown_as_gnu_shows_them() {
        for (then, expected) in [
            (-62_135_596_801, "0000|00|00|0000|0000-12-31|0000|12/31/00"),
            (253_402_300_800, "10000|100|00|9999|+10000-01-01|+10000|01/01/00"),
            (-70_000_000_000, "-249|-2|49|-249|-249-10-15|-249|10/15/49"),
        ] {
            assert_eq!(text((then, 0), "%Y|%C|%y|%G|%F|%+4Y|%D", &TimeZone::UTC).as_deref(), Some(expected), "{then}");
        }
        assert_eq!(text((i64::MAX, 0), "%Y", &TimeZone::UTC), None);
    }

    /// Seconds are rounded down, so that nanoseconds always count forwards.
    #[test]
    fn a_time_before_1970_has_nanoseconds_that_count_forwards() {
        let nanos = std::time::Duration::from_nanos;
        for (time, expected) in [
            (UNIX_EPOCH + nanos(1_500_000_000), (1, 500_000_000)),
            (UNIX_EPOCH - nanos(1_500_000_000), (-2, 500_000_000)),
            (UNIX_EPOCH - nanos(2_000_000_000), (-2, 0)),
        ] {
            assert_eq!(since_1970(time), expected);
        }
    }
}
