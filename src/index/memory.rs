//! Whole pages of memory, which the system may use for something else while nobody looks at them.

use std::ptr::NonNull;

/// The bytes of a page, or of several.
const PAGE: usize = 4096;

/// Some pages, for as long as this is there.
pub(super) struct Memory {
    start: NonNull<u8>,
    /// Their bytes.
    size: usize,
}

// SAFETY: it is no more than a place and a size.
unsafe impl Send for Memory {}
// SAFETY: as above; who reads and writes there is up to those who have it.
unsafe impl Sync for Memory {}

impl Memory {
    /// @param size: how many bytes are needed.
    pub(super) fn new(size: usize) -> Self {
        let size = size.next_multiple_of(PAGE);
        Self { start: if size == 0 { NonNull::dangling() } else { system::take(size) }, size }
    }

    /// Where it starts.
    pub(super) const fn start(&self) -> *mut u8 {
        self.start.as_ptr()
    }

    /// Lets the system use a part for something else if it is short of memory. Until [`Memory::take_back`] nobody may look at it.
    /// @param from: where the part starts, which is a page. @param most: its size, unless the memory ends before. @returns whether the system has it now.
    pub(super) fn offer(&self, from: usize, most: usize) -> bool {
        // SAFETY: the part is within the memory.
        system::offer(unsafe { self.start.add(from) }, most.min(self.size - from))
    }

    /// Takes a part back that was offered. @param from: as it was given then. @param most: the same. @returns whether it still holds what it did.
    pub(super) fn take_back(&self, from: usize, most: usize) -> bool {
        // SAFETY: as above.
        system::take_back(unsafe { self.start.add(from) }, most.min(self.size - from))
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        if self.size > 0 {
            // SAFETY: it was taken with this size, and nobody has it any more.
            unsafe { system::give_back(self.start, self.size) };
        }
    }
}

#[cfg(windows)]
mod system {
    use std::alloc::{Layout, handle_alloc_error};
    use std::ptr::{NonNull, null};

    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, OfferVirtualMemory, PAGE_READWRITE, ReclaimVirtualMemory, VirtualAlloc, VirtualFree,
        VmOfferPriorityNormal,
    };

    /// @param size: the bytes of some pages.
    pub(super) fn take(size: usize) -> NonNull<u8> {
        // SAFETY: the system chooses where.
        let start = unsafe { VirtualAlloc(null(), size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        NonNull::new(start.cast())
            .unwrap_or_else(|| handle_alloc_error(Layout::from_size_align(size, super::PAGE).unwrap_or(Layout::new::<u8>())))
    }

    /// @param start: where pages start that [`take`] gave. @param _size: their bytes. # Safety: nobody has them any more.
    pub(super) unsafe fn give_back(start: NonNull<u8>, _size: usize) {
        // SAFETY: the caller sees to it.
        unsafe { VirtualFree(start.as_ptr().cast(), 0, MEM_RELEASE) };
    }

    /// @param start: where some of the pages start. @param size: their bytes.
    pub(super) fn offer(start: NonNull<u8>, size: usize) -> bool {
        // SAFETY: they are pages of this process's own, at which nobody looks until they are taken back.
        unsafe { OfferVirtualMemory(start.as_ptr().cast(), size, VmOfferPriorityNormal) == 0 }
    }

    /// @param start: where some pages start that were offered. @param size: their bytes.
    pub(super) fn take_back(start: NonNull<u8>, size: usize) -> bool {
        // SAFETY: the same pages were offered.
        unsafe { ReclaimVirtualMemory(start.as_ptr().cast(), size) == 0 }
    }
}

/// Elsewhere only tests keep texts.
#[cfg(not(windows))]
mod system {
    use std::alloc::{Layout, alloc, dealloc, handle_alloc_error};
    use std::ptr::NonNull;

    /// @param size: the bytes of some pages.
    fn layout(size: usize) -> Layout {
        Layout::from_size_align(size, super::PAGE).unwrap_or(Layout::new::<u8>())
    }

    /// @param size: the bytes of some pages.
    pub(super) fn take(size: usize) -> NonNull<u8> {
        // SAFETY: the size is not 0.
        NonNull::new(unsafe { alloc(layout(size)) }).unwrap_or_else(|| handle_alloc_error(layout(size)))
    }

    /// @param start: where pages start that [`take`] gave. @param size: their bytes. # Safety: nobody has them any more.
    pub(super) unsafe fn give_back(start: NonNull<u8>, size: usize) {
        // SAFETY: the caller sees to it.
        unsafe { dealloc(start.as_ptr(), layout(size)) };
    }

    /// @param _start: where some of the pages start. @param _size: their bytes.
    pub(super) const fn offer(_start: NonNull<u8>, _size: usize) -> bool {
        true
    }

    /// @param _start: where some pages start that were offered. @param _size: their bytes.
    pub(super) const fn take_back(_start: NonNull<u8>, _size: usize) -> bool {
        true
    }
}
