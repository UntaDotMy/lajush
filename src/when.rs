//! What a text such as `next friday 10:00 +2 days` means, as GNU's `date -d` reads it: for `date`, `touch -d` and `find -newermt`. See `docs/file-tools.md`.

use brush_core::strftime::{Moment, zone_named};
use jiff::tz::TimeZone;

/// Seconds in a day.
const DAY: i64 = 86_400;

/// Nanoseconds in a second.
const SECOND: i64 = 1_000_000_000;

/// What can be added to a time.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unit {
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
    Nano,
}

/// Half a day, or the whole of it.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Clock {
    Morning,
    Afternoon,
    #[default]
    Whole,
}

/// A part of the text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Token {
    /// A number without a sign, and how many digits it is written with.
    Number(i64, usize),
    /// A number with a sign, how many digits it is written with, and whether it is below zero or `-0`.
    Signed(i64, usize, bool),
    /// The month of `17.6.2020`.
    Dotted(i64),
    /// Seconds and nanoseconds, and whether there is a sign.
    Decimal(i64, i64, bool),
    Half(Clock),
    /// From 1.
    Month(i64),
    /// From Sunday, 0.
    Weekday(i64),
    /// A unit, and how many of it the word stands for.
    Unit(Unit, i64),
    /// `tomorrow`: the days from now.
    Days(i64),
    /// `last`, `next`, `third`.
    Ordinal(i64),
    /// `ago` or `hence`: -1 or 1.
    Direction(i64),
    /// Seconds east of UTC.
    Zone(i64),
    /// The same for the name of a summer time.
    SummerZone(i64),
    /// A name that the time zone in force has, and whether it is that of summer time, where that can be told.
    OwnZone(Option<bool>),
    /// `DST`.
    Summer,
    /// The time zone in force.
    Local,
    /// The letter between a date and a time, else a time zone.
    T,
    Mark(u8),
}

/// The days and months, which also go by their first three letters.
const NAMES: [(&str, Token); 24] = [
    ("JANUARY", Token::Month(1)),
    ("FEBRUARY", Token::Month(2)),
    ("MARCH", Token::Month(3)),
    ("APRIL", Token::Month(4)),
    ("MAY", Token::Month(5)),
    ("JUNE", Token::Month(6)),
    ("JULY", Token::Month(7)),
    ("AUGUST", Token::Month(8)),
    ("SEPTEMBER", Token::Month(9)),
    ("SEPT", Token::Month(9)),
    ("OCTOBER", Token::Month(10)),
    ("NOVEMBER", Token::Month(11)),
    ("DECEMBER", Token::Month(12)),
    ("SUNDAY", Token::Weekday(0)),
    ("MONDAY", Token::Weekday(1)),
    ("TUESDAY", Token::Weekday(2)),
    ("TUES", Token::Weekday(2)),
    ("WEDNESDAY", Token::Weekday(3)),
    ("WEDNES", Token::Weekday(3)),
    ("THURSDAY", Token::Weekday(4)),
    ("THUR", Token::Weekday(4)),
    ("THURS", Token::Weekday(4)),
    ("FRIDAY", Token::Weekday(5)),
    ("SATURDAY", Token::Weekday(6)),
];

/// The units, which may end in `S`.
const UNITS: [(&str, Token); 10] = [
    ("YEAR", Token::Unit(Unit::Year, 1)),
    ("MONTH", Token::Unit(Unit::Month, 1)),
    ("FORTNIGHT", Token::Unit(Unit::Day, 14)),
    ("WEEK", Token::Unit(Unit::Day, 7)),
    ("DAY", Token::Unit(Unit::Day, 1)),
    ("HOUR", Token::Unit(Unit::Hour, 1)),
    ("MINUTE", Token::Unit(Unit::Minute, 1)),
    ("MIN", Token::Unit(Unit::Minute, 1)),
    ("SECOND", Token::Unit(Unit::Second, 1)),
    ("SEC", Token::Unit(Unit::Second, 1)),
];

/// Words that count from now. There is no `second`: that is a unit.
const COUNTS: [(&str, Token); 20] = [
    ("TOMORROW", Token::Days(1)),
    ("YESTERDAY", Token::Days(-1)),
    ("TODAY", Token::Days(0)),
    ("NOW", Token::Days(0)),
    ("LAST", Token::Ordinal(-1)),
    ("THIS", Token::Ordinal(0)),
    ("NEXT", Token::Ordinal(1)),
    ("FIRST", Token::Ordinal(1)),
    ("THIRD", Token::Ordinal(3)),
    ("FOURTH", Token::Ordinal(4)),
    ("FIFTH", Token::Ordinal(5)),
    ("SIXTH", Token::Ordinal(6)),
    ("SEVENTH", Token::Ordinal(7)),
    ("EIGHTH", Token::Ordinal(8)),
    ("NINTH", Token::Ordinal(9)),
    ("TENTH", Token::Ordinal(10)),
    ("ELEVENTH", Token::Ordinal(11)),
    ("TWELFTH", Token::Ordinal(12)),
    ("AGO", Token::Direction(-1)),
    ("HENCE", Token::Direction(1)),
];

