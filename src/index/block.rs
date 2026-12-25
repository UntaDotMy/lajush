//! The memory that texts are kept in: a thread reads one behind the other into a large block of its own, as the system takes longer to give memory for each than to read it. While nobody looks at a text, the system may have its memory, and then it is read from the disk again when it is needed.

use std::ops::{Deref, Range};
use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicI32};
use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::Duration;

use super::locked;
use super::memory::Memory;

/// So large is a block. A text that would take up much of one has its own.
const BLOCK: usize = 1 << 20;
const MUCH: usize = BLOCK / 8;
/// So much of a block is offered to the system at once.
const PART: usize = 1 << 16;

/// What [`Part::users`] says of a part that nobody can look at: the system may have it, it is on its way there or back, or it has been used for something else.
const OFFERED: i32 = -1;
const MOVING: i32 = -2;
const GONE: i32 = -3;

/// All blocks that may be there.
static BLOCKS: Mutex<Vec<Weak<Block>>> = Mutex::new(Vec::new());
/// Whether somebody has looked at a part since [`cool`] was called last.
static IS_WARM: AtomicBool = AtomicBool::new(false);

/// A part of a block.
struct Part {
    /// So many look at it, or fill it.
    users: AtomicI32,
    /// Whether somebody has since it was last seen to.
    is_warm: AtomicBool,
}

