//! The text awk's values and keys are made of. Most fields, keys and words are short, so a short one is held in place: making, copying and dropping it touches no allocator. A longer one is shared.

use std::borrow::Borrow;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::rc::Rc;

/// The most bytes held in place; with them a [`Text`] is as large as a `String`.
const MOST: usize = 22;

/// Unchanging text, cheap to copy.
#[derive(Clone)]
pub(super) struct Text(Kept);

#[derive(Clone)]
enum Kept {
    /// How many of the bytes are the text, which is whole UTF-8: [`Text::from`] is the only place that makes one.
    Here(u8, [u8; MOST]),
    Shared(Rc<str>),
}

impl Text {
    /// Whether copying it copies no text, only where the text is.
    pub(super) fn is_shared(&self) -> bool {
        matches!(self.0, Kept::Shared(_))
    }
}

/// Copies a short text without a call: two copies of a fixed size that lie over each other, for the size there is.
/// @param to: where to. @param from: the text, no longer than that.
#[inline]
fn copy_short(to: &mut [u8; MOST], from: &[u8]) {
    let len = from.len();
    if let (Some(first), Some(last)) = (from.first_chunk::<16>(), from.last_chunk::<16>()) {
        to[..16].copy_from_slice(first);
        to[len - 16..len].copy_from_slice(last);
    } else if let (Some(first), Some(last)) = (from.first_chunk::<8>(), from.last_chunk::<8>()) {
        to[..8].copy_from_slice(first);
        to[len - 8..len].copy_from_slice(last);
    } else if let (Some(first), Some(last)) = (from.first_chunk::<4>(), from.last_chunk::<4>()) {
        to[..4].copy_from_slice(first);
        to[len - 4..len].copy_from_slice(last);
    } else {
        for (to, from) in to.iter_mut().zip(from) {
            *to = *from;
        }
    }
}

impl From<&str> for Text {
    /// @param text: what to keep.
    #[inline]
    fn from(text: &str) -> Self {
        let bytes = text.as_bytes();
        if bytes.len() > MOST {
            return Text(Kept::Shared(Rc::from(text)));
        }
        let mut here = [0; MOST];
        copy_short(&mut here, bytes);
        Text(Kept::Here(bytes.len() as u8, here))
    }
}

impl From<&String> for Text {
    /// @param text: what to keep.
    fn from(text: &String) -> Self {
        Text::from(text.as_str())
    }
}

impl From<String> for Text {
    /// @param text: what to keep.
    fn from(text: String) -> Self {
        Text::from(text.as_str())
    }
}

impl Default for Text {
    fn default() -> Self {
        Text(Kept::Here(0, [0; MOST]))
    }
}

impl Deref for Text {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        match &self.0 {
            // SAFETY: `Here` is made only from a whole `&str` of that length.
            Kept::Here(len, bytes) => unsafe { std::str::from_utf8_unchecked(&bytes[..usize::from(*len)]) },
            Kept::Shared(text) => text,
        }
    }
}

impl Borrow<str> for Text {
    fn borrow(&self) -> &str {
        self
    }
}

impl Hash for Text {
    /// As `str`, which a table is asked with. @param state: what takes the hash.
    fn hash<H: Hasher>(&self, state: &mut H) {
        str::hash(self, state);
    }
}

impl PartialEq for Text {
    /// @param other: the text to compare with.
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl Eq for Text {}

impl fmt::Debug for Text {
    /// @param f: where it is written.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl fmt::Display for Text {
    /// @param f: where it is written.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_the_same_wherever_it_is_kept() {
        assert_eq!(size_of::<Text>(), size_of::<String>());
        for len in 0..60 {
            for unit in ["x", "é", "語"] {
                let text: String = unit.repeat(len);
                let kept = Text::from(&text);
                assert_eq!((&*kept, kept.is_shared()), (text.as_str(), text.len() > MOST));
                assert_eq!(kept.clone(), Text::from(text.clone()));
                assert_ne!(kept, Text::from(text + "y"));
            }
        }
        assert_eq!(&*Text::default(), "");
    }
}