/// The time zones that GNU knows by name wherever it runs: minutes east of UTC, and whether the name is that of summer time, an hour more.
const ZONES: [(&str, i64, bool); 47] = [
    ("WET", 0, false),
    ("WEST", 0, true),
    ("BST", 0, true),
    ("ART", -180, false),
    ("BRT", -180, false),
    ("BRST", -180, true),
    ("NST", -210, false),
    ("NDT", -210, true),
    ("AST", -240, false),
    ("ADT", -240, true),
    ("CLT", -240, false),
    ("CLST", -240, true),
    ("EST", -300, false),
    ("EDT", -300, true),
    ("CST", -360, false),
    ("CDT", -360, true),
    ("MST", -420, false),
    ("MDT", -420, true),
    ("PST", -480, false),
    ("PDT", -480, true),
    ("AKST", -540, false),
    ("AKDT", -540, true),
    ("HST", -600, false),
    ("HAST", -600, false),
    ("HADT", -600, true),
    ("SST", -720, false),
    ("WAT", 60, false),
    ("CET", 60, false),
    ("CEST", 60, true),
    ("MET", 60, false),
    ("MEZ", 60, false),
    ("MEST", 60, true),
    ("MESZ", 60, true),
    ("EET", 120, false),
    ("EEST", 120, true),
    ("CAT", 120, false),
    ("SAST", 120, false),
    ("EAT", 180, false),
    ("MSK", 180, false),
    ("MSD", 180, true),
    ("IST", 330, false),
    ("SGT", 480, false),
    ("KST", 540, false),
    ("JST", 540, false),
    ("GST", 600, false),
    ("NZST", 720, false),
    ("NZDT", 720, true),
];

/// The moment that a text means: seconds since 1970 and nanoseconds; nothing where it is no date.
/// @param text: the text; @param now: the moment it counts from; @param zone: the time zone in force.
pub fn meant(text: &str, now: (i64, u32), zone: &TimeZone) -> Option<(i64, u32)> {
    let text = text.trim_start_matches(is_blank);
    let (text, own) = with_zone(text).map_or((text, None), |(rest, zone)| (rest, Some(zone)));
    let zone = own.as_ref().unwrap_or(zone);
    let here = Moment::new(now.0, zone);
    let text = if text.is_empty() { "0" } else { text };
    let tokens = Words { text: text.as_bytes(), at: 0, is_in_dotted: false, zones: &own_zones(&here, zone) }.tokens()?;
    if let [Token::Mark(b'@'), seconds] = tokens[..] {
        return match seconds {
            Token::Number(seconds, _) | Token::Signed(seconds, ..) => Some((seconds, 0)),
            Token::Decimal(seconds, nanos, _) => Some((seconds, u32::try_from(nanos).ok()?)),
            _ => None,
        };
    }
    let mut said = Said { tokens: &tokens, year: (here.year, 0), month: here.month, day: here.day, ..Said::default() };
    (said.hour, said.minute, said.second) = (here.second / 3600, here.second / 60 % 60, here.second % 60);
    said.nanos = i64::from(now.1);
    while !said.tokens.is_empty() {
        said.item()?;
    }
    said.moment(&here, zone)
}

/// Whether a character stands between words. @param c: the character.
const fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\t'..='\r')
}

/// The time zone that a text begins with, as in `TZ="Asia/Tokyo" 9:00`, and the text after it. @param text: the text.
fn with_zone(text: &str) -> Option<(&str, TimeZone)> {
    let mut name = String::new();
    let mut rest = text.strip_prefix("TZ=\"")?.chars();
    loop {
        match rest.next()? {
            '"' => return Some((rest.as_str().trim_start_matches(is_blank), zone_named(&name))),
            '\\' => name.push(rest.next().filter(|c| matches!(c, '\\' | '"'))?),
            c => name.push(c),
        }
    }
}

/// The names the time zone in force goes by within the next nine months, each with whether it is that of summer time.
/// @param here: now; @param zone: the time zone.
fn own_zones(here: &Moment, zone: &TimeZone) -> Vec<(String, Option<bool>)> {
    let mut zones = vec![(here.zone.clone(), Some(here.is_summer))];
    let other = (1..=3)
        .map(|quarter| Moment::new(here.timestamp.saturating_add(quarter * 90 * DAY), zone))
        .find(|then| then.is_summer != here.is_summer);
    match other {
        Some(then) if then.zone == here.zone => zones[0].1 = None,
        Some(then) => zones.push((then.zone, Some(then.is_summer))),
        None => {}
    }
    zones
}

/// The words, numbers and marks of a text.
struct Words<'t> {
    text: &'t [u8],
    at: usize,
    /// Whether the number before was the day of `17.6.2020`.
    is_in_dotted: bool,
    /// The names of the time zone in force.
    zones: &'t [(String, Option<bool>)],
}

impl<'t> Words<'t> {
    /// All of them; nothing where one cannot be read.
    fn tokens(mut self) -> Option<Vec<Token>> {
        let mut tokens = Vec::new();
        while let Some(&byte) = self.text.get(self.at) {
            match byte {
                b'0'..=b'9' => tokens.push(self.number(None)?),
                b'+' | b'-' => {
                    self.at += 1;
                    self.pass(|b| is_blank(b.into()));
                    if self.text.get(self.at).is_some_and(u8::is_ascii_digit) {
                        tokens.push(self.number(Some(byte == b'-'))?);
                    }
                }
                b'(' => self.comment(),
                _ if is_blank(byte.into()) => self.at += 1,
                _ if byte.is_ascii_alphabetic() => {
                    let word = self.pass(|b| b.is_ascii_alphabetic() || b == b'.').to_ascii_uppercase();
                    tokens.push(self.word(std::str::from_utf8(&word).ok()?)?);
                }
                _ => {
                    self.at += 1;
                    tokens.push(Token::Mark(byte));
                }
            }
        }
        Some(tokens)
    }

