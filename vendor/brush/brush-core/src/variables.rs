//! Implements variables for a shell environment.

use std::borrow::Cow;
use std::ffi::OsString;
use std::fmt::{Display, Write};

use brush_parser::ast::ArrayElement;

use crate::case::CaseChange;
use crate::elements::Elements;
use crate::keyed::Keyed;
use crate::shell::{Shell, ShellState};
use crate::{error, escape, extensions, rawbytes};

/// A shell variable.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ShellVariable {
    /// The value currently associated with the variable.
    value: ShellValue,
    /// Whether or not the variable is marked as exported to child processes.
    exported: bool,
    /// Whether or not the variable is marked as read-only.
    readonly: bool,
    /// Whether or not the variable should be enumerated in the shell's environment.
    enumerable: bool,
    /// The transformation to apply to the variable's value when it is updated.
    transform_on_update: ShellVariableUpdateTransform,
    /// Whether or not the variable is marked as being traced.
    trace: bool,
    /// Whether or not the variable should be treated as an integer.
    treat_as_integer: bool,
    /// Whether or not the variable should be treated as a name reference.
    treat_as_nameref: bool,
    /// What it is to the command it was set for, if it was.
    given: Given,
    /// Whether it outlasts that command.
    outlasts: bool,
}

/// What a variable is to a command that it was set for (`x=1 command`) and that runs others.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
enum Given {
    /// It wasn't set for one.
    #[default]
    No,
    /// It's what was set.
    Yes,
    /// The command, a function, declared it its own.
    Declared,
}

/// Kind of transformation to apply to a variable's value when it is updated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ShellVariableUpdateTransform {
    /// No transformation.
    None,
    /// Convert the value to lowercase.
    Lowercase,
    /// Convert the value to uppercase.
    Uppercase,
    /// Convert the value to lowercase, with the first character capitalized.
    Capitalize,
}

impl Default for ShellVariable {
    fn default() -> Self {
        Self {
            value: ShellValue::String(String::new()),
            exported: false,
            readonly: false,
            enumerable: true,
            transform_on_update: ShellVariableUpdateTransform::None,
            trace: false,
            treat_as_integer: false,
            treat_as_nameref: false,
            given: Given::No,
            outlasts: false,
        }
    }
}

impl ShellVariable {
    /// Returns a new shell variable, initialized with the given value.
    ///
    /// # Arguments
    ///
    /// * `value` - The value to associate with the variable.
    pub fn new<I: Into<ShellValue>>(value: I) -> Self {
        Self {
            value: value.into(),
            ..Self::default()
        }
    }

    /// Returns the value associated with the variable.
    pub const fn value(&self) -> &ShellValue {
        &self.value
    }

    /// Returns whether or not the variable is exported to child processes.
    pub const fn is_exported(&self) -> bool {
        self.exported
    }

    /// Marks the variable as exported to child processes.
    pub fn export(&mut self) -> &mut Self {
        if !self.exported {
            self.exported = true;
            crate::handed::note_export();
        }
        self
    }

    /// Returns the variable, one that no shell has yet, as exported to child processes.
    #[must_use]
    pub const fn exported(mut self) -> Self {
        self.exported = true;
        self
    }

    /// Whether programs get it, or would if it wasn't an array.
    pub(crate) const fn is_handed_on(&self) -> bool {
        self.exported && !matches!(self.value, ShellValue::Unset(_))
    }

    /// Notes that it was set for a command that runs others.
    pub(crate) const fn give(&mut self) {
        self.given = Given::Yes;
    }

    /// Whether it was set for a command that runs others, which didn't declare it its own.
    pub const fn is_given(&self) -> bool {
        matches!(self.given, Given::Yes)
    }

    /// Whether it was set for a command that runs others, declared its own or not.
    pub const fn was_given(&self) -> bool {
        !matches!(self.given, Given::No)
    }

    /// Notes that a function declares it its own. What was set for the function's call stays its
    /// value, unless it becomes an array: that's empty then.
    ///
    /// # Arguments
    ///
    /// * `array_type` - The kind of array it becomes.
    pub fn declare_local(&mut self, array_type: ShellValueUnsetType) {
        if self.is_given() {
            match array_type {
                _ if self.value.is_array() => (),
                ShellValueUnsetType::Untyped => (),
                ShellValueUnsetType::IndexedArray => {
                    self.value = ShellValue::IndexedArray(Elements::default());
                }
                ShellValueUnsetType::AssociativeArray => {
                    self.value = ShellValue::AssociativeArray(Keyed::new());
                }
            }
            self.given = Given::Declared;
        }
    }

    /// Returns the variable as one that wasn't set for a command.
    #[must_use]
    pub const fn not_given(mut self) -> Self {
        self.given = Given::No;
        self.outlasts = false;
        self
    }

    /// Has it outlast the command it was set for, if it was set for one.
    pub(crate) const fn outlast_command(&mut self) {
        self.outlasts = self.was_given();
    }

    /// Whether it outlasts the command it was set for.
    pub(crate) const fn outlasts_command(&self) -> bool {
        self.outlasts
    }

    /// Has it get the value and the attributes of one that outlasts its command.
    ///
    /// # Arguments
    ///
    /// * `other` - That one.
    /// * `is_shells` - Whether this one is a global variable, which outlasts everything.
    pub(crate) fn follow(&mut self, other: Self, is_shells: bool) -> Result<(), error::Error> {
        match other.value {
            ShellValue::String(text) if self.value.is_array() => {
                self.assign(ShellValueLiteral::Scalar(text), false)?;
            }
            value => self.value = value,
        }
        if other.exported {
            self.export();
        }
        self.readonly |= other.readonly;
        self.trace |= other.trace;
        self.treat_as_integer |= other.treat_as_integer;
        self.treat_as_nameref |= other.treat_as_nameref;
        if other.transform_on_update != ShellVariableUpdateTransform::None {
            self.transform_on_update = other.transform_on_update;
        }
        if !is_shells {
            self.given = other.given;
            self.outlasts = true;
        }
        Ok(())
    }

