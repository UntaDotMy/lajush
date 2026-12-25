//! What a program gets of the shell's variables: made once, for all programs that start until a
//! variable among them changes.

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::rawbytes;

/// The last number given to a change of what programs get.
static CHANGES: AtomicU64 = AtomicU64::new(0);

/// How often a variable that programs didn't get became one that they do.
static EXPORTS: AtomicU64 = AtomicU64::new(0);

/// Returns a number that stands for one change, of all the shells of this process.
pub(crate) fn next_change() -> u64 {
    CHANGES.fetch_add(1, Ordering::Relaxed) + 1
}

/// Notes that a variable has become one that programs get.
pub(crate) fn note_export() {
    EXPORTS.fetch_add(1, Ordering::Relaxed);
}

/// Returns how often that was noted.
pub(crate) fn exports() -> u64 {
    EXPORTS.load(Ordering::Relaxed)
}

/// A variable as programs get it.
#[derive(Clone, Copy, Debug)]
struct Place {
    /// Where its name starts.
    start: usize,
    /// Where its name ends. A `=`, the value and a NUL follow.
    name_end: usize,
    /// Where the value ends.
    end: usize,
}

/// Some variables, one after the other.
#[derive(Clone, Debug, Default)]
struct Block {
    text: Vec<u8>,
    places: Vec<Place>,
}

impl Block {
    /// Adds a variable.
    ///
    /// # Arguments
    ///
    /// * `name` - Its name.
    /// * `value` - Its value.
    fn push(&mut self, name: &[u8], value: &[u8]) {
        let start = self.text.len();
        self.text.extend_from_slice(name);
        let name_end = self.text.len();
        self.text.push(b'=');
        self.text.extend_from_slice(value);
        let end = self.text.len();
        self.text.push(0);
        self.places.push(Place {
            start,
            name_end,
            end,
        });
    }

    fn name(&self, place: Place) -> &[u8] {
        &self.text[place.start..place.name_end]
    }

    fn value(&self, place: Place) -> &[u8] {
        &self.text[place.name_end + 1..place.end]
    }

    /// Returns whether a name or a value has a NUL in it, which no program can be given.
    fn holds_nul(&self) -> bool {
        self.places
            .iter()
            .any(|place| self.text[place.start..place.end].contains(&0))
    }
}

/// The variables that programs get, in the order of their names.
#[derive(Debug, Default)]
pub(crate) struct Common {
    block: Block,
    holds_nul: bool,
    /// The names of others, whose values are computed each time.
    computed: Vec<String>,
}

impl Common {
    /// Makes them ready.
    ///
    /// # Arguments
    ///
    /// * `variables` - Their names and values, each name once.
    /// * `computed` - The names of those whose values are computed each time.
    pub(crate) fn new<'a>(
        variables: impl Iterator<Item = (&'a str, &'a str)>,
        computed: Vec<String>,
    ) -> Self {
        let mut variables: Vec<_> = variables
            .map(|(name, value)| (rawbytes::encode(name), rawbytes::encode(value)))
            .collect();
        variables.sort_unstable();
        let mut block = Block::default();
        for (name, value) in variables {
            block.push(&name, &value);
        }
        let holds_nul = block.holds_nul();
        Self {
            block,
            holds_nul,
            computed,
        }
    }

    /// Returns the names of the variables that aren't here, for their values are computed.
    pub(crate) fn computed(&self) -> &[String] {
        &self.computed
    }
}

/// What is known of the variables that programs get, and since when.
#[derive(Debug)]
struct Known {
    /// The changes it's from.
    since: Vec<u64>,
    common: Arc<Common>,
}

/// The variables that programs get, as they were made last. A shell and its subshells keep one
/// together, for most of them hand on the same.
#[derive(Clone, Debug, Default)]
pub(crate) struct Kept(Arc<Mutex<Option<Known>>>);

impl Kept {
    /// Returns the variables that programs get.
    ///
    /// # Arguments
    ///
    /// * `changes` - The changes so far: any other list means that something has changed.
    /// * `make` - Makes them, if they aren't there or something has changed.
    pub(crate) fn get(
        &self,
        changes: impl Iterator<Item = u64> + Clone,
        make: impl FnOnce() -> Common,
    ) -> Arc<Common> {
        let is_same = |known: &&Known| changes.clone().eq(known.since.iter().copied());
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = kept.as_ref().filter(is_same) {
            return Arc::clone(&known.common);
        }
        let common = Arc::new(make());
        *kept = Some(Known {
            since: changes.collect(),
            common: Arc::clone(&common),
        });
        common
    }
}

/// The environment that a program starts with.
#[derive(Clone, Debug, Default)]
pub struct Handed {
    /// What it has in common with other programs.
    common: Arc<Common>,
    /// Which of these it does not get, by their place.
    left_out: Vec<usize>,
    /// What only it gets.
    own: Block,
}

impl Handed {
    /// Returns an environment of what all programs get.
    ///
    /// # Arguments
    ///
    /// * `common` - That.
    pub(crate) const fn new(common: Arc<Common>) -> Self {
        Self {
            common,
            left_out: vec![],
            own: Block {
                text: vec![],
                places: vec![],
            },
        }
    }

    /// Takes a variable out.
    ///
    /// # Arguments
    ///
    /// * `name` - Its name.
    pub fn remove(&mut self, name: &str) {
        let name = &*rawbytes::encode(name);
        let block = &self.common.block;
        let place = block
            .places
            .binary_search_by_key(&name, |place| block.name(*place));
        if let Ok(place) = place
            && !self.left_out.contains(&place)
        {
            self.left_out.push(place);
        }
        let own = std::mem::take(&mut self.own);
        for place in &own.places {
            if own.name(*place) != name {
                self.own.push(own.name(*place), own.value(*place));
            }
        }
    }

