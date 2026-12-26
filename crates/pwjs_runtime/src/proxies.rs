//! `Proxy` and `Reflect`: <https://tc39.es/ecma262/#sec-proxy-objects> and
//! <https://tc39.es/ecma262/#sec-reflect-object>

use std::cell::Cell;
use std::collections::HashSet;

use pwjs_gc::{Gc, Trace, Tracer};

use crate::builtins::{Builtin, MAX_ARGUMENTS, Result, arg};
use crate::cells::{Accessor, JsString, Symbol};
use crate::convert::to_boolean;
use crate::error::{ErrorKind, Throw};
use crate::object::{
    NativeClosure, NativeFunction, Object, ObjectKind, accessor, is_callable, is_compatible,
};
use crate::operators::same_value;
use crate::property::{Attributes, Descriptor, PropertyKey, Slot};
use crate::rooted::RootedVec;
use crate::value::Value;
use crate::vm::Vm;

pub(crate) struct ProxyData {
    /// The target and the handler. `None` once the proxy is revoked.
    parts: Cell<Option<(Gc<Object>, Gc<Object>)>>,
    pub is_callable: bool,
    pub is_constructor: bool,
}

// SAFETY: reports both objects.
unsafe impl Trace for ProxyData {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        if let Some((target, handler)) = self.parts.get() {
            target.trace(tracer);
            handler.trace(tracer);
        }
    }
}

/// The target of a proxy, and its trap with the handler if it has one.
type Trap = (Gc<Object>, Option<(Value, Value)>);

fn object_or_null(object: Option<Gc<Object>>) -> Value {
    object.map_or(Value::NULL, Value::from_cell)
}

/// The internal methods of proxies. Each checks what the trap returns against the target,
/// so that a proxy cannot break the guarantees for frozen objects and the like.
impl Vm {
    pub(crate) fn proxy_parts(&mut self, proxy: &ProxyData) -> Result<(Gc<Object>, Gc<Object>)> {
        proxy.parts.get().ok_or_else(|| {
            let message = "the proxy was revoked";
            self.throw(ErrorKind::TypeError, message)
        })
    }

    pub(crate) fn proxy_target(&mut self, proxy: &ProxyData) -> Result<Gc<Object>> {
        Ok(self.proxy_parts(proxy)?.0)
    }

    fn proxy_trap(&mut self, proxy: &ProxyData, name: &str) -> Result<Trap> {
        let (target, handler) = self.proxy_parts(proxy)?;
        let handler = Value::from_cell(handler);
        let key = self.key_from_str(name);
        let trap = self.get_method(handler, key)?;
        Ok((target, trap.map(|trap| (trap, handler))))
    }

    #[cold]
    fn throw_broken_trap(&mut self, name: &str, key: Option<PropertyKey>) -> Throw {
        let key = key.map(|key| format!(" for `{}`", key.to_string_lossy()));
        let key = key.unwrap_or_default();
        let message = format!("the `{name}` trap returned a result{key} that the target rules out");
        self.throw(ErrorKind::TypeError, message)
    }

    /// <https://tc39.es/ecma262/#sec-proxy-object-internal-methods-and-internal-slots-getprototypeof>
    pub(crate) fn proxy_get_prototype_of(
        &mut self,
        proxy: &ProxyData,
    ) -> Result<Option<Gc<Object>>> {
        self.nested(|vm| {
            const NAME: &str = "getPrototypeOf";
            let (target, trap) = vm.proxy_trap(proxy, NAME)?;
            let Some((trap, handler)) = trap else {
                return vm.get_prototype_of(target);
            };
            let result = vm.call(trap, handler, &[Value::from_cell(target)])?;
            let prototype = result.downcast::<Object>();
            if prototype.is_none() && !result.is_null() {
                let message = "the `getPrototypeOf` trap must return an object or null";
                return Err(vm.throw(ErrorKind::TypeError, message));
            }
            if !vm.is_extensible(target)? && vm.get_prototype_of(target)? != prototype {
                return Err(vm.throw_broken_trap(NAME, None));
            }
            Ok(prototype)
        })
    }

