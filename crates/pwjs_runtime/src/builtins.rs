//! `Object`, `Function`, and what the object model needs of the other classes,
//! which come with milestone M4.

use pwjs_gc::Gc;
use std::cell::Cell;

use crate::arrays::{ARRAY_METHODS, array_constructor, array_is_array, array_of};
use crate::bigints::Numeric;
use crate::cells::{Accessor, JsString, Symbol};
use crate::convert::to_boolean;
use crate::error::{ErrorKind, Throw};
use crate::errors::to_string_value;
use crate::iterators::{array_from, object_from_entries, object_group_by};
use crate::jit::Intrinsic;
use crate::object::{
    BoundFunction, NativeCall, NativeFunction, Object, ObjectKind, accessor, is_callable,
};
use crate::operators::{is_nullish, same_value};
use crate::property::{Attributes, Descriptor, PropertyKey, Slot};
use crate::rooted::RootedVec;
use crate::value::Value;
use crate::vm::Vm;
use crate::{number_format, strings};

pub(crate) type Result<T = Value> = std::result::Result<T, Throw>;
/// The most arguments that `apply` passes, which is less than the stack holds.
/// More arguments than this do not fit on the stack anyway.
pub(crate) const MAX_ARGUMENTS: u64 = 1 << 17;

/// <https://tc39.es/ecma262/#sec-array.prototype-%symbol.unscopables%>
const UNSCOPABLES: [&str; 16] = [
    "at",
    "copyWithin",
    "entries",
    "fill",
    "find",
    "findIndex",
    "findLast",
    "findLastIndex",
    "flat",
    "flatMap",
    "includes",
    "keys",
    "toReversed",
    "toSorted",
    "toSpliced",
    "values",
];

pub(crate) type Builtin = fn(&mut Vm, Value, &[Value]) -> Result;

pub(crate) fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).copied().unwrap_or(Value::UNDEFINED)
}

