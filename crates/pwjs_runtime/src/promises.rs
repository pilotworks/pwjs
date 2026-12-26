//! `Promise` and the queue of microtasks: <https://tc39.es/ecma262/#sec-promise-objects>

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use pwjs_gc::{Gc, Trace, Tracer};

use crate::builtins::{Builtin, Result, arg};
use crate::coroutines::Mode;
use crate::error::{Error, ErrorKind, Pending, Throw};
use crate::interpreter::describe;
use crate::iterators::Iterator;
use crate::object::{ClosureCall, NativeClosure, Object, ObjectKind, is_callable};
use crate::property::{Attributes, PropertyKey};
use crate::rooted::RootedVec;
use crate::value::Value;
use crate::vm::{Proto, Vm};

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Pending,
    Fulfilled,
    Rejected,
}

pub(crate) struct PromiseData {
    state: Cell<State>,
    result: Cell<Value>,
    /// What to do once it is settled.
    reactions: RefCell<Vec<Reaction>>,
    /// Whether anything deals with a rejection.
    is_handled: Cell<bool>,
}

/// How to settle the promise that `then` returned.
#[derive(Clone)]
pub(crate) enum Capability {
    /// A promise that no other code can settle.
    Internal(Gc<Object>),
    General {
        promise: Value,
        resolve: Value,
        reject: Value,
    },
}

impl Capability {
    fn promise(&self) -> Value {
        match self {
            Self::Internal(promise) => Value::from_cell(*promise),
            Self::General { promise, .. } => *promise,
        }
    }
}

/// What happens with the result of a promise.
#[derive(Clone)]
pub(crate) enum Handler {
    /// Pass it on.
    None,
    /// Count as handled, without doing anything.
    Ignore,
    Function(Value),
    /// Go on after an `await`.
    Coroutine(Gc<Object>),
    /// Finish the `return` of an async generator that is done.
    LateReturn(Gc<Object>),
}

#[derive(Clone)]
struct Reaction {
    capability: Option<Capability>,
    on_fulfilled: Handler,
    on_rejected: Handler,
}

/// A microtask.
pub(crate) enum Job {
    /// <https://tc39.es/ecma262/#sec-newpromisereactionjob>
    Reaction {
        handler: Handler,
        capability: Option<Capability>,
        argument: Value,
        is_rejection: bool,
    },
    /// Calls the `then` of an object that a promise was resolved with.
    /// <https://tc39.es/ecma262/#sec-newpromiseresolvethenablejob>
    Thenable {
        promise: Gc<Object>,
        thenable: Value,
        then: Value,
    },
}

// SAFETY: reports all values.
unsafe impl Trace for Capability {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        match self {
            Self::Internal(promise) => promise.trace(tracer),
            Self::General {
                promise,
                resolve,
                reject,
            } => [*promise, *resolve, *reject].trace(tracer),
        }
    }
}

// SAFETY: reports all values.
unsafe impl Trace for Handler {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        match self {
            Self::None | Self::Ignore => {}
            Self::Function(function) => function.trace(tracer),
            Self::Coroutine(object) | Self::LateReturn(object) => object.trace(tracer),
        }
    }
}

// SAFETY: reports all parts.
unsafe impl Trace for Reaction {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.capability.trace(tracer);
        self.on_fulfilled.trace(tracer);
        self.on_rejected.trace(tracer);
    }
}

// SAFETY: reports all values.
unsafe impl Trace for Job {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        match self {
            Self::Reaction {
                handler,
                capability,
                argument,
                ..
            } => {
                handler.trace(tracer);
                capability.trace(tracer);
                argument.trace(tracer);
            }
            Self::Thenable {
                promise,
                thenable,
                then,
            } => {
                promise.trace(tracer);
                [*thenable, *then].trace(tracer);
            }
        }
    }
}

// SAFETY: reports the result and all reactions.
unsafe impl Trace for PromiseData {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.result.get().trace(tracer);
        self.reactions.borrow().trace(tracer);
    }
}

fn data(promise: &Gc<Object>) -> &PromiseData {
    match &promise.kind {
        ObjectKind::Promise(data) => data,
        _ => unreachable!("the caller checked"),
    }
}

fn is_promise(value: Value) -> Option<Gc<Object>> {
    let object = value.downcast::<Object>()?;
    matches!(object.kind, ObjectKind::Promise(_)).then_some(object)
}

impl Vm {
    fn promise_with(&mut self, prototype: Gc<Object>) -> Gc<Object> {
        let structure = self.root_structure(Some(prototype));
        let data = PromiseData {
            state: Cell::new(State::Pending),
            result: Cell::new(Value::UNDEFINED),
            reactions: RefCell::default(),
            is_handled: Cell::new(false),
        };
        self.alloc(Object::new(structure, ObjectKind::Promise(data)))
    }

