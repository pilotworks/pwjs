//! Arrays and `Array`: <https://tc39.es/ecma262/#sec-array-objects>
//!
//! As in the spec, the methods work on anything with a `length`.

use pwjs_bytecode::{Instruction, Op};
use pwjs_gc::Gc;
use pwjs_syntax::ast::Flow;

use crate::builtins::{Builtin, Result, arg};
use crate::convert::{f64_to_int32, to_boolean};
use crate::elements::Elements;
use crate::error::ErrorKind;
use crate::object::{Object, ObjectKind, is_callable};
use crate::operators::{is_nullish, same_value, strict_equals};
use crate::property::{Attributes, PropertyKey};
use crate::rooted::RootedVec;
use crate::typed_arrays::typed_subject;
use crate::value::Value;
use crate::vm::Vm;

/// 2^53 - 1, the largest length an object can have.
const MAX_LENGTH: u64 = (1 << 53) - 1;

pub(crate) const ARRAY_METHODS: [(&str, u32, Builtin); 35] = [
    ("at", 1, at::<false>),
    ("concat", 1, concat),
    ("copyWithin", 2, copy_within),
    ("every", 1, every::<false>),
    ("fill", 1, fill),
    ("filter", 1, filter),
    ("find", 1, find::<false>),
    ("findIndex", 1, find_index::<false>),
    ("findLast", 1, find_last::<false>),
    ("findLastIndex", 1, find_last_index::<false>),
    ("flat", 0, flat),
    ("flatMap", 1, flat_map),
    ("forEach", 1, for_each::<false>),
    ("includes", 1, includes::<false>),
    ("indexOf", 1, index_of::<false>),
    ("join", 1, join::<false>),
    ("lastIndexOf", 1, last_index_of::<false>),
    ("map", 1, map),
    ("pop", 0, pop),
    ("push", 1, push),
    ("reduce", 1, reduce::<false>),
    ("reduceRight", 1, reduce_right::<false>),
    ("reverse", 0, reverse::<false>),
    ("shift", 0, shift),
    ("slice", 2, slice),
    ("some", 1, some::<false>),
    ("sort", 1, sort),
    ("splice", 2, splice),
    ("toLocaleString", 0, to_locale_string::<false>),
    ("toReversed", 0, to_reversed),
    ("toSorted", 1, to_sorted),
    ("toSpliced", 2, to_spliced),
    ("toString", 0, to_string),
    ("unshift", 1, unshift),
    ("with", 2, with),
];

pub(crate) fn key_at(vm: &mut Vm, index: u64) -> PropertyKey {
    vm.index_key(index)
}

fn number(n: u64) -> Value {
    Value::from_f64(n as f64)
}

/// Helpers for arrays and objects with a `length`
/// The methods of `%TypedArray%.prototype` that only differ in how they find the length.
pub(crate) const TYPED_ARRAY_METHODS: [(&str, u32, Builtin); 16] = [
    ("at", 1, at::<true>),
    ("every", 1, every::<true>),
    ("find", 1, find::<true>),
    ("findIndex", 1, find_index::<true>),
    ("findLast", 1, find_last::<true>),
    ("findLastIndex", 1, find_last_index::<true>),
    ("forEach", 1, for_each::<true>),
    ("includes", 1, includes::<true>),
    ("indexOf", 1, index_of::<true>),
    ("join", 1, join::<true>),
    ("lastIndexOf", 1, last_index_of::<true>),
    ("reduce", 1, reduce::<true>),
    ("reduceRight", 1, reduce_right::<true>),
    ("reverse", 0, reverse::<true>),
    ("some", 1, some::<true>),
    ("toLocaleString", 0, to_locale_string::<true>),
];

/// An object with its length.
pub(crate) type Subject = (Gc<Object>, u64);

/// Returns what a method works on: any object, or a valid typed array.
fn subject<const TYPED: bool>(vm: &mut Vm, this: Value) -> Result<Subject> {
    if TYPED {
        return typed_subject(vm, this);
    }
    let object = vm.to_object(this)?;
    let length = vm.length_of(object)?;
    Ok((object, length))
}

impl Vm {
    /// Creates an array with `length` holes.
    pub(crate) fn new_array(&mut self, length: u32) -> Gc<Object> {
        let structure = self.root_structure(Some(self.realm.array_prototype));
        let array = Object::new(structure, ObjectKind::Array(Default::default()));
        if let ObjectKind::Array(own) = &array.kind {
            own.value.set(length);
        }
        self.alloc(array)
    }

