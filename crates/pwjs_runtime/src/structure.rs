//! Structures, also known as hidden classes.
//!
//! A structure describes the properties of an object: which slot each key has,
//! and its attributes. Adding a property moves the object to another structure
//! along a transition. Objects that gain the same properties in the same order
//! therefore share a structure, which is what inline caches will compare.
//!
//! An object that does not fit this model gets a structure of its own, called a
//! dictionary, that changes in place.

use std::cell::RefCell;
use std::collections::HashMap;

use pwjs_gc::{Gc, Trace, Tracer};

use crate::object::Object;
use crate::property::{Attributes, PropertyKey};
use crate::vm::Vm;

/// Objects with more properties than this become dictionaries, as each
/// transition costs a structure.
const MAX_TRANSITIONS: usize = 128;

pub(crate) struct Structure {
    pub prototype: Option<Gc<Object>>,
    pub is_dictionary: bool,
    /// The structure this one extends, and with what. `None` for the ones that
    /// start with no properties, and for dictionaries.
    parent: Option<(Gc<Structure>, PropertyKey, Attributes)>,
    /// Built when needed. A new structure takes the table of its parent, since
    /// objects usually move on and leave the parent unused.
    table: RefCell<Option<Table>>,
    transitions: RefCell<HashMap<(PropertyKey, Attributes), Gc<Structure>>>,
}

#[derive(Default, Clone)]
struct Table {
    slots: HashMap<PropertyKey, u32>,
    /// By slot, which is also the order they were added in. `None` for deleted
    /// ones.
    entries: Vec<Option<(PropertyKey, Attributes)>>,
}

impl Table {
    fn push(&mut self, key: PropertyKey, attributes: Attributes) {
        let previous = self.slots.insert(key, self.entries.len() as u32);
        debug_assert!(previous.is_none(), "the property exists already");
        self.entries.push(Some((key, attributes)));
    }
}

impl Structure {
    /// Creates a structure without properties.
    pub fn root(prototype: Option<Gc<Object>>) -> Self {
        Self {
            prototype,
            is_dictionary: false,
            parent: None,
            table: RefCell::new(Some(Table::default())),
            transitions: RefCell::default(),
        }
    }

    fn with_table<R>(&self, access: impl FnOnce(&mut Table) -> R) -> R {
        access(self.table.borrow_mut().get_or_insert_with(|| {
            let mut added = Vec::new();
            let mut parent = &self.parent;
            while let Some((structure, key, attributes)) = parent {
                added.push((*key, *attributes));
                parent = &structure.parent;
            }
            let mut table = Table::default();
            for (key, attributes) in added.into_iter().rev() {
                table.push(key, attributes);
            }
            table
        }))
    }

    /// Returns the slot and attributes of a property.
    pub fn lookup(&self, key: PropertyKey) -> Option<(usize, Attributes)> {
        self.with_table(|table| {
            let slot = *table.slots.get(&key)? as usize;
            let (_, attributes) = table.entries[slot].expect("the table is consistent");
            Some((slot, attributes))
        })
    }

    /// Returns how many slots objects with this structure use.
    pub fn count(&self) -> u32 {
        self.with_table(|table| table.entries.len()) as u32
    }

    /// Whether this is `parent` with one more property.
    pub fn extends(&self, parent: Gc<Structure>, key: PropertyKey, attributes: Attributes) -> bool {
        self.parent == Some((parent, key, attributes))
    }

    /// Returns the keys in the order they were added.
    pub fn keys(&self) -> Vec<PropertyKey> {
        self.with_table(|table| {
            let entries = table.entries.iter().flatten();
            entries.map(|(key, _)| *key).collect()
        })
    }

    /// Traces everything but the transitions. A structure keeps those before it
    /// alive, not those after it, or no combination of properties would ever be
    /// forgotten.
    pub fn trace_strong(&self, tracer: &mut Tracer<'_>) {
        self.prototype.trace(tracer);
        if let Some((parent, key, _)) = &self.parent {
            parent.trace(tracer);
            key.trace(tracer);
        }
        if let Some(table) = &*self.table.borrow() {
            for (key, _) in table.entries.iter().flatten() {
                key.trace(tracer);
            }
        }
    }

