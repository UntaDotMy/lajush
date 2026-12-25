//! Packs a text as `xz` does, with the very same bytes, and looks for what repeats in it with several threads at a time.

mod coder;
mod finder;
mod optimum;
mod quick;

use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::time::Duration;

use coder::Coder;
use finder::{Places, SLACK, Search};

/// The most bytes in one chunk of packed data.
const CHUNK: usize = 1 << 16;

/// What an xz file begins with; its contents are checked with a CRC64.
const MAGIC: [u8; 8] = [0xFD, b'7', b'z', b'X', b'Z', 0, 0, 4];

/// How hard to look for what repeats.
#[derive(Clone, Copy)]
struct Level {
    /// How much of the text is remembered.
    window: u32,
    /// How many bytes must be the same to be found.
    bytes: usize,
    is_tree: bool,
    /// A match so long is taken at once.
    nice: usize,
    /// How many places are looked at for each.
    depth: u32,
    is_fast: bool,
}

impl Level {
    /// One of xz's levels. @param number: from 0 to 9. @param is_extreme: whether it takes more time (`-e`).
    const fn new(number: u32, is_extreme: bool) -> Self {
        let bits = match number {
            0 => 18,
            1 => 20,
            2 => 21,
            3 | 4 => 22,
            5 | 6 => 23,
            _ => 17 + number,
        };
        let window = 1 << bits;
        if number > 3 || is_extreme {
            let (nice, depth) = match (is_extreme, number) {
                (true, 3 | 5) => (192, 16 + 96),
                (true, _) => (273, 512),
                (false, 4) => (16, 16 + 8),
                (false, 5) => (32, 16 + 16),
                (false, _) => (64, 16 + 32),
            };
            return Self { window, bytes: 4, is_tree: true, nice, depth, is_fast: false };
        }
        let (bytes, nice, depth) = match number {
            0 => (3, 128, 4),
            1 => (4, 128, 8),
            2 => (4, 273, 24),
            _ => (4, 273, 48),
        };
        Self { window, bytes, is_tree: false, nice, depth, is_fast: true }
    }

    /// How much one of several blocks holds.
    const fn block(self) -> u64 {
        if self.window < 1 << 19 { 1 << 20 } else { 3 * self.window as u64 }
    }

    /// How many threads are to help the one that writes a block: at the quick levels these do nearly all there is to do, at the others all but half. @param threads: how many there may be.
    fn helpers(self, threads: usize) -> usize {
        match (threads, self.is_fast) {
            (0 | 1, _) => 0,
            (_, true) => threads,
            (_, false) => (threads - 1).min(FINDERS),
        }
    }
}

/// The CRC64 of a text, eight bytes at a time. @param text: it.
fn crc64(text: &[u8]) -> u64 {
    static TABLES: [[u64; 256]; 8] = {
        let mut tables = [[0; 256]; 8];
        let mut byte = 0;
        while byte < 256 {
            let (mut crc, mut turn) = (byte as u64, 0);
            while turn < 8 {
                crc = if crc & 1 == 1 { crc >> 1 ^ 0xC96C_5795_D787_0F42 } else { crc >> 1 };
                turn += 1;
            }
            tables[0][byte] = crc;
            byte += 1;
        }
        let mut table = 1;
        while table < 8 {
            let mut byte = 0;
            while byte < 256 {
                let before: u64 = tables[table - 1][byte];
                tables[table][byte] = before >> 8 ^ tables[0][(before & 0xFF) as usize];
                byte += 1;
            }
            table += 1;
        }
        tables
    };
    let (eights, rest) = text.as_chunks::<8>();
    let mut crc = !0;
    for eight in eights {
        let mixed = (crc ^ u64::from_le_bytes(*eight)).to_le_bytes();
        crc = mixed.iter().zip(TABLES.iter().rev()).fold(0, |sum, (byte, table)| sum ^ table[usize::from(*byte)]);
    }
    for byte in rest {
        crc = crc >> 8 ^ TABLES[0][usize::from(crc as u8 ^ byte)];
    }
    !crc
}