    /// Marks the variable as not exported to child processes.
    pub const fn unexport(&mut self) -> &mut Self {
        self.exported = false;
        self
    }

    /// Returns whether or not the variable is read-only.
    pub const fn is_readonly(&self) -> bool {
        self.readonly
    }

    /// Marks the variable as read-only.
    pub const fn set_readonly(&mut self) -> &mut Self {
        self.readonly = true;
        self
    }

    /// Marks the variable as not read-only.
    pub fn unset_readonly(&mut self) -> Result<&mut Self, error::Error> {
        if self.readonly {
            return Err(error::ErrorKind::ReadonlyVariable(String::new()).into());
        }

        self.readonly = false;
        Ok(self)
    }

    /// Returns whether or not the variable is traced.
    pub const fn is_trace_enabled(&self) -> bool {
        self.trace
    }

    /// Marks the variable as traced.
    pub const fn enable_trace(&mut self) -> &mut Self {
        self.trace = true;
        self
    }

    /// Marks the variable as not traced.
    pub const fn disable_trace(&mut self) -> &mut Self {
        self.trace = false;
        self
    }

    /// Returns whether or not the variable should be enumerated in the shell's environment.
    pub const fn is_enumerable(&self) -> bool {
        self.enumerable
    }

    /// Marks the variable as not enumerable in the shell's environment.
    pub const fn hide_from_enumeration(&mut self) -> &mut Self {
        self.enumerable = false;
        self
    }

    /// Return the update transform associated with the variable.
    pub const fn get_update_transform(&self) -> ShellVariableUpdateTransform {
        self.transform_on_update
    }

    /// Set the update transform associated with the variable.
    pub const fn set_update_transform(&mut self, transform: ShellVariableUpdateTransform) {
        self.transform_on_update = transform;
    }

    /// Returns whether or not the variable should be treated as an integer.
    pub const fn is_treated_as_integer(&self) -> bool {
        self.treat_as_integer
    }

    /// Marks the variable as being treated as an integer.
    pub const fn treat_as_integer(&mut self) -> &mut Self {
        self.treat_as_integer = true;
        self
    }

    /// Marks the variable as not being treated as an integer.
    pub const fn unset_treat_as_integer(&mut self) -> &mut Self {
        self.treat_as_integer = false;
        self
    }

    /// Whether the variable has nothing about it that changes what it's set to, or keeps it from
    /// being set.
    const fn takes_anything(&self) -> bool {
        !(self.readonly || self.trace || self.treat_as_integer || self.treat_as_nameref)
            && matches!(self.transform_on_update, ShellVariableUpdateTransform::None)
    }

    /// Whether the variable is a text or has no value yet, and can be set to any other text.
    pub(crate) const fn is_only_a_text(&self) -> bool {
        self.takes_anything()
            && matches!(
                self.value,
                ShellValue::String(_) | ShellValue::Unset(ShellValueUnsetType::Untyped)
            )
    }

    /// Returns the variable's value, if it's a text.
    pub(crate) const fn text(&self) -> Option<&str> {
        match &self.value {
            ShellValue::String(text) => Some(text.as_str()),
            _ => None,
        }
    }

    /// Returns the text of a variable that is only that, to be changed; it's empty if the variable
    /// had no value.
    pub(crate) fn text_mut(&mut self) -> Option<&mut String> {
        if !self.is_only_a_text() {
            return None;
        }
        if !matches!(self.value, ShellValue::String(_)) {
            self.value = ShellValue::String(String::new());
        }
        match &mut self.value {
            ShellValue::String(text) => Some(text),
            _ => None,
        }
    }

    /// Returns the elements of an indexed array that takes any text, to be changed.
    pub(crate) const fn elements_mut(&mut self) -> Option<&mut Elements> {
        let takes_anything = self.takes_anything();
        match &mut self.value {
            ShellValue::IndexedArray(elements) if takes_anything => Some(elements),
            _ => None,
        }
    }

    /// Returns the elements of an associative array that takes any text, to be changed.
    pub(crate) const fn keyed_elements_mut(&mut self) -> Option<&mut Keyed> {
        let takes_anything = self.takes_anything();
        match &mut self.value {
            ShellValue::AssociativeArray(elements) if takes_anything => Some(elements),
            _ => None,
        }
    }

    /// Returns whether or not the variable should be treated as a name reference.
    pub const fn is_treated_as_nameref(&self) -> bool {
        self.treat_as_nameref
    }

    /// Returns what the variable refers to if it's a name reference: nothing yet if that's
    /// empty.
    pub fn reference_target(&self) -> Option<&str> {
        let target = match &self.value {
            ShellValue::String(target) => target.as_str(),
            _ => "",
        };
        self.treat_as_nameref.then_some(target)
    }

    /// Marks the variable as being treated as a name reference.
    pub const fn treat_as_nameref(&mut self) -> &mut Self {
        self.treat_as_nameref = true;
        self
    }

    /// Marks the variable as not being treated as a name reference.
    pub const fn unset_treat_as_nameref(&mut self) -> &mut Self {
        self.treat_as_nameref = false;
        self
    }

    /// Converts the variable to an indexed array. An unset value stays unset.
    pub fn convert_to_indexed_array(&mut self) -> Result<(), error::Error> {
        // As in bash, a readonly variable is refused even when it is already an array.
        if self.is_readonly() {
            return Err(error::ErrorKind::ReadonlyVariable(String::new()).into());
        }
        self.declare_indexed_array()
    }

