//! awk's arrays: elements in the order they were added, found by key. A key that is written as a whole number is held as that number, so `a[NR]` and `a[i]` make no text; an array filled in sequence (`a[1]`, `a[2]`, ...) is found by position alone, with no table beside it.

use std::collections::HashMap;

use foldhash::fast::RandomState;

use super::text::Text;
use super::value::{Look, Value, num_to_str};

/// A key of an array. One text is always one key: what is written as a whole number is always [`Key::Int`].
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Key {
    Int(i64),
    Text(Text),
}

/// A [`Key`] whose text is still elsewhere.
#[derive(Clone, Copy)]
pub(super) enum KeyRef<'a> {
    Int(i64),
    Text(&'a str),
}

/// The most digits a whole number has to be held as one: any such number is in range of `i64`.
const MOST_DIGITS: usize = 18;

/// The whole number `text` is written as, when writing that number gives `text` again (`7`, `-12`; not `007`, `+7`, `-0`).
/// @param text: a key.
fn whole(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let digits = bytes.strip_prefix(b"-").unwrap_or(bytes);
    let first = *digits.first()?;
    if !first.is_ascii_digit() || digits.len() > MOST_DIGITS || (first == b'0' && bytes.len() > 1) {
        return None;
    }
    let mut n = 0;
    for &d in digits {
        if !d.is_ascii_digit() {
            return None;
        }
        n = n * 10 + i64::from(d - b'0');
    }
    Some(if digits.len() < bytes.len() { -n } else { n })
}

/// The whole number `n` is, when it is written as one of at most 53 bits (`-0` is written `-0`, so it is not 0).
/// @param n: a number.
fn whole_number(n: f64) -> Option<i64> {
    let whole = n as i64;
    (whole as f64 == n && whole.unsigned_abs() < 1 << 53 && (whole != 0 || n.is_sign_positive())).then_some(whole)
}

impl<'a> KeyRef<'a> {
    /// @param text: a key as the program has it.
    pub(super) fn of(text: &'a str) -> Self {
        whole(text).map_or(KeyRef::Text(text), KeyRef::Int)
    }

    /// The key a value is, if it needs no text made. @param look: the value.
    pub(super) fn seen(look: Look<'a>) -> Option<Self> {
        match look {
            Look::Uninit => Some(KeyRef::Text("")),
            Look::Num(n) => whole_number(n).map(KeyRef::Int),
            Look::Str(text) | Look::Input(text) => Some(KeyRef::of(text)),
        }
    }
}

impl Key {
    /// @param n: a number used as a key. @param convfmt: how one that is not whole is written.
    pub(super) fn of_number(n: f64, convfmt: &str) -> Self {
        whole_number(n).map_or_else(|| Key::from(num_to_str(n, convfmt).as_str()), Key::Int)
    }

    /// @param look: a value used as a key. @param convfmt: how a number that is not whole is written.
    pub(super) fn of(look: Look<'_>, convfmt: &str) -> Self {
        match look {
            Look::Uninit => Key::Text(Text::default()),
            Look::Num(n) => Key::of_number(n, convfmt),
            Look::Str(text) | Look::Input(text) => Key::from(text),
        }
    }

    pub(super) fn as_ref(&self) -> KeyRef<'_> {
        match self {
            Key::Int(n) => KeyRef::Int(*n),
            Key::Text(text) => KeyRef::Text(text),
        }
    }

    /// The key as the program sees it.
    pub(super) fn text(&self) -> Text {
        match self {
            Key::Int(n) => Text::from(n.to_string()),
            Key::Text(text) => text.clone(),
        }
    }
}

impl From<&str> for Key {
    /// @param text: a key as the program has it.
    fn from(text: &str) -> Self {
        whole(text).map_or_else(|| Key::Text(Text::from(text)), Key::Int)
    }
}

/// How the elements with a whole number for a key are found.
#[derive(Debug)]
enum Ints {
    /// Slot `i` was made for the key `first + i`, and there is no other element.
    InOrder {
        first: i64,
    },
    Table(HashMap<i64, usize, RandomState>),
}

/// An array.
#[derive(Debug)]
pub(super) struct Array {
    ints: Ints,
    texts: HashMap<Text, usize, RandomState>,
    /// The elements in the order they were added; an empty slot is one that was deleted.
    slots: Vec<Option<(Key, Value)>>,
    live: usize,
}

