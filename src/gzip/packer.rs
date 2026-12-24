//! gzip's format, written by several threads: the data is cut into blocks that are packed at the same time, each knowing what comes before it, so that
//! the result is one ordinary member, hardly larger than one thread would make it.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};

use flate2::{Compress, Compression, Crc, FlushCompress};

/// How much is packed at a time, and how far back deflate looks.
const BLOCK: usize = 128 * 1024;
const WINDOW: usize = 32 * 1024;
/// The most threads that pack one file.
const THREADS: usize = 8;

/// A block to pack.
struct Block {
    /// The end of what came before, and the block itself.
    bytes: Vec<u8>,
    /// Where the block itself starts.
    from: usize,
    is_last: bool,
}

/// A packed block, with its checksum and the memory it was in, to be used again.
struct Packed {
    bytes: Vec<u8>,
    crc: Crc,
    room: Vec<u8>,
}

/// The state of one thread that packs, made for its first block: it is a quarter of a megabyte.
struct Press {
    level: u32,
    state: Option<Compress>,
}

impl Press {
    /// Packs a block. @param block: the block.
    fn pack(&mut self, block: Block) -> io::Result<Packed> {
        let Block { bytes: room, from, is_last } = block;
        let (before, data) = room.split_at(from);
        let state = self.state.get_or_insert_with(|| Compress::new(Compression::new(self.level), false));
        state.reset();
        if !before.is_empty() {
            state.set_dictionary(before)?;
        }
        let mut bytes = Vec::with_capacity(data.len() / 2 + 64);
        let how = if is_last { FlushCompress::Finish } else { FlushCompress::Sync };
        let mut taken = 0;
        loop {
            state.compress_vec(&data[taken..], &mut bytes, how)?;
            taken = usize::try_from(state.total_in()).unwrap_or(data.len());
            if bytes.len() < bytes.capacity() {
                break;
            }
            bytes.reserve(bytes.len());
        }
        let mut crc = Crc::new();
        crc.update(data);
        Ok(Packed { bytes, crc, room })
    }
}

/// A block for a thread, and where that says what became of it.
type Job = (Block, SyncSender<io::Result<Packed>>);

/// The threads that pack one file.
struct Crew {
    jobs: SyncSender<Job>,
    /// The blocks they have, in order.
    under_way: VecDeque<Receiver<io::Result<Packed>>>,
    most: usize,
}

impl Crew {
    /// Starts the threads, if the machine can do more than one thing at a time. @param level: how hard they try.
    fn new(level: u32) -> Option<Self> {
        let threads = std::thread::available_parallelism().map_or(1, usize::from).min(THREADS);
        if threads < 2 {
            return None;
        }
        let (jobs, queue) = sync_channel::<Job>(threads * 2);
        let queue = Arc::new(Mutex::new(queue));
        for _ in 0..threads {
            let queue = Arc::clone(&queue);
            let work = move || {
                let mut press = Press { level, state: None };
                loop {
                    let job = queue.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    let Ok((block, answer)) = job else { break };
                    let _gone = answer.send(press.pack(block));
                }
            };
            std::thread::Builder::new().name("lajush-gzip".into()).spawn(work).ok()?;
        }
        Some(Self { jobs, under_way: VecDeque::new(), most: threads * 2 })
    }
}

/// Packs what is written to it, once it is [finished](Self::finish).
pub(crate) struct Packer<W> {
    to: W,
    press: Press,
    crc: Crc,
    /// The end of the last block, and what has come of the next.
    bytes: Vec<u8>,
    /// Where the next block starts in it.
    from: usize,
    crew: Option<Crew>,
    has_crew: bool,
    /// Memory of a block that is done.
    room: Vec<u8>,
}

/// How hard to try for each of gzip's levels: never larger than what GNU gzip makes of it, and faster.
const LEVELS: [u32; 10] = [0, 2, 2, 3, 4, 6, 7, 8, 8, 8];

impl<W: Write> Packer<W> {
    /// Writes the header. @param to: where to. @param level: from 1 to 9. @param name: the name and time of the file, if they are to be in it.
    pub(crate) fn new(mut to: W, level: u32, name: Option<(&str, u32)>) -> io::Result<Self> {
        let (name, time) = name.unwrap_or_default();
        let name = brush_core::rawbytes::encode(name);
        let name: &[u8] = name.split(|&b| b == 0).next().unwrap_or_default();
        let effort = match level {
            1 => 4,
            9 => 2,
            _ => 0,
        };
        let mut header = vec![0x1f, 0x8b, 8, u8::from(!name.is_empty()) << 3];
        header.extend(time.to_le_bytes());
        header.extend([effort, 3]);
        if !name.is_empty() {
            header.extend(name);
            header.push(0);
        }
        to.write_all(&header)?;
        let press = Press { level: LEVELS[level.min(9) as usize], state: None };
        Ok(Self { to, press, crc: Crc::new(), bytes: Vec::new(), from: 0, crew: None, has_crew: false, room: Vec::new() })
    }