    /// Converts the variable to an indexed array, a readonly one too: as `declare -a` does.
    pub fn declare_indexed_array(&mut self) -> Result<(), error::Error> {
        match self.value() {
            ShellValue::IndexedArray(_) | ShellValue::Unset(ShellValueUnsetType::IndexedArray) => {
                Ok(())
            }
            ShellValue::AssociativeArray(_)
            | ShellValue::Unset(ShellValueUnsetType::AssociativeArray) => {
                Err(error::ErrorKind::ConvertingAssociativeArrayToIndexedArray.into())
            }
            ShellValue::Unset(_) => {
                self.value = ShellValue::Unset(ShellValueUnsetType::IndexedArray);
                Ok(())
            }
            _ => {
                let mut new_values = Elements::new();
                new_values.insert(
                    0,
                    self.value.to_cow_str_without_dynamic_support().to_string(),
                );
                self.value = ShellValue::IndexedArray(new_values);
                Ok(())
            }
        }
    }

    /// Converts the variable to an associative array.
    pub fn convert_to_associative_array(&mut self) -> Result<(), error::Error> {
        match self.value() {
            ShellValue::AssociativeArray(_)
            | ShellValue::Unset(ShellValueUnsetType::AssociativeArray) => Ok(()),
            ShellValue::IndexedArray(_) | ShellValue::Unset(ShellValueUnsetType::IndexedArray) => {
                Err(error::ErrorKind::ConvertingIndexedArrayToAssociativeArray.into())
            }
            ShellValue::Unset(_) => {
                self.value = ShellValue::Unset(ShellValueUnsetType::AssociativeArray);
                Ok(())
            }
            _ => {
                let mut new_values = Keyed::with_buckets(CONVERTED_BUCKETS);
                new_values.insert(
                    String::from("0"),
                    self.value.to_cow_str_without_dynamic_support().to_string(),
                );
                self.value = ShellValue::AssociativeArray(new_values);
                Ok(())
            }
        }
    }

    /// Assign the given value to the variable, conditionally appending to the preexisting value.
    ///
    /// # Arguments
    ///
    /// * `value` - The value to assign to the variable.
    /// * `append` - Whether or not to append the value to the preexisting value.
    #[expect(clippy::too_many_lines)]
    pub fn assign(&mut self, value: ShellValueLiteral, append: bool) -> Result<(), error::Error> {
        if self.is_readonly() {
            return Err(error::ErrorKind::ReadonlyVariable(String::new()).into());
        }

        let value = self.convert_value_literal_for_assignment(value);
        let treat_as_int = self.is_treated_as_integer();

        if append {
            match (&self.value, &value) {
                // If we're appending an array to a declared-but-unset variable (or appending
                // anything to a declared-but-unset array), then fill it out first.
                (ShellValue::Unset(_), ShellValueLiteral::Array(_))
                | (
                    ShellValue::Unset(
                        ShellValueUnsetType::IndexedArray | ShellValueUnsetType::AssociativeArray,
                    ),
                    _,
                ) => {
                    self.assign(ShellValueLiteral::Array(ArrayLiteral(vec![])), false)?;
                }
                // If we're appending a scalar to a declared-but-unset variable, then
                // start with the empty string. This will result in the right thing happening,
                // even in treat-as-integer cases.
                (ShellValue::Unset(_), ShellValueLiteral::Scalar(_)) => {
                    self.assign(ShellValueLiteral::Scalar(String::new()), false)?;
                }
                // If we're trying to append an array to a string, we first promote the string to be
                // an array with the string being present at index 0.
                (ShellValue::String(_), ShellValueLiteral::Array(_)) => {
                    self.convert_to_indexed_array()?;
                }
                _ => (),
            }

            let update_transform = self.get_update_transform();

            match &mut self.value {
                ShellValue::String(base) => match value {
                    ShellValueLiteral::Scalar(suffix) => {
                        if treat_as_int {
                            let int_value = base
                                .parse::<i64>()
                                .unwrap_or(0)
                                .wrapping_add(suffix.parse::<i64>().unwrap_or(0));
                            base.clear();
                            base.push_str(int_value.to_string().as_str());
                        } else {
                            rawbytes::append(base, &suffix);
                            Self::apply_value_transforms(base, treat_as_int, update_transform);
                        }
                        Ok(())
                    }
                    ShellValueLiteral::Array(_) => {
                        // This case was already handled (see above).
                        Ok(())
                    }
                },
                ShellValue::IndexedArray(existing_values) => match value {
                    ShellValueLiteral::Scalar(new_value) => {
                        self.assign_at_index(String::from("0"), new_value, append)
                    }
                    ShellValueLiteral::Array(new_values) => {
                        ShellValue::update_indexed_array_from_literals(
                            existing_values,
                            new_values,
                            treat_as_int,
                        );
                        Ok(())
                    }
                },
                ShellValue::AssociativeArray(existing_values) => match value {
                    ShellValueLiteral::Scalar(new_value) => {
                        self.assign_at_index(String::from("0"), new_value, append)
                    }
                    ShellValueLiteral::Array(new_values) => {
                        ShellValue::update_associative_array_from_literals(
                            existing_values,
                            new_values,
                            treat_as_int,
                        )
                    }
                },
                ShellValue::Unset(_) => unreachable!("covered in conversion above"),
                ShellValue::Dynamic { .. } => Ok(()),
            }
        } else {
            match (&self.value, value) {
                // If we're updating an array value with a string, then treat it as an update to
                // just the "0"-indexed element of the array.
                (
                    ShellValue::IndexedArray(_)
                    | ShellValue::AssociativeArray(_)
                    | ShellValue::Unset(
                        ShellValueUnsetType::AssociativeArray | ShellValueUnsetType::IndexedArray,
                    ),
                    ShellValueLiteral::Scalar(s),
                ) => self.assign_at_index(String::from("0"), s, false),

                // If we're updating an indexed array value with an array, then preserve the array
                // type. We also default to using an indexed array if we are
                // assigning an array to a previously string-holding variable.
                (
                    ShellValue::IndexedArray(_)
                    | ShellValue::Unset(
                        ShellValueUnsetType::IndexedArray | ShellValueUnsetType::Untyped,
                    )
                    | ShellValue::String(_)
                    | ShellValue::Dynamic { .. },
                    ShellValueLiteral::Array(literal_values),
                ) => {
                    self.value = ShellValue::indexed_array(literal_values, treat_as_int);
                    Ok(())
                }

                // If we're updating an associative array value with an array, then preserve the
                // array type.
                (
                    ShellValue::AssociativeArray(_)
                    | ShellValue::Unset(ShellValueUnsetType::AssociativeArray),
                    ShellValueLiteral::Array(literal_values),
                ) => {
                    let (emptied, literal_values) = match &self.value {
                        ShellValue::AssociativeArray(elements) => (
                            elements.emptied(),
                            added_to(elements, literal_values, treat_as_int),
                        ),
                        _ => (
                            Keyed::new(),
                            added_to(&Keyed::new(), literal_values, treat_as_int),
                        ),
                    };
                    self.value =
                        ShellValue::associative_array(emptied, literal_values, treat_as_int)?;
                    Ok(())
                }

                // The shell assigns to these; here that's nothing.
                (ShellValue::Dynamic { .. }, _) => Ok(()),

                // Assign a scalar value to a scalar or unset (and untyped) variable.
                (ShellValue::String(_) | ShellValue::Unset(_), ShellValueLiteral::Scalar(s)) => {
                    self.value = ShellValue::String(s);
                    Ok(())
                }
            }
        }
    }

