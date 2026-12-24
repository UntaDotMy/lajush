//! The program's own memory: small blocks from lists each thread keeps and hands to others by the chain, large ones straight from the system, and the rest from one heap (`dlmalloc`, which Rust itself uses where there is no C library). musl's allocator, which the published Linux programs would have otherwise, takes one lock for every block; and the shell makes and drops many small ones for each command it runs.

#[cfg(any(test, target_env = "musl"))]
mod bytes;

use std::alloc::{GlobalAlloc, Layout};
use std::cell::Cell;
use std::ptr;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Blocks up to this size come in steps of [`STEP`] bytes.
const SMALL: usize = 1024;
const STEP: usize = 16;
/// Blocks up to this size come in steps of [`WIDE`] bytes; larger ones are not kept in lists.
const MIDDLE: usize = 8192;
const WIDE: usize = 256;
/// How many sizes of blocks there are lists for.
const SIZES: usize = SMALL / STEP + (MIDDLE - SMALL) / WIDE;
/// The most blocks that are taken from the heap at once.
const BATCH: u8 = 32;
/// How many bytes of one size go from a thread to the others at a time, roughly.
const CHAIN: usize = 8192;
/// How many bytes of free blocks wait in chains for the thread that asks next; what is more goes to the heap, which gives whole pages back to the system.
const WAITING: usize = 1024 * 1024;
/// Blocks of this size and more are mappings of their own: freed, they go back to the system at once, and they grow without being copied.
const LARGE: usize = 1024 * 1024;
/// What the heap asks of the system at a time.
const GRAIN: usize = 256 * 1024;

/// Which list has the blocks for this many bytes. @param size: at most [`MIDDLE`].
const fn list_of(size: usize) -> usize {
    if size <= SMALL { size.saturating_sub(1) / STEP } else { SMALL / STEP + (size - SMALL - 1) / WIDE }
}

/// How large the blocks of a list are. @param list: which list.
const fn size_in(list: usize) -> usize {
    if list < SMALL / STEP { (list + 1) * STEP } else { SMALL + (list + 1 - SMALL / STEP) * WIDE }
}

/// How many blocks of a list make a chain. A thread that has two chains of a size gives one away: as many blocks as it kept go at once, whatever the size, for the price of a few instructions each. @param list: the size's list.
const fn chain_of(list: usize) -> u8 {
    let blocks = CHAIN / size_in(list);
    if blocks < 2 {
        2
    } else if blocks > 64 {
        64
    } else {
        blocks as u8
    }
}

/// [`chain_of`] for every list.
static CHAINS: [u8; SIZES] = {
    let mut chains = [0; SIZES];
    let mut list = 0;
    while list < SIZES {
        chains[list] = chain_of(list);
        list += 1;
    }
    chains
};

/// A free block: its first bytes point to the next one of its list.
struct Free {
    next: *mut Self,
    /// In the first block of a chain that waits for a thread: the next chain.
    chain: *mut Self,
}

/// The free blocks one thread keeps.
struct Lists {
    first: [Cell<*mut Free>; SIZES],
    /// How many each list holds.
    count: [Cell<u8>; SIZES],
    /// How often a list has been filled from the heap: with twice as many blocks each time, as a list that runs dry often is used a lot.
    fills: [Cell<u8>; SIZES],
}

impl Lists {
    const fn new() -> Self {
        Self {
            first: [const { Cell::new(ptr::null_mut()) }; SIZES],
            count: [const { Cell::new(0) }; SIZES],
            fills: [const { Cell::new(0) }; SIZES],
        }
    }

    /// Takes a block; null when there is no memory left. @param list: of which size.
    #[inline]
    fn take(&self, list: usize) -> *mut u8 {
        let block = self.first[list].get();
        if block.is_null() {
            return self.fill(list);
        }
        // SAFETY: a block in a list is free, and was given its `next` when it came into it.
        self.first[list].set(unsafe { (*block).next });
        self.count[list].set(self.count[list].get() - 1);
        block.cast()
    }

