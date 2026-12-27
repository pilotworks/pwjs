//! Inline caches for properties with a fixed name.
//!
//! Each instruction that reads or writes such a property remembers the structures it has
//! seen, with where the property was. The structure of an object decides about its own
//! properties and which prototype it has, but not about the properties of prototypes. Those
//! are covered by [`Vm::prototype_epoch`], which changes whenever a property of any
//! prototype is added, removed or changes its attributes.
//!
//! The caches refer to structures and objects weakly, see [`PropertyIc::clear_dead`].

use std::cell::{Cell, OnceCell};
use std::mem::offset_of;

use pwjs_gc::{AnyGc, Gc, Tracer};

use pwjs_syntax::ast::FunctionKind;

use crate::cells::JsString;
use crate::code::Code;
use crate::error::Throw;
use crate::jit::Property;
use crate::object::{Object, ObjectKind, push_slot, use_inline_slots};
use crate::property::{Attributes, PropertyKey, Slot};
use crate::slots::InlineSlots;
use crate::structure::Structure;
use crate::typed_arrays::numeric_index;
use crate::value::Value;
use crate::vm::Vm;

/// How many structures an instruction remembers after the first one.
const MORE: usize = 3;

#[derive(Clone, Copy, Default)]
struct Entry {
    /// The structure that an object must have. `None` in unused entries.
    structure: Option<Gc<Structure>>,
    found: Found,
}

#[derive(Clone, Copy, Default)]
enum Found {
    /// In this slot of the object, as a value that can be assigned.
    Own(u32),
    /// The same for reading only.
    OwnReadOnly(u32),
    /// In a slot of a prototype. The flag is set if that is a getter.
    Prototype {
        holder: Gc<Object>,
        slot: u32,
        epoch: u32,
        is_accessor: bool,
    },
    /// Nowhere.
    Absent { epoch: u32 },
    /// Not there yet. Assigning adds the property, and leads to this structure.
    Added { next: Gc<Structure>, epoch: u32 },
    /// The same for defining, which does not look at prototypes.
    Defined(Gc<Structure>),
    /// The `length` of an array, whatever its structure is.
    ArrayLength,
    /// The `length` of a string.
    StringLength,
    /// A method of strings.
    OfString {
        holder: Gc<Object>,
        slot: u32,
        epoch: u32,
    },
    #[default]
    Unused,
}

#[derive(Default)]
pub struct PropertyIc {
    /// The first entry in a form for machine code, if it is about an own property.
    fast: Fast,
    first: Cell<Entry>,
    rest: OnceCell<Box<[Cell<Entry>; MORE]>>,
    /// Which entry of `rest` to replace next.
    next: Cell<u8>,
}

#[derive(Default)]
#[repr(C)]
struct Fast {
    /// The address of the structure, or 0.
    structure: Cell<usize>,
    slot: Cell<usize>,
    /// For [`Found::Added`] and [`Found::Defined`]: the address of the structure before, or 0,
    /// and of the one after.
    before: Cell<usize>,
    after: Cell<usize>,
    epoch: Cell<u32>,
}

/// Marks an epoch that no entry can rely on.
const NO_EPOCH: u32 = u32::MAX;

impl PropertyIc {
    pub(crate) const FAST_STRUCTURE: usize = offset_of!(Self, fast) + offset_of!(Fast, structure);
    pub(crate) const FAST_SLOT: usize = offset_of!(Self, fast) + offset_of!(Fast, slot);
    pub(crate) const FAST_BEFORE: usize = offset_of!(Self, fast) + offset_of!(Fast, before);
    pub(crate) const FAST_AFTER: usize = offset_of!(Self, fast) + offset_of!(Fast, after);
    pub(crate) const FAST_EPOCH: usize = offset_of!(Self, fast) + offset_of!(Fast, epoch);

    fn set_first(&self, entry: Entry) {
        self.first.set(entry);
        let (structure, slot) = match (entry.structure, entry.found) {
            (Some(structure), Found::Own(slot)) => (AnyGc::from(structure).addr(), slot as usize),
            _ => (0, 0),
        };
        self.fast.structure.set(structure);
        self.fast.slot.set(slot);
        let (after, epoch) = match entry.found {
            Found::Added { next, epoch } => (Some(next), epoch),
            Found::Defined(next) => (Some(next), 0),
            _ => (None, 0),
        };
        let before = entry.structure.filter(|_| after.is_some());
        let address = |structure: Option<Gc<Structure>>| {
            structure.map_or(0, |structure| AnyGc::from(structure).addr())
        };
        self.fast.before.set(address(before));
        self.fast.after.set(address(after));
        self.fast.epoch.set(epoch);
    }