    /// Has the variable hold another value, of whatever kind; its attributes stay.
    ///
    /// # Arguments
    ///
    /// * `value` - The value.
    pub(crate) fn replace_value(&mut self, value: ShellValue) {
        self.value = value;
    }

    /// Assign the given value to the variable at the given index, conditionally appending to the
    /// preexisting value present at that element within the value.
    ///
    /// # Arguments
    ///
    /// * `array_index` - The index at which to assign the value.
    /// * `value` - The value to assign to the variable at the given index.
    /// * `append` - Whether or not to append the value to the preexisting value stored at the given
    ///   index.
    pub fn assign_at_index(
        &mut self,
        array_index: String,
        value: String,
        append: bool,
    ) -> Result<(), error::Error> {
        // Readonly is enforced here and not only in `assign`, so that every path reaching an
        // element -- a subscripted assignment, a declaration builtin, arithmetic, or an
        // assignment expansion -- is blocked, not just whole-variable assignment.
        if self.is_readonly() {
            return Err(error::ErrorKind::ReadonlyVariable(String::new()).into());
        }

        match &self.value {
            ShellValue::Unset(array_type) => {
                if !matches!(array_type, ShellValueUnsetType::AssociativeArray) {
                    index_before(0, &array_index)?;
                }
                self.assign(ShellValueLiteral::Array(ArrayLiteral(vec![])), false)?;
            }
            ShellValue::String(_) => {
                index_before(1, &array_index)?;
                self.convert_to_indexed_array()?;
            }
            _ => (),
        }

        let treat_as_int = self.is_treated_as_integer();
        let value = self.convert_value_str_for_assignment(value);

        match &mut self.value {
            ShellValue::IndexedArray(arr) => {
                let key = get_key_for_indexed_array(arr, array_index.as_str())?;

                if append {
                    arr.change(key, |text| append_to(text, &value, treat_as_int));
                } else {
                    arr.insert(key, value);
                }

                Ok(())
            }
            ShellValue::AssociativeArray(arr) => {
                if append {
                    let element = arr.get_or_default(array_index);
                    append_to(element, &value, treat_as_int);
                } else {
                    arr.insert(array_index, value);
                }
                Ok(())
            }
            ShellValue::Dynamic { .. } => Ok(()),
            // The conversions above leave neither.
            ShellValue::Unset(_) | ShellValue::String(_) => {
                Err(error::ErrorKind::BadArraySubscript(array_index).into())
            }
        }
    }

    fn convert_value_literal_for_assignment(&self, value: ShellValueLiteral) -> ShellValueLiteral {
        match value {
            ShellValueLiteral::Scalar(s) => {
                ShellValueLiteral::Scalar(self.convert_value_str_for_assignment(s))
            }
            ShellValueLiteral::Array(literals) => ShellValueLiteral::Array(ArrayLiteral(
                literals
                    .0
                    .into_iter()
                    .map(|element| ArrayElement {
                        value: self.convert_value_str_for_assignment(element.value),
                        ..element
                    })
                    .collect(),
            )),
        }
    }

    fn convert_value_str_for_assignment(&self, mut s: String) -> String {
        Self::apply_value_transforms(
            &mut s,
            self.is_treated_as_integer(),
            self.get_update_transform(),
        );

        s
    }

    fn apply_value_transforms(
        s: &mut String,
        treat_as_int: bool,
        update_transform: ShellVariableUpdateTransform,
    ) {
        if treat_as_int {
            *s = (*s).parse::<i64>().unwrap_or(0).to_string();
        } else {
            match update_transform {
                ShellVariableUpdateTransform::None => (),
                ShellVariableUpdateTransform::Lowercase => *s = CaseChange::Lower.apply_to(s),
                ShellVariableUpdateTransform::Uppercase => *s = CaseChange::Upper.apply_to(s),
                ShellVariableUpdateTransform::Capitalize => {
                    // This isn't really title-case; only the first character is capitalized.
                    *s = CaseChange::Upper.apply_to_first(&CaseChange::Lower.apply_to(s));
                }
            }
        }
    }