    /// Takes the chain that another thread left last, or blocks from the heap: one to use, the others for the list. @param list: of which size.
    #[cold]
    #[inline(never)]
    fn fill(&self, list: usize) -> *mut u8 {
        let size = size_in(list);
        let chain = CHAINS[list];
        let mut shared = shared();
        let first = shared.chains[list];
        if !first.is_null() {
            shared.waiting -= size * usize::from(chain);
            // SAFETY: a chain that waits is `chain` free blocks, whose first one has both pointers.
            let Free { next, chain: other } = unsafe { first.read() };
            shared.chains[list] = other;
            drop(shared);
            self.first[list].set(next);
            self.count[list].set(chain - 1);
            return first.cast();
        }
        let fills = self.fills[list].get();
        let batch = 1_u8.checked_shl(fills.into()).unwrap_or(BATCH).min(BATCH).min(chain);
        self.fills[list].set(fills.saturating_add(1));
        for _ in 1..batch {
            // SAFETY: any size may be asked for.
            let block = unsafe { shared.heap.c_malloc(size) };
            if block.is_null() {
                break;
            }
            self.keep(list, block);
        }
        // SAFETY: as above.
        unsafe { shared.heap.c_malloc(size) }
    }

    /// Puts a block into a list. @param list: which. @param block: a block of that list's size that nobody uses. @returns how many the list holds now.
    #[inline]
    fn keep(&self, list: usize, block: *mut u8) -> u8 {
        let block: *mut Free = block.cast();
        // SAFETY: the block is free, at least 16 bytes long and aligned to 16.
        unsafe { (&raw mut (*block).next).write(self.first[list].get()) };
        self.first[list].set(block);
        let count = self.count[list].get() + 1;
        self.count[list].set(count);
        count
    }

    /// Puts a block that was used into its list, and gives a chain away once there are two. @param list: which. @param block: the block.
    #[inline]
    fn give(&self, list: usize, block: *mut u8) {
        let chain = CHAINS[list];
        if self.keep(list, block) == 2 * chain {
            self.give_chain(list, chain);
        }
    }

    /// Gives the blocks away that a list has longest. @param list: which; it holds more than a chain. @param chain: how many to keep.
    #[cold]
    #[inline(never)]
    fn give_chain(&self, list: usize, chain: u8) {
        let mut last = self.first[list].get();
        for _ in 1..chain {
            // SAFETY: the list holds more blocks than that.
            last = unsafe { (*last).next };
        }
        // SAFETY: as above; the rest of the list is `chain` blocks, and in no list any more.
        let rest = unsafe { std::mem::replace(&mut (*last).next, ptr::null_mut()) };
        self.count[list].set(chain);
        shared().add(list, rest);
    }

    /// Gives every kept block back.
    #[cold]
    #[inline(never)]
    fn empty(&self) {
        let mut shared = shared();
        for (list, first) in self.first.iter().enumerate() {
            let block = first.replace(ptr::null_mut());
            self.count[list].set(0);
            shared.free(block);
        }
    }
}

impl Drop for Lists {
    fn drop(&mut self) {
        self.empty();
    }
}

thread_local! {
    static LISTS: Lists = const { Lists::new() };
}

/// What all threads share.
struct Shared {
    heap: dlmalloc::Dlmalloc<Pages>,
    /// For each list the chains of free blocks that threads had too many of: as many in each as [`chain_of`] says.
    chains: [*mut Free; SIZES],
    /// How many bytes all chains hold.
    waiting: usize,
}

// SAFETY: the blocks in the chains are free, and who holds the lock is the only one to use them.
unsafe impl Send for Shared {}