/// Writes a number with seven bits in a byte. @param to: where to. @param number: it.
fn number(to: &mut Vec<u8>, mut number: u64) {
    while number >= 0x80 {
        to.push(number as u8 | 0x80);
        number >>= 7;
    }
    to.push(number as u8);
}

/// Ends a part of the file: zeros up to a multiple of four, and the CRC32 of it all. @param part: it.
fn end_part(part: &mut Vec<u8>) {
    part.resize(part.len().next_multiple_of(4), 0);
    let crc = crc32fast::hash(part);
    part.extend_from_slice(&crc.to_le_bytes());
}

/// Says whether to go on.
type GoesOn<'a> = &'a dyn Fn() -> io::Result<()>;

/// Packs a text into the chunks of LZMA2. The first chunk has a new window and names the settings; one after a chunk that was not packed starts anew. The settings are three bits of the byte before, none of the place, and two of the place for all else. @param text: it, with [`SLACK`] bytes behind it. @param level: how hard to try. @param threads: how many look for matches besides the one that writes. @param goes_on: is asked before each chunk. @param to: where to. @returns how many bytes that made.
fn chunks(text: &[u8], level: Level, threads: usize, goes_on: GoesOn, to: &mut impl Write) -> io::Result<u64> {
    let len = text.len() - SLACK;
    let links = finder::room(level, len, threads);
    let crew = (level.is_fast && threads != 0).then(|| quick::Crew::new(Search::new(text, level, &links), level, threads));
    std::thread::scope(|scope| {
        let mut coder = match &crew {
            Some(crew) => Coder::new(Places::elsewhere(crew.search), level, Some(crew.start(threads, scope))),
            None => Coder::new(Places::new(text, level, &links, threads, scope), level, None),
        };
        let mut packed = 0;
        let (mut is_first, mut is_unnamed, mut is_anew) = (true, true, false);
        while coder.at() < len {
            goes_on()?;
            if is_anew {
                coder.forget();
            }
            let from = coder.at();
            coder.chunk();
            let is_smaller = coder.made().len() < coder.at() - from;
            if !is_smaller {
                coder.drop_ahead();
            }
            let taken = coder.at() - from;
            let [.., top, high, low] = (taken - 1).to_be_bytes();
            let (mut head, data) = if is_smaller {
                let kind = match (is_unnamed, is_first, is_anew) {
                    (true, true, _) => 0xE0,
                    (true, false, _) => 0xC0,
                    (false, _, true) => 0xA0,
                    (false, _, false) => 0x80,
                };
                let [.., packed_high, packed_low] = (coder.made().len() - 1).to_be_bytes();
                (vec![kind | top, high, low, packed_high, packed_low], coder.made())
            } else {
                (vec![if is_first { 1 } else { 2 }, high, low], &text[from..from + taken])
            };
            if is_smaller && is_unnamed {
                head.push(0x5D);
            }
            (is_first, is_unnamed, is_anew) = (false, is_unnamed && !is_smaller, !is_smaller);
            to.write_all(&head)?;
            to.write_all(data)?;
            packed += (head.len() + data.len()) as u64;
        }
        to.write_all(&[0])?;
        Ok(packed + 1)
    })
}

/// The start of a block. It names one filter, LZMA2, with one byte that says how much is remembered. @param window: how much of the text is remembered; at least 4096. @param sizes: how many bytes come and what they unpack to, if that is told. @param room: how long it is.
fn block_head(window: u32, sizes: Option<(u64, u64)>, room: usize) -> Vec<u8> {
    let mut head = vec![(room / 4 - 1) as u8, if sizes.is_some() { 0xC0 } else { 0 }];
    if let Some((packed, plain)) = sizes {
        number(&mut head, packed);
        number(&mut head, plain);
    }
    head.extend([0x21, 1, 2 * window.ilog2() as u8 - 24]);
    head.resize(room - 4, 0);
    end_part(&mut head);
    head
}

/// How long the start of a block is that tells its sizes. @param packed: how much it can come to. @param plain: how much it holds.
fn head_room(packed: u64, plain: u64) -> usize {
    // @param number: it. @returns in how many bytes it is written.
    let bytes = |number: u64| (number.max(1).ilog2() / 7 + 1) as usize;
    (9 + bytes(packed) + bytes(plain)).next_multiple_of(4)
}

