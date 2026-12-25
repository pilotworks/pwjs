//! The types that live in the GC heap.

use std::cell::Cell as StdCell;

use pwjs_gc::{Cell, Gc};

use crate::code::Code;
use crate::value::Value;

/// A string of UTF-16 code units, possibly with lone surrogates.
///
/// Always flat for now. Latin-1 storage and ropes are part of milestone M7, so
/// only [`Self::units`] may depend on the representation.
pub struct JsString(Box<[u16]>);

impl JsString {
    pub fn new(units: impl Into<Box<[u16]>>) -> Self {
        Self(units.into())
    }

    pub fn units(&self) -> &[u16] {
        &self.0
    }

    /// Replaces lone surrogates.
    pub fn to_string_lossy(&self) -> String {
        String::from_utf16_lossy(&self.0)
    }
}

/// A function written in JS.
pub struct Function {
    pub(crate) code: Gc<Code>,
    /// The environment it was created in. `None` at the top level.
    pub(crate) env: Option<Gc<Environment>>,
}

impl Function {
    pub fn name(&self) -> &str {
        &self.code.name
    }
}

type NativeCall = Box<dyn Fn(&[Value]) -> Value>;

/// A function that the host provides.
pub struct NativeFunction {
    pub(crate) name: String,
    pub(crate) call: NativeCall,
}

impl NativeFunction {
    pub fn name(&self) -> &str {
        &self.name
    }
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

// SAFETY, for all of these: every type has a kind of its own.
// SAFETY: see above.
unsafe impl Cell for JsString {
    const KIND: u8 = 0;
}
// SAFETY: see above.
unsafe impl Cell for Function {
    const KIND: u8 = 1;
}
// SAFETY: see above.
unsafe impl Cell for NativeFunction {
    const KIND: u8 = 2;
}
// SAFETY: see above.
unsafe impl Cell for Environment {
    const KIND: u8 = 3;
}
// SAFETY: see above.
unsafe impl Cell for Code {
    const KIND: u8 = 4;
}