    /// Writes what the threads have done of the blocks they were given first. @param most: how many they may still have after that.
    fn collect(&mut self, most: usize) -> io::Result<()> {
        while let Some(crew) = &mut self.crew
            && crew.under_way.len() > most
            && let Some(answer) = crew.under_way.pop_front()
        {
            let packed = answer.recv().map_err(io::Error::other)??;
            self.put(packed)?;
        }
        Ok(())
    }

    /// Writes a packed block. @param packed: the block.
    fn put(&mut self, packed: Packed) -> io::Result<()> {
        self.to.write_all(&packed.bytes)?;
        self.crc.combine(&packed.crc);
        self.room = packed.room;
        Ok(())
    }

    /// Has the block packed that has come, and starts the next one. @param is_last: whether nothing comes after it.
    fn pass_on(&mut self, is_last: bool) -> io::Result<()> {
        if !is_last && !self.has_crew {
            self.has_crew = true;
            self.crew = Crew::new(self.press.level);
        }
        let mut next = std::mem::take(&mut self.room);
        next.clear();
        if !is_last {
            next.reserve_exact(WINDOW + BLOCK);
            next.extend_from_slice(&self.bytes[self.bytes.len().saturating_sub(WINDOW)..]);
        }
        let from = std::mem::replace(&mut self.from, next.len());
        let block = Block { bytes: std::mem::replace(&mut self.bytes, next), from, is_last };
        let Some(crew) = &mut self.crew else {
            let packed = self.press.pack(block)?;
            return self.put(packed);
        };
        let (answer, answered) = sync_channel(1);
        crew.jobs.send((block, answer)).map_err(io::Error::other)?;
        crew.under_way.push_back(answered);
        let most = if is_last { 0 } else { crew.most - 1 };
        self.collect(most)
    }

    /// Packs what is left, and writes the end.
    pub(crate) fn finish(mut self) -> io::Result<W> {
        self.pass_on(true)?;
        self.to.write_all(&self.crc.sum().to_le_bytes())?;
        self.to.write_all(&self.crc.amount().to_le_bytes())?;
        Ok(self.to)
    }
}

impl<W: Write> Write for Packer<W> {
    /// Takes bytes. @param data: the bytes.
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.bytes.len() - self.from == BLOCK {
            self.pass_on(false)?;
        }
        let taken = data.len().min(BLOCK - (self.bytes.len() - self.from));
        self.bytes.extend_from_slice(&data[..taken]);
        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::{BLOCK, Packer, WINDOW};

    /// What is packed, and unpacked again. @param data: the bytes. @param level: how hard to try. @param piece: how much is written at a time.
    fn there_and_back(data: &[u8], level: u32, piece: usize) -> usize {
        let mut packer = Packer::new(Vec::new(), level, None).unwrap();
        for piece in data.chunks(piece) {
            packer.write_all(piece).unwrap();
        }
        let packed = packer.finish().unwrap();
        let mut back = Vec::new();
        flate2::read::GzDecoder::new(packed.as_slice()).read_to_end(&mut back).unwrap();
        assert!(back == data, "{} bytes at level {level}, {piece} at a time", data.len());
        packed.len()
    }

    #[test]
    fn whatever_is_packed_comes_back() {
        let words: Vec<u8> = (0_u32..200_000).flat_map(|i| format!("{} ", i.wrapping_mul(2_654_435_761) >> 12).into_bytes()).collect();
        for size in [0, 1, WINDOW, BLOCK - 1, BLOCK, BLOCK + 1, 2 * BLOCK, 5 * BLOCK + 7, words.len()] {
            for level in [1, 6, 9] {
                there_and_back(&words[..size], level, 7_777);
            }
        }
        there_and_back(&words, 6, usize::MAX);
    }

    #[test]
    fn a_block_knows_what_came_before_it() {
        let mut noise: Vec<u8> =
            (0_u64..(WINDOW / 8) as u64).flat_map(|i| (i + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(17).to_le_bytes()).collect();
        noise.truncate(WINDOW - 300);
        let repeated = noise.repeat(3 * BLOCK / noise.len());
        assert!(there_and_back(&repeated, 6, 60_000) < noise.len() * 5 / 4);
    }
}