    /// Goes past what belongs together and returns it. @param belongs: whether a byte still does.
    fn pass(&mut self, belongs: impl Fn(u8) -> bool) -> &'t [u8] {
        let rest = &self.text[self.at..];
        let passed = &rest[..rest.iter().take_while(|b| belongs(**b)).count()];
        self.at += passed.len();
        passed
    }

    /// Goes past a remark in round brackets, which may hold others; one that is not closed goes on to the end.
    fn comment(&mut self) {
        let mut depth = 0;
        let end = self.text[self.at..].iter().position(|b| {
            depth += i32::from(*b == b'(') - i32::from(*b == b')');
            depth == 0
        });
        self.at = end.map_or(self.text.len(), |end| self.at + end + 1);
    }

    /// Reads a number. @param sign: whether it is below zero, where it has a sign.
    fn number(&mut self, sign: Option<bool>) -> Option<Token> {
        let is_negative = sign == Some(true);
        let digits = self.pass(|b| b.is_ascii_digit());
        // @param value: the number so far. @param digit: the next digit.
        let add = |value: i64, digit: &u8| {
            let digit = i64::from(digit - b'0');
            value.checked_mul(10)?.checked_add(if is_negative { -digit } else { digit })
        };
        let value = digits.iter().try_fold(0, add)?;
        let length = digits.len();
        let is_dotted = std::mem::take(&mut self.is_in_dotted);
        if let [b'.' | b',', b'0'..=b'9', ..] = self.text[self.at..] {
            if is_dotted {
                return Some(Token::Dotted(value));
            }
            let after = self.at;
            self.at += 1;
            let fraction = self.pass(|b| b.is_ascii_digit());
            let shown = &fraction[..fraction.len().min(9)];
            let mut nanos = shown.iter().fold(0, |sum, digit| sum * 10 + i64::from(digit - b'0')) * 10_i64.pow(9 - shown.len() as u32);
            nanos += i64::from(is_negative && fraction[shown.len()..].iter().any(|digit| *digit != b'0'));
            self.is_in_dotted = shown.len() < 9 && self.text.get(self.at) == Some(&b'.');
            if !self.is_in_dotted {
                let below = is_negative && nanos > 0;
                return Some(Token::Decimal(value.checked_sub(below.into())?, if below { SECOND - nanos } else { nanos }, sign.is_some()));
            }
            self.at = after;
        }
        Some(sign.map_or(Token::Number(value, length), |is_negative| Token::Signed(value, length, is_negative)))
    }

    /// What a word means; nothing where it is not known. @param word: the word, in capitals.
    fn word(&self, word: &str) -> Option<Token> {
        // @param table: some of the words; @param word: the word.
        let among = |table: &[(&str, Token)], word: &str| table.iter().find(|(name, _)| *name == word).map(|(_, token)| *token);
        let short = word.strip_suffix('.').unwrap_or(word);
        let named = if short.len() == 3 {
            NAMES.iter().find(|(name, _)| name.starts_with(short)).map(|(_, token)| *token)
        } else {
            among(&NAMES, word)
        };
        let half = match word {
            "AM" | "A.M." => Some(Token::Half(Clock::Morning)),
            "PM" | "P.M." => Some(Token::Half(Clock::Afternoon)),
            _ => None,
        };
        half.or(named)
            .or_else(|| self.zone(word))
            .or_else(|| (word == "DST").then_some(Token::Summer))
            .or_else(|| among(&UNITS, word).or_else(|| among(&UNITS, word.strip_suffix('S')?)))
            .or_else(|| among(&COUNTS, word))
            .or_else(|| letter(word))
            .or_else(|| self.zone(&word.replace('.', "")))
    }

    /// The time zone of a name: UTC, that in force, then those known everywhere. @param name: the name, in capitals.
    fn zone(&self, name: &str) -> Option<Token> {
        if matches!(name, "GMT" | "UT" | "UTC") {
            return Some(Token::Zone(0));
        }
        let own = self.zones.iter().find(|(own, _)| own == name).map(|(_, is_summer)| Token::OwnZone(*is_summer));
        own.or_else(|| {
            let (_, minutes, is_summer) = ZONES.iter().find(|(known, ..)| *known == name)?;
            Some(if *is_summer { Token::SummerZone(minutes * 60 + 3600) } else { Token::Zone(minutes * 60) })
        })
    }
}

/// The time zone that armies call by a letter; `J` is the one in force. @param word: the word.
fn letter(word: &str) -> Option<Token> {
    let [letter] = word.as_bytes() else { return None };
    let hours = match letter {
        b'J' => return Some(Token::Local),
        b'T' => return Some(Token::T),
        b'A'..=b'I' => i64::from(letter - b'A') + 1,
        b'K'..=b'M' => i64::from(letter - b'A'),
        b'N'..=b'Y' => i64::from(b'M') - i64::from(*letter),
        b'Z' => 0,
        _ => return None,
    };
    Some(Token::Zone(hours * 3600))
}

