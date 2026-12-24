//! The elements of indexed arrays.

use std::sync::Arc;

/// How many elements a part has at most.
const PART: usize = 64;

/// Some elements that follow each other, by index. No part is empty.
type Part = Vec<(u64, String)>;

/// The elements of an indexed array, in the order of their indices.
///
/// They are kept in parts, and a copy has all parts in common with what it's a copy of until one
/// of the two changes: a subshell gets every array of its parent, however long.
#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Elements {
    parts: Vec<Arc<Part>>,
    len: usize,
}

impl Elements {
    /// Returns no elements.
    pub const fn new() -> Self {
        Self {
            parts: vec![],
            len: 0,
        }
    }

    /// Returns how many there are.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns whether there are none.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns where an element is or would be: in which part, and where there.
    ///
    /// # Arguments
    ///
    /// * `index` - Its index.
    fn place(&self, index: u64) -> (usize, Result<usize, usize>) {
        // An array without gaps that only ever grew has its elements where they'd be in a list.
        let guess = usize::try_from(index).unwrap_or(usize::MAX);
        let (part, place) = (guess / PART, guess % PART);
        let found = self.parts.get(part).and_then(|part| part.get(place));
        if found.is_some_and(|(found, _)| *found == index) {
            return (part, Ok(place));
        }

        // One with gaps mostly grows at its end, too.
        let last = self.parts.last();
        let last = last.and_then(|part| part.last().map(|(at, _)| (part.len(), *at)));
        if let Some((len, _)) = last.filter(|(_, at)| *at < index) {
            return (self.parts.len() - 1, Err(len));
        }

        let starts_before = |part: &Arc<Part>| part.first().is_some_and(|(at, _)| *at <= index);
        let part = self.parts.partition_point(starts_before).saturating_sub(1);
        let place = self.parts.get(part).map_or(Err(0), |part| {
            part.binary_search_by_key(&index, |(index, _)| *index)
        });
        (part, place)
    }

    /// Returns an element.
    ///
    /// # Arguments
    ///
    /// * `index` - Its index.
    pub fn get(&self, index: u64) -> Option<&String> {
        let (part, place) = self.place(index);
        let (_, value) = self.parts.get(part)?.get(place.ok()?)?;
        Some(value)
    }

    /// Returns an element, to change it.
    ///
    /// # Arguments
    ///
    /// * `index` - Its index.
    pub fn get_mut(&mut self, index: u64) -> Option<&mut String> {
        let (part, place) = self.place(index);
        let place = place.ok()?;
        let (_, value) = Arc::make_mut(self.parts.get_mut(part)?).get_mut(place)?;
        Some(value)
    }

    /// Sets an element, and returns what it was before.
    ///
    /// # Arguments
    ///
    /// * `index` - Its index.
    /// * `value` - The value.
    pub fn insert(&mut self, index: u64, value: String) -> Option<String> {
        let (number, place) = self.place(index);
        let place = match place {
            Ok(place) => {
                let part = self.parts.get_mut(number).map(Arc::make_mut);
                let (_, old) = part?.get_mut(place)?;
                return Some(std::mem::replace(old, value));
            }
            Err(place) => place,
        };
        self.len += 1;
        let is_last = number + 1 >= self.parts.len();
        let part = self.parts.get_mut(number);
        let Some(part) = part.filter(|part| part.len() < PART || place < PART || !is_last) else {
            // It's behind all others, and there's no room in the last part.
            let mut part = Vec::with_capacity(PART);
            part.push((index, value));
            self.parts.push(Arc::new(part));
            return None;
        };
        let part = Arc::make_mut(part);
        part.insert(place, (index, value));
        if part.len() > PART {
            let rest = part.split_off(PART / 2);
            self.parts.insert(number + 1, Arc::new(rest));
        }
        None
    }

    /// Sets elements that follow each other to the lines of a text, and returns how many there are.
    ///
    /// # Arguments
    ///
    /// * `first` - The index of the first.
    /// * `text` - The text. Its last line is ended, too.
    /// * `end` - The byte that ends a line.
    /// * `is_without_end` - Whether the elements are to go without it.
    pub fn insert_lines(&mut self, first: u64, text: &str, end: u8, is_without_end: bool) -> usize {
        let mut start = 0;
        let mut count = 0;
        for (index, at) in (first..).zip(memchr::memchr_iter(end, text.as_bytes())) {
            let line = text.get(start..at + usize::from(!is_without_end));
            self.insert(index, line.unwrap_or_default().to_owned());
            start = at + 1;
            count += 1;
        }
        count
    }

