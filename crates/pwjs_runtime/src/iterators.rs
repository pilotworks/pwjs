//! The iterator protocol, and the iterators of arrays and strings:
//! <https://tc39.es/ecma262/#sec-iteration>

use std::cell::Cell;

use pwjs_gc::Gc;

use crate::builtins::{Listing, Result, arg};
use crate::cells::JsString;
use crate::convert::to_boolean;
use crate::error::{ErrorKind, Pending, Throw};
use crate::interpreter::describe;
use crate::object::{Object, ObjectKind, is_callable};
use crate::operators::is_nullish;
use crate::property::{Attributes, PropertyKey};
use crate::rooted::RootedVec;
use crate::value::Value;
use crate::vm::Vm;

/// The state of an array iterator, which works on anything with a `length`.
pub(crate) struct ArrayIterator {
    /// `None` once it is done.
    pub object: Cell<Option<Gc<Object>>>,
    next: Cell<u64>,
    listing: Listing,
}

impl ArrayIterator {
    pub fn new(object: Gc<Object>, listing: Listing) -> Self {
        Self {
            object: Cell::new(Some(object)),
            next: Cell::new(0),
            listing,
        }
    }
}

pub(crate) struct StringIterator {
    pub string: Gc<JsString>,
    next: Cell<usize>,
}

/// An iterator with its `next` method.
/// <https://tc39.es/ecma262/#sec-iterator-records>
#[derive(Clone, Copy)]
pub(crate) struct Iterator {
    pub object: Value,
    pub next: Value,
}

