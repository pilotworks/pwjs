//! `Map`, `Set`, `WeakMap` and `WeakSet`: <https://tc39.es/ecma262/#sec-keyed-collections>

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::{Rc, Weak};

use pwjs_gc::{Gc, Trace, Tracer};

use crate::builtins::{Builtin, Listing, Result, arg};
use crate::cells::{JsBigInt, JsString, Symbol};
use crate::error::ErrorKind;
use crate::interpreter::describe;
use crate::iterators::{Iterator as JsIterator, group_by};
use crate::object::{Object, ObjectKind, is_callable};
use crate::operators::{is_nullish, same_value};
use crate::property::Attributes;
use crate::rooted::RootedVec;
use crate::value::Value;
use crate::vm::{Proto, Vm};

/// A key that compares by <https://tc39.es/ecma262/#sec-samevaluezero>. -0 must have been
/// replaced by 0.
#[derive(Clone, Copy)]
struct Key(Value);

impl Key {
    fn new(value: Value) -> Self {
        Self(normalized(value))
    }
}

/// <https://tc39.es/ecma262/#sec-canonicalizekeyedcollectionkey>
fn normalized(value: Value) -> Value {
    if value.as_f64() == Some(0.0) {
        Value::from_i32(0)
    } else {
        value
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        same_value(self.0, other.0)
    }
}

impl Eq for Key {}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        if let Some(string) = self.0.downcast::<JsString>() {
            string.units().hash(state);
        } else if let Some(bigint) = self.0.downcast::<JsBigInt>() {
            bigint.0.hash(state);
        } else {
            self.0.hash_bits(state);
        }
    }
}

/// The entries of a map or set, in the order they were added.
#[derive(Default)]
pub(crate) struct Table {
    /// Deleted ones have an empty key.
    entries: RefCell<Vec<(Value, Value)>>,
    /// Where each key is in `entries`.
    index: RefCell<HashMap<Key, usize>>,
    /// The positions of everything that is going through the entries, which change when
    /// deleted ones are removed.
    cursors: RefCell<Vec<Weak<Cell<usize>>>>,
}

impl Table {
    pub fn len(&self) -> usize {
        self.index.borrow().len()
    }

    pub fn bytes(&self) -> usize {
        self.entries.borrow().len() * 48
    }

    fn get(&self, key: Value) -> Option<Value> {
        let position = *self.index.borrow().get(&Key::new(key))?;
        Some(self.entries.borrow()[position].1)
    }

    fn has(&self, key: Value) -> bool {
        self.index.borrow().contains_key(&Key::new(key))
    }

    // The write barrier goes here.
    fn set(&self, key: Value, value: Value) {
        let key = Key::new(key);
        let mut entries = self.entries.borrow_mut();
        let position = *self.index.borrow_mut().entry(key).or_insert(entries.len());
        if position == entries.len() {
            entries.push((key.0, value));
        } else {
            entries[position].1 = value;
        }
    }

    fn delete(&self, key: Value) -> bool {
        let Some(position) = self.index.borrow_mut().remove(&Key::new(key)) else {
            return false;
        };
        self.entries.borrow_mut()[position] = (Value::EMPTY, Value::EMPTY);
        if self.entries.borrow().len() > self.len() * 2 + 32 {
            self.compact();
        }
        true
    }

    fn compact(&self) {
        let mut entries = self.entries.borrow_mut();
        let is_live = |entry: &(Value, Value)| !entry.0.is_empty();
        self.cursors.borrow_mut().retain(|cursor| {
            let Some(cursor) = cursor.upgrade() else {
                return false;
            };
            let passed = &entries[..cursor.get().min(entries.len())];
            cursor.set(passed.iter().filter(|entry| is_live(entry)).count());
            true
        });
        entries.retain(is_live);
        let mut index = self.index.borrow_mut();
        for (position, (key, _)) in entries.iter().enumerate() {
            index.insert(Key(*key), position);
        }
    }

    fn clear(&self) {
        self.entries.borrow_mut().clear();
        self.index.borrow_mut().clear();
        let mut cursors = self.cursors.borrow_mut();
        cursors.retain(|cursor| cursor.upgrade().inspect(|cursor| cursor.set(0)).is_some());
    }

