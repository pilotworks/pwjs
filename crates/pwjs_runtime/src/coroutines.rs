//! Functions that stop in the middle: generators, async functions and async generators.
//! <https://tc39.es/ecma262/#sec-generator-objects>
//!
//! All of them keep the registers of their one frame in a coroutine while they wait. For
//! generators that is the generator object itself, for async functions an object that
//! scripts never see.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use pwjs_bytecode::Op;
use pwjs_gc::{Gc, Trace, Tracer};
use pwjs_syntax::ast::Flow;

use crate::builtins::{Builtin, Result, arg};
use crate::convert::to_boolean;
use crate::error::{ErrorKind, Pending, Throw};
use crate::interpreter::describe;
use crate::iterators::Iterator;
use crate::object::{Object, ObjectKind};
use crate::promises::{Capability, Handler};
use crate::property::{Attributes, PropertyKey};
use crate::stack::Frame;
use crate::value::Value;
use crate::vm::{Proto, Vm};

/// How a coroutine goes on. The numbers are those that the bytecode uses.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Next = 0,
    Return = 1,
    Throw = 2,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    /// Before the body started.
    Start,
    /// At a `yield`.
    Yield,
    /// At an `await`. The body counts as running then.
    Await,
    Running,
    /// Done, but waiting for the value of a `return` that came too late.
    AwaitingReturn,
    Done,
}

/// A frame that is not on the stack.
pub(crate) struct Saved {
    function: Gc<Object>,
    this: Value,
    argument_count: u32,
    /// The registers, followed by the arguments beyond the parameters.
    values: Box<[Value]>,
    /// The instruction that stopped, and the one after it.
    pc: u32,
    next_pc: u32,
    op: Op,
    /// Where to put the value it goes on with.
    dst: u32,
}

/// A call of a method of an async generator that is not finished yet.
struct Request {
    mode: Mode,
    value: Value,
    capability: Capability,
}

pub(crate) struct Coroutine {
    flow: Flow,
    state: Cell<State>,
    saved: RefCell<Option<Saved>>,
    /// Whether the last value it stopped with is a result object already.
    is_raw: Cell<bool>,
    /// The promise of an async function.
    promise: Option<Gc<Object>>,
    requests: RefCell<VecDeque<Request>>,
}

// SAFETY: reports the values in the frame, and what belongs to it.
unsafe impl Trace for Coroutine {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        if let Some(saved) = &*self.saved.borrow() {
            saved.function.trace(tracer);
            saved.this.trace(tracer);
            saved.values.trace(tracer);
        }
        self.promise.trace(tracer);
        for request in self.requests.borrow().iter() {
            request.value.trace(tracer);
            request.capability.trace(tracer);
        }
    }
}

impl Coroutine {
    fn new(flow: Flow, promise: Option<Gc<Object>>) -> Self {
        Self {
            flow,
            state: Cell::new(State::Running),
            saved: RefCell::new(None),
            is_raw: Cell::new(false),
            promise,
            requests: RefCell::default(),
        }
    }

    pub fn bytes(&self) -> usize {
        let saved = self.saved.borrow();
        saved
            .as_ref()
            .map_or(0, |saved| size_of_val(&*saved.values))
    }
}

fn coroutine(object: &Gc<Object>) -> &Coroutine {
    match &object.kind {
        ObjectKind::Coroutine(coroutine) => coroutine,
        _ => unreachable!("the caller checked"),
    }
}

/// For registers where the compiler put a coroutine.
fn coroutine_object(value: Value) -> Gc<Object> {
    value.downcast().expect("the register holds a coroutine")
}

