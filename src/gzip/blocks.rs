//! bzip2's format, made and read by several threads: the data is cut where bzip2 itself ends its blocks, so that the result is the same to the last bit.

use std::io::{self, Read, Write};

use bzip2::{Action, Compress, Compression, Decompress, Status};

use super::Fault;
use super::crew::Crew;

/// What a block, and the end of a stream, begin with, in bits.
const BEGINS: u64 = 0x3141_5926_5359;
const ENDS: u64 = 0x1772_4538_5090;
/// How many bits those are, and a checksum behind them.
const MARK: usize = 48;
const SUM: usize = 32;

/// How much of a block is unpacked at a time: one of all the same bytes comes to fifty times its size.
const STEP: usize = 1 << 22;

/// `bzip2` writes only so much at a time, and nothing of a part in which something is wrong.
const WRITTEN: usize = 5000;

/// Which two bytes stand within a mark, behind the byte in which it begins: a bit for each two.
static WITHIN: [u64; 1024] = {
    let mut set = [0; 1024];
    let mut shift = 0;
    while shift < 8 {
        let (begins, ends) = (BEGINS >> (24 + shift) & 0xffff, ENDS >> (24 + shift) & 0xffff);
        set[begins as usize / 64] |= 1 << (begins % 64);
        set[ends as usize / 64] |= 1 << (ends % 64);
        shift += 1;
    }
    set
};

/// The bits of bytes, from any of them on, as a number. @param bytes: the bytes. @param at: the first bit. @param count: how many, up to 56.
fn bits(bytes: &[u8], at: usize, count: usize) -> u64 {
    let word = bytes.iter().skip(at / 8).chain(std::iter::repeat(&0)).take(8).fold(0, |word, byte| word << 8 | u64::from(*byte));
    if count == 0 { 0 } else { word << (at % 8) >> (64 - count) }
}

/// Bits put behind each other.
#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    /// How many of the last byte's bits are set already, if not all.
    held: usize,
}

impl Bits {
    /// @param bytes: where they are. @param from: the first of them. @param to: the first that is left.
    fn put(&mut self, bytes: &[u8], from: usize, to: usize) {
        if from >= to {
            return;
        }
        let (first, skip, count) = (from / 8, from % 8, to - from);
        let mut taken = 0;
        if self.held > 0 {
            taken = (8 - self.held).min(count);
            let part = bits(bytes, from, taken) << (8 - self.held - taken);
            if let Some(last) = self.bytes.last_mut() {
                *last |= u8::try_from(part).unwrap_or_default();
            }
        }
        let source = &bytes[first..to.div_ceil(8)];
        let (from, whole) = (skip + taken, (count - taken) / 8);
        if from.is_multiple_of(8) {
            self.bytes.extend_from_slice(&source[from / 8..][..whole]);
        } else {
            let (left, right) = (from % 8, 8 - from % 8);
            self.bytes.extend(source[from / 8..].windows(2).take(whole).map(|pair| pair[0] << left | pair[1] >> right));
        }
        let rest = (count - taken) % 8;
        if rest > 0 {
            let last = bits(source, from + whole * 8, rest) << (8 - rest);
            self.bytes.push(u8::try_from(last).unwrap_or_default());
        }
        self.held = (self.held + count) % 8;
    }

    /// @param number: whose lowest bits are put. @param count: how many of them.
    fn put_number(&mut self, number: u64, count: usize) {
        self.put(&number.to_be_bytes(), 64 - count, 64);
    }
}

/// The checksum of a stream with one more block. @param stream: that of the ones before. @param block: that of the block.
const fn with_block(stream: u32, block: u32) -> u32 {
    stream.rotate_left(1) ^ block
}

/// A block, packed as a stream of its own.
struct Packed {
    stream: Vec<u8>,
    /// The first bit behind the block.
    end: usize,
    sum: u32,
}