    /// Returns a position in front of the first entry.
    fn cursor(&self) -> Rc<Cell<usize>> {
        let cursor = Rc::new(Cell::new(0));
        let mut cursors = self.cursors.borrow_mut();
        if cursors.len() >= 32 && cursors.len().is_power_of_two() {
            cursors.retain(|cursor| cursor.strong_count() > 0);
        }
        cursors.push(Rc::downgrade(&cursor));
        cursor
    }

    /// Returns the entry after the cursor and moves it.
    fn next(&self, cursor: &Cell<usize>) -> Option<(Value, Value)> {
        let entries = self.entries.borrow();
        loop {
            let entry = *entries.get(cursor.get())?;
            cursor.set(cursor.get() + 1);
            if !entry.0.is_empty() {
                return Some(entry);
            }
        }
    }
}

// SAFETY: reports all entries. The index only has keys from there.
unsafe impl Trace for Table {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.entries.borrow().trace(tracer);
    }
}

pub(crate) struct MapIterator {
    /// `None` once it is done.
    pub object: Cell<Option<Gc<Object>>>,
    cursor: Rc<Cell<usize>>,
    listing: Listing,
}

/// The entries of a `WeakMap` or `WeakSet`. An entry only keeps its value alive for as
/// long as something else keeps the key and the table alive.
#[derive(Default)]
pub(crate) struct WeakTable {
    entries: RefCell<HashMap<Key, Value>>,
}

impl WeakTable {
    pub fn trace_values(&self, tracer: &mut Tracer<'_>) {
        for (key, value) in self.entries.borrow().iter() {
            if let (Some(key), Some(value)) = (key.0.as_cell(), value.as_cell()) {
                tracer.mark_ephemeron(key, value);
            }
        }
    }

    pub fn clear_dead(&self, tracer: &Tracer<'_>) {
        let is_live = |key: &Key| key.0.as_cell().is_some_and(|key| tracer.is_marked(key));
        self.entries.borrow_mut().retain(|key, _| is_live(key));
    }

    pub fn bytes(&self) -> usize {
        self.entries.borrow().len() * 32
    }
}

/// <https://tc39.es/ecma262/#sec-canbeheldweakly>
pub(crate) fn can_be_weak(value: Value) -> bool {
    value.downcast::<Object>().is_some()
        || value.downcast::<Symbol>().is_some_and(|s| !s.is_registered)
}

const MAP_METHODS: [(&str, u32, Builtin); 11] = [
    ("clear", 0, map_clear),
    ("delete", 1, map_delete),
    ("entries", 0, |vm, this, _| {
        iterate(vm, this, false, Listing::Entries)
    }),
    ("forEach", 1, |vm, this, args| {
        for_each(vm, this, args, false)
    }),
    ("get", 1, map_get),
    ("getOrInsert", 2, map_get_or_insert),
    ("getOrInsertComputed", 2, map_get_or_insert_computed),
    ("has", 1, map_has),
    ("keys", 0, |vm, this, _| {
        iterate(vm, this, false, Listing::Keys)
    }),
    ("set", 2, map_set),
    ("values", 0, |vm, this, _| {
        iterate(vm, this, false, Listing::Values)
    }),
];

const SET_METHODS: [(&str, u32, Builtin); 14] = [
    ("add", 1, set_add),
    ("clear", 0, set_clear),
    ("delete", 1, set_delete),
    ("difference", 1, difference),
    ("entries", 0, |vm, this, _| {
        iterate(vm, this, true, Listing::Entries)
    }),
    ("forEach", 1, |vm, this, args| {
        for_each(vm, this, args, true)
    }),
    ("has", 1, set_has),
    ("intersection", 1, intersection),
    ("isDisjointFrom", 1, is_disjoint_from),
    ("isSubsetOf", 1, is_subset_of),
    ("isSupersetOf", 1, is_superset_of),
    ("symmetricDifference", 1, symmetric_difference),
    ("union", 1, union),
    ("values", 0, |vm, this, _| {
        iterate(vm, this, true, Listing::Values)
    }),
];