impl Vm {
    /// Returns `None` if there is no such method.
    /// <https://tc39.es/ecma262/#sec-getmethod>
    pub(crate) fn get_method(&mut self, value: Value, key: PropertyKey) -> Result<Option<Value>> {
        let method = self.get_value(value, key)?;
        if is_nullish(method) {
            return Ok(None);
        }
        if !is_callable(method) {
            let message = format!("`{}` is not a function", key.to_string_lossy());
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        Ok(Some(method))
    }

    /// <https://tc39.es/ecma262/#sec-getiterator>
    pub(crate) fn get_iterator(&mut self, value: Value) -> Result<Iterator> {
        let method = if is_nullish(value) {
            None
        } else {
            self.get_method(value, self.symbols.iterator)?
        };
        let Some(method) = method else {
            let message = format!("{} is not iterable", describe(value));
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        self.get_iterator_from(value, method)
    }

    /// <https://tc39.es/ecma262/#sec-getiteratorfrommethod>
    pub(crate) fn get_iterator_from(&mut self, value: Value, method: Value) -> Result<Iterator> {
        let iterator = self.call(method, value, &[])?;
        let Some(object) = iterator.downcast::<Object>() else {
            let message = format!("{} is not an iterator", describe(iterator));
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let next = self.get(object, self.names.next)?;
        let object = iterator;
        Ok(Iterator { object, next })
    }

    /// Returns the next value, or `None` at the end.
    /// <https://tc39.es/ecma262/#sec-iteratorstepvalue>
    pub(crate) fn step(&mut self, iterator: Iterator) -> Result<Option<Value>> {
        // Nothing can tell that this skips the result object.
        if iterator.next == self.realm.array_iterator_next
            && let Some(object) = iterator.object.downcast::<Object>()
            && let ObjectKind::ArrayIterator(state) = &object.kind
        {
            return self.step_array(state);
        }
        match self.step_result(iterator)? {
            Some(result) => self.get(result, self.names.value).map(Some),
            None => Ok(None),
        }
    }

    /// Like [`Self::step`], but returns whether there was a value without reading it.
    pub(crate) fn skip_step(&mut self, iterator: Iterator) -> Result<bool> {
        Ok(self.step_result(iterator)?.is_some())
    }

    /// <https://tc39.es/ecma262/#sec-iteratorstep>
    fn step_result(&mut self, iterator: Iterator) -> Result<Option<Gc<Object>>> {
        let result = self.call(iterator.next, iterator.object, &[])?;
        let Some(object) = result.downcast::<Object>() else {
            let message = format!("{} is not an iterator result", describe(result));
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let is_done = to_boolean(self.get(object, self.names.done)?);
        Ok((!is_done).then_some(object))
    }

    /// Tells an iterator that nothing needs its other values.
    /// <https://tc39.es/ecma262/#sec-iteratorclose>
    pub(crate) fn close_iterator(&mut self, iterator: Value) -> Result<()> {
        let Some(method) = self.get_method(iterator, self.names.return_)? else {
            return Ok(());
        };
        let result = self.call(method, iterator, &[])?;
        if result.downcast::<Object>().is_none() {
            let message = format!("{} is not an iterator result", describe(result));
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        Ok(())
    }

    /// Closes an iterator because of an exception, which wins over one from here.
    /// Only fails with errors that scripts cannot catch.
    pub(crate) fn abandon_iterator(&mut self, iterator: Value) -> Result<()> {
        if self.close_iterator(iterator).is_err() {
            if matches!(self.pending, Some(Pending::Fatal(_))) {
                return Err(Throw);
            }
            self.pending = None;
        }
        Ok(())
    }

    /// Calls `visit` with each value, and closes the iterator if that throws.
    pub(crate) fn iterate(
        &mut self,
        iterator: Iterator,
        mut visit: impl FnMut(&mut Self, Value) -> Result<()>,
    ) -> Result<()> {
        while let Some(value) = self.step(iterator)? {
            let Err(Throw) = visit(self, value) else {
                continue;
            };
            self.close_after_throw(iterator.object)?;
            return Err(Throw);
        }
        Ok(())
    }

    /// Appends an element to an array that scripts cannot see yet, or a hole for
    /// `None`.
    pub(crate) fn append_element(&mut self, array: Gc<Object>, value: Option<Value>) -> Result<()> {
        let ObjectKind::Array(length) = &array.kind else {
            unreachable!("the caller created an array");
        };
        let index = length.value.get();
        if index == u32::MAX {
            return Err(self.throw(ErrorKind::RangeError, "invalid array length"));
        }
        match value {
            Some(value) => {
                let key = PropertyKey::Index(index);
                self.define(array, key, value, Attributes::DEFAULT);
            }
            None => length.value.set(index + 1),
        }
        Ok(())
    }

    /// Appends the remaining values of an iterator to an array.
    pub(crate) fn append_all(&mut self, array: Gc<Object>, iterator: Iterator) -> Result<()> {
        while let Some(value) = self.step(iterator)? {
            self.append_element(array, Some(value))?;
        }
        Ok(())
    }

    /// <https://tc39.es/ecma262/#sec-createarrayiterator>
    fn new_array_iterator(&mut self, this: Value, listing: Listing) -> Result {
        let object = self.to_object(this)?;
        let kind = ObjectKind::ArrayIterator(ArrayIterator::new(object, listing));
        let structure = self.root_structure(Some(self.realm.array_iterator_prototype));
        Ok(Value::from_cell(self.alloc(Object::new(structure, kind))))
    }

    fn step_array(&mut self, state: &ArrayIterator) -> Result<Option<Value>> {
        let Some(object) = state.object.get() else {
            return Ok(None);
        };
        // Getters can call this again, so the order matters.
        let index = state.next.get();
        let length = if matches!(object.kind, ObjectKind::TypedArray(_)) {
            self.check_typed_array(Value::from_cell(object))?.1 as u64
        } else {
            self.length_of(object)?
        };
        if index >= length {
            state.object.set(None);
            return Ok(None);
        }
        state.next.set(index + 1);
        let key = Value::from_f64(index as f64);
        Ok(Some(match state.listing {
            Listing::Keys => key,
            Listing::Values => self.get_index(object, index)?,
            Listing::Entries => {
                let entry = RootedVec::new(self);
                entry.push(key);
                entry.push(self.get_index(object, index)?);
                Value::from_cell(self.array_from(&entry))
            }
        }))
    }

    /// Returns the value of a property if every object like this gets it from `prototype`,
    /// without running anything.
    fn plain_property(&mut self, prototype: Gc<Object>, key: PropertyKey) -> Option<Value> {
        let slot = self.own_property(prototype, key)?;
        (!slot.attributes.has(Attributes::ACCESSOR)).then_some(slot.value)
    }

    /// Creates an iterator for the values of an array, if scripts have not changed how that
    /// works.
    pub(crate) fn new_plain_array_iterator(&mut self, array: Gc<Object>) -> Option<Gc<Object>> {
        let is_plain = array.is_array()
            && array.structure.get().has_no_properties()
            && array.prototype() == Some(self.realm.array_prototype)
            && self.plain_property(self.realm.array_prototype, self.symbols.iterator)?
                == self.realm.array_values
            && self.plain_property(self.realm.array_iterator_prototype, self.names.next)?
                == self.realm.array_iterator_next;
        if !is_plain {
            return None;
        }
        let structure = self.root_structure(Some(self.realm.array_iterator_prototype));
        let state = ObjectKind::ArrayIterator(ArrayIterator::new(array, Listing::Values));
        Some(self.alloc(Object::new(structure, state)))
    }

    /// Returns the next value of an iterator, or `None` at the end. Fails if that is not an
    /// array iterator, or takes more than reading an element.
    pub(crate) fn step_array_quietly(
        &mut self,
        iterator: Value,
        next: Value,
    ) -> Option<Option<Value>> {
        let object = iterator.downcast::<Object>()?;
        let ObjectKind::ArrayIterator(state) = &object.kind else {
            return None;
        };
        if next != self.realm.array_iterator_next || state.listing != Listing::Values {
            return None;
        }
        let Some(array) = state.object.get() else {
            return Some(None);
        };
        let ObjectKind::Array(length) = &array.kind else {
            return None;
        };
        let index = state.next.get();
        if index >= length.value.get().into() {
            state.object.set(None);
            return Some(None);
        }
        let value = array.elements.borrow().dense(index as u32)?;
        state.next.set(index + 1);
        Some(Some(value))
    }

    /// Whether closing an iterator has no effect, as it is one of an array without a `return`.
    pub(crate) fn closes_quietly(&mut self, iterator: Value) -> bool {
        let key = self.names.return_;
        let object = iterator.downcast::<Object>();
        object.is_some_and(|object| {
            matches!(object.kind, ObjectKind::ArrayIterator(_))
                && object.structure.get().has_no_properties()
                && object.prototype() == Some(self.realm.array_iterator_prototype)
                && self.realm.array_iterator_prototype.prototype()
                    == Some(self.realm.iterator_prototype)
                && self.realm.iterator_prototype.prototype() == Some(self.realm.object_prototype)
                && [
                    self.realm.array_iterator_prototype,
                    self.realm.iterator_prototype,
                    self.realm.object_prototype,
                ]
                .iter()
                .all(|prototype| self.own_property(*prototype, key).is_none())
        })
    }

    /// <https://tc39.es/ecma262/#sec-createiterresultobject>
    pub(crate) fn iterator_result(&mut self, value: Option<Value>) -> Value {
        let result = self.new_object(Some(self.realm.object_prototype));
        let done = Value::from_bool(value.is_none());
        let value = value.unwrap_or(Value::UNDEFINED);
        self.define(result, self.names.value, value, Attributes::DEFAULT);
        self.define(result, self.names.done, done, Attributes::DEFAULT);
        Value::from_cell(result)
    }

    pub(crate) fn install_iterators(&mut self) {
        let key = self.symbols.iterator;
        let name = "[Symbol.iterator]";
        let hidden = Attributes::HIDDEN;
        self.define_method(
            self.realm.iterator_prototype,
            key,
            name,
            0,
            return_this,
            hidden,
        );

        let next = self.names.next;
        let prototype = self.realm.array_iterator_prototype;
        let method = self.define_method(prototype, next, "next", 0, array_iterator_next, hidden);
        self.realm.array_iterator_next = method;
        self.define_tag(prototype, "Array Iterator");

        let prototype = self.realm.string_iterator_prototype;
        self.define_method(prototype, next, "next", 0, string_iterator_next, hidden);
        self.define_tag(prototype, "String Iterator");
        self.define_method(
            self.realm.string_prototype,
            key,
            name,
            0,
            string_iterator,
            hidden,
        );

        let array = self.realm.array_prototype;
        self.define_methods(array, &[("entries", 0, entries), ("keys", 0, keys)]);
        let values_key = self.key_from_str("values");
        // The same function under two names.
        self.realm.array_values =
            self.define_method(array, values_key, "values", 0, values, hidden);
        self.define(array, key, self.realm.array_values, hidden);
    }
}

fn return_this(_: &mut Vm, this: Value, _: &[Value]) -> Result {
    Ok(this)
}

fn entries(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    vm.new_array_iterator(this, Listing::Entries)
}

fn keys(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    vm.new_array_iterator(this, Listing::Keys)
}

fn values(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    vm.new_array_iterator(this, Listing::Values)
}

/// <https://tc39.es/ecma262/#sec-%arrayiteratorprototype%.next>
fn array_iterator_next(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = this.downcast::<Object>();
    let Some(ObjectKind::ArrayIterator(state)) = object.as_ref().map(|object| &object.kind) else {
        let message = "this method needs an array iterator";
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    let value = vm.step_array(state)?;
    Ok(vm.iterator_result(value))
}

/// <https://tc39.es/ecma262/#sec-string.prototype-%symbol.iterator%>
fn string_iterator(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    if is_nullish(this) {
        let message = "String.prototype[Symbol.iterator] needs a value";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    let mut units = Vec::new();
    vm.append_string(this, &mut units)?;
    let string = vm.alloc(JsString::new(units));
    let next = Cell::new(0);
    let kind = ObjectKind::StringIterator(StringIterator { string, next });
    let structure = vm.root_structure(Some(vm.realm.string_iterator_prototype));
    Ok(Value::from_cell(vm.alloc(Object::new(structure, kind))))
}

/// <https://tc39.es/ecma262/#sec-%stringiteratorprototype%.next>
fn string_iterator_next(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = this.downcast::<Object>();
    let Some(ObjectKind::StringIterator(state)) = object.as_ref().map(|object| &object.kind) else {
        let message = "this method needs a string iterator";
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    let start = state.next.get();
    let value = match &state.string.units()[start..] {
        [] => None,
        // A surrogate pair is one character.
        [high @ 0xD800..=0xDBFF, low @ 0xDC00..=0xDFFF, ..] => Some(vec![*high, *low]),
        [unit, ..] => Some(vec![*unit]),
    };
    let value = value.map(|units| {
        state.next.set(start + units.len());
        vm.new_string(units)
    });
    Ok(vm.iterator_result(value))
}

/// <https://tc39.es/ecma262/#sec-array.from>
pub(crate) fn array_from(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (items, map) = (arg(args, 0), arg(args, 1));
    if !map.is_undefined() && !is_callable(map) {
        return Err(vm.throw_not_callable(map));
    }
    let mapped = |vm: &mut Vm, value: Value, index: u64| {
        if map.is_undefined() {
            return Ok(value);
        }
        let index = Value::from_f64(index as f64);
        vm.call(map, arg(args, 2), &[value, index])
    };
    let class = this.downcast::<Object>();
    let is_constructor = class.is_some_and(|class| class.is_constructor());

    if is_nullish(items) {
        let message = format!("{} is not iterable", describe(items));
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    let mut index = 0;
    let result = if let Some(method) = vm.get_method(items, vm.symbols.iterator)? {
        let result = if is_constructor {
            let result = vm.construct(this, &[])?;
            vm.to_object(result)?
        } else {
            vm.new_array(0)
        };
        let iterator = vm.get_iterator_from(items, method)?;
        vm.iterate(iterator, |vm, value| {
            let value = mapped(vm, value, index)?;
            vm.create_index(result, index, value)?;
            index += 1;
            Ok(())
        })?;
        result
    } else {
        let items = vm.to_object(items)?;
        let length = vm.length_of(items)?;
        let result = if is_constructor {
            let result = vm.construct(this, &[Value::from_f64(length as f64)])?;
            vm.to_object(result)?
        } else {
            vm.result_array(length)?
        };
        while index < length {
            let value = vm.get_index(items, index)?;
            let value = mapped(vm, value, index)?;
            vm.create_index(result, index, value)?;
            index += 1;
        }
        result
    };
    vm.put_length(result, index)?;
    Ok(Value::from_cell(result))
}

/// <https://tc39.es/ecma262/#sec-object.fromentries>
pub(crate) fn object_from_entries(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let iterator = vm.get_iterator(arg(args, 0))?;
    let result = vm.new_object(Some(vm.realm.object_prototype));
    vm.iterate(iterator, |vm, entry| {
        let Some(entry) = entry.downcast::<Object>() else {
            let message = format!("{} is not an entry", describe(entry));
            return Err(vm.throw(ErrorKind::TypeError, message));
        };
        let key = vm.get_index(entry, 0)?;
        let value = vm.get_index(entry, 1)?;
        let key = vm.to_property_key(key)?;
        vm.define(result, key, value, Attributes::DEFAULT);
        Ok(())
    })?;
    Ok(Value::from_cell(result))
}

/// Calls `visit` with the key that `callback` returns for each value, and that value.
/// <https://tc39.es/ecma262/#sec-groupby>
pub(crate) fn group_by(
    vm: &mut Vm,
    items: Value,
    callback: Value,
    mut visit: impl FnMut(&mut Vm, Value, Value) -> Result<()>,
) -> Result<()> {
    if is_nullish(items) {
        let message = format!("{} is not iterable", describe(items));
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    if !is_callable(callback) {
        return Err(vm.throw_not_callable(callback));
    }
    let iterator = vm.get_iterator(items)?;
    let mut index = 0.0;
    vm.iterate(iterator, |vm, value| {
        let key = vm.call(callback, Value::UNDEFINED, &[value, Value::from_f64(index)])?;
        index += 1.0;
        visit(vm, key, value)
    })
}

/// <https://tc39.es/ecma262/#sec-object.groupby>
pub(crate) fn object_group_by(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let groups = vm.new_object(None);
    group_by(vm, arg(args, 0), arg(args, 1), |vm, key, value| {
        let key = vm.to_property_key(key)?;
        let group = match vm.own_property(groups, key) {
            Some(slot) => slot.value.downcast().expect("the groups are arrays"),
            None => {
                let group = vm.new_array(0);
                vm.define(groups, key, Value::from_cell(group), Attributes::DEFAULT);
                group
            }
        };
        vm.append_element(group, Some(value))
    })?;
    Ok(Value::from_cell(groups))
}
