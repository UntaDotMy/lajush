//! Values by name, in the order in which bash lists them.

use std::ffi::c_char;
use std::sync::Arc;

use crate::rawbytes;

/// How many buckets the table of an associative array has at first.
const BUCKETS: usize = 1024;

/// How many entries for each bucket a table takes before it grows.
const PER_BUCKET: usize = 2;

/// How many times as many buckets a table has once it has grown.
const GROWTH: usize = 4;

/// The end of a chain.
const NONE: u32 = u32::MAX;

/// A name with its value.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct Entry<V> {
    key: String,
    value: V,
    hash: u32,
    /// The next entry in the same bucket.
    next: u32,
}

/// The entries, and the first one of each bucket. There are no buckets before the first entry.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct Table<V> {
    heads: Vec<u32>,
    entries: Vec<Entry<V>>,
}

/// Values by name: the elements of an associative array, the aliases, the programs found.
///
/// Scripts see the order they are listed in, so that's the one bash has them in: bucket by
/// bucket, and the newest first in each. A copy has the table in common with what it's a copy of
/// until one of the two changes.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Keyed<V = String> {
    buckets: usize,
    table: Arc<Table<V>>,
}

/// Returns the number that says which bucket a name is in.
///
/// # Arguments
///
/// * `key` - The name.
fn hash(key: &str) -> u32 {
    let bytes = rawbytes::restore(key.as_bytes());
    bytes.iter().fold(2_166_136_261, |hash: u32, byte| {
        // As in bash, whether the byte has a sign is up to the system's `char`.
        let byte = i32::from(c_char::from_ne_bytes([*byte]));
        hash.wrapping_mul(16_777_619) ^ byte.cast_unsigned()
    })
}

impl<V> Table<V> {
    /// Returns the bucket of the entries with a hash.
    ///
    /// # Arguments
    ///
    /// * `hash` - The hash.
    const fn bucket(&self, hash: u32) -> usize {
        // There's always a power of two of them.
        hash as usize & self.heads.len().wrapping_sub(1)
    }

    /// Returns the place of an entry.
    ///
    /// # Arguments
    ///
    /// * `key` - Its name.
    /// * `hash` - The name's hash.
    fn find(&self, key: &str, hash: u32) -> Option<usize> {
        let mut at = *self.heads.get(self.bucket(hash))?;
        while let Some(entry) = self.entries.get(at as usize) {
            if entry.hash == hash && entry.key == key {
                return Some(at as usize);
            }
            at = entry.next;
        }
        None
    }

    /// Puts all entries in their buckets anew, as bash does it: each one in front of those before.
    ///
    /// # Arguments
    ///
    /// * `buckets` - How many buckets there are now.
    fn spread(&mut self, buckets: usize) {
        let old = std::mem::replace(&mut self.heads, vec![NONE; buckets]);
        for mut at in old {
            while let Some(entry) = self.entries.get_mut(at as usize) {
                let bucket = entry.hash as usize & (buckets - 1);
                let next = entry.next;
                if let Some(head) = self.heads.get_mut(bucket) {
                    entry.next = std::mem::replace(head, at);
                }
                at = next;
            }
        }
    }

    /// Returns what leads to an entry: the head of its bucket, or the entry before it.
    ///
    /// # Arguments
    ///
    /// * `at` - The entry's place.
    fn link_to(&mut self, at: usize) -> Option<&mut u32> {
        let bucket = self.bucket(self.entries.get(at)?.hash);
        let head = *self.heads.get(bucket)?;
        if head as usize == at {
            return self.heads.get_mut(bucket);
        }
        let mut before = head as usize;
        loop {
            let next = self.entries.get(before)?.next as usize;
            if next == at {
                return self.entries.get_mut(before).map(|entry| &mut entry.next);
            }
            before = next;
        }
    }
}

impl<V> Default for Keyed<V> {
    fn default() -> Self {
        Self::with_buckets(BUCKETS)
    }
}