/// Packs a block that a thread was given. @param level: from 1 to 9. @param block: its bytes.
fn pack_given(level: &mut u32, block: Vec<u8>) -> io::Result<Packed> {
    pack(&block, *level)
}

/// Packs a block. @param block: its bytes. @param level: from 1 to 9.
fn pack(block: &[u8], level: u32) -> io::Result<Packed> {
    let mut stream = Vec::with_capacity(block.len() / 4 + 1024);
    let mut state = Compress::new(Compression::new(level), 0);
    let mut taken = 0;
    while state.compress_vec(&block[taken..], &mut stream, Action::Finish).map_err(io::Error::other)? != Status::StreamEnd {
        taken = usize::try_from(state.total_in()).unwrap_or(block.len());
        stream.reserve(stream.len().max(1024));
    }
    let sum = bits(&stream, SUM + MARK, SUM);
    let ends = stream.len() * 8 - MARK - SUM;
    let end = (ends - 7..=ends).find(|&end| bits(&stream, end, MARK) == ENDS && bits(&stream, end + MARK, SUM) == sum);
    let end = end.ok_or_else(|| io::Error::other("the end of a block was not found"))?;
    Ok(Packed { stream, end, sum: u32::try_from(sum).unwrap_or_default() })
}

/// Where the block ends that is being filled: bzip2 shortens runs of the same byte before it counts.
struct Filling {
    most: usize,
    count: usize,
    /// The byte that came last, and how often.
    run: Option<(u8, usize)>,
}

impl Filling {
    /// @param level: from 1 to 9.
    const fn new(level: u32) -> Self {
        Self { most: 100_000 * level as usize - 19, count: 0, run: None }
    }

    /// Takes bytes until the block is full. @param bytes: what comes next. @returns how many of them were looked at if it is full: the last one belongs to the next block.
    fn take(&mut self, bytes: &[u8]) -> Option<usize> {
        for (at, &byte) in bytes.iter().enumerate() {
            match &mut self.run {
                Some((last, length)) if *last == byte && *length < 255 => *length += 1,
                run => {
                    self.count += run.map_or(0, |(_, length)| if length < 4 { length } else { 5 });
                    *run = Some((byte, 1));
                    if self.count >= self.most {
                        self.count = 0;
                        return Some(at + 1);
                    }
                }
            }
        }
        None
    }
}

/// Packs what is written to it, once it is [finished](Self::finish).
pub(crate) struct Packer<W> {
    to: W,
    level: u32,
    /// What has come of the next block.
    block: Vec<u8>,
    filling: Filling,
    crew: Option<Crew<Vec<u8>, io::Result<Packed>>>,
    has_crew: bool,
    made: Bits,
    sum: u32,
}

impl<W: Write> Packer<W> {
    /// @param to: where to. @param level: from 1 to 9.
    pub(crate) fn new(to: W, level: u32) -> Self {
        let made = Bits { bytes: format!("BZh{level}").into_bytes(), held: 0 };
        Self { to, level, block: Vec::new(), filling: Filling::new(level), crew: None, has_crew: false, made, sum: 0 }
    }

    /// Writes a packed block. @param packed: it.
    fn put(&mut self, packed: &Packed) -> io::Result<()> {
        self.made.put(&packed.stream, 32, packed.end);
        self.sum = with_block(self.sum, packed.sum);
        let whole = self.made.bytes.len() - usize::from(self.made.held > 0);
        self.to.write_all(&self.made.bytes[..whole])?;
        self.made.bytes.drain(..whole);
        Ok(())
    }

    /// Writes what is done of the blocks. @param most: how many may still be under way after that.
    fn collect(&mut self, most: usize) -> io::Result<()> {
        while let Some(crew) = &mut self.crew
            && let Some(packed) = crew.next(most)?
        {
            self.put(&packed?)?;
        }
        Ok(())
    }