    /// <https://tc39.es/ecma262/#sec-proxy-object-internal-methods-and-internal-slots-setprototypeof-v>
    pub(crate) fn proxy_set_prototype_of(
        &mut self,
        proxy: &ProxyData,
        prototype: Option<Gc<Object>>,
    ) -> Result<bool> {
        self.nested(|vm| {
            const NAME: &str = "setPrototypeOf";
            let (target, trap) = vm.proxy_trap(proxy, NAME)?;
            let Some((trap, handler)) = trap else {
                return vm.set_prototype_of(target, prototype);
            };
            let args = [Value::from_cell(target), object_or_null(prototype)];
            if !to_boolean(vm.call(trap, handler, &args)?) {
                return Ok(false);
            }
            if !vm.is_extensible(target)? && vm.get_prototype_of(target)? != prototype {
                return Err(vm.throw_broken_trap(NAME, None));
            }
            Ok(true)
        })
    }

    /// <https://tc39.es/ecma262/#sec-proxy-object-internal-methods-and-internal-slots-isextensible>
    pub(crate) fn proxy_is_extensible(&mut self, proxy: &ProxyData) -> Result<bool> {
        self.nested(|vm| {
            const NAME: &str = "isExtensible";
            let (target, trap) = vm.proxy_trap(proxy, NAME)?;
            let Some((trap, handler)) = trap else {
                return vm.is_extensible(target);
            };
            let result = to_boolean(vm.call(trap, handler, &[Value::from_cell(target)])?);
            if result != vm.is_extensible(target)? {
                return Err(vm.throw_broken_trap(NAME, None));
            }
            Ok(result)
        })
    }

    /// <https://tc39.es/ecma262/#sec-proxy-object-internal-methods-and-internal-slots-preventextensions>
    pub(crate) fn proxy_prevent_extensions(&mut self, proxy: &ProxyData) -> Result<bool> {
        self.nested(|vm| {
            const NAME: &str = "preventExtensions";
            let (target, trap) = vm.proxy_trap(proxy, NAME)?;
            let Some((trap, handler)) = trap else {
                return vm.prevent_extensions(target);
            };
            let result = to_boolean(vm.call(trap, handler, &[Value::from_cell(target)])?);
            if result && vm.is_extensible(target)? {
                return Err(vm.throw_broken_trap(NAME, None));
            }
            Ok(result)
        })
    }

    /// <https://tc39.es/ecma262/#sec-proxy-object-internal-methods-and-internal-slots-getownproperty-p>
    pub(crate) fn proxy_get_own_property(
        &mut self,
        proxy: &ProxyData,
        key: PropertyKey,
    ) -> Result<Option<Slot>> {
        self.nested(|vm| {
            const NAME: &str = "getOwnPropertyDescriptor";
            let (target, trap) = vm.proxy_trap(proxy, NAME)?;
            let Some((trap, handler)) = trap else {
                return vm.get_own_property(target, key);
            };
            let args = [Value::from_cell(target), vm.key_to_value(key)];
            let result = vm.call(trap, handler, &args)?;
            let has = |old: Option<Slot>, flag| old.is_some_and(|old| old.attributes.has(flag));
            if result.is_undefined() {
                let old = vm.get_own_property(target, key)?;
                if old.is_some()
                    && (!has(old, Attributes::CONFIGURABLE) || !vm.is_extensible(target)?)
                {
                    return Err(vm.throw_broken_trap(NAME, Some(key)));
                }
                return Ok(None);
            }
            if result.downcast::<Object>().is_none() {
                let message = "the `getOwnPropertyDescriptor` trap must return an object \
                               or undefined";
                return Err(vm.throw(ErrorKind::TypeError, message));
            }
            let old = vm.get_own_property(target, key)?;
            let is_extensible = vm.is_extensible(target)?;
            let descriptor = vm.to_descriptor(result)?;
            let slot = vm.complete_descriptor(&descriptor);
            // As a full descriptor, so that missing fields count as `false`.
            let full = slot.to_descriptor();
            let is_fixed = !slot.attributes.has(Attributes::CONFIGURABLE);
            let is_broken = !is_compatible(is_extensible, &full, old)
                || (is_fixed
                    && (old.is_none()
                        || has(old, Attributes::CONFIGURABLE)
                        || (full.writable == Some(false) && has(old, Attributes::WRITABLE))));
            if is_broken {
                return Err(vm.throw_broken_trap(NAME, Some(key)));
            }
            Ok(Some(slot))
        })
    }