    /// Sets a variable.
    ///
    /// # Arguments
    ///
    /// * `name` - Its name.
    /// * `value` - Its value.
    pub fn set(&mut self, name: &str, value: &str) {
        self.remove(name);
        self.own
            .push(&rawbytes::encode(name), &rawbytes::encode(value));
    }

    /// Returns the variables: their names and values, as the system has them.
    pub fn iter(&self) -> impl Iterator<Item = (Cow<'_, OsStr>, Cow<'_, OsStr>)> {
        self.all()
            .map(|(name, value)| (os_text(name), os_text(value)))
    }

    /// Returns the variables: their names and values, as the shell has them.
    pub(crate) fn texts(&self) -> impl Iterator<Item = (String, String)> + '_ {
        self.all()
            .map(|(name, value)| (rawbytes::decode(name), rawbytes::decode(value)))
    }

    /// Returns the names and values of the variables.
    fn all(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        let common = &self.common.block;
        let own = self.own.places.iter().map(|place| (&self.own, *place));
        self.given()
            .map(move |place| (common, place))
            .chain(own)
            .map(|(block, place)| (block.name(place), block.value(place)))
    }

    /// Returns the places of what it gets of that which all programs get.
    fn given(&self) -> impl Iterator<Item = Place> + '_ {
        let places = self.common.block.places.iter().enumerate();
        places
            .filter(|(index, _)| self.left_out.is_empty() || !self.left_out.contains(index))
            .map(|(_, place)| *place)
    }

    /// Returns the list of variables that `execve` takes, with a null pointer at its end. It
    /// points into this.
    #[cfg(target_os = "linux")]
    pub(crate) fn pointers(&self) -> io::Result<Vec<*const libc::c_char>> {
        self.check()?;
        let common = self.common.block.text.as_slice();
        let own = self.own.text.as_slice();
        let given = self.given().map(|place| &common[place.start..]);
        let added = self.own.places.iter().map(|place| &own[place.start..]);
        let texts = given.chain(added).map(|text| text.as_ptr().cast());
        Ok(texts.chain([std::ptr::null()]).collect())
    }

    /// Returns an error if a program can't be given this.
    pub(crate) fn check(&self) -> io::Result<()> {
        if self.common.holds_nul || self.own.holds_nul() {
            let problem = "nul byte found in provided data";
            return Err(io::Error::new(io::ErrorKind::InvalidInput, problem));
        }
        Ok(())
    }
}

impl FromIterator<(OsString, OsString)> for Handed {
    fn from_iter<I: IntoIterator<Item = (OsString, OsString)>>(variables: I) -> Self {
        let mut handed = Self::default();
        for (name, value) in variables {
            handed.set(&rawbytes::from_os(name), &rawbytes::from_os(value));
        }
        handed
    }
}

/// Returns some bytes as the system has them. Where that takes only characters, a byte that is
/// part of none becomes one that says so.
fn os_text(bytes: &[u8]) -> Cow<'_, OsStr> {
    #[cfg(unix)]
    return Cow::Borrowed(std::os::unix::ffi::OsStrExt::from_bytes(bytes));
    #[cfg(not(unix))]
    match String::from_utf8_lossy(bytes) {
        Cow::Borrowed(text) => Cow::Borrowed(OsStr::new(text)),
        Cow::Owned(text) => Cow::Owned(text.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(handed: &Handed) -> Vec<String> {
        let text = |text: Cow<'_, OsStr>| text.to_string_lossy().into_owned();
        handed
            .iter()
            .map(|(name, value)| format!("{}={}", text(name), text(value)))
            .collect()
    }

    fn common(variables: &[(&str, &str)]) -> Common {
        Common::new(variables.iter().copied(), vec![])
    }

    #[test]
    fn a_program_gets_its_own_in_place_of_the_common_ones() {
        let common = Arc::new(common(&[("B", "2"), ("A", "1"), ("AB", "")]));
        let mut handed = Handed::new(Arc::clone(&common));
        assert_eq!(texts(&handed), ["A=1", "AB=", "B=2"]);
        handed.set("A", "x=y");
        handed.set("C", "3");
        handed.set("A", "5");
        handed.remove("B");
        handed.remove("D");
        assert_eq!(texts(&handed), ["AB=", "C=3", "A=5"]);
        assert_eq!(texts(&Handed::new(common)), ["A=1", "AB=", "B=2"]);
    }

    #[test]
    fn they_are_made_anew_only_after_a_change() {
        let kept = Kept::default();
        let of_a_subshell = kept.clone();
        let since = [next_change(), next_change()];
        let make = || common(&[("A", "1")]);
        let first = kept.get(since.into_iter(), make);
        let again = of_a_subshell.get(since.into_iter(), make);
        assert!(Arc::ptr_eq(&first, &again));
        let changed = kept.get([since[0], next_change()].into_iter(), make);
        assert!(!Arc::ptr_eq(&first, &changed));
    }

    #[test]
    fn the_shell_gets_every_byte_back() {
        let value = rawbytes::decode(b"a\x80");
        let mut handed = Handed::new(Arc::new(common(&[("A", value.as_str())])));
        handed.set("B", &value);
        let own = |name: &str| (name.to_owned(), value.clone());
        assert_eq!(handed.texts().collect::<Vec<_>>(), [own("A"), own("B")]);
    }

    #[test]
    fn a_nul_is_refused() {
        let mut handed = Handed::new(Arc::new(common(&[("A", "1")])));
        assert!(handed.check().is_ok());
        handed.set("B", "a\0b");
        let error = handed.check().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        let common = Arc::new(common(&[("A", "\0")]));
        assert!(Handed::new(common).check().is_err());
    }
}
