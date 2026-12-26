//! The shell's aliases.

use std::collections::HashMap;

use crate::keyed::Keyed;

/// How many buckets bash's table of them has at first.
const BUCKETS: usize = 64;

/// The aliases: what each name stands for.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Aliases {
    texts: HashMap<String, String>,
    /// The names, in the order in which bash has them.
    names: Keyed<()>,
}

impl Default for Aliases {
    fn default() -> Self {
        Self {
            texts: HashMap::default(),
            names: Keyed::with_buckets(BUCKETS),
        }
    }
}

impl std::ops::Deref for Aliases {
    type Target = HashMap<String, String>;

    fn deref(&self) -> &Self::Target {
        &self.texts
    }
}

impl Aliases {
    /// Has a name stand for a text, and returns what it stood for before.
    ///
    /// # Arguments
    ///
    /// * `name` - The name.
    /// * `text` - The text.
    pub fn insert(&mut self, name: String, text: String) -> Option<String> {
        self.names.insert(name.clone(), ());
        self.texts.insert(name, text)
    }

    /// Has a name stand for itself again, and returns what it stood for.
    ///
    /// # Arguments
    ///
    /// * `name` - The name.
    pub fn remove(&mut self, name: &str) -> Option<String> {
        self.names.remove(name);
        self.texts.remove(name)
    }

    /// Takes all aliases back.
    pub fn clear(&mut self) {
        self.names.clear();
        self.texts.clear();
    }

    /// Returns the elements of `BASH_ALIASES`.
    pub(crate) fn to_elements(&self) -> Keyed {
        let mut elements = Keyed::with_buckets(self.names.buckets());
        let texts = self.names.keys().filter_map(|name| {
            let text = self.texts.get(name)?;
            Some((name.clone(), text.clone()))
        });
        elements.extend(texts);
        elements
    }
}
