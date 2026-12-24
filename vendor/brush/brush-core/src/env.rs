//! Implements a shell variable environment.

use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map;
use std::sync::Arc;

use crate::Shell;
use crate::elements::Elements;
use crate::error;
use crate::extensions;
use crate::shared::Shared;
use crate::variables::{self, ShellValue, ShellValueUnsetType, ShellVariable};

/// Represents the policy for looking up variables in a shell environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvironmentLookup {
    /// Look anywhere.
    Anywhere,
    /// Look only in the global scope.
    OnlyInGlobal,
    /// Look only in the innermost scope of the given type (e.g. the current function's
    /// local scope, for [`EnvironmentScope::Local`]).
    OnlyInCurrent(EnvironmentScope),
    /// Look only in local scopes.
    OnlyInLocal,
}

/// Represents a shell environment scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EnvironmentScope {
    /// Scope local to a function instance
    Local,
    /// Globals
    Global,
    /// Transient overrides for a command invocation
    Command,
}

impl std::fmt::Display for EnvironmentScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local => write!(f, "local"),
            Self::Global => write!(f, "global"),
            Self::Command => write!(f, "command"),
        }
    }
}

/// How many name references bash follows, one leading to the next.
const MAX_REFERENCES: usize = 8;

/// Where a name leads once the name references on the way are followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reached<'a> {
    /// To the variable of this name, which need not exist.
    Variable(&'a str),
    /// To an element of an array: the array's name, and the subscript as written.
    Element(&'a str, &'a str),
    /// To a name reference, of this name, that doesn't refer to anything yet.
    Unbound(&'a str),
    /// In a circle, or through too many references, from the one of this name.
    Circular(&'a str),
}

/// Splits a reference to an array's element (`a[1]`) into the array's name and the subscript.
///
/// # Arguments
///
/// * `target` - The text to split.
pub fn split_element(target: &str) -> Option<(&str, &str)> {
    let (array, rest) = target.split_once('[')?;
    let subscript = rest.strip_suffix(']')?;
    (valid_variable_name(array) && !subscript.is_empty()).then_some((array, subscript))
}

/// Returns whether a name reference can refer to the given text: a variable's name, or an
/// array's element.
///
/// # Arguments
///
/// * `target` - The text.
pub fn valid_reference_target(target: &str) -> bool {
    valid_variable_name(target) || split_element(target).is_some()
}

/// A scope that has been taken off the environment for a while.
pub(crate) struct TakenScope((EnvironmentScope, ShellVariableMap));

/// Represents the shell variable environment, composed of a stack of scopes.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ShellEnvironment {
    /// Stack of scopes, with the top of the stack being the current scope.
    scopes: Vec<(EnvironmentScope, ShellVariableMap)>,
    /// Which of them ever had a variable, from the bottom of the stack up. Only these are looked
    /// through: each call of a function has scopes of its own, and most stay empty.
    filled: Vec<usize>,
    /// Whether or not to auto-export variables on creation or modification.
    export_variables_on_modification: bool,
    /// Count of total entries (may include duplicates with shadowed variables).
    entry_count: usize,
    /// Whether [`POSIX_VARIABLE`] was ever here, and so is worth looking for.
    had_posix_variable: bool,
    /// Whether [`NESTING_VARIABLE`] was ever here, and so is worth looking for.
    had_nesting_variable: bool,
    /// Whether [`IGNORED_FILES_VARIABLE`] was ever here, and so is worth looking for.
    had_ignored_files_variable: bool,
    /// Whether this is what a program such as `env` hands on; see
    /// [`ShellEnvironment::of_program`].
    is_of_program: bool,
}

/// The variable a shell is in POSIX mode while it's set.
const POSIX_VARIABLE: &str = "POSIXLY_CORRECT";

/// The variable that says how deeply functions may call each other.
const NESTING_VARIABLE: &str = "FUNCNEST";

/// The variable that names the files that no pattern stands for.
pub(crate) const IGNORED_FILES_VARIABLE: &str = "GLOBIGNORE";

impl Default for ShellEnvironment {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellEnvironment {
    /// Returns a new shell environment.
    pub fn new() -> Self {
        Self {
            scopes: vec![(EnvironmentScope::Global, ShellVariableMap::default())],
            filled: vec![0],
            export_variables_on_modification: false,
            entry_count: 0,
            had_posix_variable: false,
            had_nesting_variable: false,
            had_ignored_files_variable: false,
            is_of_program: false,
        }
    }

    /// Returns a new shell environment that stands for what a program hands on to those that it
    /// starts: `_` is a variable like the others, for only a shell sets it to a program's path.
    pub fn of_program() -> Self {
        Self {
            is_of_program: true,
            ..Self::new()
        }
    }

    /// Whether it's from [`ShellEnvironment::of_program`].
    pub(crate) const fn is_of_program(&self) -> bool {
        self.is_of_program
    }

    /// Returns how many scopes deep the environment is.
    pub(crate) const fn scope_depth(&self) -> usize {
        self.scopes.len()
    }

    /// Whether the variable that asks for POSIX mode is set.
    pub(crate) fn asks_for_posix(&self) -> bool {
        self.had_posix_variable && self.is_set(POSIX_VARIABLE)
    }

    /// Whether the variable that names files to leave out was ever set.
    pub(crate) const fn may_ignore_files(&self) -> bool {
        self.had_ignored_files_variable
    }

    /// Returns how deeply functions may call each other, if the variable for that says so.
    pub(crate) fn most_nested_functions(&self) -> Option<usize> {
        if !self.had_nesting_variable {
            return None;
        }
        let (_, var) = self.get(NESTING_VARIABLE)?;
        let ShellValue::String(value) = var.value() else {
            return None;
        };
        value.trim().parse().ok().filter(|most| *most > 0)
    }

    /// Sets the variable that asks for POSIX mode, or takes it away, after the option.
    /// @param asks: whether the mode is on.
    pub(crate) fn ask_for_posix(&mut self, asks: bool) -> Result<(), error::Error> {
        if asks {
            self.set_global(POSIX_VARIABLE, ShellVariable::new("y"))
        } else {
            self.unset(POSIX_VARIABLE).map(drop)
        }
    }

    /// Pushes a new scope of the given type onto the environment's scope stack.
    ///
    /// # Arguments
    ///
    /// * `scope_type` - The type of scope to push.
    pub fn push_scope(&mut self, scope_type: EnvironmentScope) {
        self.scopes.push((scope_type, ShellVariableMap::default()));
    }

    /// Pops the top-most scope off the environment's scope stack.
    ///
    /// # Arguments
    ///
    /// * `expected_scope_type` - The type of scope that is expected to be atop the stack.
    pub fn pop_scope(&mut self, expected_scope_type: EnvironmentScope) -> Result<(), error::Error> {
        // TODO(env): Should we panic instead on failure? It's effectively a broken invariant.
        // Either way, don't pop a scope that isn't the one expected.
        match self.scopes.last() {
            Some((actual_scope_type, _)) if *actual_scope_type == expected_scope_type => {
                self.scopes.pop();
                self.filled.pop_if(|index| *index == self.scopes.len());
                Ok(())
            }
            Some((actual_scope_type, _)) => Err(error::ErrorKind::UnexpectedScopeType {
                expected: expected_scope_type,
                actual: *actual_scope_type,
            }
            .into()),
            None => Err(error::ErrorKind::MissingScope.into()),
        }
    }

    /// Takes off the scope of a command's own variables, if it's the top-most, to look at the
    /// environment without them; [`Self::put_back`] returns it.
    pub(crate) fn take_command_scope(&mut self) -> Option<TakenScope> {
        let taken = self
            .scopes
            .pop_if(|(scope, _)| *scope == EnvironmentScope::Command)?;
        self.filled.pop_if(|index| *index == self.scopes.len());
        Some(TakenScope(taken))
    }

    /// Has the variables set for a command be the shell's own, exported: those of a special
    /// builtin outlast it in POSIX mode.
    pub(crate) fn keep_command_variables(&mut self) -> Result<(), error::Error> {
        let Some((EnvironmentScope::Command, map)) = self.scopes.last_mut() else {
            return Ok(());
        };
        for (name, var) in std::mem::take(&mut map.variables).into_inner() {
            let (name, var) = (name.to_string(), var.into_inner());
            let ShellValue::String(value) = var.value() else {
                self.add(name, var, EnvironmentScope::Global)?;
                continue;
            };
            self.update_or_add(
                name,
                variables::ShellValueLiteral::Scalar(value.clone()),
                |kept| {
                    kept.export();
                    Ok(())
                },
                EnvironmentLookup::Anywhere,
                EnvironmentScope::Global,
            )?;
        }
        Ok(())
    }

    /// Puts a scope back on top.
    ///
    /// # Arguments
    ///
    /// * `scope` - The scope, from [`Self::take_command_scope`].
    pub(crate) fn put_back(&mut self, scope: TakenScope) {
        self.filled.push(self.scopes.len());
        self.scopes.push(scope.0);
    }

    //
    // Iterators/Getters
    //

    /// Returns the index of the innermost scope of the given type.
    ///
    /// # Arguments
    ///
    /// * `scope` - The type of scope.
    fn innermost(&self, scope: EnvironmentScope) -> Option<usize> {
        if scope == EnvironmentScope::Global {
            // There's only one, at the bottom, and may be many others above it.
            return self.scopes.iter().position(|(t, _)| *t == scope);
        }
        self.scopes.iter().rposition(|(t, _)| *t == scope)
    }

    /// Returns the indices of the scopes with variables that a lookup policy looks in, from the
    /// innermost out.
    ///
    /// # Arguments
    ///
    /// * `lookup_policy` - The policy.
    fn filled_using_policy(
        &self,
        lookup_policy: EnvironmentLookup,
    ) -> impl Iterator<Item = usize> + '_ {
        let only = match lookup_policy {
            EnvironmentLookup::Anywhere | EnvironmentLookup::OnlyInLocal => None,
            EnvironmentLookup::OnlyInGlobal => Some(self.innermost(EnvironmentScope::Global)),
            EnvironmentLookup::OnlyInCurrent(scope) => Some(self.innermost(scope)),
        };
        let filled = if only.is_none() { &*self.filled } else { &[] };
        let locals_only = lookup_policy == EnvironmentLookup::OnlyInLocal;
        let in_all = filled.iter().rev().copied();
        only.flatten().into_iter().chain(
            in_all.filter(move |index| {
                !locals_only || self.scopes[*index].0 == EnvironmentScope::Local
            }),
        )
    }

    /// Returns the index of the scope in which a lookup policy finds a variable.
    ///
    /// # Arguments
    ///
    /// * `name` - The variable's name.
    /// * `lookup_policy` - The policy.
    fn index_of(&self, name: &str, lookup_policy: EnvironmentLookup) -> Option<usize> {
        self.filled_using_policy(lookup_policy)
            .find(|index| self.scopes[*index].1.contains(name))
    }

    /// Returns an iterator over all exported variables defined in the variable.
    pub fn iter_exported(&self) -> impl Iterator<Item = (&str, &ShellVariable)> {
        // We won't actually need to store all entries, but we expect it should be
        // within the same order.
        let mut visible_vars: HashMap<&str, &ShellVariable> =
            HashMap::with_capacity(self.entry_count);

        for index in self.filled.iter().rev() {
            let var_map = &self.scopes[*index].1;
            for (name, var) in var_map.iter().filter(|(_, v)| v.is_exported()) {
                // Only insert the variable if it hasn't been seen yet.
                if let hash_map::Entry::Vacant(entry) = visible_vars.entry(name) {
                    entry.insert(var);
                }
            }
        }

        visible_vars.into_iter()
    }

    /// Returns an iterator over all the variables defined in the environment.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &ShellVariable)> {
        self.iter_using_policy(EnvironmentLookup::Anywhere)
    }

    /// Returns an iterator over all the variables defined in the environment,
    /// using the given lookup policy.
    ///
    /// # Arguments
    ///
    /// * `lookup_policy` - The policy to use when looking up variables.
    pub fn iter_using_policy(
        &self,
        lookup_policy: EnvironmentLookup,
    ) -> impl Iterator<Item = (&str, &ShellVariable)> {
        // We won't actually need to store all entries, but we expect it should be
        // within the same order.
        let mut visible_vars: HashMap<&str, &ShellVariable> =
            HashMap::with_capacity(self.entry_count);

        for index in self.filled_using_policy(lookup_policy) {
            let var_map = &self.scopes[index].1;
            for (name, var) in var_map.iter() {
                // Only insert the variable if it hasn't been seen yet.
                if let hash_map::Entry::Vacant(entry) = visible_vars.entry(name) {
                    entry.insert(var);
                }
            }
        }

        visible_vars.into_iter()
    }

    /// Tries to retrieve an immutable reference to the variable the given name leads to in the
    /// environment, following name references. An array's element isn't a variable.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to retrieve.
    pub fn get<S: AsRef<str>>(&self, name: S) -> Option<(EnvironmentScope, &ShellVariable)> {
        let name = name.as_ref();
        let own = self.get_own(name)?;
        if !own.1.is_treated_as_nameref() {
            return Some(own);
        }

        match self.follow(name) {
            Reached::Variable(target) => self.get_own(target),
            Reached::Circular(name) => self
                .get_own_global(name)
                .map(|var| (EnvironmentScope::Global, var)),
            Reached::Element(..) | Reached::Unbound(_) => None,
        }
    }

    /// Tries to retrieve an immutable reference to the variable with the given name in the
    /// environment. A name reference isn't followed: it is the variable returned.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to retrieve.
    pub fn get_own(&self, name: &str) -> Option<(EnvironmentScope, &ShellVariable)> {
        // Look through scopes, from the top of the stack on down.
        self.filled.iter().rev().find_map(|index| {
            let (scope_type, map) = &self.scopes[*index];
            map.get(name).map(|var| (*scope_type, var))
        })
    }

    /// Tries to retrieve the global variable with the given name, unless it's a name reference.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to retrieve.
    pub fn get_own_global(&self, name: &str) -> Option<&ShellVariable> {
        self.get_using_policy(name, EnvironmentLookup::OnlyInGlobal)
            .filter(|var| !var.is_treated_as_nameref())
    }

    /// Follows name references from the given name to what it stands for.
    ///
    /// # Arguments
    ///
    /// * `name` - The name to start from; it needn't be a name reference.
    pub fn follow<'a>(&'a self, name: &'a str) -> Reached<'a> {
        let mut reached = name;
        for _ in 0..=MAX_REFERENCES {
            let Some(target) = self
                .get_own(reached)
                .and_then(|(_, var)| var.reference_target())
            else {
                return Reached::Variable(reached);
            };

            if target.is_empty() {
                return Reached::Unbound(reached);
            }
            if let Some((array, subscript)) = split_element(target) {
                return Reached::Element(array, subscript);
            }
            if target == name || target == reached {
                break;
            }
            reached = target;
        }

        Reached::Circular(name)
    }

    /// Returns the name of the last name reference the given name leads through, if it's one
    /// itself.
    ///
    /// # Arguments
    ///
    /// * `name` - The name to start from.
    pub fn last_reference<'a>(&'a self, name: &'a str) -> Option<&'a str> {
        let mut last = None;
        let mut reached = name;
        for _ in 0..=MAX_REFERENCES {
            let Some(target) = self
                .get_own(reached)
                .and_then(|(_, var)| var.reference_target())
            else {
                break;
            };

            last = Some(reached);
            reached = target;
        }

        last
    }

    /// Tries to retrieve a mutable reference to the variable the given name leads to in the
    /// environment, following name references. An array's element isn't a variable.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to retrieve.
    pub fn get_mut<S: AsRef<str>>(
        &mut self,
        name: S,
    ) -> Option<(EnvironmentScope, &mut ShellVariable)> {
        let name = name.as_ref();
        if !self.is_reference(name) {
            return self.get_own_mut(name);
        }

        match self.follow(name) {
            Reached::Variable(target) => {
                let target = target.to_owned();
                self.get_own_mut(&target)
            }
            Reached::Circular(name) => {
                let name = name.to_owned();
                self.get_mut_using_policy(name, EnvironmentLookup::OnlyInGlobal)
                    .filter(|var| !var.is_treated_as_nameref())
                    .map(|var| (EnvironmentScope::Global, var))
            }
            Reached::Element(..) | Reached::Unbound(_) => None,
        }
    }

    /// Returns whether the variable with the given name is a name reference.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable.
    pub fn is_reference(&self, name: &str) -> bool {
        self.get_own(name)
            .is_some_and(|(_, var)| var.is_treated_as_nameref())
    }

    /// Tries to retrieve a mutable reference to the variable with the given name in the
    /// environment. A name reference isn't followed: it is the variable returned.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to retrieve.
    pub fn get_own_mut(&mut self, name: &str) -> Option<(EnvironmentScope, &mut ShellVariable)> {
        let index = self.index_of(name, EnvironmentLookup::Anywhere)?;
        let (scope_type, map) = &mut self.scopes[index];
        map.get_mut(name).map(|var| (*scope_type, var))
    }

    /// Whether [`Self::plain_or_new`] has a text for the name.
    ///
    /// # Arguments
    ///
    /// * `name` - The name.
    pub(crate) fn is_plain_or_new(&self, name: &str) -> bool {
        let var = self.get_own(name).map(|(_, var)| var);
        !self.export_variables_on_modification && var.is_none_or(ShellVariable::is_only_a_text)
    }

    /// Returns the text of a variable, to be set. One that isn't there yet is made, as a global
    /// one. Returns nothing for a variable that is more than a text: a reference, an array, or one
    /// with an attribute that has a say in what it's set to.
    ///
    /// # Arguments
    ///
    /// * `name` - The variable's name.
    pub(crate) fn plain_or_new(&mut self, name: &str) -> Option<&mut String> {
        if self.export_variables_on_modification {
            return None;
        }
        if self.index_of(name, EnvironmentLookup::Anywhere).is_none() {
            let var = ShellVariable::new(String::new());
            self.add(name, var, EnvironmentScope::Global).ok()?;
        }
        self.get_own_mut(name)?.1.text_mut()
    }

    /// Returns the elements of an indexed array, to be changed. Returns nothing for any other
    /// variable, and for an array with an attribute that has a say in that.
    ///
    /// # Arguments
    ///
    /// * `name` - The array's name.
    pub(crate) fn plain_elements(&mut self, name: &str) -> Option<&mut Elements> {
        if self.export_variables_on_modification {
            return None;
        }
        self.get_own_mut(name)?.1.elements_mut()
    }

    /// Tries to retrieve the string value of the variable with the given name in the
    /// environment.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to retrieve.
    /// * `shell` - The shell owning the environment.
    pub fn get_str<S: AsRef<str>, SE: extensions::ShellExtensions>(
        &self,
        name: S,
        shell: &Shell<SE>,
    ) -> Option<Cow<'_, str>> {
        self.get(name.as_ref())
            .map(|(_, v)| v.value().to_cow_str(shell))
    }

    /// Checks if a variable of the given name is set in the environment.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to check.
    pub fn is_set<S: AsRef<str>>(&self, name: S) -> bool {
        if let Some((_, var)) = self.get(name) {
            !matches!(var.value(), ShellValue::Unset(_))
        } else {
            false
        }
    }

    //
    // Setters
    //

    /// Tries to unset the variable with the given name in the environment, returning
    /// whether or not such a variable existed. A name reference isn't followed.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to unset.
    pub fn unset(&mut self, name: &str) -> Result<Option<ShellVariable>, error::Error> {
        self.unset_as(name, false)
    }

    /// Tries to unset a variable. One of the function that runs leaves its place taken, so that
    /// the name still doesn't stand for a variable outside of it.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to unset.
    /// * `keeps_places` - Whether that goes for the variables of its callers too.
    pub(crate) fn unset_as(
        &mut self,
        name: &str,
        keeps_places: bool,
    ) -> Result<Option<ShellVariable>, error::Error> {
        let Some(index) = self.index_of(name, EnvironmentLookup::Anywhere) else {
            return Ok(None);
        };
        let keeps_place = self.innermost(EnvironmentScope::Local) == Some(index)
            || (keeps_places && matches!(self.scopes[index].0, EnvironmentScope::Local));
        let map = &mut self.scopes[index].1;
        let unset_result = Self::try_unset_in_map(map, name)?;

        // If we end up finding a local in the top-most local frame, then we replace
        // it with a placeholder.
        if keeps_place {
            map.set(
                name,
                ShellVariable::new(ShellValue::Unset(ShellValueUnsetType::Untyped)),
            );
        } else if self.entry_count > 0 {
            // Entry count should never be 0 here, but we're being defensive.
            self.entry_count -= 1;
        }

        Ok(unset_result)
    }

    /// Tries to unset an array element from the environment, using the given name and
    /// element index for lookup. Returns whether or not an element was unset.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the array variable to unset an element from.
    /// * `index` - The index of the element to unset.
    pub fn unset_index(&mut self, name: &str, index: &str) -> Result<bool, error::Error> {
        if let Some((_, var)) = self.get_mut(name) {
            var.unset_index(index)
        } else {
            Ok(false)
        }
    }

    fn try_unset_in_map(
        map: &mut ShellVariableMap,
        name: &str,
    ) -> Result<Option<ShellVariable>, error::Error> {
        match map.get(name).map(|v| v.is_readonly()) {
            Some(true) => Err(error::ErrorKind::ReadonlyVariable(name.to_owned()).into()),
            Some(false) => Ok(map.unset(name)),
            None => Ok(None),
        }
    }

    /// Tries to retrieve an immutable reference to a variable from the environment,
    /// using the given name and lookup policy. A name reference isn't followed.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to retrieve.
    /// * `lookup_policy` - The policy to use when looking up the variable.
    pub fn get_using_policy<N: AsRef<str>>(
        &self,
        name: N,
        lookup_policy: EnvironmentLookup,
    ) -> Option<&ShellVariable> {
        self.filled_using_policy(lookup_policy)
            .find_map(|index| self.scopes[index].1.get(name.as_ref()))
    }

    /// Tries to retrieve a mutable reference to a variable from the environment,
    /// using the given name and lookup policy. A name reference isn't followed.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to retrieve.
    /// * `lookup_policy` - The policy to use when looking up the variable.
    pub fn get_mut_using_policy<N: AsRef<str>>(
        &mut self,
        name: N,
        lookup_policy: EnvironmentLookup,
    ) -> Option<&mut ShellVariable> {
        let index = self.index_of(name.as_ref(), lookup_policy)?;
        self.scopes[index].1.get_mut(name.as_ref())
    }

    /// Returns the elements of an indexed array that takes any text, to be changed.
    ///
    /// # Arguments
    ///
    /// * `name` - The array's name.
    /// * `lookup_policy` - Where to look for it.
    pub(crate) fn elements_at(
        &mut self,
        name: &str,
        lookup_policy: EnvironmentLookup,
    ) -> Option<&mut Elements> {
        if self.export_variables_on_modification {
            return None;
        }
        self.get_mut_using_policy(name, lookup_policy)?
            .elements_mut()
    }

    /// Update a variable in the environment, or add it if it doesn't already exist. Name
    /// references are followed; one to an array's element is for the `places` module to assign to.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to update or add.
    /// * `value` - The value to assign to the variable.
    /// * `updater` - A function to call to update the variable after assigning the value.
    /// * `lookup_policy` - The policy to use when looking up the variable.
    /// * `scope_if_creating` - The scope to create the variable in if it doesn't already exist.
    pub fn update_or_add<N: Into<String>>(
        &mut self,
        name: N,
        value: variables::ShellValueLiteral,
        updater: impl Fn(&mut ShellVariable) -> Result<(), error::Error>,
        lookup_policy: EnvironmentLookup,
        scope_if_creating: EnvironmentScope,
    ) -> Result<(), error::Error> {
        let (name, lookup_policy) = self.assignable(name.into(), lookup_policy)?;

        let auto_export = self.export_variables_on_modification;
        if let Some(var) = self.get_mut_using_policy(&name, lookup_policy) {
            var.assign(value, false).map_err(|e| e.about(&name))?;
            if auto_export {
                var.export();
            }
            updater(var)
        } else {
            let mut var = ShellVariable::new(ShellValue::Unset(ShellValueUnsetType::Untyped));
            var.assign(value, false)?;
            if auto_export {
                var.export();
            }
            updater(&mut var)?;

            self.add(name, var, scope_if_creating)
        }
    }

    /// Update an array element in the environment, or add it if it doesn't already exist.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to update or add.
    /// * `index` - The index of the element to update or add.
    /// * `value` - The value to assign to the variable.
    /// * `updater` - A function to call to update the variable after assigning the value.
    /// * `lookup_policy` - The policy to use when looking up the variable.
    /// * `scope_if_creating` - The scope to create the variable in if it doesn't already exist.
    pub fn update_or_add_array_element<N: Into<String>>(
        &mut self,
        name: N,
        index: String,
        value: String,
        updater: impl Fn(&mut ShellVariable) -> Result<(), error::Error>,
        lookup_policy: EnvironmentLookup,
        scope_if_creating: EnvironmentScope,
    ) -> Result<(), error::Error> {
        let (name, lookup_policy) = self.assignable(name.into(), lookup_policy)?;

        if let Some(var) = self.get_mut_using_policy(&name, lookup_policy) {
            var.assign_at_index(index, value, false)
                .map_err(|e| e.about(&name))?;
            updater(var)
        } else {
            let mut var = ShellVariable::new(ShellValue::Unset(ShellValueUnsetType::Untyped));
            var.assign(
                variables::ShellValueLiteral::Array(
                    std::iter::once((Some(index), value)).collect(),
                ),
                false,
            )?;
            updater(&mut var)?;

            self.add(name, var, scope_if_creating)
        }
    }

    /// Returns the name of the variable an assignment to the given name goes to, and where to
    /// look for it.
    ///
    /// # Arguments
    ///
    /// * `name` - The name assigned to.
    /// * `lookup_policy` - Where to look for that name.
    fn assignable(
        &self,
        name: String,
        lookup_policy: EnvironmentLookup,
    ) -> Result<(String, EnvironmentLookup), error::Error> {
        if !self
            .get_using_policy(&name, lookup_policy)
            .is_some_and(ShellVariable::is_treated_as_nameref)
        {
            return Ok((name, lookup_policy));
        }

        match self.follow(&name) {
            Reached::Variable(target) => Ok((target.to_owned(), EnvironmentLookup::Anywhere)),
            Reached::Circular(name) if self.get_own_global(name).is_some() => {
                Ok((name.to_owned(), EnvironmentLookup::OnlyInGlobal))
            }
            Reached::Circular(name) => {
                Err(error::ErrorKind::CircularNameReference(name.to_owned()).into())
            }
            Reached::Element(array, subscript) => {
                Err(error::ErrorKind::InvalidIdentifier(format!("{array}[{subscript}]")).into())
            }
            Reached::Unbound(name) => {
                Err(error::ErrorKind::InvalidIdentifier(name.to_owned()).into())
            }
        }
    }

    /// Adds a variable to the environment. An existing one of that name in that scope is
    /// replaced, a name reference too.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to add.
    /// * `var` - The variable to add.
    /// * `target_scope` - The scope to add the variable to.
    pub fn add<N: Into<String>>(
        &mut self,
        name: N,
        mut var: ShellVariable,
        target_scope: EnvironmentScope,
    ) -> Result<(), error::Error> {
        if self.export_variables_on_modification {
            var.export();
        }

        let name = name.into();
        self.had_posix_variable |= name == POSIX_VARIABLE;
        self.had_nesting_variable |= name == NESTING_VARIABLE;
        self.had_ignored_files_variable |= name == IGNORED_FILES_VARIABLE;
        let index = self
            .innermost(target_scope)
            .ok_or(error::ErrorKind::MissingScopeForNewVariable)?;
        if self.scopes[index].1.set(name, var).is_none() {
            self.entry_count += 1;
        }
        if let Err(place) = self.filled.binary_search(&index) {
            self.filled.insert(place, index);
        }

        Ok(())
    }

    /// Sets a global variable in the environment.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to set.
    /// * `var` - The variable to set.
    pub fn set_global<N: Into<String>>(
        &mut self,
        name: N,
        var: ShellVariable,
    ) -> Result<(), error::Error> {
        self.add(name, var, EnvironmentScope::Global)
    }
}

