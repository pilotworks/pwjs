//! Global variables: the declarations of all scripts, and the properties of the
//! global object.
//!
//! Both are in one table. Code refers to a name by its index, so it does not
//! have to look the name up each time.

use std::collections::HashMap;

use crate::error::ErrorKind;
use crate::property::{Attributes, PropertyKey, Slot};
use crate::value::Value;

pub(crate) struct Global {
    /// A `let` or `const`, which hides the property.
    pub lexical: Option<Lexical>,
    pub property: Option<Slot>,
    /// Orders the properties by when they were created.
    created: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct Lexical {
    pub is_const: bool,
    /// Empty while uninitialized.
    pub value: Value,
}

#[derive(Default)]
pub(crate) struct Globals {
    indices: HashMap<PropertyKey, u32>,
    globals: Vec<Global>,
    created: u64,
}

type Failure = (ErrorKind, &'static str);

impl Globals {
    /// Returns the index for `key`, which stays the same from then on.
    pub fn index_of(&mut self, key: PropertyKey) -> u32 {
        *self.indices.entry(key).or_insert_with(|| {
            self.globals.push(Global {
                lexical: None,
                property: None,
                created: 0,
            });
            self.globals.len() as u32 - 1
        })
    }

    pub fn iter(&self) -> impl Iterator<Item = (PropertyKey, &Global)> {
        self.indices
            .iter()
            .map(|(key, index)| (*key, self.get(*index)))
    }

    pub fn get(&self, index: u32) -> &Global {
        &self.globals[index as usize]
    }

    pub fn get_mut(&mut self, index: u32) -> &mut Global {
        &mut self.globals[index as usize]
    }

    pub fn property(&self, key: PropertyKey) -> Option<Slot> {
        self.get(*self.indices.get(&key)?).property
    }

    pub fn set_property(&mut self, key: PropertyKey, property: Option<Slot>) {
        let index = self.index_of(key);
        self.set_property_at(index, property);
    }

    fn set_property_at(&mut self, index: u32, property: Option<Slot>) {
        self.created += 1;
        let created = self.created;
        let global = self.get_mut(index);
        if global.property.is_none() {
            global.created = created;
        }
        global.property = property;
    }

    /// Returns the keys of all properties, oldest first.
    pub fn property_keys(&self) -> Vec<PropertyKey> {
        let keys = self.indices.iter().filter_map(|(key, index)| {
            let global = self.get(*index);
            global.property.map(|_| (global.created, *key))
        });
        let mut keys: Vec<_> = keys.collect();
        keys.sort_unstable_by_key(|(created, _)| *created);
        keys.into_iter().map(|(_, key)| key).collect()
    }

    /// Checks whether a script may declare this name with `var`, or as a
    /// function.
    /// `is_extensible` is whether new properties are possible.
    pub fn check_var(
        &self,
        index: u32,
        is_function: bool,
        is_extensible: bool,
    ) -> Result<(), Failure> {
        let global = self.get(index);
        if global.lexical.is_some() {
            return Err((ErrorKind::SyntaxError, "is already declared"));
        }
        match global.property {
            Some(property) if is_function => {
                let attributes = property.attributes;
                let replaceable = attributes.has(Attributes::CONFIGURABLE)
                    || attributes.has(Attributes::WRITABLE | Attributes::ENUMERABLE);
                if replaceable {
                    Ok(())
                } else {
                    Err((ErrorKind::TypeError, "cannot be redefined"))
                }
            }
            None if !is_extensible => Err((ErrorKind::TypeError, "cannot be added")),
            _ => Ok(()),
        }
    }

    /// Checks whether a script may declare this name with `let` or `const`.
    pub fn check_lexical(&self, index: u32) -> Result<(), Failure> {
        let global = self.get(index);
        let is_fixed = |slot: Slot| !slot.attributes.has(Attributes::CONFIGURABLE);
        if global.lexical.is_some() || global.property.is_some_and(is_fixed) {
            return Err((ErrorKind::SyntaxError, "is already declared"));
        }
        Ok(())
    }

    /// Declares a `var` or function. A function replaces what is there, while a
    /// `var` keeps its value.
    pub fn declare_var(&mut self, index: u32, is_function: bool, is_deletable: bool) {
        let global = self.get(index);
        let keeps_attributes = |slot: Slot| !slot.attributes.has(Attributes::CONFIGURABLE);
        let keep = match global.property {
            Some(slot) => !is_function || keeps_attributes(slot),
            None => false,
        };
        if !keep {
            let value = Value::UNDEFINED;
            let attributes = Attributes::WRITABLE
                | Attributes::ENUMERABLE
                | Attributes::when(is_deletable, Attributes::CONFIGURABLE);
            self.set_property_at(index, Some(Slot { value, attributes }));
        }
    }

    pub fn declare_lexical(&mut self, index: u32, is_const: bool) {
        let value = Value::EMPTY;
        self.get_mut(index).lexical = Some(Lexical { is_const, value });
    }

    /// Gives a variable that was just declared its first value.
    pub fn initialize(&mut self, index: u32, value: Value) {
        let global = self.get_mut(index);
        if let Some(lexical) = &mut global.lexical {
            lexical.value = value;
        } else if let Some(property) = &mut global.property {
            property.value = value;
        }
    }
}
