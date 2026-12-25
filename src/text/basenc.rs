//! In-process `base64`, `base32` and `basenc`.

#[cfg(target_arch = "x86_64")]
mod avx2;

use std::io::{self, Read, Write};

use crate::builtin_io::{Failure, gnu_quote, maybe_quote, os_error_text, read_some};
use crate::count::{Wrong, decimal};
use crate::getopt::{Item, Spec, scan};
use crate::text::{Stop, open, status_of};
use crate::tool::{Io, tool};

tool!(Base64, "base64", "encode or decode base64", run_base64);
tool!(Base32, "base32", "encode or decode base32", run_base32);
tool!(Basenc, "basenc", "encode or decode one of several codes", run_basenc);

const SPEC: Spec = Spec {
    flags: "di",
    valued: "w",
    long: &[("decode", false), ("ignore-garbage", false), ("wrap", true), ("help", false), ("version", false)],
    optional: &[],
};

const CODES: Spec = Spec {
    flags: "di",
    valued: "w",
    long: &[
        ("decode", false),
        ("ignore-garbage", false),
        ("wrap", true),
        ("base64", false),
        ("base64url", false),
        ("base58", false),
        ("base32", false),
        ("base32hex", false),
        ("base16", false),
        ("base2msbf", false),
        ("base2lsbf", false),
        ("z85", false),
        ("help", false),
        ("version", false),
    ],
    optional: &[],
};

/// How much is read at once: a whole number of groups of every code, in both directions, and as much as GNU's takes, which says after so much that a text is no whole number of groups.
const ROOM: usize = 30_720;

/// The bits of a byte.
const BITS: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

/// How much text in base64url is looked at before any of it is decoded, as GNU does it.
const URL_ROOM: usize = 5600;

/// What stands in a table for a byte that a code does not know.
const FOREIGN: u8 = 0xff;

/// A way to write bytes as text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Code {
    Base64,
    Base64Url,
    Base58,
    Base32,
    Base32Hex,
    Base16,
    Base2Msbf,
    Base2Lsbf,
    Z85,
}

impl Code {
    /// The code that an option of `basenc` names. @param option: its long name.
    fn named(option: &str) -> Option<Self> {
        Some(match option {
            "base64" => Self::Base64,
            "base64url" => Self::Base64Url,
            "base58" => Self::Base58,
            "base32" => Self::Base32,
            "base32hex" => Self::Base32Hex,
            "base16" => Self::Base16,
            "base2msbf" => Self::Base2Msbf,
            "base2lsbf" => Self::Base2Lsbf,
            "z85" => Self::Z85,
            _ => return None,
        })
    }

