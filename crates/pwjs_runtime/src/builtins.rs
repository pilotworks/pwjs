//! The builtins that the object model needs. The rest of `Object` and
//! `Function` comes with arrays, the other classes in milestone M4.

use pwjs_gc::Gc;

use crate::cells::JsString;
use crate::convert::to_boolean;
use crate::error::{ErrorKind, Throw};
use crate::object::{NativeFunction, Object, ObjectKind, accessor, is_callable};
use crate::property::{Attributes, Descriptor, PropertyKey, Slot};
use crate::value::Value;
use crate::vm::Vm;

type Result<T = Value> = std::result::Result<T, Throw>;
type Builtin = fn(&mut Vm, Value, &[Value]) -> Result;

fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).copied().unwrap_or(Value::UNDEFINED)
}

impl Vm {
    pub(crate) fn install_builtins(&mut self) {
        let global = self.global_object;
        for (name, value) in [
            ("undefined", Value::UNDEFINED),
            ("NaN", Value::from_f64(f64::NAN)),
            ("Infinity", Value::from_f64(f64::INFINITY)),
        ] {
            let key = self.key_from_str(name);
            self.define(global, key, value, Attributes::NONE);
        }
        let key = self.key_from_str("globalThis");
        self.define(global, key, Value::from_cell(global), Attributes::HIDDEN);

        let prototype = self.object_prototype;
        let methods: [(&str, u32, Builtin); 5] = [
            ("hasOwnProperty", 1, object_has_own_property),
            ("isPrototypeOf", 1, object_is_prototype_of),
            ("propertyIsEnumerable", 1, object_property_is_enumerable),
            ("toString", 0, object_to_string),
            ("valueOf", 0, object_value_of),
        ];
        self.define_methods(prototype, &methods);
        let class = self.define_class("Object", 1, object_constructor, prototype);
        let methods: [(&str, u32, Builtin); 5] = [
            ("create", 2, object_create),
            ("defineProperty", 3, object_define_property),
            (
                "getOwnPropertyDescriptor",
                2,
                object_get_own_property_descriptor,
            ),
            ("getPrototypeOf", 1, object_get_prototype_of),
            ("setPrototypeOf", 2, object_set_prototype_of),
        ];
        self.define_methods(class, &methods);

        let prototype = self.function_prototype;
        let methods: [(&str, u32, Builtin); 2] = [
            ("call", 1, function_call),
            ("toString", 0, function_to_string),
        ];
        self.define_methods(prototype, &methods);
        self.define_class("Function", 1, function_constructor, prototype);

        for prototype in [
            self.number_prototype,
            self.string_prototype,
            self.boolean_prototype,
        ] {
            let methods: [(&str, u32, Builtin); 2] = [
                ("toString", 0, primitive_to_string),
                ("valueOf", 0, primitive_value_of),
            ];
            self.define_methods(prototype, &methods);
        }
    }

    pub(crate) fn new_native(&mut self, function: NativeFunction) -> Gc<Object> {
        let structure = self.root_structure(Some(self.function_prototype));
        self.alloc(Object::new(structure, ObjectKind::Native(function)))
    }

    fn define_methods(&mut self, object: Gc<Object>, methods: &[(&str, u32, Builtin)]) {
        for (name, length, call) in methods {
            let function = self.new_native(NativeFunction {
                name: (*name).to_owned(),
                length: *length,
                is_constructor: false,
                call: Box::new(*call),
            });
            let key = self.key_from_str(name);
            self.define(object, key, Value::from_cell(function), Attributes::HIDDEN);
        }
    }

    /// Defines a global constructor for an existing prototype.
    fn define_class(
        &mut self,
        name: &str,
        length: u32,
        call: Builtin,
        prototype: Gc<Object>,
    ) -> Gc<Object> {
        let class = self.new_native(NativeFunction {
            name: name.to_owned(),
            length,
            is_constructor: true,
            call: Box::new(call),
        });
        let value = Value::from_cell(prototype);
        self.define(class, self.names.prototype, value, Attributes::NONE);
        let value = Value::from_cell(class);
        self.define(prototype, self.names.constructor, value, Attributes::HIDDEN);
        let key = self.key_from_str(name);
        self.define(self.global_object, key, value, Attributes::HIDDEN);
        class
    }