    /// Appends a value to an array if that takes nothing but adding an element. Returns the
    /// new length.
    #[inline]
    pub(crate) fn append_quietly(
        &mut self,
        array: Gc<Object>,
        index: Option<u32>,
        value: Value,
    ) -> Option<u32> {
        let ObjectKind::Array(own) = &array.kind else {
            return None;
        };
        let length = own.value.get();
        // A prototype with elements could have a setter there.
        let has_plain_prototypes = array.prototype() == Some(self.realm.array_prototype)
            && self.realm.array_prototype.prototype() == Some(self.realm.object_prototype)
            && [self.realm.array_prototype, self.realm.object_prototype]
                .iter()
                .all(|prototype| prototype.elements.borrow().dense_len() == Some(0));
        let is_possible = has_plain_prototypes
            && array.is_extensible.get()
            && !own.is_read_only.get()
            && index.is_none_or(|index| index == length)
            && length < i32::MAX as u32
            && array.elements_mut().push_dense(length, value);
        if !is_possible {
            return None;
        }
        self.heap.add_bytes(size_of::<Value>());
        own.value.set(length + 1);
        Some(length + 1)
    }

    pub(crate) fn array_from(&mut self, values: &RootedVec) -> Gc<Object> {
        let array = self.new_array(values.len() as u32);
        *array.elements_mut() = Elements::of(values.values().to_vec());
        array
    }

    /// Converts a value that is assigned to the `length` of an array.
    /// <https://tc39.es/ecma262/#sec-arraysetlength>
    pub(crate) fn to_array_length(&mut self, value: Value) -> Result<u32> {
        // The spec converts twice, which `valueOf` can notice.
        let length = f64_to_int32(self.to_number(value)?) as u32;
        if f64::from(length) != self.to_number(value)? {
            return Err(self.throw(ErrorKind::RangeError, "invalid array length"));
        }
        Ok(length)
    }

    /// <https://tc39.es/ecma262/#sec-tointegerorinfinity>
    pub(crate) fn to_integer(&mut self, value: Value) -> Result<f64> {
        let n = self.to_number(value)?;
        // Adding zero turns -0 into 0.
        Ok(if n.is_nan() { 0.0 } else { n.trunc() + 0.0 })
    }

    /// <https://tc39.es/ecma262/#sec-lengthofarraylike>
    pub(crate) fn length_of(&mut self, object: Gc<Object>) -> Result<u64> {
        if let ObjectKind::Array(length) = &object.kind {
            return Ok(u64::from(length.value.get()));
        }
        let length = self.get(object, self.names.length)?;
        let length = self.to_integer(length)?;
        Ok(length.clamp(0.0, MAX_LENGTH as f64) as u64)
    }

    /// Converts an argument that counts from the end if it is negative.
    pub(crate) fn to_position(&mut self, value: Value, length: u64, default: u64) -> Result<u64> {
        if value.is_undefined() {
            return Ok(default);
        }
        let relative = self.to_integer(value)?;
        let length = length as f64;
        let position = if relative < 0.0 {
            (length + relative).max(0.0)
        } else {
            relative.min(length)
        };
        Ok(position as u64)
    }

    pub(crate) fn get_index(&mut self, object: Gc<Object>, index: u64) -> Result {
        let key = key_at(self, index);
        self.get(object, key)
    }

    /// Returns `None` for holes.
    fn get_present(&mut self, object: Gc<Object>, index: u64) -> Result<Option<Value>> {
        let key = key_at(self, index);
        self.get_if_present(object, key, Value::from_cell(object))
    }

    /// Assigns, or deletes if there is no value. Throws if that fails.
    fn put(&mut self, object: Gc<Object>, index: u64, value: Option<Value>) -> Result<()> {
        let key = key_at(self, index);
        match value {
            Some(value) => self.set_value(Value::from_cell(object), key, value, true),
            None if self.delete_property(object, key)? => Ok(()),
            None => {
                let message = format!("cannot delete `{}`", key.to_string_lossy());
                Err(self.throw(ErrorKind::TypeError, message))
            }
        }
    }

    pub(crate) fn put_length(&mut self, object: Gc<Object>, length: u64) -> Result<()> {
        let key = self.names.length;
        self.set_value(Value::from_cell(object), key, number(length), true)
    }

    /// Returns `Array`.
    fn array_constructor(&mut self) -> Gc<Object> {
        self.realm
            .array_class
            .expect("set when the builtins were installed")
    }

    /// <https://tc39.es/ecma262/#sec-createdatapropertyorthrow>
    pub(crate) fn create_property(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        value: Value,
    ) -> Result<()> {
        if self.create_data_property(object, key, value)? {
            return Ok(());
        }
        let message = format!("cannot define `{}`", key.to_string_lossy());
        Err(self.throw(ErrorKind::TypeError, message))
    }

    pub(crate) fn check_callable(&mut self, value: Value) -> Result {
        if is_callable(value) {
            Ok(value)
        } else {
            Err(self.throw_not_callable(value))
        }
    }

    fn check_length(&mut self, length: u64) -> Result<()> {
        if length > MAX_LENGTH {
            return Err(self.throw(ErrorKind::TypeError, "the array would be too long"));
        }
        Ok(())
    }

    /// Creates an array for a result with this length.
    pub(crate) fn result_array(&mut self, length: u64) -> Result<Gc<Object>> {
        match u32::try_from(length) {
            Ok(length) => Ok(self.new_array(length)),
            Err(_) => Err(self.throw(ErrorKind::RangeError, "invalid array length")),
        }
    }

