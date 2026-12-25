//! The builtins registered with a shell.

use std::collections::HashSet;

use super::Registration;
use crate::env::NameMap;
use crate::extensions;
use crate::shared::Shared;

/// Builtins with their names.
pub type Named<SE> = [(&'static str, Registration<SE>)];

/// The places of a [`Table`], a power of two and several times as many as it has builtins.
const PLACES: usize = 1 << 10;

/// Builtins by name that a shell can start with at once, as all about them is worked out while
/// the program is compiled: see [`crate::ShellBuilder::builtin_table`].
pub struct Table<SE: extensions::ShellExtensions> {
    lists: &'static [&'static Named<SE>],
    /// Where each builtin is: the number of its list, and its own in there from 1 on.
    places: [(u8, u8); PLACES],
}

impl<SE: extensions::ShellExtensions> Table<SE> {
    /// Returns the table of the builtins in some lists. Of those with the same name, it has the
    /// first.
    ///
    /// # Arguments
    ///
    /// * `lists` - The lists, each with fewer than 256 builtins.
    ///
    /// # Panics
    ///
    /// If a list is longer, or there are more than 256 of them. In a `static` that is an error of
    /// the compiler's.
    #[must_use]
    pub const fn of(lists: &'static [&'static Named<SE>]) -> Self {
        let mut places = [(0, 0); PLACES];
        let mut list = 0;
        while list < lists.len() {
            let mut at = 0;
            while at < lists[list].len() {
                let name = lists[list][at].0;
                at += 1;
                let place = Self::place(lists, &places, name);
                if places[place].1 == 0 {
                    assert!(list < 256 && at < 256, "a list is too long");
                    #[expect(clippy::cast_possible_truncation, reason = "it's been looked at")]
                    let found = (list as u8, at as u8);
                    places[place] = found;
                }
            }
            list += 1;
        }
        Self { lists, places }
    }

    /// Returns the place that a name has, or that it would get.
    ///
    /// # Arguments
    ///
    /// * `lists` - The lists of builtins.
    /// * `places` - Where they are.
    /// * `name` - The name.
    const fn place(lists: &[&Named<SE>], places: &[(u8, u8); PLACES], name: &str) -> usize {
        let name = name.as_bytes();
        let mut place = 0;
        let mut at = 0;
        while at < name.len() {
            place = (place * 31 + name[at] as usize) % PLACES;
            at += 1;
        }
        while let (list, number @ 1..) = places[place]
            && !is_same(lists[list as usize][number as usize - 1].0.as_bytes(), name)
        {
            place = (place + 1) % PLACES;
        }
        place
    }

    /// Returns whether there is a builtin of a name.
    ///
    /// # Arguments
    ///
    /// * `name` - The name.
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Returns the builtin of a name, if there is one.
    ///
    /// # Arguments
    ///
    /// * `name` - The name.
    fn get(&self, name: &str) -> Option<&'static Registration<SE>> {
        let (list, number) = self.places[Self::place(self.lists, &self.places, name)];
        let at = usize::from(number).checked_sub(1)?;
        let (_, registration) = self.lists.get(usize::from(list))?.get(at)?;
        Some(registration)
    }
}

/// Returns whether two names are the same.
///
/// # Arguments
///
/// * `one` - The one.
/// * `other` - The other.
const fn is_same(one: &[u8], other: &[u8]) -> bool {
    if one.len() != other.len() {
        return false;
    }
    let mut at = 0;
    while at < one.len() {
        if one[at] != other[at] {
            return false;
        }
        at += 1;
    }
    true
}

/// The builtins registered with a shell, by name; see
/// [`Shell::builtins`](crate::Shell::builtins) and
/// [`Shell::builtins_mut`](crate::Shell::builtins_mut).
///
/// How it stores them is private, so that can change without breaking
/// anyone. A clone (as a subshell's) is independent of the registry it was
/// cloned from: registering, enabling or disabling a builtin in one doesn't
/// change the other.
#[derive(Clone)]
pub struct Registry<SE: extensions::ShellExtensions> {
    /// Those the shell started with.
    table: Option<&'static Table<SE>>,
    /// Those registered or changed since, which go before.
    registrations: Shared<NameMap<Registration<SE>>>,
}

impl<SE: extensions::ShellExtensions> Default for Registry<SE> {
    fn default() -> Self {
        Self {
            table: None,
            registrations: NameMap::default().into(),
        }
    }
}

impl<SE: extensions::ShellExtensions> Registry<SE> {
    /// Returns a registry that starts with the builtins of a table.
    ///
    /// # Arguments
    ///
    /// * `table` - The table.
    #[must_use]
    pub fn of(table: &'static Table<SE>) -> Self {
        Self {
            table: Some(table),
            ..Self::default()
        }
    }