impl Vm {
    pub(crate) fn install_collections(&mut self) {
        let iterator = self.symbols.iterator;
        let size = self.key_from_str("size");
        let species = self.symbols.species;
        let hidden = Attributes::HIDDEN;
        let return_this: Builtin = |_, this, _| Ok(this);

        let map = self.proto(Proto::Map);
        self.define_methods(map, &MAP_METHODS);
        let entries = self.key_from_str("entries");
        let entries = self.own_property(map, entries).expect("just defined");
        self.define(map, iterator, entries.value, hidden);
        self.define_getter(map, size, "get size", |vm, this, _| {
            let map = this_table(vm, this, false)?;
            Ok(Value::from_f64(table(&map).len() as f64))
        });
        self.define_tag(map, "Map");
        let class = self.define_class("Map", 0, Box::new(map_constructor), map);
        self.define_methods(class, &[("groupBy", 2, map_group_by)]);
        self.define_getter(class, species, "get [Symbol.species]", return_this);

        let set = self.proto(Proto::Set);
        self.define_methods(set, &SET_METHODS);
        // One function under three names.
        let values = self.key_from_str("values");
        let values = self.own_property(set, values).expect("just defined");
        let keys = self.key_from_str("keys");
        self.define(set, keys, values.value, hidden);
        self.define(set, iterator, values.value, hidden);
        self.define_getter(set, size, "get size", |vm, this, _| {
            let set = this_table(vm, this, true)?;
            Ok(Value::from_f64(table(&set).len() as f64))
        });
        self.define_tag(set, "Set");
        let class = self.define_class("Set", 0, Box::new(set_constructor), set);
        self.define_getter(class, species, "get [Symbol.species]", return_this);

        for (proto, tag, call) in [
            (
                Proto::MapIterator,
                "Map Iterator",
                map_iterator_next as Builtin,
            ),
            (Proto::SetIterator, "Set Iterator", set_iterator_next),
        ] {
            let prototype = self.proto(proto);
            self.set_prototype(prototype, Some(self.realm.iterator_prototype));
            self.define_method(prototype, self.names.next, "next", 0, call, hidden);
            self.define_tag(prototype, tag);
        }

        let weak_map = self.proto(Proto::WeakMap);
        let methods: [(&str, u32, Builtin); 6] = [
            ("delete", 1, |vm, this, args| {
                weak_delete(vm, this, args, false)
            }),
            ("get", 1, weak_map_get),
            ("getOrInsert", 2, weak_map_get_or_insert),
            ("getOrInsertComputed", 2, weak_map_get_or_insert_computed),
            ("has", 1, |vm, this, args| weak_has(vm, this, args, false)),
            ("set", 2, weak_map_set),
        ];
        self.define_methods(weak_map, &methods);
        self.define_tag(weak_map, "WeakMap");
        self.define_class("WeakMap", 0, Box::new(weak_map_constructor), weak_map);

        let weak_set = self.proto(Proto::WeakSet);
        let methods: [(&str, u32, Builtin); 3] = [
            ("add", 1, weak_set_add),
            ("delete", 1, |vm, this, args| {
                weak_delete(vm, this, args, true)
            }),
            ("has", 1, |vm, this, args| weak_has(vm, this, args, true)),
        ];
        self.define_methods(weak_set, &methods);
        self.define_tag(weak_set, "WeakSet");
        self.define_class("WeakSet", 0, Box::new(weak_set_constructor), weak_set);
    }

    fn new_set(&mut self, values: &RootedVec) -> Value {
        let table = Table::default();
        for value in values.values().iter() {
            table.set(*value, *value);
        }
        let prototype = self.proto(Proto::Set);
        let structure = self.root_structure(Some(prototype));
        Value::from_cell(self.alloc(Object::new(structure, ObjectKind::Set(Box::new(table)))))
    }