    /// Creates the array for the result of a method called on `original`, whose
    /// class can choose another one.
    /// <https://tc39.es/ecma262/#sec-arrayspeciescreate>
    fn species_array(&mut self, original: Gc<Object>, length: u64) -> Result<Gc<Object>> {
        if !self.is_array(original)? {
            return self.result_array(length);
        }
        let mut class = self.get(original, self.names.constructor)?;
        if let Some(object) = class.downcast::<Object>() {
            if self.is_other_array_class(object) {
                return self.result_array(length);
            }
            class = self.get(object, self.symbols.species)?;
            if class.is_null() {
                class = Value::UNDEFINED;
            }
        }
        if class.is_undefined() || class == Value::from_cell(self.array_constructor()) {
            return self.result_array(length);
        }
        let result = self.construct(class, &[number(length)])?;
        self.to_object(result)
    }

    /// Creates an element of a result, which may be any kind of object.
    pub(crate) fn create_index(
        &mut self,
        object: Gc<Object>,
        index: u64,
        value: Value,
    ) -> Result<()> {
        let key = key_at(self, index);
        // Appending to an array needs no closer look.
        if let ObjectKind::Array(length) = &object.kind
            && object.is_extensible.get()
            && !length.is_read_only.get()
            && object.elements.borrow().dense_len() == Some(index as usize)
        {
            self.define(object, key, value, Attributes::DEFAULT);
            return Ok(());
        }
        self.create_property(object, key, value)
    }
}

// Array itself

/// <https://tc39.es/ecma262/#sec-array>
pub(crate) fn array_constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let prototype = vm.instance_prototype(this, vm.realm.array_prototype)?;
    let array = match args {
        [length] if length.is_number() => {
            let length = vm.to_array_length(*length)?;
            vm.new_array(length)
        }
        _ => {
            let list = RootedVec::new(vm);
            list.extend(args);
            vm.array_from(&list)
        }
    };
    vm.set_prototype(array, Some(prototype));
    Ok(Value::from_cell(array))
}

pub(crate) fn array_is_array(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    Ok(Value::from_bool(match arg(args, 0).downcast::<Object>() {
        Some(object) => vm.is_array(object)?,
        None => false,
    }))
}

/// <https://tc39.es/ecma262/#sec-array.of>
pub(crate) fn array_of(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let class = this
        .downcast::<Object>()
        .filter(|class| class.is_constructor());
    if class.is_none() || class == Some(vm.array_constructor()) {
        return Ok(array_with(vm, args));
    }
    let length = number(args.len() as u64);
    let array = vm.construct(this, &[length])?;
    let object = vm.to_object(array)?;
    for (value, index) in args.iter().zip(0..) {
        vm.create_index(object, index, *value)?;
    }
    vm.put_length(object, args.len() as u64)?;
    Ok(array)
}

fn array_with(vm: &mut Vm, values: &[Value]) -> Value {
    let list = RootedVec::new(vm);
    list.extend(values);
    Value::from_cell(vm.array_from(&list))
}

// Access from the ends

fn at<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (object, length) = subject::<TYPED>(vm, this)?;
    let length = length as f64;
    let relative = vm.to_integer(arg(args, 0))?;
    let index = if relative < 0.0 {
        length + relative
    } else {
        relative
    };
    if index < 0.0 || index >= length {
        return Ok(Value::UNDEFINED);
    }
    vm.get_index(object, index as u64)
}

fn push(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = vm.to_object(this)?;
    let length = vm.length_of(object)?;
    vm.check_length(length + args.len() as u64)?;
    for (value, index) in args.iter().zip(length..) {
        vm.put(object, index, Some(*value))?;
    }
    let length = length + args.len() as u64;
    vm.put_length(object, length)?;
    Ok(number(length))
}

fn pop(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = vm.to_object(this)?;
    let Some(last) = vm.length_of(object)?.checked_sub(1) else {
        vm.put_length(object, 0)?;
        return Ok(Value::UNDEFINED);
    };
    let value = vm.get_index(object, last)?;
    vm.put(object, last, None)?;
    vm.put_length(object, last)?;
    Ok(value)
}

fn shift(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = vm.to_object(this)?;
    let length = vm.length_of(object)?;
    if length == 0 {
        vm.put_length(object, 0)?;
        return Ok(Value::UNDEFINED);
    }
    if let ObjectKind::Array(own) = &object.kind
        && !own.is_read_only.get()
        && object.elements.borrow().dense_len() == Some(length as usize)
        && let Some(first) = object.elements_mut().shift()
    {
        own.value.set(own.value.get() - 1);
        return Ok(first);
    }
    let first = vm.get_index(object, 0)?;
    for index in 1..length {
        let value = vm.get_present(object, index)?;
        vm.put(object, index - 1, value)?;
    }
    vm.put(object, length - 1, None)?;
    vm.put_length(object, length - 1)?;
    Ok(first)
}