    /// Reads a property if that takes neither a getter nor anything new.
    pub(crate) fn load_quietly(&self, base: Value, prototype_epoch: u32) -> Option<Value> {
        let Some(object) = base.downcast::<Object>() else {
            let string = base.downcast::<JsString>()?;
            return match self.first.get().found {
                Found::StringLength => Some(Value::from_f64(string.len() as f64)),
                Found::OfString {
                    holder,
                    slot,
                    epoch,
                } if epoch == prototype_epoch => Some(holder.slots.get(slot as usize)),
                _ => None,
            };
        };
        if let (Found::ArrayLength, ObjectKind::Array(length)) =
            (self.first.get().found, &object.kind)
        {
            return Some(Value::from_f64(f64::from(length.value.get())));
        }
        if object.is_incomplete.get() {
            return None;
        }
        match self.find(object.structure.get())? {
            Found::Own(slot) | Found::OwnReadOnly(slot) => Some(object.slots.get(slot as usize)),
            Found::Prototype {
                holder,
                slot,
                epoch,
                is_accessor: false,
            } if epoch == prototype_epoch => Some(holder.slots.get(slot as usize)),
            Found::Absent { epoch } if epoch == prototype_epoch => Some(Value::UNDEFINED),
            _ => None,
        }
    }

    /// Reads an own property, if the first entry is about that. Covers most cases.
    #[inline(always)]
    pub fn load_own(&self, object: &Object) -> Option<Value> {
        let entry = self.first.get();
        match entry.found {
            Found::Own(slot) if entry.structure == Some(object.structure.get()) => {
                Some(object.slots.get(slot as usize))
            }
            _ => None,
        }
    }

    /// Assigns an own property that exists already. Returns whether it did.
    #[inline(always)]
    pub fn store_own(&self, object: &Object, value: Value) -> bool {
        let entry = self.first.get();
        match entry.found {
            Found::Own(slot) if entry.structure == Some(object.structure.get()) => {
                object.slots.set(slot as usize, value);
                true
            }
            _ => false,
        }
    }

    fn entries(&self) -> impl Iterator<Item = Entry> {
        let rest = self.rest.get().into_iter().flat_map(|rest| rest.iter());
        std::iter::once(&self.first).chain(rest).map(Cell::get)
    }

    /// Returns what the JIT can assume about the property. Adds the cells that this refers to.
    pub(crate) fn guess(&self, prototype_epoch: u32, cells: &mut Vec<AnyGc>) -> Property {
        let mut entries = self.entries();
        let mut used = entries
            .by_ref()
            .filter(|entry| !matches!(entry.found, Found::Unused));
        let (Some(entry), None) = (used.next(), used.next()) else {
            return Property::Unknown;
        };
        if matches!(entry.found, Found::ArrayLength) {
            return Property::ArrayLength;
        }
        let Some(structure) = entry.structure else {
            return Property::Unknown;
        };
        let address = |cell: AnyGc| cell.addr() as u64;
        let before = address(structure.into());
        let guess = match entry.found {
            Found::Own(slot) | Found::OwnReadOnly(slot) => Property::Own {
                structure: before,
                slot,
            },
            Found::Prototype {
                holder,
                slot,
                epoch,
                is_accessor: false,
            } if epoch == prototype_epoch => {
                cells.extend::<[AnyGc; 2]>([holder.into(), holder.structure.get().into()]);
                Property::Prototype {
                    structure: before,
                    epoch,
                    holder: Value::from_cell(holder).to_bits(),
                    holder_structure: address(holder.structure.get().into()),
                    slot,
                }
            }
            Found::Added { next, epoch } if epoch == prototype_epoch => {
                cells.push(next.into());
                Property::Added {
                    before,
                    after: address(next.into()),
                    slot: structure.count(),
                    epoch: Some(epoch),
                }
            }
            Found::Defined(next) => {
                cells.push(next.into());
                Property::Added {
                    before,
                    after: address(next.into()),
                    slot: structure.count(),
                    epoch: None,
                }
            }
            _ => return Property::Unknown,
        };
        cells.push(structure.into());
        match guess {
            // The others are not in the cell of the object.
            Property::Added { slot, .. } if slot as usize >= InlineSlots::COUNT => {
                Property::Unknown
            }
            guess => guess,
        }
    }