    /// <https://tc39.es/ecma262/#sec-completepropertydescriptor>
    fn complete_descriptor(&mut self, descriptor: &Descriptor) -> Slot {
        let flag = |value: Option<bool>, flag| Attributes::when(value == Some(true), flag);
        let attributes = flag(descriptor.enumerable, Attributes::ENUMERABLE)
            | flag(descriptor.configurable, Attributes::CONFIGURABLE);
        if descriptor.is_accessor() {
            let accessor = Accessor {
                get: descriptor.get.unwrap_or(Value::UNDEFINED),
                set: descriptor.set.unwrap_or(Value::UNDEFINED),
            };
            return Slot {
                value: Value::from_cell(self.alloc(accessor)),
                attributes: attributes | Attributes::ACCESSOR,
            };
        }
        Slot {
            value: descriptor.value.unwrap_or(Value::UNDEFINED),
            attributes: attributes | flag(descriptor.writable, Attributes::WRITABLE),
        }
    }

    /// <https://tc39.es/ecma262/#sec-proxy-object-internal-methods-and-internal-slots-defineownproperty-p-desc>
    pub(crate) fn proxy_define_property(
        &mut self,
        proxy: &ProxyData,
        key: PropertyKey,
        descriptor: Descriptor,
    ) -> Result<bool> {
        self.nested(|vm| {
            const NAME: &str = "defineProperty";
            let (target, trap) = vm.proxy_trap(proxy, NAME)?;
            let Some((trap, handler)) = trap else {
                return vm.define_converted(target, key, descriptor);
            };
            let object = vm.from_descriptor(&descriptor);
            let args = [Value::from_cell(target), vm.key_to_value(key), object];
            if !to_boolean(vm.call(trap, handler, &args)?) {
                return Ok(false);
            }
            let old = vm.get_own_property(target, key)?;
            let is_extensible = vm.is_extensible(target)?;
            let has = |flag| old.is_some_and(|old| old.attributes.has(flag));
            let makes_fixed = descriptor.configurable == Some(false);
            let is_broken = !is_compatible(is_extensible, &descriptor, old)
                || (makes_fixed && (old.is_none() || has(Attributes::CONFIGURABLE)))
                || (old.is_some()
                    && !has(Attributes::CONFIGURABLE)
                    && has(Attributes::WRITABLE)
                    && descriptor.writable == Some(false));
            if is_broken {
                return Err(vm.throw_broken_trap(NAME, Some(key)));
            }
            Ok(true)
        })
    }

    /// <https://tc39.es/ecma262/#sec-proxy-object-internal-methods-and-internal-slots-hasproperty-p>
    pub(crate) fn proxy_has(&mut self, proxy: &ProxyData, key: PropertyKey) -> Result<bool> {
        self.nested(|vm| {
            const NAME: &str = "has";
            let (target, trap) = vm.proxy_trap(proxy, NAME)?;
            let Some((trap, handler)) = trap else {
                return vm.has_property(target, key);
            };
            let args = [Value::from_cell(target), vm.key_to_value(key)];
            let result = to_boolean(vm.call(trap, handler, &args)?);
            if !result && vm.hides_too_much(target, key)? {
                return Err(vm.throw_broken_trap(NAME, Some(key)));
            }
            Ok(result)
        })
    }

    /// Whether a proxy must not claim that its target lacks the property.
    fn hides_too_much(&mut self, target: Gc<Object>, key: PropertyKey) -> Result<bool> {
        let Some(old) = self.get_own_property(target, key)? else {
            return Ok(false);
        };
        Ok(!old.attributes.has(Attributes::CONFIGURABLE) || !self.is_extensible(target)?)
    }