fn unshift(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = vm.to_object(this)?;
    let length = vm.length_of(object)?;
    let count = args.len() as u64;
    if count > 0 {
        vm.check_length(length + count)?;
        for index in (0..length).rev() {
            let value = vm.get_present(object, index)?;
            vm.put(object, index + count, value)?;
        }
        for (value, index) in args.iter().zip(0..) {
            vm.put(object, index, Some(*value))?;
        }
    }
    vm.put_length(object, length + count)?;
    Ok(number(length + count))
}

// Copying and rearranging

fn slice(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = vm.to_object(this)?;
    let length = vm.length_of(object)?;
    let start = vm.to_position(arg(args, 0), length, 0)?;
    let end = vm.to_position(arg(args, 1), length, length)?;
    let count = end.saturating_sub(start);
    let result = vm.species_array(object, count)?;
    for index in start..end {
        if let Some(value) = vm.get_present(object, index)? {
            vm.create_index(result, index - start, value)?;
        }
    }
    vm.put_length(result, count)?;
    Ok(Value::from_cell(result))
}

/// <https://tc39.es/ecma262/#sec-array.prototype.splice>
fn splice(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = vm.to_object(this)?;
    let length = vm.length_of(object)?;
    let start = vm.to_position(arg(args, 0), length, 0)?;
    let items = args.get(2..).unwrap_or(&[]);
    let removed = match args {
        [] => 0,
        [_] => length - start,
        _ => vm.to_integer(args[1])?.clamp(0.0, (length - start) as f64) as u64,
    };
    let added = items.len() as u64;
    vm.check_length(length - removed + added)?;

    let result = vm.species_array(object, removed)?;
    for index in 0..removed {
        if let Some(value) = vm.get_present(object, start + index)? {
            vm.create_index(result, index, value)?;
        }
    }
    vm.put_length(result, removed)?;
    let tail = start + removed..length;
    if added < removed {
        for index in tail {
            let value = vm.get_present(object, index)?;
            vm.put(object, index - removed + added, value)?;
        }
        for index in (length - removed + added..length).rev() {
            vm.put(object, index, None)?;
        }
    } else if added > removed {
        for index in tail.rev() {
            let value = vm.get_present(object, index)?;
            vm.put(object, index - removed + added, value)?;
        }
    }
    for (item, index) in items.iter().zip(start..) {
        vm.put(object, index, Some(*item))?;
    }
    vm.put_length(object, length - removed + added)?;
    Ok(Value::from_cell(result))
}

/// Returns the object if `concat` adds its elements rather than the object itself.
/// <https://tc39.es/ecma262/#sec-isconcatspreadable>
fn spreadable(vm: &mut Vm, item: Value) -> Result<Option<Gc<Object>>> {
    let Some(object) = item.downcast::<Object>() else {
        return Ok(None);
    };
    let choice = vm.get(object, vm.symbols.is_concat_spreadable)?;
    let is_spreadable = if choice.is_undefined() {
        vm.is_array(object)?
    } else {
        to_boolean(choice)
    };
    Ok(is_spreadable.then_some(object))
}

fn concat(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = vm.to_object(this)?;
    let result = vm.species_array(object, 0)?;
    let mut length = 0;
    for item in std::iter::once(&Value::from_cell(object)).chain(args) {
        match spreadable(vm, *item)? {
            Some(array) => {
                let count = vm.length_of(array)?;
                vm.check_length(length + count)?;
                for index in 0..count {
                    if let Some(value) = vm.get_present(array, index)? {
                        vm.create_index(result, length + index, value)?;
                    }
                }
                length += count;
            }
            None => {
                vm.check_length(length + 1)?;
                vm.create_index(result, length, *item)?;
                length += 1;
            }
        }
    }
    // Holes at the end count as well.
    vm.put_length(result, length)?;
    Ok(Value::from_cell(result))
}

fn reverse<const TYPED: bool>(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    if TYPED {
        vm.check_writable(this)?;
    }
    let (object, length) = subject::<TYPED>(vm, this)?;
    for low in 0..length / 2 {
        let high = length - 1 - low;
        let low_value = vm.get_present(object, low)?;
        let high_value = vm.get_present(object, high)?;
        if low_value.is_some() || high_value.is_some() {
            vm.put(object, low, high_value)?;
            vm.put(object, high, low_value)?;
        }
    }
    Ok(Value::from_cell(object))
}

fn fill(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = vm.to_object(this)?;
    let length = vm.length_of(object)?;
    let start = vm.to_position(arg(args, 1), length, 0)?;
    let end = vm.to_position(arg(args, 2), length, length)?;
    for index in start..end {
        vm.put(object, index, Some(arg(args, 0)))?;
    }
    Ok(Value::from_cell(object))
}