impl Shared {
    /// Keeps a chain for the thread that asks next, or gives its blocks to the heap where enough wait. @param list: of which size. @param chain: the first of its blocks.
    fn add(&mut self, list: usize, chain: *mut Free) {
        let bytes = size_in(list) * usize::from(CHAINS[list]);
        if self.waiting + bytes > WAITING {
            return self.free(chain);
        }
        self.waiting += bytes;
        // SAFETY: the block is free and has room for both pointers.
        unsafe { (*chain).chain = self.chains[list] };
        self.chains[list] = chain;
    }

    /// Gives blocks to the heap. @param block: the first, which leads to the others.
    fn free(&mut self, mut block: *mut Free) {
        while !block.is_null() {
            // SAFETY: the block came from the heap and is in no list any more.
            unsafe {
                let next = (*block).next;
                self.heap.c_free(block.cast());
                block = next;
            }
        }
    }
}

static SHARED: Mutex<Shared> = Mutex::new(Shared {
    heap: {
        let mut heap = dlmalloc::Dlmalloc::new_with_allocator(Pages);
        assert!(heap.set_granularity(GRAIN));
        heap
    },
    chains: [ptr::null_mut(); SIZES],
    waiting: 0,
});

/// What all threads share, for this thread alone until it is dropped.
fn shared() -> MutexGuard<'static, Shared> {
    SHARED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the heap has its memory from.
struct Pages;

/// A new mapping; null when there is no memory left. @param size: how many bytes.
fn map(size: usize) -> *mut u8 {
    // SAFETY: a new mapping touches no other memory.
    let at =
        unsafe { libc::mmap(ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) };
    if at == libc::MAP_FAILED { ptr::null_mut() } else { at.cast() }
}

/// Makes a mapping longer or shorter; null when that is not possible. @param at: where it starts. @param old: its size. @param new: the size it gets. @param flags: whether it may move.
fn remap(at: *mut u8, old: usize, new: usize, flags: libc::c_int) -> *mut u8 {
    // SAFETY: the callers own the whole mapping.
    let at = unsafe { libc::mremap(at.cast(), old, new, flags) };
    if at == libc::MAP_FAILED { ptr::null_mut() } else { at.cast() }
}

/// Ends a mapping, and says whether that went well. @param at: where it starts. @param size: its size.
fn unmap(at: *mut u8, size: usize) -> bool {
    // SAFETY: the callers own the mapping, and use it no more.
    unsafe { libc::munmap(at.cast(), size) == 0 }
}

// SAFETY: `alloc` returns memory that is mapped for the asked size and used by nobody else, and the others change only mappings of the heap.
unsafe impl dlmalloc::Allocator for Pages {
    /// Maps memory. @param size: how much.
    fn alloc(&self, size: usize) -> (*mut u8, usize, u32) {
        let at = map(size);
        (at, if at.is_null() { 0 } else { size }, 0)
    }

    /// Changes how long a mapping is. @param at: where it starts. @param old: its size. @param new: the size it gets. @param can_move: whether it may go elsewhere.
    fn remap(&self, at: *mut u8, old: usize, new: usize, can_move: bool) -> *mut u8 {
        remap(at, old, new, if can_move { libc::MREMAP_MAYMOVE } else { 0 })
    }

    /// Ends a mapping's last part. @param at: where it starts. @param old: its size. @param new: the size it keeps.
    fn free_part(&self, at: *mut u8, old: usize, new: usize) -> bool {
        unmap(at.wrapping_add(new), old - new)
    }

    /// Ends a mapping. @param at: where it starts. @param size: its size.
    fn free(&self, at: *mut u8, size: usize) -> bool {
        unmap(at, size)
    }

    /// Whether a mapping can lose its last part. @param _flags: what `alloc` said of it.
    fn can_release_part(&self, _flags: u32) -> bool {
        true
    }

    fn allocates_zeros(&self) -> bool {
        true
    }

    fn page_size(&self) -> usize {
        4096
    }
}

/// Where a block comes from, which its size and alignment alone decide.
enum From {
    List(usize),
    Heap,
    System,
}