/// A packed block: its bytes, how many of these count, and how many it unpacks to.
struct Packed {
    bytes: Vec<u8>,
    counted: u64,
    plain: u64,
}

/// Packs one of several blocks, as `xz` does with several threads. Where nothing got smaller, the chunks are as long as can be, and there is nothing to remember. @param text: what it holds. @param level: how hard to try. @param threads: as in [`chunks`]. @param goes_on: as there. @param full: how much a full block holds.
fn block(text: &mut Vec<u8>, level: Level, threads: usize, goes_on: GoesOn, full: usize) -> io::Result<Packed> {
    // @param len: how much a text holds. @returns what it comes to if no chunk gets smaller.
    let at_most = |len: usize| (len + 3 * len.div_ceil(CHUNK) + 1) as u64;
    let len = text.len();
    let plain = len as u64;
    let mut room = head_room(at_most(full), full as u64);
    let mut bytes = vec![0; room];
    text.resize(len + SLACK, 0);
    let mut packed = chunks(text, level, threads, goes_on, &mut bytes)?;
    text.truncate(len);
    let mut window = level.window;
    if room as u64 + packed.next_multiple_of(4) + 8 > at_most(full).next_multiple_of(4) + 96 {
        packed = at_most(len);
        window = 1 << 12;
        room = head_room(packed, plain);
        bytes.truncate(room);
        for (number, chunk) in text.chunks(CHUNK).enumerate() {
            let [.., high, low] = (chunk.len() - 1).to_be_bytes();
            bytes.extend([if number == 0 { 1 } else { 2 }, high, low]);
            bytes.extend_from_slice(chunk);
        }
        bytes.push(0);
    }
    bytes[..room].copy_from_slice(&block_head(window, Some((packed, plain)), room));
    bytes.resize(bytes.len().next_multiple_of(4), 0);
    bytes.extend_from_slice(&crc64(text).to_le_bytes());
    Ok(Packed { bytes, counted: room as u64 + packed + 8, plain })
}

/// The threads that a machine has room for. Each needs room for the block and what comes of it, and for the lists and links of what is remembered. @param level: how hard they try.
fn threads(level: Level) -> usize {
    let need = 18 * u64::from(level.window) + (16 << 20);
    let most = usize::try_from(crate::gzip::memory() / 4 / need).unwrap_or(usize::MAX);
    std::thread::available_parallelism().map_or(1, usize::from).min(most).max(1)
}

/// The most threads that look for matches in one block: one more would wait for the one that writes.
const FINDERS: usize = 3;

/// A text shorter than this is packed before a thread would have started.
const SHORT: usize = 1 << 14;

/// A text that would be no more blocks than this is one at the quick levels, for several threads can work on one there.
const FEW: usize = 4;

/// Tells the threads that nobody waits for them any more, once it is gone.
#[derive(Default)]
struct Over(Arc<AtomicBool>);

impl Drop for Over {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// How much one of several blocks holds. @param level: from 0 to 9.
pub(crate) const fn block_len(level: u32) -> u64 {
    Level::new(level, false).block()
}

/// Into how many blocks a text goes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Blocks {
    /// One, or several if the text is longer than one holds.
    AsNeeded,
    /// One, however long the text is: `-T1`.
    One,
    /// As many as it fills, each of which tells its sizes: `-T0`.
    Sized,
}

/// Packs what is written to it, once it is [finished](Self::finish): into one block, byte for byte as `xz` does, or, if it is long, into several at a time, as `xz -T` does.
pub(crate) struct Packer<W: Write> {
    to: W,
    level: Level,
    /// What has come of the next block.
    text: Vec<u8>,
    /// How much a block holds.
    full: usize,
    /// Whether even an only block tells its sizes.
    is_sized: bool,
    /// Up to what length a text is one block, however much a block holds otherwise.
    whole: usize,
    /// How many threads there may be.
    threads: usize,
    /// How many blocks there will be, as far as is known.
    expected: usize,
    under_way: VecDeque<Receiver<io::Result<Packed>>>,
    is_over: Over,
    /// For each block so far, how many bytes it is, and what it unpacks to.
    blocks: Vec<(u64, u64)>,
}

