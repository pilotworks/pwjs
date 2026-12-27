//! `Int8Array` and the like: <https://tc39.es/ecma262/#sec-typedarray-objects>
//!
//! Any call into JS can detach or resize the buffer, so methods look at the length again
//! after each.

use pwjs_gc::Gc;

use crate::arrays::{Callback, Subject, TYPED_ARRAY_METHODS, sorted_order};
use crate::buffers::{ElementKind, Raw, View, buffer};
use crate::builtins::{Builtin, Listing, Result, arg};
use crate::convert::to_boolean;
use crate::error::{ErrorKind, Throw};
use crate::iterators::ArrayIterator;
use crate::object::{NativeCall, NativeFunction, Object, ObjectKind, is_compatible};
use crate::property::{Attributes, Descriptor, PropertyKey, Slot};
use crate::rooted::RootedVec;
use crate::value::Value;
use crate::vm::{Proto, Vm};

pub(crate) struct TypedArray {
    pub kind: ElementKind,
    pub view: View,
}

impl TypedArray {
    /// Returns how many elements there are, or `None` if the array is not within its buffer
    /// any more.
    pub fn length(&self) -> Option<usize> {
        let bytes = self.view.byte_length()?;
        Some(bytes / self.kind.size())
    }

    pub fn get(&self, index: usize) -> Option<Raw> {
        let start = self.position(index)?;
        let buffer = self.view.buffer();
        buffer.with(|bytes| self.kind.read(&bytes[start..]))
    }

    /// Does nothing if there is no such element.
    pub fn set(&self, index: usize, raw: Raw) {
        let Some(start) = self.position(index) else {
            return;
        };
        let size = self.kind.size();
        let new = self.kind.to_bytes(raw);
        let buffer = self.view.buffer();
        buffer.with(|bytes| bytes[start..start + size].copy_from_slice(&new[..size]));
    }

    pub fn is_immutable(&self) -> bool {
        self.view.buffer().is_immutable
    }

    /// Copies all bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let length = self.view.byte_length().unwrap_or(0);
        let from = self.view.offset;
        let bytes = self.view.buffer().copy(from..from + length);
        bytes.unwrap_or_default()
    }

    /// Overwrites the first bytes. There must be enough.
    pub fn write_bytes(&self, new: &[u8]) {
        write_bytes(self, 0, new);
    }

    /// Returns where an element starts in the buffer.
    pub fn position(&self, index: usize) -> Option<usize> {
        (index < self.length()?).then(|| self.view.offset + index * self.kind.size())
    }

    /// Copies elements within the array, which may overlap. Stops at its end.
    fn copy_within(&self, to: usize, from: usize, count: usize) {
        let Some(length) = self.length() else {
            return;
        };
        let rest = |start: usize| length.saturating_sub(start);
        let count = count.min(rest(from)).min(rest(to));
        let size = self.kind.size();
        let start = self.view.offset + from * size;
        if count > 0 {
            let source = start..start + count * size;
            let target = self.view.offset + to * size;
            let buffer = self.view.buffer();
            buffer.with(|bytes| bytes.copy_within(source, target));
        }
    }
}

pub(crate) fn typed_array(object: &Object) -> Option<&TypedArray> {
    match &object.kind {
        ObjectKind::TypedArray(array) => Some(array),
        _ => None,
    }
}

/// The internal methods for keys that are numbers
impl Vm {
    pub(crate) fn typed_get(&mut self, array: &TypedArray, index: Option<u32>) -> Option<Value> {
        let raw = array.get(index? as usize)?;
        Some(self.raw_to_value(raw))
    }

    /// <https://tc39.es/ecma262/#sec-typedarraysetelement>
    pub(crate) fn typed_set(
        &mut self,
        array: &TypedArray,
        index: Option<u32>,
        value: Value,
    ) -> Result<()> {
        let raw = self.to_raw(array.kind, value)?;
        if let Some(index) = index {
            array.set(index as usize, raw);
        }
        Ok(())
    }

