//! `ShadowRealm`: <https://tc39.es/proposal-shadowrealm/>
//!
//! Only primitive values and functions go from one realm to the other. The latter are wrapped:
//! a call converts `this`, the arguments and the result the same way, and turns exceptions into
//! new ones, so that neither side gets hold of an object of the other.

use pwjs_gc::Gc;

use crate::builtins::{Builtin, Result, arg};
use crate::cells::JsString;
use crate::error::{ErrorKind, Pending, Throw};
use crate::interpreter::describe;
use crate::object::{Object, ObjectKind, is_callable};
use crate::promises::{Capability, Handler};
use crate::property::Attributes;
use crate::rooted::RootedVec;
use crate::value::Value;
use crate::vm::{Proto, Vm};

impl Vm {
    pub(crate) fn install_shadow_realm(&mut self) {
        let prototype = self.proto(Proto::ShadowRealm);
        let methods: [(&str, u32, Builtin); 2] =
            [("evaluate", 1, evaluate), ("importValue", 2, import_value)];
        self.define_methods(prototype, &methods);
        self.define_tag(prototype, "ShadowRealm");
        self.define_class("ShadowRealm", 0, Box::new(constructor), prototype);
    }

    /// Replaces an exception, which can be an object of another realm, by a new error of this
    /// one.
    /// <https://tc39.es/proposal-shadowrealm/#sec-create-type-error-copy>
    fn copy_exception(&mut self) -> Throw {
        if !matches!(self.pending, Some(Pending::Exception(..))) {
            // Scripts cannot catch this one.
            return Throw;
        }
        let Ok(error) = self.take_exception() else {
            return Throw;
        };
        // This must not run JS.
        let text = match error.downcast::<Object>().as_ref().map(|error| &error.kind) {
            Some(ObjectKind::Error(data)) => data.header.clone(),
            _ => describe(error),
        };
        let message = format!("an exception in another realm: {text}");
        self.throw(ErrorKind::TypeError, message)
    }

    /// Returns what the realm `to` gets for a value. Errors belong to the current realm.
    /// <https://tc39.es/proposal-shadowrealm/#sec-getwrappedvalue>
    fn wrap_for(&mut self, to: u16, value: Value) -> Result {
        let Some(target) = value.downcast::<Object>() else {
            return Ok(value);
        };
        if !is_callable(value) {
            let message = "only functions and primitive values can go to another realm";
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        // <https://tc39.es/proposal-shadowrealm/#sec-wrappedfunctioncreate>
        let (name, length) = match self.name_and_length(target, 0) {
            Ok(both) => both,
            Err(Throw) => return Err(self.copy_exception()),
        };
        self.in_realm(to, |vm| {
            let wrapped = vm.new_closure("", 0, &[value], |vm, values, this, args| {
                call_wrapped(vm, values[0].get(), this, args)
            });
            let object = wrapped.downcast().expect("it is a function");
            for (key, value) in [(vm.names.length, length), (vm.names.name, name)] {
                vm.define(object, key, value, Attributes::CONFIGURABLE);
            }
            Ok(wrapped)
        })
    }

    /// <https://tc39.es/ecma262/#sec-getfunctionrealm>
    fn function_realm(&mut self, function: Gc<Object>) -> Result<u16> {
        let mut function = function;
        loop {
            function = match &function.kind {
                ObjectKind::Bound(bound) => bound.target,
                ObjectKind::Proxy(proxy) => self.proxy_target(proxy)?,
                _ => return Ok(self.realm_of(function)),
            };
        }
    }
}

/// <https://tc39.es/proposal-shadowrealm/#sec-ordinary-wrapped-function-call>
fn call_wrapped(vm: &mut Vm, target: Value, this: Value, args: &[Value]) -> Result {
    let caller = vm.realm.id;
    let realm = vm.function_realm(target.downcast().expect("only functions are wrapped"))?;
    let wrapped = RootedVec::new(vm);
    for arg in args {
        wrapped.push(vm.wrap_for(realm, *arg)?);
    }
    let this = vm.wrap_for(realm, this)?;
    let args = wrapped.values();
    match vm.in_realm(realm, |vm| vm.call(target, this, &args)) {
        Ok(result) => vm.wrap_for(caller, result),
        Err(Throw) => Err(vm.copy_exception()),
    }
}

fn constructor(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let new_target = vm.take_new_target(this);
    if !this.is_empty() {
        return Err(vm.throw(ErrorKind::TypeError, "`ShadowRealm` needs `new`"));
    }
    let prototype = vm.prototype_for(new_target, vm.proto(Proto::ShadowRealm))?;
    let global = vm.create_realm()?;
    let structure = vm.root_structure(Some(prototype));
    let kind = ObjectKind::ShadowRealm(global.realm.get());
    Ok(Value::from_cell(vm.alloc(Object::new(structure, kind))))
}

fn this_realm(vm: &mut Vm, this: Value) -> Result<u16> {
    match this
        .downcast::<Object>()
        .as_ref()
        .map(|object| &object.kind)
    {
        Some(ObjectKind::ShadowRealm(id)) => Ok(*id),
        _ => {
            let message = "this method needs a ShadowRealm";
            Err(vm.throw(ErrorKind::TypeError, message))
        }
    }
}

/// <https://tc39.es/proposal-shadowrealm/#sec-shadowrealm.prototype.evaluate>
fn evaluate(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let realm = this_realm(vm, this)?;
    let Some(text) = arg(args, 0).downcast::<JsString>() else {
        let message = "`evaluate` needs a string";
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    // Syntax errors belong to this realm, unlike all others.
    let code = vm.parse_global_eval(text)?;
    let caller = vm.realm.id;
    let result = vm.in_realm(realm, |vm| vm.run_global_eval(code));
    match result {
        Ok(result) => vm.wrap_for(caller, result),
        Err(Throw) => Err(vm.copy_exception()),
    }
}

/// <https://tc39.es/proposal-shadowrealm/#sec-shadowrealm.prototype.importvalue>
fn import_value(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let realm = this_realm(vm, this)?;
    let specifier = Value::from_cell(vm.to_js_string(arg(args, 0))?);
    let name = arg(args, 1);
    if name.downcast::<JsString>().is_none() {
        let message = "the name of the export must be a string";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    let imported = vm.in_realm(realm, |vm| vm.import_here(specifier))?;
    let done = vm.new_closure("", 1, &[name], |vm, values, _, args| {
        let name = vm.to_property_key(values[0].get())?;
        let exports = arg(args, 0).downcast().expect("this is a namespace");
        if vm.get_own_property(exports, name)?.is_none() {
            let message = format!("the module does not export `{}`", name.to_string_lossy());
            return Err(vm.throw(ErrorKind::TypeError, message));
        }
        let value = vm.get(exports, name)?;
        vm.wrap_for(vm.realm.id, value)
    });
    let failed = vm.new_closure("", 1, &[], |vm, _, _, args| {
        let _ = vm.throw_value(arg(args, 0));
        Err(vm.copy_exception())
    });
    let promise = vm.new_promise();
    let imported = imported.downcast().expect("it is a promise");
    vm.perform_then(
        imported,
        Handler::Function(done),
        Handler::Function(failed),
        Some(Capability::Internal(promise)),
    );
    Ok(Value::from_cell(promise))
}