impl<W: Write> Packer<W> {
    /// @param to: where to. @param level: from 0 to 9, and whether to try harder still. @param blocks: how many there are to be. @param len: how much there will be, as far as is known.
    pub(crate) fn new(to: W, level: (u32, bool), blocks: Blocks, len: Option<u64>) -> Self {
        let level = Level::new(level.0, level.1);
        let full = if blocks == Blocks::One { usize::MAX - SLACK } else { level.block() as usize };
        let threads = threads(level);
        let expected = len.map_or(threads, |len| usize::try_from(len.div_ceil(full as u64)).unwrap_or(usize::MAX));
        Self {
            to,
            level,
            text: Vec::new(),
            full,
            is_sized: blocks == Blocks::Sized,
            whole: if blocks == Blocks::AsNeeded && level.is_fast && threads > 1 { FEW * full } else { full },
            threads,
            expected: expected.max(1),
            under_way: VecDeque::new(),
            is_over: Over::default(),
            blocks: Vec::new(),
        }
    }

    /// Has the block packed that has come.
    fn pass_on(&mut self) -> io::Result<()> {
        let mut text = std::mem::take(&mut self.text);
        let (level, full, is_over) = (self.level, self.full, Arc::clone(&self.is_over.0));
        let finders = level.helpers(self.threads / self.expected);
        // @returns an error once nobody waits.
        let goes_on = move || if is_over.load(Ordering::Relaxed) { Err(io::ErrorKind::Interrupted.into()) } else { Ok(()) };
        self.collect(self.threads - 1)?;
        let (done, packed) = sync_channel(1);
        let work = move || {
            let _nobody_waits = done.send(block(&mut text, level, finders, &goes_on, full));
        };
        std::thread::Builder::new().name("lajush-pack".into()).spawn(work)?;
        self.under_way.push_back(packed);
        Ok(())
    }

    /// Writes the blocks that are packed. @param most: how many may still be under way after that.
    fn collect(&mut self, most: usize) -> io::Result<()> {
        while self.under_way.len() > most
            && let Some(first) = self.under_way.front()
        {
            crate::stop::check();
            let packed = match first.recv_timeout(Duration::from_millis(50)) {
                Ok(packed) => packed?,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err(io::Error::other("a thread ended")),
            };
            self.under_way.pop_front();
            if self.blocks.is_empty() {
                self.begin()?;
            }
            self.to.write_all(&packed.bytes)?;
            self.blocks.push((packed.counted, packed.plain));
        }
        Ok(())
    }

    /// Writes what the file begins with.
    fn begin(&mut self) -> io::Result<()> {
        self.to.write_all(&MAGIC)?;
        self.to.write_all(&crc32fast::hash(&MAGIC[6..]).to_le_bytes())
    }

    /// Packs what is left, and writes the end.
    pub(crate) fn finish(mut self) -> io::Result<W> {
        if !self.under_way.is_empty() || !self.blocks.is_empty() || self.is_sized && !self.text.is_empty() {
            if !self.text.is_empty() {
                self.pass_on()?;
            }
            self.collect(0)?;
        } else {
            self.begin()?;
            if !self.text.is_empty() {
                self.only_block()?;
            }
        }
        let mut index = vec![0];
        number(&mut index, self.blocks.len() as u64);
        for (counted, plain) in &self.blocks {
            number(&mut index, *counted);
            number(&mut index, *plain);
        }
        end_part(&mut index);
        self.to.write_all(&index)?;
        let mut end = (index.len() as u32 / 4 - 1).to_le_bytes().to_vec();
        end.extend_from_slice(&MAGIC[6..]);
        self.to.write_all(&crc32fast::hash(&end).to_le_bytes())?;
        self.to.write_all(&end)?;
        self.to.write_all(b"YZ")?;
        Ok(self.to)
    }