    /// Returns the builtin registered under `name`, if any. It may be disabled
    /// (see [`Registration::is_enabled`]).
    ///
    /// # Arguments
    ///
    /// * `name` - The builtin's name.
    pub fn get(&self, name: &str) -> Option<&Registration<SE>> {
        let changed = (!self.registrations.is_empty()).then(|| self.registrations.get(name));
        changed
            .flatten()
            .or_else(|| self.table.and_then(|table| table.get(name)))
    }

    /// Returns the builtin registered under `name`, if any, to change it (to
    /// enable or disable it, say).
    ///
    /// # Arguments
    ///
    /// * `name` - The builtin's name.
    pub fn get_mut(&mut self, name: &str) -> Option<&mut Registration<SE>> {
        if !self.registrations.contains_key(name) {
            let registration = *self.table?.get(name)?;
            self.registrations.insert(name.into(), registration);
        }
        self.registrations.get_mut(name)
    }

    /// Registers a builtin under `name`, replacing any registered under it.
    ///
    /// The registration replaced is gone with all it said about the builtin:
    /// a special builtin replaced by a registration made without
    /// [`Registration::special`] is no longer special.
    ///
    /// # Arguments
    ///
    /// * `name` - The builtin's name.
    /// * `registration` - The builtin's registration.
    pub fn register(&mut self, name: impl Into<String>, registration: Registration<SE>) {
        self.registrations.insert(name.into().into(), registration);
    }

    /// Registers a builtin under `name` unless one is registered under it
    /// already, which is left as it is.
    ///
    /// # Arguments
    ///
    /// * `name` - The builtin's name.
    /// * `registration` - The builtin's registration.
    pub fn register_if_absent(&mut self, name: impl Into<String>, registration: Registration<SE>) {
        let name = name.into();
        if self.get(&name).is_none() {
            self.registrations.insert(name.into(), registration);
        }
    }