impl Vm {
    /// Runs an instruction that stops the function. Returns what its caller gets.
    ///
    /// # Safety
    ///
    /// `frame` must be the top of the stack, and the operands must be from an instruction
    /// of its code. `next_pc` is the instruction after that.
    #[inline(never)]
    pub(crate) unsafe fn suspend(
        &mut self,
        op: Op,
        frame: Frame,
        [dst, value, owner]: [u32; 3],
        next_pc: u32,
    ) -> Result {
        // SAFETY: the frame is on the stack.
        let (code, callee) = unsafe { (frame.code(), frame.callee()) };
        // SAFETY: `CodeBlock::verify` checked the registers.
        let get = |register| unsafe { frame.get(register) };
        let (object, output, state) = match op {
            Op::CreateGenerator => {
                let object = self.new_generator(callee, code.flow)?;
                (object, Value::from_cell(object), State::Start)
            }
            Op::StartModule => {
                let env = get(value).downcast();
                self.started_module_env = env;
                let object = if code.flow == Flow::Async {
                    coroutine_object(get(dst))
                } else {
                    let kind = Coroutine::new(Flow::Generator, None);
                    let kind = ObjectKind::Coroutine(Box::new(kind));
                    self.alloc(Object::new(self.null_structure, kind))
                };
                (object, Value::from_cell(object), State::Start)
            }
            Op::Yield | Op::YieldDelegate => {
                let object = coroutine_object(get(owner));
                let is_sync = code.flow == Flow::Generator;
                let is_raw = op == Op::YieldDelegate && is_sync;
                coroutine(&object).is_raw.set(is_raw);
                (object, get(value), State::Yield)
            }
            _ => {
                let object = coroutine_object(get(owner));
                self.await_value(object, get(value))?;
                let promise = coroutine(&object).promise;
                let output = promise.map_or(Value::UNDEFINED, Value::from_cell);
                (object, output, State::Await)
            }
        };
        // SAFETY: as above.
        let (argument_count, this, values) =
            unsafe { (frame.argument_count(), frame.this(), frame.all_values()) };
        let coroutine = coroutine(&object);
        // The write barrier goes here.
        *coroutine.saved.borrow_mut() = Some(Saved {
            function: callee,
            this,
            argument_count,
            values: values.into(),
            // SAFETY: as above. The caller saved the position.
            pc: unsafe { frame.saved_pc() },
            next_pc,
            op,
            dst,
        });
        self.heap.add_bytes(coroutine.bytes());
        coroutine.state.set(state);
        Ok(output)
    }

    /// <https://tc39.es/ecma262/#sec-runtime-semantics-evaluategeneratorbody>
    fn new_generator(&mut self, callee: Gc<Object>, flow: Flow) -> Result<Gc<Object>> {
        let proto = if flow == Flow::Generator {
            Proto::Generator
        } else {
            Proto::AsyncGenerator
        };
        let default = self.proto(proto);
        let prototype = self.prototype_for(Some(callee), default)?;
        let structure = self.root_structure(Some(prototype));
        let kind = ObjectKind::Coroutine(Box::new(Coroutine::new(flow, None)));
        Ok(self.alloc(Object::new(structure, kind)))
    }

    /// Goes on until the coroutine stops again or is done. Its state tells which one.
    pub(crate) fn resume(&mut self, object: Gc<Object>, mode: Mode, value: Value) -> Result {
        let coroutine = coroutine(&object);
        let saved = coroutine.saved.borrow_mut().take();
        let saved = saved.expect("the coroutine is waiting");
        coroutine.state.set(State::Running);
        let realm = self.realm_of(saved.function);
        let result = self.in_realm(realm, |vm| {
            vm.nested(|vm| vm.run_saved(object, &saved, mode, value))
        });
        if coroutine.state.get() == State::Running {
            coroutine.state.set(State::Done);
        }
        result
    }

    /// Returns the promise of an async function.
    pub(crate) fn coroutine_promise(&self, object: Gc<Object>) -> Gc<Object> {
        let promise = coroutine(&object).promise;
        promise.expect("async functions have one")
    }