    /// Tries to unset the value stored at the given index in the variable. Returns
    /// whether or not a value was unset.
    ///
    /// # Arguments
    ///
    /// * `index` - The index at which to unset the value.
    pub fn unset_index(&mut self, index: &str) -> Result<bool, error::Error> {
        // As with assignment, readonly is enforced here so that every path reaching an element is
        // blocked, not just whole-variable unset.
        if self.is_readonly() {
            return Err(error::ErrorKind::ReadonlyVariable(String::new()).into());
        }

        match &mut self.value {
            ShellValue::Unset(ty) => match ty {
                ShellValueUnsetType::Untyped => Err(error::ErrorKind::NotArray.into()),
                ShellValueUnsetType::AssociativeArray | ShellValueUnsetType::IndexedArray => {
                    Ok(false)
                }
            },
            ShellValue::String(_) => Err(error::ErrorKind::NotArray.into()),
            ShellValue::AssociativeArray(values) => Ok(values.remove(index).is_some()),
            ShellValue::IndexedArray(values) => {
                let key = get_key_for_indexed_array(values, index)?;
                Ok(values.remove(key).is_some())
            }
            ShellValue::Dynamic { .. } => Ok(false),
        }
    }

    /// Returns the variable's value; for dynamic values, this will resolve the value.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell in which the variable is being resolved.
    pub fn resolve_value(&self, shell: &Shell<impl extensions::ShellExtensions>) -> ShellValue {
        // N.B. We do *not* specially handle a dynamic value that resolves to a dynamic value.
        match &self.value {
            ShellValue::Dynamic { getter, .. } => getter(shell),
            _ => self.value.clone(),
        }
    }

    /// Returns the canonical attribute flag string for this variable.
    pub fn attribute_flags(&self, shell: &Shell<impl extensions::ShellExtensions>) -> String {
        let value = self.resolve_value(shell);
        self.attribute_flags_for_value(&value)
    }

    /// Returns the canonical attribute flags using an already resolved value.
    ///
    /// Use this when the same value is also inspected or formatted, so a dynamic
    /// variable is not evaluated again while computing its type flags.
    ///
    /// # Arguments
    ///
    /// * `value` - The resolved value of this variable.
    pub fn attribute_flags_for_value(&self, value: &ShellValue) -> String {
        let mut result = String::new();

        if value.is_indexed_array() {
            result.push('a');
        }
        if value.is_associative_array() {
            result.push('A');
        }
        if self.is_treated_as_integer() {
            result.push('i');
        }
        if self.is_treated_as_nameref() {
            result.push('n');
        }
        if self.is_readonly() {
            result.push('r');
        }
        if self.is_trace_enabled() {
            result.push('t');
        }
        if self.is_exported() {
            result.push('x');
        }
        match self.get_update_transform() {
            ShellVariableUpdateTransform::None => (),
            ShellVariableUpdateTransform::Capitalize => result.push('c'),
            ShellVariableUpdateTransform::Lowercase => result.push('l'),
            ShellVariableUpdateTransform::Uppercase => result.push('u'),
        }

        result
    }
}

type DynamicValueGetter = fn(&dyn ShellState) -> ShellValue;
/// Takes the key of the element to assign to, if it's an array's, and the value.
type DynamicValueSetter = fn(&mut dyn ShellState, Option<&str>, &str);

/// How many buckets bash gives the array that a text becomes.
const CONVERTED_BUCKETS: usize = 128;

/// A shell value.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ShellValue {
    /// A value that has been typed but not yet set.
    Unset(ShellValueUnsetType),
    /// A string.
    String(String),
    /// An associative array.
    AssociativeArray(Keyed),
    /// An indexed array.
    IndexedArray(Elements),
    /// A value that is dynamically computed.
    Dynamic {
        /// Which kind of array its value is; untyped if it's none.
        array_type: ShellValueUnsetType,
        /// Function that can query the value.
        /// TODO(serde): figure out how to serialize/deserialize dynamic values.
        #[cfg_attr(
            feature = "serde",
            serde(skip, default = "default_dynamic_value_getter")
        )]
        getter: DynamicValueGetter,
        /// Function that assigns to it; see [`crate::Shell::assign_dynamic`].
        /// TODO(serde): figure out how to serialize/deserialize dynamic values.
        #[cfg_attr(
            feature = "serde",
            serde(skip, default = "default_dynamic_value_setter")
        )]
        setter: DynamicValueSetter,
    },
}

#[cfg(feature = "serde")]
fn default_dynamic_value_getter() -> DynamicValueGetter {
    |_shell: &dyn ShellState| ShellValue::String(String::new())
}

#[cfg(feature = "serde")]
fn default_dynamic_value_setter() -> DynamicValueSetter {
    |_, _, _| {}
}

/// The type of an unset shell value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ShellValueUnsetType {
    /// The value is untyped.
    Untyped,
    /// The value is an associative array.
    AssociativeArray,
    /// The value is an indexed array.
    IndexedArray,
}

/// A shell value literal; used for assignment.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum ShellValueLiteral {
    /// A scalar value.
    Scalar(String),
    /// An array value.
    Array(ArrayLiteral),
}

impl ShellValueLiteral {
    pub(crate) fn fmt_for_tracing(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Scalar(s) => Self::fmt_scalar_for_tracing(s.as_str(), f),
            Self::Array(elements) => {
                write!(f, "(")?;
                for (i, element) in elements.0.iter().enumerate() {
                    if i > 0 {
                        write!(f, " ")?;
                    }
                    if let Some(key) = &element.key {
                        write!(f, "[")?;
                        Self::fmt_scalar_for_tracing(key.as_str(), f)?;
                        write!(f, "]{}=", if element.append { "+" } else { "" })?;
                    }
                    Self::fmt_scalar_for_tracing(element.value.as_str(), f)?;
                }
                write!(f, ")")
            }
        }
    }

    fn fmt_scalar_for_tracing(s: &str, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let processed = escape::quote_if_needed(s, escape::QuoteMode::SingleQuote);
        write!(f, "{processed}")
    }
}

impl Display for ShellValueLiteral {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.fmt_for_tracing(f)
    }
}

impl From<&str> for ShellValueLiteral {
    fn from(value: &str) -> Self {
        Self::Scalar(value.to_owned())
    }
}

impl From<String> for ShellValueLiteral {
    fn from(value: String) -> Self {
        Self::Scalar(value)
    }
}

