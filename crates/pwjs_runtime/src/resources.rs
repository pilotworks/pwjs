//! `using` declarations, `DisposableStack` and `AsyncDisposableStack`:
//! <https://tc39.es/proposal-explicit-resource-management/>

use std::cell::{Cell, RefCell};

use pwjs_bytecode::Op;
use pwjs_gc::{Gc, Trace, Tracer};

use crate::builtins::{Builtin, Result, arg};
use crate::error::{ErrorKind, Throw};
use crate::object::{Object, ObjectKind};
use crate::operators::is_nullish;
use crate::property::Attributes;
use crate::stack::Frame;
use crate::value::Value;
use crate::vm::{Proto, Vm};

/// Something to call at the end.
#[derive(Clone, Copy)]
struct Resource {
    /// `undefined` if there is nothing to call, but the end still has to wait.
    method: Value,
    this: Value,
    /// Passed to the method, unless empty.
    argument: Value,
    /// Whether to wait for the result.
    is_async: bool,
    /// Whether the method is a synchronous one that `await using` had to take. Its result
    /// does not count.
    ignores_result: bool,
}

/// What a scope or a stack has to dispose of.
pub(crate) struct Resources {
    list: RefCell<Vec<Resource>>,
    /// For the two classes, which kind of stack this is. `None` for a scope.
    stack: Option<Kind>,
    is_disposed: Cell<bool>,
    /// Whether something still has to wait, and whether something did.
    needs_await: Cell<bool>,
    has_awaited: Cell<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Sync,
    Async,
}

// SAFETY: reports all values. Objects of this kind are always traced, see
// `ObjectKind::can_change`.
unsafe impl Trace for Resources {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        for resource in self.list.borrow().iter() {
            [resource.method, resource.this, resource.argument].trace(tracer);
        }
    }
}

impl Resources {
    fn new(stack: Option<Kind>, list: Vec<Resource>) -> Self {
        Self {
            list: RefCell::new(list),
            stack,
            is_disposed: Cell::new(false),
            needs_await: Cell::new(false),
            has_awaited: Cell::new(false),
        }
    }
}

fn resources(object: &Object) -> &Resources {
    match &object.kind {
        ObjectKind::Resources(resources) => resources,
        _ => unreachable!("the caller checked"),
    }
}

fn list_of(value: Value) -> Gc<Object> {
    value.downcast().expect("the register holds the list")
}

impl Vm {
    fn new_resources(&mut self) -> Value {
        let kind = ObjectKind::Resources(Box::new(Resources::new(None, Vec::new())));
        let structure = self.null_structure;
        Value::from_cell(self.alloc(Object::new(structure, kind)))
    }

    /// Runs one of the instructions for `using` declarations, apart from `DisposeNext`.
    ///
    /// # Safety
    ///
    /// `frame` must be on the stack, and the operands must be from an instruction of its
    /// code.
    #[inline(never)]
    pub(crate) unsafe fn resource_op(
        &mut self,
        op: Op,
        frame: Frame,
        [a, b]: [u32; 2],
        word: u32,
    ) -> Result<()> {
        // SAFETY: `CodeBlock::verify` checked the registers, and those of the state.
        let get = |register| unsafe { frame.get(register) };
        // SAFETY: as above.
        let set = |register, value| unsafe { frame.set(register, value) };
        match op {
            Op::NewResources => set(a, self.new_resources()),
            Op::AddResource => self.add_resource(list_of(get(a)), get(b), word == 1)?,
            Op::Dispose => {
                let (list, mut error) = (get(b), error_of(get(a), get(a + 1)));
                self.dispose_all(list, &mut error)?;
                if let Some(error) = error {
                    set(a, Value::from_i32(1));
                    set(a + 1, error);
                }
            }
            Op::DisposeResult => {
                if get(b + 1).as_i32() == Some(2) {
                    let error = error_of(get(a), get(a + 1));
                    set(a + 1, self.combine_errors(get(b), error));
                    set(a, Value::from_i32(1));
                }
            }
            _ => unreachable!("the interpreter handles {op:?}"),
        }
        Ok(())
    }