impl Vm {
    pub(crate) fn install_builtins(&mut self) {
        let global = self.realm.global_object;
        // Its variables are elsewhere, so inline caches must not take it for an ordinary
        // object.
        let structure = self.dictionary(global.structure.get(), global.prototype());
        global.set_structure(structure);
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

        let prototype = self.realm.object_prototype;
        let methods: [(&str, u32, Builtin); 6] = [
            ("hasOwnProperty", 1, object_has_own_property),
            ("isPrototypeOf", 1, object_is_prototype_of),
            ("propertyIsEnumerable", 1, object_property_is_enumerable),
            ("toLocaleString", 0, object_to_locale_string),
            ("toString", 0, object_to_string),
            ("valueOf", 0, object_value_of),
        ];
        self.define_methods(prototype, &methods);
        let methods: [(&str, u32, Builtin); 4] = [
            ("__defineGetter__", 2, |vm, this, args| {
                define_accessor(vm, this, args, true)
            }),
            ("__defineSetter__", 2, |vm, this, args| {
                define_accessor(vm, this, args, false)
            }),
            ("__lookupGetter__", 1, |vm, this, args| {
                lookup_accessor(vm, this, args, true)
            }),
            ("__lookupSetter__", 1, |vm, this, args| {
                lookup_accessor(vm, this, args, false)
            }),
        ];
        self.define_methods(prototype, &methods);
        let getter = |name: &str, length, call: Builtin| NativeFunction {
            name: name.to_owned(),
            length,
            is_constructor: false,
            intrinsic: Cell::default(),
            call: Box::new(call),
        };
        let get = self.new_native(getter("get __proto__", 0, get_proto));
        let set = self.new_native(getter("set __proto__", 1, set_proto));
        let accessor = Accessor {
            get: Value::from_cell(get),
            set: Value::from_cell(set),
        };
        let accessor = Value::from_cell(self.alloc(accessor));
        let key = self.key_from_str("__proto__");
        let attributes = Attributes::ACCESSOR | Attributes::CONFIGURABLE;
        self.define(prototype, key, accessor, attributes);
        let class = self.define_class("Object", 1, Box::new(object_constructor), prototype);
        let methods: [(&str, u32, Builtin); 23] = [
            ("assign", 2, object_assign),
            ("create", 2, object_create),
            ("defineProperties", 2, object_define_properties),
            ("defineProperty", 3, object_define_property),
            ("entries", 1, object_entries),
            ("freeze", 1, object_freeze),
            ("fromEntries", 1, object_from_entries),
            (
                "getOwnPropertyDescriptor",
                2,
                object_get_own_property_descriptor,
            ),
            (
                "getOwnPropertyDescriptors",
                1,
                object_get_own_property_descriptors,
            ),
            ("getOwnPropertyNames", 1, object_get_own_property_names),
            ("getOwnPropertySymbols", 1, object_get_own_property_symbols),
            ("getPrototypeOf", 1, object_get_prototype_of),
            ("groupBy", 2, object_group_by),
            ("hasOwn", 2, object_has_own),
            ("is", 2, object_is),
            ("isExtensible", 1, object_is_extensible),
            ("isFrozen", 1, object_is_frozen),
            ("isSealed", 1, object_is_sealed),
            ("keys", 1, object_keys),
            ("preventExtensions", 1, object_prevent_extensions),
            ("seal", 1, object_seal),
            ("setPrototypeOf", 2, object_set_prototype_of),
            ("values", 1, object_values),
        ];
        self.define_methods(class, &methods);

        let prototype = self.realm.function_prototype;
        let methods: [(&str, u32, Builtin); 4] = [
            ("apply", 2, function_apply),
            ("bind", 1, function_bind),
            ("call", 1, function_call),
            ("toString", 0, function_to_string),
        ];
        self.define_methods(prototype, &methods);
        self.define_class(
            "Function",
            1,
            Box::new(crate::evals::function_constructor),
            prototype,
        );
        let key = self.symbols.has_instance;
        let name = "[Symbol.hasInstance]";
        self.define_method(prototype, key, name, 1, has_instance, Attributes::NONE);

        let prototype = self.realm.array_prototype;
        self.define_methods(prototype, &ARRAY_METHODS);
        self.mark_intrinsic(prototype, "push", Intrinsic::ArrayPush);
        let class = self.define_class("Array", 1, Box::new(array_constructor), prototype);
        self.realm.array_class = Some(class);
        let methods: [(&str, u32, Builtin); 4] = [
            ("from", 1, array_from),
            ("fromAsync", 1, |vm, this, args| {
                vm.call_self_hosted("fromAsync", this, args)
            }),
            ("isArray", 1, array_is_array),
            ("of", 0, array_of),
        ];
        self.define_methods(class, &methods);
        let species = self.symbols.species;
        let return_this: Builtin = |_, this, _| Ok(this);
        self.define_getter(class, species, "get [Symbol.species]", return_this);
        // Names that `with` skips, as scripts used them before arrays had them.
        let unscopables = self.new_object(None);
        for name in UNSCOPABLES {
            let key = self.key_from_str(name);
            self.define(unscopables, key, Value::TRUE, Attributes::DEFAULT);
        }
        let value = Value::from_cell(unscopables);
        let key = self.symbols.unscopables;
        self.define(prototype, key, value, Attributes::CONFIGURABLE);

        self.install_errors();

        let thrower = self.new_native(NativeFunction {
            name: String::new(),
            length: 0,
            is_constructor: false,
            intrinsic: Cell::default(),
            call: Box::new(|vm: &mut Vm, _, _| {
                let message = "`caller`, `callee` and `arguments` of functions are not available";
                Err(vm.throw(ErrorKind::TypeError, message))
            }),
        });
        restrict(self, Value::from_cell(thrower), true).expect("nothing here can throw");
        self.realm.throw_type_error = Value::from_cell(thrower);
        self.install_reflection();

        let prototype = self.realm.number_prototype;
        self.define_methods(prototype, &number_format::METHODS);
        self.define_methods(prototype, &[("valueOf", 0, number_value_of)]);
        self.define_class("Number", 1, Box::new(number_constructor), prototype);

        self.install_string_methods();
        self.mark_intrinsic(
            self.realm.string_prototype,
            "charCodeAt",
            Intrinsic::CharCodeAt,
        );
        let prototype = self.realm.string_prototype;
        let methods: [(&str, u32, Builtin); 2] = [
            ("toString", 0, string_value_of),
            ("valueOf", 0, string_value_of),
        ];
        self.define_methods(prototype, &methods);
        let class = self.define_class("String", 1, Box::new(string_constructor), prototype);
        let methods: [(&str, u32, Builtin); 3] = [
            ("fromCharCode", 1, string_from_char_code),
            ("fromCodePoint", 1, strings::from_code_point),
            ("raw", 1, strings::raw),
        ];
        self.define_methods(class, &methods);

        let prototype = self.realm.boolean_prototype;
        let methods: [(&str, u32, Builtin); 2] = [
            ("toString", 0, boolean_to_string),
            ("valueOf", 0, boolean_value_of),
        ];
        self.define_methods(prototype, &methods);
        self.define_class("Boolean", 1, Box::new(boolean_constructor), prototype);

        self.install_symbol();
        self.install_iterators();
        self.install_number_functions();
        self.install_math();
        self.install_uri_functions();
        self.install_bigint();
        self.install_collections();
        self.install_date();
        self.install_iterator_helpers();
        self.install_json();
        self.install_generators();
        self.install_promise();
        self.install_regexp();
        self.install_proxy();
        self.install_buffers();
        self.install_typed_arrays();
        self.install_base64();
        self.install_atomics();
        self.install_weak_refs();
        self.install_resources();
        self.install_shadow_realm();
        self.install_temporal();
        self.install_intl();
    }

