//! Objects and their internal methods:
//! <https://tc39.es/ecma262/#sec-ordinary-and-exotic-objects-behaviours>

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use pwjs_gc::Gc;
use pwjs_syntax::ast::FunctionKind;

use crate::cells::{Accessor, Environment, JsString};
use crate::code::Code;
use crate::error::{ErrorKind, Throw};
use crate::operators::same_value;
use crate::property::{Attributes, Descriptor, PropertyKey, Slot};
use crate::structure::Structure;
use crate::value::Value;
use crate::vm::Vm;

pub struct Object {
    pub(crate) structure: Cell<Gc<Structure>>,
    /// The values of the properties that the structure describes.
    slots: RefCell<Vec<Value>>,
    /// Properties with an index as their key. Arrays will get faster kinds.
    elements: RefCell<BTreeMap<u32, Slot>>,
    /// The structure of objects that have this one as their prototype.
    pub(crate) structure_for_children: Cell<Option<Gc<Structure>>>,
    /// Whether `length`, `name` and `prototype` of a function still have to be
    /// created. Most functions never need them.
    is_incomplete: Cell<bool>,
    pub(crate) kind: ObjectKind,
}

pub(crate) enum ObjectKind {
    Ordinary,
    Function(Function),
    Native(NativeFunction),
    /// The object form of a string, number or boolean.
    Primitive(Value),
    /// The global object. Its properties are in `Vm::globals`.
    Global,
}

/// A function written in JS.
pub(crate) struct Function {
    pub code: Gc<Code>,
    /// The environment it was created in. `None` at the top level.
    pub env: Option<Gc<Environment>>,
    /// Replaces the name in the code, for names only known at run time.
    pub name: Cell<Option<Value>>,
}

pub(crate) type NativeCall = Box<dyn Fn(&mut Vm, Value, &[Value]) -> Result<Value, Throw>>;

/// A function implemented by the engine or the host. Gets `this` and the
/// arguments.
pub(crate) struct NativeFunction {
    pub name: String,
    pub length: u32,
    pub is_constructor: bool,
    pub call: NativeCall,
}

impl Object {
    pub(crate) fn new(structure: Gc<Structure>, kind: ObjectKind) -> Self {
        let is_function = matches!(kind, ObjectKind::Function(_) | ObjectKind::Native(_));
        Self {
            structure: Cell::new(structure),
            slots: RefCell::default(),
            elements: RefCell::default(),
            structure_for_children: Cell::new(None),
            is_incomplete: Cell::new(is_function),
            kind,
        }
    }

    pub(crate) fn as_function(&self) -> Option<&Function> {
        match &self.kind {
            ObjectKind::Function(function) => Some(function),
            _ => None,
        }
    }

    /// Returns the name a function was created with, or `None` if this is not a
    /// function.
    pub fn function_name(&self) -> Option<String> {
        match &self.kind {
            ObjectKind::Function(function) => Some(match function.name.get() {
                Some(name) => name.downcast::<JsString>()?.to_string_lossy(),
                None => function.code.name.clone(),
            }),
            ObjectKind::Native(native) => Some(native.name.clone()),
            _ => None,
        }
    }

    pub(crate) fn is_callable(&self) -> bool {
        matches!(self.kind, ObjectKind::Function(_) | ObjectKind::Native(_))
    }

    pub(crate) fn prototype(&self) -> Option<Gc<Object>> {
        self.structure.get().prototype
    }
}

/// Returns whether `value` can be called.
pub(crate) fn is_callable(value: Value) -> bool {
    value
        .downcast::<Object>()
        .is_some_and(|object| object.is_callable())
}

/// Properties of the object itself
impl Vm {
    pub(crate) fn new_object(&mut self, prototype: Option<Gc<Object>>) -> Gc<Object> {
        let structure = self.root_structure(prototype);
        self.alloc(Object::new(structure, ObjectKind::Ordinary))
    }

    /// Creates the properties that every function starts with.
    #[cold]
    fn complete_function(&mut self, object: Gc<Object>) {
        object.is_incomplete.set(false);
        let (length, has_prototype) = match &object.kind {
            ObjectKind::Function(function) => (
                function.code.params,
                function.code.kind == Some(FunctionKind::Normal),
            ),
            ObjectKind::Native(native) => (native.length, false),
            _ => return,
        };
        let name = match object.as_function().and_then(|f| f.name.get()) {
            Some(name) => name,
            None => {
                let name = object.function_name().unwrap_or_default();
                self.new_string(name.encode_utf16().collect::<Vec<_>>())
            }
        };
        let length = Value::from_f64(f64::from(length));
        let attributes = Attributes::CONFIGURABLE;
        self.define(object, self.names.length, length, attributes);
        self.define(object, self.names.name, name, attributes);
        if has_prototype {
            let prototype = self.new_object(Some(self.object_prototype));
            let constructor = Value::from_cell(object);
            let attributes = Attributes::HIDDEN;
            self.define(prototype, self.names.constructor, constructor, attributes);
            let prototype = Value::from_cell(prototype);
            let attributes = Attributes::WRITABLE;
            self.define(object, self.names.prototype, prototype, attributes);
        }
    }