impl Default for Array {
    fn default() -> Self {
        Array { ints: Ints::InOrder { first: 0 }, texts: HashMap::default(), slots: Vec::new(), live: 0 }
    }
}

impl Array {
    pub(super) fn len(&self) -> usize {
        self.live
    }

    /// Where the element is, if there is one.
    /// @param key: its key.
    fn find(&self, key: KeyRef<'_>) -> Option<usize> {
        match (key, &self.ints) {
            (KeyRef::Int(n), Ints::InOrder { first }) => {
                let i = usize::try_from(n.checked_sub(*first)?).ok()?;
                self.slots.get(i)?.is_some().then_some(i)
            }
            (KeyRef::Int(n), Ints::Table(table)) => table.get(&n).copied(),
            (KeyRef::Text(text), _) => self.texts.get(text).copied(),
        }
    }

    /// Adds an element that is not there yet; returns where it is.
    /// @param key: its key. @param value: what it holds.
    fn add(&mut self, key: Key, value: Value) -> usize {
        let at = self.slots.len();
        if let Ints::InOrder { first } = &mut self.ints {
            let next = match key {
                Key::Int(n) if at == 0 => {
                    *first = n;
                    true
                }
                Key::Int(n) => first.checked_add(at as i64) == Some(n),
                Key::Text(_) => false,
            };
            if !next {
                let made = self.slots.iter().enumerate().filter_map(|(i, slot)| match slot {
                    Some((Key::Int(n), _)) => Some((*n, i)),
                    _ => None,
                });
                self.ints = Ints::Table(made.collect());
            }
        }
        match (&key, &mut self.ints) {
            (Key::Int(n), Ints::Table(table)) => drop(table.insert(*n, at)),
            (Key::Int(_), Ints::InOrder { .. }) => {}
            (Key::Text(text), _) => drop(self.texts.insert(text.clone(), at)),
        }
        self.slots.push(Some((key, value)));
        self.live += 1;
        at
    }

    /// Where the element is, made (untyped) if it is not there: a reference makes it.
    /// @param key: its key.
    pub(super) fn slot(&mut self, key: KeyRef<'_>) -> usize {
        self.find(key).unwrap_or_else(|| {
            let key = match key {
                KeyRef::Int(n) => Key::Int(n),
                KeyRef::Text(text) => Key::Text(Text::from(text)),
            };
            self.add(key, Value::Uninit)
        })
    }

    /// The element in a slot that [`Self::slot`] gave; it stands until an element is taken out.
    /// @param at: the slot.
    #[inline]
    fn element(&self, at: usize) -> &(Key, Value) {
        self.slots[at].as_ref().expect("a slot is asked for while its element is there")
    }

    /// What such a slot holds. @param at: the slot.
    #[inline]
    pub(super) fn at(&self, at: usize) -> &Value {
        &self.element(at).1
    }

    /// [`Self::at`], to be changed. @param at: the slot.
    #[inline]
    pub(super) fn at_mut(&mut self, at: usize) -> &mut Value {
        &mut self.slots[at].as_mut().expect("a slot is asked for while its element is there").1
    }

    /// The key of such a slot. @param at: the slot.
    pub(super) fn key(&self, at: usize) -> &Key {
        &self.element(at).0
    }

    /// @param key: an element's key, as text.
    pub(super) fn get(&self, key: &str) -> Option<&Value> {
        self.find(KeyRef::of(key)).and_then(|i| self.slots[i].as_ref()).map(|(_, value)| value)
    }

    /// @param key: an element's key.
    pub(super) fn contains(&self, key: KeyRef<'_>) -> bool {
        self.find(key).is_some()
    }

    /// @param key: an element's key. @param value: what it holds from now on.
    pub(super) fn set(&mut self, key: impl Into<Key>, value: Value) {
        let key = key.into();
        match self.find(key.as_ref()) {
            Some(i) => *self.at_mut(i) = value,
            None => drop(self.add(key, value)),
        }
    }