    pub(crate) fn new_native(&mut self, function: NativeFunction) -> Gc<Object> {
        let structure = self.root_structure(Some(self.realm.function_prototype));
        let function = self.alloc(Object::new(structure, ObjectKind::Native(function)));
        function.realm.set(self.realm.id);
        function
    }

    /// Defines a method and returns it.
    pub(crate) fn define_method(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        name: &str,
        length: u32,
        call: Builtin,
        attributes: Attributes,
    ) -> Value {
        let function = self.new_native(NativeFunction {
            name: name.to_owned(),
            length,
            is_constructor: false,
            intrinsic: Cell::default(),
            call: Box::new(call),
        });
        let function = Value::from_cell(function);
        self.define(object, key, function, attributes);
        function
    }

    pub(crate) fn define_methods(&mut self, object: Gc<Object>, methods: &[(&str, u32, Builtin)]) {
        for (name, length, call) in methods {
            let key = self.key_from_str(name);
            self.define_method(object, key, name, *length, *call, Attributes::HIDDEN);
        }
    }

    /// Tells the optimizing JIT what a method does that was just defined.
    pub(crate) fn mark_intrinsic(&mut self, object: Gc<Object>, name: &str, intrinsic: Intrinsic) {
        let key = self.key_from_str(name);
        let method = self.own_property(object, key).expect("just defined").value;
        let method = method.downcast::<Object>().expect("that is a function");
        if let ObjectKind::Native(native) = &method.kind {
            native.intrinsic.set(Some(intrinsic));
        }
    }

    /// `name` starts with `get`.
    pub(crate) fn define_getter(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        name: &str,
        call: Builtin,
    ) {
        let get = self.new_native(NativeFunction {
            name: name.to_owned(),
            length: 0,
            is_constructor: false,
            intrinsic: Cell::default(),
            call: Box::new(call),
        });
        let (get, set) = (Value::from_cell(get), Value::UNDEFINED);
        let accessor = Value::from_cell(self.alloc(Accessor { get, set }));
        let attributes = Attributes::ACCESSOR | Attributes::CONFIGURABLE;
        self.define(object, key, accessor, attributes);
    }

    /// Defines a global constructor for an existing prototype.
    pub(crate) fn define_class(
        &mut self,
        name: &str,
        length: u32,
        call: NativeCall,
        prototype: Gc<Object>,
    ) -> Gc<Object> {
        let class = self.new_native(NativeFunction {
            name: name.to_owned(),
            length,
            is_constructor: true,
            intrinsic: Default::default(),
            call,
        });
        self.link_class(class, prototype);
        let key = self.key_from_str(name);
        let value = Value::from_cell(class);
        self.define(self.realm.global_object, key, value, Attributes::HIDDEN);
        class
    }

    /// Makes a constructor and a prototype refer to each other.
    pub(crate) fn link_class(&mut self, class: Gc<Object>, prototype: Gc<Object>) {
        let value = Value::from_cell(prototype);
        self.define(class, self.names.prototype, value, Attributes::NONE);
        let value = Value::from_cell(class);
        self.define(prototype, self.names.constructor, value, Attributes::HIDDEN);
    }

    /// Defines `Symbol.species` for a constructor.
    pub(crate) fn define_species(&mut self, class: Gc<Object>) {
        let key = self.symbols.species;
        self.define_getter(class, key, "get [Symbol.species]", |_, this, _| Ok(this));
    }

    pub(crate) fn define_getters(&mut self, object: Gc<Object>, getters: &[(&str, Builtin)]) {
        for (name, get) in getters {
            let key = self.key_from_str(name);
            self.define_getter(object, key, &format!("get {name}"), *get);
        }
    }

    /// Defines a method that is a closure.
    pub(crate) fn define_native(
        &mut self,
        object: Gc<Object>,
        name: &str,
        length: u32,
        call: NativeCall,
    ) {
        let function = self.new_native(NativeFunction {
            name: name.to_owned(),
            length,
            is_constructor: false,
            intrinsic: Cell::default(),
            call,
        });
        let (key, value) = (self.key_from_str(name), Value::from_cell(function));
        self.define(object, key, value, Attributes::HIDDEN);
    }