    /// Returns what is known about objects with this structure.
    #[inline]
    fn find(&self, structure: Gc<Structure>) -> Option<Found> {
        let mut entries = self.entries();
        let entry = entries.find(|entry| entry.structure == Some(structure))?;
        Some(entry.found)
    }

    fn add(&self, structure: Option<Gc<Structure>>, found: Found) {
        let entry = Entry { structure, found };
        let first = self.first.get();
        if matches!(first.found, Found::Unused) || first.structure == structure {
            self.set_first(entry);
            return;
        }
        let rest = self.rest.get_or_init(Box::default);
        // An entry that is out of date makes room for the new one.
        let same = rest.iter().find(|old| old.get().structure == structure);
        let place = same.unwrap_or_else(|| {
            let next = self.next.get();
            self.next.set((next + 1) % MORE as u8);
            &rest[usize::from(next)]
        });
        place.set(entry);
    }

    /// Forgets entries about cells that are gone.
    pub fn clear_dead(&self, tracer: &Tracer<'_>) {
        let rest = self.rest.get().into_iter().flat_map(|rest| rest.iter());
        for cell in std::iter::once(&self.first).chain(rest) {
            let entry = cell.get();
            let is_live = |structure: Gc<Structure>| tracer.is_marked(structure.into());
            let is_live = entry.structure.is_none_or(is_live)
                && match entry.found {
                    Found::Prototype { holder, .. } | Found::OfString { holder, .. } => {
                        tracer.is_marked(holder.into())
                    }
                    Found::Added { next, .. } | Found::Defined(next) => is_live(next),
                    _ => true,
                };
            if !is_live {
                cell.set(Entry::default());
            }
        }
        self.set_first(self.first.get());
    }
}

/// What a call has led to so far.
#[derive(Clone, Copy, Default)]
pub(crate) enum Callee {
    /// There was no call yet.
    #[default]
    Unknown,
    /// Always functions with this code. Refers to it weakly.
    Function(Gc<Code>),
    /// Always functions of the engine. If it was always the same one, refers to that weakly.
    Native(Option<Gc<Object>>),
    /// Functions with a few different codes, see [`CallIc::codes`].
    Several,
    Many,
}

#[derive(Default)]
#[repr(C)]
pub struct CallIc {
    /// Whether there was a call, for machine code.
    is_known: Cell<bool>,
    callee: Cell<Callee>,
    /// For [`Callee::Several`]. Refers to them weakly.
    codes: [Cell<Option<Gc<Code>>>; CallIc::CODES],
    /// For `new`: the structure of a class that has its `prototype` in this slot. `None` is 0.
    class: Cell<Option<Gc<Structure>>>,
    prototype_slot: Cell<usize>,
    /// The `prototype`, if it was always the same.
    prototype: Cell<Option<Gc<Object>>>,
    has_many_prototypes: Cell<bool>,
}

impl CallIc {
    /// How many different codes a call can lead to before that is too many.
    pub(crate) const CODES: usize = 3;
    pub(crate) const IS_KNOWN: usize = offset_of!(Self, is_known);

    pub(crate) const CLASS: usize = offset_of!(Self, class);
    pub(crate) const PROTOTYPE_SLOT: usize = offset_of!(Self, prototype_slot);

    pub(crate) fn callee(&self) -> Callee {
        self.callee.get()
    }

    #[inline(always)]
    pub(crate) fn record(&self, callee: Value) {
        let callee = callee.downcast::<Object>();
        let new = match callee.as_ref().map(|callee| &callee.kind) {
            Some(ObjectKind::Function(function)) => Callee::Function(function.code),
            Some(ObjectKind::Native(_)) => Callee::Native(callee),
            _ => Callee::Many,
        };
        let joined = match (self.callee.get(), new) {
            (Callee::Unknown, new) => new,
            (Callee::Function(old), Callee::Function(new)) if old == new => return,
            (Callee::Many, _) => return,
            (Callee::Native(old), Callee::Native(new)) if old == new || old.is_none() => return,
            (Callee::Native(_), Callee::Native(_)) => Callee::Native(None),
            (Callee::Function(old), Callee::Function(new)) => {
                self.codes[0].set(Some(old));
                self.codes[1].set(Some(new));
                Callee::Several
            }
            (Callee::Several, Callee::Function(new)) => {
                if self.codes().any(|code| code == new) {
                    return;
                }
                match self.codes.iter().find(|code| code.get().is_none()) {
                    Some(free) => {
                        free.set(Some(new));
                        return;
                    }
                    None => Callee::Many,
                }
            }
            _ => Callee::Many,
        };
        self.callee.set(joined);
        self.is_known.set(true);
    }