    /// <https://tc39.es/ecma262/#sec-ordinarygetownproperty>
    pub(crate) fn own_property(&mut self, object: Gc<Object>, key: PropertyKey) -> Option<Slot> {
        if object.is_incomplete.get() {
            self.complete_function(object);
        }
        if let ObjectKind::Primitive(value) = object.kind
            && let Some(slot) = self.string_property(value, key)
        {
            return Some(slot);
        }
        match key {
            PropertyKey::Index(index) => object.elements.borrow().get(&index).copied(),
            PropertyKey::String(_) if matches!(object.kind, ObjectKind::Global) => {
                self.globals.property(key)
            }
            PropertyKey::String(_) => {
                let (slot, attributes) = object.structure.get().lookup(key)?;
                let value = object.slots.borrow()[slot];
                Some(Slot { value, attributes })
            }
        }
    }

    /// Returns a property that `value` has because it is a string.
    fn string_property(&mut self, value: Value, key: PropertyKey) -> Option<Slot> {
        let string = value.downcast::<JsString>()?;
        match key {
            PropertyKey::Index(index) => {
                let unit = *string.units().get(index as usize)?;
                Some(Slot {
                    value: self.new_string([unit]),
                    attributes: Attributes::ENUMERABLE,
                })
            }
            key => (key == self.names.length).then(|| Slot {
                value: Value::from_f64(string.units().len() as f64),
                attributes: Attributes::NONE,
            }),
        }
    }

    /// Creates or replaces a property without any checks.
    ///
    /// All writes to properties go through here, so this is also the place for
    /// the write barrier.
    pub(crate) fn define(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        value: Value,
        attributes: Attributes,
    ) {
        if object.is_incomplete.get() {
            self.complete_function(object);
        }
        if let PropertyKey::Index(index) = key {
            let slot = Slot { value, attributes };
            object.elements.borrow_mut().insert(index, slot);
            return;
        }
        if matches!(object.kind, ObjectKind::Global) {
            self.globals
                .set_property(key, Some(Slot { value, attributes }));
            return;
        }
        let structure = object.structure.get();
        let Some((slot, old_attributes)) = structure.lookup(key) else {
            let next = self.extend_structure(structure, key, attributes);
            object.structure.set(next);
            object.slots.borrow_mut().push(value);
            return;
        };
        if attributes != old_attributes {
            self.make_dictionary(object)
                .set_attributes(slot, attributes);
        }
        object.slots.borrow_mut()[slot] = value;
    }

    fn make_dictionary(&mut self, object: Gc<Object>) -> Gc<Structure> {
        let mut structure = object.structure.get();
        if !structure.is_dictionary {
            structure = self.dictionary(structure, structure.prototype);
            object.structure.set(structure);
        }
        structure
    }

    /// <https://tc39.es/ecma262/#sec-ordinarydelete>
    pub(crate) fn delete(&mut self, object: Gc<Object>, key: PropertyKey) -> bool {
        let Some(slot) = self.own_property(object, key) else {
            return true;
        };
        if !slot.attributes.has(Attributes::CONFIGURABLE) {
            return false;
        }
        if let PropertyKey::Index(index) = key {
            object.elements.borrow_mut().remove(&index);
        } else if matches!(object.kind, ObjectKind::Global) {
            self.globals.set_property(key, None);
        } else {
            let kept = self.make_dictionary(object).remove(key);
            if let Some(kept) = kept {
                let mut slots = object.slots.borrow_mut();
                *slots = kept.into_iter().map(|slot| slots[slot]).collect();
            }
        }
        true
    }