    /// Runs a `DisposeNext`. Returns whether everything is done.
    ///
    /// # Safety
    ///
    /// As for [`Self::resource_op`].
    pub(crate) unsafe fn dispose_next_op(
        &mut self,
        frame: Frame,
        [a, b, c]: [u32; 3],
    ) -> Result<bool> {
        // SAFETY: as in `resource_op`.
        let get = |register| unsafe { frame.get(register) };
        // SAFETY: as in `resource_op`.
        let set = |register, value| unsafe { frame.set(register, value) };
        loop {
            match self.dispose_next(get(c)) {
                Ok(None) => return Ok(true),
                Ok(Some(value)) => {
                    set(a, value);
                    return Ok(false);
                }
                Err(Throw) => {
                    let new = self.take_exception()?;
                    let error = error_of(get(b), get(b + 1));
                    set(b + 1, self.combine_errors(new, error));
                    set(b, Value::from_i32(1));
                }
            }
        }
    }

    fn combine_errors(&mut self, new: Value, old: Option<Value>) -> Value {
        match old {
            Some(old) => self.new_suppressed_error(new, old),
            None => new,
        }
    }

    /// Disposes of everything in a list without waiting. `error` is what was thrown before,
    /// and changes with each new error.
    fn dispose_all(&mut self, list: Value, error: &mut Option<Value>) -> Result<()> {
        loop {
            match self.dispose_next(list) {
                Ok(None) => return Ok(()),
                Ok(Some(_)) => {}
                Err(Throw) => {
                    let new = self.take_exception()?;
                    *error = Some(self.combine_errors(new, *error));
                }
            }
        }
    }

    /// Goes on with a list until there is something to wait for, and returns that. Returns
    /// `None` once everything is done.
    /// <https://tc39.es/proposal-explicit-resource-management/#sec-disposeresources>
    pub(crate) fn dispose_next(&mut self, list: Value) -> Result<Option<Value>> {
        let object = list_of(list);
        let state = resources(&object);
        loop {
            let last = state.list.borrow().last().copied();
            let must_wait = state.needs_await.get() && !state.has_awaited.get();
            if must_wait && last.is_none_or(|resource| !resource.is_async) {
                state.needs_await.set(false);
                return Ok(Some(Value::UNDEFINED));
            }
            let Some(resource) = last else {
                return Ok(None);
            };
            state.list.borrow_mut().pop();
            if resource.method.is_undefined() {
                state.needs_await.set(true);
                continue;
            }
            let args = [resource.argument];
            let args = if resource.argument.is_empty() {
                &[]
            } else {
                &args[..]
            };
            let result = self.call(resource.method, resource.this, args);
            if !resource.is_async {
                result?;
                continue;
            }
            state.has_awaited.set(true);
            if !resource.ignores_result {
                return result.map(Some);
            }
            // As if an async function had called the method.
            let promise = self.new_promise();
            match result {
                Ok(_) => self.resolve_promise(promise, Value::UNDEFINED),
                Err(Throw) => {
                    let error = self.take_exception()?;
                    self.reject_promise(promise, error);
                }
            }
            return Ok(Some(Value::from_cell(promise)));
        }
    }