/// <https://tc39.es/ecma262/#sec-array.prototype.sort>
fn sort(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let compare = arg(args, 0);
    if !compare.is_undefined() {
        vm.check_callable(compare)?;
    }
    let object = vm.to_object(this)?;
    let length = vm.length_of(object)?;
    if length < 2 {
        return Ok(Value::from_cell(object));
    }
    let values = RootedVec::new(vm);
    for index in 0..length {
        if let Some(value) = vm.get_present(object, index)? {
            values.push(value);
        }
    }
    let count = values.len() as u64;
    for (value, index) in sorted(vm, &values, compare)?.into_iter().zip(0..) {
        vm.put(object, index, Some(value))?;
    }
    // Holes go to the end.
    for hole in count..length {
        vm.put(object, hole, None)?;
    }
    Ok(Value::from_cell(object))
}

/// Returns the values in order, with `undefined` after everything else.
fn sorted(vm: &mut Vm, values: &RootedVec, compare: Value) -> Result<RootedVec> {
    let defined = RootedVec::new(vm);
    for value in values.values().iter().filter(|value| !value.is_undefined()) {
        defined.push(*value);
    }
    let result = RootedVec::new(vm);
    for position in sorted_order(vm, &defined, compare)? {
        result.push(defined.get(position));
    }
    for _ in defined.len()..values.len() {
        result.push(Value::UNDEFINED);
    }
    Ok(result)
}

/// Reads all elements of an object, holes as `undefined`, for a method that returns a new
/// array of this length.
fn all_values(vm: &mut Vm, object: Gc<Object>, length: u64) -> Result<RootedVec> {
    vm.result_array(length)?;
    let values = RootedVec::new(vm);
    for index in 0..length {
        values.push(vm.get_index(object, index)?);
    }
    Ok(values)
}

fn to_sorted(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let compare = arg(args, 0);
    if !compare.is_undefined() {
        vm.check_callable(compare)?;
    }
    let object = vm.to_object(this)?;
    let length = vm.length_of(object)?;
    let values = all_values(vm, object, length)?;
    let values = sorted(vm, &values, compare)?;
    Ok(Value::from_cell(vm.array_from(&values)))
}

fn to_reversed(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = vm.to_object(this)?;
    let length = vm.length_of(object)?;
    vm.result_array(length)?;
    let values = RootedVec::new(vm);
    for index in (0..length).rev() {
        values.push(vm.get_index(object, index)?);
    }
    Ok(Value::from_cell(vm.array_from(&values)))
}

/// <https://tc39.es/ecma262/#sec-array.prototype.tospliced>
fn to_spliced(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = vm.to_object(this)?;
    let length = vm.length_of(object)?;
    let start = vm.to_position(arg(args, 0), length, 0)?;
    let removed = match args {
        [] => 0,
        [_] => length - start,
        _ => vm.to_integer(args[1])?.clamp(0.0, (length - start) as f64) as u64,
    };
    let items = args.get(2..).unwrap_or(&[]);
    let new_length = length - removed + items.len() as u64;
    vm.check_length(new_length)?;
    vm.result_array(new_length)?;
    let values = RootedVec::new(vm);
    for index in 0..start {
        values.push(vm.get_index(object, index)?);
    }
    values.extend(items);
    for index in start + removed..length {
        values.push(vm.get_index(object, index)?);
    }
    Ok(Value::from_cell(vm.array_from(&values)))
}

/// <https://tc39.es/ecma262/#sec-array.prototype.with>
fn with(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = vm.to_object(this)?;
    let length = vm.length_of(object)?;
    let relative = vm.to_integer(arg(args, 0))?;
    let position = if relative < 0.0 {
        length as f64 + relative
    } else {
        relative
    };
    if position < 0.0 || position >= length as f64 {
        return Err(vm.throw(ErrorKind::RangeError, "the index is outside the array"));
    }
    vm.result_array(length)?;
    let values = RootedVec::new(vm);
    for index in 0..length {
        let value = if index == position as u64 {
            arg(args, 1)
        } else {
            vm.get_index(object, index)?
        };
        values.push(value);
    }
    Ok(Value::from_cell(vm.array_from(&values)))
}

/// <https://tc39.es/ecma262/#sec-array.prototype.copywithin>
fn copy_within(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = vm.to_object(this)?;
    let length = vm.length_of(object)?;
    let to = vm.to_position(arg(args, 0), length, 0)?;
    let from = vm.to_position(arg(args, 1), length, 0)?;
    let end = vm.to_position(arg(args, 2), length, length)?;
    let count = end.saturating_sub(from).min(length - to);
    let mut copy = |offset: u64| {
        let value = vm.get_present(object, from + offset)?;
        vm.put(object, to + offset, value)
    };
    // Backwards if the target would overwrite the source.
    if from < to && to < from + count {
        (0..count).rev().try_for_each(&mut copy)?;
    } else {
        (0..count).try_for_each(&mut copy)?;
    }
    Ok(Value::from_cell(object))
}