/// What is kept by name and looked up for every command run, so with a quick hash. A copy of it, as
/// a subshell needs once it changes something, has the names in common with it.
pub(crate) type NameMap<V> = HashMap<Arc<str>, V, foldhash::fast::RandomState>;

/// Represents a map from names to shell variables.
#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ShellVariableMap {
    variables: Shared<NameMap<Shared<ShellVariable>>>,
}

impl ShellVariableMap {
    //
    // Iterators/Getters
    //

    /// Returns an iterator over all the variables in the map.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &ShellVariable)> {
        self.variables.iter().map(|(name, var)| (&**name, &**var))
    }

    /// Returns whether there is a variable with the given name.
    ///
    /// # Arguments
    ///
    /// * `name` - The name.
    pub fn contains(&self, name: &str) -> bool {
        self.variables.contains_key(name)
    }

    /// Tries to retrieve an immutable reference to the variable with the given name.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to retrieve.
    pub fn get(&self, name: &str) -> Option<&ShellVariable> {
        self.variables.get(name).map(|var| &**var)
    }

    /// Tries to retrieve a mutable reference to the variable with the given name.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to retrieve.
    pub fn get_mut(&mut self, name: &str) -> Option<&mut ShellVariable> {
        self.variables.get_mut(name).map(|var| &mut **var)
    }

    //
    // Setters
    //

    /// Tries to unset the variable with the given name, returning the removed
    /// variable or None if it was not already set.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to unset.
    pub fn unset(&mut self, name: &str) -> Option<ShellVariable> {
        self.variables.remove(name).map(Shared::into_inner)
    }

    /// Sets a variable in the map.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the variable to set.
    /// * `var` - The variable to set.
    pub fn set<N: Into<String>>(&mut self, name: N, var: ShellVariable) -> Option<ShellVariable> {
        let before = self.variables.insert(name.into().into(), var.into());
        before.map(Shared::into_inner)
    }
}

/// Checks if the given name is a valid variable name.
pub fn valid_variable_name(s: &str) -> bool {
    let mut cs = s.chars();
    match cs.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {
            cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        Some(_) | None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_variable_name() {
        assert!(!valid_variable_name(""));
        assert!(!valid_variable_name("1"));
        assert!(!valid_variable_name(" a"));
        assert!(!valid_variable_name(" "));

        assert!(valid_variable_name("_"));
        assert!(valid_variable_name("_a"));
        assert!(valid_variable_name("_1"));
        assert!(valid_variable_name("_a1"));
        assert!(valid_variable_name("a"));
        assert!(valid_variable_name("A"));
        assert!(valid_variable_name("a1"));
        assert!(valid_variable_name("A1"));
    }
}