impl From<Vec<&str>> for ShellValueLiteral {
    fn from(value: Vec<&str>) -> Self {
        Self::Array(ArrayLiteral(
            value
                .into_iter()
                .map(|s| ArrayElement::new(None, s.to_owned()))
                .collect(),
        ))
    }
}

impl From<Vec<String>> for ShellValueLiteral {
    fn from(value: Vec<String>) -> Self {
        Self::Array(ArrayLiteral(
            value
                .into_iter()
                .map(|s| ArrayElement::new(None, s))
                .collect(),
        ))
    }
}

/// An array literal.
#[derive(Clone, Debug)]
pub struct ArrayLiteral(pub(crate) Vec<ArrayElement<String>>);

impl ArrayLiteral {
    /// Returns an array literal with the given elements, in order. An element
    /// with a key is assigned at that key (`[key]=value`); one without is
    /// assigned at the next index.
    ///
    /// # Arguments
    ///
    /// * `elements` - The elements.
    pub const fn new(elements: Vec<ArrayElement<String>>) -> Self {
        Self(elements)
    }
}

impl FromIterator<(Option<String>, String)> for ArrayLiteral {
    fn from_iter<I: IntoIterator<Item = (Option<String>, String)>>(elements: I) -> Self {
        let elements = elements.into_iter();
        Self(
            elements
                .map(|(key, value)| ArrayElement::new(key, value))
                .collect(),
        )
    }
}

/// Adds a value to an array's element: to its text, or to its number.
///
/// # Arguments
///
/// * `existing` - The element's value.
/// * `value` - What to add.
/// * `treat_as_int` - Whether the array holds numbers.
fn append_to(existing: &mut String, value: &str, treat_as_int: bool) {
    if treat_as_int {
        let number = |text: &str| text.parse::<i64>().unwrap_or(0);
        *existing = number(existing).wrapping_add(number(value)).to_string();
    } else {
        rawbytes::append(existing, value);
    }
}

/// Works out the elements of a list that add to a value (`[a]+=2`): as in bash, to the one that the
/// associative array had before the list, whatever the list itself has for the key.
///
/// # Arguments
///
/// * `old` - The array before the list.
/// * `list` - The list.
/// * `treat_as_int` - Whether the array holds numbers.
fn added_to(old: &Keyed, list: ArrayLiteral, treat_as_int: bool) -> ArrayLiteral {
    let elements = list.0.into_iter().map(|element| {
        let brush_parser::ast::ArrayElement {
            key: Some(key),
            append: true,
            value: added,
        } = element
        else {
            return element;
        };
        let mut value = old.get(&key).cloned().unwrap_or_default();
        append_to(&mut value, &added, treat_as_int);
        brush_parser::ast::ArrayElement::new(Some(key), value)
    });
    ArrayLiteral(elements.collect())
}

/// Writes a key of an associative array as a declaration does.
///
/// # Arguments
///
/// * `key` - The key.
fn quoted_key(key: &str) -> Cow<'_, str> {
    // Without quotes it would stand for all elements.
    if key == "@" {
        return Cow::Borrowed("\"@\"");
    }
    escape::quote_if_needed(key, escape::QuoteMode::DoubleQuote)
}

/// Style for formatting a shell variable's value.
#[derive(Copy, Clone, Debug)]
pub enum FormatStyle {
    /// Basic formatting.
    Basic,
    /// Formatting as appropriate in the `declare` built-in command.
    DeclarePrint,
}

impl ShellValue {
    /// Returns whether or not the value is an indexed array, including a declared but unset one.
    pub const fn is_indexed_array(&self) -> bool {
        matches!(
            self,
            Self::IndexedArray(_)
                | Self::Unset(ShellValueUnsetType::IndexedArray)
                | Self::Dynamic {
                    array_type: ShellValueUnsetType::IndexedArray,
                    ..
                }
        )
    }

    /// Returns whether or not the value is an associative array, including a declared but unset
    /// one.
    pub const fn is_associative_array(&self) -> bool {
        matches!(
            self,
            Self::AssociativeArray(_)
                | Self::Unset(ShellValueUnsetType::AssociativeArray)
                | Self::Dynamic {
                    array_type: ShellValueUnsetType::AssociativeArray,
                    ..
                }
        )
    }

    /// Returns whether or not the value is an array.
    pub const fn is_array(&self) -> bool {
        self.is_indexed_array() || self.is_associative_array()
    }

    /// Returns which kind of array the value is; untyped if it's none.
    pub const fn array_type(&self) -> ShellValueUnsetType {
        if self.is_indexed_array() {
            ShellValueUnsetType::IndexedArray
        } else if self.is_associative_array() {
            ShellValueUnsetType::AssociativeArray
        } else {
            ShellValueUnsetType::Untyped
        }
    }

    /// Returns whether or not the value is set.
    pub const fn is_set(&self) -> bool {
        !matches!(self, Self::Unset(_))
    }

    /// Returns a new indexed array value constructed from the given slice of owned strings.
    ///
    /// # Arguments
    ///
    /// * `values` - The slice of strings to construct the indexed array from.
    pub fn indexed_array_from_strings<S>(values: S) -> Self
    where
        S: IntoIterator<Item = String>,
    {
        let mut owned_values = Elements::new();
        for (i, value) in values.into_iter().enumerate() {
            owned_values.insert(i as u64, value);
        }

        Self::IndexedArray(owned_values)
    }

    /// Returns a new indexed array value constructed from the given slice of unowned strings.
    ///
    /// # Arguments
    ///
    /// * `values` - The slice of strings to construct the indexed array from.
    pub fn indexed_array_from_strs(values: &[&str]) -> Self {
        let mut owned_values = Elements::new();
        for (i, value) in values.iter().enumerate() {
            owned_values.insert(i as u64, (*value).to_string());
        }

        Self::IndexedArray(owned_values)
    }

    /// Returns a new indexed array value constructed from the given literals.
    ///
    /// # Arguments
    ///
    /// * `literals` - The literals to construct the indexed array from.
    pub fn indexed_array_from_literals(literals: ArrayLiteral) -> Self {
        Self::indexed_array(literals, false)
    }