/// What a text has said so far.
#[derive(Default)]
struct Said<'t> {
    /// What is still to be read.
    tokens: &'t [Token],
    /// The year, and how many digits it is written with: none where the text doesn't name one.
    year: (i64, usize),
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    nanos: i64,
    clock: Clock,
    /// How often a date, a time, a weekday, a time zone and `DST` have come.
    dates: u32,
    times: u32,
    weekdays: u32,
    zones: u32,
    summers: u32,
    /// Which of the weekdays from the day on, and which day of the week.
    weekday: (i64, i64),
    /// Seconds east of UTC, where the time zone is not the one in force.
    zone: Option<i64>,
    /// Whether it is summer time by the name that the time zone in force is called by, where that can be told.
    is_summer: Option<Option<bool>>,
    /// What is to be added, by [`Unit`]; nothing where the text adds nothing.
    added: Option<[i64; 7]>,
}

impl Said<'_> {
    /// The next part. @param is_wanted: what it has to be for it to be taken.
    fn take(&mut self, is_wanted: impl Fn(Token) -> bool) -> Option<Token> {
        let (first, rest) = self.tokens.split_first()?;
        is_wanted(*first).then(|| self.tokens = rest)?;
        Some(*first)
    }

    /// Goes past a mark, if it comes next. @param mark: the mark; @returns whether it did.
    fn passes(&mut self, mark: u8) -> bool {
        self.take(|token| token == Token::Mark(mark)).is_some()
    }

    /// The number that has to come next, and how many digits it is written with.
    fn number(&mut self) -> Option<(i64, usize)> {
        match self.take(|_| true)? {
            Token::Number(value, digits) => Some((value, digits)),
            _ => None,
        }
    }

    /// Reads one date, time, weekday, time zone or number of units; nothing where that cannot be.
    fn item(&mut self) -> Option<()> {
        match self.take(|_| true)? {
            Token::Number(value, digits) => return self.after_number(value, digits),
            Token::Signed(count, ..) => return self.add_units(count),
            Token::Decimal(seconds, nanos, _) => {
                self.take(|token| token == Token::Unit(Unit::Second, 1))?;
                let direction = self.direction();
                self.add(Unit::Second, seconds, direction)?;
                return self.add(Unit::Nano, nanos, direction);
            }
            Token::Unit(unit, size) => {
                let direction = self.direction();
                return self.add(unit, size, direction);
            }
            Token::Days(days) => return self.add(Unit::Day, days, 1),
            Token::Ordinal(count) => match self.tokens.first()? {
                Token::Weekday(_) => self.weekday(count)?,
                _ => return self.add_units(count),
            },
            Token::Weekday(day) => {
                self.weekday = (0, day);
                self.weekdays += 1;
                self.passes(b',');
            }
            Token::Month(month) => return self.after_month(month),
            Token::Local => self.zones += 1,
            Token::OwnZone(is_summer) => {
                self.zones += 1;
                self.is_summer = Some(is_summer);
                if self.take(|token| token == Token::Summer).is_some() {
                    self.summers += 1;
                    self.is_summer = Some(Some(true));
                }
            }
            Token::SummerZone(offset) => self.set_zone(offset),
            Token::T => {
                self.set_zone(-7 * 3600);
                if let Some(Token::Signed(count, ..)) = self.take(|token| matches!(token, Token::Signed(..))) {
                    return self.add_signed(count);
                }
            }
            Token::Zone(offset) => return self.after_zone(offset),
            _ => return None,
        }
        Some(())
    }

    /// Goes on after a number without a sign. @param value: the number; @param digits: how many digits it is written with.
    fn after_number(&mut self, value: i64, digits: usize) -> Option<()> {
        match self.tokens.first() {
            Some(Token::Half(_) | Token::Mark(b':')) => return self.time(value, true),
            Some(Token::Mark(b'/')) => {
                self.passes(b'/');
                let second = self.number()?.0;
                (self.month, self.day) = (value, second);
                if self.passes(b'/') {
                    let third = self.number()?;
                    if digits >= 4 {
                        (self.year, self.month, self.day) = ((value, digits), second, third.0);
                    } else {
                        self.year = third;
                    }
                }
            }
            Some(Token::Mark(b'.')) => {
                self.passes(b'.');
                self.day = value;
                match self.take(|_| true)? {
                    Token::Number(month, _) => self.month = month,
                    Token::Dotted(month) => {
                        self.month = month;
                        self.year = if self.passes(b'.') { self.number()? } else { return None };
                        self.dates += 1;
                        return Some(());
                    }
                    _ => return None,
                }
                self.passes(b'.').then_some(())?;
            }
            Some(Token::Month(month)) => {
                (self.day, self.month) = (value, *month);
                self.take(|_| true);
                match self.take(|token| matches!(token, Token::Number(..) | Token::Signed(..))) {
                    Some(Token::Number(year, digits)) => self.year = (year, digits),
                    Some(Token::Signed(year, digits, _)) => self.year = (year.checked_neg()?, digits),
                    _ => {}
                }
            }
            Some(Token::Weekday(_)) => return self.weekday(value),
            Some(Token::Unit(..)) => return self.add_units(value),
            Some(Token::Signed(..)) => return self.after_two_numbers(value, digits),
            _ => {
                self.plain(value, digits);
                return Some(());
            }
        }
        self.dates += 1;
        Some(())
    }

    /// Goes on where a number with a sign follows one without: `2020-01-02`, `20200102 +3 days` or `10 +08:00`.
    /// @param value: the first number; @param digits: how many digits it is written with.
    fn after_two_numbers(&mut self, value: i64, digits: usize) -> Option<()> {
        let Some(second @ Token::Signed(count, ..)) = self.take(|_| true) else { return None };
        match self.tokens.first() {
            Some(Token::Unit(..)) => {
                self.plain(value, digits);
                self.add_signed(count)
            }
            Some(Token::Signed(day, ..)) => {
                (self.year, self.month, self.day) = ((value, digits), count.checked_neg()?, day.checked_neg()?);
                self.take(|_| true);
                self.dates += 1;
                if self.take(|token| token == Token::T).is_none() {
                    return Some(());
                }
                let hour = self.number()?.0;
                self.time(hour, false)
            }
            _ => {
                self.set_time(value, 0, (0, 0), Clock::Whole);
                self.shift_zone(second, 0)
            }
        }
    }

    /// Goes on after the name of a month: `Jan 2`, `Jan 2, 2020` or `Jan-2-2020`. @param month: the month.
    fn after_month(&mut self, month: i64) -> Option<()> {
        self.month = month;
        self.dates += 1;
        match self.take(|_| true)? {
            Token::Number(day, _) => {
                self.day = day;
                if self.passes(b',') {
                    self.year = self.number()?;
                }
            }
            Token::Signed(day, ..) => {
                let Token::Signed(year, digits, _) = self.take(|_| true)? else { return None };
                (self.year, self.day) = ((year.checked_neg()?, digits), day.checked_neg()?);
            }
            _ => return None,
        }
        Some(())
    }

    /// Goes on after the name of a time zone, which may be followed by `DST`, by an offset from it, or by what is to be added. @param offset: its seconds east of UTC.
    fn after_zone(&mut self, offset: i64) -> Option<()> {
        if self.take(|token| token == Token::Summer).is_some() {
            self.set_zone(offset + 3600);
            return Some(());
        }
        let Some(shift @ Token::Signed(count, ..)) = self.take(|token| matches!(token, Token::Signed(..))) else {
            self.set_zone(offset);
            return Some(());
        };
        if matches!(self.tokens.first(), Some(Token::Unit(..))) {
            self.set_zone(offset);
            return self.add_signed(count);
        }
        self.shift_zone(shift, offset)
    }

    /// Reads the rest of a time after its hour. @param hour: the hour; @param has_halves: whether `am` and `pm` may follow, as they may not after a `T`.
    fn time(&mut self, hour: i64, has_halves: bool) -> Option<()> {
        let mut minute = None;
        let mut second = (0, 0);
        if self.passes(b':') {
            minute = Some(self.number()?.0);
            if self.passes(b':') {
                second = match self.take(|_| true)? {
                    Token::Number(seconds, _) => (seconds, 0),
                    Token::Decimal(seconds, nanos, false) => (seconds, nanos),
                    _ => return None,
                };
            }
        }
        let half = self.take(|token| has_halves && matches!(token, Token::Half(_)));
        let clock = if let Some(Token::Half(half)) = half { half } else { Clock::Whole };
        self.set_time(hour, minute.unwrap_or(0), second, clock);
        match self.take(|token| clock == Clock::Whole && matches!(token, Token::Signed(..))) {
            Some(shift) => self.shift_zone(shift, 0),
            None => (minute.is_some() || clock != Clock::Whole).then_some(()),
        }
    }

    /// Takes in a time of day. @param hour: its hour; @param minute: its minute; @param second: its second, and nanoseconds; @param clock: which half of the day it is in.
    fn set_time(&mut self, hour: i64, minute: i64, second: (i64, i64), clock: Clock) {
        (self.hour, self.minute, (self.second, self.nanos), self.clock) = (hour, minute, second, clock);
        self.times += 1;
    }

    /// Takes in a number that stands alone: the year of a date that has none, `20200102`, `15` or `1530`. @param value: the number; @param digits: how many digits it is written with.
    fn plain(&mut self, value: i64, digits: usize) {
        if self.dates > 0 && self.year.1 == 0 && self.added.is_none() && (self.times > 0 || digits > 2) {
            self.year = (value, digits);
        } else if digits > 4 {
            (self.year, self.month, self.day) = ((value / 10_000, digits - 4), value / 100 % 100, value % 100);
            self.dates += 1;
        } else {
            let (hour, minute) = if digits > 2 { (value / 100, value % 100) } else { (value, 0) };
            self.set_time(hour, minute, (0, 0), Clock::Whole);
        }
    }

    /// Takes in a weekday, which comes next. @param count: which one from the day on.
    fn weekday(&mut self, count: i64) -> Option<()> {
        let Token::Weekday(day) = self.take(|_| true)? else { return None };
        self.weekday = (count, day);
        self.weekdays += 1;
        Some(())
    }

    /// Takes in a time zone. @param offset: its seconds east of UTC.
    fn set_zone(&mut self, offset: i64) {
        self.zone = Some(offset);
        self.zones += 1;
    }

    /// Takes in an offset such as `+8`, `+0530` or `+05:30`, whose minutes come next. @param shift: the number with its sign; @param from: the seconds east of UTC that it is added to.
    fn shift_zone(&mut self, shift: Token, from: i64) -> Option<()> {
        let Token::Signed(value, digits, is_negative) = shift else { return None };
        let minutes = if self.passes(b':') {
            let minutes = self.number()?.0;
            value.checked_mul(60)?.checked_add(if is_negative { -minutes } else { minutes })?
        } else if digits <= 2 {
            value * 60
        } else {
            value / 100 * 60 + value % 100
        };
        (-1440..=1440).contains(&minutes).then(|| self.set_zone(from + minutes * 60))
    }

    /// Adds as many of the unit that comes next, or takes them away where `ago` follows. @param count: how many.
    fn add_units(&mut self, count: i64) -> Option<()> {
        let Token::Unit(unit, size) = self.take(|_| true)? else { return None };
        let direction = self.direction();
        self.add(unit, count.checked_mul(size)?, direction)
    }

    /// The same where no `ago` may follow. @param count: how many.
    fn add_signed(&mut self, count: i64) -> Option<()> {
        let Token::Unit(unit, size) = self.take(|_| true)? else { return None };
        self.add(unit, count.checked_mul(size)?, 1)
    }

    /// Whether what stands before is to be added, 1, or taken away, -1: an `ago` or `hence` that comes next says so.
    fn direction(&mut self) -> i64 {
        match self.take(|token| matches!(token, Token::Direction(_))) {
            Some(Token::Direction(direction)) => direction,
            _ => 1,
        }
    }

    /// Notes what is to be added. @param unit: the unit; @param count: how many of it; @param direction: 1, or -1 to take them away.
    fn add(&mut self, unit: Unit, count: i64, direction: i64) -> Option<()> {
        let sum = &mut self.added.get_or_insert_default()[unit as usize];
        *sum = sum.checked_add(count.checked_mul(direction)?)?;
        Some(())
    }

    /// The moment that all of it means; nothing where there is no such day or time. @param here: now; @param zone: the time zone in force.
    fn moment(&self, here: &Moment, zone: &TimeZone) -> Option<(i64, u32)> {
        if self.dates.max(self.times).max(self.weekdays).max(self.zones).max(self.summers) > 1 {
            return None;
        }
        let is_fixed = self.dates + self.times + self.weekdays > 0;
        let added = self.added.unwrap_or_default();
        let year = match self.year {
            (year @ 0..=68, 2) => year + 2000,
            (year @ 69..=99, 2) => year + 1900,
            (year, _) => year.checked_abs()?,
        };
        let (mut hour, mut minute, mut second, mut nanos) = (0, 0, 0, 0);
        if self.times > 0 || (self.added.is_some() && self.dates + self.weekdays == 0) {
            hour = match (self.clock, self.hour) {
                (Clock::Whole, hour) => hour,
                (_, ..=0 | 13..) => return None,
                (half, hour) => hour % 12 + if half == Clock::Afternoon { 12 } else { 0 },
            };
            (minute, second, nanos) = (self.minute, self.second, self.nanos);
        }
        let is_time = (0..24).contains(&hour) && (0..60).contains(&minute) && (0..60).contains(&second);
        if !is_time || !(1..=12).contains(&self.month) || !is_counted(year) {
            return None;
        }
        let first = days_before(year, self.month);
        if self.day < 1 || days_before(year, self.month + 1) - first < self.day {
            return None;
        }
        let time = hour * 3600 + minute * 60 + second;
        let local = (first + self.day - 1) * DAY + time;
        let is_summer = self.is_summer.unwrap_or_else(|| (!is_fixed).then_some(here.is_summer));
        let mut at = placed(local, is_summer, 0, zone);
        let mut east = offset(at, zone);
        if at + east != local {
            east = self.zone.filter(|_| is_summer != Some(true))?;
            at = local - east;
        }
        let (mut month, mut day) = (year * 12 + self.month - 1, self.day);
        if self.weekdays > 0 && self.dates == 0 {
            let (count, weekday) = self.weekday;
            let today = (local.div_euclid(DAY) + 4).rem_euclid(7);
            let weeks = count - i64::from(count > 0 && today != weekday);
            day = day.checked_add(weeks.checked_mul(7)?.checked_add((weekday - today).rem_euclid(7))?)?;
            at = placed(local_time(month, day, time)?, None, east, zone);
            let then = Moment::new(at, zone);
            (east, month, day) = (then.offset, then.year * 12 + then.month - 1, then.day);
        }
        if added[..3] != [0; 3] {
            let years = i64::from(i32::try_from(added[0].checked_add(month.div_euclid(12) - 1900)?).ok()?) + 1900;
            month = years * 12 + i64::from(i32::try_from(added[1].checked_add(month.rem_euclid(12))?).ok()?);
            day = day.checked_add(added[2])?;
            at = placed(local_time(month, day, time)?, is_summer, east, zone);
            east = offset(at, zone);
        }
        if let Some(own) = self.zone {
            at -= own - east;
        }
        let nanos = nanos.checked_add(added[6])?;
        let seconds = added[3].checked_mul(3600)?.checked_add(added[4].checked_mul(60)?)?.checked_add(added[5])?;
        let at = at.checked_add(seconds)?.checked_add(nanos.div_euclid(SECOND))?;
        Some((at, u32::try_from(nanos.rem_euclid(SECOND)).ok()?))
    }
}