    /// <https://tc39.es/ecma262/#sec-proxy-object-internal-methods-and-internal-slots-get-p-receiver>
    pub(crate) fn proxy_get(
        &mut self,
        proxy: &ProxyData,
        key: PropertyKey,
        receiver: Value,
    ) -> Result {
        self.nested(|vm| {
            const NAME: &str = "get";
            let (target, trap) = vm.proxy_trap(proxy, NAME)?;
            let Some((trap, handler)) = trap else {
                return vm.get_with_receiver(target, key, receiver);
            };
            let args = [Value::from_cell(target), vm.key_to_value(key), receiver];
            let result = vm.call(trap, handler, &args)?;
            if let Some(old) = vm.get_own_property(target, key)?
                && !old.attributes.has(Attributes::CONFIGURABLE)
            {
                let is_broken = if old.attributes.has(Attributes::ACCESSOR) {
                    accessor(old.value).get.is_undefined() && !result.is_undefined()
                } else {
                    !old.attributes.has(Attributes::WRITABLE) && !same_value(result, old.value)
                };
                if is_broken {
                    return Err(vm.throw_broken_trap(NAME, Some(key)));
                }
            }
            Ok(result)
        })
    }

    /// <https://tc39.es/ecma262/#sec-proxy-object-internal-methods-and-internal-slots-set-p-v-receiver>
    pub(crate) fn proxy_set(
        &mut self,
        proxy: &ProxyData,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> Result<bool> {
        self.nested(|vm| {
            const NAME: &str = "set";
            let (target, trap) = vm.proxy_trap(proxy, NAME)?;
            let Some((trap, handler)) = trap else {
                return vm.set(target, key, value, receiver);
            };
            let key_value = vm.key_to_value(key);
            let args = [Value::from_cell(target), key_value, value, receiver];
            if !to_boolean(vm.call(trap, handler, &args)?) {
                return Ok(false);
            }
            if let Some(old) = vm.get_own_property(target, key)?
                && !old.attributes.has(Attributes::CONFIGURABLE)
            {
                let is_broken = if old.attributes.has(Attributes::ACCESSOR) {
                    accessor(old.value).set.is_undefined()
                } else {
                    !old.attributes.has(Attributes::WRITABLE) && !same_value(value, old.value)
                };
                if is_broken {
                    return Err(vm.throw_broken_trap(NAME, Some(key)));
                }
            }
            Ok(true)
        })
    }

    /// <https://tc39.es/ecma262/#sec-proxy-object-internal-methods-and-internal-slots-delete-p>
    pub(crate) fn proxy_delete(&mut self, proxy: &ProxyData, key: PropertyKey) -> Result<bool> {
        self.nested(|vm| {
            const NAME: &str = "deleteProperty";
            let (target, trap) = vm.proxy_trap(proxy, NAME)?;
            let Some((trap, handler)) = trap else {
                return vm.delete_property(target, key);
            };
            let args = [Value::from_cell(target), vm.key_to_value(key)];
            let result = to_boolean(vm.call(trap, handler, &args)?);
            if result && vm.hides_too_much(target, key)? {
                return Err(vm.throw_broken_trap(NAME, Some(key)));
            }
            Ok(result)
        })
    }

    /// <https://tc39.es/ecma262/#sec-proxy-object-internal-methods-and-internal-slots-ownpropertykeys>
    pub(crate) fn proxy_keys(&mut self, proxy: &ProxyData) -> Result<RootedVec<PropertyKey>> {
        self.nested(|vm| {
            const NAME: &str = "ownKeys";
            let (target, trap) = vm.proxy_trap(proxy, NAME)?;
            let Some((trap, handler)) = trap else {
                return vm.property_keys(target);
            };
            let result = vm.call(trap, handler, &[Value::from_cell(target)])?;
            let Some(result) = result.downcast::<Object>() else {
                let message = "the `ownKeys` trap must return an object";
                return Err(vm.throw(ErrorKind::TypeError, message));
            };
            let keys = RootedVec::new(vm);
            let mut unchecked = HashSet::new();
            for index in 0..vm.length_of(result)? {
                let value = vm.get_index(result, index)?;
                if value.downcast::<JsString>().is_none() && value.downcast::<Symbol>().is_none() {
                    let message = "the `ownKeys` trap must return strings and symbols";
                    return Err(vm.throw(ErrorKind::TypeError, message));
                }
                let key = vm.to_property_key(value)?;
                if !unchecked.insert(key) {
                    let key = key.to_string_lossy();
                    let message = format!("the `ownKeys` trap returned `{key}` twice");
                    return Err(vm.throw(ErrorKind::TypeError, message));
                }
                keys.push(key);
            }
            // All fixed keys must be there, and if the target is not extensible, exactly
            // its keys.
            let is_extensible = vm.is_extensible(target)?;
            let mut others = Vec::new();
            let target_keys = vm.property_keys(target)?;
            for index in 0..target_keys.len() {
                let key = target_keys.get(index);
                let old = vm.get_own_property(target, key)?;
                if old.is_some_and(|old| !old.attributes.has(Attributes::CONFIGURABLE)) {
                    if !unchecked.remove(&key) {
                        return Err(vm.throw_broken_trap(NAME, Some(key)));
                    }
                } else {
                    others.push(index);
                }
            }
            if !is_extensible {
                for index in others {
                    let key = target_keys.get(index);
                    if !unchecked.remove(&key) {
                        return Err(vm.throw_broken_trap(NAME, Some(key)));
                    }
                }
                if let Some(key) = unchecked.into_iter().next() {
                    return Err(vm.throw_broken_trap(NAME, Some(key)));
                }
            }
            Ok(keys)
        })
    }

    /// <https://tc39.es/ecma262/#sec-proxy-object-internal-methods-and-internal-slots-call-thisargument-argumentslist>
    pub(crate) fn proxy_call(&mut self, proxy: &ProxyData, this: Value, args: &[Value]) -> Result {
        let (target, trap) = self.proxy_trap(proxy, "apply")?;
        let target = Value::from_cell(target);
        let Some((trap, handler)) = trap else {
            return self.call(target, this, args);
        };
        let args = self.array_of(args);
        self.call(trap, handler, &[target, this, args])
    }

    /// <https://tc39.es/ecma262/#sec-proxy-object-internal-methods-and-internal-slots-construct-argumentslist-newtarget>
    pub(crate) fn proxy_construct(
        &mut self,
        proxy: &ProxyData,
        args: &[Value],
        new_target: Value,
    ) -> Result {
        let (target, trap) = self.proxy_trap(proxy, "construct")?;
        let target = Value::from_cell(target);
        let Some((trap, handler)) = trap else {
            return self.construct_with(target, args, new_target);
        };
        let args = self.array_of(args);
        let result = self.call(trap, handler, &[target, args, new_target])?;
        if result.downcast::<Object>().is_none() {
            let message = "the `construct` trap must return an object";
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        Ok(result)
    }

    fn array_of(&mut self, values: &[Value]) -> Value {
        let list = RootedVec::new(self);
        list.extend(values);
        Value::from_cell(self.array_from(&list))
    }

    /// Follows proxies to what `Array.isArray` is about.
    /// <https://tc39.es/ecma262/#sec-isarray>
    pub(crate) fn is_array(&mut self, object: Gc<Object>) -> Result<bool> {
        let mut object = object;
        while let ObjectKind::Proxy(proxy) = &object.kind {
            (object, _) = self.proxy_parts(proxy)?;
        }
        Ok(object.is_array())
    }

    /// Like [`Self::define_property`], but converts the value for the length of an array.
    pub(crate) fn define_converted(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        mut descriptor: Descriptor,
    ) -> Result<bool> {
        if object.is_array()
            && key == self.names.length
            && let Some(length) = descriptor.value
        {
            let length = self.to_array_length(length)?;
            descriptor.value = Some(Value::from_f64(f64::from(length)));
        }
        self.define_property(object, key, descriptor)
    }

    /// <https://tc39.es/ecma262/#sec-proxycreate>
    fn new_proxy(&mut self, target: Value, handler: Value) -> Result {
        let (Some(target), Some(handler)) = (target.downcast::<Object>(), handler.downcast())
        else {
            let message = "a proxy needs objects as its target and handler";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let proxy = ObjectKind::Proxy(ProxyData {
            parts: Cell::new(Some((target, handler))),
            is_callable: target.is_callable(),
            is_constructor: target.is_constructor(),
        });
        // Not shared, as inline caches must not take a proxy for an ordinary object.
        let structure = self.dictionary(self.null_structure, None);
        let proxy = Object::new(structure, proxy);
        Ok(Value::from_cell(self.alloc(proxy)))
    }

    pub(crate) fn install_proxy(&mut self) {
        let class = self.new_native(NativeFunction {
            name: "Proxy".to_owned(),
            length: 2,
            is_constructor: true,
            intrinsic: Default::default(),
            call: Box::new(|vm, this, args| {
                vm.take_new_target(this);
                if !this.is_empty() {
                    return Err(vm.throw(ErrorKind::TypeError, "`Proxy` needs `new`"));
                }
                vm.new_proxy(arg(args, 0), arg(args, 1))
            }),
        });
        self.define_methods(class, &[("revocable", 2, proxy_revocable)]);
        let key = self.key_from_str("Proxy");
        let class = Value::from_cell(class);
        self.define(self.realm.global_object, key, class, Attributes::HIDDEN);

        let reflect = self.new_object(Some(self.realm.object_prototype));
        self.define_methods(reflect, &REFLECT);
        self.define_tag(reflect, "Reflect");
        let key = self.key_from_str("Reflect");
        let reflect = Value::from_cell(reflect);
        self.define(self.realm.global_object, key, reflect, Attributes::HIDDEN);
    }
}

/// <https://tc39.es/ecma262/#sec-proxy.revocable>
fn proxy_revocable(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let proxy = vm.new_proxy(arg(args, 0), arg(args, 1))?;
    let revoke = NativeClosure {
        name: "",
        length: 0,
        values: Box::new([Cell::new(proxy)]),
        call: |_, values, _, _| {
            let proxy = values[0].replace(Value::NULL).downcast::<Object>();
            if let Some(ObjectKind::Proxy(data)) = proxy.as_ref().map(|proxy| &proxy.kind) {
                data.parts.set(None);
            }
            Ok(Value::UNDEFINED)
        },
    };
    let structure = vm.root_structure(Some(vm.realm.function_prototype));
    let revoke = vm.alloc(Object::new(structure, ObjectKind::Closure(revoke)));
    revoke.realm.set(vm.realm.id);
    let result = vm.new_object(Some(vm.realm.object_prototype));
    for (name, value) in [("proxy", proxy), ("revoke", Value::from_cell(revoke))] {
        let key = vm.key_from_str(name);
        vm.define(result, key, value, Attributes::DEFAULT);
    }
    Ok(Value::from_cell(result))
}

// Reflect

const REFLECT: [(&str, u32, Builtin); 13] = [
    ("apply", 3, reflect_apply),
    ("construct", 2, reflect_construct),
    ("defineProperty", 3, |vm, _, args| {
        let target = target(vm, args)?;
        let key = vm.to_property_key(arg(args, 1))?;
        let descriptor = vm.to_descriptor(arg(args, 2))?;
        vm.define_converted(target, key, descriptor)
            .map(Value::from_bool)
    }),
    ("deleteProperty", 2, |vm, _, args| {
        let target = target(vm, args)?;
        let key = vm.to_property_key(arg(args, 1))?;
        vm.delete_property(target, key).map(Value::from_bool)
    }),
    ("get", 2, |vm, _, args| {
        let target = target(vm, args)?;
        let key = vm.to_property_key(arg(args, 1))?;
        let receiver = args.get(2).copied();
        vm.get_with_receiver(target, key, receiver.unwrap_or(args[0]))
    }),
    ("getOwnPropertyDescriptor", 2, |vm, _, args| {
        let target = target(vm, args)?;
        let key = vm.to_property_key(arg(args, 1))?;
        Ok(match vm.get_own_property(target, key)? {
            Some(slot) => vm.from_descriptor(&slot.to_descriptor()),
            None => Value::UNDEFINED,
        })
    }),
    ("getPrototypeOf", 1, |vm, _, args| {
        let target = target(vm, args)?;
        vm.get_prototype_of(target).map(object_or_null)
    }),
    ("has", 2, |vm, _, args| {
        let target = target(vm, args)?;
        let key = vm.to_property_key(arg(args, 1))?;
        vm.has_property(target, key).map(Value::from_bool)
    }),
    ("isExtensible", 1, |vm, _, args| {
        let target = target(vm, args)?;
        vm.is_extensible(target).map(Value::from_bool)
    }),
    ("ownKeys", 1, |vm, _, args| {
        let target = target(vm, args)?;
        let list = RootedVec::new(vm);
        for key in vm.property_keys(target)? {
            list.push(vm.key_to_value(key));
        }
        Ok(Value::from_cell(vm.array_from(&list)))
    }),
    ("preventExtensions", 1, |vm, _, args| {
        let target = target(vm, args)?;
        vm.prevent_extensions(target).map(Value::from_bool)
    }),
    ("set", 3, |vm, _, args| {
        let target = target(vm, args)?;
        let key = vm.to_property_key(arg(args, 1))?;
        let receiver = args.get(3).copied().unwrap_or(args[0]);
        vm.set(target, key, arg(args, 2), receiver)
            .map(Value::from_bool)
    }),
    ("setPrototypeOf", 2, |vm, _, args| {
        let target = target(vm, args)?;
        let prototype = vm.to_prototype(arg(args, 1))?;
        vm.set_prototype_of(target, prototype).map(Value::from_bool)
    }),
];

fn target(vm: &mut Vm, args: &[Value]) -> Result<Gc<Object>> {
    arg(args, 0).downcast::<Object>().ok_or_else(|| {
        let message = "the first argument must be an object";
        vm.throw(ErrorKind::TypeError, message)
    })
}

/// <https://tc39.es/ecma262/#sec-reflect.apply>
fn reflect_apply(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let function = arg(args, 0);
    if !is_callable(function) {
        return Err(vm.throw_not_callable(function));
    }
    let list = vm.list_from(arg(args, 2))?;
    vm.call(function, arg(args, 1), &list.values())
}

/// <https://tc39.es/ecma262/#sec-reflect.construct>
fn reflect_construct(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let class = arg(args, 0);
    let new_target = args.get(2).copied().unwrap_or(class);
    for value in [class, new_target] {
        let object = value.downcast::<Object>();
        if !object.is_some_and(|object| object.is_constructor()) {
            return Err(vm.throw_not_constructor(value));
        }
    }
    let list = vm.list_from(arg(args, 1))?;
    vm.construct_with(class, &list.values(), new_target)
}

impl Slot {
    /// Describes the property with all of its fields.
    pub(crate) fn to_descriptor(self) -> Descriptor {
        let has = |flag| Some(self.attributes.has(flag));
        let mut descriptor = Descriptor {
            enumerable: has(Attributes::ENUMERABLE),
            configurable: has(Attributes::CONFIGURABLE),
            ..Descriptor::default()
        };
        if self.attributes.has(Attributes::ACCESSOR) {
            let accessor = accessor(self.value);
            descriptor.get = Some(accessor.get);
            descriptor.set = Some(accessor.set);
        } else {
            descriptor.value = Some(self.value);
            descriptor.writable = has(Attributes::WRITABLE);
        }
        descriptor
    }
}

impl Vm {
    /// Creates an object with the fields that are given.
    /// <https://tc39.es/ecma262/#sec-frompropertydescriptor>
    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn from_descriptor(&mut self, descriptor: &Descriptor) -> Value {
        let names = &self.names;
        let flag = |flag: Option<bool>| flag.map(Value::from_bool);
        let fields = [
            (names.value, descriptor.value),
            (names.writable, flag(descriptor.writable)),
            (names.get, descriptor.get),
            (names.set, descriptor.set),
            (names.enumerable, flag(descriptor.enumerable)),
            (names.configurable, flag(descriptor.configurable)),
        ];
        let result = self.new_object(Some(self.realm.object_prototype));
        for (key, value) in fields {
            if let Some(value) = value {
                self.define(result, key, value, Attributes::DEFAULT);
            }
        }
        Value::from_cell(result)
    }

    /// Reads the arguments for a call from an object.
    /// <https://tc39.es/ecma262/#sec-createlistfromarraylike>
    pub(crate) fn list_from(&mut self, value: Value) -> Result<RootedVec> {
        let Some(object) = value.downcast::<Object>() else {
            let message = "the list of arguments must be an object";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let length = self.length_of(object)?;
        if length > MAX_ARGUMENTS {
            return Err(self.throw(ErrorKind::RangeError, "too many arguments"));
        }
        let list = RootedVec::new(self);
        for index in 0..length {
            list.push(self.get_index(object, index)?);
        }
        Ok(list)
    }
}
