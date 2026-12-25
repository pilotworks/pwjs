//! `WeakRef` and `FinalizationRegistry`:
//! <https://tc39.es/ecma262/#sec-managing-memory>

use std::cell::{Cell, RefCell};

use pwjs_gc::{Gc, Trace, Tracer};

use crate::builtins::{Builtin, Result, arg};
use crate::collections::can_be_weak;
use crate::error::ErrorKind;
use crate::interpreter::describe;
use crate::object::{Object, ObjectKind, is_callable};
use crate::operators::same_value;
use crate::value::Value;
use crate::vm::{Proto, Vm};

/// What a `WeakRef` points to. `undefined` once that is gone.
pub(crate) struct WeakCell(Cell<Value>);

impl WeakCell {
    pub fn clear_dead(&self, tracer: &Tracer<'_>) {
        let target = self.0.get();
        if target.as_cell().is_some_and(|cell| !tracer.is_marked(cell)) {
            self.0.set(Value::UNDEFINED);
        }
    }
}

// SAFETY: `clear_dead` drops the target.
unsafe impl Trace for WeakCell {
    fn trace(&self, _: &mut Tracer<'_>) {}
}

struct Registration {
    target: Value,
    held: Value,
    /// `undefined` if there is none.
    token: Value,
}

pub(crate) struct Registry {
    cleanup: Value,
    entries: RefCell<Vec<Registration>>,
    /// The held values of targets that are gone.
    ready: RefCell<Vec<Value>>,
}

impl Registry {
    pub fn clear_dead(&self, tracer: &Tracer<'_>) {
        let is_dead = |value: Value| value.as_cell().is_some_and(|cell| !tracer.is_marked(cell));
        self.entries.borrow_mut().retain_mut(|entry| {
            if is_dead(entry.token) {
                entry.token = Value::UNDEFINED;
            }
            let is_dead = is_dead(entry.target);
            if is_dead {
                self.ready.borrow_mut().push(entry.held);
            }
            !is_dead
        });
    }

    pub fn bytes(&self) -> usize {
        self.entries.borrow().len() * size_of::<Registration>()
    }
}

// SAFETY: `clear_dead` drops the targets and tokens.
unsafe impl Trace for Registry {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.cleanup.trace(tracer);
        for entry in &*self.entries.borrow() {
            entry.held.trace(tracer);
        }
        self.ready.borrow().trace(tracer);
    }
}

impl Vm {
    pub(crate) fn install_weak_refs(&mut self) {
        let prototype = self.proto(Proto::WeakRef);
        self.define_methods(prototype, &[("deref", 0, deref)]);
        self.define_tag(prototype, "WeakRef");
        self.define_class("WeakRef", 1, Box::new(weak_ref_constructor), prototype);

        let prototype = self.proto(Proto::FinalizationRegistry);
        let methods: [(&str, u32, Builtin); 2] =
            [("register", 2, register), ("unregister", 1, unregister)];
        self.define_methods(prototype, &methods);
        self.define_tag(prototype, "FinalizationRegistry");
        let construct = Box::new(registry_constructor);
        self.define_class("FinalizationRegistry", 1, construct, prototype);
    }

    /// Calls the callbacks for objects that were collected. Returns whether there were any.
    /// <https://tc39.es/ecma262/#sec-cleanup-finalization-registry>
    pub(crate) fn run_cleanups(&mut self) -> Result<bool> {
        let mut index = 0;
        let mut found = false;
        while let Some(&registry) = self.registries.get(index) {
            index += 1;
            loop {
                let table = registry_table(&registry).expect("only registries are in the list");
                let Some(held) = table.ready.borrow_mut().pop() else {
                    break;
                };
                found = true;
                let cleanup = table.cleanup;
                if self.call(cleanup, Value::UNDEFINED, &[held]).is_err() {
                    // There is nobody to report an error to.
                    self.take_exception()?;
                }
            }
        }
        Ok(found)
    }
}