    /// <https://tc39.es/ecma262/#sec-typedarray-defineownproperty>
    pub(crate) fn typed_define(
        &mut self,
        array: &TypedArray,
        index: Option<u32>,
        descriptor: &Descriptor,
    ) -> Result<bool> {
        let is_valid = index.is_some_and(|index| array.position(index as usize).is_some());
        if is_valid && array.is_immutable() {
            let value = self.typed_get(array, index);
            let old = value.map(|value| Slot {
                value,
                attributes: Attributes::ENUMERABLE,
            });
            return Ok(is_compatible(false, descriptor, old));
        }
        let refuses = [
            descriptor.configurable,
            descriptor.enumerable,
            descriptor.writable,
        ];
        if !is_valid || refuses.contains(&Some(false)) || descriptor.is_accessor() {
            return Ok(false);
        }
        if let Some(value) = descriptor.value {
            self.typed_set(array, index, value)?;
        }
        Ok(true)
    }

    /// Returns a typed array that is within its buffer, with its length.
    /// <https://tc39.es/ecma262/#sec-validatetypedarray>
    pub(crate) fn check_typed_array(&mut self, value: Value) -> Result<(Gc<Object>, usize)> {
        let object = value.downcast::<Object>();
        let Some(object) = object.filter(|object| typed_array(object).is_some()) else {
            let message = "this method needs a typed array";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let length = typed_array(&object).and_then(TypedArray::length);
        match length {
            Some(length) => Ok((object, length)),
            None => Err(self.throw_detached()),
        }
    }

    /// Like [`Self::check_typed_array`], for methods that change the elements.
    pub(crate) fn check_writable(&mut self, value: Value) -> Result<(Gc<Object>, usize)> {
        let object = value.downcast::<Object>();
        let array = object.as_deref().and_then(typed_array);
        if array.is_some_and(TypedArray::is_immutable) {
            return Err(self.throw_immutable());
        }
        self.check_typed_array(value)
    }
}

// Creation

impl Vm {
    fn wrap_view(&mut self, prototype: Gc<Object>, kind: ElementKind, view: View) -> Gc<Object> {
        let structure = self.root_structure(Some(prototype));
        let array = ObjectKind::TypedArray(TypedArray { kind, view });
        self.alloc(Object::new(structure, array))
    }

    /// Creates an array of zeros with a buffer of its own.
    fn new_typed_array(
        &mut self,
        prototype: Gc<Object>,
        kind: ElementKind,
        length: u64,
    ) -> Result<Gc<Object>> {
        let bytes = length.saturating_mul(kind.size() as u64);
        let buffer = self.new_buffer(self.proto(Proto::ArrayBuffer), bytes, None, false)?;
        let view = View {
            buffer,
            offset: 0,
            length: Some(bytes as usize),
        };
        Ok(self.wrap_view(prototype, kind, view))
    }

    /// Creates a `Uint8Array`.
    pub(crate) fn new_byte_array(
        &mut self,
        prototype: Gc<Object>,
        bytes: &[u8],
    ) -> Result<Gc<Object>> {
        let array = self.new_typed_array(prototype, ElementKind::Uint8, bytes.len() as u64)?;
        typed_array(&array)
            .expect("just created")
            .write_bytes(bytes);
        Ok(array)
    }

    /// Creates a `Uint8Array` for a whole buffer.
    pub(crate) fn byte_view(&mut self, buffer: Gc<Object>) -> Gc<Object> {
        let (prototype, _) = self.realm.typed_arrays[ElementKind::Uint8 as usize];
        let length = crate::buffers::buffer(&buffer).and_then(|buffer| buffer.length());
        let view = View {
            buffer,
            offset: 0,
            length,
        };
        self.wrap_view(prototype, ElementKind::Uint8, view)
    }

    /// Creates an array of the same class as `like`, without asking for its species.
    fn same_typed_array(&mut self, like: &TypedArray, length: usize) -> Result<Gc<Object>> {
        let (prototype, _) = self.realm.typed_arrays[like.kind as usize];
        self.new_typed_array(prototype, like.kind, length as u64)
    }