    /// Takes an element out, and closes the gaps once most slots are empty.
    /// @param key: its key.
    pub(super) fn remove(&mut self, key: KeyRef<'_>) {
        let Some(i) = self.find(key) else { return };
        match (key, &mut self.ints) {
            (KeyRef::Int(n), Ints::Table(table)) => drop(table.remove(&n)),
            (KeyRef::Int(_), Ints::InOrder { .. }) => {}
            (KeyRef::Text(text), _) => drop(self.texts.remove(text)),
        }
        self.slots[i] = None;
        self.live -= 1;
        if self.live == 0 {
            self.clear();
        } else if self.slots.len() > 32 && self.slots.len() > 2 * self.live {
            let slots = std::mem::take(&mut self.slots);
            self.clear();
            for (key, value) in slots.into_iter().flatten() {
                self.add(key, value);
            }
        }
    }

    pub(super) fn clear(&mut self) {
        self.ints = Ints::InOrder { first: 0 };
        self.texts.clear();
        self.slots.clear();
        self.live = 0;
    }

    pub(super) fn keys(&self) -> impl Iterator<Item = &Key> {
        self.slots.iter().flatten().map(|(key, _)| key)
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &Value> {
        self.slots.iter().flatten().map(|(_, value)| value)
    }

    /// Makes the array `1`, `2`, ... of `values`, as `split` and `asort` fill theirs.
    /// @param values: its elements.
    pub(super) fn fill(&mut self, values: impl Iterator<Item = Value>) {
        let mut filling = self.refill();
        for value in values {
            filling.push(value);
        }
    }

    /// Starts to make the array `1`, `2`, ... anew. Elements that already are such are written over where they lie: a program that splits
    /// every record does nothing else to its array.
    pub(super) fn refill(&mut self) -> Filling<'_> {
        if !matches!(self.ints, Ints::InOrder { first: 1 }) || !self.texts.is_empty() || self.live != self.slots.len() {
            self.clear();
            self.ints = Ints::InOrder { first: 1 };
        }
        Filling { array: self, count: 0 }
    }
}

/// An array being filled, from [`Array::refill`]; it is whole once this is dropped.
pub(super) struct Filling<'a> {
    array: &'a mut Array,
    count: usize,
}

impl Filling<'_> {
    /// Adds the next element. @param value: it. @returns how many there are.
    #[inline]
    pub(super) fn push(&mut self, value: Value) -> usize {
        if let Some(Some((_, held))) = self.array.slots.get_mut(self.count) {
            *held = value;
        } else {
            self.array.slots.push(Some((Key::Int(self.count as i64 + 1), value)));
        }
        self.count += 1;
        self.count
    }
}