    /// Its characters, each at its value.
    const fn alphabet(self) -> &'static [u8] {
        match self {
            Self::Base64 => b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/",
            Self::Base64Url => b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_",
            Self::Base58 => b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz",
            Self::Base32 => b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567",
            Self::Base32Hex => b"0123456789ABCDEFGHIJKLMNOPQRSTUV",
            Self::Base16 => b"0123456789ABCDEF",
            Self::Base2Msbf | Self::Base2Lsbf => b"01",
            Self::Z85 => b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ.-:+=^!/*?&<>()[]{}@%$#",
        }
    }

    /// How many bytes make a group, and how many characters it has.
    const fn group(self) -> (usize, usize) {
        match self {
            Self::Base64 | Self::Base64Url => (3, 4),
            Self::Base32 | Self::Base32Hex => (5, 8),
            Self::Base16 => (1, 2),
            Self::Base2Msbf | Self::Base2Lsbf => (1, 8),
            Self::Z85 => (4, 5),
            Self::Base58 => (1, 1),
        }
    }

    /// Whether a short last group is filled up with `=`.
    const fn is_padded(self) -> bool {
        matches!(self, Self::Base64 | Self::Base64Url | Self::Base32 | Self::Base32Hex)
    }

    /// The value of each byte as a character of this code.
    fn values(self) -> [u8; 256] {
        let mut values = [FOREIGN; 256];
        for (value, letter) in (0..).zip(self.alphabet()) {
            values[usize::from(*letter)] = value;
            if self == Self::Base16 {
                values[usize::from(letter.to_ascii_lowercase())] = value;
            }
        }
        values
    }
}

/// What was asked for.
struct Options {
    code: Option<Code>,
    decodes: bool,
    skips: bool,
    /// How long a line gets; none ends them.
    wrap: Option<usize>,
    names: Vec<String>,
}

/// Runs `base64`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run_base64(io: &mut Io, args: &[&str]) -> u8 {
    run(io, "base64", Some(Code::Base64), args)
}

/// Runs `base32`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run_base32(io: &mut Io, args: &[&str]) -> u8 {
    run(io, "base32", Some(Code::Base32), args)
}

/// Runs `basenc`. @param io: the command's streams. @param args: its arguments. @returns the status.
fn run_basenc(io: &mut Io, args: &[&str]) -> u8 {
    run(io, "basenc", None, args)
}

/// Runs any of them. @param io: the command's streams. @param tool: its name. @param code: the code, where the name says it. @param args: its arguments. @returns the status.
fn run(io: &mut Io, tool: &str, code: Option<Code>, args: &[&str]) -> u8 {
    let mut o = Options { code, decodes: false, skips: false, wrap: Some(USUAL), names: Vec::new() };
    for item in scan(args, if code.is_some() { &SPEC } else { &CODES }) {
        match item {
            Ok(Item::Short('d', _) | Item::Long("decode", _)) => o.decodes = true,
            Ok(Item::Short('i', _) | Item::Long("ignore-garbage", _)) => o.skips = true,
            Ok(Item::Short(_, Some(text)) | Item::Long("wrap", Some(text))) => match decimal(&text, "") {
                Ok(0) | Err(Wrong::Size) => o.wrap = None,
                Ok(count @ 1..) => o.wrap = usize::try_from(count).ok(),
                _ => {
                    io.complain(tool, &format!("invalid wrap size: {}", gnu_quote(&text)));
                    return 1;
                }
            },
            Ok(Item::Long("help", _)) => return io.say(&usage(tool)),
            Ok(Item::Long("version", _)) => return io.say(&format!("{tool} (lajush) {}\n", env!("CARGO_PKG_VERSION"))),
            Ok(Item::Long(name, _)) => o.code = Code::named(name),
            Ok(Item::Short(..)) => {}
            Ok(Item::Operand(name)) => o.names.push(name),
            Err(message) => return io.misused(tool, &message),
        }
    }
    let Some(code) = o.code else { return io.misused(tool, "missing encoding type") };
    if let Some(second) = o.names.get(1) {
        return io.misused(tool, &format!("extra operand {}", gnu_quote(second)));
    }
    let name = o.names.first().map_or("-", String::as_str);
    let mut from = match open(io, name) {
        Ok(from) => from,
        Err(e) => {
            io.complain_io(tool, &maybe_quote(name), &e);
            return 1;
        }
    };
    let result = if o.decodes { decode(io, tool, &mut *from, code, o.skips) } else { encode(io, tool, &mut *from, code, o.wrap) };
    status_of(io, tool, result)
}

/// Reads until the room is full or the input ends. @param from: the input. @param room: gets the bytes. @returns how many they are, and what ended them if they are fewer.
fn fill(from: &mut dyn Read, room: &mut [u8]) -> (usize, Option<io::Result<()>>) {
    let mut held = 0;
    while held < room.len() {
        match read_some(from, &mut room[held..]) {
            Ok(0) => return (held, Some(Ok(()))),
            Ok(got) => held += got,
            Err(Failure::Read(e) | Failure::Write(e)) => return (held, Some(Err(e))),
        }
    }
    (held, None)
}

/// The status after the input: a failed read is told of. @param io: the command's streams. @param tool: its name. @param end: how it ended.
fn ended(io: &mut Io, tool: &str, end: &io::Result<()>) -> u8 {
    end.as_ref().err().map_or(0, |e| {
        io.complain(tool, &format!("read error: {}", os_error_text(e)));
        1
    })
}

/// Writes the input as text. @param io: the command's streams. @param tool: its name. @param from: the input. @param code: how. @param wrap: how long a line gets.
fn encode(io: &mut Io, tool: &str, from: &mut dyn Read, code: Code, wrap: Option<usize>) -> Result<u8, Stop> {
    let mut room = vec![0; ROOM];
    let (mut text, mut lines, mut column) = (Vec::with_capacity(ROOM * 2), Vec::with_capacity(ROOM * 2), 0);
    let mut number = Vec::new();
    let pairs = matches!(code, Code::Base64 | Code::Base64Url).then(|| pairs(code.alphabet()));
    loop {
        let (held, end) = fill(from, &mut room);
        let piece = &room[..held];
        text.clear();
        let is_whole = match code {
            Code::Base64 | Code::Base64Url => {
                pairs.iter().for_each(|pairs| in_base64(piece, code.alphabet(), pairs, &mut text));
                true
            }
            Code::Base32 | Code::Base32Hex => {
                in_base32(piece, code.alphabet(), &mut text);
                true
            }
            Code::Base16 => {
                for byte in piece {
                    text.extend_from_slice(&[byte >> 4, byte & 15].map(|digit| code.alphabet()[usize::from(digit)]));
                }
                true
            }
            Code::Base2Msbf => {
                for byte in piece {
                    text.extend_from_slice(&BITS.map(|at| b'0' + ((byte >> (7 - at)) & 1)));
                }
                true
            }
            Code::Base2Lsbf => {
                for byte in piece {
                    text.extend_from_slice(&BITS.map(|at| b'0' + ((byte >> at) & 1)));
                }
                true
            }
            Code::Z85 => in_z85(piece, code.alphabet(), &mut text),
            Code::Base58 => {
                number.extend_from_slice(piece);
                if end.is_some() {
                    in_base58(&number, code.alphabet(), &mut text);
                }
                true
            }
        };
        if !is_whole {
            io.complain(tool, "invalid input (length must be multiple of 4 characters)");
            return Ok(1);
        }
        match wrap {
            Some(width) => {
                lines.clear();
                wrapped(&text, width, &mut column, &mut lines);
                io.out.write_all(&lines)?;
            }
            None => io.out.write_all(&text)?,
        }
        if let Some(end) = end {
            if column > 0 {
                io.out.write_all(b"\n")?;
            }
            return Ok(ended(io, tool, &end));
        }
    }
}

/// How long a line is unless told otherwise: such lines are copied by a few instructions each.
const USUAL: usize = 76;

/// Breaks text into lines. @param text: the next of it. @param width: how long a line gets. @param column: how much the last line holds. @param to: gets the lines.
fn wrapped(mut text: &[u8], width: usize, column: &mut usize, to: &mut Vec<u8>) {
    while !text.is_empty() {
        if width == USUAL && [0, USUAL].contains(column) {
            let (whole, rest) = text.as_chunks::<USUAL>();
            for line in whole {
                if *column == USUAL {
                    to.push(b'\n');
                }
                to.extend_from_slice(line);
                *column = USUAL;
            }
            text = rest;
            if text.is_empty() {
                return;
            }
        }
        if *column == width {
            to.push(b'\n');
            *column = 0;
        }
        let (now, later) = text.split_at(text.len().min(width - *column));
        to.extend_from_slice(now);
        *column += now.len();
        text = later;
    }
}

/// The two characters of base64 for each twelve bits.
type Pairs = [[u8; 2]; 1 << 12];

/// Makes them. @param alphabet: the characters.
fn pairs(alphabet: &[u8]) -> Box<Pairs> {
    Box::new(std::array::from_fn(|value| [alphabet[value >> 6], alphabet[value & 63]]))
}

/// Writes bytes in base64. Four groups are taken at a time, of which two lie in eight bytes that are read at once. @param bytes: they; whole groups, but at the end of the input. @param alphabet: the characters. @param pairs: by [`pairs`]. @param to: gets them.
fn in_base64(bytes: &[u8], alphabet: &[u8], pairs: &Pairs, to: &mut Vec<u8>) {
    #[cfg(target_arch = "x86_64")]
    let bytes = if avx2::is_there() {
        let start = to.len();
        to.resize(start + bytes.len().div_ceil(3) * 4, 0);
        // SAFETY: the processor has what this needs.
        let used = unsafe { avx2::written(bytes, [alphabet[62], alphabet[63]], &mut to[start..]) };
        to.truncate(start + used / 3 * 4);
        &bytes[used..]
    } else {
        bytes
    };
    // @param value: some bits, of which the last six count.
    let letter = |value: u32| alphabet[(value & 63) as usize];
    // @param value: some bits, of which the last twelve count.
    let pair = |value: u64| pairs[(value & 0xfff) as usize];
    let (blocks, bytes) = bytes.as_chunks::<12>();
    let start = to.len();
    to.resize(start + blocks.len() * 16, 0);
    for (block, text) in blocks.iter().zip(to[start..].as_chunks_mut::<16>().0) {
        let [a, b, c, d, e, f, g, h, i, j, k, l] = *block;
        let (first, second) = (u64::from_be_bytes([0, 0, a, b, c, d, e, f]), u64::from_be_bytes([0, 0, g, h, i, j, k, l]));
        let (left, right) = text.split_at_mut(8);
        for (value, half) in [(first, left), (second, right)] {
            half[0..2].copy_from_slice(&pair(value >> 36));
            half[2..4].copy_from_slice(&pair(value >> 24));
            half[4..6].copy_from_slice(&pair(value >> 12));
            half[6..8].copy_from_slice(&pair(value));
        }
    }
    let (groups, rest) = bytes.as_chunks::<3>();
    for group in groups {
        let value = u32::from_be_bytes([0, group[0], group[1], group[2]]);
        to.extend_from_slice(&[letter(value >> 18), letter(value >> 12), letter(value >> 6), letter(value)]);
    }
    match *rest {
        [a] => to.extend([letter(u32::from(a) >> 2), letter(u32::from(a) << 4), b'=', b'=']),
        [a, b] => {
            let value = u32::from_be_bytes([0, 0, a, b]);
            to.extend([letter(value >> 10), letter(value >> 4), letter(value << 2), b'=']);
        }
        _ => {}
    }
}

/// Writes bytes in base32. @param bytes: they; whole groups, but at the end of the input. @param alphabet: the characters. @param to: gets them.
fn in_base32(bytes: &[u8], alphabet: &[u8], to: &mut Vec<u8>) {
    // @param group: the bytes.
    let letters = |group: [u8; 5]| {
        let [a, b, c, d, e] = group.map(u64::from);
        let value = a << 32 | b << 24 | c << 16 | d << 8 | e;
        BITS.map(|at| alphabet[((value >> (35 - 5 * at)) & 31) as usize])
    };
    let (groups, rest) = bytes.as_chunks::<5>();
    let start = to.len();
    to.resize(start + groups.len() * 8, 0);
    for (group, text) in groups.iter().zip(to[start..].as_chunks_mut::<8>().0) {
        *text = letters(*group);
    }
    if !rest.is_empty() {
        let mut group = [0; 5];
        group[..rest.len()].copy_from_slice(rest);
        let mut text = letters(group);
        text[(rest.len() * 8).div_ceil(5)..].fill(b'=');
        to.extend_from_slice(&text);
    }
}

/// Writes bytes in Z85. @param bytes: they. @param alphabet: the characters. @param to: gets them. @returns whether they are whole groups.
fn in_z85(bytes: &[u8], alphabet: &[u8], to: &mut Vec<u8>) -> bool {
    let (groups, rest) = bytes.as_chunks::<4>();
    for group in groups {
        let value = u32::from_be_bytes(*group);
        to.extend_from_slice(&[85_u32.pow(4), 85_u32.pow(3), 85 * 85, 85, 1].map(|unit| alphabet[(value / unit % 85) as usize]));
    }
    rest.is_empty()
}

/// How many characters of base58 a limb holds, and the number that is one more than it can.
const LIMB: (usize, u64) = (10, 58_u64.pow(10));

/// Writes bytes in base58: as one number. @param bytes: all of them. @param alphabet: the characters. @param to: gets them.
fn in_base58(bytes: &[u8], alphabet: &[u8], to: &mut Vec<u8>) {
    let zeros = bytes.iter().take_while(|byte| **byte == 0).count();
    to.extend(std::iter::repeat_n(alphabet[0], zeros));
    let mut limbs: Vec<u64> = Vec::new();
    for piece in bytes[zeros..].chunks(4) {
        crate::stop::check();
        let mut more = piece.iter().fold(0, |value, byte| value << 8 | u64::from(*byte));
        for limb in &mut limbs {
            let value = u128::from(*limb) << (8 * piece.len()) | u128::from(more);
            (*limb, more) = ((value % u128::from(LIMB.1)) as u64, (value / u128::from(LIMB.1)) as u64);
        }
        if more > 0 {
            limbs.push(more);
        }
    }
    let mut digits: Vec<u8> =
        limbs.iter().flat_map(|limb| (0..LIMB.0 as u32).map(move |at| alphabet[(limb / 58_u64.pow(at) % 58) as usize])).collect();
    while digits.last() == Some(&alphabet[0]) {
        digits.pop();
    }
    to.extend(digits.iter().rev());
}

/// Writes the bytes that a text stands for. @param io: the command's streams. @param tool: its name. @param from: the text. @param code: how it was written. @param skips: whether characters the code does not know are passed over.
fn decode(io: &mut Io, tool: &str, from: &mut dyn Read, code: Code, skips: bool) -> Result<u8, Stop> {
    let values = code.values();
    let places = places(&values);
    let mut room = vec![0; if code == Code::Base64Url { URL_ROOM } else { ROOM }];
    let mut bytes = Vec::with_capacity(ROOM);
    let mut left = Vec::with_capacity(8);
    loop {
        let (mut held, end) = fill(from, &mut room);
        if skips {
            // @param byte: a character of the text.
            let is_known = |byte: u8| values[usize::from(byte)] != FOREIGN || (byte == b'=' && code.is_padded());
            let mut kept = 0;
            for at in 0..held {
                let byte = room[at];
                room[kept] = byte;
                kept += usize::from(is_known(byte));
            }
            held = kept;
        } else {
            held = joined(&mut room[..held]);
        }
        let text = &room[..held];
        bytes.clear();
        let is_right = if code == Code::Base58 {
            of_letters(text, &values, &mut left)
                && (end.is_none() || {
                    of_base58(&left, &mut bytes);
                    true
                })
        } else {
            !(code == Code::Base64Url && text.iter().any(|byte| matches!(byte, b'+' | b'/')))
                && of_groups(text, code, (&values, &places), &mut left, &mut bytes)
                && (!matches!(end, Some(Ok(()))) || of_rest(code, &values, &mut left, &mut bytes))
        };
        io.out.write_all(&bytes)?;
        if !is_right {
            io.complain(tool, "invalid input");
            return Ok(1);
        }
        if let Some(end) = end {
            return Ok(ended(io, tool, &end));
        }
    }
}

/// Takes the line ends out of a text. @param text: it. @returns how much of it is left, from its start on.
fn joined(text: &mut [u8]) -> usize {
    let (mut kept, mut at) = (0, 0);
    while at < text.len() {
        let end = memchr::memchr(b'\n', &text[at..]).map_or(text.len(), |length| at + length);
        text.copy_within(at..end, kept);
        kept += end - at;
        at = end + 1;
    }
    kept
}

/// Reads groups as long as nothing but characters of the code stands in them. @param text: the text. @param values: of its characters. @param radix: how many characters the code has. @param to: gets the bytes. @param bytes: those of a group, if it is right. @returns the text from the first other group on.
fn known<'a, const LETTERS: usize, const BYTES: usize>(
    text: &'a [u8],
    values: &[u8; 256],
    radix: u8,
    to: &mut Vec<u8>,
    bytes: impl Fn([u8; LETTERS]) -> Option<[u8; BYTES]>,
) -> &'a [u8] {
    let (groups, _) = text.as_chunks::<LETTERS>();
    let mut count = 0;
    for group in groups {
        let all = group.map(|letter| values[usize::from(letter)]);
        let is_known = all.iter().fold(0, |most, value| (*value).max(most)) < radix;
        let Some(bytes) = is_known.then(|| bytes(all)).flatten() else { break };
        to.extend_from_slice(&bytes);
        count += 1;
    }
    &text[count * LETTERS..]
}

/// What each character of base64 stands for at each of the four places of a group; [`WRONG`] and more if it is none.
type Places = [[u32; 256]; 4];

/// More than three bytes hold.
const WRONG: u32 = 1 << 24;

/// Makes them. @param values: of the characters.
fn places(values: &[u8; 256]) -> Box<Places> {
    // @param place: which of the four.
    let of_place = |place: usize| values.map(|value| if value == FOREIGN { WRONG } else { u32::from(value) << (18 - 6 * place) });
    Box::new(std::array::from_fn(of_place))
}

/// [`known`] for base64. @param text: the text. @param places: by [`places`]. @param to: gets the bytes. @returns the text from the first other group on.
fn known_64<'a>(text: &'a [u8], places: &Places, to: &mut Vec<u8>) -> &'a [u8] {
    // @param group: four characters.
    let value = |group: &[u8; 4]| group.iter().zip(places).fold(0, |value, (letter, values)| value | values[usize::from(*letter)]);
    let (blocks, _) = text.as_chunks::<8>();
    let start = to.len();
    to.resize(start + blocks.len() * 6, 0);
    let mut count = 0;
    for (block, bytes) in blocks.iter().zip(to[start..].as_chunks_mut::<6>().0) {
        let [first, second] = [[block[0], block[1], block[2], block[3]], [block[4], block[5], block[6], block[7]]];
        let (first, second) = (value(&first), value(&second));
        if (first | second) >= WRONG {
            break;
        }
        let [_, _, all @ ..] = (u64::from(first) << 24 | u64::from(second)).to_be_bytes();
        *bytes = all;
        count += 1;
    }
    to.truncate(start + count * 6);
    let (groups, _) = text[count * 8..].as_chunks::<4>();
    let mut read = count * 8;
    for group in groups {
        let value = value(group);
        if value >= WRONG {
            break;
        }
        to.extend_from_slice(&value.to_be_bytes()[1..]);
        read += 4;
    }
    &text[read..]
}

/// Reads whole groups of characters. @param text: the next of the text. @param code: how it was written. @param values: of its characters. @param places: by [`places`]. @param left: what is left of the text before, and gets what is left of this one. @param to: gets the bytes. @returns whether all is right.
fn of_groups(mut text: &[u8], code: Code, (values, places): (&[u8; 256], &Places), left: &mut Vec<u8>, to: &mut Vec<u8>) -> bool {
    let (_, size) = code.group();
    while !text.is_empty() {
        if left.is_empty() {
            text = match code.group() {
                (3, 4) => known_64(text, places, to),
                (5, 8) => known(text, values, 32, to, |all: [u8; 8]| {
                    let value = all.iter().fold(0, |held, value| held << 5 | u64::from(*value));
                    let [_, _, _, bytes @ ..] = value.to_be_bytes();
                    Some(bytes)
                }),
                (4, 5) => known(text, values, 85, to, |all: [u8; 5]| {
                    let value = all.iter().fold(0, |held, value| held * 85 + u64::from(*value));
                    u32::try_from(value).ok().map(u32::to_be_bytes)
                }),
                (1, 2) => known(text, values, 16, to, |[a, b]| Some([a << 4 | b])),
                _ => text,
            };
        }
        let Some((&letter, later)) = text.split_first() else { break };
        text = later;
        if letter == b'\n' {
            continue;
        }
        if !code.is_padded() && values[usize::from(letter)] == FOREIGN {
            return false;
        }
        left.push(letter);
        if left.len() == size {
            let is_right = of_group(left, code, values, to);
            left.clear();
            if !is_right {
                return false;
            }
        }
    }
    true
}

/// Reads what is left of a text that has ended: the `=` that a short group lacks are put to it. @param code: how it was written. @param values: of its characters. @param left: what is left. @param to: gets the bytes. @returns whether all is right.
fn of_rest(code: Code, values: &[u8; 256], left: &mut Vec<u8>, to: &mut Vec<u8>) -> bool {
    if left.is_empty() {
        return true;
    }
    if !code.is_padded() {
        return false;
    }
    if !left.contains(&b'=') {
        left.resize(code.group().1, b'=');
    }
    of_group(left, code, values, to)
}

/// Reads one group of characters; of a wrong one the bytes before the fault are read. @param group: it. @param code: how it was written. @param values: of its characters. @param to: gets the bytes. @returns whether it is right.
fn of_group(group: &[u8], code: Code, values: &[u8; 256], to: &mut Vec<u8>) -> bool {
    // @param at: which character.
    let value = |at: usize| group.get(at).map_or(FOREIGN, |letter| values[usize::from(*letter)]);
    // @param bits: how many each character stands for.
    let all = |bits: u32| (0..group.len()).fold(0_u64, |all, at| all << bits | u64::from(value(at)));
    match code {
        Code::Base16 => to.push(all(4) as u8),
        Code::Base2Msbf => to.push(all(1) as u8),
        Code::Base2Lsbf => to.push((all(1) as u8).reverse_bits()),
        Code::Z85 => match u32::try_from((0..5).fold(0_u64, |all, at| all * 85 + u64::from(value(at)))) {
            Ok(bytes) => to.extend(bytes.to_be_bytes()),
            Err(_) => return false,
        },
        _ => {
            let (size, letters) = code.group();
            let bits = size * 8 / letters;
            if size == 5 && group.len() < letters {
                return false;
            }
            let (mut held, mut width, mut at) = (0_u32, 0, 0);
            for byte in 0..size {
                if byte > 0 && group.get(at) == Some(&b'=') {
                    return group.len() == letters && group[at..].iter().all(|letter| *letter == b'=') && held & ((1 << width) - 1) == 0;
                }
                while width < 8 {
                    let letter = value(at);
                    if letter == FOREIGN {
                        return false;
                    }
                    held = held << bits | u32::from(letter);
                    width += bits;
                    at += 1;
                }
                width -= 8;
                to.push((held >> width) as u8);
            }
        }
    }
    true
}

/// Collects the values of characters that make one number. @param text: the next of the text. @param values: of its characters. @param to: gets them. @returns whether all are known.
fn of_letters(text: &[u8], values: &[u8; 256], to: &mut Vec<u8>) -> bool {
    to.extend(text.iter().filter(|letter| **letter != b'\n').map(|letter| values[usize::from(*letter)]));
    !to.contains(&FOREIGN)
}

/// Reads a number in base58. @param digits: the values of its characters. @param to: gets the bytes.
fn of_base58(digits: &[u8], to: &mut Vec<u8>) {
    let zeros = digits.iter().take_while(|digit| **digit == 0).count();
    to.resize(to.len() + zeros, 0);
    let mut limbs: Vec<u32> = Vec::new();
    for piece in digits[zeros..].chunks(LIMB.0) {
        crate::stop::check();
        let unit = 58_u64.pow(piece.len() as u32);
        let mut more = piece.iter().fold(0, |value, digit| value * 58 + u64::from(*digit));
        for limb in &mut limbs {
            let value = u128::from(*limb) * u128::from(unit) + u128::from(more);
            (*limb, more) = (value as u32, (value >> 32) as u64);
        }
        while more > 0 {
            limbs.push(more as u32);
            more >>= 32;
        }
    }
    let bytes: Vec<u8> = limbs.iter().rev().flat_map(|limb| limb.to_be_bytes()).collect();
    to.extend(bytes.iter().skip_while(|byte| **byte == 0));
}

/// The help text. @param tool: the command's name.
fn usage(tool: &str) -> String {
    let codes = "      --base64     as base64 does it
      --base64url  as base64, with - and _ in place of + and /
      --base58     letters and digits that do not look alike
      --base32     as base32 does it
      --base32hex  as base32, with the digits first
      --base16     two hexadecimal digits for each byte
      --base2msbf  eight bits for each byte, the highest first
      --base2lsbf  eight bits for each byte, the lowest first
      --z85        five characters for four bytes
";
    let (what, codes) = if tool == "basenc" { ("the code that an option names", codes) } else { (tool, "") };
    format!(
        "Usage: {tool} [OPTION]... [FILE]
Write FILE in {what}, or decode it. With no FILE, or when FILE is -, read
standard input.

{codes}  -d, --decode          decode
  -i, --ignore-garbage  pass over characters that do not belong to the code
  -w, --wrap=COLS       lines of COLS characters (76); 0 is one line
      --help            display this help and exit
      --version         output version information and exit
"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// @param code: the code. @param bytes: what to write. @returns the text.
    fn written(code: Code, bytes: &[u8]) -> String {
        let mut text = Vec::new();
        match code {
            Code::Base64 | Code::Base64Url => in_base64(bytes, code.alphabet(), &pairs(code.alphabet()), &mut text),
            Code::Base32 | Code::Base32Hex => in_base32(bytes, code.alphabet(), &mut text),
            Code::Base58 => in_base58(bytes, code.alphabet(), &mut text),
            _ => assert!(in_z85(bytes, code.alphabet(), &mut text)),
        }
        String::from_utf8(text).unwrap()
    }

    /// @param code: the code. @param text: what to read. @returns the bytes, and whether all was right.
    fn read(code: Code, text: &str) -> (Vec<u8>, bool) {
        let (values, mut left, mut bytes) = (code.values(), Vec::new(), Vec::new());
        let is_right = of_groups(text.as_bytes(), code, (&values, &places(&values)), &mut left, &mut bytes)
            && of_rest(code, &values, &mut left, &mut bytes);
        (bytes, is_right)
    }

    #[test]
    fn lines_are_as_long_as_asked_for_however_the_text_comes() {
        let text: Vec<u8> = (b'a'..=b'z').cycle().take(1000).collect();
        for width in [1, 75, USUAL, 77, 2000] {
            for piece in [1, 7, 76, 100, 152, 1000] {
                let (mut lines, mut column) = (Vec::new(), 0);
                text.chunks(piece).for_each(|piece| wrapped(piece, width, &mut column, &mut lines));
                let asked: Vec<&[u8]> = text.chunks(width).collect();
                assert_eq!(lines, asked.join(&b'\n'), "{width} {piece}");
            }
        }
    }

    #[test]
    fn what_is_written_is_read_again() {
        let bytes: Vec<u8> = (0..=255).cycle().take(1024).collect();
        for code in [Code::Base64, Code::Base64Url, Code::Base32, Code::Base32Hex, Code::Z85] {
            let steps = if code == Code::Z85 { 4 } else { 1 };
            for length in (0..64).chain([1020]).filter(|length| length % steps == 0) {
                let text = written(code, &bytes[..length]);
                assert_eq!(read(code, &text), (bytes[..length].to_vec(), true), "{code:?} {length}");
                assert_eq!(read(code, text.trim_end_matches('=')), (bytes[..length].to_vec(), true), "{code:?} {length}");
            }
        }
        for code in [Code::Base64, Code::Base64Url] {
            let mut slowly = Vec::new();
            for group in bytes.chunks(3) {
                in_base64(group, code.alphabet(), &pairs(code.alphabet()), &mut slowly);
            }
            assert_eq!(written(code, &bytes).as_bytes(), slowly, "{code:?}");
        }
        for start in [0, 1, 250] {
            for length in 0..80 {
                let bytes = &bytes[start..start + length];
                let (mut digits, mut again) = (Vec::new(), Vec::new());
                assert!(of_letters(written(Code::Base58, bytes).as_bytes(), &Code::Base58.values(), &mut digits));
                of_base58(&digits, &mut again);
                assert_eq!(again, bytes);
            }
        }
        assert_eq!(written(Code::Base58, b"Hello World!"), "2NEpo7TZRRrLZSi2U");
        assert_eq!(written(Code::Z85, &[0x86, 0x4f, 0xd2, 0x6f, 0xb5, 0x59, 0xf7, 0x5b]), "HelloWorld");
    }

    #[test]
    fn a_wrong_group_gives_the_bytes_before_its_fault() {
        for (code, text, bytes, is_right) in [
            (Code::Base64, "YWJj!!!!", "abc", false),
            (Code::Base64, "YWJjYQ", "abca", true),
            (Code::Base64, "YWJjYW", "abca", false),
            (Code::Base64, "YWJjYW=", "abca", false),
            (Code::Base64, "YWJjY", "abc", false),
            (Code::Base64, "YQ==Yg==", "ab", true),
            (Code::Base64, "YQ==Yg", "ab", true),
            (Code::Base64, "=", "", false),
            (Code::Base64, "YW=j", "a", false),
            (Code::Base64, "Y\nW\nJ\n\nj", "abc", true),
            (Code::Base32, "ME======", "a", true),
            (Code::Base32, "ME", "a", true),
            (Code::Base32, "ME====", "", false),
            (Code::Base32, "MFRGG!!!", "abc", false),
            (Code::Z85, "%nSc", "", false),
            (Code::Z85, "%nSc1", "", false),
        ] {
            assert_eq!(read(code, text), (bytes.as_bytes().to_vec(), is_right), "{code:?} {text}");
        }
    }
}