    pub(crate) fn codes(&self) -> impl Iterator<Item = Gc<Code>> {
        self.codes.iter().filter_map(Cell::get)
    }

    fn record_prototype(&self, prototype: Gc<Object>) {
        let old = self.prototype.replace(Some(prototype));
        if old.is_some_and(|old| old != prototype) {
            self.has_many_prototypes.set(true);
        }
    }

    /// Returns the structure of the functions that `new` calls, the slot with their
    /// `prototype`, and what it is, if all of that was always the same.
    pub(crate) fn class(&self) -> Option<(Gc<Structure>, usize, Gc<Object>)> {
        let is_known = !self.has_many_prototypes.get();
        let prototype = self.prototype.get().filter(|_| is_known)?;
        Some((self.class.get()?, self.prototype_slot.get(), prototype))
    }

    pub fn clear_dead(&self, tracer: &Tracer<'_>) {
        let prototype = self.prototype.get();
        self.prototype
            .set(prototype.filter(|prototype| tracer.is_marked((*prototype).into())));
        for cell in &self.codes {
            cell.set(cell.get().filter(|code| tracer.is_marked((*code).into())));
        }
        match self.callee.get() {
            Callee::Function(code) if !tracer.is_marked(code.into()) => {
                self.callee.set(Callee::Unknown);
                self.is_known.set(false);
            }
            Callee::Native(Some(native)) if !tracer.is_marked(native.into()) => {
                self.callee.set(Callee::Native(None));
            }
            _ => {}
        }
        let class = self.class.get();
        self.class
            .set(class.filter(|class| tracer.is_marked((*class).into())));
    }
}

/// Whether the structure of the object tells everything about its properties with a name.
fn has_plain_names(object: &Object, is_length: bool, is_numeric: bool) -> bool {
    match &object.kind {
        ObjectKind::Global | ObjectKind::Proxy(_) | ObjectKind::Namespace(_) => false,
        ObjectKind::TypedArray(_) => !is_numeric,
        ObjectKind::Array(_) | ObjectKind::Primitive(_) => !is_length,
        _ => true,
    }
}

impl Vm {
    /// Like `new_instance`, for a function that `new` calls. Remembers where the function has
    /// its `prototype`.
    pub(crate) fn new_instance_cached(
        &mut self,
        class: Gc<Object>,
        ic: &CallIc,
    ) -> Result<Value, Throw> {
        let code = class.as_function().map(|function| function.code);
        let is_base = code.is_some_and(|code| code.kind != Some(FunctionKind::DerivedConstructor));
        let structure = class.structure.get();
        if is_base && ic.class.get() == Some(structure) {
            let prototype = class.slots.get(ic.prototype_slot.get());
            let prototype = prototype.downcast::<Object>();
            if let Some(prototype) = prototype {
                ic.record_prototype(prototype);
            }
            if let Some(structure) = prototype.and_then(|p| p.structure_for_children.get()) {
                let object = self.alloc(Object::new(structure, ObjectKind::ordinary()));
                // Machine code only adds properties to such objects.
                use_inline_slots(object);
                return Ok(Value::from_cell(object));
            }
        }
        let instance = self.new_instance(class, Value::from_cell(class))?;
        self.record_class(class, ic);
        Ok(instance)
    }

    /// Remembers what a function that `new` calls has as its `prototype`.
    pub(crate) fn record_class(&mut self, class: Gc<Object>, ic: &CallIc) {
        let structure = class.structure.get();
        if class.as_function().is_some()
            && !structure.is_dictionary
            && let Some((slot, attributes)) = structure.lookup(self.names.prototype)
            && !attributes.has(Attributes::ACCESSOR)
        {
            ic.class.set(Some(structure));
            ic.prototype_slot.set(slot);
            if let Some(prototype) = class.slots.get(slot).downcast() {
                ic.record_prototype(prototype);
            }
        }
    }

    /// Must be called when anything but the value of a property changes in an object that
    /// may be a prototype.
    #[inline]
    pub(crate) fn note_prototype_change(&mut self, object: &Object) {
        if object.structure_for_children.get().is_some() && self.prototype_epoch < NO_EPOCH {
            self.prototype_epoch += 1;
        }
    }