    fn run_saved(&mut self, object: Gc<Object>, saved: &Saved, mode: Mode, value: Value) -> Result {
        let (bottom, caller) = (self.stack_top, self.top_frame);
        let code = saved.function.as_function().expect("it is a function").code;
        // SAFETY: `stack_top` is always the end of the last frame, and the values are from
        // a frame of the same code.
        let frame = unsafe {
            self.stack.push_saved(
                bottom,
                (saved.function, code),
                saved.this,
                saved.argument_count,
                &saved.values,
                caller,
            )
        };
        let Some(frame) = frame else {
            return Err(self.throw_stack_overflow());
        };
        // SAFETY: `frame` was just pushed.
        self.stack_top = unsafe { frame.end() };
        self.top_frame = Some(frame);
        // SAFETY: as above, and `CodeBlock::verify` checked the registers.
        let set = |register, value| unsafe { frame.set(register, value) };
        // SAFETY: as above.
        unsafe { frame.save_pc(saved.pc) };
        let result = match (saved.op, mode) {
            (Op::CreateGenerator | Op::StartModule, Mode::Next) => {
                set(saved.dst, Value::from_cell(object));
                self.run_frame(frame, saved.next_pc)
            }
            (Op::CreateGenerator | Op::StartModule, _) => unreachable!("the caller handles these"),
            (Op::YieldDelegate | Op::AwaitCatch, _) => {
                set(saved.dst, value);
                set(saved.dst + 1, Value::from_i32(mode as i32));
                self.run_frame(frame, saved.next_pc)
            }
            (_, Mode::Throw) => {
                self.throw_value(value);
                self.run_handler(frame)
            }
            (op, _) => {
                set(saved.dst, value);
                if op == Op::Yield {
                    set(saved.dst + 1, Value::from_bool(mode == Mode::Return));
                }
                self.run_frame(frame, saved.next_pc)
            }
        };
        (self.stack_top, self.top_frame) = (bottom, caller);
        result
    }

    // Async functions

    /// Creates the coroutine for a call of an async function.
    pub(crate) fn start_async(&mut self) -> Value {
        let promise = self.new_promise();
        let coroutine = Coroutine::new(Flow::Async, Some(promise));
        let structure = self.null_structure;
        let kind = ObjectKind::Coroutine(Box::new(coroutine));
        Value::from_cell(self.alloc(Object::new(structure, kind)))
    }

    /// Ends an async function. Returns its promise.
    pub(crate) fn finish_async(&mut self, owner: Value, value: Value, throws: bool) -> Value {
        let object = coroutine_object(owner);
        let promise = coroutine(&object)
            .promise
            .expect("async functions have one");
        if throws {
            self.reject_promise(promise, value);
        } else {
            self.resolve_promise(promise, value);
        }
        Value::from_cell(promise)
    }

    /// Makes the coroutine go on once `value` is settled.
    /// <https://tc39.es/ecma262/#await>
    fn await_value(&mut self, object: Gc<Object>, value: Value) -> Result<()> {
        let promise = self.promise_resolve(value)?;
        let handler = Handler::Coroutine(object);
        self.perform_then(promise, handler.clone(), handler, None);
        Ok(())
    }

    /// Goes on after an `await`. Only fails with errors that scripts cannot catch.
    pub(crate) fn continue_coroutine(
        &mut self,
        object: Gc<Object>,
        mode: Mode,
        value: Value,
    ) -> Result<()> {
        if coroutine(&object).flow == Flow::AsyncGenerator {
            return self.drive(object, mode, value);
        }
        // The function catches everything else and rejects its promise.
        self.resume(object, mode, value).map(drop)
    }

    // Generators