    /// <https://tc39.es/ecma262/#sec-validateandapplypropertydescriptor>
    pub(crate) fn define_own_property(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        new: Descriptor,
    ) -> bool {
        let old = self.own_property(object, key);
        let old_attributes = old.map_or(Attributes::NONE, |old| old.attributes);
        let old_accessor = old.filter(|_| old_attributes.has(Attributes::ACCESSOR));
        let old_accessor = old_accessor.map(|old| accessor(old.value));
        if let Some(old) = old
            && !old_attributes.has(Attributes::CONFIGURABLE)
        {
            let changes = |new: Option<Value>, old| new.is_some_and(|new| !same_value(new, old));
            let is_enumerable = old_attributes.has(Attributes::ENUMERABLE);
            if new.configurable == Some(true) || new.enumerable.is_some_and(|e| e != is_enumerable)
            {
                return false;
            }
            if let Some(old) = old_accessor {
                if new.is_data() || changes(new.get, old.get) || changes(new.set, old.set) {
                    return false;
                }
            } else if new.is_accessor()
                || (!old_attributes.has(Attributes::WRITABLE)
                    && (new.writable == Some(true) || changes(new.value, old.value)))
            {
                return false;
            }
        }

        // Whatever is not given stays, unless the kind of property changes.
        let flag = |new: Option<bool>, flag| {
            Attributes::when(new.unwrap_or(old_attributes.has(flag)), flag)
        };
        let mut attributes = flag(new.enumerable, Attributes::ENUMERABLE)
            | flag(new.configurable, Attributes::CONFIGURABLE);
        let is_accessor = new.is_accessor() || (old_accessor.is_some() && !new.is_data());
        let value = if is_accessor {
            attributes = attributes | Attributes::ACCESSOR;
            let (get, set) =
                old_accessor.map_or((Value::UNDEFINED, Value::UNDEFINED), |a| (a.get, a.set));
            Value::from_cell(self.alloc(Accessor {
                get: new.get.unwrap_or(get),
                set: new.set.unwrap_or(set),
            }))
        } else {
            attributes = attributes | flag(new.writable, Attributes::WRITABLE);
            let old = old.filter(|_| old_accessor.is_none());
            let old = old.map_or(Value::UNDEFINED, |old| old.value);
            new.value.unwrap_or(old)
        };
        self.define(object, key, value, attributes);
        true
    }

    /// Returns `false` if that is not allowed.
    /// <https://tc39.es/ecma262/#sec-ordinarysetprototypeof>
    pub(crate) fn set_prototype(
        &mut self,
        object: Gc<Object>,
        prototype: Option<Gc<Object>>,
    ) -> bool {
        if object.prototype() == prototype {
            return true;
        }
        if object == self.object_prototype {
            return false;
        }
        let mut ancestor = prototype;
        while let Some(current) = ancestor {
            if current == object {
                return false;
            }
            ancestor = current.prototype();
        }
        let structure = object.structure.get();
        let structure = if structure.has_no_properties() && !structure.is_dictionary {
            self.root_structure(prototype)
        } else {
            self.dictionary(structure, prototype)
        };
        object.structure.set(structure);
        true
    }
}

/// Operations that follow the prototype chain or run JS
impl Vm {
    /// Finds a property on `object` or its prototype chain.
    pub(crate) fn find_property(&mut self, object: Gc<Object>, key: PropertyKey) -> Option<Slot> {
        let mut current = object;
        loop {
            if let Some(slot) = self.own_property(current, key) {
                return Some(slot);
            }
            current = current.prototype()?;
        }
    }

    /// Returns the value of a property that was found, calling its getter if it
    /// has one.
    pub(crate) fn slot_value(&mut self, slot: Slot, receiver: Value) -> Result<Value, Throw> {
        if !slot.attributes.has(Attributes::ACCESSOR) {
            return Ok(slot.value);
        }
        let getter = accessor(slot.value).get;
        if getter.is_undefined() {
            return Ok(Value::UNDEFINED);
        }
        self.call(getter, receiver, &[])
    }

    /// <https://tc39.es/ecma262/#sec-ordinaryget>
    pub(crate) fn get(&mut self, object: Gc<Object>, key: PropertyKey) -> Result<Value, Throw> {
        match self.find_property(object, key) {
            Some(slot) => self.slot_value(slot, Value::from_cell(object)),
            None => Ok(Value::UNDEFINED),
        }
    }

