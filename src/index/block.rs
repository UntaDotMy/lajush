//! The memory that texts are kept in: a thread reads one behind the other into a large block of its own, as the system takes longer to give memory for each than to read it.

use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::ops::Deref;
use std::sync::Arc;

/// So large is a block. A text that would take up much of one has its own.
const BLOCK: usize = 1 << 20;
const MUCH: usize = BLOCK / 8;

/// Room for texts. A part of it is written once, by the thread that fills it, before any other knows of that part.
struct Block(Box<[UnsafeCell<MaybeUninit<u8>>]>);

// SAFETY: what is written is read only by those who were given the part after that.
unsafe impl Sync for Block {}

impl Block {
    /// @param size: how large.
    fn new(size: usize) -> Arc<Self> {
        let mut room = Vec::with_capacity(size);
        // SAFETY: a cell of what need not hold anything is any bytes, and there is room for so many.
        unsafe { room.set_len(size) };
        Arc::new(Self(room.into()))
    }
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
        (Arc::as_ptr(&self.block).addr(), self.block.0.len())
    }
}

impl Deref for Bytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        // SAFETY: this part was written before these bytes were made, and nobody writes to it again.
        unsafe { std::slice::from_raw_parts(self.block.0.as_ptr().add(self.from).cast(), self.len) }
    }
}

impl From<&[u8]> for Bytes {
    /// @param text: is copied to a block of its own.
    fn from(text: &[u8]) -> Self {
        let mut own = Filling { block: Block::new(text.len()), used: 0 };
        // SAFETY: the room is that large, and another than the text.
        unsafe { own.room(text.len()).copy_from_nonoverlapping(text.as_ptr(), text.len()) };
        // SAFETY: all of it was just written.
        unsafe { own.take(text.len()) }
    }
}

/// The block that a thread fills.
pub(super) struct Filling {
    block: Arc<Block>,
    used: usize,
}

impl Default for Filling {
    fn default() -> Self {
        Self { block: Block::new(0), used: 0 }
    }
}

impl Filling {
    /// Room for the next text. @param most: so large. @returns where it starts.
    pub(super) fn room(&mut self, most: usize) -> *mut u8 {
        if self.block.0.len() - self.used < most {
            *self = Self { block: Block::new(if most > MUCH { most } else { BLOCK }), used: 0 };
        }
        // SAFETY: that is still in the block. No part that was given away is behind it, so nobody reads there.
        unsafe { UnsafeCell::raw_get(self.block.0.as_ptr().add(self.used)).cast() }
    }

    /// Gives away the text that was put where [`Self::room`] said. # Safety: so much was asked for there, and is written.
    /// @param len: how long it is.
    pub(super) unsafe fn take(&mut self, len: usize) -> Bytes {
        let from = self.used;
        self.used += len;
        Bytes { block: Arc::clone(&self.block), from, len }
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
            assert!(text.len() == *len && text.iter().all(|other| other == byte), "{byte}");
        }
        let blocks: std::collections::HashSet<_> = texts.iter().map(|(.., text)| text.block()).collect();
        assert_eq!(blocks.iter().map(|(_, size)| *size).collect::<Vec<_>>(), [BLOCK; 4]);
        assert_eq!((large.len(), large.block().1), (BLOCK + 1, BLOCK + 2));
        assert_eq!((*Bytes::from(&b"text"[..])).to_vec(), b"text");
        assert!(Bytes::from(&b""[..]).is_empty());
    }
}