/// Reads `MMDDhhmm[.ss]` with a year of two or four digits before it, as `touch -t` takes it, or after the minutes, as `date` does. @param text: the text;
/// @param is_year_last: where the year stands; @param now: the moment whose year counts where there is none; @param zone: the time zone in force.
pub fn stamp(text: &str, is_year_last: bool, now: i64, zone: &TimeZone) -> Option<i64> {
    let (date, second) = text.split_once('.').unwrap_or((text, "00"));
    // @param text: some digits.
    let number = |text: &str| Some(text).filter(|text| text.bytes().all(|b| b.is_ascii_digit()))?.parse::<i64>().ok();
    if !matches!(date.len(), 8 | 10 | 12) || second.len() != 2 || number(date).is_none() {
        return None;
    }
    let (year, rest) = if is_year_last { (date.get(8..)?, date.get(..8)?) } else { date.split_at(date.len() - 8) };
    let year = match (year.len(), number(year)) {
        (4, Some(year)) => year,
        (2, Some(year)) => year + if year < 69 { 2000 } else { 1900 },
        _ => Moment::new(now, zone).year,
    };
    let second = number(second).filter(|second| *second <= 60)?;
    let mut said = Said { year: (year, 4), dates: 1, times: 1, second: second.min(59), ..Said::default() };
    for (part, at) in [(&mut said.month, 0), (&mut said.day, 2), (&mut said.hour, 4), (&mut said.minute, 6)] {
        *part = number(rest.get(at..at + 2)?)?;
    }
    let (at, _) = said.moment(&Moment::new(now, zone), zone)?;
    Some(at + i64::from(second == 60))
}