    pub(crate) fn new_promise(&mut self) -> Gc<Object> {
        let prototype = self.proto(Proto::Promise);
        self.promise_with(prototype)
    }

    fn settle(&mut self, promise: Gc<Object>, state: State, result: Value) {
        let data = data(&promise);
        if data.state.get() != State::Pending {
            return;
        }
        // The write barrier goes here.
        data.state.set(state);
        data.result.set(result);
        let reactions = std::mem::take(&mut *data.reactions.borrow_mut());
        if state == State::Rejected && !data.is_handled.get() {
            self.rejections.push(promise);
        }
        for reaction in reactions {
            self.schedule(reaction, state, result);
        }
    }

    fn schedule(&mut self, reaction: Reaction, state: State, argument: Value) {
        let is_rejection = state == State::Rejected;
        self.jobs.push_back(Job::Reaction {
            handler: if is_rejection {
                reaction.on_rejected
            } else {
                reaction.on_fulfilled
            },
            capability: reaction.capability,
            argument,
            is_rejection,
        });
    }

    pub(crate) fn reject_promise(&mut self, promise: Gc<Object>, reason: Value) {
        self.settle(promise, State::Rejected, reason);
    }

    /// Settles a promise with a value, or makes it follow another promise.
    /// <https://tc39.es/ecma262/#sec-promise-resolve-functions>
    pub(crate) fn resolve_promise(&mut self, promise: Gc<Object>, value: Value) {
        if value == Value::from_cell(promise) {
            let message = "a promise cannot be resolved with itself";
            let Throw = self.throw(ErrorKind::TypeError, message);
            if let Ok(error) = self.take_exception() {
                self.reject_promise(promise, error);
            }
            return;
        }
        let Some(object) = value.downcast::<Object>() else {
            return self.settle(promise, State::Fulfilled, value);
        };
        let key = self.names.then;
        match self.get(object, key) {
            Ok(then) if is_callable(then) => self.jobs.push_back(Job::Thenable {
                promise,
                thenable: value,
                then,
            }),
            Ok(_) => self.settle(promise, State::Fulfilled, value),
            Err(Throw) => {
                if let Ok(error) = self.take_exception() {
                    self.reject_promise(promise, error);
                }
            }
        }
    }

    /// Creates the functions that settle `promise`. Only the first call of either one
    /// counts.
    /// <https://tc39.es/ecma262/#sec-createresolvingfunctions>
    fn resolving_functions(&mut self, promise: Gc<Object>) -> (Value, Value) {
        // Shared by both: the promise, until one of them was called.
        let shared = self.new_object(None);
        let key = self.names.value;
        self.define(shared, key, Value::from_cell(promise), Attributes::DEFAULT);
        let shared = Value::from_cell(shared);
        let resolve = self.new_closure("", 1, &[shared], |vm, values, _, args| {
            if let Some(promise) = vm.take_shared(values[0].get()) {
                vm.resolve_promise(promise, arg(args, 0));
            }
            if vm.pending.is_some() {
                return Err(Throw);
            }
            Ok(Value::UNDEFINED)
        });
        let reject = self.new_closure("", 1, &[shared], |vm, values, _, args| {
            if let Some(promise) = vm.take_shared(values[0].get()) {
                vm.reject_promise(promise, arg(args, 0));
            }
            Ok(Value::UNDEFINED)
        });
        (resolve, reject)
    }

    /// Returns the promise the first time this is called for `shared`.
    fn take_shared(&mut self, shared: Value) -> Option<Gc<Object>> {
        let shared = shared.downcast::<Object>()?;
        let key = self.names.value;
        let promise = self.own_property(shared, key)?.value.downcast();
        self.define(shared, key, Value::UNDEFINED, Attributes::DEFAULT);
        promise
    }

    /// Creates a function of the engine that keeps values.
    pub(crate) fn new_closure(
        &mut self,
        name: &'static str,
        length: u32,
        values: &[Value],
        call: ClosureCall,
    ) -> Value {
        let structure = self.root_structure(Some(self.realm.function_prototype));
        let closure = NativeClosure {
            name,
            length,
            values: values.iter().copied().map(Cell::new).collect(),
            call,
        };
        let closure = self.alloc(Object::new(structure, ObjectKind::Closure(closure)));
        closure.realm.set(self.realm.id);
        Value::from_cell(closure)
    }

    /// Returns `value` itself if it is a promise, otherwise one that has it as its result.
    /// <https://tc39.es/ecma262/#sec-promise-resolve>, for the original `Promise`.
    pub(crate) fn promise_resolve(&mut self, value: Value) -> Result<Gc<Object>> {
        if let Some(promise) = is_promise(value) {
            let constructor = self.get(promise, self.names.constructor)?;
            if constructor == self.realm.promise_class {
                return Ok(promise);
            }
        }
        let promise = self.new_promise();
        self.resolve_promise(promise, value);
        if self.pending.is_some() {
            return Err(Throw);
        }
        Ok(promise)
    }

