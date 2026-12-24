//! What an interpreter works out about a part of a program, kept with that part.

use std::any::Any;
use std::sync::OnceLock;

/// A place in the syntax tree for what an interpreter works out about the part it's in.
///
/// It does so once, however often the part runs. A copy of the part starts without it, for a copy
/// may be changed, and it's no part of what the program says: any two are equal.
#[derive(Default)]
pub struct Kept(OnceLock<Box<dyn Any + Send + Sync>>);

impl Kept {
    /// Returns what is kept here, and works it out if nothing is yet. Returns nothing if what is
    /// kept is of another type.
    ///
    /// # Arguments
    ///
    /// * `work` - Works it out.
    pub fn get_or_init<T: Any + Send + Sync>(&self, work: impl FnOnce() -> T) -> Option<&T> {
        self.0.get_or_init(|| Box::new(work())).downcast_ref()
    }
}

impl Clone for Kept {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Kept")
    }
}

impl PartialEq for Kept {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for Kept {}

#[cfg(feature = "arbitrary")]
impl<'a> arbitrary::Arbitrary<'a> for Kept {
    fn arbitrary(_u: &mut arbitrary::Unstructured<'a>) -> arbitrary::Result<Self> {
        Ok(Self::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_worked_out_once_and_not_copied() {
        let kept = Kept::default();
        assert_eq!(kept.get_or_init(|| 1_u8), Some(&1));
        assert_eq!(kept.get_or_init(|| 2_u8), Some(&1));
        assert_eq!(kept.get_or_init(String::new), None);
        let copy = kept.clone();
        assert_eq!(copy.get_or_init(|| 3_u8), Some(&3));
        assert_eq!(kept.get_or_init(|| 3_u8), Some(&1));
        assert_eq!(kept, copy);
    }
}