/// Appends the elements of `source` to `target`, with those of arrays in it instead of
/// the arrays, down to `depth` levels.
/// <https://tc39.es/ecma262/#sec-flattenintoarray>
fn flatten(
    vm: &mut Vm,
    target: Gc<Object>,
    (source, length): (Gc<Object>, u64),
    start: u64,
    depth: f64,
    callback: Option<&Callback>,
) -> Result<u64> {
    let mut next = start;
    for index in 0..length {
        let Some(mut value) = vm.get_present(source, index)? else {
            continue;
        };
        if let Some(callback) = callback {
            value = callback.call(vm, value, index)?;
        }
        match value.downcast::<Object>() {
            Some(array) if depth > 0.0 && vm.is_array(array)? => {
                let length = vm.length_of(array)?;
                let source = (array, length);
                next = vm.nested(|vm| flatten(vm, target, source, next, depth - 1.0, None))?;
            }
            _ => {
                vm.check_length(next + 1)?;
                vm.create_index(target, next, value)?;
                next += 1;
            }
        }
    }
    Ok(next)
}

fn flat(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = vm.to_object(this)?;
    let length = vm.length_of(object)?;
    let depth = match arg(args, 0) {
        depth if depth.is_undefined() => 1.0,
        depth => vm.to_integer(depth)?,
    };
    let array = vm.species_array(object, 0)?;
    flatten(vm, array, (object, length), 0, depth, None)?;
    Ok(Value::from_cell(array))
}

fn flat_map(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let callback = Callback::new::<false>(vm, this, args)?;
    let array = vm.species_array(callback.object, 0)?;
    let source = (callback.object, callback.length);
    flatten(vm, array, source, 0, 1.0, Some(&callback))?;
    Ok(Value::from_cell(array))
}

/// Returns the positions of `values` in the order of their strings.
fn sorted_by_string(vm: &mut Vm, values: &RootedVec) -> Result<Vec<usize>> {
    let mut units = Vec::new();
    // Where each string ends.
    let mut ends = vec![0];
    for i in 0..values.len() {
        vm.append_string(values.get(i), &mut units)?;
        ends.push(units.len());
    }
    let text = |i: usize| &units[ends[i]..ends[i + 1]];
    let mut order: Vec<usize> = (0..values.len()).collect();
    order.sort_by(|a, b| text(*a).cmp(text(*b)));
    Ok(order)
}

/// Whether a function is `(a, b) => a - b`, or the same the other way around. Returns `true` for
/// the latter.
fn subtracts(function: Value) -> Option<bool> {
    let object = function.downcast::<Object>()?;
    let code = object.as_function()?.code;
    let sub = Instruction::decode(&code.words, 0)?;
    let end = Instruction::decode(&code.words, sub.end)?;
    let is_match = code.flow == Flow::Normal
        && code.params == 2
        && code.has_simple_params
        && sub.op == Op::Sub
        && end.op == Op::Return
        && sub.narrow[0] == end.narrow[0];
    match sub.narrow[1..] {
        [0, 1] if is_match => Some(false),
        [1, 0] if is_match => Some(true),
        _ => None,
    }
}

/// Sorts without calling a function, which nothing can tell if all values are numbers.
fn sorted_by_number(values: &RootedVec, is_descending: bool) -> Option<Vec<usize>> {
    let number = |value: &Value| value.as_f64().filter(|number| !number.is_nan());
    let numbers: Option<Vec<f64>> = values.values().iter().map(number).collect();
    let numbers = numbers?;
    let mut order: Vec<usize> = (0..numbers.len()).collect();
    // Both zeros are equal, as their difference is zero.
    let compare = |a: &usize, b: &usize| numbers[*a].partial_cmp(&numbers[*b]);
    order.sort_by(|a, b| {
        let order = if is_descending {
            compare(b, a)
        } else {
            compare(a, b)
        };
        order.expect("there is no NaN")
    });
    Some(order)
}

/// Returns the positions of `values` in sorted order. This is a stable merge
/// sort, since the one in the standard library cannot stop when `compare`
/// throws.
pub(crate) fn sorted_order(vm: &mut Vm, values: &RootedVec, compare: Value) -> Result<Vec<usize>> {
    if compare.is_undefined() {
        return sorted_by_string(vm, values);
    }
    if let Some(is_descending) = subtracts(compare)
        && let Some(order) = sorted_by_number(values, is_descending)
    {
        return Ok(order);
    }
    let is_greater = |vm: &mut Vm, a: usize, b: usize| -> Result<bool> {
        let args = [values.get(a), values.get(b)];
        let result = vm.call(compare, Value::UNDEFINED, &args)?;
        Ok(vm.to_number(result)? > 0.0)
    };

    let mut order: Vec<usize> = (0..values.len()).collect();
    let mut merged = Vec::with_capacity(order.len());
    let mut width = 1;
    while width < order.len() {
        merged.clear();
        for pair in order.chunks(width * 2) {
            let (mut left, mut right) = pair.split_at(width.min(pair.len()));
            // Makes sorting what is in order already take one call for each value.
            if width > 1
                && let ([.., a], [b, ..]) = (left, right)
                && !is_greater(vm, *a, *b)?
            {
                merged.extend_from_slice(pair);
                continue;
            }
            while let ([a, left_rest @ ..], [b, right_rest @ ..]) = (left, right) {
                if is_greater(vm, *a, *b)? {
                    merged.push(*b);
                    right = right_rest;
                } else {
                    merged.push(*a);
                    left = left_rest;
                }
            }
            merged.extend_from_slice(left);
            merged.extend_from_slice(right);
        }
        std::mem::swap(&mut order, &mut merged);
        width *= 2;
    }
    Ok(order)
}