    /// <https://tc39.es/ecma262/#sec-performpromisethen>
    pub(crate) fn perform_then(
        &mut self,
        promise: Gc<Object>,
        on_fulfilled: Handler,
        on_rejected: Handler,
        capability: Option<Capability>,
    ) {
        let reaction = Reaction {
            capability,
            on_fulfilled,
            on_rejected,
        };
        let data = data(&promise);
        match data.state.get() {
            State::Pending => data.reactions.borrow_mut().push(reaction),
            state => self.schedule(reaction, state, data.result.get()),
        }
        data.is_handled.set(true);
    }

    /// Returns the value or error of a promise that is settled.
    pub(crate) fn promise_result(
        &self,
        promise: Gc<Object>,
    ) -> Option<std::result::Result<Value, Value>> {
        let data = data(&promise);
        match data.state.get() {
            State::Pending => None,
            State::Fulfilled => Some(Ok(data.result.get())),
            State::Rejected => Some(Err(data.result.get())),
        }
    }

    /// Runs microtasks until there are none left. Only fails with errors that scripts
    /// cannot catch.
    pub(crate) fn run_jobs(&mut self) -> Result<()> {
        loop {
            while let Some(job) = self.jobs.pop_front() {
                // The previous script or job is done.
                self.kept_alive.clear();
                self.run_job(job)?;
                self.wake_waiters();
            }
            self.kept_alive.clear();
            if !self.run_cleanups()? && !self.sleep_for_waiters()? {
                return Ok(());
            }
        }
    }

    fn run_job(&mut self, job: Job) -> Result<()> {
        match job {
            Job::Thenable {
                promise,
                thenable,
                then,
            } => {
                let (resolve, reject) = self.resolving_functions(promise);
                if self.call(then, thenable, &[resolve, reject]).is_err() {
                    let error = self.take_exception()?;
                    self.call(reject, Value::UNDEFINED, &[error])?;
                }
                Ok(())
            }
            Job::Reaction {
                handler,
                capability,
                argument,
                is_rejection,
            } => {
                let output = match handler {
                    Handler::Ignore => Ok(Value::UNDEFINED),
                    Handler::None if is_rejection => Err(argument),
                    Handler::None => Ok(argument),
                    Handler::Function(function) => {
                        match self.call(function, Value::UNDEFINED, &[argument]) {
                            Ok(value) => Ok(value),
                            Err(Throw) => Err(self.take_exception()?),
                        }
                    }
                    Handler::Coroutine(object) => {
                        let mode = if is_rejection {
                            Mode::Throw
                        } else {
                            Mode::Next
                        };
                        return self.continue_coroutine(object, mode, argument);
                    }
                    Handler::LateReturn(object) => {
                        let output = if is_rejection {
                            Err(argument)
                        } else {
                            Ok(argument)
                        };
                        return self.finish_late_return(object, output);
                    }
                };
                match capability {
                    Some(capability) => self.settle_capability(&capability, output),
                    None => Ok(()),
                }
            }
        }
    }

    fn settle_capability(
        &mut self,
        capability: &Capability,
        output: std::result::Result<Value, Value>,
    ) -> Result<()> {
        match (capability, output) {
            (Capability::Internal(promise), Ok(value)) => self.resolve_promise(*promise, value),
            (Capability::Internal(promise), Err(error)) => self.reject_promise(*promise, error),
            (Capability::General { resolve, .. }, Ok(value)) => {
                self.call(*resolve, Value::UNDEFINED, &[value])?;
            }
            (Capability::General { reject, .. }, Err(error)) => {
                self.call(*reject, Value::UNDEFINED, &[error])?;
            }
        }
        if self.pending.is_some() {
            return Err(Throw);
        }
        Ok(())
    }

    /// Describes the promises that were rejected without anything that handles it, since
    /// the last call.
    pub(crate) fn take_rejections(&mut self) -> Vec<Error> {
        let rejections = std::mem::take(&mut self.rejections);
        let unhandled = RootedVec::new(self);
        for promise in rejections {
            if !data(&promise).is_handled.get() {
                unhandled.push(data(&promise).result.get());
            }
        }
        let mut errors = Vec::new();
        for reason in unhandled {
            self.pending = Some(Pending::Exception(reason, None));
            errors.push(self.take_error());
        }
        errors
    }