    /// <https://tc39.es/ecma262/#sec-generatorresume>
    pub(crate) fn resume_generator(&mut self, this: Value, mode: Mode, value: Value) -> Result {
        let object = this.downcast::<Object>().filter(
            |object| matches!(&object.kind, ObjectKind::Coroutine(c) if c.flow == Flow::Generator),
        );
        let Some(object) = object else {
            let message = format!("{} is not a generator", describe(this));
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let coroutine = coroutine(&object);
        if coroutine.state.get() == State::Running {
            let message = "the generator is already running";
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        if coroutine.state.get() == State::Start && mode != Mode::Next {
            coroutine.state.set(State::Done);
            *coroutine.saved.borrow_mut() = None;
        }
        if coroutine.state.get() == State::Done {
            return match mode {
                Mode::Next => Ok(self.iterator_result(None)),
                Mode::Return => Ok(self.result_object(value, true)),
                Mode::Throw => Err(self.throw_value(value)),
            };
        }
        let output = self.resume(object, mode, value)?;
        if coroutine.state.get() == State::Done {
            return Ok(self.result_object(output, true));
        }
        if coroutine.is_raw.get() {
            return Ok(output);
        }
        Ok(self.result_object(output, false))
    }

    fn result_object(&mut self, value: Value, done: bool) -> Value {
        let result = self.new_object(Some(self.realm.object_prototype));
        self.define(result, self.names.value, value, Attributes::DEFAULT);
        let done = Value::from_bool(done);
        self.define(result, self.names.done, done, Attributes::DEFAULT);
        Value::from_cell(result)
    }

    // Async generators

    /// <https://tc39.es/ecma262/#sec-asyncgenerator-prototype-next>
    pub(crate) fn enqueue(&mut self, this: Value, mode: Mode, value: Value) -> Result {
        let promise = self.new_promise();
        let result = Value::from_cell(promise);
        let object = this.downcast::<Object>().filter(|object| {
            matches!(&object.kind, ObjectKind::Coroutine(c) if c.flow == Flow::AsyncGenerator)
        });
        let Some(object) = object else {
            let message = format!("{} is not an async generator", describe(this));
            let Throw = self.throw(ErrorKind::TypeError, message);
            let error = self.take_exception()?;
            self.reject_promise(promise, error);
            return Ok(result);
        };
        let coroutine = coroutine(&object);
        coroutine.requests.borrow_mut().push_back(Request {
            mode,
            value,
            capability: Capability::Internal(promise),
        });
        match coroutine.state.get() {
            State::Start if mode == Mode::Next => self.drive(object, mode, value)?,
            State::Yield => self.drive(object, mode, value)?,
            State::Start => {
                coroutine.state.set(State::Done);
                *coroutine.saved.borrow_mut() = None;
                self.drain(object)?;
            }
            State::Done => self.drain(object)?,
            State::Running | State::Await | State::AwaitingReturn => {}
        }
        Ok(result)
    }

    /// Runs an async generator until it waits for something other than the next request.
    fn drive(&mut self, object: Gc<Object>, mode: Mode, value: Value) -> Result<()> {
        let coroutine = coroutine(&object);
        let (mut mode, mut value) = (mode, value);
        loop {
            let output = self.resume(object, mode, value);
            let output = match output {
                Ok(output) => Ok(output),
                Err(Throw) => Err(self.take_exception()?),
            };
            match coroutine.state.get() {
                State::Await => return Ok(()),
                State::Done => {
                    self.complete_request(object, output, true);
                    return self.drain(object);
                }
                _ => {
                    self.complete_request(object, output, false);
                    let requests = coroutine.requests.borrow();
                    let Some(next) = requests.front() else {
                        return Ok(());
                    };
                    (mode, value) = (next.mode, next.value);
                }
            }
        }
    }

    /// Settles the promise of the first request.
    /// <https://tc39.es/ecma262/#sec-asyncgeneratorcompletestep>
    fn complete_request(
        &mut self,
        object: Gc<Object>,
        output: std::result::Result<Value, Value>,
        done: bool,
    ) {
        let request = coroutine(&object).requests.borrow_mut().pop_front();
        let request = request.expect("there is a request while the generator runs");
        let Capability::Internal(promise) = request.capability else {
            unreachable!("these are created in `enqueue`");
        };
        match output {
            Ok(value) => {
                let result = self.result_object(value, done);
                self.resolve_promise(promise, result);
            }
            Err(error) => self.reject_promise(promise, error),
        }
    }

    /// Answers the requests that are left once the generator is done.
    /// <https://tc39.es/ecma262/#sec-asyncgeneratordrainqueue>
    fn drain(&mut self, object: Gc<Object>) -> Result<()> {
        let coroutine = coroutine(&object);
        loop {
            let next = coroutine
                .requests
                .borrow()
                .front()
                .map(|r| (r.mode, r.value));
            let Some((mode, value)) = next else {
                return Ok(());
            };
            match mode {
                Mode::Next => self.complete_request(object, Ok(Value::UNDEFINED), true),
                Mode::Throw => self.complete_request(object, Err(value), true),
                Mode::Return => {
                    coroutine.state.set(State::AwaitingReturn);
                    match self.promise_resolve(value) {
                        Ok(promise) => {
                            let handler = Handler::LateReturn(object);
                            self.perform_then(promise, handler.clone(), handler, None);
                            return Ok(());
                        }
                        Err(Throw) => {
                            let error = self.take_exception()?;
                            coroutine.state.set(State::Done);
                            self.complete_request(object, Err(error), true);
                        }
                    }
                }
            }
        }
    }

    /// Finishes a `return` for a generator that was already done.
    pub(crate) fn finish_late_return(
        &mut self,
        object: Gc<Object>,
        output: std::result::Result<Value, Value>,
    ) -> Result<()> {
        coroutine(&object).state.set(State::Done);
        self.complete_request(object, output, true);
        self.drain(object)
    }

    /// Takes the pending exception, unless scripts cannot catch it.
    pub(crate) fn take_exception(&mut self) -> Result {
        match self.pending {
            Some(Pending::Exception(value, _)) => {
                self.pending = None;
                Ok(value)
            }
            _ => Err(Throw),
        }
    }

    /// Runs one of the instructions for iterators in async functions, and for `yield*`.
    /// Returns whether to jump.
    ///
    /// # Safety
    ///
    /// `frame` must be on the stack, and the operands must be from an instruction of its
    /// code.
    #[inline(never)]
    pub(crate) unsafe fn delegation_op(
        &mut self,
        op: Op,
        frame: Frame,
        [a, b, c]: [u32; 3],
        word: u32,
    ) -> Result<bool> {
        // SAFETY: `CodeBlock::verify` checked the registers, including those that come
        // after an operand.
        let get = |register| unsafe { frame.get(register) };
        // SAFETY: as above.
        let set = |register, value| unsafe { frame.set(register, value) };
        let iterator = |first| Iterator {
            object: get(first),
            next: get(first + 1),
        };
        match op {
            Op::StartAsync => set(a, self.start_async()),
            Op::AsyncReturn => set(a, self.finish_async(get(b), get(c), false)),
            Op::AsyncThrow => set(a, self.finish_async(get(b), get(c), true)),
            Op::DelegateCall => {
                let iterator = iterator(b);
                let received = get(c);
                let mut missing = 0;
                let result = match get(c + 1).as_i32() {
                    Some(0) => self.call(iterator.next, iterator.object, &[received])?,
                    Some(1) => {
                        let method = self.get_method(iterator.object, self.names.return_)?;
                        match method {
                            Some(method) => self.call(method, iterator.object, &[received])?,
                            None => {
                                missing = 1;
                                Value::UNDEFINED
                            }
                        }
                    }
                    _ => {
                        let key = self.key_from_str("throw");
                        match self.get_method(iterator.object, key)? {
                            Some(method) => self.call(method, iterator.object, &[received])?,
                            // SAFETY: the frame is on the stack.
                            None if unsafe { frame.code() }.flow == Flow::AsyncGenerator => {
                                missing = 2;
                                Value::UNDEFINED
                            }
                            None => {
                                self.close_iterator(iterator.object)?;
                                return Err(self.throw_no_throw_method());
                            }
                        }
                    }
                };
                set(a, result);
                set(a + 1, Value::from_i32(missing));
            }
            Op::ThrowNoThrowMethod => return Err(self.throw_no_throw_method()),
            Op::DelegateResult => {
                let result = self.check_iterator_result(get(b))?;
                let done = to_boolean(self.get(result, self.names.done)?);
                let output = if done || word == 1 {
                    self.get(result, self.names.value)?
                } else {
                    get(b)
                };
                set(a, output);
                set(a + 1, Value::from_bool(done));
            }
            Op::GetAsyncIterator => {
                let iterator = self.get_async_iterator(get(b))?;
                set(a, iterator.object);
                set(a + 1, iterator.next);
                set(a + 2, Value::FALSE);
            }
            Op::AsyncIteratorNext => {
                // Nothing closes it if this fails.
                set(b + 2, Value::TRUE);
                let iterator = iterator(b);
                set(a, self.call(iterator.next, iterator.object, &[])?);
            }
            Op::AsyncIteratorValue => {
                let result = self.check_iterator_result(get(c))?;
                if to_boolean(self.get(result, self.names.done)?) {
                    return Ok(true);
                }
                let value = self.get(result, self.names.value)?;
                set(b + 2, Value::FALSE);
                set(a, value);
            }
            Op::AsyncIteratorClose | Op::AsyncIteratorAbandon => {
                if get(b + 2) != Value::FALSE {
                    set(a, Value::EMPTY);
                    return Ok(false);
                }
                set(b + 2, Value::TRUE);
                let result = match self.get_method(get(b), self.names.return_) {
                    Ok(None) => Ok(Value::EMPTY),
                    Ok(Some(method)) => self.call(method, get(b), &[]),
                    Err(Throw) => Err(Throw),
                };
                let result = match result {
                    Err(Throw) if op == Op::AsyncIteratorAbandon => {
                        self.take_exception()?;
                        Value::EMPTY
                    }
                    result => result?,
                };
                set(a, result);
            }
            Op::CheckIteratorResult => {
                self.check_iterator_result(get(a))?;
            }
            _ => unreachable!("{op:?} is not one of these"),
        }
        Ok(false)
    }

    fn throw_no_throw_method(&mut self) -> Throw {
        let message = "the iterator of `yield*` has no `throw` method";
        self.throw(ErrorKind::TypeError, message)
    }

    pub(crate) fn check_iterator_result(&mut self, value: Value) -> Result<Gc<Object>> {
        value.downcast().ok_or_else(|| {
            let message = format!("{} is not an iterator result", describe(value));
            self.throw(ErrorKind::TypeError, message)
        })
    }

    /// <https://tc39.es/ecma262/#sec-getiterator>, with `async` as the kind.
    fn get_async_iterator(&mut self, value: Value) -> Result<Iterator> {
        if !crate::operators::is_nullish(value)
            && let Some(method) = self.get_method(value, self.symbols.async_iterator)?
        {
            return self.get_iterator_from(value, method);
        }
        let sync = self.get_iterator(value)?;
        let prototype = self.proto(Proto::AsyncFromSyncIterator);
        let structure = self.root_structure(Some(prototype));
        let kind = ObjectKind::AsyncFromSyncIterator(sync);
        let object = self.alloc(Object::new(structure, kind));
        let next = self.get(object, self.names.next)?;
        let object = Value::from_cell(object);
        Ok(Iterator { object, next })
    }

    pub(crate) fn install_generators(&mut self) {
        let methods: [(&str, u32, Builtin); 3] = [
            ("next", 1, |vm, this, args| {
                vm.resume_generator(this, Mode::Next, arg(args, 0))
            }),
            ("return", 1, |vm, this, args| {
                vm.resume_generator(this, Mode::Return, arg(args, 0))
            }),
            ("throw", 1, |vm, this, args| {
                vm.resume_generator(this, Mode::Throw, arg(args, 0))
            }),
        ];
        let async_methods: [(&str, u32, Builtin); 3] = [
            ("next", 1, |vm, this, args| {
                vm.enqueue(this, Mode::Next, arg(args, 0))
            }),
            ("return", 1, |vm, this, args| {
                vm.enqueue(this, Mode::Return, arg(args, 0))
            }),
            ("throw", 1, |vm, this, args| {
                vm.enqueue(this, Mode::Throw, arg(args, 0))
            }),
        ];
        let async_iterator = self.proto(Proto::AsyncIterator);
        let key = self.symbols.async_iterator;
        let return_this: Builtin = |_, this, _| Ok(this);
        let name = "[Symbol.asyncIterator]";
        self.define_method(
            async_iterator,
            key,
            name,
            0,
            return_this,
            Attributes::HIDDEN,
        );

        let base = self.realm.iterator_prototype;
        for (proto, base, methods, functions, name) in [
            (
                Proto::Generator,
                base,
                methods,
                Proto::GeneratorFunction,
                "Generator",
            ),
            (
                Proto::AsyncGenerator,
                async_iterator,
                async_methods,
                Proto::AsyncGeneratorFunction,
                "AsyncGenerator",
            ),
        ] {
            let prototype = self.proto(proto);
            self.set_prototype(prototype, Some(base));
            self.define_methods(prototype, &methods);
            self.define_tag(prototype, name);
            // The prototype of the functions has the one of the generators.
            let functions = self.proto(functions);
            let read_only = Attributes::CONFIGURABLE;
            let key: PropertyKey = self.names.prototype;
            self.define(functions, key, Value::from_cell(prototype), read_only);
            let key = self.names.constructor;
            self.define(prototype, key, Value::from_cell(functions), read_only);
        }
        for (proto, name, flow) in [
            (
                Proto::GeneratorFunction,
                "GeneratorFunction",
                Flow::Generator,
            ),
            (Proto::AsyncFunction, "AsyncFunction", Flow::Async),
            (
                Proto::AsyncGeneratorFunction,
                "AsyncGeneratorFunction",
                Flow::AsyncGenerator,
            ),
        ] {
            let prototype = self.proto(proto);
            self.set_prototype(prototype, Some(self.realm.function_prototype));
            self.define_tag(prototype, name);
            self.install_function_class(prototype, name, flow);
        }
    }
}