// Searching

fn index_of<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (object, length) = subject::<TYPED>(vm, this)?;
    if length == 0 {
        return Ok(Value::from_i32(-1));
    }
    let start = vm.to_position(arg(args, 1), length, 0)?;
    for index in start..length {
        if let Some(value) = vm.get_present(object, index)?
            && strict_equals(value, arg(args, 0))
        {
            return Ok(number(index));
        }
    }
    Ok(Value::from_i32(-1))
}

fn last_index_of<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (object, length) = subject::<TYPED>(vm, this)?;
    if length == 0 {
        return Ok(Value::from_i32(-1));
    }
    // Unlike elsewhere, passing `undefined` is not the same as passing nothing.
    let end = match args.get(1) {
        Some(from) => {
            let from = vm.to_integer(*from)?;
            let from = if from < 0.0 {
                length as f64 + from
            } else {
                from
            };
            (from + 1.0).clamp(0.0, length as f64) as u64
        }
        None => length,
    };
    for index in (0..end).rev() {
        if let Some(value) = vm.get_present(object, index)?
            && strict_equals(value, arg(args, 0))
        {
            return Ok(number(index));
        }
    }
    Ok(Value::from_i32(-1))
}

fn includes<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (object, length) = subject::<TYPED>(vm, this)?;
    if length == 0 {
        return Ok(Value::FALSE);
    }
    let start = vm.to_position(arg(args, 1), length, 0)?;
    let wanted = arg(args, 0);
    for index in start..length {
        let value = vm.get_index(object, index)?;
        // Finds NaN, and does not tell the zeros apart.
        if strict_equals(value, wanted) || same_value(value, wanted) {
            return Ok(Value::TRUE);
        }
    }
    Ok(Value::FALSE)
}

// Methods that call a function for each element

/// Calls the first argument of a method with an element, its index and the
/// object.
pub(crate) struct Callback {
    pub object: Gc<Object>,
    pub length: u64,
    function: Value,
    this: Value,
    /// Typed arrays have no holes, not even beyond their end.
    is_typed: bool,
}

impl Callback {
    pub fn new<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result<Self> {
        let (object, length) = subject::<TYPED>(vm, this)?;
        Ok(Self {
            object,
            length,
            function: vm.check_callable(arg(args, 0))?,
            this: arg(args, 1),
            is_typed: TYPED,
        })
    }

    /// Returns `None` for holes.
    fn element(&self, vm: &mut Vm, index: u64) -> Result<Option<Value>> {
        if self.is_typed {
            return vm.get_index(self.object, index).map(Some);
        }
        vm.get_present(self.object, index)
    }

    pub fn call(&self, vm: &mut Vm, value: Value, index: u64) -> Result {
        let args = [value, number(index), Value::from_cell(self.object)];
        vm.call(self.function, self.this, &args)
    }

    /// Calls `visit` with the value and result for each element that is not a
    /// hole, until that returns `true`. Returns whether it did.
    fn visit(
        &self,
        vm: &mut Vm,
        mut visit: impl FnMut(&mut Vm, u64, Value, Value) -> Result<bool>,
    ) -> Result<bool> {
        for index in 0..self.length {
            if let Some(value) = self.element(vm, index)? {
                let result = self.call(vm, value, index)?;
                if visit(vm, index, value, result)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Returns the first element, holes included, that the function accepts.
    fn search(
        &self,
        vm: &mut Vm,
        indices: impl Iterator<Item = u64>,
    ) -> Result<Option<(u64, Value)>> {
        for index in indices {
            let value = vm.get_index(self.object, index)?;
            if to_boolean(self.call(vm, value, index)?) {
                return Ok(Some((index, value)));
            }
        }
        Ok(None)
    }
}

fn for_each<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    Callback::new::<TYPED>(vm, this, args)?.visit(vm, |_, _, _, _| Ok(false))?;
    Ok(Value::UNDEFINED)
}

fn map(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let callback = Callback::new::<false>(vm, this, args)?;
    let array = vm.species_array(callback.object, callback.length)?;
    callback.visit(vm, |vm, index, _, result| {
        vm.create_index(array, index, result)?;
        Ok(false)
    })?;
    Ok(Value::from_cell(array))
}

fn filter(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let callback = Callback::new::<false>(vm, this, args)?;
    let array = vm.species_array(callback.object, 0)?;
    let mut next = 0;
    callback.visit(vm, |vm, _, value, result| {
        if to_boolean(result) {
            vm.create_index(array, next, value)?;
            next += 1;
        }
        Ok(false)
    })?;
    Ok(Value::from_cell(array))
}

fn some<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let callback = Callback::new::<TYPED>(vm, this, args)?;
    let found = callback.visit(vm, |_, _, _, result| Ok(to_boolean(result)))?;
    Ok(Value::from_bool(found))
}

fn every<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let callback = Callback::new::<TYPED>(vm, this, args)?;
    let failed = callback.visit(vm, |_, _, _, result| Ok(!to_boolean(result)))?;
    Ok(Value::from_bool(!failed))
}