    /// <https://tc39.es/ecma262/#sec-newpromisecapability>
    fn new_capability(&mut self, class: Value) -> Result<Capability> {
        if class == self.realm.promise_class {
            return Ok(Capability::Internal(self.new_promise()));
        }
        let object = class.downcast::<Object>();
        if !object.is_some_and(|object| object.is_constructor()) {
            return Err(self.throw_not_constructor(class));
        }
        let shared = self.new_object(None);
        let shared_value = Value::from_cell(shared);
        let executor = self.new_closure("", 2, &[shared_value], |vm, values, _, args| {
            let shared = values[0].get().downcast::<Object>();
            let shared = shared.expect("this is an object");
            for key in [vm.names.get, vm.names.set] {
                let old = vm.own_property(shared, key);
                if old.is_some_and(|old| !old.value.is_undefined()) {
                    let message = "the functions of the promise were already set";
                    return Err(vm.throw(ErrorKind::TypeError, message));
                }
            }
            vm.define(shared, vm.names.get, arg(args, 0), Attributes::DEFAULT);
            vm.define(shared, vm.names.set, arg(args, 1), Attributes::DEFAULT);
            Ok(Value::UNDEFINED)
        });
        let promise = self.construct(class, &[executor])?;
        let functions = [self.names.get, self.names.set].map(|key| {
            let slot = self.own_property(shared, key);
            slot.map_or(Value::UNDEFINED, |slot| slot.value)
        });
        for function in functions {
            if !is_callable(function) {
                return Err(self.throw_not_callable(function));
            }
        }
        let [resolve, reject] = functions;
        Ok(Capability::General {
            promise,
            resolve,
            reject,
        })
    }

    pub(crate) fn install_promise(&mut self) {
        let prototype = self.proto(Proto::Promise);
        let methods: [(&str, u32, Builtin); 3] = [
            ("catch", 1, |vm, this, args| {
                let key = vm.names.then;
                vm.invoke(this, key, &[Value::UNDEFINED, arg(args, 0)])
            }),
            ("finally", 1, finally),
            ("then", 2, then),
        ];
        self.define_methods(prototype, &methods);
        self.define_tag(prototype, "Promise");
        let class = self.define_class("Promise", 1, Box::new(constructor), prototype);
        self.realm.promise_class = Value::from_cell(class);
        let methods: [(&str, u32, Builtin); 10] = [
            ("all", 1, |vm, this, args| {
                combine(vm, this, args, Combinator::All)
            }),
            ("allKeyed", 1, |vm, this, args| {
                combine_keyed(vm, this, args, Combinator::All)
            }),
            ("allSettled", 1, |vm, this, args| {
                combine(vm, this, args, Combinator::AllSettled)
            }),
            ("allSettledKeyed", 1, |vm, this, args| {
                combine_keyed(vm, this, args, Combinator::AllSettled)
            }),
            ("any", 1, |vm, this, args| {
                combine(vm, this, args, Combinator::Any)
            }),
            ("race", 1, |vm, this, args| {
                combine(vm, this, args, Combinator::Race)
            }),
            ("reject", 1, |vm, this, args| {
                check_class(vm, this)?;
                let capability = vm.new_capability(this)?;
                vm.settle_capability(&capability, Err(arg(args, 0)))?;
                Ok(capability.promise())
            }),
            ("resolve", 1, |vm, this, args| {
                check_class(vm, this)?;
                resolve(vm, this, arg(args, 0))
            }),
            ("try", 1, try_),
            ("withResolvers", 0, with_resolvers),
        ];
        self.define_methods(class, &methods);
        let species = self.symbols.species;
        self.define_getter(class, species, "get [Symbol.species]", |_, this, _| {
            Ok(this)
        });
        self.install_async_from_sync();
    }

    /// Calls a method of a value.
    pub(crate) fn invoke(
        &mut self,
        object: Value,
        key: crate::property::PropertyKey,
        args: &[Value],
    ) -> Result {
        let method = self.get_value(object, key)?;
        self.call(method, object, args)
    }

    fn install_async_from_sync(&mut self) {
        let prototype = self.proto(Proto::AsyncFromSyncIterator);
        self.set_prototype(prototype, Some(self.proto(Proto::AsyncIterator)));
        let methods: [(&str, u32, Builtin); 3] = [
            ("next", 1, |vm, this, args| {
                from_sync(vm, this, args, Mode::Next)
            }),
            ("return", 1, |vm, this, args| {
                from_sync(vm, this, args, Mode::Return)
            }),
            ("throw", 1, |vm, this, args| {
                from_sync(vm, this, args, Mode::Throw)
            }),
        ];
        self.define_methods(prototype, &methods);
    }