    /// Changes an element, which is empty at first if there's none.
    ///
    /// # Arguments
    ///
    /// * `index` - Its index.
    /// * `change` - Changes it.
    pub fn change(&mut self, index: u64, change: impl FnOnce(&mut String)) {
        if let Some(value) = self.get_mut(index) {
            change(value);
        } else {
            let mut value = String::new();
            change(&mut value);
            self.insert(index, value);
        }
    }

    /// Takes an element out, and returns it.
    ///
    /// # Arguments
    ///
    /// * `index` - Its index.
    pub fn remove(&mut self, index: u64) -> Option<String> {
        let (number, place) = self.place(index);
        let place = place.ok()?;
        let part = Arc::make_mut(self.parts.get_mut(number)?);
        let (_, value) = part.remove(place);
        self.len -= 1;
        if part.is_empty() {
            self.parts.remove(number);
        }
        Some(value)
    }

    /// Takes all elements out.
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    /// Returns the last element with its index.
    pub fn last(&self) -> Option<(u64, &String)> {
        let (index, value) = self.parts.last()?.last()?;
        Some((*index, value))
    }

    /// Returns the elements with their indices, in order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (u64, &String)> + Clone {
        let all = self.parts.iter().flat_map(|part| part.iter());
        all.map(|(index, value)| (*index, value))
    }

    /// Returns the indices, in order.
    pub fn keys(&self) -> impl DoubleEndedIterator<Item = u64> + Clone {
        self.iter().map(|(index, _)| index)
    }

    /// Returns the elements in the order of their indices.
    pub fn values(&self) -> impl DoubleEndedIterator<Item = &String> + Clone {
        self.iter().map(|(_, value)| value)
    }
}

impl PartialEq for Elements {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.iter().eq(other.iter())
    }
}

impl Eq for Elements {}

impl Extend<(u64, String)> for Elements {
    fn extend<T: IntoIterator<Item = (u64, String)>>(&mut self, elements: T) {
        for (index, value) in elements {
            self.insert(index, value);
        }
    }
}

impl FromIterator<(u64, String)> for Elements {
    fn from_iter<T: IntoIterator<Item = (u64, String)>>(elements: T) -> Self {
        let mut all = Self::new();
        all.extend(elements);
        all
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// Checks that two lists of elements are the same however one looks at them.
    fn assert_same(elements: &Elements, expected: &BTreeMap<u64, String>) {
        assert_eq!(elements.len(), expected.len());
        assert_eq!(elements.is_empty(), expected.is_empty());
        let expected_all = expected.iter().map(|(index, value)| (*index, value));
        assert!(elements.iter().eq(expected_all.clone()));
        assert!(elements.iter().rev().eq(expected_all.rev()));
        assert!(elements.keys().eq(expected.keys().copied()));
        assert!(elements.values().eq(expected.values()));
        let last = expected.last_key_value();
        assert_eq!(elements.last(), last.map(|(index, value)| (*index, value)));
        assert!(elements.parts.iter().all(|part| !part.is_empty()));
        assert!(elements.parts.iter().all(|part| part.len() <= PART));
    }

    #[test]
    fn elements_are_what_a_map_would_have() {
        let mut elements = Elements::new();
        let mut expected = BTreeMap::new();
        let mut kept = vec![];
        let mut number = 1_u64;
        for turn in 0..6000 {
            // A plain generator of numbers: what matters is that they're all over the place.
            number = number
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let index = match turn % 3 {
                0 => turn,
                1 => (number >> 40) % 900,
                _ => number >> 50,
            };
            if number >> 62 == 0 {
                assert_eq!(elements.remove(index), expected.remove(&index));
            } else {
                let value = turn.to_string();
                let old = elements.insert(index, value.clone());
                assert_eq!(old, expected.insert(index, value));
            }
            assert_eq!(elements.get(index), expected.get(&index));
            assert_eq!(elements.get_mut(index), expected.get_mut(&index));
            if turn % 1000 == 0 {
                kept.push((elements.clone(), expected.clone()));
                assert_same(&elements, &expected);
            }
        }
        assert_same(&elements, &expected);
        for (elements, expected) in &kept {
            assert_same(elements, expected);
        }
        elements.clear();
        assert_same(&elements, &BTreeMap::new());
    }

    #[test]
    fn a_copy_shares_what_is_not_changed() {
        let mut elements: Elements = (0..1000).map(|i| (i, i.to_string())).collect();
        let copy = elements.clone();
        elements.insert(1000, "last".into());
        let shared = elements.parts.iter().zip(&copy.parts);
        let shared = shared.filter(|(one, two)| Arc::ptr_eq(one, two)).count();
        assert_eq!((shared, copy.parts.len()), (copy.parts.len() - 1, 16));
        assert_eq!((copy.len(), elements.len()), (1000, 1001));
    }
}