    pub fn clear_transitions(&self, tracer: &Tracer<'_>) {
        let mut transitions = self.transitions.borrow_mut();
        // The next structure holds the key, so both go together.
        transitions.retain(|_, next| tracer.is_marked((*next).into()));
    }

    pub fn table_bytes(&self) -> usize {
        let table = self.table.borrow();
        let count = table.as_ref().map_or(0, |table| table.entries.len());
        // An entry, and a slot of the hash map with room to spare.
        count * (size_of::<Option<(PropertyKey, Attributes)>>() + 48)
    }

    pub fn has_no_properties(&self) -> bool {
        self.with_table(|table| table.slots.is_empty())
    }

    /// Changes the attributes of a property. Only for dictionaries.
    pub fn set_attributes(&self, slot: usize, attributes: Attributes) {
        assert!(self.is_dictionary);
        self.with_table(|table| {
            let entry = table.entries[slot].as_mut();
            entry.expect("the slot is in use").1 = attributes;
        });
    }

    /// Removes a property. Only for dictionaries.
    ///
    /// Once most slots are unused, this closes the gaps and returns the slots to
    /// keep, in order.
    pub fn remove(&self, key: PropertyKey) -> Option<Vec<usize>> {
        assert!(self.is_dictionary);
        self.with_table(|table| {
            let slot = table.slots.remove(&key).expect("the property exists");
            table.entries[slot as usize] = None;
            if table.entries.len() < table.slots.len() * 2 + 16 {
                return None;
            }
            let entries = std::mem::take(&mut table.entries);
            table.slots.clear();
            let mut kept = Vec::new();
            for (slot, entry) in entries.into_iter().enumerate() {
                if let Some((key, attributes)) = entry {
                    kept.push(slot);
                    table.push(key, attributes);
                }
            }
            Some(kept)
        })
    }
}

impl Vm {
    /// Returns the structure for new objects with this prototype.
    pub(crate) fn root_structure(&mut self, prototype: Option<Gc<Object>>) -> Gc<Structure> {
        let Some(object) = prototype else {
            return self.null_structure;
        };
        if let Some(structure) = object.structure_for_children.get() {
            return structure;
        }
        let structure = self.alloc(Structure::root(prototype));
        object.set_structure_for_children(structure);
        structure
    }

    /// Returns the structure of an object after adding a property, which gets
    /// the next slot.
    pub(crate) fn extend_structure(
        &mut self,
        structure: Gc<Structure>,
        key: PropertyKey,
        attributes: Attributes,
    ) -> Gc<Structure> {
        if structure.is_dictionary {
            structure.with_table(|table| table.push(key, attributes));
            return structure;
        }
        if let Some(next) = structure.transitions.borrow().get(&(key, attributes)) {
            return *next;
        }
        if structure.with_table(|table| table.entries.len()) >= MAX_TRANSITIONS {
            let dictionary = self.dictionary(structure, structure.prototype);
            return self.extend_structure(dictionary, key, attributes);
        }
        structure.with_table(|table| table.push(key, attributes));
        let table = structure.table.take();
        let next = self.alloc(Structure {
            prototype: structure.prototype,
            is_dictionary: false,
            parent: Some((structure, key, attributes)),
            table: RefCell::new(table),
            transitions: RefCell::default(),
        });
        let mut transitions = structure.transitions.borrow_mut();
        transitions.insert((key, attributes), next);
        next
    }

    /// Creates a dictionary with the properties of `structure`.
    pub(crate) fn dictionary(
        &mut self,
        structure: Gc<Structure>,
        prototype: Option<Gc<Object>>,
    ) -> Gc<Structure> {
        let table = structure.with_table(|table| table.clone());
        self.alloc(Structure {
            prototype,
            is_dictionary: true,
            parent: None,
            table: RefCell::new(Some(table)),
            transitions: RefCell::default(),
        })
    }
}
