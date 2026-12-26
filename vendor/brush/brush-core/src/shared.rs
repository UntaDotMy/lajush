//! What a subshell has in common with the shell it comes from.

use std::ops::{Deref, DerefMut};
use std::sync::Arc;

/// A value that's copied only once it's changed: a subshell gets everything its parent has, and
/// changes little of it.
#[derive(Debug, Default)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(transparent)
)]
pub(crate) struct Shared<T>(Arc<T>);

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> From<T> for Shared<T> {
    fn from(value: T) -> Self {
        Self(Arc::new(value))
    }
}

impl<T> Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> DerefMut for Shared<T> {
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}

impl<T: Clone> Shared<T> {
    /// Returns the value, a copy of it if anything else has it too.
    pub(crate) fn into_inner(self) -> T {
        Arc::unwrap_or_clone(self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_is_no_change_of_what_else_has_it() {
        let mut one = Shared::from(vec![1, 2]);
        let two = one.clone();
        assert_eq!(one.as_ptr(), two.as_ptr());
        one.push(3);
        assert_eq!((&*one, &*two), (&vec![1, 2, 3], &vec![1, 2]));
        assert_eq!(two.into_inner(), [1, 2]);
    }
}