fn find<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let callback = Callback::new::<TYPED>(vm, this, args)?;
    let found = callback.search(vm, 0..callback.length)?;
    Ok(found.map_or(Value::UNDEFINED, |(_, value)| value))
}

fn find_index<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let callback = Callback::new::<TYPED>(vm, this, args)?;
    let found = callback.search(vm, 0..callback.length)?;
    Ok(found.map_or(Value::from_i32(-1), |(index, _)| number(index)))
}

fn find_last<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let callback = Callback::new::<TYPED>(vm, this, args)?;
    let found = callback.search(vm, (0..callback.length).rev())?;
    Ok(found.map_or(Value::UNDEFINED, |(_, value)| value))
}

fn find_last_index<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let callback = Callback::new::<TYPED>(vm, this, args)?;
    let found = callback.search(vm, (0..callback.length).rev())?;
    Ok(found.map_or(Value::from_i32(-1), |(index, _)| number(index)))
}

fn reduce<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let callback = Callback::new::<TYPED>(vm, this, args)?;
    fold(vm, &callback, args, 0..callback.length)
}

fn reduce_right<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let callback = Callback::new::<TYPED>(vm, this, args)?;
    fold(vm, &callback, args, (0..callback.length).rev())
}

fn fold(
    vm: &mut Vm,
    callback: &Callback,
    args: &[Value],
    indices: impl Iterator<Item = u64>,
) -> Result {
    let object = callback.object;
    let mut result = args.get(1).copied();
    for index in indices {
        let Some(value) = callback.element(vm, index)? else {
            continue;
        };
        result = Some(match result {
            Some(previous) => {
                let args = [previous, value, number(index), Value::from_cell(object)];
                vm.call(callback.function, Value::UNDEFINED, &args)?
            }
            None => value,
        });
    }
    result.ok_or_else(|| {
        let message = "cannot reduce an empty array without an initial value";
        vm.throw(ErrorKind::TypeError, message)
    })
}

// Conversion

fn join<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (object, length) = subject::<TYPED>(vm, this)?;
    without_cycle(vm, object, |vm| {
        join_elements(vm, object, length, arg(args, 0))
    })
}

/// <https://tc39.es/ecma262/#sec-array.prototype.tolocalestring>
fn to_locale_string<const TYPED: bool>(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let args = [arg(args, 0), arg(args, 1)];
    let (object, length) = subject::<TYPED>(vm, this)?;
    without_cycle(vm, object, |vm| {
        let mut units = Vec::new();
        let key = vm.key_from_str("toLocaleString");
        for index in 0..length {
            if index > 0 {
                units.push(u16::from(b','));
            }
            let value = vm.get_index(object, index)?;
            if !is_nullish(value) {
                let method = vm.get_value(value, key)?;
                let text = vm.call(method, value, &args)?;
                vm.append_string(text, &mut units)?;
            }
            vm.check_string_length(units.len())?;
        }
        Ok(vm.new_string(units))
    })
}

fn without_cycle(vm: &mut Vm, object: Gc<Object>, join: impl FnOnce(&mut Vm) -> Result) -> Result {
    // Engines agree on this for an array inside itself, although the spec would
    // recurse forever.
    if vm.joining.contains(&object) {
        return Ok(vm.new_string([]));
    }
    vm.joining.push(object);
    let result = join(vm);
    vm.joining.pop();
    result
}

fn join_elements(vm: &mut Vm, object: Gc<Object>, length: u64, separator: Value) -> Result {
    let mut separator_units = vec![u16::from(b',')];
    if !separator.is_undefined() {
        separator_units.clear();
        vm.append_string(separator, &mut separator_units)?;
    }
    let mut units = Vec::new();
    for index in 0..length {
        if index > 0 {
            units.extend_from_slice(&separator_units);
        }
        let value = vm.get_index(object, index)?;
        if !is_nullish(value) {
            vm.append_string(value, &mut units)?;
        }
        vm.check_string_length(units.len())?;
    }
    Ok(vm.new_string(units))
}

/// <https://tc39.es/ecma262/#sec-array.prototype.tostring>
fn to_string(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = vm.to_object(this)?;
    let key = vm.key_from_str("join");
    let method = vm.get(object, key)?;
    if is_callable(method) {
        return vm.call(method, Value::from_cell(object), &[]);
    }
    crate::builtins::object_to_string(vm, Value::from_cell(object), &[])
}