impl Drop for Filling<'_> {
    /// Takes away the elements of before that were not written over.
    fn drop(&mut self) {
        self.array.slots.truncate(self.count);
        self.array.live = self.count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A model that does the same slowly: the elements in order, each with its key's text.
    #[derive(Default)]
    struct Model(Vec<(String, f64)>);

    impl Model {
        /// Sets an element.
        /// @param key: the element; @param n: its value.
        fn set(&mut self, key: &str, n: f64) {
            match self.0.iter_mut().find(|(k, _)| k == key) {
                Some(found) => found.1 = n,
                None => self.0.push((key.to_owned(), n)),
            }
        }
    }

    /// The array's elements as the model has them.
    /// @param array: it.
    fn told(array: &Array) -> Vec<(String, f64)> {
        array.keys().zip(array.values()).map(|(k, v)| (k.text().to_string(), v.num())).collect()
    }

    #[test]
    fn a_whole_number_is_one_key_however_it_is_given() {
        let same = [("7", 7.0), ("-12", -12.0), ("0", 0.0), ("4503599627370496", 4_503_599_627_370_496.0)];
        for (text, n) in same {
            assert!(matches!(KeyRef::of(text), KeyRef::Int(_)), "{text}");
            assert_eq!(Key::from(text), Key::of_number(n, "%.6g"), "{text}");
            assert_eq!(&*Key::of_number(n, "%.6g").text(), text);
        }
        for text in ["", "-", "007", "+7", "-0", "00", "7 ", " 7", "7.0", "1e3", "1234567890123456789", "é", "x"] {
            assert!(matches!(KeyRef::of(text), KeyRef::Text(_)), "{text}");
        }
        assert_eq!(&*Key::of_number(-0.0, "%.6g").text(), "-0");
        assert_eq!(&*Key::of_number(0.1, "%.6g").text(), "0.1");
        assert_eq!(&*Key::of_number(1e300, "%.6g").text(), num_to_str(1e300, "%.6g"));
        assert_eq!(&*Key::of_number(f64::NAN, "%.6g").text(), num_to_str(f64::NAN, "%.6g"));
        assert_eq!(Key::of_number(3.0, "%d"), Key::Int(3));
        assert_eq!(Key::of_number(3.7, "%d"), Key::Int(3));
    }

    #[test]
    fn elements_stay_in_the_order_they_were_added() {
        let keys = ["1", "2", "3", "x", "4", "-1", "01", "9", "10", "1 1", "2.5", "11", "12", "5", "6"];
        let mut seed = 7u32;
        // @param below: what the number stays below.
        let mut turn = |below: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) % below
        };
        for round in 0..300 {
            let (mut array, mut model) = (Array::default(), Model::default());
            for step in 0..200 {
                let i = if round % 3 == 0 { step % keys.len() } else { turn(keys.len() as u32) as usize };
                let key = if round % 3 == 1 { (step / 2).to_string() } else { keys[i].to_owned() };
                match turn(5) {
                    0 => {
                        array.remove(KeyRef::of(&key));
                        model.0.retain(|(k, _)| *k != key);
                    }
                    1 => {
                        let at = array.slot(KeyRef::of(&key));
                        assert_eq!(&*array.key(at).text(), key);
                        *array.at_mut(at) = Value::Num(step as f64);
                        model.set(&key, step as f64);
                    }
                    _ => {
                        array.set(key.as_str(), Value::Num(step as f64));
                        model.set(&key, step as f64);
                    }
                }
                assert_eq!(array.len(), model.0.len());
                assert_eq!(array.contains(KeyRef::of(&key)), model.0.iter().any(|(k, _)| *k == key));
                assert_eq!(array.get(&key).map(Value::num), model.0.iter().find(|(k, _)| *k == key).map(|(_, n)| *n));
            }
            assert_eq!(told(&array), model.0);
        }
    }

    /// Fills arrays of every kind anew, with fewer elements than before and with more, and goes on with them.
    #[test]
    fn an_array_filled_anew_holds_only_what_it_was_given() {
        let kinds: [&[&str]; 6] = [&[], &["1", "2", "3"], &["1", "2", "3", "4", "5"], &["2", "3"], &["1", "x"], &["3", "1", "2"]];
        for keys in kinds {
            for taken in [None, Some("1"), Some("3")] {
                for count in [0, 1, 3, 7] {
                    let mut array = Array::default();
                    for key in keys {
                        array.set(*key, Value::str("old"));
                    }
                    if let Some(key) = taken {
                        array.remove(KeyRef::of(key));
                    }
                    let mut filling = array.refill();
                    for n in 1..=count {
                        assert_eq!(filling.push(Value::Num(n as f64)), n);
                    }
                    drop(filling);
                    let mut want: Vec<(String, f64)> = (1..=count).map(|n| (n.to_string(), n as f64)).collect();
                    assert_eq!(told(&array), want, "{keys:?} without {taken:?}, then {count}");
                    array.set(Key::Int(count as i64 + 1), Value::Num(-1.0));
                    array.set("x", Value::Num(-2.0));
                    want.extend([((count + 1).to_string(), -1.0), ("x".to_owned(), -2.0)]);
                    assert_eq!(told(&array), want, "{keys:?} without {taken:?}, then {count} and two");
                    assert_eq!(array.len(), count + 2);
                }
            }
        }
    }

    #[test]
    fn a_filled_array_goes_on_as_any_other() {
        let mut array = Array::default();
        array.set("x", Value::Num(0.0));
        array.fill([5.0, 6.0, 7.0].into_iter().map(Value::Num));
        array.set(Key::Int(4), Value::Num(8.0));
        array.set(Key::Int(2), Value::Num(9.0));
        array.set("x", Value::Num(1.0));
        let want = [("1", 5.0), ("2", 9.0), ("3", 7.0), ("4", 8.0), ("x", 1.0)];
        assert_eq!(told(&array), want.map(|(k, n)| (k.to_owned(), n)));
    }
}