    /// Creates the object for a call by `new` of one of these classes.
    fn new_collection(
        &mut self,
        this: Value,
        name: &str,
        proto: Proto,
        kind: ObjectKind,
    ) -> Result<Gc<Object>> {
        if !this.is_empty() {
            let message = format!("the class `{name}` needs `new`");
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        let prototype = self.instance_prototype(this, self.proto(proto))?;
        let structure = self.root_structure(Some(prototype));
        Ok(self.alloc(Object::new(structure, kind)))
    }

    /// Calls the method `adder` of a new collection with everything in `items`.
    /// <https://tc39.es/ecma262/#sec-add-entries-from-iterable>
    fn fill_collection(
        &mut self,
        target: Gc<Object>,
        items: Value,
        adder: &str,
        has_entries: bool,
    ) -> Result {
        let target_value = Value::from_cell(target);
        if is_nullish(items) {
            return Ok(target_value);
        }
        let key = self.key_from_str(adder);
        let adder = self.get(target, key)?;
        if !is_callable(adder) {
            return Err(self.throw_not_callable(adder));
        }
        let iterator = self.get_iterator(items)?;
        self.iterate(iterator, |vm, item| {
            if !has_entries {
                return vm.call(adder, target_value, &[item]).map(drop);
            }
            let Some(entry) = item.downcast::<Object>() else {
                let message = format!("{} is not an entry", describe(item));
                return Err(vm.throw(ErrorKind::TypeError, message));
            };
            let key = vm.get_index(entry, 0)?;
            let value = vm.get_index(entry, 1)?;
            vm.call(adder, target_value, &[key, value]).map(drop)
        })?;
        Ok(target_value)
    }
}

/// Returns the entries of an object that [`this_table`] checked.
fn table(object: &Gc<Object>) -> &Table {
    match &object.kind {
        ObjectKind::Map(table) | ObjectKind::Set(table) => table,
        _ => unreachable!("the caller checked"),
    }
}

fn this_table(vm: &mut Vm, this: Value, is_set: bool) -> Result<Gc<Object>> {
    if let Some(object) = this.downcast::<Object>() {
        match object.kind {
            ObjectKind::Map(_) if !is_set => return Ok(object),
            ObjectKind::Set(_) if is_set => return Ok(object),
            _ => {}
        }
    }
    let name = if is_set { "Set" } else { "Map" };
    let message = format!("this method needs a {name}");
    Err(vm.throw(ErrorKind::TypeError, message))
}

// Map

fn map_constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let kind = ObjectKind::Map(Box::default());
    let map = vm.new_collection(this, "Map", Proto::Map, kind)?;
    vm.fill_collection(map, arg(args, 0), "set", true)
}

fn map_get(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let map = this_table(vm, this, false)?;
    Ok(table(&map).get(arg(args, 0)).unwrap_or(Value::UNDEFINED))
}

fn map_set(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let map = this_table(vm, this, false)?;
    table(&map).set(arg(args, 0), arg(args, 1));
    vm.heap.add_bytes(48);
    Ok(this)
}

fn map_has(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let map = this_table(vm, this, false)?;
    Ok(Value::from_bool(table(&map).has(arg(args, 0))))
}

fn map_delete(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let map = this_table(vm, this, false)?;
    Ok(Value::from_bool(table(&map).delete(arg(args, 0))))
}

fn map_clear(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let map = this_table(vm, this, false)?;
    table(&map).clear();
    Ok(Value::UNDEFINED)
}

/// <https://tc39.es/proposal-upsert/#sec-map.prototype.getOrInsert>
fn map_get_or_insert(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let map = this_table(vm, this, false)?;
    if let Some(value) = table(&map).get(arg(args, 0)) {
        return Ok(value);
    }
    map_set(vm, this, args)?;
    Ok(arg(args, 1))
}

fn map_get_or_insert_computed(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let map = this_table(vm, this, false)?;
    if !is_callable(arg(args, 1)) {
        return Err(vm.throw_not_callable(arg(args, 1)));
    }
    let key = normalized(arg(args, 0));
    if let Some(value) = table(&map).get(key) {
        return Ok(value);
    }
    let value = vm.call(arg(args, 1), Value::UNDEFINED, &[key])?;
    map_set(vm, this, &[key, value])?;
    Ok(value)
}

/// <https://tc39.es/ecma262/#sec-map.groupby>
fn map_group_by(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let kind = ObjectKind::Map(Box::default());
    let map = vm.new_collection(Value::EMPTY, "Map", Proto::Map, kind)?;
    group_by(vm, arg(args, 0), arg(args, 1), |vm, key, value| {
        let group = match table(&map).get(key) {
            Some(group) => group.downcast().expect("the groups are arrays"),
            None => {
                let group = vm.new_array(0);
                table(&map).set(key, Value::from_cell(group));
                group
            }
        };
        vm.append_element(group, Some(value))
    })?;
    Ok(Value::from_cell(map))
}