    fn indexed_array(literals: ArrayLiteral, treat_as_int: bool) -> Self {
        let mut values = Elements::new();
        Self::update_indexed_array_from_literals(&mut values, literals, treat_as_int);

        Self::IndexedArray(values)
    }

    fn update_indexed_array_from_literals(
        existing_values: &mut Elements,
        literal_values: ArrayLiteral,
        treat_as_int: bool,
    ) {
        let mut new_key: u64 = existing_values
            .last()
            .map_or(0, |(largest_index, _)| largest_index.wrapping_add(1));

        for element in literal_values.0 {
            if let Some(key) = element.key {
                new_key = key.parse().unwrap_or(0);
            }

            if element.append {
                existing_values.change(new_key, |existing_value| {
                    append_to(existing_value, &element.value, treat_as_int);
                });
            } else {
                existing_values.insert(new_key, element.value);
            }
            new_key = new_key.wrapping_add(1);
        }
    }

    /// Returns a new associative array value constructed from the given literals.
    ///
    /// # Arguments
    ///
    /// * `literals` - The literals to construct the associative array from.
    pub fn associative_array_from_literals(literals: ArrayLiteral) -> Result<Self, error::Error> {
        Self::associative_array(Keyed::new(), literals, false)
    }

    fn associative_array(
        mut values: Keyed,
        literals: ArrayLiteral,
        treat_as_int: bool,
    ) -> Result<Self, error::Error> {
        Self::update_associative_array_from_literals(&mut values, literals, treat_as_int)?;

        Ok(Self::AssociativeArray(values))
    }

    fn update_associative_array_from_literals(
        existing_values: &mut Keyed,
        literal_values: ArrayLiteral,
        treat_as_int: bool,
    ) -> Result<(), error::Error> {
        let mut current_key = None;
        for element in literal_values.0 {
            if let Some(current_key) = current_key.take() {
                if element.key.is_some() {
                    return error::unimp("misaligned keys/values in associative array literal");
                }
                existing_values.insert(current_key, element.value);
            } else if let Some(key) = element.key {
                if element.append {
                    let existing_value = existing_values.get_or_default(key);
                    append_to(existing_value, &element.value, treat_as_int);
                } else {
                    existing_values.insert(key, element.value);
                }
            } else {
                current_key = Some(element.value);
            }
        }

        if let Some(current_key) = current_key {
            existing_values.insert(current_key, String::new());
        }

        Ok(())
    }

    /// Formats the value using the given style.
    ///
    /// # Arguments
    ///
    /// * `style` - The style to use for formatting the value.
    pub fn format(
        &self,
        style: FormatStyle,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> Result<Cow<'_, str>, error::Error> {
        match self {
            Self::Unset(_) => Ok("".into()),
            Self::String(s) => match style {
                FormatStyle::Basic => Ok(escape::quote_if_needed(
                    s.as_str(),
                    escape::QuoteMode::SingleQuote,
                )),
                FormatStyle::DeclarePrint => {
                    Ok(escape::force_quote(s.as_str(), escape::QuoteMode::DoubleQuote).into())
                }
            },
            Self::AssociativeArray(values) => {
                let mut result = String::new();
                result.push('(');

                for (key, value) in values.iter() {
                    let formatted_key = quoted_key(key);
                    let formatted_value =
                        escape::force_quote(value.as_str(), escape::QuoteMode::DoubleQuote);

                    // N.B. We include an unconditional trailing space character (even after the
                    // last entry in the associative array) to match standard
                    // output behavior.
                    write!(result, "[{formatted_key}]={formatted_value} ")?;
                }

                result.push(')');
                Ok(result.into())
            }
            Self::IndexedArray(values) => {
                let mut result = String::new();
                result.push('(');

                for (i, (key, value)) in values.iter().enumerate() {
                    if i > 0 {
                        result.push(' ');
                    }

                    let formatted_value =
                        escape::force_quote(value.as_str(), escape::QuoteMode::DoubleQuote);
                    write!(result, "[{key}]={formatted_value}")?;
                }

                result.push(')');
                Ok(result.into())
            }
            Self::Dynamic { getter, .. } => {
                let dynamic_value = getter(shell);
                let result = dynamic_value.format(style, shell)?.to_string();
                Ok(result.into())
            }
        }
    }