/// Days from 1970 to the first of a month, counted in years that begin in March: those end with the day that not all of them have.
/// @param year: the year; @param month: the month, from 1; those after the twelfth are of later years.
const fn days_before(year: i64, month: i64) -> i64 {
    let from_march = year * 12 + month - 3;
    let (year, month) = (from_march.div_euclid(12), from_march.rem_euclid(12));
    year * 365 + year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400) + (month * 153 + 2) / 5 - 719_468
}

/// Whether a year is one that a system can count: C counts them from 1900 in 32 bits. @param year: the year.
pub const fn is_counted(year: i64) -> bool {
    year >= i32::MIN as i64 + 1900 && year <= i32::MAX as i64 + 1900
}

/// Seconds since 1970 by the clocks of a time zone; nothing beyond the years that a system can count.
/// @param month: months since the year 0; @param day: the day, from 1, which may lie outside of the month; @param time: seconds since midnight.
fn local_time(month: i64, day: i64, time: i64) -> Option<i64> {
    let year = Some(month.div_euclid(12)).filter(|year| is_counted(*year))?;
    let day = i64::from(i32::try_from(day).ok()?);
    Some((days_before(year, month.rem_euclid(12) + 1) + day - 1) * DAY + time)
}

/// @param at: seconds since 1970; @param zone: a time zone; @returns the seconds that its clocks are ahead of UTC then.
fn offset(at: i64, zone: &TimeZone) -> i64 {
    Moment::new(at, zone).offset
}

