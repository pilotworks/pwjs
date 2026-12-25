//! The types that live in the GC heap, other than objects.

use std::cell::Cell as StdCell;

use pwjs_gc::{Cell, Gc};

use crate::code::Code;
use crate::object::Object;
use crate::property::PropertyKey;
use crate::rooted::ValueList;
use crate::structure::Structure;
use crate::value::Value;

/// A string of UTF-16 code units, possibly with lone surrogates.
///
/// Always flat for now. Latin-1 storage and ropes are part of milestone M7, so
/// only [`Self::units`] may depend on the representation.
pub struct JsString {
    units: Box<[u16]>,
    /// This string as a property key, once something needed that.
    pub(crate) key: StdCell<Option<PropertyKey>>,
}

impl JsString {
    pub fn new(units: impl Into<Box<[u16]>>) -> Self {
        Self {
            units: units.into(),
            key: StdCell::new(None),
        }
    }

    pub fn units(&self) -> &[u16] {
        &self.units
    }

    /// Replaces lone surrogates.
    pub fn to_string_lossy(&self) -> String {
        String::from_utf16_lossy(&self.units)
    }
}

/// The getter and setter of an accessor property, `undefined` where missing.
pub(crate) struct Accessor {
    pub get: Value,
    pub set: Value,
}

/// The state of a `for...in` loop: the keys to visit, with the object that has
/// each property.
pub(crate) struct KeyIterator {
    pub keys: Vec<(PropertyKey, Gc<Object>)>,
    pub next: StdCell<usize>,
}

/// The captured variables of one scope.
pub(crate) struct Environment {
    pub parent: Option<Gc<Environment>>,
    slots: Box<[StdCell<Value>]>,
}

impl Environment {
    /// Creates an environment whose variables are all uninitialized.
    pub fn new(parent: Option<Gc<Environment>>, count: usize) -> Self {
        let slots = vec![StdCell::new(Value::EMPTY); count].into();
        Self { parent, slots }
    }

    /// Returns a copy that shares nothing but the parent.
    pub fn duplicate(&self) -> Self {
        Self {
            parent: self.parent,
            slots: self.slots.clone(),
        }
    }

    pub fn get(&self, slot: usize) -> Value {
        self.slots[slot].get()
    }

    // The write barrier goes here.
    pub fn set(&self, slot: usize, value: Value) {
        self.slots[slot].set(value);
    }
}

macro_rules! cells {
    ($($type:ty = $kind:literal,)*) => {
        $(
            // SAFETY: all cell types are in this list, each with a kind of its
            // own.
            unsafe impl Cell for $type {
                const KIND: u8 = $kind;
            }
        )*
    };
}

cells! {
    JsString = 0,
    Object = 1,
    Accessor = 2,
    Environment = 3,
    Code = 4,
    Structure = 5,
    ValueList = 6,
    KeyIterator = 7,
}
