//! The types that live in the GC heap, other than objects.

use std::cell::Cell as StdCell;

use num_bigint::BigInt;
use pwjs_gc::{Cell, Gc, Tracer};

use crate::code::Code;
use crate::collections::WeakTable;
use crate::modules::ImportBinding;
use crate::object::Object;
use crate::property::PropertyKey;
use crate::structure::Structure;
use crate::value::Value;
use crate::weak_refs::WeakCell;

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

/// A symbol, which is equal to nothing but itself.
pub struct Symbol {
    pub(crate) description: Option<Gc<JsString>>,
    /// Whether it comes from `Symbol.for`, with the description as its key.
    pub(crate) is_registered: bool,
    /// Whether this is not a JS symbol but a private name such as `#name`, which is
    /// the description. A property with such a key is a private member of the object.
    pub(crate) is_private: bool,
}

impl Symbol {
    pub fn description(&self) -> Option<String> {
        self.description.map(|text| text.to_string_lossy())
    }

    /// <https://tc39.es/ecma262/#sec-symboldescriptivestring>
    pub(crate) fn descriptive_string(&self) -> Vec<u16> {
        let mut text: Vec<u16> = "Symbol(".encode_utf16().collect();
        if let Some(description) = &self.description {
            text.extend_from_slice(description.units());
        }
        text.push(u16::from(b')'));
        text
    }
}

/// <https://tc39.es/ecma262/#sec-ecmascript-language-types-bigint-type>
pub struct JsBigInt(pub(crate) BigInt);

impl JsBigInt {
    /// Returns the number in base 10.
    pub fn to_decimal(&self) -> String {
        self.0.to_string()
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
    pub(crate) slots: Box<[StdCell<Value>]>,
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
    ($($type:ty = $kind:literal { $($extra:tt)* })*) => {
        $(
            // SAFETY: all cell types are in this list, each with a kind of its
            // own.
            unsafe impl Cell for $type {
                const KIND: u8 = $kind;

                $($extra)*
            }
        )*
    };
}

cells! {
    JsString = 0 {
        fn extra_bytes(&self) -> usize {
            size_of_val(&*self.units)
        }
    }
    Object = 1 {
        fn extra_bytes(&self) -> usize {
            self.storage_bytes()
        }
    }
    Accessor = 2 {}
    Environment = 3 {
        fn extra_bytes(&self) -> usize {
            size_of_val(&*self.slots)
        }
    }
    Code = 4 {
        fn extra_bytes(&self) -> usize {
            size_of_val(&*self.words)
        }
    }
    Structure = 5 {
        const HAS_WEAK: bool = true;

        fn clear_weak(&self, tracer: &Tracer<'_>) {
            self.clear_transitions(tracer);
        }

        fn extra_bytes(&self) -> usize {
            self.table_bytes()
        }
    }
    KeyIterator = 6 {
        fn extra_bytes(&self) -> usize {
            size_of_val(&*self.keys)
        }
    }
    Symbol = 7 {}
    JsBigInt = 8 {
        fn extra_bytes(&self) -> usize {
            self.0.bits() as usize / 8
        }
    }
    ImportBinding = 11 {}
    WeakCell = 10 {
        const HAS_WEAK: bool = true;

        fn clear_weak(&self, tracer: &Tracer<'_>) {
            self.clear_dead(tracer);
        }
    }
    WeakTable = 9 {
        const HAS_WEAK: bool = true;
        const HAS_EPHEMERONS: bool = true;

        fn clear_weak(&self, tracer: &Tracer<'_>) {
            self.clear_dead(tracer);
        }

        fn trace_ephemerons(&self, tracer: &mut Tracer<'_>) {
            self.trace_values(tracer);
        }

        fn extra_bytes(&self) -> usize {
            self.bytes()
        }
    }
}