    /// <https://tc39.es/proposal-explicit-resource-management/#sec-adddisposableresource>
    fn add_resource(&mut self, list: Gc<Object>, value: Value, is_async: bool) -> Result<()> {
        let mut resource = Resource {
            method: Value::UNDEFINED,
            this: value,
            argument: Value::EMPTY,
            is_async,
            ignores_result: false,
        };
        if is_nullish(value) {
            if is_async {
                resources(&list).list.borrow_mut().push(resource);
            }
            return Ok(());
        }
        if value.downcast::<Object>().is_none() {
            let message = "only objects, `null` and `undefined` can be disposed of";
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        let mut method = None;
        if is_async {
            method = self.get_method(value, self.symbols.async_dispose)?;
        }
        if method.is_none() {
            method = self.get_method(value, self.symbols.dispose)?;
            resource.ignores_result = is_async;
        }
        let Some(method) = method else {
            let message = "the value has no method to dispose of it";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        resource.method = method;
        resources(&list).list.borrow_mut().push(resource);
        Ok(())
    }

    /// Creates the error for two errors, where disposing of something failed after `old`.
    pub(crate) fn new_suppressed_error(&mut self, new: Value, old: Value) -> Value {
        let prototype = self.proto(Proto::SuppressedError);
        let error = self.new_error(ErrorKind::Error, prototype, Value::UNDEFINED);
        self.define_suppressed(error, new, old);
        Value::from_cell(error)
    }

    fn define_suppressed(&mut self, object: Gc<Object>, error: Value, suppressed: Value) {
        // `stack` comes later, when it is needed.
        object.is_incomplete.set(false);
        for (name, value) in [("error", error), ("suppressed", suppressed)] {
            let key = self.key_from_str(name);
            self.define(object, key, value, Attributes::HIDDEN);
        }
        object.is_incomplete.set(true);
    }

    // The classes

    /// Returns the stack that a method was called on.
    fn this_stack(&mut self, this: Value, kind: Kind) -> Result<Gc<Object>> {
        let object = this.downcast::<Object>().filter(
            |object| matches!(&object.kind, ObjectKind::Resources(r) if r.stack == Some(kind)),
        );
        object.ok_or_else(|| {
            let name = class_name(kind);
            self.throw(ErrorKind::TypeError, format!("this method needs a {name}"))
        })
    }

    /// The same for methods that only work before the end.
    fn open_stack(&mut self, this: Value, kind: Kind) -> Result<Gc<Object>> {
        let object = self.this_stack(this, kind)?;
        if resources(&object).is_disposed.get() {
            let message = "the stack is disposed of already";
            return Err(self.throw(ErrorKind::ReferenceError, message));
        }
        Ok(object)
    }

    /// Marks an `AsyncDisposableStack` as disposed of, and returns what to go through with
    /// `dispose_next`. Returns `undefined` if that happened before.
    pub(crate) fn take_resources(&mut self, this: Value) -> Result {
        let object = self.this_stack(this, Kind::Async)?;
        let was_disposed = resources(&object).is_disposed.replace(true);
        Ok(if was_disposed { Value::UNDEFINED } else { this })
    }

    pub(crate) fn install_resources(&mut self) {
        self.install_stack(Kind::Sync);
        self.install_stack(Kind::Async);
        let key = self.symbols.dispose;
        let name = "[Symbol.dispose]";
        let dispose: Builtin = |vm, this, _| {
            let key = vm.key_from_str("return");
            if let Some(method) = vm.get_method(this, key)? {
                vm.call(method, this, &[])?;
            }
            Ok(Value::UNDEFINED)
        };
        let prototype = self.realm.iterator_prototype;
        self.define_method(prototype, key, name, 0, dispose, Attributes::HIDDEN);
        let key = self.symbols.async_dispose;
        let name = "[Symbol.asyncDispose]";
        let dispose: Builtin =
            |vm, this, args| vm.call_self_hosted("disposeAsyncIterator", this, args);
        let prototype = self.proto(Proto::AsyncIterator);
        self.define_method(prototype, key, name, 0, dispose, Attributes::HIDDEN);
    }

    fn install_stack(&mut self, kind: Kind) {
        let prototype = self.proto(prototype_of(kind));
        let is_async = kind == Kind::Async;
        let methods: [(&str, u32, Builtin); 4] = if is_async {
            [
                ("adopt", 2, |vm, this, args| {
                    adopt(vm, this, args, Kind::Async)
                }),
                ("defer", 1, |vm, this, args| {
                    defer(vm, this, args, Kind::Async)
                }),
                ("move", 0, |vm, this, _| move_stack(vm, this, Kind::Async)),
                ("use", 1, |vm, this, args| use_(vm, this, args, Kind::Async)),
            ]
        } else {
            [
                ("adopt", 2, |vm, this, args| {
                    adopt(vm, this, args, Kind::Sync)
                }),
                ("defer", 1, |vm, this, args| {
                    defer(vm, this, args, Kind::Sync)
                }),
                ("move", 0, |vm, this, _| move_stack(vm, this, Kind::Sync)),
                ("use", 1, |vm, this, args| use_(vm, this, args, Kind::Sync)),
            ]
        };
        self.define_methods(prototype, &methods);
        let (name, symbol, dispose): (_, _, Builtin) = if is_async {
            (
                "disposeAsync",
                self.symbols.async_dispose,
                |vm, this, args| vm.call_self_hosted("disposeAsync", this, args),
            )
        } else {
            ("dispose", self.symbols.dispose, dispose)
        };
        let key = self.key_from_str(name);
        // The same function under two names.
        let method = self.define_method(prototype, key, name, 0, dispose, Attributes::HIDDEN);
        self.define(prototype, symbol, method, Attributes::HIDDEN);
        let key = self.key_from_str("disposed");
        let getter: Builtin = if is_async {
            |vm, this, _| is_disposed(vm, this, Kind::Async)
        } else {
            |vm, this, _| is_disposed(vm, this, Kind::Sync)
        };
        self.define_getter(prototype, key, "get disposed", getter);
        self.define_tag(prototype, class_name(kind));
        let construct = move |vm: &mut Self, this: Value, _: &[Value]| {
            let new_target = vm.take_new_target(this);
            if !this.is_empty() {
                let message = format!("`{}` needs `new`", class_name(kind));
                return Err(vm.throw(ErrorKind::TypeError, message));
            }
            let default = vm.proto(prototype_of(kind));
            let prototype = vm.prototype_for(new_target, default)?;
            Ok(vm.new_stack(prototype, kind, Vec::new()))
        };
        self.define_class(class_name(kind), 0, Box::new(construct), prototype);
    }

    fn new_stack(&mut self, prototype: Gc<Object>, kind: Kind, list: Vec<Resource>) -> Value {
        // The values in `list` are still in the old stack or on the native stack.
        let structure = self.root_structure(Some(prototype));
        let resources = ObjectKind::Resources(Box::new(Resources::new(Some(kind), list)));
        Value::from_cell(self.alloc(Object::new(structure, resources)))
    }
}

fn class_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Sync => "DisposableStack",
        Kind::Async => "AsyncDisposableStack",
    }
}