fn for_each(vm: &mut Vm, this: Value, args: &[Value], is_set: bool) -> Result {
    let object = this_table(vm, this, is_set)?;
    let callback = arg(args, 0);
    if !is_callable(callback) {
        return Err(vm.throw_not_callable(callback));
    }
    let cursor = table(&object).cursor();
    while let Some((key, value)) = table(&object).next(&cursor) {
        vm.call(callback, arg(args, 1), &[value, key, this])?;
    }
    Ok(Value::UNDEFINED)
}

// Iterators

fn iterate(vm: &mut Vm, this: Value, is_set: bool, listing: Listing) -> Result {
    let object = this_table(vm, this, is_set)?;
    let proto = if is_set {
        Proto::SetIterator
    } else {
        Proto::MapIterator
    };
    let state = MapIterator {
        cursor: table(&object).cursor(),
        object: Cell::new(Some(object)),
        listing,
    };
    let prototype = vm.proto(proto);
    let structure = vm.root_structure(Some(prototype));
    let iterator = Object::new(structure, ObjectKind::MapIterator(state));
    Ok(Value::from_cell(vm.alloc(iterator)))
}

fn map_iterator_next(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    iterator_next(vm, this, false)
}

fn set_iterator_next(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    iterator_next(vm, this, true)
}

fn iterator_next(vm: &mut Vm, this: Value, is_set: bool) -> Result {
    let object = this.downcast::<Object>();
    let state = match object.as_ref().map(|object| &object.kind) {
        Some(ObjectKind::MapIterator(state)) => {
            let is_right = state
                .object
                .get()
                .is_none_or(|object| matches!(object.kind, ObjectKind::Set(_)) == is_set);
            is_right.then_some(state)
        }
        _ => None,
    };
    let Some(state) = state else {
        let message = "this method needs an iterator of a Map or Set";
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    let value = vm.step_map(state);
    Ok(vm.iterator_result(value))
}

impl Vm {
    /// Returns the next value of an iterator over a map or set.
    fn step_map(&mut self, state: &MapIterator) -> Option<Value> {
        let object = state.object.get()?;
        let Some((key, value)) = table(&object).next(&state.cursor) else {
            state.object.set(None);
            return None;
        };
        Some(match state.listing {
            Listing::Keys => key,
            Listing::Values => value,
            Listing::Entries => {
                let entry = RootedVec::new(self);
                entry.extend(&[key, value]);
                Value::from_cell(self.array_from(&entry))
            }
        })
    }
}

// Set

fn set_constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let kind = ObjectKind::Set(Box::default());
    let set = vm.new_collection(this, "Set", Proto::Set, kind)?;
    vm.fill_collection(set, arg(args, 0), "add", false)
}

fn set_add(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let set = this_table(vm, this, true)?;
    let value = normalized(arg(args, 0));
    table(&set).set(value, value);
    vm.heap.add_bytes(48);
    Ok(this)
}

fn set_has(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let set = this_table(vm, this, true)?;
    Ok(Value::from_bool(table(&set).has(arg(args, 0))))
}

fn set_delete(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let set = this_table(vm, this, true)?;
    Ok(Value::from_bool(table(&set).delete(arg(args, 0))))
}

fn set_clear(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let set = this_table(vm, this, true)?;
    table(&set).clear();
    Ok(Value::UNDEFINED)
}

/// Anything that works like a set.
/// <https://tc39.es/ecma262/#sec-set-records>
struct SetRecord {
    object: Value,
    size: f64,
    has: Value,
    keys: Value,
}

impl SetRecord {
    /// <https://tc39.es/ecma262/#sec-getsetrecord>
    fn new(vm: &mut Vm, value: Value) -> Result<Self> {
        let Some(object) = value.downcast::<Object>() else {
            let message = format!("{} is not like a set", describe(value));
            return Err(vm.throw(ErrorKind::TypeError, message));
        };
        let key = vm.key_from_str("size");
        let size = vm.get(object, key)?;
        let size = vm.to_number(size)?;
        if size.is_nan() {
            return Err(vm.throw(ErrorKind::TypeError, "the `size` is not a number"));
        }
        let size = size.trunc();
        if size < 0.0 {
            return Err(vm.throw(ErrorKind::RangeError, "the `size` is negative"));
        }
        let mut method = |name| {
            let key = vm.key_from_str(name);
            let method = vm.get(object, key)?;
            if is_callable(method) {
                Ok(method)
            } else {
                Err(vm.throw_not_callable(method))
            }
        };
        Ok(Self {
            object: value,
            size,
            has: method("has")?,
            keys: method("keys")?,
        })
    }