    /// Reads a property for an instruction with a cache.
    pub(crate) fn get_cached(
        &mut self,
        base: Value,
        key: PropertyKey,
        ic: &PropertyIc,
    ) -> Result<Value, Throw> {
        let Some(object) = base.downcast::<Object>() else {
            return self.get_of_primitive(base, key, ic);
        };
        if let (Found::ArrayLength, ObjectKind::Array(length)) =
            (ic.first.get().found, &object.kind)
        {
            return Ok(Value::from_f64(f64::from(length.value.get())));
        }
        if !object.is_incomplete.get() {
            match ic.find(object.structure.get()) {
                Some(Found::Own(slot) | Found::OwnReadOnly(slot)) => {
                    return Ok(object.slots.get(slot as usize));
                }
                Some(Found::Prototype {
                    holder,
                    slot,
                    epoch,
                    is_accessor,
                }) if epoch == self.prototype_epoch => {
                    let value = holder.slots.get(slot as usize);
                    if !is_accessor {
                        return Ok(value);
                    }
                    let attributes = Attributes::ACCESSOR;
                    return self.slot_value(Slot { value, attributes }, base);
                }
                Some(Found::Absent { epoch }) if epoch == self.prototype_epoch => {
                    return Ok(Value::UNDEFINED);
                }
                _ => self.remember_get(object, key, ic),
            }
        }
        self.get(object, key)
    }

    /// Finds out where a property is for next time, before anything can run JS.
    fn remember_get(&mut self, object: Gc<Object>, key: PropertyKey, ic: &PropertyIc) {
        let is_length = key == self.names.length;
        if is_length && object.is_array() {
            ic.set_first(Entry {
                structure: None,
                found: Found::ArrayLength,
            });
            return;
        }
        let structure = object.structure.get();
        let is_numeric = numeric_index(key).is_some();
        if structure.is_dictionary || !has_plain_names(&object, is_length, is_numeric) {
            return;
        }
        if let Some((slot, attributes)) = structure.lookup(key) {
            if !attributes.has(Attributes::ACCESSOR) {
                let slot = slot as u32;
                let found = if attributes.has(Attributes::WRITABLE) {
                    Found::Own(slot)
                } else {
                    Found::OwnReadOnly(slot)
                };
                ic.add(Some(structure), found);
            }
            return;
        }
        // Objects of different kinds can have the same structure, and arrays have a
        // `length` that it does not show. The same goes for numbers and typed arrays.
        if is_length || is_numeric {
            return;
        }
        if let Some(found) = self.find_in_prototypes(object, key) {
            ic.add(Some(structure), found);
        }
    }

    fn find_in_prototypes(&self, object: Gc<Object>, key: PropertyKey) -> Option<Found> {
        let epoch = self.prototype_epoch;
        if epoch == NO_EPOCH {
            return None;
        }
        let mut current = object.prototype();
        while let Some(holder) = current {
            if holder.is_incomplete.get()
                || !has_plain_names(&holder, false, false)
                || holder.structure_for_children.get().is_none()
            {
                return None;
            }
            if let Some((slot, attributes)) = holder.structure.get().lookup(key) {
                return Some(Found::Prototype {
                    holder,
                    slot: slot as u32,
                    epoch,
                    is_accessor: attributes.has(Attributes::ACCESSOR),
                });
            }
            current = holder.prototype();
        }
        Some(Found::Absent { epoch })
    }

    fn get_of_primitive(
        &mut self,
        base: Value,
        key: PropertyKey,
        ic: &PropertyIc,
    ) -> Result<Value, Throw> {
        let Some(string) = base.downcast::<JsString>() else {
            return self.get_value(base, key);
        };
        match ic.first.get().found {
            Found::StringLength => return Ok(Value::from_f64(string.len() as f64)),
            Found::OfString {
                holder,
                slot,
                epoch,
            } if epoch == self.prototype_epoch => return Ok(holder.slots.get(slot as usize)),
            _ => {}
        }
        let mut found = None;
        if key == self.names.length {
            found = Some(Found::StringLength);
        } else if numeric_index(key).is_none() && self.prototype_epoch < NO_EPOCH {
            let holder = self.realm.string_prototype;
            // From now on, changes to it count as changes to a prototype.
            self.root_structure(Some(holder));
            let slot = holder.structure.get().lookup(key);
            if let Some((slot, attributes)) = slot
                && !attributes.has(Attributes::ACCESSOR)
            {
                found = Some(Found::OfString {
                    holder,
                    slot: slot as u32,
                    epoch: self.prototype_epoch,
                });
            }
        }
        if let Some(found) = found {
            ic.set_first(Entry {
                structure: None,
                found,
            });
        }
        self.get_value(base, key)
    }