    /// Returns `None` for `null`, and throws for anything but an object.
    fn to_prototype(&mut self, value: Value) -> Result<Option<Gc<Object>>> {
        let object = value.downcast::<Object>();
        if object.is_none() && !value.is_null() {
            let message = "a prototype must be an object or null";
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        Ok(object)
    }

    /// Reads a field of a property descriptor object.
    fn field(&mut self, object: Gc<Object>, key: PropertyKey) -> Result<Option<Value>> {
        match self.find_property(object, key) {
            Some(slot) => self.slot_value(slot, Value::from_cell(object)).map(Some),
            None => Ok(None),
        }
    }

    /// <https://tc39.es/ecma262/#sec-topropertydescriptor>
    fn to_descriptor(&mut self, value: Value) -> Result<Descriptor> {
        let Some(object) = value.downcast::<Object>() else {
            let message = "a property descriptor must be an object";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        // Getters can observe the order.
        let enumerable = self.field(object, self.names.enumerable)?;
        let configurable = self.field(object, self.names.configurable)?;
        let value = self.field(object, self.names.value)?;
        let writable = self.field(object, self.names.writable)?;
        let mut accessors = [None; 2];
        for (accessor, key) in accessors.iter_mut().zip([self.names.get, self.names.set]) {
            *accessor = self.field(object, key)?;
            if accessor.is_some_and(|f| !is_callable(f) && !f.is_undefined()) {
                let message = "a getter or setter must be a function";
                return Err(self.throw(ErrorKind::TypeError, message));
            }
        }
        let [get, set] = accessors;
        let descriptor = Descriptor {
            value,
            get,
            set,
            writable: writable.map(to_boolean),
            enumerable: enumerable.map(to_boolean),
            configurable: configurable.map(to_boolean),
        };
        if descriptor.is_accessor() && descriptor.is_data() {
            let message = "a property cannot have both a value and accessors";
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        Ok(descriptor)
    }
}

// Object

/// <https://tc39.es/ecma262/#sec-object-value>
fn object_constructor(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let value = arg(args, 0);
    let object = if value.is_undefined() || value.is_null() {
        vm.new_object(Some(vm.object_prototype))
    } else {
        vm.to_object(value)?
    };
    Ok(Value::from_cell(object))
}

/// <https://tc39.es/ecma262/#sec-object.create>
fn object_create(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let prototype = vm.to_prototype(arg(args, 0))?;
    if !arg(args, 1).is_undefined() {
        // Needs a way to list the properties of an object.
        let message = "the second argument of Object.create";
        return Err(vm.throw(ErrorKind::Unsupported, message));
    }
    Ok(Value::from_cell(vm.new_object(prototype)))
}

/// <https://tc39.es/ecma262/#sec-object.defineproperty>
fn object_define_property(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let target = arg(args, 0);
    let Some(object) = target.downcast::<Object>() else {
        let message = "Object.defineProperty needs an object";
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    let key = vm.to_property_key(arg(args, 1))?;
    let descriptor = vm.to_descriptor(arg(args, 2))?;
    if !vm.define_own_property(object, key, descriptor) {
        let message = format!("cannot redefine `{}`", key.to_string_lossy());
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    Ok(target)
}

/// <https://tc39.es/ecma262/#sec-object.getownpropertydescriptor>
fn object_get_own_property_descriptor(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let object = vm.to_object(arg(args, 0))?;
    let key = vm.to_property_key(arg(args, 1))?;
    let Some(Slot { value, attributes }) = vm.own_property(object, key) else {
        return Ok(Value::UNDEFINED);
    };
    let flag = |flag| Value::from_bool(attributes.has(flag));
    let names = &vm.names;
    let first = if attributes.has(Attributes::ACCESSOR) {
        let accessor = accessor(value);
        [(names.get, accessor.get), (names.set, accessor.set)]
    } else {
        let writable = flag(Attributes::WRITABLE);
        [(names.value, value), (names.writable, writable)]
    };
    let rest = [
        (names.enumerable, flag(Attributes::ENUMERABLE)),
        (names.configurable, flag(Attributes::CONFIGURABLE)),
    ];
    let result = vm.new_object(Some(vm.object_prototype));
    for (key, value) in first.into_iter().chain(rest) {
        vm.define(result, key, value, Attributes::DEFAULT);
    }
    Ok(Value::from_cell(result))
}

/// <https://tc39.es/ecma262/#sec-object.getprototypeof>
fn object_get_prototype_of(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let object = vm.to_object(arg(args, 0))?;
    Ok(object.prototype().map_or(Value::NULL, Value::from_cell))
}

/// <https://tc39.es/ecma262/#sec-object.setprototypeof>
fn object_set_prototype_of(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let target = arg(args, 0);
    if target.is_undefined() || target.is_null() {
        vm.to_object(target)?;
    }
    let prototype = vm.to_prototype(arg(args, 1))?;
    if let Some(object) = target.downcast::<Object>()
        && !vm.set_prototype(object, prototype)
    {
        let message = "cannot set the prototype";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    Ok(target)
}

/// <https://tc39.es/ecma262/#sec-object.prototype.hasownproperty>
fn object_has_own_property(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let key = vm.to_property_key(arg(args, 0))?;
    let object = vm.to_object(this)?;
    Ok(Value::from_bool(vm.own_property(object, key).is_some()))
}

/// <https://tc39.es/ecma262/#sec-object.prototype.isprototypeof>
fn object_is_prototype_of(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let Some(value) = arg(args, 0).downcast::<Object>() else {
        return Ok(Value::FALSE);
    };
    let object = vm.to_object(this)?;
    let mut current = value.prototype();
    while let Some(prototype) = current {
        if prototype == object {
            return Ok(Value::TRUE);
        }
        current = prototype.prototype();
    }
    Ok(Value::FALSE)
}

/// <https://tc39.es/ecma262/#sec-object.prototype.propertyisenumerable>
fn object_property_is_enumerable(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let key = vm.to_property_key(arg(args, 0))?;
    let object = vm.to_object(this)?;
    let slot = vm.own_property(object, key);
    let is_enumerable = slot.is_some_and(|slot| slot.attributes.has(Attributes::ENUMERABLE));
    Ok(Value::from_bool(is_enumerable))
}

/// <https://tc39.es/ecma262/#sec-object.prototype.tostring>, without symbols.
fn object_to_string(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let tag = if this.is_undefined() {
        "Undefined"
    } else if this.is_null() {
        "Null"
    } else {
        match vm.to_object(this)?.kind {
            ObjectKind::Function(_) | ObjectKind::Native(_) => "Function",
            ObjectKind::Primitive(value) if value.is_number() => "Number",
            ObjectKind::Primitive(value) if value.as_bool().is_some() => "Boolean",
            ObjectKind::Primitive(_) => "String",
            ObjectKind::Ordinary | ObjectKind::Global => "Object",
        }
    };
    Ok(vm.new_string_from(&format!("[object {tag}]")))
}

/// <https://tc39.es/ecma262/#sec-object.prototype.valueof>
fn object_value_of(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    vm.to_object(this).map(Value::from_cell)
}

// Function

fn function_constructor(vm: &mut Vm, _: Value, _: &[Value]) -> Result {
    Err(vm.throw(ErrorKind::Unsupported, "creating functions from strings"))
}

/// <https://tc39.es/ecma262/#sec-function.prototype.call>
fn function_call(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (this_arg, rest) = args.split_first().unwrap_or((&Value::UNDEFINED, &[]));
    vm.call(this, *this_arg, rest)
}

/// <https://tc39.es/ecma262/#sec-function.prototype.tostring>
fn function_to_string(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = this.downcast::<Object>();
    let text = match object.as_ref().map(|object| &object.kind) {
        Some(ObjectKind::Function(function)) => function.code.source_text().to_owned(),
        Some(ObjectKind::Native(native)) => {
            format!("function {}() {{ [native code] }}", native.name)
        }
        _ => {
            let message = "Function.prototype.toString needs a function";
            return Err(vm.throw(ErrorKind::TypeError, message));
        }
    };
    Ok(vm.new_string_from(&text))
}

// Number, String and Boolean

/// Returns the primitive value of a primitive or its object form.
fn primitive_value_of(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    match this.downcast::<Object>() {
        None if vm.primitive_prototype(this).is_some() => return Ok(this),
        Some(object) => {
            if let ObjectKind::Primitive(value) = object.kind {
                return Ok(value);
            }
        }
        None => {}
    }
    let message = "this method needs a number, string or boolean";
    Err(vm.throw(ErrorKind::TypeError, message))
}

fn primitive_to_string(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let value = primitive_value_of(vm, this, args)?;
    if value.is_number() && !arg(args, 0).is_undefined() {
        let message = "Number.prototype.toString with a radix";
        return Err(vm.throw(ErrorKind::Unsupported, message));
    }
    if value.downcast::<JsString>().is_some() {
        return Ok(value);
    }
    let mut units = Vec::new();
    vm.append_string(value, &mut units)?;
    Ok(vm.new_string(units))
}