/// The moment that C's `mktime` finds for parts of a date and time, of which any may lie outside of its range; nothing in a year that no system can count.
/// @param parts: year, month from 1, day, hour, minute and second; @param is_summer: whether it is meant as summer time, where that is said; @param zone: the time zone.
pub fn of_clock(parts: [i64; 6], is_summer: Option<bool>, zone: &TimeZone) -> Option<i64> {
    let [year, month, day, hour, minute, second] = parts;
    let month = year.checked_mul(12)?.checked_add(month - 1)?;
    let time = hour.checked_mul(3600)?.checked_add(minute.checked_mul(60)?)?.checked_add(second)?;
    let at = placed(local_time(month, day, time)?, is_summer, 0, zone);
    is_counted(Moment::new(at, zone).year).then_some(at)
}

/// The moment at which the clocks of a time zone show a time. Of two such moments glibc takes the one whose offset is in force when a clock with the offset `near` shows that time; a time that is left out is read by the clock before the change. For a summer time that is not in force it looks some 8 years around, in steps of 601200 s, for one that is.
/// @param local: seconds since 1970 by the clocks; @param is_summer: whether it is meant as summer time; @param near: the offset to look from first; @param zone: the time zone.
fn placed(local: i64, is_summer: Option<bool>, near: i64, zone: &TimeZone) -> i64 {
    let around = [local - near, local - DAY, local + DAY].map(|at| Moment::new(at, zone));
    // @param then: a moment.
    let is_meant = |then: &&Moment| is_summer.is_none_or(|is_summer| then.is_summer == is_summer);
    // @param then: a moment.
    let is_shown = |then: &&Moment| offset(local - then.offset, zone) == then.offset;
    let found = around.iter().find(|then| is_meant(then) && is_shown(then)).or_else(|| around[1..].iter().find(|then| is_meant(then)));
    if let Some(then) = found {
        return local - then.offset;
    }
    let distant = (1..446).flat_map(|n| [-n, n]).map(|n| Moment::new(local + n * 601_200, zone)).find(|then| is_meant(&then));
    let hour = if is_summer == Some(true) { 3600 } else { -3600 };
    local - distant.map_or(around[0].offset + hour, |then| then.offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Midnight in UTC, asked for in the first half hour of a summer time that began after midnight: GNU finds no such time.
    #[test]
    fn a_zone_alone_fails_where_summer_time_has_just_begun() {
        let zone = zone_named("Australia/Lord_Howe");
        assert_eq!(meant("UTC", (1_601_740_800, 0), &zone), None);
        assert_eq!(meant("UTC 00:00", (1_601_740_800, 0), &zone), Some((1_601_769_600, 0)));
    }

    /// Texts that count from now, answered by GNU date 9.4 with its clock at 02:05:05 on the day New York's summer time ended.
    #[test]
    fn a_text_counts_from_now_as_gnu_does() {
        let zone = zone_named("America/New_York");
        let answers: [(&str, Option<(i64, u32)>); 44] = [
            ("", Some((1_604_203_200, 0))),
            ("now", Some((1_604_214_305, 0))),
            ("noon", None),
            ("tomorrow", Some((1_604_300_705, 0))),
            ("yesterday", Some((1_604_127_905, 0))),
            ("monday", Some((1_604_293_200, 0))),
            ("sat", Some((1_604_725_200, 0))),
            ("last sat", Some((1_604_116_800, 0))),
            ("next friday", Some((1_604_638_800, 0))),
            ("third tuesday", Some((1_605_589_200, 0))),
            ("2 weeks ago", Some((1_603_004_705, 0))),
            ("1 month", Some((1_606_806_305, 0))),
            ("last month", Some((1_601_535_905, 0))),
            ("next year", Some((1_635_750_305, 0))),
            ("-3 hours", Some((1_604_203_505, 0))),
            ("+90 min", Some((1_604_219_705, 0))),
            ("1.5 sec ago", Some((1_604_214_303, 500_000_000))),
            ("10:30", Some((1_604_244_600, 0))),
            ("10:30 tomorrow", Some((1_604_331_000, 0))),
            ("3pm", Some((1_604_260_800, 0))),
            ("Jan 5", Some((1_578_200_400, 0))),
            ("5 feb", Some((1_580_878_800, 0))),
            ("feb 30", None),
            ("12/25", Some((1_608_872_400, 0))),
            ("1530", Some((1_604_262_600, 0))),
            ("31", None),
            ("2021", Some((1_604_280_060, 0))),
            ("8 hours ago monday", Some((1_604_264_400, 0))),
            ("1 day", Some((1_604_300_705, 0))),
            ("2 days", Some((1_604_387_105, 0))),
            ("UTC", Some((1_604_188_800, 0))),
            ("10:30 UTC", Some((1_604_226_600, 0))),
            ("EST", None),
            ("EDT", Some((1_604_203_200, 0))),
            ("T", Some((1_604_214_000, 0))),
            ("x", Some((1_604_228_400, 0))),
            ("3 pm EST tomorrow", Some((1_604_347_200, 0))),
            ("(why) now", Some((1_604_214_305, 0))),
            ("(why now", None),
            ("@5 1 day", None),
            ("@5.25", Some((5, 250_000_000))),
            ("20:20:20.25", Some((1_604_280_020, 250_000_000))),
            ("12:00 (noon) +2 days", Some((1_604_311_200, 0))),
            ("ago", None),
        ];
        for (text, expected) in answers {
            assert_eq!(meant(text, (1_604_214_305, 0), &zone), expected, "{text}");
        }
    }

    #[test]
    fn a_stamp_has_its_year_first_for_touch_and_last_for_date() {
        let (now, zone) = (1_604_214_305, zone_named("America/New_York"));
        for (text, is_year_last, expected) in [
            ("202001020304.05", false, Some(1_577_952_245)),
            ("010203042020.05", true, Some(1_577_952_245)),
            ("2001020304", false, Some(1_577_952_240)),
            ("0102030420", true, Some(1_577_952_240)),
            ("01020304", true, Some(1_577_952_240)),
            ("6901020304", false, Some(-31_420_560)),
            ("01020304.60", false, Some(1_577_952_300)),
            ("01020304.61", false, None),
            ("01020304.5", false, None),
            ("01020304.", false, None),
            ("0102030", false, None),
            ("+1020304", false, None),
            ("13010000", true, None),
            ("02300000", true, None),
            ("202003080230", false, None),
        ] {
            assert_eq!(stamp(text, is_year_last, now, &zone), expected, "{text}");
        }
    }

    /// awk's `mktime`: parts out of their range carry over, and one of two equal readings can be asked for.
    #[test]
    fn parts_of_a_time_carry_over() {
        let zone = zone_named("America/New_York");
        for (parts, is_summer, expected) in [
            ([2020, 1, 2, 3, 4, 5], None, 1_577_952_245),
            ([2019, 13, 2, 3, 4, 5], None, 1_577_952_245),
            ([2020, 1, 1, 27, 3, 65], None, 1_577_952_245),
            ([2020, 11, 1, 1, 30, 0], None, 1_604_208_600),
            ([2020, 11, 1, 1, 30, 0], Some(false), 1_604_212_200),
            ([2020, 1, 2, 3, 4, 5], Some(true), 1_577_948_645),
            ([2020, 3, 8, 2, 30, 0], None, 1_583_652_600),
        ] {
            assert_eq!(of_clock(parts, is_summer, &zone), Some(expected), "{parts:?}");
        }
        assert_eq!(of_clock([i64::MAX, 1, 1, 0, 0, 0], None, &zone), None);
    }
}