    /// Packs all there is into one block, whose sizes are not told, as nobody knows them when it begins.
    fn only_block(&mut self) -> io::Result<()> {
        /// How long the start of such a block is.
        const HEAD: usize = 12;
        let len = self.text.len();
        let finders = if len < SHORT { 0 } else { self.level.helpers(self.threads) };
        self.to.write_all(&block_head(self.level.window, None, HEAD))?;
        self.text.resize(len + SLACK, 0);
        // @returns an answer unless the command is to stop, which ends it here.
        let goes_on = || {
            crate::stop::check();
            Ok(())
        };
        let packed = chunks(&self.text, self.level, finders, &goes_on, &mut self.to)?;
        self.to.write_all(&[0; 3][..(packed.next_multiple_of(4) - packed) as usize])?;
        self.to.write_all(&crc64(&self.text[..len]).to_le_bytes())?;
        self.blocks.push((HEAD as u64 + packed + 8, len as u64));
        Ok(())
    }
}

impl<W: Write> Write for Packer<W> {
    /// Takes bytes. @param data: the bytes.
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.text.len() == self.whole {
            while self.text.len() > self.full {
                let rest = self.text.split_off(self.full);
                self.pass_on()?;
                self.text = rest;
            }
            self.pass_on()?;
            self.whole = self.full;
        }
        let taken = data.len().min(self.whole - self.text.len());
        self.text.extend_from_slice(&data[..taken]);
        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::{Blocks, FEW, Packer, block_len};

    /// Words that come again, and noise. @param len: how much of them.
    fn text(len: usize) -> Vec<u8> {
        let mut state = 1_u32;
        let mut text = Vec::with_capacity(len + 16);
        while text.len() < len {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            if text.len() % 90_000 < 60_000 {
                text.extend(format!("{} ", (state >> 20) % 700).bytes());
            } else {
                text.extend(state.rotate_left(9).to_le_bytes());
            }
        }
        text.truncate(len);
        text
    }

    /// Packs a text, and unpacks what came of it. @param text: it. @param level: how hard to try. @param blocks: how many blocks there are to be. @param threads: how many threads there may be. @returns the packed text.
    fn there_and_back(text: &[u8], level: (u32, bool), blocks: Blocks, threads: usize) -> Vec<u8> {
        let mut packer = Packer::new(Vec::new(), level, blocks, None);
        packer.threads = threads;
        packer.expected = 1;
        for piece in text.chunks(77_777) {
            packer.write_all(piece).unwrap();
        }
        let packed = packer.finish().unwrap();
        let mut back = Vec::new();
        lzma_rust2::XzReader::new(packed.as_slice(), true).read_to_end(&mut back).unwrap();
        assert!(back == text, "{} bytes at {level:?} with {threads} threads", text.len());
        packed
    }

    #[test]
    fn whatever_is_packed_comes_back() {
        for len in [0, 1, 5, 4_096, 65_536, 70_001] {
            let text = text(len);
            for level in 0..if len > 65_536 { 7 } else { 10 } {
                for blocks in [Blocks::One, Blocks::Sized] {
                    there_and_back(&text, (level, false), blocks, 2);
                    there_and_back(&text, (level, true), blocks, 1);
                }
            }
        }
    }

    #[test]
    fn threads_change_nothing() {
        let text = text(200_000);
        for level in [(0, false), (1, false), (3, false), (4, false), (6, false), (6, true)] {
            let alone = there_and_back(&text, level, Blocks::One, 1);
            for threads in 2..5 {
                assert!(there_and_back(&text, level, Blocks::One, threads) == alone, "{level:?} with {threads} threads");
            }
        }
    }

    #[test]
    fn a_long_text_goes_into_several_blocks() {
        assert_eq!(block_len(0), 1 << 20);
        let text = text((FEW << 20) + 100_000);
        let several = there_and_back(&text, (0, false), Blocks::AsNeeded, 3);
        assert!(several == there_and_back(&text, (0, false), Blocks::Sized, 1));
        let few = &text[..(1 << 20) + 100_000];
        let one = there_and_back(few, (0, false), Blocks::AsNeeded, 3);
        assert!(one == there_and_back(few, (0, false), Blocks::One, 1));
        assert!(one != there_and_back(few, (0, false), Blocks::Sized, 1));
    }

    #[test]
    fn an_empty_text_makes_an_empty_file() {
        assert_eq!(there_and_back(&[], (6, false), Blocks::AsNeeded, 4).len(), 32);
    }
}