    /// Calls a constructor that must return a typed array, with at least `length` elements
    /// if that is given.
    /// <https://tc39.es/ecma262/#sec-typedarraycreatefromconstructor>
    fn construct_typed_array(
        &mut self,
        class: Value,
        args: &[Value],
        length: Option<usize>,
    ) -> Result<Gc<Object>> {
        let result = self.construct(class, args)?;
        // The caller changes the elements if it knows how many it needs.
        let (object, actual) = match length {
            Some(_) => self.check_writable(result)?,
            None => self.check_typed_array(result)?,
        };
        if length.is_some_and(|length| actual < length) {
            let message = "the new typed array is too short";
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        Ok(object)
    }

    /// <https://tc39.es/ecma262/#typedarray-species-create>
    fn species_typed_array(
        &mut self,
        object: Gc<Object>,
        args: &[Value],
        length: Option<usize>,
    ) -> Result<Gc<Object>> {
        let kind = typed_array(&object).expect("the caller checked").kind;
        let (_, default) = self.realm.typed_arrays[kind as usize];
        let class = self.species_constructor(object, Value::from_cell(default))?;
        let result = self.construct_typed_array(class, args, length)?;
        let new_kind = typed_array(&result).expect("just checked").kind;
        self.check_same_content(kind, new_kind)?;
        Ok(result)
    }

    fn species_of_length(&mut self, object: Gc<Object>, length: usize) -> Result<Gc<Object>> {
        let args = [Value::from_f64(length as f64)];
        self.species_typed_array(object, &args, Some(length))
    }

    fn check_same_content(&mut self, a: ElementKind, b: ElementKind) -> Result<()> {
        if a.is_bigint() != b.is_bigint() {
            let message = "cannot mix BigInts with numbers in typed arrays";
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        Ok(())
    }

    pub(crate) fn install_typed_arrays(&mut self) {
        let base_prototype = self.proto(Proto::TypedArray);
        self.define_methods(base_prototype, &TYPED_ARRAY_METHODS);
        self.define_methods(base_prototype, &METHODS);
        self.define_getters(
            base_prototype,
            &[
                ("buffer", |vm, this, _| {
                    let object = this_array(vm, this)?;
                    let array = typed_array(&object).expect("just checked");
                    Ok(Value::from_cell(array.view.buffer))
                }),
                ("byteLength", |vm, this, _| {
                    let object = this_array(vm, this)?;
                    let array = typed_array(&object).expect("just checked");
                    let length = array.length().unwrap_or(0) * array.kind.size();
                    Ok(Value::from_f64(length as f64))
                }),
                ("byteOffset", |vm, this, _| {
                    let object = this_array(vm, this)?;
                    let array = typed_array(&object).expect("just checked");
                    let offset = array.length().map_or(0, |_| array.view.offset);
                    Ok(Value::from_f64(offset as f64))
                }),
                ("length", |vm, this, _| {
                    let object = this_array(vm, this)?;
                    let length = typed_array(&object).and_then(TypedArray::length);
                    Ok(Value::from_f64(length.unwrap_or(0) as f64))
                }),
            ],
        );
        let tag = self.symbols.to_string_tag;
        let name = "get [Symbol.toStringTag]";
        self.define_getter(base_prototype, tag, name, |vm, this, _| {
            let object = this.downcast::<Object>();
            Ok(match object.as_deref().and_then(typed_array) {
                Some(array) => vm.new_string_from(&class_name(array.kind)),
                None => Value::UNDEFINED,
            })
        });
        // The same functions under two names.
        let values = self.key_from_str("values");
        let values = self.own_property(base_prototype, values);
        let values = values.expect("just defined").value;
        let key = self.symbols.iterator;
        self.define(base_prototype, key, values, Attributes::HIDDEN);
        let to_string = self.own_property(self.realm.array_prototype, self.names.to_string);
        let to_string = to_string.expect("arrays come first").value;
        let key = self.names.to_string;
        self.define(base_prototype, key, to_string, Attributes::HIDDEN);

        let base = self.new_native(NativeFunction {
            name: "TypedArray".to_owned(),
            length: 0,
            is_constructor: true,
            intrinsic: Default::default(),
            call: Box::new(|vm, this, _| {
                vm.take_new_target(this);
                let message = "`TypedArray` cannot be called";
                Err(vm.throw(ErrorKind::TypeError, message))
            }),
        });
        self.link_class(base, base_prototype);
        self.define_species(base);
        let methods: [(&str, u32, Builtin); 2] = [("from", 1, from), ("of", 0, of)];
        self.define_methods(base, &methods);

        for kind in ElementKind::ALL {
            let prototype = self.new_object(Some(base_prototype));
            let construct: NativeCall =
                Box::new(move |vm, this, args| constructor(vm, this, args, kind));
            let class = self.define_class(&class_name(kind), 3, construct, prototype);
            self.set_prototype(class, Some(base));
            let key = self.key_from_str("BYTES_PER_ELEMENT");
            let size = Value::from_i32(kind.size() as i32);
            for object in [class, prototype] {
                self.define(object, key, size, Attributes::NONE);
            }
            self.realm.typed_arrays.push((prototype, class));
        }
    }
}

fn class_name(kind: ElementKind) -> String {
    format!("{}Array", kind.name())
}

/// Unlike [`Vm::check_typed_array`], also accepts one that is not within its buffer.
fn this_array(vm: &mut Vm, this: Value) -> Result<Gc<Object>> {
    let object = this.downcast::<Object>();
    let object = object.filter(|object| typed_array(object).is_some());
    object.ok_or_else(|| {
        let message = "this method needs a typed array";
        vm.throw(ErrorKind::TypeError, message)
    })
}

/// <https://tc39.es/ecma262/#sec-typedarray>
fn constructor(vm: &mut Vm, this: Value, args: &[Value], kind: ElementKind) -> Result {
    let new_target = vm.take_new_target(this);
    if !this.is_empty() {
        let message = format!("`{}` needs `new`", class_name(kind));
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    let (default, _) = vm.realm.typed_arrays[kind as usize];
    let Some(source) = arg(args, 0).downcast::<Object>() else {
        let length = vm.to_index(arg(args, 0))?;
        let prototype = vm.prototype_for(new_target, default)?;
        let array = vm.new_typed_array(prototype, kind, length)?;
        return Ok(Value::from_cell(array));
    };
    let prototype = vm.prototype_for(new_target, default)?;
    let array = if let Some(source) = typed_array(&source) {
        let Some(length) = source.length() else {
            return Err(vm.throw_detached());
        };
        let array = vm.new_typed_array(prototype, kind, length as u64)?;
        vm.check_same_content(kind, source.kind)?;
        copy_converted(
            typed_array(&array).expect("just created"),
            0,
            source,
            length,
        );
        array
    } else if buffer(&source).is_some() {
        let view = view_of(vm, source, args, kind)?;
        vm.wrap_view(prototype, kind, view)
    } else {
        let iterable = Value::from_cell(source);
        if let Some(method) = vm.get_method(iterable, vm.symbols.iterator)? {
            let values = vm.collect_with(iterable, method)?;
            let array = vm.new_typed_array(prototype, kind, values.len() as u64)?;
            for index in 0..values.len() {
                put(vm, array, index, values.get(index))?;
            }
            array
        } else {
            let length = vm.length_of(source)?;
            let array = vm.new_typed_array(prototype, kind, length)?;
            for index in 0..length {
                let value = vm.get_index(source, index)?;
                put(vm, array, index as usize, value)?;
            }
            array
        }
    };
    Ok(Value::from_cell(array))
}

/// Finds the part of a buffer for the arguments of a constructor.
/// <https://tc39.es/ecma262/#sec-initializetypedarrayfromarraybuffer>
fn view_of(vm: &mut Vm, object: Gc<Object>, args: &[Value], kind: ElementKind) -> Result<View> {
    let size = kind.size() as u64;
    let misaligned = |vm: &mut Vm, what: &str| -> Throw {
        let message = format!("the {what} must be a multiple of {size}");
        vm.throw(ErrorKind::RangeError, message)
    };
    let offset = vm.to_index(arg(args, 1))?;
    if !offset.is_multiple_of(size) {
        return Err(misaligned(vm, "offset"));
    }
    let mut length = None;
    if !arg(args, 2).is_undefined() {
        length = Some(vm.to_index(arg(args, 2))?);
    }
    let buffer = buffer(&object).expect("the caller checked");
    let Some(available) = buffer.length() else {
        return Err(vm.throw_detached());
    };
    let available = available as u64;
    let length = match length {
        Some(length) => Some(length.saturating_mul(size)),
        None if buffer.max_length.is_some() => None,
        None if !available.is_multiple_of(size) => {
            return Err(misaligned(vm, "length of the buffer"));
        }
        None => Some(available.saturating_sub(offset)),
    };
    if offset.saturating_add(length.unwrap_or(0)) > available {
        let message = "the typed array is not within the buffer";
        return Err(vm.throw(ErrorKind::RangeError, message));
    }
    Ok(View {
        buffer: object,
        offset: offset as usize,
        length: length.map(|length| length as usize),
    })
}

/// Copies the first `count` elements of `source`, which must have the same content type.
fn copy_converted(target: &TypedArray, start: usize, source: &TypedArray, count: usize) {
    if target.kind == source.kind {
        // Keeps the bits of NaNs as well.
        let size = source.kind.size();
        let from = source.view.offset;
        // Copied, as both can use the same buffer.
        let Some(bytes) = source.view.buffer().copy(from..from + count * size) else {
            return;
        };
        write_bytes(target, start, &bytes);
        return;
    }
    // Reads everything first, in case both use the same buffer.
    let raws: Vec<_> = (0..count).map_while(|index| source.get(index)).collect();
    for (raw, index) in raws.into_iter().zip(start..) {
        target.set(index, raw);
    }
}

/// Writes elements that are bytes already.
fn write_bytes(target: &TypedArray, start: usize, new: &[u8]) {
    let start = target.view.offset + start * target.kind.size();
    let buffer = target.view.buffer();
    buffer.with(|bytes| bytes[start..start + new.len()].copy_from_slice(new));
}

impl Vm {
    /// Collects the values of an iterable whose iterator method was already read.
    fn collect_with(&mut self, iterable: Value, method: Value) -> Result<RootedVec> {
        let iterator = self.get_iterator_from(iterable, method)?;
        let values = RootedVec::new(self);
        while let Some(value) = self.step(iterator)? {
            values.push(value);
        }
        Ok(values)
    }
}

/// <https://tc39.es/ecma262/#sec-%typedarray%.from>
fn from(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    check_class(vm, this)?;
    let (source, mapper) = (arg(args, 0), arg(args, 1));
    if !mapper.is_undefined() {
        vm.check_callable(mapper)?;
    }
    let method = vm.get_method(source, vm.symbols.iterator)?;
    let (values, object) = match method {
        Some(method) => (Some(vm.collect_with(source, method)?), None),
        // The elements are read one by one below.
        None => (None, Some(vm.to_object(source)?)),
    };
    let length = match (&values, object) {
        (Some(values), _) => values.len() as u64,
        (None, Some(object)) => vm.length_of(object)?,
        (None, None) => unreachable!("one of them is set"),
    };
    let new_args = [Value::from_f64(length as f64)];
    let target = vm.construct_typed_array(this, &new_args, Some(length as usize))?;
    for index in 0..length {
        let mut value = match (&values, object) {
            (Some(values), _) => values.get(index as usize),
            (None, Some(object)) => vm.get_index(object, index)?,
            (None, None) => unreachable!("one of them is set"),
        };
        if !mapper.is_undefined() {
            value = vm.call(
                mapper,
                arg(args, 2),
                &[value, Value::from_f64(index as f64)],
            )?;
        }
        put(vm, target, index as usize, value)?;
    }
    Ok(Value::from_cell(target))
}

fn check_class(vm: &mut Vm, class: Value) -> Result<()> {
    let object = class.downcast::<Object>();
    if object.is_some_and(|object| object.is_constructor()) {
        return Ok(());
    }
    Err(vm.throw_not_constructor(class))
}

/// <https://tc39.es/ecma262/#sec-%typedarray%.of>
fn of(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    check_class(vm, this)?;
    let new_args = [Value::from_f64(args.len() as f64)];
    let target = vm.construct_typed_array(this, &new_args, Some(args.len()))?;
    for (index, value) in args.iter().enumerate() {
        put(vm, target, index, *value)?;
    }
    Ok(Value::from_cell(target))
}

/// Assigns an element of a typed array.
fn put(vm: &mut Vm, target: Gc<Object>, index: usize, value: Value) -> Result<()> {
    let array = typed_array(&target).expect("the caller checked");
    let raw = vm.to_raw(array.kind, value)?;
    array.set(index, raw);
    Ok(())
}

fn get(vm: &mut Vm, source: Gc<Object>, index: usize) -> Value {
    let array = typed_array(&source).expect("the caller checked");
    match array.get(index) {
        Some(raw) => vm.raw_to_value(raw),
        None => Value::UNDEFINED,
    }
}

// Methods. Those that work like the ones of `Array` are there.

const METHODS: [(&str, u32, Builtin); 14] = [
    ("copyWithin", 2, copy_within),
    ("entries", 0, |vm, this, _| {
        iterator(vm, this, Listing::Entries)
    }),
    ("fill", 1, fill),
    ("filter", 1, filter),
    ("keys", 0, |vm, this, _| iterator(vm, this, Listing::Keys)),
    ("map", 1, map),
    ("set", 1, set),
    ("slice", 2, slice),
    ("sort", 1, sort),
    ("subarray", 2, subarray),
    ("toReversed", 0, to_reversed),
    ("toSorted", 1, to_sorted),
    ("values", 0, |vm, this, _| {
        iterator(vm, this, Listing::Values)
    }),
    ("with", 2, with),
];

fn iterator(vm: &mut Vm, this: Value, listing: Listing) -> Result {
    let (object, _) = vm.check_typed_array(this)?;
    let structure = vm.root_structure(Some(vm.realm.array_iterator_prototype));
    let iterator = ObjectKind::ArrayIterator(ArrayIterator::new(object, listing));
    Ok(Value::from_cell(vm.alloc(Object::new(structure, iterator))))
}

/// <https://tc39.es/ecma262/#sec-%typedarray%.prototype.copywithin>
fn copy_within(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (object, length) = vm.check_writable(this)?;
    let length = length as u64;
    let to = vm.to_position(arg(args, 0), length, 0)?;
    let from = vm.to_position(arg(args, 1), length, 0)?;
    let end = vm.to_position(arg(args, 2), length, length)?;
    let count = end.saturating_sub(from).min(length - to);
    if count > 0 {
        vm.check_typed_array(this)?;
        let array = typed_array(&object).expect("just checked");
        array.copy_within(to as usize, from as usize, count as usize);
    }
    Ok(this)
}

/// <https://tc39.es/ecma262/#sec-%typedarray%.prototype.fill>
fn fill(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (object, length) = vm.check_writable(this)?;
    let array = typed_array(&object).expect("just checked");
    let raw = vm.to_raw(array.kind, arg(args, 0))?;
    let start = vm.to_position(arg(args, 1), length as u64, 0)?;
    let end = vm.to_position(arg(args, 2), length as u64, length as u64)?;
    let (_, length) = vm.check_typed_array(this)?;
    for index in start as usize..length.min(end as usize) {
        array.set(index, raw);
    }
    Ok(this)
}

/// <https://tc39.es/ecma262/#sec-%typedarray%.prototype.filter>
fn filter(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let callback = Callback::new::<true>(vm, this, args)?;
    let kept = RootedVec::new(vm);
    for index in 0..callback.length {
        let value = vm.get_index(callback.object, index)?;
        if to_boolean(callback.call(vm, value, index)?) {
            kept.push(value);
        }
    }
    let result = vm.species_of_length(callback.object, kept.len())?;
    for index in 0..kept.len() {
        put(vm, result, index, kept.get(index))?;
    }
    Ok(Value::from_cell(result))
}

/// <https://tc39.es/ecma262/#sec-%typedarray%.prototype.map>
fn map(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let callback = Callback::new::<true>(vm, this, args)?;
    let result = vm.species_of_length(callback.object, callback.length as usize)?;
    for index in 0..callback.length {
        let value = vm.get_index(callback.object, index)?;
        let value = callback.call(vm, value, index)?;
        put(vm, result, index as usize, value)?;
    }
    Ok(Value::from_cell(result))
}

/// <https://tc39.es/ecma262/#sec-%typedarray%.prototype.set>
fn set(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let target = this_array(vm, this)?;
    if typed_array(&target).is_some_and(TypedArray::is_immutable) {
        return Err(vm.throw_immutable());
    }
    let offset = vm.to_integer(arg(args, 1))?;
    if offset < 0.0 {
        return Err(vm.throw(ErrorKind::RangeError, "the offset is negative"));
    }
    let (_, length) = vm.check_typed_array(this)?;
    let array = typed_array(&target).expect("just checked");
    let check = |vm: &mut Vm, count: u64| {
        if count as f64 + offset > length as f64 {
            let message = "the source does not fit in the typed array";
            return Err(vm.throw(ErrorKind::RangeError, message));
        }
        Ok(offset as usize)
    };
    let source = arg(args, 0);
    let object = source.downcast::<Object>();
    if let Some(from) = object.as_deref().and_then(typed_array) {
        let (_, count) = vm.check_typed_array(source)?;
        vm.check_same_content(array.kind, from.kind)?;
        let start = check(vm, count as u64)?;
        copy_converted(array, start, from, count);
        return Ok(Value::UNDEFINED);
    }
    let source = vm.to_object(source)?;
    let count = vm.length_of(source)?;
    let start = check(vm, count)?;
    for index in 0..count {
        let value = vm.get_index(source, index)?;
        put(vm, target, start + index as usize, value)?;
    }
    Ok(Value::UNDEFINED)
}

/// <https://tc39.es/ecma262/#sec-%typedarray%.prototype.slice>
fn slice(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (object, length) = vm.check_typed_array(this)?;
    let start = vm.to_position(arg(args, 0), length as u64, 0)? as usize;
    let end = vm.to_position(arg(args, 1), length as u64, length as u64)? as usize;
    let count = end.saturating_sub(start);
    let result = vm.species_of_length(object, count)?;
    if count == 0 {
        return Ok(Value::from_cell(result));
    }
    let (_, length) = vm.check_typed_array(this)?;
    let source = typed_array(&object).expect("just checked");
    let target = typed_array(&result).expect("just checked");
    let end = end.min(length);
    if source.kind != target.kind {
        for index in start..end {
            let value = get(vm, object, index);
            put(vm, result, index - start, value)?;
        }
        return Ok(Value::from_cell(result));
    }
    let size = source.kind.size();
    let count = end.saturating_sub(start).min(target.length().unwrap_or(0));
    if count == 0 {
        return Ok(Value::from_cell(result));
    }
    let (from, to) = (source.view.offset + start * size, target.view.offset);
    if source.view.buffer == target.view.buffer {
        // Byte by byte, as scripts can see it if both parts overlap.
        source.view.buffer().with(|bytes| {
            for index in 0..count * size {
                bytes[to + index] = bytes[from + index];
            }
        });
    } else if let Some(bytes) = source.view.buffer().copy(from..from + count * size) {
        write_bytes(target, 0, &bytes);
    }
    Ok(Value::from_cell(result))
}

/// <https://tc39.es/ecma262/#sec-%typedarray%.prototype.subarray>
fn subarray(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = this_array(vm, this)?;
    let array = typed_array(&object).expect("just checked");
    let length = array.length().unwrap_or(0) as u64;
    let start = vm.to_position(arg(args, 0), length, 0)?;
    let is_open = array.view.length.is_none() && arg(args, 1).is_undefined();
    let end = vm.to_position(arg(args, 1), length, length)?;
    let offset = array.view.offset as u64 + start * array.kind.size() as u64;
    let count = end.saturating_sub(start);
    let args = [
        Value::from_cell(array.view.buffer),
        Value::from_f64(offset as f64),
        Value::from_f64(count as f64),
    ];
    let args = if is_open { &args[..2] } else { &args[..] };
    vm.species_typed_array(object, args, None)
        .map(Value::from_cell)
}

fn to_reversed(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let (object, length) = vm.check_typed_array(this)?;
    let source = typed_array(&object).expect("just checked");
    let result = vm.same_typed_array(source, length)?;
    let target = typed_array(&result).expect("just created");
    for index in 0..length {
        if let Some(raw) = source.get(length - 1 - index) {
            target.set(index, raw);
        }
    }
    Ok(Value::from_cell(result))
}

/// <https://tc39.es/ecma262/#sec-%typedarray%.prototype.with>
fn with(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (object, length) = vm.check_typed_array(this)?;
    let source = typed_array(&object).expect("just checked");
    let relative = vm.to_integer(arg(args, 0))?;
    let position = if relative < 0.0 {
        length as f64 + relative
    } else {
        relative
    };
    let new = vm.to_raw(source.kind, arg(args, 1))?;
    if position < 0.0
        || source
            .length()
            .is_none_or(|length| position >= length as f64)
    {
        let message = "the index is outside the typed array";
        return Err(vm.throw(ErrorKind::RangeError, message));
    }
    let result = vm.same_typed_array(source, length)?;
    let target = typed_array(&result).expect("just created");
    for index in 0..length {
        let raw = if index == position as usize {
            Some(new)
        } else {
            source.get(index)
        };
        // The conversion above may have made the array shorter.
        let raw = match raw {
            Some(raw) => raw,
            None => vm.to_raw(source.kind, Value::UNDEFINED)?,
        };
        target.set(index, raw);
    }
    Ok(Value::from_cell(result))
}

/// Returns the elements in order.
/// <https://tc39.es/ecma262/#sec-comparetypedarrayelements>
fn sorted(vm: &mut Vm, object: Gc<Object>, length: usize, compare: Value) -> Result<Vec<Raw>> {
    let array = typed_array(&object).expect("the caller checked");
    let mut raws: Vec<_> = (0..length).map_while(|index| array.get(index)).collect();
    if !compare.is_undefined() {
        let values = RootedVec::new(vm);
        for raw in &raws {
            values.push(vm.raw_to_value(*raw));
        }
        let order = sorted_order(vm, &values, compare)?;
        return Ok(order.into_iter().map(|index| raws[index]).collect());
    }
    raws.sort_by(|a, b| match (*a, *b) {
        (Raw::Signed(a), Raw::Signed(b)) => a.cmp(&b),
        (Raw::Unsigned(a), Raw::Unsigned(b)) => a.cmp(&b),
        // Puts -0 before 0, and NaN last whatever its sign is.
        (Raw::Number(a), Raw::Number(b)) => {
            (a.is_nan().cmp(&b.is_nan())).then_with(|| a.total_cmp(&b))
        }
        _ => unreachable!("all elements have the same type"),
    });
    Ok(raws)
}

fn check_compare(vm: &mut Vm, compare: Value) -> Result<()> {
    if !compare.is_undefined() {
        vm.check_callable(compare)?;
    }
    Ok(())
}

/// <https://tc39.es/ecma262/#sec-%typedarray%.prototype.sort>
fn sort(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    check_compare(vm, arg(args, 0))?;
    let (object, length) = vm.check_writable(this)?;
    let raws = sorted(vm, object, length, arg(args, 0))?;
    let array = typed_array(&object).expect("just checked");
    for (index, raw) in raws.into_iter().enumerate() {
        array.set(index, raw);
    }
    Ok(this)
}

fn to_sorted(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    check_compare(vm, arg(args, 0))?;
    let (object, length) = vm.check_typed_array(this)?;
    let source = typed_array(&object).expect("just checked");
    let result = vm.same_typed_array(source, length)?;
    let raws = sorted(vm, object, length, arg(args, 0))?;
    let target = typed_array(&result).expect("just created");
    for (index, raw) in raws.into_iter().enumerate() {
        target.set(index, raw);
    }
    Ok(Value::from_cell(result))
}

/// Returns the object and length for a method that works for both kinds of arrays.
pub(crate) fn typed_subject(vm: &mut Vm, this: Value) -> Result<Subject> {
    let (object, length) = vm.check_typed_array(this)?;
    Ok((object, length as u64))
}

/// Whether the key can only be an element of a typed array, and which one. Nothing if there
/// can be no such element.
/// <https://tc39.es/ecma262/#sec-canonicalnumericindexstring>
pub(crate) fn numeric_index(key: PropertyKey) -> Option<Option<u32>> {
    let string = match key {
        PropertyKey::Index(index) => return Some(Some(index)),
        PropertyKey::String(string) => string,
        PropertyKey::Symbol(_) => return None,
    };
    let units = string.units();
    // Most names cannot be numbers.
    let first = u8::try_from(*units.first()?).ok()?;
    if !matches!(first, b'0'..=b'9' | b'-' | b'I' | b'N') {
        return None;
    }
    let text = String::from_utf16(units).ok()?;
    let number = crate::convert::string_to_number(units);
    let is_canonical = text == "-0" || crate::convert::number_to_string(number) == text;
    is_canonical.then_some(None)
}
