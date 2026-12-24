//! Room on the stack for work that nests as deep as its input does.
//!
//! A script says how deep its functions call each other and how deep its brackets nest, and no
//! stack that a thread starts with is enough for all of them. What nests goes through
//! [`with_room`] at each level, which goes on in a new piece of stack when the old one is nearly
//! used up. How much there may be of it in all is bounded; see [`is_spent`]. The parsers that a
//! macro writes have no place for that: [`reading`] starts them again with more of it.

use std::cell::Cell;
use std::fmt::{Display, Formatter};
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::task::{Context, Poll};

/// How much of the stack may be used before anybody looks at what is left. The first look costs a
/// tenth of a millisecond on the main thread, which most scripts never have to pay.
const UNWATCHED: usize = 256 * 1024;
/// The limit of a stack that nobody has looked at.
const UNSEEN: usize = usize::MAX;
/// What is always left for the work between two levels.
const SPARE: usize = 1024 * 1024;
/// How large a new piece is.
const PIECE: usize = 4 * SPARE;
/// How many new pieces a thread may use at once: half a GiB of them. A level takes several times
/// as much where the program isn't optimized.
const MOST_PIECES: usize = if cfg!(debug_assertions) { 512 } else { 128 };

thread_local! {
    /// Down to where the stack may be used before somebody looks at what is left of it.
    static LIMIT: Cell<usize> = const { Cell::new(UNSEEN) };
    /// How many new pieces are in use.
    static PIECES: Cell<usize> = const { Cell::new(0) };
    /// How often [`is_pause_due`] was asked while there were any.
    static TURNS: Cell<usize> = const { Cell::new(0) };
    /// Down to where a grammar may use the stack.
    static FLOOR: Cell<usize> = const { Cell::new(0) };
    /// Whether a grammar would have had to use more than that.
    static SHORT: Cell<bool> = const { Cell::new(false) };
}

/// Does some work with enough of the stack left for it.
///
/// # Arguments
///
/// * `work` - The work.
#[inline]
pub fn with_room<T>(work: impl FnOnce() -> T) -> T {
    let mark = 0_u8;
    let here = std::ptr::from_ref(&mark).addr();
    if here > LIMIT.get() {
        work()
    } else {
        looked_after(here, work)
    }
}

/// Does some work with enough of the stack left for it, or nothing if so much is in use that what
/// nests must end.
///
/// # Arguments
///
/// * `work` - The work.
#[inline]
pub fn try_with_room<T>(work: impl FnOnce() -> T) -> Option<T> {
    let mark = 0_u8;
    let here = std::ptr::from_ref(&mark).addr();
    if here > LIMIT.get() {
        Some(work())
    } else if is_spent() {
        None
    } else {
        Some(looked_after(here, work))
    }
}

/// Does some work that nests without asking for room, with as much of it as it can need.
///
/// # Arguments
///
/// * `size` - How much that is.
/// * `work` - The work.
pub fn with_space<T>(size: usize, work: impl FnOnce() -> T) -> T {
    if stacker::remaining_stack().is_some_and(|left| left > size + SPARE) {
        work()
    } else {
        on_new_piece(size + 2 * SPARE, work)
    }
}

/// Reads something with a grammar that nests: over again with more of the stack each time that
/// [`may_nest`] had to say no, and nothing if it takes more than there can be.
///
/// # Arguments
///
/// * `grammar` - Reads it.
pub(crate) fn reading<T>(grammar: impl Fn() -> T) -> Option<T> {
    with_room(|| within(SPARE / 2, &grammar)).or_else(|| {
        [PIECE, 8 * PIECE, 64 * PIECE]
            .into_iter()
            .find_map(|size| on_new_piece(size + 2 * SPARE, || within(size, &grammar)))
    })
}

/// Reads something with a grammar, unless it takes more than so much of the stack.
///
/// # Arguments
///
/// * `size` - How much of the stack there is for it.
/// * `grammar` - Reads it.
fn within<T>(size: usize, grammar: impl Fn() -> T) -> Option<T> {
    let mark = 0_u8;
    let here = std::ptr::from_ref(&mark).addr();
    let floor = FLOOR.replace(here - size);
    let was_short = SHORT.replace(false);
    let read = grammar();
    FLOOR.set(floor);
    (!SHORT.replace(was_short)).then_some(read)
}

/// Whether a grammar may go down one more level; asked at each, and once it may not, what it
/// reads is of no use.
pub(crate) fn may_nest() -> bool {
    let mark = 0_u8;
    let may = std::ptr::from_ref(&mark).addr() > FLOOR.get();
    if !may {
        SHORT.set(true);
    }
    may
}

/// Whether so much of the stack is in use that what nests must end.
pub fn is_spent() -> bool {
    PIECES.get() >= MOST_PIECES
}

/// Whether work that may pause for other work is to think of it now. A pause leaves the whole stack
/// and builds it anew, so the deeper the work is nested, the rarer its pauses.
pub fn is_pause_due() -> bool {
    let pieces = PIECES.get();
    if pieces == 0 {
        return true;
    }
    let turns = TURNS.get().wrapping_add(1);
    TURNS.set(turns);
    turns.is_multiple_of(4 * pieces)
}

/// Looks at how much of the stack is left, and does some work on a new piece if that's too little.
///
/// # Arguments
///
/// * `here` - Where the stack is.
/// * `work` - The work.
#[cold]
#[inline(never)]
fn looked_after<T>(here: usize, work: impl FnOnce() -> T) -> T {
    if LIMIT.get() == UNSEEN {
        LIMIT.set(here.saturating_sub(UNWATCHED));
        return work();
    }
    let left = stacker::remaining_stack().unwrap_or(0);
    // A little more than has to be, or the next level would look again.
    if left > SPARE + UNWATCHED {
        LIMIT.set(here - (left - SPARE));
        return work();
    }
    on_new_piece(PIECE, work)
}

