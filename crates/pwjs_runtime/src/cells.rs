//! The types that live in the GC heap, other than objects.

use std::cell::{Cell as StdCell, OnceCell};

use num_bigint::BigInt;
use pwjs_gc::{Cell, Gc, Tracer, remember};

use crate::code::Code;
use crate::collections::WeakTable;
use crate::modules::ImportBinding;
use crate::object::Object;
use crate::property::PropertyKey;
use crate::slots::Slots;
use crate::structure::Structure;
use crate::value::Value;
use crate::weak_refs::WeakCell;

/// A string of UTF-16 code units, possibly with lone surrogates.
///
/// Joining two long strings only refers to both, which is called a rope. The first use of
/// the units puts them together, so only this type knows about ropes.
pub struct JsString {
    length: usize,
    /// Empty as long as this is a rope.
    units: OnceCell<Box<[u16]>>,
    parts: StdCell<Option<(Gc<JsString>, Gc<JsString>)>>,
    /// This string as a property key, once something needed that.
    key: StdCell<Option<PropertyKey>>,
}

thread_local! {
    /// Bytes from ropes that were put together, which the heap does not know about yet.
    static FLATTENED: StdCell<usize> = const { StdCell::new(0) };
}

impl JsString {
    /// Shorter results are not worth a rope.
    const MIN_ROPE: usize = 24;

    pub fn new(units: impl Into<Box<[u16]>>) -> Self {
        let units = units.into();
        Self {
            length: units.len(),
            units: units.into(),
            parts: StdCell::new(None),
            key: StdCell::new(None),
        }
    }

    /// Joins two strings.
    pub(crate) fn join(a: Gc<JsString>, b: Gc<JsString>) -> Self {
        let length = a.length + b.length;
        if length < Self::MIN_ROPE {
            return Self::new([a.units(), b.units()].concat());
        }
        Self {
            length,
            units: OnceCell::new(),
            parts: StdCell::new(Some((a, b))),
            key: StdCell::new(None),
        }
    }

    /// Returns the bytes that ropes took since the last call.
    pub(crate) fn take_flattened_bytes() -> usize {
        FLATTENED.take()
    }

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    #[inline]
    pub fn units(&self) -> &[u16] {
        match self.units.get() {
            Some(units) => units,
            None => self.flatten(),
        }
    }

    #[cold]
    fn flatten(&self) -> &[u16] {
        let (first, last) = self.parts.get().expect("a string without units is a rope");
        // From the end, as ropes usually grow there. Not recursive, as they can be deep.
        let mut units = vec![0; self.length];
        let mut end = self.length;
        let mut open = vec![first, last];
        while let Some(string) = open.pop() {
            if let Some(part) = string.units.get() {
                units[end - part.len()..end].copy_from_slice(part);
                end -= part.len();
            } else if let Some((first, last)) = string.parts.get() {
                open.extend([first, last]);
            }
        }
        FLATTENED.set(FLATTENED.get() + size_of_val(&*units));
        self.parts.set(None);
        self.units.get_or_init(|| units.into())
    }

    pub(crate) fn key(&self) -> Option<PropertyKey> {
        self.key.get()
    }

    pub(crate) fn set_key(&self, key: PropertyKey) {
        remember((&raw const *self).addr());
        self.key.set(Some(key));
    }

    /// Returns both parts of a rope, for the GC.
    pub(crate) fn parts(&self) -> Option<(Gc<JsString>, Gc<JsString>)> {
        self.parts.get()
    }

    /// Replaces lone surrogates.
    pub fn to_string_lossy(&self) -> String {
        String::from_utf16_lossy(self.units())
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
    pub(crate) slots: Slots,
}

impl Environment {
    /// Creates an environment whose variables are all uninitialized.
    pub fn new(parent: Option<Gc<Environment>>, count: usize) -> Self {
        let slots = Slots::new();
        (0..count).for_each(|_| slots.push(Value::EMPTY));
        Self { parent, slots }
    }

    /// Returns a copy that shares nothing but the parent.
    pub fn duplicate(&self) -> Self {
        let slots = Slots::new();
        self.slots.iter().for_each(|value| slots.push(value));
        Self {
            parent: self.parent,
            slots,
        }
    }

    /// The write barrier.
    pub fn mark_dirty(&self) {
        self.slots.mark_dirty();
    }

    pub fn get(&self, slot: usize) -> Value {
        self.slots.get(slot)
    }

    pub fn set(&self, slot: usize, value: Value) {
        self.slots.set(slot, value);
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
            self.units.get().map_or(0, |units| size_of_val(&**units))
        }
    }
    Object = 1 {
        const HAS_CHANGING: bool = true;

        fn can_change(&self) -> bool {
            self.kind.can_change()
        }

        fn extra_bytes(&self) -> usize {
            self.storage_bytes()
        }
    }
    Accessor = 2 {}
    Environment = 3 {
        fn extra_bytes(&self) -> usize {
            self.slots.len() * size_of::<Value>()
        }
    }
    Code = 4 {
        const HAS_WEAK: bool = true;
        const HAS_CHANGING: bool = true;

        fn can_change(&self) -> bool {
            !self.templates.is_empty() || self.jit.has_cells()
        }

        fn clear_weak(&self, tracer: &Tracer<'_>) {
            self.ics.iter().for_each(|ic| ic.clear_dead(tracer));
            self.call_ics.iter().for_each(|ic| ic.clear_dead(tracer));
        }

        fn extra_bytes(&self) -> usize {
            size_of_val(&*self.words) + size_of_val(&*self.ics) + size_of_val(&*self.call_ics)
        }
    }
    Structure = 5 {
        const HAS_WEAK: bool = true;
        const HAS_CHANGING: bool = true;

        fn can_change(&self) -> bool {
            self.is_dictionary
        }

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