    /// Returns the elements as `${name[@]@K}` writes them: each key with its value, quoted as in
    /// a declaration.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    pub(crate) fn quoted_pairs(&self, shell: &Shell<impl extensions::ShellExtensions>) -> String {
        let is_associative = matches!(self, Self::AssociativeArray(_));
        let mut text = String::new();
        for (key, value) in self.element_pairs(shell) {
            text.push_str(&quoted_key(&key));
            text.push(' ');
            text.push_str(&escape::force_quote(&value, escape::QuoteMode::DoubleQuote));
            text.push(' ');
        }
        // As in a declaration, only an associative array's has the blank after the last one.
        if !is_associative {
            text.pop();
        }
        text
    }

    /// Returns the keys and values of the elements in this variable.
    ///
    /// # Arguments
    ///
    /// * `shell` - The shell.
    pub(crate) fn element_pairs(
        &self,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> Vec<(String, String)> {
        let keys = self.element_keys(shell);
        keys.into_iter().zip(self.element_values(shell)).collect()
    }

    /// Tries to retrieve the value stored at the given index in this variable.
    ///
    /// # Arguments
    ///
    /// * `index` - The index at which to retrieve the value.
    pub fn get_at(
        &self,
        index: &str,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> Result<Option<Cow<'_, str>>, error::Error> {
        match self {
            Self::Unset(_) => Ok(None),
            Self::String(s) => {
                if index.parse::<u64>().unwrap_or(0) == 0 {
                    Ok(Some(Cow::Borrowed(s)))
                } else {
                    Ok(None)
                }
            }
            Self::AssociativeArray(values) => {
                Ok(values.get(index).map(|s| Cow::Borrowed(s.as_str())))
            }
            Self::IndexedArray(values) => {
                let key = get_key_for_indexed_array(values, index)?;
                Ok(values.get(key).map(|s| Cow::Borrowed(s.as_str())))
            }
            Self::Dynamic { getter, .. } => {
                let dynamic_value = getter(shell);
                let result = dynamic_value.get_at(index, shell)?;
                Ok(result.map(|s| s.to_string().into()))
            }
        }
    }

    /// Returns the keys of the elements in this variable.
    pub fn element_keys(&self, shell: &Shell<impl extensions::ShellExtensions>) -> Vec<String> {
        match self {
            Self::Unset(_) => vec![],
            Self::String(_) => vec!["0".to_owned()],
            Self::AssociativeArray(array) => array.keys().map(|k| k.to_owned()).collect(),
            Self::IndexedArray(array) => array.keys().map(|k| k.to_string()).collect(),
            Self::Dynamic { getter, .. } => getter(shell).element_keys(shell),
        }
    }

    /// Returns the values of the elements in this variable.
    pub fn element_values(&self, shell: &Shell<impl extensions::ShellExtensions>) -> Vec<String> {
        match self {
            Self::Unset(_) => vec![],
            Self::String(s) => vec![s.to_owned()],
            Self::AssociativeArray(array) => array.values().map(|v| v.to_owned()).collect(),
            Self::IndexedArray(array) => array.values().map(|v| v.to_owned()).collect(),
            Self::Dynamic { getter, .. } => getter(shell).element_values(shell),
        }
    }

    /// Converts this value to a string.
    pub fn to_cow_str(&self, shell: &Shell<impl extensions::ShellExtensions>) -> Cow<'_, str> {
        self.try_get_cow_str(shell).unwrap_or(Cow::Borrowed(""))
    }

    fn to_cow_str_without_dynamic_support(&self) -> Cow<'_, str> {
        self.try_get_cow_str_without_dynamic_support()
            .unwrap_or(Cow::Borrowed(""))
    }

    /// Tries to convert this value to a string; returns `None` if the value is unset
    /// or otherwise doesn't exist.
    pub fn try_get_cow_str(
        &self,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> Option<Cow<'_, str>> {
        match self {
            Self::Dynamic { getter, .. } => {
                let dynamic_value = getter(shell);
                dynamic_value
                    .try_get_cow_str(shell)
                    .map(|s| s.to_string().into())
            }
            _ => self.try_get_cow_str_without_dynamic_support(),
        }
    }

    fn try_get_cow_str_without_dynamic_support(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Unset(_) => None,
            Self::String(s) => Some(Cow::Borrowed(s.as_str())),
            Self::AssociativeArray(values) => values.get("0").map(|s| Cow::Borrowed(s.as_str())),
            Self::IndexedArray(values) => values.get(0).map(|s| Cow::Borrowed(s.as_str())),
            Self::Dynamic { .. } => None,
        }
    }

    /// Formats this value as a program string usable in an assignment.
    ///
    /// # Arguments
    ///
    /// * `index` - The index at which to retrieve the value, if indexing is to be performed.
    pub fn to_assignable_str(
        &self,
        index: Option<&str>,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> Result<String, error::Error> {
        match self {
            Self::Unset(_) => Ok(String::new()),
            Self::String(s) => Ok(escape::force_quote(
                s.as_str(),
                escape::QuoteMode::SingleQuote,
            )),
            Self::AssociativeArray(_) | Self::IndexedArray(_) => {
                if let Some(index) = index {
                    if let Ok(Some(value)) = self.get_at(index, shell) {
                        Ok(escape::force_quote(
                            value.as_ref(),
                            escape::QuoteMode::SingleQuote,
                        ))
                    } else {
                        Ok(String::new())
                    }
                } else {
                    Ok(self.format(FormatStyle::DeclarePrint, shell)?.into_owned())
                }
            }
            Self::Dynamic { getter, .. } => getter(shell).to_assignable_str(index, shell),
        }
    }
}

fn get_key_for_indexed_array(values: &Elements, index_str: &str) -> Result<u64, error::Error> {
    // A negative index is relative to one greater than the maximum index (not the element count,
    // which differs for sparse arrays).
    let end = values.last().map_or(0, |(k, _)| k.saturating_add(1));
    index_before(end, index_str)
}

/// Works out the index that a subscript means in an indexed array.
///
/// # Arguments
///
/// * `end` - The index after the array's last element, which negative ones count back from.
/// * `index_str` - The subscript, evaluated.
fn index_before(end: u64, index_str: &str) -> Result<u64, error::Error> {
    let mut index_value = index_str.parse::<i64>().unwrap_or(0);

    if index_value < 0 {
        index_value = index_value.saturating_add(i64::try_from(end).unwrap_or(i64::MAX));
        if index_value < 0 {
            return Err(error::ErrorKind::ArrayIndexOutOfRange(index_str.to_owned()).into());
        }
    }

    // Now that we've confirmed that the index is non-negative, we can safely convert it
    // to a u64 without any fuss.
    #[expect(clippy::cast_sign_loss)]
    Ok(index_value as u64)
}

impl From<&str> for ShellValue {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<&String> for ShellValue {
    fn from(value: &String) -> Self {
        Self::String(value.clone())
    }
}

impl From<String> for ShellValue {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<OsString> for ShellValue {
    fn from(value: OsString) -> Self {
        Self::String(crate::rawbytes::os_text(&value).into_owned())
    }
}

impl From<Vec<String>> for ShellValue {
    fn from(values: Vec<String>) -> Self {
        Self::indexed_array_from_strings(values)
    }
}

impl From<Vec<&str>> for ShellValue {
    fn from(values: Vec<&str>) -> Self {
        Self::indexed_array_from_strs(values.as_slice())
    }
}