    /// Has the block packed that has come. @param is_last: whether nothing comes after it.
    fn pass_on(&mut self, is_last: bool) -> io::Result<()> {
        if !is_last && !self.has_crew {
            self.has_crew = true;
            let level = self.level;
            self.crew = Crew::new(2, move || level, pack_given);
        }
        let block = std::mem::take(&mut self.block);
        let Some(crew) = &mut self.crew else {
            return if block.is_empty() { Ok(()) } else { self.put(&pack(&block, self.level)?) };
        };
        if !block.is_empty() {
            crew.give(block)?;
        }
        let most = if is_last { 0 } else { crew.most - 1 };
        self.collect(most)
    }

    /// Packs what is left, and writes the end.
    pub(crate) fn finish(mut self) -> io::Result<W> {
        self.pass_on(true)?;
        self.made.put_number(ENDS, MARK);
        self.made.put_number(self.sum.into(), SUM);
        self.to.write_all(&self.made.bytes)?;
        Ok(self.to)
    }
}

impl<W: Write> Write for Packer<W> {
    /// Takes bytes. @param data: the bytes.
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut rest = data;
        while let Some(taken) = self.filling.take(rest) {
            let (ends, next) = rest.split_at(taken - 1);
            self.block.extend_from_slice(ends);
            self.pass_on(false)?;
            self.block.push(next[0]);
            rest = &next[1..];
        }
        self.block.extend_from_slice(rest);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A block that is being unpacked, as a stream of its own.
struct Unpacking {
    stream: Vec<u8>,
    taken: usize,
    state: Decompress,
    /// What came of it last.
    bytes: Vec<u8>,
    how: How,
    /// How much was taken in when the first byte came out: the whole block.
    all: usize,
    /// Whether the library, when it found a fault within the block, did not say how much of it had come out by then.
    is_lost: bool,
}

/// How far a block is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum How {
    Unfinished,
    Whole,
    Broken,
    /// More would have to follow.
    Cut,
}

impl Unpacking {
    /// @param level: that of its stream. @param block: its bits, with what they begin with. @param is_cut: whether the file ends within it.
    fn new(level: u8, block: &Bits, is_cut: bool) -> Self {
        let mut stream = Bits { bytes: vec![b'B', b'Z', b'h', level], held: 0 };
        let count = block.bytes.len() * 8 - if block.held > 0 { 8 - block.held } else { 0 };
        stream.put(&block.bytes, 0, count);
        if !is_cut {
            stream.put_number(ENDS, MARK);
            stream.put_number(bits(&block.bytes, MARK, SUM), SUM);
        }
        let mut unpacking = Self {
            stream: stream.bytes,
            taken: 0,
            state: Decompress::new(false),
            bytes: Vec::with_capacity(1 << 20),
            how: How::Unfinished,
            all: 0,
            is_lost: false,
        };
        let mut first = [0];
        unpacking.step(Some(&mut first));
        unpacking.all = unpacking.taken;
        if unpacking.state.total_out() > 0 {
            unpacking.bytes.push(first[0]);
        }
        unpacking.go_on();
        unpacking
    }

    /// Unpacks the next part of it.
    fn go_on(&mut self) {
        while self.how == How::Unfinished && self.bytes.len() < STEP {
            self.bytes.reserve((1 << 20).min(STEP - self.bytes.len()));
            self.step(None);
        }
    }

    /// Unpacks the block once more, as much at a time as `bzip2`, up to the fault within it. @param parts: is given what it was not given before.
    fn again(&self, parts: &mut Parts<'_>) -> Result<(), Fault> {
        let (mut state, mut part) = (Decompress::new(false), vec![0; WRITTEN]);
        let (known, mut done) = (usize::try_from(self.state.total_out()).unwrap_or_default(), 0);
        let mut size = WRITTEN - (parts.kept.len() + WRITTEN - known % WRITTEN) % WRITTEN;
        loop {
            let taken = usize::try_from(state.total_in()).unwrap_or_default();
            if state.decompress(&self.stream[taken..], &mut part[..size]).is_err() {
                return Ok(());
            }
            let all = usize::try_from(state.total_out()).unwrap_or_default();
            if all == done {
                return Ok(());
            }
            parts.put(part[..all - done].get(known.saturating_sub(done)..).unwrap_or_default())?;
            (done, size) = (all, WRITTEN);
        }
    }