fn prototype_of(kind: Kind) -> Proto {
    match kind {
        Kind::Sync => Proto::DisposableStack,
        Kind::Async => Proto::AsyncDisposableStack,
    }
}

/// Reads the state of a `finally`.
fn error_of(next: Value, value: Value) -> Option<Value> {
    (next.as_i32() == Some(1)).then_some(value)
}

fn adopt(vm: &mut Vm, this: Value, args: &[Value], kind: Kind) -> Result {
    let object = vm.open_stack(this, kind)?;
    vm.check_callable(arg(args, 1))?;
    resources(&object).list.borrow_mut().push(Resource {
        method: arg(args, 1),
        this: Value::UNDEFINED,
        argument: arg(args, 0),
        is_async: kind == Kind::Async,
        ignores_result: false,
    });
    Ok(arg(args, 0))
}

fn defer(vm: &mut Vm, this: Value, args: &[Value], kind: Kind) -> Result {
    let object = vm.open_stack(this, kind)?;
    vm.check_callable(arg(args, 0))?;
    resources(&object).list.borrow_mut().push(Resource {
        method: arg(args, 0),
        this: Value::UNDEFINED,
        argument: Value::EMPTY,
        is_async: kind == Kind::Async,
        ignores_result: false,
    });
    Ok(Value::UNDEFINED)
}

fn use_(vm: &mut Vm, this: Value, args: &[Value], kind: Kind) -> Result {
    let object = vm.open_stack(this, kind)?;
    vm.add_resource(object, arg(args, 0), kind == Kind::Async)?;
    Ok(arg(args, 0))
}

fn move_stack(vm: &mut Vm, this: Value, kind: Kind) -> Result {
    let object = vm.open_stack(this, kind)?;
    let list = resources(&object).list.borrow().clone();
    let prototype = vm.proto(prototype_of(kind));
    let new = vm.new_stack(prototype, kind, list);
    let old = resources(&object);
    old.list.borrow_mut().clear();
    old.is_disposed.set(true);
    Ok(new)
}

fn dispose(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = vm.this_stack(this, Kind::Sync)?;
    if resources(&object).is_disposed.replace(true) {
        return Ok(Value::UNDEFINED);
    }
    let mut error = None;
    vm.dispose_all(this, &mut error)?;
    match error {
        Some(error) => Err(vm.throw_value(error)),
        None => Ok(Value::UNDEFINED),
    }
}

fn is_disposed(vm: &mut Vm, this: Value, kind: Kind) -> Result {
    let object = vm.this_stack(this, kind)?;
    Ok(Value::from_bool(resources(&object).is_disposed.get()))
}

/// <https://tc39.es/proposal-explicit-resource-management/#sec-suppressederror>
pub(crate) fn construct_suppressed(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let prototype = vm.instance_prototype(this, vm.proto(Proto::SuppressedError))?;
    let mut message = arg(args, 2);
    if !message.is_undefined() {
        message = crate::errors::to_string_value(vm, message)?;
    }
    let error = vm.new_error(ErrorKind::Error, prototype, message);
    vm.define_suppressed(error, arg(args, 0), arg(args, 1));
    Ok(Value::from_cell(error))
}