    /// Assigns a property for an instruction with a cache.
    pub(crate) fn set_cached(
        &mut self,
        base: Value,
        key: PropertyKey,
        value: Value,
        strict: bool,
        ic: &PropertyIc,
    ) -> Result<(), Throw> {
        let object = base.downcast::<Object>();
        let Some(object) = object.filter(|object| !object.is_incomplete.get()) else {
            return self.set_value(base, key, value, strict);
        };
        let structure = object.structure.get();
        match ic.find(structure) {
            Some(Found::Own(slot)) => {
                object.slots.set(slot as usize, value);
                return Ok(());
            }
            Some(Found::Added { next, epoch })
                if epoch == self.prototype_epoch && can_grow(&object) =>
            {
                self.push_slot(object, next, value);
                return Ok(());
            }
            _ => {}
        }
        let is_length = key == self.names.length;
        let is_numeric = numeric_index(key).is_some();
        let is_plain = !structure.is_dictionary && has_plain_names(&object, is_length, is_numeric);
        if !is_plain {
            return self.set_value(base, key, value, strict);
        }
        if let Some((slot, attributes)) = structure.lookup(key) {
            if attributes.has(Attributes::WRITABLE) && !attributes.has(Attributes::ACCESSOR) {
                ic.add(Some(structure), Found::Own(slot as u32));
            }
            return self.set_value(base, key, value, strict);
        }
        // Whether assigning adds a property depends on the prototypes.
        let is_known = !is_length
            && !is_numeric
            && match self.find_in_prototypes(object, key) {
                Some(Found::Absent { .. }) => true,
                Some(Found::Prototype { holder, .. }) => {
                    let found = holder.structure.get().lookup(key);
                    found.is_some_and(|(_, attributes)| {
                        attributes.has(Attributes::WRITABLE)
                            && !attributes.has(Attributes::ACCESSOR)
                    })
                }
                _ => false,
            };
        self.set_value(base, key, value, strict)?;
        let next = object.structure.get();
        if is_known && next.extends(structure, key, Attributes::DEFAULT) {
            let epoch = self.prototype_epoch;
            ic.add(Some(structure), Found::Added { next, epoch });
        }
        Ok(())
    }

    /// Assigns a property if that takes nothing new, not even a collection. Returns whether
    /// it did.
    pub(crate) fn store_quietly(
        &mut self,
        object: Gc<Object>,
        value: Value,
        ic: &PropertyIc,
    ) -> bool {
        if object.is_incomplete.get() {
            return false;
        }
        match ic.find(object.structure.get()) {
            Some(Found::Own(slot)) => object.slots.set(slot as usize, value),
            Some(Found::Added { next, epoch })
                if epoch == self.prototype_epoch && can_grow(&object) =>
            {
                self.push_slot(object, next, value);
            }
            _ => return false,
        }
        true
    }

    /// Defines a property of an object that was just created.
    pub(crate) fn define_cached(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        value: Value,
        ic: &PropertyIc,
    ) {
        let structure = object.structure.get();
        let entry = ic.first.get();
        if entry.structure == Some(structure)
            && let Found::Defined(next) = entry.found
            && can_grow(&object)
        {
            self.push_slot(object, next, value);
            return;
        }
        self.define(object, key, value, Attributes::DEFAULT);
        let next = object.structure.get();
        if next.extends(structure, key, Attributes::DEFAULT) {
            ic.set_first(Entry {
                structure: Some(structure),
                found: Found::Defined(next),
            });
        }
    }

    /// Adds the property that leads to the structure `next`.
    #[inline]
    fn push_slot(&mut self, object: Gc<Object>, next: Gc<Structure>, value: Value) {
        object.set_structure(next);
        let bytes = push_slot(object, value);
        self.heap.add_bytes(bytes);
    }
}

/// Whether a property can be added to the object without looking further.
fn can_grow(object: &Object) -> bool {
    object.is_extensible.get()
        && !object.is_incomplete.get()
        && object.structure_for_children.get().is_none()
}