    /// Has the library go on once. @param one: where a single byte goes, or nothing where what comes goes behind the others.
    fn step(&mut self, one: Option<&mut [u8; 1]>) {
        let before = (self.taken, self.state.total_out());
        let rest = &self.stream[self.taken..];
        let status = match one {
            Some(byte) => self.state.decompress(rest, byte),
            None => self.state.decompress_vec(rest, &mut self.bytes),
        };
        self.taken = usize::try_from(self.state.total_in()).unwrap_or(self.taken);
        self.is_lost = status.is_err() && before.1 > 0 && before.1 == self.state.total_out();
        self.how = match status {
            Ok(Status::StreamEnd) => How::Whole,
            Ok(_) if before != (self.taken, self.state.total_out()) => How::Unfinished,
            Ok(_) => How::Cut,
            Err(_) => How::Broken,
        };
    }
}

/// What a stream is told to be when it is not whole.
pub(super) const BROKEN: &str = "Data integrity error when decompressing.";
pub(super) const CUT: &str = "Compressed file ends unexpectedly;\n\tperhaps it is corrupted?  *Possible* reason follows.";

/// What a file is told to be in which no stream begins.
pub(super) const OTHER: &str = "is not a bzip2 file.";

/// What `bzip2` says of a file that it cannot unpack. @param called: the name it runs by. @param name: the file. @param what: what is wrong with it, one of the above. @param is_quiet: whether only the most important is told.
pub(super) fn complaint(called: &str, name: &str, what: &str, is_quiet: bool) -> String {
    match what {
        BROKEN if is_quiet => return format!("\n{called}: {what}\n"),
        _ if is_quiet => return String::new(),
        OTHER => return format!("{called}: {name} {what}\n"),
        _ => {}
    }
    let reason = match (what, name) {
        (CUT, "(stdin)") => format!("{called}: Inappropriate ioctl for device\n"),
        (CUT, _) => format!("{called}: Success\n"),
        _ => String::new(),
    };
    format!(
        "\n{called}: {what}\n{reason}\tInput file = {name}, output file = (stdout)\n\n\
         It is possible that the compressed file(s) have become corrupted.\n\
         You can use the -tvv option to test integrity of such files.\n\n\
         You can use the `bzip2recover' program to attempt to recover\n\
         data from undamaged sections of corrupted files.\n\n"
    )
}

/// What is written of a stream that may still turn out to be broken: whole parts, and the rest at its end. A whole part is kept until something follows it, too, for `bzip2` looks at what comes behind a block as soon as it has all of that.
struct Parts<'a> {
    to: &'a mut dyn Write,
    kept: Vec<u8>,
}

impl Parts<'_> {
    /// @param bytes: what was unpacked.
    fn put(&mut self, bytes: &[u8]) -> Result<(), Fault> {
        let mut bytes = bytes;
        if !self.kept.is_empty() {
            let (first, others) = bytes.split_at(bytes.len().min(WRITTEN - self.kept.len()));
            self.kept.extend_from_slice(first);
            if others.is_empty() {
                return Ok(());
            }
            self.end()?;
            bytes = others;
        }
        let (whole, rest) = bytes.split_at(bytes.len().saturating_sub(1) / WRITTEN * WRITTEN);
        self.to.write_all(whole).map_err(Fault::Write)?;
        self.kept.extend_from_slice(rest);
        Ok(())
    }

    /// Writes a whole part that was kept, but no other. @param is_seen: whether what is wrong was seen while that part was made, which is lost then.
    fn fail(&mut self, is_seen: bool) -> Result<(), Fault> {
        if is_seen || self.kept.len() < WRITTEN {
            self.kept.clear();
        }
        self.end()
    }

    /// Writes what is left of a stream that is whole.
    fn end(&mut self) -> Result<(), Fault> {
        self.to.write_all(&self.kept).map_err(Fault::Write)?;
        self.kept.clear();
        Ok(())
    }
}