/// Does some work on a new piece of stack.
///
/// # Arguments
///
/// * `size` - How large the piece is to be.
/// * `work` - The work.
fn on_new_piece<T>(size: usize, work: impl FnOnce() -> T) -> T {
    let pieces = PIECES.get() + 1;
    // The first question about a stack notes its limit. On Windows it would else be asked on the
    // new piece, and the limit of that one be taken for the old one's afterwards.
    let _ = stacker::remaining_stack();
    stacker::grow(size, || {
        let mark = 0_u8;
        let here = std::ptr::from_ref(&mark).addr();
        let _before = Before {
            limit: LIMIT.replace(here - (size - SPARE)),
            pieces: PIECES.replace(pieces),
        };
        work()
    })
}

/// What was so before some work, and is so again once it's done, or given up with a panic.
struct Before {
    limit: usize,
    pieces: usize,
}

impl Drop for Before {
    fn drop(&mut self) {
        LIMIT.set(self.limit);
        PIECES.set(self.pieces);
    }
}

/// A future that has room on the stack whenever it goes on, and when it's given up.
pub struct Roomy<F: Future + Unpin>(Option<F>);

/// Gives a future room on the stack.
///
/// # Arguments
///
/// * `future` - The future, boxed: one that nests is.
pub const fn roomy<F: Future + Unpin>(future: F) -> Roomy<F> {
    Roomy(Some(future))
}

impl<F: Future + Unpin> Future for Roomy<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let Some(future) = &mut self.0 else {
            return Poll::Pending;
        };
        let polled = with_room(|| Pin::new(future).poll(cx));
        if polled.is_ready() {
            self.0 = None;
        }
        polled
    }
}

impl<F: Future + Unpin> Drop for Roomy<F> {
    fn drop(&mut self) {
        if let Some(future) = self.0.take() {
            with_room(move || drop(future));
        }
    }
}

/// What a tree holds of its own kind: a box that is copied and thrown away with room on the
/// stack, however deep the tree is.
#[derive(Debug)]
pub struct Branch<T: Default>(Box<T>);

impl<T: Default> Branch<T> {
    /// Puts something in the box.
    ///
    /// # Arguments
    ///
    /// * `held` - It.
    pub fn new(held: T) -> Self {
        Self(Box::new(held))
    }
}

impl<T: Default> Deref for Branch<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Default> DerefMut for Branch<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T: Default + Display> Display for Branch<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        with_room(|| self.0.fmt(f))
    }
}

impl<T: Default + Clone> Clone for Branch<T> {
    fn clone(&self) -> Self {
        with_room(|| Self(self.0.clone()))
    }
}

impl<T: Default> Drop for Branch<T> {
    fn drop(&mut self) {
        let held = std::mem::take(&mut *self.0);
        with_room(move || drop(held));
    }
}

#[cfg(any(test, feature = "serde"))]
impl<T: Default + PartialEq> PartialEq for Branch<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

#[cfg(any(test, feature = "serde"))]
impl<T: Default + Eq> Eq for Branch<T> {}

#[cfg(any(test, feature = "serde"))]
impl<T: Default + serde::Serialize> serde::Serialize for Branch<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

#[cfg(any(test, feature = "serde"))]
impl<'de, T: Default + serde::Deserialize<'de>> serde::Deserialize<'de> for Branch<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self::new)
    }
}

#[cfg(feature = "arbitrary")]
impl<'a, T: Default + arbitrary::Arbitrary<'a>> arbitrary::Arbitrary<'a> for Branch<T> {
    fn arbitrary(u: &mut arbitrary::Unstructured<'a>) -> arbitrary::Result<Self> {
        T::arbitrary(u).map(Self::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Goes down so many levels, each with some use of the stack.
    fn nest(levels: usize) -> usize {
        let used = std::hint::black_box([levels; 64]);
        if levels == 0 {
            return PIECES.get();
        }
        with_room(|| nest(levels - 1)).max(usize::from(used[0] == 0))
    }

    #[test]
    fn a_level_has_room_however_many_there_are() {
        assert!(nest(100_000) > 0);
        assert_eq!(PIECES.get(), 0);
        assert_eq!(nest(10), 0);
    }

    #[test]
    fn what_is_left_is_that_of_the_own_stack_after_a_new_piece() {
        const SIZE: usize = 2 * SPARE;
        for _ in 0..20 {
            let thread = std::thread::Builder::new()
                .stack_size(SIZE)
                .spawn(|| {
                    on_new_piece(PIECE, || ());
                    stacker::remaining_stack()
                })
                .unwrap();
            let left = thread.join().unwrap().unwrap();
            assert!((SIZE / 2..2 * SIZE).contains(&left), "{left}");
        }
    }

    #[test]
    fn a_panic_gives_the_room_back() {
        let caught = std::panic::catch_unwind(|| {
            fn fall(levels: usize) {
                assert!(levels > 0, "down");
                std::hint::black_box([levels; 64]);
                with_room(|| fall(levels - 1));
            }
            fall(50_000);
        });
        assert!(caught.is_err());
        assert_eq!(PIECES.get(), 0);
    }

    #[test]
    fn a_deep_tree_is_copied_and_thrown_away() {
        #[derive(Clone, Default)]
        struct Tree(#[allow(dead_code)] Option<Branch<Self>>);

        let mut tree = Tree(None);
        for _ in 0..200_000 {
            tree = Tree(Some(Branch::new(tree)));
        }
        let copy = tree.clone();
        drop(tree);
        drop(copy);
    }
}
