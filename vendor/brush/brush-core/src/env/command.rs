//! Variables that are set for one command only (`x=1 command`), where that command runs others: a
//! function, `eval` or `source`.

use super::{EnvironmentLookup, EnvironmentScope, ShellEnvironment, ShellVariableMap};
use crate::error;
use crate::variables::{ShellValue, ShellValueLiteral, ShellVariable};

impl ShellEnvironment {
    /// Pushes the scope of a function that is called. What was set for its call is its own.
    pub(crate) fn push_function_scope(&mut self) {
        let mut given = ShellVariableMap::default();
        if let Some((EnvironmentScope::Command, map)) = self.scopes.last_mut()
            && !map.is_of_commands
            && !map.variables.is_empty()
        {
            given = std::mem::take(map);
            given.belong_to_commands();
            self.filled.pop_if(|index| *index + 1 == self.scopes.len());
            self.filled.push(self.scopes.len());
        }
        self.scopes.push((EnvironmentScope::Local, given));
    }

    /// Has what was set for the running builtin be there for the commands it runs.
    pub fn give_to_commands(&mut self) {
        if let Some((EnvironmentScope::Command, map)) = self.scopes.last_mut() {
            map.belong_to_commands();
        }
    }

    /// Whether a scope is one that `local` finds variables in: the function's own, or what was set
    /// for an `eval` in it.
    ///
    /// # Arguments
    ///
    /// * `index` - The scope's index.
    pub(super) fn is_of_function(&self, index: usize) -> bool {
        let (scope, map) = &self.scopes[index];
        match scope {
            EnvironmentScope::Local => self.innermost(*scope) == Some(index),
            EnvironmentScope::Command => {
                map.is_of_commands && self.innermost(EnvironmentScope::Local) < Some(index)
            }
            EnvironmentScope::Global => false,
        }
    }

    /// Has the shell itself have a variable that was set for the running builtin alone, as a
    /// builtin does that gives it an attribute to keep (`x=1 export x`).
    ///
    /// # Arguments
    ///
    /// * `name` - The variable's name.
    pub fn keep_given(&mut self, name: &str) -> Result<(), error::Error> {
        let Some((EnvironmentScope::Command, map)) = self.scopes.last() else {
            return Ok(());
        };
        let value = match map.get(name).map(ShellVariable::value) {
            Some(ShellValue::String(value)) if !map.is_of_commands => value.clone(),
            _ => return Ok(()),
        };
        self.unset(name)?;
        self.update_or_add(
            name,
            ShellValueLiteral::Scalar(value),
            |kept| {
                kept.export();
                Ok(())
            },
            EnvironmentLookup::Anywhere,
            EnvironmentScope::Global,
        )
    }

    /// Notes that a variable got an attribute to keep. One that was set for a function's call, or
    /// for an `eval`, then outlasts that.
    ///
    /// # Arguments
    ///
    /// * `name` - The variable's name.
    /// * `is_declared` - Whether `declare` gave it the attribute, and not `export` or `readonly`,
    ///   which have no such effect on what was set for an `eval` outside of functions.
    pub fn outlast_command(&mut self, name: &str, is_declared: bool) {
        if let Some(index) = self.index_of(name, EnvironmentLookup::Anywhere)
            && (is_declared
                || self.scopes[..=index]
                    .iter()
                    .any(|(scope, _)| *scope == EnvironmentScope::Local))
            && let Some(var) = self.scopes[index].1.get_mut(name)
        {
            var.outlast_command();
        }
    }

    /// Has the scope on top get those variables of one that was left that outlast it.
    ///
    /// # Arguments
    ///
    /// * `left` - The variables of the scope that was left.
    pub(super) fn keep_outlasting(&mut self, left: ShellVariableMap) -> Result<(), error::Error> {
        if !left.iter().any(|(_, var)| var.outlasts_command()) {
            return Ok(());
        }
        let Some(top) = self.scopes.len().checked_sub(1) else {
            return Ok(());
        };
        for (name, var) in left.variables.into_inner() {
            let var = var.into_inner();
            if !var.outlasts_command() {
                continue;
            }
            let (scope, map) = &mut self.scopes[top];
            let is_shells = *scope == EnvironmentScope::Global;
            let mut kept = map.unset(&name).unwrap_or_default();
            if !kept.is_readonly() {
                kept.follow(var, is_shells)?;
            }
            if map.set(&*name, kept).is_none() {
                self.entry_count += 1;
            }
            if self.filled.last() != Some(&top) {
                self.filled.push(top);
            }
        }
        Ok(())
    }
}