    fn has(&self, vm: &mut Vm, key: Value) -> Result<bool> {
        let result = vm.call(self.has, self.object, &[key])?;
        Ok(crate::convert::to_boolean(result))
    }

    fn keys(&self, vm: &mut Vm) -> Result<JsIterator> {
        vm.get_iterator_from(self.object, self.keys)
    }
}

fn set_operands(vm: &mut Vm, this: Value, args: &[Value]) -> Result<(Gc<Object>, SetRecord)> {
    let set = this_table(vm, this, true)?;
    let other = SetRecord::new(vm, arg(args, 0))?;
    Ok((set, other))
}

/// Returns a copy of the entries.
fn copy(vm: &mut Vm, set: Gc<Object>) -> RootedVec {
    let values = RootedVec::new(vm);
    for (value, _) in table(&set).entries.borrow().iter() {
        if !value.is_empty() {
            values.push(*value);
        }
    }
    values
}

fn union(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (set, other) = set_operands(vm, this, args)?;
    let keys = other.keys(vm)?;
    let values = copy(vm, set);
    while let Some(value) = vm.step(keys)? {
        values.push(normalized(value));
    }
    Ok(vm.new_set(&values))
}

fn intersection(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (set, other) = set_operands(vm, this, args)?;
    let values = RootedVec::new(vm);
    if table(&set).len() as f64 <= other.size {
        let cursor = table(&set).cursor();
        while let Some((value, _)) = table(&set).next(&cursor) {
            if other.has(vm, value)? {
                values.push(value);
            }
        }
    } else {
        let keys = other.keys(vm)?;
        while let Some(value) = vm.step(keys)? {
            if table(&set).has(value) {
                values.push(normalized(value));
            }
        }
    }
    Ok(vm.new_set(&values))
}

fn difference(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (set, other) = set_operands(vm, this, args)?;
    let values = copy(vm, set);
    let result = vm.new_set(&values);
    let object = result.downcast::<Object>().expect("this is a set");
    if table(&set).len() as f64 <= other.size {
        for value in values {
            if other.has(vm, value)? {
                table(&object).delete(value);
            }
        }
    } else {
        let keys = other.keys(vm)?;
        while let Some(value) = vm.step(keys)? {
            table(&object).delete(value);
        }
    }
    Ok(result)
}

fn symmetric_difference(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (set, other) = set_operands(vm, this, args)?;
    let keys = other.keys(vm)?;
    let values = copy(vm, set);
    let result = vm.new_set(&values);
    let object = result.downcast::<Object>().expect("this is a set");
    while let Some(value) = vm.step(keys)? {
        let value = normalized(value);
        // The set itself may change in the meantime.
        if table(&set).has(value) {
            table(&object).delete(value);
        } else {
            table(&object).set(value, value);
        }
    }
    Ok(result)
}

fn is_subset_of(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (set, other) = set_operands(vm, this, args)?;
    if table(&set).len() as f64 > other.size {
        return Ok(Value::FALSE);
    }
    let cursor = table(&set).cursor();
    while let Some((value, _)) = table(&set).next(&cursor) {
        if !other.has(vm, value)? {
            return Ok(Value::FALSE);
        }
    }
    Ok(Value::TRUE)
}

fn is_superset_of(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (set, other) = set_operands(vm, this, args)?;
    if (table(&set).len() as f64) < other.size {
        return Ok(Value::FALSE);
    }
    let keys = other.keys(vm)?;
    while let Some(value) = vm.step(keys)? {
        if !table(&set).has(value) {
            vm.close_iterator(keys.object)?;
            return Ok(Value::FALSE);
        }
    }
    Ok(Value::TRUE)
}

