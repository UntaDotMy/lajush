//! Room for filters and values nested as deep as they like: what no longer fits on the stack goes on in a new piece of it.

use brush_core::stack;

/// How much of the stack a long filter may use while it is taken apart and thrown away, which asks for no room on the way.
const LONG: usize = 256 * 1024 * 1024;

/// @param body: a step that may call itself. @returns its result, or `None` if there is no room left at all.
#[inline(always)]
pub(super) fn roomy<T>(body: impl FnOnce() -> T) -> Option<T> {
    stack::try_with_room(body)
}

/// @param body: the work with a long filter. @returns its result.
pub(super) fn long<T>(body: impl FnOnce() -> T) -> T {
    stack::with_space(LONG, body)
}