impl<V> Keyed<V> {
    /// Returns nothing yet, to be listed as an associative array is.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns nothing yet.
    ///
    /// # Arguments
    ///
    /// * `buckets` - How many buckets the table has at first: a power of two.
    #[must_use]
    pub fn with_buckets(buckets: usize) -> Self {
        let table = Table {
            heads: vec![],
            entries: vec![],
        };
        Self {
            buckets: buckets.next_power_of_two(),
            table: Arc::new(table),
        }
    }

    /// Returns nothing yet, with as many buckets as these have now: what an array has once it's
    /// assigned to anew.
    #[must_use]
    pub fn emptied(&self) -> Self {
        Self::with_buckets(self.buckets)
    }

    /// Returns how many buckets there are.
    #[must_use]
    pub(crate) const fn buckets(&self) -> usize {
        self.buckets
    }

    /// Returns how many there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.table.entries.len()
    }

    /// Returns whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.table.entries.is_empty()
    }

    /// Returns a value.
    ///
    /// # Arguments
    ///
    /// * `key` - Its name.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&V> {
        if self.is_empty() {
            return None;
        }
        let at = self.table.find(key, hash(key))?;
        self.table.entries.get(at).map(|entry| &entry.value)
    }

    /// Returns the names with their values, in bash's order.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &V)> + Clone {
        let entries = &self.table.entries;
        let chain = |head: &u32| {
            let first = entries.get(*head as usize);
            std::iter::successors(first, |entry| entries.get(entry.next as usize))
        };
        let heads = self.table.heads.iter().filter(|head| **head != NONE);
        heads
            .flat_map(chain)
            .map(|entry| (&entry.key, &entry.value))
    }

    /// Returns the names, in bash's order.
    pub fn keys(&self) -> impl Iterator<Item = &String> + Clone {
        self.iter().map(|(key, _)| key)
    }

    /// Returns the values, in bash's order of their names.
    pub fn values(&self) -> impl Iterator<Item = &V> + Clone {
        self.iter().map(|(_, value)| value)
    }
}

impl<V: Clone> Keyed<V> {
    /// Returns a value, to change it.
    ///
    /// # Arguments
    ///
    /// * `key` - Its name.
    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        let at = self.table.find(key, hash(key))?;
        let table = Arc::make_mut(&mut self.table);
        table.entries.get_mut(at).map(|entry| &mut entry.value)
    }

    /// Sets a value, and returns what it was before.
    ///
    /// # Arguments
    ///
    /// * `key` - Its name.
    /// * `value` - The value.
    pub fn insert(&mut self, key: String, value: V) -> Option<V> {
        let hash = hash(&key);
        if let Some(at) = self.table.find(&key, hash) {
            let entry = Arc::make_mut(&mut self.table).entries.get_mut(at)?;
            return Some(std::mem::replace(&mut entry.value, value));
        }
        self.add(key, hash, value);
        None
    }

    /// Adds a value under a name that there's none under yet.
    ///
    /// # Arguments
    ///
    /// * `key` - Its name.
    /// * `hash` - The name's hash.
    /// * `value` - The value.
    fn add(&mut self, key: String, hash: u32, value: V) {
        let table = Arc::make_mut(&mut self.table);
        if table.heads.is_empty() {
            table.heads = vec![NONE; self.buckets];
        } else if table.entries.len() >= self.buckets * PER_BUCKET {
            self.buckets *= GROWTH;
            table.spread(self.buckets);
        }
        let bucket = table.bucket(hash);
        let link = u32::try_from(table.entries.len()).unwrap_or(NONE);
        let head = table.heads.get_mut(bucket);
        let next = head.map_or(NONE, |head| std::mem::replace(head, link));
        table.entries.push(Entry {
            key,
            value,
            hash,
            next,
        });
    }

    /// Takes a value out, and returns it.
    ///
    /// # Arguments
    ///
    /// * `key` - Its name.
    pub fn remove(&mut self, key: &str) -> Option<V> {
        let at = self.table.find(key, hash(key))?;
        let table = Arc::make_mut(&mut self.table);
        let next = table.entries.get(at)?.next;
        *table.link_to(at)? = next;

        // The last entry goes where the one was.
        let last = table.entries.len() - 1;
        if last != at {
            *table.link_to(last)? = u32::try_from(at).unwrap_or(NONE);
        }
        Some(table.entries.swap_remove(at).value)
    }

    /// Takes all values out.
    pub fn clear(&mut self) {
        *self = self.emptied();
    }
}