/// Where blocks like this come from. @param layout: size and alignment.
#[inline]
const fn from(layout: Layout) -> From {
    if layout.align() <= STEP {
        if layout.size() <= MIDDLE {
            From::List(list_of(layout.size()))
        } else if layout.size() < LARGE {
            From::Heap
        } else {
            From::System
        }
    } else {
        From::Heap
    }
}

/// Has the calling thread give back the free blocks it keeps, for others to use while it waits; one that ends has done so already.
pub fn give_back() {
    let _ = LISTS.try_with(Lists::empty);
}

/// The allocator (see the module's text).
pub struct Memory;

// SAFETY: every block comes from one of three places, which its layout alone decides, and goes back there; none is handed out twice.
unsafe impl GlobalAlloc for Memory {
    /// A block. @param layout: its size and alignment.
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        match from(layout) {
            // SAFETY: any size may be asked for.
            From::List(list) => {
                LISTS.try_with(|lists| lists.take(list)).unwrap_or_else(|_| unsafe { shared().heap.c_malloc(size_in(list)) })
            }
            // SAFETY: as above.
            From::Heap => unsafe { shared().heap.malloc(layout.size(), layout.align()) },
            From::System => map(layout.size()),
        }
    }

    /// Takes a block back. @param block: it. @param layout: what it was asked for with.
    #[inline]
    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        match from(layout) {
            // SAFETY: a block of this layout came from the heap, through a list or not.
            From::List(list) => LISTS.try_with(|lists| lists.give(list, block)).unwrap_or_else(|_| unsafe { shared().heap.c_free(block) }),
            // SAFETY: as above.
            From::Heap => unsafe { shared().heap.free(block, layout.size(), layout.align()) },
            From::System => _ = unmap(block, layout.size()),
        }
    }

    /// A block of zeros. @param layout: its size and alignment.
    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if matches!(from(layout), From::System) {
            return map(layout.size());
        }
        // SAFETY: the caller's promises about the layout are those `alloc` needs, and the block is as long as it says.
        unsafe {
            let block = self.alloc(layout);
            if !block.is_null() {
                block.write_bytes(0, layout.size());
            }
            block
        }
    }

    /// Changes how long a block is. @param block: it. @param layout: what it was asked for with. @param size: the size it gets.
    #[inline]
    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller promises that `size` does not overflow with this alignment.
        let new = unsafe { Layout::from_size_align_unchecked(size, layout.align()) };
        match (from(layout), from(new)) {
            (From::List(old), From::List(new)) if old == new => block,
            // SAFETY: the block is of this layout, and came from the heap.
            (From::Heap, From::Heap) => unsafe { shared().heap.realloc(block, layout.size(), layout.align(), size) },
            (From::System, From::System) => remap(block, layout.size(), size, libc::MREMAP_MAYMOVE),
            // SAFETY: both blocks are at least as long as what is copied, and the old one goes back only after that.
            _ => unsafe {
                let moved = self.alloc(new);
                if !moved.is_null() {
                    ptr::copy_nonoverlapping(block, moved, layout.size().min(size));
                    self.dealloc(block, layout);
                }
                moved
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::alloc::{GlobalAlloc, Layout};
    use std::sync::mpsc::{Receiver, Sender, channel};

    use super::{LARGE, MIDDLE, Memory, SIZES, list_of, size_in};

    #[test]
    fn each_size_has_the_list_whose_blocks_it_fits() {
        for size in 0..=MIDDLE {
            let list = list_of(size);
            assert!(list < SIZES && size_in(list) >= size && (list == 0 || size_in(list - 1) < size), "{size}");
        }
        assert_eq!(size_in(SIZES - 1), MIDDLE);
    }

    /// A block, and the byte it is full of.
    struct Held {
        at: *mut u8,
        layout: Layout,
        byte: u8,
    }

    // SAFETY: only who holds it uses the block.
    unsafe impl Send for Held {}

    impl Held {
        /// Takes a block and fills it. @param layout: its size and alignment. @param byte: what with.
        fn new(layout: Layout, byte: u8) -> Self {
            // SAFETY: the layout has a size, and the block is as long as it says.
            unsafe {
                let at = if byte.is_multiple_of(2) { Memory.alloc(layout) } else { Memory.alloc_zeroed(layout) };
                assert!(!at.is_null() && at.addr() % layout.align() == 0, "{layout:?}");
                assert!(byte.is_multiple_of(2) || std::slice::from_raw_parts(at, layout.size()).iter().all(|&b| b == 0), "{layout:?}");
                at.write_bytes(byte, layout.size());
                Self { at, layout, byte }
            }
        }

        /// Makes it larger or smaller; what is in it stays. @param size: how large.
        fn resize(&mut self, size: usize) {
            // SAFETY: the block is of this layout.
            self.at = unsafe { Memory.realloc(self.at, self.layout, size) };
            assert!(!self.at.is_null() && self.at.addr().is_multiple_of(self.layout.align()));
            self.check(size.min(self.layout.size()));
            self.layout = Layout::from_size_align(size, self.layout.align()).unwrap();
            // SAFETY: the block is as long as that now.
            unsafe { self.at.write_bytes(self.byte, size) };
        }

        /// Looks whether nobody else wrote to it. @param size: how much of it to look at.
        fn check(&self, size: usize) {
            // SAFETY: the block has at least that many bytes, all written.
            let bytes = unsafe { std::slice::from_raw_parts(self.at, size) };
            assert!(bytes.iter().all(|&b| b == self.byte), "{:?}", self.layout);
        }

        fn drop(self) {
            self.check(self.layout.size());
            // SAFETY: the block is of this layout, and used no more.
            unsafe { Memory.dealloc(self.at, self.layout) };
        }
    }

    /// Takes, changes and gives back blocks, some to another thread and some from one. @param seed: what the choices follow from. @param to: another thread. @param from: another one.
    fn work(seed: u64, to: &Sender<Held>, from: &Receiver<Held>) {
        let mut state = seed;
        // @param below: what it stays under. @returns the next choice.
        let mut random = |below: usize| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize % below
        };
        let mut held: Vec<Held> = Vec::new();
        for turn in 0..20_000 {
            let most = [64, 1024, MIDDLE + 500, 60_000, LARGE * 2][[0, 0, 0, 1, 1, 1, 2, 2, 3, 4][random(10)]];
            let size = 1 + random(most);
            let most = if size > LARGE / 2 && turn % 8 != 0 { 100 } else { size };
            match random(5) {
                0 | 1 => {
                    let align = [1, 8, 16, 16, 64, 4096][random(6)];
                    held.push(Held::new(Layout::from_size_align(most, align).unwrap(), random(256) as u8));
                }
                2 if !held.is_empty() => {
                    let at = random(held.len());
                    held[at].resize(most);
                }
                3 if !held.is_empty() => {
                    let one = held.swap_remove(random(held.len()));
                    if let Err(back) = to.send(one) {
                        back.0.drop();
                    }
                }
                _ if !held.is_empty() => held.swap_remove(random(held.len())).drop(),
                _ => {}
            }
            from.try_iter().for_each(Held::drop);
        }
        held.into_iter().for_each(Held::drop);
    }

    #[test]
    fn blocks_are_nobody_elses_whichever_thread_gives_them_back() {
        let (to, from): (Vec<_>, Vec<_>) = (0..4).map(|_| channel()).unzip();
        std::thread::scope(|scope| {
            for (seed, from) in (1_u64..).zip(from) {
                let to = to[seed as usize % 4].clone();
                scope.spawn(move || {
                    work(seed, &to, &from);
                    drop(to);
                    from.iter().for_each(Held::drop);
                });
            }
            drop(to);
        });
    }
}