    /// <https://tc39.es/ecma262/#sec-speciesconstructor>
    pub(crate) fn species_constructor(&mut self, object: Gc<Object>, default: Value) -> Result {
        let class = self.get(object, self.names.constructor)?;
        if class.is_undefined() {
            return Ok(default);
        }
        let Some(class) = class.downcast::<Object>() else {
            let message = "the `constructor` is not an object";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let species = self.get(class, self.symbols.species)?;
        if crate::operators::is_nullish(species) {
            return Ok(default);
        }
        if species
            .downcast::<Object>()
            .is_some_and(|s| s.is_constructor())
        {
            return Ok(species);
        }
        Err(self.throw_not_constructor(species))
    }
}

/// <https://tc39.es/ecma262/#sec-promise-executor>
fn constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    if !this.is_empty() {
        let message = "the class `Promise` needs `new`";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    let new_target = vm.take_new_target(this);
    let executor = arg(args, 0);
    if !is_callable(executor) {
        return Err(vm.throw_not_callable(executor));
    }
    let prototype = vm.prototype_for(new_target, vm.proto(Proto::Promise))?;
    let promise = vm.promise_with(prototype);
    let (resolve, reject) = vm.resolving_functions(promise);
    if vm
        .call(executor, Value::UNDEFINED, &[resolve, reject])
        .is_err()
    {
        let error = vm.take_exception()?;
        vm.call(reject, Value::UNDEFINED, &[error])?;
    }
    Ok(Value::from_cell(promise))
}

fn check_class(vm: &mut Vm, this: Value) -> Result<()> {
    if this.downcast::<Object>().is_none() {
        let message = format!("{} is not a class for promises", describe(this));
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    Ok(())
}

/// <https://tc39.es/ecma262/#sec-promise-resolve>
fn resolve(vm: &mut Vm, class: Value, value: Value) -> Result {
    if let Some(promise) = is_promise(value)
        && vm.get(promise, vm.names.constructor)? == class
    {
        return Ok(value);
    }
    let capability = vm.new_capability(class)?;
    vm.settle_capability(&capability, Ok(value))?;
    Ok(capability.promise())
}

/// <https://tc39.es/ecma262/#sec-promise.prototype.then>
fn then(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let Some(promise) = is_promise(this) else {
        let message = format!("{} is not a promise", describe(this));
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    let class = vm.species_constructor(promise, vm.realm.promise_class)?;
    let capability = vm.new_capability(class)?;
    let result = capability.promise();
    let handler = |value: Value| {
        if is_callable(value) {
            Handler::Function(value)
        } else {
            Handler::None
        }
    };
    let (on_fulfilled, on_rejected) = (handler(arg(args, 0)), handler(arg(args, 1)));
    vm.perform_then(promise, on_fulfilled, on_rejected, Some(capability));
    Ok(result)
}

/// <https://tc39.es/ecma262/#sec-promise.prototype.finally>
fn finally(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let Some(promise) = this.downcast::<Object>() else {
        let message = format!("{} is not a promise", describe(this));
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    let class = vm.species_constructor(promise, vm.realm.promise_class)?;
    let callback = arg(args, 0);
    let key = vm.names.then;
    if !is_callable(callback) {
        return vm.invoke(this, key, &[callback, callback]);
    }
    let values = [callback, class];
    let on_fulfilled = vm.new_closure("", 1, &values, |vm, values, _, args| {
        let result = vm.call(values[0].get(), Value::UNDEFINED, &[])?;
        let promise = resolve(vm, values[1].get(), result)?;
        let return_value =
            vm.new_closure(
                "",
                0,
                &[arg(args, 0)],
                |_, values, _, _| Ok(values[0].get()),
            );
        vm.invoke(promise, vm.names.then, &[return_value])
    });
    let on_rejected = vm.new_closure("", 1, &values, |vm, values, _, args| {
        let result = vm.call(values[0].get(), Value::UNDEFINED, &[])?;
        let promise = resolve(vm, values[1].get(), result)?;
        let thrower = vm.new_closure("", 0, &[arg(args, 0)], |vm, values, _, _| {
            Err(vm.throw_value(values[0].get()))
        });
        vm.invoke(promise, vm.names.then, &[thrower])
    });
    vm.invoke(this, key, &[on_fulfilled, on_rejected])
}

/// <https://tc39.es/ecma262/#sec-promise.try>
fn try_(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    check_class(vm, this)?;
    let rest = args.get(1..).unwrap_or(&[]);
    if let Ok(value) = vm.call(arg(args, 0), Value::UNDEFINED, rest) {
        return resolve(vm, this, value);
    }
    let error = vm.take_exception()?;
    let capability = vm.new_capability(this)?;
    vm.settle_capability(&capability, Err(error))?;
    Ok(capability.promise())
}

/// <https://tc39.es/ecma262/#sec-promise.withResolvers>
fn with_resolvers(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let (promise, resolve, reject) = match vm.new_capability(this)? {
        Capability::Internal(promise) => {
            let (resolve, reject) = vm.resolving_functions(promise);
            (Value::from_cell(promise), resolve, reject)
        }
        Capability::General {
            promise,
            resolve,
            reject,
        } => (promise, resolve, reject),
    };
    let result = vm.new_object(Some(vm.realm.object_prototype));
    for (name, value) in [
        ("promise", promise),
        ("resolve", resolve),
        ("reject", reject),
    ] {
        let key = vm.key_from_str(name);
        vm.define(result, key, value, Attributes::DEFAULT);
    }
    Ok(Value::from_cell(result))
}

// Combining promises

#[derive(Clone, Copy, PartialEq, Eq)]
enum Combinator {
    All,
    AllSettled,
    Any,
    Race,
}

impl Capability {
    fn functions(&self, vm: &mut Vm) -> (Value, Value) {
        match self {
            Self::Internal(promise) => vm.resolving_functions(*promise),
            Self::General {
                resolve, reject, ..
            } => (*resolve, *reject),
        }
    }
}

/// `Promise.all` and the like: <https://tc39.es/ecma262/#sec-promise.all>
fn combine(vm: &mut Vm, this: Value, args: &[Value], kind: Combinator) -> Result {
    let capability = vm.new_capability(this)?;
    let (resolve, reject) = capability.functions(vm);
    let result = combine_all(
        vm,
        this,
        arg(args, 0),
        kind,
        capability.promise(),
        (resolve, reject),
    );
    if result.is_err() {
        let error = vm.take_exception()?;
        vm.call(reject, Value::UNDEFINED, &[error])?;
    }
    Ok(capability.promise())
}

fn combine_all(
    vm: &mut Vm,
    class: Value,
    items: Value,
    kind: Combinator,
    promise: Value,
    (resolve, reject): (Value, Value),
) -> Result {
    let key = vm.key_from_str("resolve");
    let promise_resolve = vm.get_value(class, key)?;
    if !is_callable(promise_resolve) {
        return Err(vm.throw_not_callable(promise_resolve));
    }
    let iterator = vm.get_iterator(items)?;
    // The results so far, and how many are missing. Starts at one, so that nothing is
    // complete before the loop ends.
    let results = vm.new_array(0);
    let shared = vm.new_object(None);
    vm.define(
        shared,
        vm.names.length,
        Value::from_i32(1),
        Attributes::DEFAULT,
    );
    let mut index = 0;
    loop {
        let next = vm.step(iterator)?;
        let Some(next) = next else {
            break;
        };
        let step = combine_one(
            vm,
            class,
            promise_resolve,
            next,
            index,
            kind,
            Shared {
                results,
                remaining: shared,
                resolve,
                reject,
            },
        );
        if step.is_err() {
            vm.close_after_throw(iterator_object(iterator))?;
            return Err(Throw);
        }
        index += 1;
    }
    if kind != Combinator::Race {
        let shared = Shared {
            results,
            remaining: shared,
            resolve,
            reject,
        };
        shared.count_down(vm, kind == Combinator::Any)?;
    }
    Ok(promise)
}

/// <https://tc39.es/proposal-await-dictionary/#sec-promise.allkeyed>
fn combine_keyed(vm: &mut Vm, this: Value, args: &[Value], kind: Combinator) -> Result {
    let capability = vm.new_capability(this)?;
    let functions = capability.functions(vm);
    let result = combine_all_keyed(vm, this, arg(args, 0), kind, functions);
    if result.is_err() {
        let error = vm.take_exception()?;
        vm.call(functions.1, Value::UNDEFINED, &[error])?;
    }
    Ok(capability.promise())
}

/// <https://tc39.es/proposal-await-dictionary/#sec-performpromiseallkeyed>
fn combine_all_keyed(
    vm: &mut Vm,
    class: Value,
    promises: Value,
    kind: Combinator,
    (resolve, reject): (Value, Value),
) -> Result {
    let key = vm.key_from_str("resolve");
    let promise_resolve = vm.get_value(class, key)?;
    if !is_callable(promise_resolve) {
        return Err(vm.throw_not_callable(promise_resolve));
    }
    let Some(promises) = promises.downcast::<Object>() else {
        let message = "the promises must be in an object";
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    let results = vm.new_array(0);
    let remaining = vm.new_object(None);
    let keys = vm.new_array(0);
    let one = Value::from_i32(1);
    vm.define(remaining, vm.names.length, one, Attributes::DEFAULT);
    // This tells `count_down` to create an object.
    let keys_value = Value::from_cell(keys);
    vm.define(remaining, vm.names.value, keys_value, Attributes::DEFAULT);
    let shared = Shared {
        results,
        remaining,
        resolve,
        reject,
    };
    let all_keys = vm.property_keys(promises)?;
    let mut count = 0;
    for index in 0..all_keys.len() {
        let key = all_keys.get(index);
        let slot = vm.get_own_property(promises, key)?;
        if !slot.is_some_and(|slot| slot.attributes.has(Attributes::ENUMERABLE)) {
            continue;
        }
        let value = vm.get(promises, key)?;
        let key = vm.key_to_value(key);
        vm.append_element(keys, Some(key))?;
        combine_one(vm, class, promise_resolve, value, count, kind, shared)?;
        count += 1;
    }
    shared.count_down(vm, false)
}

fn iterator_object(iterator: Iterator) -> Value {
    iterator.object
}

#[derive(Clone, Copy)]
struct Shared {
    results: Gc<Object>,
    remaining: Gc<Object>,
    resolve: Value,
    reject: Value,
}

impl Shared {
    fn values(self) -> [Value; 4] {
        [
            Value::from_cell(self.results),
            Value::from_cell(self.remaining),
            self.resolve,
            self.reject,
        ]
    }

    fn from_values(values: &[Cell<Value>]) -> Self {
        let object = |index: usize| {
            let object = values[index].get().downcast();
            object.expect("this is an object")
        };
        Self {
            results: object(0),
            remaining: object(1),
            resolve: values[2].get(),
            reject: values[3].get(),
        }
    }

    fn change_remaining(self, vm: &mut Vm, change: f64) -> f64 {
        let key = vm.names.length;
        let slot = vm.own_property(self.remaining, key);
        let old = slot.and_then(|slot| slot.value.as_f64()).unwrap_or(0.0);
        let new = old + change;
        vm.define(
            self.remaining,
            key,
            Value::from_f64(new),
            Attributes::DEFAULT,
        );
        new
    }

    /// Settles the promise if nothing is missing anymore.
    fn count_down(self, vm: &mut Vm, is_any: bool) -> Result {
        if self.change_remaining(vm, -1.0) > 0.0 {
            return Ok(Value::UNDEFINED);
        }
        // A copy, as this array is only for the engine.
        let mut results = Value::from_cell(self.results);
        let key = vm.names.value;
        if let Some(keys) = vm.own_property(self.remaining, key) {
            // <https://tc39.es/proposal-await-dictionary/#sec-createkeyedpromisecombinatorresultobject>
            let keys = keys.value.downcast().expect("this is an array");
            let object = vm.new_object(None);
            for index in 0..vm.length_of(keys)? as u32 {
                let index = PropertyKey::Index(index);
                let key = vm.get(keys, index)?;
                let key = vm.to_property_key(key)?;
                let value = vm.get(self.results, index)?;
                vm.define(object, key, value, Attributes::DEFAULT);
            }
            results = Value::from_cell(object);
        }
        if !is_any {
            return vm.call(self.resolve, Value::UNDEFINED, &[results]);
        }
        let error = vm.new_aggregate_error(results);
        vm.call(self.reject, Value::UNDEFINED, &[error])
    }
}

fn combine_one(
    vm: &mut Vm,
    class: Value,
    promise_resolve: Value,
    item: Value,
    index: u32,
    kind: Combinator,
    shared: Shared,
) -> Result<()> {
    vm.append_element(shared.results, Some(Value::UNDEFINED))?;
    let promise = vm.call(promise_resolve, class, &[item])?;
    let then_key = vm.names.then;
    if kind == Combinator::Race {
        vm.invoke(promise, then_key, &[shared.resolve, shared.reject])?;
        return Ok(());
    }
    // The last value is the index, or empty once the function was called. Both functions
    // of `allSettled` share it.
    let called = vm.new_object(None);
    let index = Value::from_f64(f64::from(index));
    vm.define(called, vm.names.value, index, Attributes::DEFAULT);
    let [a, b, c, d] = shared.values();
    let values = [a, b, c, d, Value::from_cell(called)];
    let plain: ClosureCall = |vm, values, _, args| store_result(vm, values, arg(args, 0), false);
    let (on_fulfilled, on_rejected) = match kind {
        Combinator::All => (vm.new_closure("", 1, &values, plain), shared.reject),
        Combinator::Any => {
            let failed: ClosureCall =
                |vm, values, _, args| store_result(vm, values, arg(args, 0), true);
            (shared.resolve, vm.new_closure("", 1, &values, failed))
        }
        Combinator::AllSettled | Combinator::Race => {
            let fulfilled: ClosureCall = |vm, values, _, args| {
                settled_result(vm, values, arg(args, 0), "fulfilled", "value")
            };
            let rejected: ClosureCall = |vm, values, _, args| {
                settled_result(vm, values, arg(args, 0), "rejected", "reason")
            };
            (
                vm.new_closure("", 1, &values, fulfilled),
                vm.new_closure("", 1, &values, rejected),
            )
        }
    };
    shared.change_remaining(vm, 1.0);
    vm.invoke(promise, then_key, &[on_fulfilled, on_rejected])?;
    Ok(())
}

/// Returns the index for a result the first time.
fn take_index(vm: &mut Vm, values: &[Cell<Value>]) -> Option<u32> {
    let called = values[4].get().downcast::<Object>()?;
    let key = vm.names.value;
    let index = vm.own_property(called, key)?.value.as_f64()?;
    vm.define(called, key, Value::UNDEFINED, Attributes::DEFAULT);
    Some(index as u32)
}

fn store_result(vm: &mut Vm, values: &[Cell<Value>], value: Value, is_any: bool) -> Result {
    let Some(index) = take_index(vm, values) else {
        return Ok(Value::UNDEFINED);
    };
    let shared = Shared::from_values(values);
    let key = crate::property::PropertyKey::Index(index);
    vm.define(shared.results, key, value, Attributes::DEFAULT);
    shared.count_down(vm, is_any)
}

fn settled_result(
    vm: &mut Vm,
    values: &[Cell<Value>],
    value: Value,
    status: &str,
    name: &str,
) -> Result {
    let Some(index) = take_index(vm, values) else {
        return Ok(Value::UNDEFINED);
    };
    let result = vm.new_object(Some(vm.realm.object_prototype));
    let status = vm.new_string_from(status);
    let key = vm.key_from_str("status");
    vm.define(result, key, status, Attributes::DEFAULT);
    let key = vm.key_from_str(name);
    vm.define(result, key, value, Attributes::DEFAULT);
    let shared = Shared::from_values(values);
    let key = crate::property::PropertyKey::Index(index);
    vm.define(
        shared.results,
        key,
        Value::from_cell(result),
        Attributes::DEFAULT,
    );
    shared.count_down(vm, false)
}

/// The methods of an iterator that makes a sync one async.
/// <https://tc39.es/ecma262/#sec-%asyncfromsynciteratorprototype%-object>
fn from_sync(vm: &mut Vm, this: Value, args: &[Value], mode: Mode) -> Result {
    let object = this.downcast::<Object>();
    let Some(ObjectKind::AsyncFromSyncIterator(sync)) = object.as_ref().map(|o| &o.kind) else {
        unreachable!("scripts never get hold of these");
    };
    let promise = vm.new_promise();
    if let Err(Throw) = from_sync_step(vm, *sync, args, mode, promise) {
        let error = vm.take_exception()?;
        vm.reject_promise(promise, error);
    }
    Ok(Value::from_cell(promise))
}

fn from_sync_step(
    vm: &mut Vm,
    sync: Iterator,
    args: &[Value],
    mode: Mode,
    promise: Gc<Object>,
) -> Result<()> {
    let args = &args[..args.len().min(1)];
    let result = match mode {
        Mode::Next => vm.call(sync.next, sync.object, args)?,
        Mode::Return => match vm.get_method(sync.object, vm.names.return_)? {
            Some(method) => vm.call(method, sync.object, args)?,
            None => {
                let result = vm.new_object(Some(vm.realm.object_prototype));
                let value = arg(args, 0);
                vm.define(result, vm.names.value, value, Attributes::DEFAULT);
                vm.define(result, vm.names.done, Value::TRUE, Attributes::DEFAULT);
                vm.resolve_promise(promise, Value::from_cell(result));
                return Ok(());
            }
        },
        Mode::Throw => {
            let key = vm.key_from_str("throw");
            match vm.get_method(sync.object, key)? {
                Some(method) => vm.call(method, sync.object, args)?,
                None => {
                    vm.close_iterator(sync.object)?;
                    let message = "the iterator has no `throw` method";
                    return Err(vm.throw(ErrorKind::TypeError, message));
                }
            }
        }
    };
    let object = vm.check_iterator_result(result)?;
    let done = crate::convert::to_boolean(vm.get(object, vm.names.done)?);
    let value = vm.get(object, vm.names.value)?;
    let closes = !done && mode != Mode::Return;
    let value = match vm.promise_resolve(value) {
        Ok(value) => value,
        Err(Throw) => {
            if closes {
                vm.close_after_throw(sync.object)?;
            }
            return Err(Throw);
        }
    };
    let unwrap = vm.new_closure("", 1, &[Value::from_bool(done)], |vm, values, _, args| {
        let result = vm.new_object(Some(vm.realm.object_prototype));
        vm.define(result, vm.names.value, arg(args, 0), Attributes::DEFAULT);
        vm.define(result, vm.names.done, values[0].get(), Attributes::DEFAULT);
        Ok(Value::from_cell(result))
    });
    let on_rejected = if closes {
        let close = vm.new_closure("", 1, &[sync.object], |vm, values, _, args| {
            let throw = vm.throw_value(arg(args, 0));
            vm.close_after_throw(values[0].get())?;
            Err(throw)
        });
        Handler::Function(close)
    } else {
        Handler::None
    };
    let capability = Some(Capability::Internal(promise));
    vm.perform_then(value, Handler::Function(unwrap), on_rejected, capability);
    Ok(())
}

pub(crate) type Jobs = VecDeque<Job>;