fn is_disjoint_from(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (set, other) = set_operands(vm, this, args)?;
    if table(&set).len() as f64 <= other.size {
        let cursor = table(&set).cursor();
        while let Some((value, _)) = table(&set).next(&cursor) {
            if other.has(vm, value)? {
                return Ok(Value::FALSE);
            }
        }
    } else {
        let keys = other.keys(vm)?;
        while let Some(value) = vm.step(keys)? {
            if table(&set).has(value) {
                vm.close_iterator(keys.object)?;
                return Ok(Value::FALSE);
            }
        }
    }
    Ok(Value::TRUE)
}

// Weak collections

fn this_weak(vm: &mut Vm, this: Value, is_set: bool) -> Result<Gc<WeakTable>> {
    if let Some(object) = this.downcast::<Object>() {
        match object.kind {
            ObjectKind::WeakMap(table) if !is_set => return Ok(table),
            ObjectKind::WeakSet(table) if is_set => return Ok(table),
            _ => {}
        }
    }
    let name = if is_set { "WeakSet" } else { "WeakMap" };
    let message = format!("this method needs a {name}");
    Err(vm.throw(ErrorKind::TypeError, message))
}

fn check_weak(vm: &mut Vm, value: Value) -> Result<()> {
    if can_be_weak(value) {
        return Ok(());
    }
    let message = format!("{} cannot be held weakly", describe(value));
    Err(vm.throw(ErrorKind::TypeError, message))
}

fn weak_map_constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let table = vm.alloc(WeakTable::default());
    let map = vm.new_collection(this, "WeakMap", Proto::WeakMap, ObjectKind::WeakMap(table))?;
    vm.fill_collection(map, arg(args, 0), "set", true)
}

fn weak_set_constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let table = vm.alloc(WeakTable::default());
    let set = vm.new_collection(this, "WeakSet", Proto::WeakSet, ObjectKind::WeakSet(table))?;
    vm.fill_collection(set, arg(args, 0), "add", false)
}

fn weak_map_get(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let table = this_weak(vm, this, false)?;
    let value = table.entries.borrow().get(&Key(arg(args, 0))).copied();
    Ok(value.unwrap_or(Value::UNDEFINED))
}

fn weak_insert(vm: &mut Vm, table: Gc<WeakTable>, key: Value, value: Value) {
    table.entries.borrow_mut().insert(Key(key), value);
    vm.heap.add_bytes(32);
}

fn weak_map_set(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let table = this_weak(vm, this, false)?;
    check_weak(vm, arg(args, 0))?;
    weak_insert(vm, table, arg(args, 0), arg(args, 1));
    Ok(this)
}

fn weak_map_get_or_insert(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let table = this_weak(vm, this, false)?;
    check_weak(vm, arg(args, 0))?;
    let old = table.entries.borrow().get(&Key(arg(args, 0))).copied();
    if let Some(value) = old {
        return Ok(value);
    }
    weak_insert(vm, table, arg(args, 0), arg(args, 1));
    Ok(arg(args, 1))
}

fn weak_map_get_or_insert_computed(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let table = this_weak(vm, this, false)?;
    let (key, callback) = (arg(args, 0), arg(args, 1));
    check_weak(vm, key)?;
    if !is_callable(callback) {
        return Err(vm.throw_not_callable(callback));
    }
    let old = table.entries.borrow().get(&Key(key)).copied();
    if let Some(value) = old {
        return Ok(value);
    }
    let value = vm.call(callback, Value::UNDEFINED, &[key])?;
    weak_insert(vm, table, key, value);
    Ok(value)
}

fn weak_set_add(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let table = this_weak(vm, this, true)?;
    check_weak(vm, arg(args, 0))?;
    weak_insert(vm, table, arg(args, 0), Value::TRUE);
    Ok(this)
}

fn weak_has(vm: &mut Vm, this: Value, args: &[Value], is_set: bool) -> Result {
    let table = this_weak(vm, this, is_set)?;
    let has = table.entries.borrow().contains_key(&Key(arg(args, 0)));
    Ok(Value::from_bool(has))
}

fn weak_delete(vm: &mut Vm, this: Value, args: &[Value], is_set: bool) -> Result {
    let table = this_weak(vm, this, is_set)?;
    let removed = table.entries.borrow_mut().remove(&Key(arg(args, 0)));
    Ok(Value::from_bool(removed.is_some()))
}