/// The packed bytes, as far as they were read and are not used yet.
struct Input<'a> {
    from: &'a mut dyn Read,
    bytes: Vec<u8>,
    is_over: bool,
    /// How many were used.
    used: usize,
}

/// Whether `bzip2`, which reads as much at a time as it writes, needs no more of the file than it has to see that something is wrong with it. @param end: where a block ends, as a byte of the file. @param at: where the fault is.
const fn is_seen(end: usize, at: usize) -> bool {
    at <= (end / WRITTEN + 1) * WRITTEN
}

impl Input<'_> {
    /// Leaves bytes behind. @param count: how many.
    fn skip(&mut self, count: usize) {
        self.bytes.drain(..count);
        self.used += count;
    }

    /// Whether what begins here is the start of a stream, as far as it goes: nothing where it is not, and whether it is all there.
    fn starts(&mut self) -> Result<Option<bool>, Fault> {
        let is_there = self.fill(4)?;
        let is_start = b"BZh".iter().zip(&self.bytes).all(|(want, is)| want == is);
        let is_level = self.bytes.get(3).is_none_or(|level| (b'1'..=b'9').contains(level));
        Ok((is_start && is_level).then_some(is_there))
    }

    /// Reads until so many bytes are there, or no more come. @param count: how many. @returns whether they are.
    fn fill(&mut self, count: usize) -> Result<bool, Fault> {
        while self.bytes.len() < count && !self.is_over {
            let step = (count - self.bytes.len()).max(1 << 18);
            let read = (&mut *self.from).take(step as u64).read_to_end(&mut self.bytes).map_err(Fault::Read)?;
            self.is_over = read < step;
        }
        Ok(self.bytes.len() >= count)
    }

    /// Where the next mark is, as a bit, and whether it ends the stream. @param from: the first bit to look at. @param sum: the checksum that the stream has if it ends there.
    fn mark(&mut self, from: usize, sum: u32) -> Result<Option<(usize, bool)>, Fault> {
        let mut at = from / 8;
        while self.fill(at + 16)? || at + 6 < self.bytes.len() {
            let last = self.bytes.len() - 6;
            // @param at: a place.
            let is_likely = |at: &usize| {
                let within = usize::from(u16::from_be_bytes([self.bytes[at + 1], self.bytes[at + 2]]));
                WITHIN[within / 64] >> (within % 64) & 1 != 0
            };
            let Some(likely) = (at..last).find(is_likely) else {
                at = last.max(at);
                if self.is_over {
                    break;
                }
                continue;
            };
            at = likely + 1;
            for place in (likely * 8..at * 8).filter(|place| *place >= from) {
                match bits(&self.bytes, place, MARK) {
                    BEGINS => return Ok(Some((place, false))),
                    ENDS => {
                        let is_whole = self.fill((place + MARK + SUM).div_ceil(8))?;
                        if !is_whole || bits(&self.bytes, place + MARK, SUM) == u64::from(sum) {
                            return Ok(Some((place, true)));
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(None)
    }
}

/// A block for a helper: the level, the block, whether it is cut, and where it is.
type Job = (u8, Bits, bool, usize);

/// Unpacks a block that a helper was given. @param _tools: it needs none. @param job: the block.
fn unpack_given(_tools: &mut (), job: Job) -> (Unpacking, usize) {
    let (level, block, is_cut, at) = job;
    (Unpacking::new(level, &block, is_cut), at)
}

/// What unpacks streams.
pub(super) struct Unpacker<'a> {
    input: Input<'a>,
    crew: Option<Crew<Job, (Unpacking, usize)>>,
    /// Whether helpers were asked for.
    has_crew: bool,
}

impl<'a> Unpacker<'a> {
    /// @param from: gives the packed bytes.
    pub(super) const fn new(from: &'a mut dyn Read) -> Self {
        Self { input: Input { from, bytes: Vec::new(), is_over: false, used: 0 }, crew: None, has_crew: false }
    }

    /// Has a block unpacked. @param level: that of its stream. @param block: its bits. @param parts: is written to. @param next: what comes behind it: whether that is the end of the stream, or nothing where the file ends within the block. @param at: where it is in the file.
    fn give(&mut self, level: u8, block: Bits, parts: &mut Parts<'_>, next: Option<bool>, at: usize) -> Result<(), Fault> {
        let is_cut = next.is_none();
        if next == Some(false) && !self.has_crew {
            self.has_crew = true;
            self.crew = Crew::new(1, || (), unpack_given);
        }
        match &mut self.crew {
            Some(crew) => {
                crew.give((level, block, is_cut, at)).map_err(Fault::Write)?;
                let most = crew.most;
                self.collect(level, parts, most)
            }
            None => self.write(level, (Unpacking::new(level, &block, is_cut), at), parts),
        }
    }

    /// Writes what is unpacked of the blocks. @param level: that of their stream. @param parts: is written to. @param most: how many may still be under way after that.
    fn collect(&mut self, level: u8, parts: &mut Parts<'_>, most: usize) -> Result<(), Fault> {
        while let Some(crew) = &mut self.crew
            && let Some(unpacking) = crew.next(most).map_err(Fault::Write)?
        {
            self.write(level, unpacking, parts)?;
        }
        Ok(())
    }

    /// Writes a block. What a block begins with may stand within one by chance: then it goes on in the next piece. Its checksum is looked at together with its last byte. @param level: that of its stream. @param block: it, and where it is in the file. @param parts: is written to.
    fn write(&mut self, level: u8, block: (Unpacking, usize), parts: &mut Parts<'_>) -> Result<(), Fault> {
        let (mut unpacking, at) = block;
        if matches!(unpacking.how, How::Broken | How::Cut)
            && let Some((rest, _)) = self.crew.as_mut().and_then(|crew| crew.next(0).transpose()).transpose().map_err(Fault::Write)?
        {
            let mut whole = Bits::default();
            for piece in [&unpacking.stream, &rest.stream] {
                let ends = piece.len() * 8 - MARK - SUM;
                let end = (ends - 7..=ends).rfind(|&end| bits(piece, end, MARK) == ENDS).unwrap_or(ends);
                whole.put(piece, 32, end);
            }
            let joined = Unpacking::new(level, &whole, false);
            if !matches!(joined.how, How::Broken | How::Cut) {
                unpacking = joined;
            }
        }
        loop {
            crate::stop::check();
            parts.put(&unpacking.bytes)?;
            match unpacking.how {
                How::Whole => return Ok(()),
                How::Broken if unpacking.is_lost => {
                    unpacking.again(parts)?;
                    parts.fail(false)?;
                    return Err(Fault::Data(BROKEN.to_owned()));
                }
                How::Broken => {
                    let (end, fault) =
                        if unpacking.state.total_out() == 0 { (4, unpacking.taken) } else { (unpacking.all, unpacking.taken) };
                    parts.fail(fault == end || is_seen(at + end - 4, at + fault - 4))?;
                    return Err(Fault::Data(BROKEN.to_owned()));
                }
                How::Cut => {
                    parts.fail(false)?;
                    return Err(Fault::Data(CUT.to_owned()));
                }
                How::Unfinished => {
                    unpacking.bytes.clear();
                    unpacking.go_on();
                }
            }
        }
    }

    /// Unpacks one stream, if one begins here. The first byte of a mark tells which it is to be, and the first wrong one is a fault, unless the file ends before it. @param to: where to. @returns whether one did.
    fn stream(&mut self, to: &mut dyn Write) -> Result<bool, Fault> {
        match self.input.starts()? {
            Some(true) => {}
            Some(false) if self.input.used > 0 && self.input.bytes.is_empty() => return Ok(false),
            Some(false) => return Err(Fault::Data(CUT.to_owned())),
            None => return Ok(false),
        }
        let level = self.input.bytes[3];
        let mut parts = Parts { to, kept: Vec::with_capacity(WRITTEN) };
        let (mut at, mut sum) = (32, 0);
        loop {
            let is_there = self.input.fill((at + MARK + SUM).div_ceil(8))?;
            let (begins, block) = (bits(&self.input.bytes, at, MARK), bits(&self.input.bytes, at + MARK, SUM));
            let mark = if begins >> (MARK - 8) == ENDS >> (MARK - 8) { ENDS } else { BEGINS };
            let right = ((begins ^ mark).leading_zeros() as usize - (64 - MARK)) / 8 * 8;
            if !is_there && (right == MARK || at + right + 8 > self.input.bytes.len() * 8) {
                self.collect(level, &mut parts, 0)?;
                parts.fail(false)?;
                return Err(Fault::Data(CUT.to_owned()));
            }
            if begins == ENDS && block == u64::from(sum) {
                self.collect(level, &mut parts, 0)?;
                parts.end()?;
                self.input.skip((at + MARK + SUM).div_ceil(8));
                return Ok(true);
            }
            if begins != BEGINS {
                self.collect(level, &mut parts, 0)?;
                let fault = (at + if begins == ENDS { MARK + SUM } else { right + 8 }).div_ceil(8);
                parts.fail(at > 32 && is_seen(self.input.used + at.div_ceil(8), self.input.used + fault))?;
                return Err(Fault::Data(BROKEN.to_owned()));
            }
            sum = with_block(sum, u32::try_from(block).unwrap_or_default());
            let next = self.input.mark(at + MARK, sum)?;
            let end = next.map_or(self.input.bytes.len() * 8, |(place, _)| place);
            let mut bits = Bits::default();
            bits.put(&self.input.bytes, at, end);
            self.give(level, bits, &mut parts, next.map(|(_, is_end)| is_end), self.input.used + at.div_ceil(8))?;
            if next.is_none() {
                self.collect(level, &mut parts, 0)?;
                parts.fail(false)?;
                return Err(Fault::Data(CUT.to_owned()));
            }
            self.input.skip(end / 8);
            at = end % 8;
        }
    }

    /// Unpacks all streams. @param to: where to. @returns whether something else follows them, or nothing if there is none at all.
    pub(super) fn run(mut self, to: &mut dyn Write) -> Result<Option<bool>, Fault> {
        if !self.stream(to)? {
            return Ok(None);
        }
        while self.stream(to)? {}
        Ok(Some(!self.input.bytes.is_empty()))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::{BROKEN, Bits, CUT, Packer, Unpacker, bits};
    use crate::gzip::Fault;

    /// Packs bytes. @param data: them. @param level: from 1 to 9.
    fn packed(data: &[u8], level: u32) -> Vec<u8> {
        let mut packer = Packer::new(Vec::new(), level);
        data.chunks(70_001).for_each(|part| packer.write_all(part).expect("memory takes everything"));
        packer.finish().expect("memory takes everything")
    }

    /// Unpacks bytes: what came of them, and what [`Unpacker::run`] says or what is wrong. @param packed: them.
    fn unpacked(packed: &[u8]) -> (Vec<u8>, Result<Option<bool>, String>) {
        let (mut out, mut from) = (Vec::new(), packed);
        let result = Unpacker::new(&mut from).run(&mut out);
        let result = result.map_err(|fault| if let Fault::Data(what) = fault { what } else { "input or output".to_owned() });
        (out, result)
    }

    /// Data of every kind: hard to pack, runs of all lengths, and text. @param count: how much.
    fn data(count: usize) -> Vec<u8> {
        let mut state = 7_u32;
        let mut data = Vec::new();
        while data.len() < count {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let byte = (state >> 16).to_le_bytes()[0];
            match state >> 29 {
                0 => data.extend(std::iter::repeat_n(byte, (state >> 20) as usize % 600)),
                1..=4 => data.extend(format!("line {} of the text\n", state >> 24).bytes()),
                _ => data.push(byte),
            }
        }
        data.truncate(count);
        data
    }

    /// Bytes packed by the library alone. @param data: them. @param level: from 1 to 9.
    fn by_the_library(data: &[u8], level: u32) -> Vec<u8> {
        let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::new(level));
        encoder.write_all(data).expect("memory takes everything");
        encoder.finish().expect("memory takes everything")
    }

    #[test]
    fn bits_are_put_behind_each_other() {
        let source = [0b1011_0010, 0b0110_1101, 0b1110_0001, 0b0101_0110];
        for from in 0..20 {
            for to in from..=32 {
                for before in 0..9 {
                    let mut made = Bits::default();
                    made.put_number(0b1_0101_0101 >> (9 - before), before);
                    made.put(&source, from, to);
                    made.put(&source, 3, 9);
                    let count = before + to - from + 6;
                    assert_eq!(made.bytes.len(), count.div_ceil(8));
                    assert_eq!(bits(&made.bytes, before, to - from), bits(&source, from, to - from), "{from}..{to} behind {before}");
                    assert_eq!(bits(&made.bytes, count - 6, 6), 0b10_0100);
                }
            }
        }
    }

    #[test]
    fn it_is_what_the_library_makes() {
        for (count, level) in [(0, 9), (1, 9), (99_980, 1), (99_981, 1), (99_982, 1), (450_000, 1), (450_000, 2), (2_000_000, 9)] {
            let data = data(count);
            let ours = packed(&data, level);
            assert!(ours == by_the_library(&data, level), "{count} bytes with -{level}");
            let (out, result) = unpacked(&ours);
            assert!(out == data && result == Ok(Some(false)), "{count} bytes with -{level} come back");
        }
        for runs in [vec![b'a'; 3_000_000], b"aaaab".repeat(60_000), b"aaaaabbbb".repeat(40_000)] {
            assert!(packed(&runs, 1) == by_the_library(&runs, 1));
        }
    }

    #[test]
    fn streams_may_follow_each_other() {
        let (first, second) = (data(250_000), data(10));
        let mut both = packed(&first, 1);
        both.extend(packed(&second, 9));
        assert!(unpacked(&both) == ([first, second].concat(), Ok(Some(false))));
        both.extend(b"BZ");
        assert_eq!(unpacked(&both).1, Err(CUT.to_owned()));
        both.extend(b"?");
        assert_eq!(unpacked(&both).1, Ok(Some(true)));
        assert_eq!(unpacked(b"").1, Err(CUT.to_owned()));
        assert_eq!(unpacked(b"hello"), (Vec::new(), Ok(None)));
    }

    #[test]
    fn what_is_wrong_with_a_stream_is_told() {
        let data = data(3_000_000);
        let whole = packed(&data, 1);
        let (out, result) = unpacked(&whole[..whole.len() / 2]);
        assert_eq!(result, Err(CUT.to_owned()));
        assert!(!out.is_empty() && data.starts_with(&out), "{} bytes", out.len());
        for at in [whole.len() / 2, whole.len() - 3] {
            let mut bad = whole.clone();
            bad[at] ^= 0x10;
            let (out, result) = unpacked(&bad);
            assert_eq!(result, Err(BROKEN.to_owned()));
            assert_eq!(out.len() % super::WRITTEN, 0);
            assert!(!out.is_empty() && data.starts_with(&out[..out.len() / 2]));
        }
    }
}