impl Part {
    /// Keeps the part where it is until [`Part::leave`]. @param take_back: takes it back from the system, and says whether it holds what it did. @returns false if it does not.
    fn enter(&self, take_back: impl Fn() -> bool) -> bool {
        /// How often to look before the thread sleeps.
        const TURNS: usize = 100;
        for turn in 0.. {
            match self.users.load(SeqCst) {
                GONE => return false,
                MOVING if turn < TURNS => std::hint::spin_loop(),
                MOVING => thread::sleep(Duration::from_micros(50)),
                OFFERED => {
                    if self.users.compare_exchange(OFFERED, MOVING, SeqCst, SeqCst).is_ok() {
                        let is_whole = take_back();
                        self.users.store(if is_whole { 1 } else { GONE }, SeqCst);
                        return is_whole;
                    }
                }
                users => {
                    if self.users.compare_exchange(users, users + 1, SeqCst, SeqCst).is_ok() {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn leave(&self) {
        for is_warm in [&self.is_warm, &IS_WARM] {
            if !is_warm.load(SeqCst) {
                is_warm.store(true, SeqCst);
            }
        }
        self.users.fetch_sub(1, SeqCst);
    }
}

/// Room for texts. A part of it is written once, by the thread that fills it, before any other knows of that part.
struct Block {
    memory: Memory,
    size: usize,
    parts: Box<[Part]>,
}

impl Block {
    /// One that a [`Filling`] is to fill. @param size: how large.
    fn new(size: usize) -> Arc<Self> {
        let part = || Part { users: AtomicI32::new(1), is_warm: AtomicBool::new(false) };
        let parts = std::iter::repeat_with(part).take(size.div_ceil(PART)).collect();
        let new = Arc::new(Self { memory: Memory::new(size), size, parts });
        if size > 0 {
            locked(&BLOCKS).push(Arc::downgrade(&new));
        }
        new
    }

    /// Has some parts left. @param parts: which.
    fn leave(&self, parts: Range<usize>) {
        self.parts.get(parts).into_iter().flatten().for_each(Part::leave);
    }

    /// Offers the parts to the system that nobody has looked at since this was called last. @returns whether somebody has at others.
    fn cool(&self) -> bool {
        let mut is_warm = false;
        for (at, part) in self.parts.iter().enumerate() {
            if part.is_warm.swap(false, SeqCst) {
                is_warm = true;
            } else if part.users.compare_exchange(0, MOVING, SeqCst, SeqCst).is_ok() {
                let is_offered = self.memory.offer(at * PART, PART);
                part.users.store(if is_offered { OFFERED } else { 0 }, SeqCst);
            }
        }
        is_warm
    }
}

/// Offers all memory to the system at which nobody has looked since this was called last. @returns whether somebody has at some.
pub(super) fn cool() -> bool {
    IS_WARM.store(false, SeqCst);
    let blocks: Vec<_> = {
        let mut all = locked(&BLOCKS);
        all.retain(|block| block.strong_count() > 0);
        all.iter().filter_map(Weak::upgrade).collect()
    };
    blocks.iter().fold(false, |is_warm, block| block.cool() | is_warm)
}

/// Whether [`cool`] would find something that somebody has looked at.
pub(super) fn is_warm() -> bool {
    IS_WARM.load(SeqCst)
}

/// What a file holds, as a part of a block.
#[derive(Clone)]
pub(super) struct Bytes {
    block: Arc<Block>,
    from: usize,
    len: usize,
}

impl Bytes {
    /// The block that these are a part of, by its place, and how large it is.
    pub(super) fn block(&self) -> (usize, usize) {
        (Arc::as_ptr(&self.block).addr(), self.block.size)
    }

    pub(super) const fn len(&self) -> usize {
        self.len
    }

    /// The parts of the block that these are in.
    const fn parts(&self) -> Range<usize> {
        if self.len == 0 { 0..0 } else { self.from / PART..(self.from + self.len).div_ceil(PART) }
    }

    /// The bytes themselves, which stay as long as somebody looks at them. @returns nothing if the system has used the memory for something else.
    pub(super) fn look(&self) -> Option<Look<'_>> {
        let block = &*self.block;
        for at in self.parts() {
            if !block.parts[at].enter(|| block.memory.take_back(at * PART, PART)) {
                block.leave(self.parts().start..at);
                return None;
            }
        }
        Some(Look(self))
    }

    /// Has the memory be as if the system had used it.
    #[cfg(test)]
    pub(super) fn lose(&self) {
        for part in &self.block.parts[self.parts()] {
            part.users.store(GONE, SeqCst);
        }
    }
}

impl From<&[u8]> for Bytes {
    /// @param text: is copied to a block of its own.
    fn from(text: &[u8]) -> Self {
        Filling::of(text.len()).copy(text)
    }
}

/// The bytes of a text for as long as somebody looks at them.
pub(crate) struct Look<'a>(&'a Bytes);

impl Deref for Look<'_> {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        let Bytes { block, from, len } = self.0;
        // SAFETY: this part was written before the bytes were made, nobody writes to it again, and it stays while it is in use.
        unsafe { std::slice::from_raw_parts(block.memory.start().add(*from), *len) }
    }
}

impl Drop for Look<'_> {
    fn drop(&mut self) {
        self.0.block.leave(self.0.parts());
    }
}

/// The block that a thread fills. All of it that is to be filled stays where it is.
pub(super) struct Filling {
    block: Arc<Block>,
    used: usize,
    /// So much is still to come, if that is known.
    rest: usize,
}

impl Default for Filling {
    fn default() -> Self {
        Self::of(usize::MAX)
    }
}

impl Drop for Filling {
    fn drop(&mut self) {
        self.block.leave(self.used / PART..self.block.parts.len());
    }
}

impl Filling {
    /// One whose blocks are no larger than they need be. @param rest: how much is put there in all.
    pub(super) fn of(rest: usize) -> Self {
        Self { block: Block::new(0), used: 0, rest }
    }

    /// Room for the next text. @param most: so large. @returns where it starts.
    pub(super) fn room(&mut self, most: usize) -> *mut u8 {
        if self.block.size - self.used < most {
            let size = if most > MUCH { most } else { BLOCK.min(self.rest).max(most) };
            *self = Self { block: Block::new(size), used: 0, rest: self.rest };
        }
        // SAFETY: that is still in the block. No part that was given away is behind it, so nobody reads there.
        unsafe { self.block.memory.start().add(self.used) }
    }