    /// Returns the registered builtins with their names, enabled or not, in
    /// order of name (by byte value, so `.`, `:` and `[` come before letters).
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Registration<SE>)> {
        // Stored unordered, for fast lookup by name; listing them is rare
        // enough that sorting each time costs nothing that matters.
        let changed = self.registrations.iter();
        let mut entries: Vec<_> = changed.map(|(name, of)| (&**name, of)).collect();
        let mut names: HashSet<&str> = entries.iter().map(|&(name, _)| name).collect();
        let lists = self.table.map_or(&[][..], |table| table.lists);
        for (name, registration) in lists.iter().copied().flatten() {
            if names.insert(name) {
                entries.push((name, registration));
            }
        }
        entries.sort_unstable_by_key(|(name, _)| *name);
        entries.into_iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins::{
        Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError,
    };
    use crate::{ExecutionContext, ExecutionResult, extensions::DefaultShellExtensions};

    /// A builtin that does nothing; registrations of it differ only in what
    /// they say about it.
    struct Nothing;

    impl ParseArgs for Nothing {
        fn content(
            name: &str,
            _content_type: ContentType,
            _options: &ContentOptions,
        ) -> Result<String, crate::Error> {
            Ok(format!("{name}\n"))
        }

        fn parse(_invocation: Invocation<'_>) -> Result<Self, UsageError> {
            Ok(Self)
        }
    }

    impl<SE: extensions::ShellExtensions> Builtin<SE> for Nothing {
        type Error = crate::Error;

        #[allow(
            clippy::unused_async_trait_impl,
            reason = "the trait's method is async; this one has nothing to wait for"
        )]
        async fn execute(
            self,
            _context: ExecutionContext<'_, SE>,
        ) -> Result<ExecutionResult, Self::Error> {
            Ok(ExecutionResult::success())
        }
    }

    type TestRegistry = Registry<DefaultShellExtensions>;

    fn plain() -> Registration<DefaultShellExtensions> {
        Registration::of::<Nothing>()
    }

    fn special() -> Registration<DefaultShellExtensions> {
        Registration::of::<Nothing>().special()
    }

    fn names(registry: &TestRegistry) -> Vec<&str> {
        registry.iter().map(|(name, _)| name).collect()
    }

    static TABLE: Table<DefaultShellExtensions> = Table::of(&[
        &[
            ("x", Registration::of::<Nothing>().special()),
            ("y", Registration::of::<Nothing>()),
        ],
        &[
            ("[", Registration::of::<Nothing>()),
            ("x", Registration::of::<Nothing>()),
        ],
    ]);

    #[test]
    fn a_table_has_the_first_of_each_name() {
        let registry = Registry::of(&TABLE);
        assert_eq!(names(&registry), ["[", "x", "y"]);
        assert!(registry.get("x").is_some_and(Registration::is_special));
        assert!(registry.get("y").is_some_and(|r| !r.is_special()));
        for name in ["", "X", "xy", "]"] {
            assert!(registry.get(name).is_none(), "{name}");
        }
    }

    #[test]
    fn what_a_table_has_changes_for_one_shell_alone() {
        let mut registry = Registry::of(&TABLE);
        let before = registry.clone();
        registry.register_if_absent("x", plain());
        assert!(registry.get("x").is_some_and(Registration::is_special));
        registry
            .get_mut("x")
            .into_iter()
            .for_each(|r| r.set_enabled(false));
        registry.register("y", special());
        registry.register("z", plain());
        assert!(registry.get_mut("w").is_none());

        assert_eq!(names(&registry), ["[", "x", "y", "z"]);
        assert!(registry.get("x").is_some_and(|r| !r.is_enabled()));
        assert!(
            registry
                .iter()
                .all(|(name, r)| r.is_enabled() || name == "x")
        );
        assert!(registry.get("y").is_some_and(Registration::is_special));
        assert!(before.get("x").is_some_and(Registration::is_enabled));
        assert!(before.get("y").is_some_and(|r| !r.is_special()));
        assert!(before.get("z").is_none());
    }

    #[test]
    fn a_table_with_many_names_finds_each() {
        const NAMES: [&str; 200] = {
            const LETTERS: &str = "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz";
            let mut names = [""; 200];
            let mut at = 0;
            while at < names.len() {
                let (_, rest) = LETTERS.split_at(at % 26);
                (names[at], _) = rest.split_at(1 + at / 26);
                at += 1;
            }
            names
        };
        static LIST: [(&str, Registration<DefaultShellExtensions>); 200] = {
            let mut list = [("", Registration::of::<Nothing>()); 200];
            let mut at = 0;
            while at < list.len() {
                list[at].0 = NAMES[at];
                at += 1;
            }
            list
        };
        static MANY: Table<DefaultShellExtensions> = Table::of(&[&LIST]);
        let registry = Registry::of(&MANY);
        for name in NAMES {
            assert!(registry.get(name).is_some(), "{name}");
        }
        assert_eq!(registry.iter().count(), NAMES.len());
        assert!(registry.get("abcdefghij").is_none());
    }

    #[test]
    fn an_empty_registry_finds_nothing() {
        let mut registry = TestRegistry::default();
        assert!(registry.get("x").is_none());
        assert!(registry.get_mut("x").is_none());
        assert_eq!(registry.iter().count(), 0);
    }

    #[test]
    fn a_registered_builtin_is_found_by_its_name_alone() {
        let mut registry = TestRegistry::default();
        registry.register("x", special());
        assert!(registry.get("x").is_some_and(Registration::is_special));
        assert!(registry.get("X").is_none());
        assert!(registry.get("x ").is_none());
    }

    #[test]
    fn register_replaces_what_was_registered() {
        let mut registry = TestRegistry::default();
        registry.register("x", special());
        registry.register("x", plain());
        assert!(registry.get("x").is_some_and(|r| !r.is_special()));
        assert_eq!(names(&registry), ["x"]);
    }

    #[test]
    fn register_if_absent_keeps_what_was_registered() {
        let mut registry = TestRegistry::default();
        registry.register_if_absent("x", special());
        assert!(registry.get("x").is_some_and(Registration::is_special));

        registry.register_if_absent("x", plain());
        assert!(registry.get("x").is_some_and(Registration::is_special));
        assert_eq!(names(&registry), ["x"]);
    }

    #[test]
    fn a_builtin_is_disabled_and_enabled_through_its_registration() {
        let mut registry = TestRegistry::default();
        registry.register("x", plain());
        registry.register("y", plain());

        registry
            .get_mut("x")
            .into_iter()
            .for_each(|r| r.set_enabled(false));
        assert!(registry.get("x").is_some_and(|r| !r.is_enabled()));
        assert!(registry.get("y").is_some_and(Registration::is_enabled));
        // A disabled builtin is still listed.
        assert_eq!(names(&registry), ["x", "y"]);

        registry
            .get_mut("x")
            .into_iter()
            .for_each(|r| r.set_enabled(true));
        assert!(registry.get("x").is_some_and(Registration::is_enabled));
    }

    #[test]
    fn builtins_are_listed_in_order_of_name() {
        let mut registry = TestRegistry::default();
        for name in ["wait", "[", "alias", ":", "echo", ".", "Z", "a"] {
            registry.register(name, plain());
        }
        assert_eq!(
            names(&registry),
            [".", ":", "Z", "[", "a", "alias", "echo", "wait"]
        );
    }

    #[test]
    fn a_clone_changes_independently() {
        let mut registry = TestRegistry::default();
        registry.register("x", plain());

        let mut copy = registry.clone();
        copy.get_mut("x")
            .into_iter()
            .for_each(|r| r.set_enabled(false));
        copy.register("y", plain());

        assert!(registry.get("x").is_some_and(Registration::is_enabled));
        assert_eq!(names(&registry), ["x"]);
        assert_eq!(names(&copy), ["x", "y"]);
    }
}