    /// Reads a property of any value.
    /// <https://tc39.es/ecma262/#sec-getv>
    pub(crate) fn get_value(&mut self, base: Value, key: PropertyKey) -> Result<Value, Throw> {
        if let Some(object) = base.downcast::<Object>() {
            return self.get(object, key);
        }
        if let Some(slot) = self.string_property(base, key) {
            return Ok(slot.value);
        }
        let Some(prototype) = self.primitive_prototype(base) else {
            let base = if base.is_null() { "null" } else { "undefined" };
            let message = format!("cannot read `{}` of {base}", key.to_string_lossy());
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        match self.find_property(prototype, key) {
            Some(slot) => self.slot_value(slot, base),
            None => Ok(Value::UNDEFINED),
        }
    }

    /// Assigns a property of any value. Throws in strict code if that fails.
    /// <https://tc39.es/ecma262/#sec-putvalue>
    pub(crate) fn set_value(
        &mut self,
        base: Value,
        key: PropertyKey,
        value: Value,
        strict: bool,
    ) -> Result<(), Throw> {
        let object = base.downcast::<Object>();
        let Some(start) = object.or_else(|| self.primitive_prototype(base)) else {
            let base = if base.is_null() { "null" } else { "undefined" };
            let message = format!("cannot set `{}` of {base}", key.to_string_lossy());
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let is_string_property = object.is_none() && self.string_property(base, key).is_some();
        if (is_string_property || !self.set(start, key, value, base)?) && strict {
            let message = format!("cannot assign to `{}`", key.to_string_lossy());
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        Ok(())
    }

    /// Returns `false` if the property cannot be assigned.
    /// <https://tc39.es/ecma262/#sec-ordinaryset>
    fn set(
        &mut self,
        start: Gc<Object>,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> Result<bool, Throw> {
        let object = receiver.downcast::<Object>();
        let mut current = Some(start);
        while let Some(holder) = current {
            let Some(slot) = self.own_property(holder, key) else {
                current = holder.prototype();
                continue;
            };
            if slot.attributes.has(Attributes::ACCESSOR) {
                let setter = accessor(slot.value).set;
                if setter.is_undefined() {
                    return Ok(false);
                }
                self.call(setter, receiver, &[value])?;
                return Ok(true);
            }
            if !slot.attributes.has(Attributes::WRITABLE) {
                return Ok(false);
            }
            if object == Some(holder) {
                self.define(holder, key, value, slot.attributes);
                return Ok(true);
            }
            break;
        }
        // The walk started at the receiver, so it has no such property itself.
        let Some(object) = object else {
            return Ok(false);
        };
        self.define(object, key, value, Attributes::DEFAULT);
        Ok(true)
    }

    /// Returns `None` for `undefined` and `null`.
    pub(crate) fn primitive_prototype(&self, value: Value) -> Option<Gc<Object>> {
        if value.is_number() {
            Some(self.number_prototype)
        } else if value.as_bool().is_some() {
            Some(self.boolean_prototype)
        } else if value.downcast::<JsString>().is_some() {
            Some(self.string_prototype)
        } else {
            None
        }
    }

    /// <https://tc39.es/ecma262/#sec-toobject>
    pub(crate) fn to_object(&mut self, value: Value) -> Result<Gc<Object>, Throw> {
        if let Some(object) = value.downcast::<Object>() {
            return Ok(object);
        }
        let Some(prototype) = self.primitive_prototype(value) else {
            let message = "cannot convert undefined or null to an object";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let structure = self.root_structure(Some(prototype));
        Ok(self.alloc(Object::new(structure, ObjectKind::Primitive(value))))
    }

    /// Calls any value, throwing if it is not a function.
    pub(crate) fn call(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
    ) -> Result<Value, Throw> {
        let object = callee.downcast::<Object>();
        match object.as_ref().map(|object| &object.kind) {
            Some(ObjectKind::Function(_)) => {
                let function = object.expect("just matched");
                self.execute(function, this, args)
            }
            Some(ObjectKind::Native(native)) => (native.call)(self, this, args),
            _ => Err(self.throw_not_callable(callee)),
        }
    }

    /// <https://tc39.es/ecma262/#sec-ordinaryhasinstance>
    pub(crate) fn instance_of(&mut self, value: Value, class: Value) -> Result<bool, Throw> {
        let Some(class) = class.downcast::<Object>().filter(|c| c.is_callable()) else {
            let message = "right side of `instanceof` is not callable";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let Some(object) = value.downcast::<Object>() else {
            return Ok(false);
        };
        let prototype = self.get(class, self.names.prototype)?;
        let Some(prototype) = prototype.downcast::<Object>() else {
            let message = "the `prototype` of the right side of `instanceof` is not an object";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let mut current = object.prototype();
        while let Some(object) = current {
            if object == prototype {
                return Ok(true);
            }
            current = object.prototype();
        }
        Ok(false)
    }
}

/// Returns the accessor in a slot that is marked as one.
pub(crate) fn accessor(value: Value) -> Gc<Accessor> {
    value.downcast().expect("the slot holds an accessor")
}