impl<V: Clone + Default> Keyed<V> {
    /// Returns a value to change it: a new one if there's none.
    ///
    /// # Arguments
    ///
    /// * `key` - Its name.
    pub fn get_or_default(&mut self, key: String) -> &mut V {
        let hash = hash(&key);
        let at = self.table.find(&key, hash).unwrap_or_else(|| {
            self.add(key, hash, V::default());
            self.len() - 1
        });
        &mut Arc::make_mut(&mut self.table).entries[at].value
    }
}

impl<V: Clone> Extend<(String, V)> for Keyed<V> {
    fn extend<T: IntoIterator<Item = (String, V)>>(&mut self, values: T) {
        for (key, value) in values {
            self.insert(key, value);
        }
    }
}

impl<V: Clone> FromIterator<(String, V)> for Keyed<V> {
    fn from_iter<T: IntoIterator<Item = (String, V)>>(values: T) -> Self {
        let mut all = Self::new();
        all.extend(values);
        all
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// Returns the names in the order they are listed in.
    fn listed<V>(keyed: &Keyed<V>) -> String {
        keyed
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn names_are_listed_as_bash_lists_them() {
        let words = "one two three x q apple banana é 日本";
        let mut array: Keyed = words
            .split(' ')
            .map(|word| (word.into(), "1".into()))
            .collect();
        if cfg!(target_arch = "x86_64") {
            assert_eq!(listed(&array), "日本 x q two apple three one banana é");
        }
        array.remove("é");
        array.remove("日本");
        array.remove("two");
        assert_eq!(listed(&array), "x q apple three one banana");
        array.insert("two".into(), "2".into());
        assert_eq!(listed(&array), "x q two apple three one banana");

        // The newest of a bucket comes first, and one whose value changes stays where it is.
        let mut few = Keyed::with_buckets(1);
        for key in ["a", "b"] {
            few.insert(key.to_owned(), 1);
        }
        assert_eq!(
            (few.insert("a".into(), 2), listed(&few).as_str()),
            (Some(1), "b a")
        );
        few.insert("c".into(), 3);
        assert_eq!((few.buckets, few.len()), (4, 3));
        assert_eq!(few.emptied().buckets, 4);
    }

    #[test]
    fn a_table_holds_what_a_map_does() {
        let mut keyed = Keyed::with_buckets(4);
        let mut map = BTreeMap::new();
        let mut number = 1_u32;
        for round in 0..5000_u32 {
            number = number.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let key = ((number >> 16) % 700).to_string();
            if number >> 30 == 0 {
                assert_eq!(keyed.remove(&key), map.remove(&key));
            } else {
                assert_eq!(keyed.insert(key.clone(), round), map.insert(key, round));
            }
            assert_eq!(keyed.len(), map.len());
        }
        let copy = keyed.clone();
        let sorted: BTreeMap<_, _> = keyed.iter().collect();
        assert!(sorted.into_iter().eq(&map));
        for (key, value) in &map {
            assert_eq!(keyed.get(key), Some(value));
            assert_eq!(keyed.remove(key), Some(*value));
        }
        assert!(keyed.is_empty() && keyed.get("1").is_none() && keyed.iter().next().is_none());
        assert_eq!(copy.len(), map.len());
        *keyed.get_or_default("n".into()) += 1;
        *keyed.get_or_default("n".into()) += 1;
        assert_eq!(keyed.get("n"), Some(&2));
    }
}