/// <https://tc39.es/ecma262/#sec-weak-ref-target>
fn weak_ref_constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let new_target = vm.take_new_target(this);
    if !this.is_empty() {
        return Err(vm.throw(ErrorKind::TypeError, "`WeakRef` needs `new`"));
    }
    let target = arg(args, 0);
    check_target(vm, target)?;
    let prototype = vm.prototype_for(new_target, vm.proto(Proto::WeakRef))?;
    vm.kept_alive.push(target);
    let cell = vm.alloc(WeakCell(Cell::new(target)));
    let structure = vm.root_structure(Some(prototype));
    let object = vm.alloc(Object::new(structure, ObjectKind::WeakRef(cell)));
    Ok(Value::from_cell(object))
}

fn check_target(vm: &mut Vm, target: Value) -> Result<()> {
    if can_be_weak(target) {
        return Ok(());
    }
    let message = format!("{} cannot be held weakly", describe(target));
    Err(vm.throw(ErrorKind::TypeError, message))
}

/// <https://tc39.es/ecma262/#sec-weak-ref.prototype.deref>
fn deref(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = this.downcast::<Object>();
    let Some(ObjectKind::WeakRef(cell)) = object.as_ref().map(|object| &object.kind) else {
        let message = "this method needs a WeakRef";
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    let target = cell.0.get();
    if !target.is_undefined() {
        // It must not disappear before the current job is done.
        vm.kept_alive.push(target);
    }
    Ok(target)
}

fn registry_table(object: &Object) -> Option<&Registry> {
    match &object.kind {
        ObjectKind::FinalizationRegistry(registry) => Some(registry),
        _ => None,
    }
}

/// <https://tc39.es/ecma262/#sec-finalization-registry-cleanup-callback>
fn registry_constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let new_target = vm.take_new_target(this);
    if !this.is_empty() {
        let message = "`FinalizationRegistry` needs `new`";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    let cleanup = arg(args, 0);
    if !is_callable(cleanup) {
        return Err(vm.throw_not_callable(cleanup));
    }
    let prototype = vm.prototype_for(new_target, vm.proto(Proto::FinalizationRegistry))?;
    let structure = vm.root_structure(Some(prototype));
    let registry = ObjectKind::FinalizationRegistry(Box::new(Registry {
        cleanup,
        entries: RefCell::default(),
        ready: RefCell::default(),
    }));
    let object = vm.alloc(Object::new(structure, registry));
    vm.registries.push(object);
    Ok(Value::from_cell(object))
}

fn this_registry(vm: &mut Vm, this: Value) -> Result<Gc<Object>> {
    let object = this.downcast::<Object>();
    let object = object.filter(|object| registry_table(object).is_some());
    object.ok_or_else(|| {
        let message = "this method needs a FinalizationRegistry";
        vm.throw(ErrorKind::TypeError, message)
    })
}

/// <https://tc39.es/ecma262/#sec-finalization-registry.prototype.register>
fn register(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = this_registry(vm, this)?;
    let (target, held, token) = (arg(args, 0), arg(args, 1), arg(args, 2));
    check_target(vm, target)?;
    if same_value(target, held) {
        let message = "the target cannot be its own held value";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    if !token.is_undefined() {
        check_target(vm, token)?;
    }
    let table = registry_table(&object).expect("just checked");
    table.entries.borrow_mut().push(Registration {
        target,
        held,
        token,
    });
    vm.heap.add_bytes(size_of::<Registration>());
    Ok(Value::UNDEFINED)
}

/// <https://tc39.es/ecma262/#sec-finalization-registry.prototype.unregister>
fn unregister(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = this_registry(vm, this)?;
    let token = arg(args, 0);
    check_target(vm, token)?;
    let table = registry_table(&object).expect("just checked");
    let mut entries = table.entries.borrow_mut();
    let before = entries.len();
    entries.retain(|entry| entry.token != token);
    Ok(Value::from_bool(entries.len() < before))
}