    /// Gives away the text that was put where [`Self::room`] said. # Safety: so much was asked for there, and is written.
    /// @param len: how long it is.
    pub(super) unsafe fn take(&mut self, len: usize) -> Bytes {
        let from = self.used;
        self.used += len;
        self.rest -= len;
        self.block.leave(from / PART..self.used / PART);
        Bytes { block: Arc::clone(&self.block), from, len }
    }

    /// Puts a text there that is somewhere else. @param text: the text.
    pub(super) fn copy(&mut self, text: &[u8]) -> Bytes {
        // SAFETY: the room is that large, another than the text, and all of it is written before it is given away.
        unsafe {
            self.room(text.len()).copy_from_nonoverlapping(text.as_ptr(), text.len());
            self.take(text.len())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_lie_one_behind_the_other() {
        let mut filling = Filling::default();
        // @param byte: what the text is made of. @param len: how long it is.
        let mut text = |byte: u8, len: usize| {
            let to = filling.room(len + 1);
            // SAFETY: there is so much room.
            unsafe {
                to.write_bytes(byte, len);
                filling.take(len)
            }
        };
        let texts: Vec<_> =
            (0..=u8::MAX).map(|byte| (byte, usize::from(byte) * 100)).map(|(byte, len)| (byte, len, text(byte, len))).collect();
        let large = text(b'x', BLOCK + 1);
        for (byte, len, text) in &texts {
            assert!(text.len() == *len && text.look().unwrap().iter().all(|other| other == byte), "{byte}");
        }
        let blocks: std::collections::HashSet<_> = texts.iter().map(|(.., text)| text.block()).collect();
        assert_eq!(blocks.iter().map(|(_, size)| *size).collect::<Vec<_>>(), [BLOCK; 4]);
        assert_eq!((large.len(), large.block().1), (BLOCK + 1, BLOCK + 2));
        assert_eq!(*Bytes::from(&b"text"[..]).look().unwrap(), *b"text");
        assert!(Bytes::from(&b""[..]).look().unwrap().is_empty());
    }

    /// What the parts of a block say. @param text: a text in it.
    fn users(text: &Bytes) -> Vec<i32> {
        text.block.parts.iter().map(|part| part.users.load(SeqCst)).collect()
    }

    #[test]
    fn memory_is_offered_once_nobody_looks_at_it() {
        let mut filling = Filling::of(3 * PART);
        let (first, second) = (filling.copy(&[1; PART / 2]), filling.copy(&[2; PART]));
        assert_eq!(users(&first), [0, 1, 1], "what is still to be filled stays");
        assert!(first.block.cool(), "it was just filled");
        assert!(!first.block.cool());
        assert_eq!(users(&first), [OFFERED, 1, 1]);
        drop(filling);

        let look = second.look().unwrap();
        assert_eq!(users(&first), [1, 1, 0]);
        assert!((0..3).any(|_| !first.block.cool()));
        assert_eq!((users(&first), &*look), (vec![1, 1, OFFERED], &[2; PART][..]), "somebody looks at the others");
        drop(look);
        assert!(is_warm());
        assert!(first.block.cool() && !first.block.cool());
        assert_eq!(users(&first), [OFFERED; 3]);
        let look = first.look().unwrap();
        assert_eq!((users(&first), &*look), (vec![1, OFFERED, OFFERED], &[1; PART / 2][..]));
        drop(look);

        second.block.parts[1].users.store(GONE, SeqCst);
        assert!(second.look().is_none());
        assert_eq!(users(&first), [0, GONE, OFFERED], "what was entered is left again");
        assert!(first.look().is_some());
    }

    #[test]
    fn many_can_look_while_memory_is_offered() {
        let text = Bytes::from(&[7; 2 * PART][..]);
        thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| (0..2000).for_each(|_| assert!(text.look().unwrap().iter().all(|byte| *byte == 7))));
            }
            for _ in 0..2000 {
                text.block.cool();
            }
        });
        while text.block.cool() {}
        assert_eq!(users(&text), [OFFERED; 2]);
    }
}