    /// Returns `None` for `null`, and throws for anything but an object.
    pub(crate) fn to_prototype(&mut self, value: Value) -> Result<Option<Gc<Object>>> {
        let object = value.downcast::<Object>();
        if object.is_none() && !value.is_null() {
            let message = "a prototype must be an object or null";
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        Ok(object)
    }

    /// Reads a field of a property descriptor object.
    fn field(&mut self, object: Gc<Object>, key: PropertyKey) -> Result<Option<Value>> {
        self.get_if_present(object, key, Value::from_cell(object))
    }

    /// <https://tc39.es/ecma262/#sec-topropertydescriptor>
    pub(crate) fn to_descriptor(&mut self, value: Value) -> Result<Descriptor> {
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
fn object_constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let value = arg(args, 0);
    let default = vm.realm.object_prototype;
    // The class of an object that extends `Object` ignores the argument.
    let is_subclass = vm.native_new_target.is_some() && this.is_empty();
    let prototype = vm.instance_prototype(this, default)?;
    let object = if is_subclass {
        vm.new_object(Some(prototype))
    } else if value.is_undefined() || value.is_null() {
        vm.new_object(Some(vm.realm.object_prototype))
    } else {
        vm.to_object(value)?
    };
    Ok(Value::from_cell(object))
}

/// <https://tc39.es/ecma262/#sec-object.create>
fn object_create(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let prototype = vm.to_prototype(arg(args, 0))?;
    let object = vm.new_object(prototype);
    if !arg(args, 1).is_undefined() {
        define_properties(vm, object, arg(args, 1))?;
    }
    Ok(Value::from_cell(object))
}

/// <https://tc39.es/ecma262/#sec-objectdefineproperties>
fn define_properties(vm: &mut Vm, object: Gc<Object>, properties: Value) -> Result<()> {
    let properties = vm.to_object(properties)?;
    // Reads all descriptors before defining anything.
    let descriptors = RootedVec::new(vm);
    for key in vm.property_keys(properties)? {
        if vm.is_enumerable(properties, key)? {
            let value = vm.get(properties, key)?;
            let descriptor = vm.to_descriptor(value)?;
            descriptors.push((key, descriptor));
        }
    }
    for (key, descriptor) in descriptors {
        define_or_throw(vm, object, key, descriptor)?;
    }
    Ok(())
}

pub(crate) fn define_or_throw(
    vm: &mut Vm,
    object: Gc<Object>,
    key: PropertyKey,
    descriptor: Descriptor,
) -> Result<()> {
    if !vm.define_converted(object, key, descriptor)? {
        let message = format!("cannot define `{}`", key.to_string_lossy());
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    Ok(())
}

/// <https://tc39.es/ecma262/#sec-object.defineproperties>
fn object_define_properties(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let target = arg(args, 0);
    let Some(object) = target.downcast::<Object>() else {
        let message = "Object.defineProperties needs an object";
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    define_properties(vm, object, arg(args, 1))?;
    Ok(target)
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
    define_or_throw(vm, object, key, descriptor)?;
    Ok(target)
}

/// <https://tc39.es/ecma262/#sec-object.getownpropertydescriptor>
fn object_get_own_property_descriptor(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let object = vm.to_object(arg(args, 0))?;
    let key = vm.to_property_key(arg(args, 1))?;
    Ok(match vm.get_own_property(object, key)? {
        Some(slot) => vm.from_descriptor(&slot.to_descriptor()),
        None => Value::UNDEFINED,
    })
}

/// <https://tc39.es/ecma262/#sec-object.getownpropertydescriptors>
fn object_get_own_property_descriptors(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let object = vm.to_object(arg(args, 0))?;
    let result = vm.new_object(Some(vm.realm.object_prototype));
    for key in vm.property_keys(object)? {
        if let Some(slot) = vm.get_own_property(object, key)? {
            let descriptor = vm.from_descriptor(&slot.to_descriptor());
            vm.define(result, key, descriptor, Attributes::DEFAULT);
        }
    }
    Ok(Value::from_cell(result))
}

/// <https://tc39.es/ecma262/#sec-object.assign>
fn object_assign(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let target = Value::from_cell(vm.to_object(arg(args, 0))?);
    for source in args.iter().skip(1).filter(|source| !is_nullish(**source)) {
        let source = vm.to_object(*source)?;
        for key in vm.property_keys(source)? {
            if vm.is_enumerable(source, key)? {
                let value = vm.get(source, key)?;
                vm.set_value(target, key, value, true)?;
            }
        }
    }
    Ok(target)
}

/// <https://tc39.es/ecma262/#sec-getownpropertykeys>
fn own_property_keys(vm: &mut Vm, args: &[Value], symbols: bool) -> Result {
    let object = vm.to_object(arg(args, 0))?;
    let keys = RootedVec::new(vm);
    for key in vm.property_keys(object)? {
        if key.is_symbol() == symbols {
            keys.push(vm.key_to_value(key));
        }
    }
    Ok(Value::from_cell(vm.array_from(&keys)))
}

fn object_get_own_property_names(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    own_property_keys(vm, args, false)
}

fn object_get_own_property_symbols(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    own_property_keys(vm, args, true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Listing {
    Keys,
    Values,
    Entries,
}

/// <https://tc39.es/ecma262/#sec-enumerableownproperties>
fn list_properties(vm: &mut Vm, args: &[Value], listing: Listing) -> Result {
    let object = vm.to_object(arg(args, 0))?;
    let list = RootedVec::new(vm);
    for key in vm.property_keys(object)? {
        // A getter may have removed it.
        if key.is_symbol() || !vm.is_enumerable(object, key)? {
            continue;
        }
        if listing == Listing::Keys {
            list.push(vm.key_to_value(key));
            continue;
        }
        let value = vm.get(object, key)?;
        if listing == Listing::Values {
            list.push(value);
            continue;
        }
        let entry = RootedVec::new(vm);
        entry.push(vm.key_to_value(key));
        entry.push(value);
        list.push(Value::from_cell(vm.array_from(&entry)));
    }
    Ok(Value::from_cell(vm.array_from(&list)))
}

fn object_keys(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    list_properties(vm, args, Listing::Keys)
}

fn object_values(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    list_properties(vm, args, Listing::Values)
}

fn object_entries(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    list_properties(vm, args, Listing::Entries)
}

fn object_has_own(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let object = vm.to_object(arg(args, 0))?;
    let key = vm.to_property_key(arg(args, 1))?;
    Ok(Value::from_bool(
        vm.get_own_property(object, key)?.is_some(),
    ))
}

fn object_is(_: &mut Vm, _: Value, args: &[Value]) -> Result {
    Ok(Value::from_bool(same_value(arg(args, 0), arg(args, 1))))
}

fn object_is_extensible(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    Ok(Value::from_bool(match arg(args, 0).downcast::<Object>() {
        Some(object) => vm.is_extensible(object)?,
        None => false,
    }))
}

fn prevent_extensions(vm: &mut Vm, object: Gc<Object>) -> Result<()> {
    if !vm.prevent_extensions(object)? {
        let message = "the object cannot be made non-extensible";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    Ok(())
}

fn object_prevent_extensions(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    if let Some(object) = arg(args, 0).downcast::<Object>() {
        prevent_extensions(vm, object)?;
    }
    Ok(arg(args, 0))
}

fn object_seal(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    restrict(vm, arg(args, 0), false)
}

fn object_freeze(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    restrict(vm, arg(args, 0), true)
}

/// Makes all properties of an object read-only, which is new and ordinary.
pub(crate) fn freeze(vm: &mut Vm, object: Gc<Object>) {
    restrict(vm, Value::from_cell(object), true).expect("ordinary objects can be frozen");
}

/// <https://tc39.es/ecma262/#sec-setintegritylevel>
fn restrict(vm: &mut Vm, target: Value, freeze: bool) -> Result {
    let Some(object) = target.downcast::<Object>() else {
        return Ok(target);
    };
    prevent_extensions(vm, object)?;
    for key in vm.property_keys(object)? {
        let mut is_accessor = false;
        if freeze {
            let Some(slot) = vm.get_own_property(object, key)? else {
                continue;
            };
            is_accessor = slot.attributes.has(Attributes::ACCESSOR);
        }
        let descriptor = Descriptor {
            configurable: Some(false),
            writable: (freeze && !is_accessor).then_some(false),
            ..Descriptor::default()
        };
        define_or_throw(vm, object, key, descriptor)?;
    }
    Ok(target)
}

fn object_is_sealed(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    is_restricted(vm, arg(args, 0), false)
}

fn object_is_frozen(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    is_restricted(vm, arg(args, 0), true)
}

/// <https://tc39.es/ecma262/#sec-testintegritylevel>
fn is_restricted(vm: &mut Vm, target: Value, frozen: bool) -> Result {
    let Some(object) = target.downcast::<Object>() else {
        return Ok(Value::TRUE);
    };
    if vm.is_extensible(object)? {
        return Ok(Value::FALSE);
    }
    for key in vm.property_keys(object)? {
        if let Some(Slot { attributes, .. }) = vm.get_own_property(object, key)?
            && (attributes.has(Attributes::CONFIGURABLE)
                || (frozen && attributes.has(Attributes::WRITABLE)))
        {
            return Ok(Value::FALSE);
        }
    }
    Ok(Value::TRUE)
}

/// <https://tc39.es/ecma262/#sec-object.getprototypeof>
fn object_get_prototype_of(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let object = vm.to_object(arg(args, 0))?;
    let prototype = vm.get_prototype_of(object)?;
    Ok(prototype.map_or(Value::NULL, Value::from_cell))
}

/// <https://tc39.es/ecma262/#sec-object.setprototypeof>
fn object_set_prototype_of(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let target = arg(args, 0);
    if target.is_undefined() || target.is_null() {
        vm.to_object(target)?;
    }
    let prototype = vm.to_prototype(arg(args, 1))?;
    if let Some(object) = target.downcast::<Object>()
        && !vm.set_prototype_of(object, prototype)?
    {
        let message = "cannot set the prototype";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    Ok(target)
}

/// <https://tc39.es/ecma262/#sec-get-object.prototype.__proto__>
fn get_proto(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = vm.to_object(this)?;
    let prototype = vm.get_prototype_of(object)?;
    Ok(prototype.map_or(Value::NULL, Value::from_cell))
}

fn set_proto(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let prototype = arg(args, 0);
    if is_nullish(this) {
        vm.to_object(this)?;
    }
    if prototype.downcast::<Object>().is_some() || prototype.is_null() {
        object_set_prototype_of(vm, Value::UNDEFINED, &[this, prototype])?;
    }
    Ok(Value::UNDEFINED)
}

/// <https://tc39.es/ecma262/#sec-object.prototype.__defineGetter__>
fn define_accessor(vm: &mut Vm, this: Value, args: &[Value], is_getter: bool) -> Result {
    let object = vm.to_object(this)?;
    let function = arg(args, 1);
    if !is_callable(function) {
        return Err(vm.throw_not_callable(function));
    }
    let key = vm.to_property_key(arg(args, 0))?;
    let mut descriptor = Descriptor {
        enumerable: Some(true),
        configurable: Some(true),
        ..Descriptor::default()
    };
    if is_getter {
        descriptor.get = Some(function);
    } else {
        descriptor.set = Some(function);
    }
    define_or_throw(vm, object, key, descriptor)?;
    Ok(Value::UNDEFINED)
}

/// <https://tc39.es/ecma262/#sec-object.prototype.__lookupGetter__>
fn lookup_accessor(vm: &mut Vm, this: Value, args: &[Value], is_getter: bool) -> Result {
    let mut current = Some(vm.to_object(this)?);
    let key = vm.to_property_key(arg(args, 0))?;
    while let Some(object) = current {
        if let Some(slot) = vm.get_own_property(object, key)? {
            if !slot.attributes.has(Attributes::ACCESSOR) {
                return Ok(Value::UNDEFINED);
            }
            let accessor = accessor(slot.value);
            return Ok(if is_getter {
                accessor.get
            } else {
                accessor.set
            });
        }
        current = vm.get_prototype_of(object)?;
    }
    Ok(Value::UNDEFINED)
}

/// <https://tc39.es/ecma262/#sec-object.prototype.hasownproperty>
fn object_has_own_property(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let key = vm.to_property_key(arg(args, 0))?;
    let object = vm.to_object(this)?;
    Ok(Value::from_bool(
        vm.get_own_property(object, key)?.is_some(),
    ))
}

/// <https://tc39.es/ecma262/#sec-object.prototype.isprototypeof>
fn object_is_prototype_of(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let Some(value) = arg(args, 0).downcast::<Object>() else {
        return Ok(Value::FALSE);
    };
    let object = vm.to_object(this)?;
    vm.inherits_from(value, object).map(Value::from_bool)
}

/// <https://tc39.es/ecma262/#sec-object.prototype.propertyisenumerable>
fn object_property_is_enumerable(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let key = vm.to_property_key(arg(args, 0))?;
    let object = vm.to_object(this)?;
    vm.is_enumerable(object, key).map(Value::from_bool)
}

/// <https://tc39.es/ecma262/#sec-object.prototype.tostring>
pub(crate) fn object_to_string(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let tag = if this.is_undefined() {
        "Undefined"
    } else if this.is_null() {
        "Null"
    } else {
        let object = vm.to_object(this)?;
        let is_array = vm.is_array(object)?;
        let tag = vm.get(object, vm.symbols.to_string_tag)?;
        if let Some(tag) = tag.downcast::<JsString>() {
            let prefix = "[object ".encode_utf16();
            let mut text: Vec<u16> = prefix.collect();
            text.extend_from_slice(tag.units());
            text.push(u16::from(b']'));
            return Ok(vm.new_string(text));
        }
        match object.kind {
            ObjectKind::Function(_)
            | ObjectKind::Native(_)
            | ObjectKind::Closure(_)
            | ObjectKind::Bound(_) => "Function",
            ObjectKind::Proxy(_) if is_array => "Array",
            ObjectKind::Proxy(_) if object.is_callable() => "Function",
            ObjectKind::RegExp(_) => "RegExp",
            ObjectKind::Array(_) => "Array",
            ObjectKind::Error(_) => "Error",
            ObjectKind::Arguments(_) => "Arguments",
            ObjectKind::Primitive(value) if value.is_number() => "Number",
            ObjectKind::Primitive(value) if value.as_bool().is_some() => "Boolean",
            ObjectKind::Primitive(value) if value.downcast::<JsString>().is_some() => "String",
            ObjectKind::Primitive(_)
            | ObjectKind::Ordinary(_)
            | ObjectKind::ArrayIterator(_)
            | ObjectKind::StringIterator(_)
            | ObjectKind::Map(_)
            | ObjectKind::Set(_)
            | ObjectKind::MapIterator(_)
            | ObjectKind::WeakMap(_)
            | ObjectKind::WeakSet(_)
            | ObjectKind::IteratorHelper(_)
            | ObjectKind::WrappedIterator(_)
            | ObjectKind::Proxy(_)
            | ObjectKind::RawJson
            | ObjectKind::Module(_)
            | ObjectKind::Namespace(_)
            | ObjectKind::ModuleSource(_)
            | ObjectKind::ShadowRealm(_)
            | ObjectKind::ArrayBuffer(_)
            | ObjectKind::TypedArray(_)
            | ObjectKind::DataView(_)
            | ObjectKind::WeakRef(_)
            | ObjectKind::FinalizationRegistry(_)
            | ObjectKind::Resources(_)
            | ObjectKind::Temporal(_)
            | ObjectKind::Intl(_)
            | ObjectKind::Host(_)
            | ObjectKind::Promise(_)
            | ObjectKind::RegExpStringIterator(_)
            | ObjectKind::Coroutine(_)
            | ObjectKind::AsyncFromSyncIterator(_)
            | ObjectKind::Global => "Object",
            ObjectKind::Date(_) => "Date",
        }
    };
    Ok(vm.new_string_from(&format!("[object {tag}]")))
}

/// <https://tc39.es/ecma262/#sec-object.prototype.tolocalestring>
fn object_to_locale_string(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let method = vm.get_value(this, vm.names.to_string)?;
    vm.call(method, this, &[])
}

/// <https://tc39.es/ecma262/#sec-object.prototype.valueof>
fn object_value_of(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    vm.to_object(this).map(Value::from_cell)
}

// Function

/// <https://tc39.es/ecma262/#sec-function.prototype-%symbol.hasinstance%>
fn has_instance(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let result = vm.ordinary_has_instance(this, arg(args, 0))?;
    Ok(Value::from_bool(result))
}

/// <https://tc39.es/ecma262/#sec-function.prototype.call>
fn function_call(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let (this_arg, rest) = args.split_first().unwrap_or((&Value::UNDEFINED, &[]));
    vm.call(this, *this_arg, rest)
}

/// <https://tc39.es/ecma262/#sec-function.prototype.apply>
fn function_apply(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let list = arg(args, 1);
    if !is_callable(this) || is_nullish(list) {
        return vm.call(this, arg(args, 0), &[]);
    }
    let values = vm.list_from(list)?;
    vm.call(this, arg(args, 0), &values.values())
}

impl Vm {
    /// Returns the name and the length for a function that calls another one with
    /// `arguments` more arguments.
    /// <https://tc39.es/proposal-shadowrealm/#sec-copynameandlength>
    pub(crate) fn name_and_length(
        &mut self,
        target: Gc<Object>,
        arguments: usize,
    ) -> Result<(Value, Value)> {
        let mut length = 0.0;
        if self.get_own_property(target, self.names.length)?.is_some() {
            let value = self.get(target, self.names.length)?;
            if let Some(n) = value.as_f64().filter(|n| !n.is_nan()) {
                // Infinity stays as it is.
                length = (n.trunc() - arguments as f64).max(0.0);
            }
        }
        let mut name = self.get(target, self.names.name)?;
        if name.downcast::<JsString>().is_none() {
            name = self.new_string([]);
        }
        Ok((name, Value::from_f64(length)))
    }
}

/// <https://tc39.es/ecma262/#sec-function.prototype.bind>
fn function_bind(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let Some(target) = this.downcast::<Object>().filter(|o| o.is_callable()) else {
        return Err(vm.throw_not_callable(this));
    };
    let bound = args.get(1..).unwrap_or(&[]);

    let prototype = vm.get_prototype_of(target)?;
    let (value, length) = vm.name_and_length(target, bound.len())?;
    let mut name: Vec<u16> = "bound ".encode_utf16().collect();
    vm.append_string(value, &mut name)?;
    let bound = ObjectKind::Bound(BoundFunction {
        target,
        this: arg(args, 0),
        args: bound.into(),
        name: vm.new_string(name),
        length,
    });
    let structure = vm.root_structure(prototype);
    Ok(Value::from_cell(vm.alloc(Object::new(structure, bound))))
}

/// <https://tc39.es/ecma262/#sec-function.prototype.tostring>
fn function_to_string(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = this.downcast::<Object>();
    let text = match object.as_ref().map(|object| &object.kind) {
        Some(ObjectKind::Function(function)) => {
            return Ok(vm.new_string(function.code.source_text()));
        }
        Some(ObjectKind::Native(native)) => {
            // Names such as `get $&` would not be valid syntax there.
            let name = &native.name;
            let word = name.trim_start_matches("get ").trim_start_matches("set ");
            let is_word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
            let is_valid = word.starts_with('[') || word.chars().all(is_word);
            let name = if is_valid { name } else { "" };
            format!("function {name}() {{ [native code] }}")
        }
        Some(ObjectKind::Bound(_) | ObjectKind::Closure(_)) => {
            "function () { [native code] }".to_owned()
        }
        Some(ObjectKind::Proxy(proxy)) if proxy.is_callable => {
            "function () { [native code] }".to_owned()
        }
        _ => {
            let message = "Function.prototype.toString needs a function";
            return Err(vm.throw(ErrorKind::TypeError, message));
        }
    };
    Ok(vm.new_string_from(&text))
}

// Number, String and Boolean

/// Returns the result of converting to a primitive: that itself, or an object for
/// a call by `new`. `new_target` is from [`Vm::take_new_target`].
fn primitive_result(
    vm: &mut Vm,
    this: Value,
    new_target: Option<Gc<Object>>,
    value: Value,
) -> Result {
    if !this.is_empty() {
        return Ok(value);
    }
    let object = vm.to_object(value)?;
    if let Some(new_target) = new_target {
        // Comes after converting the argument, unlike in most constructors.
        let default = object.prototype().expect("a primitive has a prototype");
        let prototype = vm.prototype_for(Some(new_target), default)?;
        vm.set_prototype(object, Some(prototype));
    }
    Ok(Value::from_cell(object))
}

fn number_constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let new_target = vm.take_new_target(this);
    let number = match args.first() {
        Some(value) => match vm.to_numeric(*value)? {
            Numeric::Number(number) => number,
            Numeric::BigInt(bigint) => crate::bigints::to_f64(&bigint.0),
        },
        None => 0.0,
    };
    primitive_result(vm, this, new_target, Value::from_f64(number))
}

fn string_constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let new_target = vm.take_new_target(this);
    let mut units = Vec::new();
    if let Some(symbol) = arg(args, 0).downcast::<Symbol>()
        && !this.is_empty()
    {
        units = symbol.descriptive_string();
    } else if let Some(value) = args.first() {
        vm.append_string(*value, &mut units)?;
    }
    let string = vm.new_string(units);
    primitive_result(vm, this, new_target, string)
}

/// <https://tc39.es/ecma262/#sec-string.fromcharcode>
fn string_from_char_code(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let units = args.iter().map(|value| Ok(vm.to_int32(*value)? as u16));
    let units = units.collect::<Result<Vec<_>>>()?;
    Ok(vm.new_string(units))
}

fn boolean_constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let new_target = vm.take_new_target(this);
    let value = Value::from_bool(to_boolean(arg(args, 0)));
    primitive_result(vm, this, new_target, value)
}

/// Returns the primitive value of `this`, which may be in its object form. Throws
/// if it does not have the type that `is_type` checks for.
fn primitive_value_of(
    vm: &mut Vm,
    this: Value,
    is_type: fn(Value) -> bool,
    type_name: &str,
) -> Result {
    let value = match this
        .downcast::<Object>()
        .as_ref()
        .map(|object| &object.kind)
    {
        Some(ObjectKind::Primitive(value)) => *value,
        _ => this,
    };
    if is_type(value) {
        return Ok(value);
    }
    let message = format!("this method needs a {type_name}");
    Err(vm.throw(ErrorKind::TypeError, message))
}

pub(crate) fn number_value_of(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    primitive_value_of(vm, this, Value::is_number, "number")
}

fn string_value_of(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let is_string = |value: Value| value.downcast::<JsString>().is_some();
    primitive_value_of(vm, this, is_string, "string")
}

fn boolean_value_of(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let is_boolean = |value: Value| value.as_bool().is_some();
    primitive_value_of(vm, this, is_boolean, "boolean")
}

fn boolean_to_string(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let value = boolean_value_of(vm, this, args)?;
    to_string_value(vm, value)
}
