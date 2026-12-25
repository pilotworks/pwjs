//! `Iterator` and its helpers: <https://tc39.es/ecma262/#sec-iterator-objects>

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

use pwjs_gc::{Gc, Trace, Tracer};

use crate::builtins::{Builtin, Result, arg};
use crate::cells::{Accessor, JsString};
use crate::convert::to_boolean;
use crate::error::{ErrorKind, Pending, Throw};
use crate::interpreter::describe;
use crate::iterators::Iterator;
use crate::numbers::MAX_SAFE_INTEGER;
use crate::object::{NativeFunction, Object, ObjectKind, is_callable};
use crate::property::{Attributes, PropertyKey};
use crate::rooted::RootedVec;
use crate::value::Value;
use crate::vm::{Proto, Vm};

/// An iterator made from another one by a method such as `map`.
pub(crate) struct IteratorHelper {
    underlying: Cell<Iterator>,
    state: Cell<State>,
    kind: HelperKind,
    counter: Cell<f64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    /// `next` has not been called yet.
    New,
    Suspended,
    Running,
    Done,
}

enum HelperKind {
    Map(Value),
    Filter(Value),
    Take(Cell<f64>),
    Drop(Cell<f64>),
    /// With the iterator that the last call returned.
    FlatMap(Value, Cell<Option<Iterator>>),
    /// The iterables that are left, with their methods, and the current iterator.
    Concat(RefCell<VecDeque<(Value, Value)>>, Cell<Option<Iterator>>),
}

// SAFETY: reports both values.
unsafe impl Trace for Iterator {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        [self.object, self.next].trace(tracer);
    }
}

// SAFETY: reports everything except for flags and numbers.
unsafe impl Trace for IteratorHelper {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.underlying.get().trace(tracer);
        match &self.kind {
            HelperKind::Map(function) | HelperKind::Filter(function) => function.trace(tracer),
            HelperKind::Take(_) | HelperKind::Drop(_) => {}
            HelperKind::FlatMap(function, inner) => {
                function.trace(tracer);
                inner.get().trace(tracer);
            }
            HelperKind::Concat(rest, inner) => {
                rest.borrow().iter().for_each(|entry| entry.trace(tracer));
                inner.get().trace(tracer);
            }
        }
    }
}

const METHODS: [(&str, u32, Builtin); 11] = [
    ("drop", 1, |vm, this, args| limit(vm, this, args, false)),
    ("every", 1, |vm, this, args| {
        test(vm, this, args, Test::Every)
    }),
    ("filter", 1, |vm, this, args| {
        with_function(vm, this, args, HelperKind::Filter)
    }),
    ("find", 1, |vm, this, args| test(vm, this, args, Test::Find)),
    ("flatMap", 1, |vm, this, args| {
        with_function(vm, this, args, |f| HelperKind::FlatMap(f, Cell::new(None)))
    }),
    ("forEach", 1, |vm, this, args| {
        test(vm, this, args, Test::ForEach)
    }),
    ("map", 1, |vm, this, args| {
        with_function(vm, this, args, HelperKind::Map)
    }),
    ("reduce", 1, reduce),
    ("some", 1, |vm, this, args| test(vm, this, args, Test::Some)),
    ("take", 1, |vm, this, args| limit(vm, this, args, true)),
    ("toArray", 0, to_array),
];

impl Vm {
    pub(crate) fn install_iterator_helpers(&mut self) {
        let base = self.realm.iterator_prototype;
        self.define_methods(base, &METHODS);
        let class = self.define_class("Iterator", 0, Box::new(constructor), base);
        self.define_methods(class, &[("concat", 0, concat), ("from", 1, from)]);

        // For compatibility with code that assigns these to objects that inherit them.
        let constructor_key = self.names.constructor;
        let tag = self.symbols.to_string_tag;
        let tag_value = self.new_string_from("Iterator");
        for (key, name, value) in [
            (constructor_key, "constructor", Value::from_cell(class)),
            (tag, "[Symbol.toStringTag]", tag_value),
        ] {
            self.define_weird_accessor(base, key, name, value);
        }

        for (proto, methods) in [
            (
                Proto::IteratorHelper,
                [
                    ("next", 0, helper_next as Builtin),
                    ("return", 0, helper_return),
                ],
            ),
            (
                Proto::WrappedIterator,
                [
                    ("next", 0, wrapped_next as Builtin),
                    ("return", 0, wrapped_return),
                ],
            ),
        ] {
            let prototype = self.proto(proto);
            self.set_prototype(prototype, Some(base));
            self.define_methods(prototype, &methods);
        }
        self.define_tag(self.proto(Proto::IteratorHelper), "Iterator Helper");
    }

    /// <https://tc39.es/ecma262/#sec-setterthatignoresprototypeproperties>
    fn define_weird_accessor(
        &mut self,
        home: Gc<Object>,
        key: PropertyKey,
        name: &str,
        value: Value,
    ) {
        // Nothing traces what a closure holds, so the value stays reachable as a property
        // of the getter with a key that scripts never see.
        let slot = self.new_private_name("value");
        let native = |vm: &mut Vm, name: String, length, call| {
            vm.new_native(NativeFunction {
                name,
                length,
                is_constructor: false,
                intrinsic: Cell::default(),
                call,
            })
        };
        let get = native(
            self,
            format!("get {name}"),
            0,
            Box::new(move |_, _, _| Ok(value)),
        );
        self.define(get, slot, value, Attributes::NONE);
        let set = native(
            self,
            format!("set {name}"),
            1,
            Box::new(move |vm, this, args| {
                let Some(object) = this.downcast::<Object>().filter(|this| *this != home) else {
                    let message = "this property cannot be set here";
                    return Err(vm.throw(ErrorKind::TypeError, message));
                };
                if vm.get_own_property(object, key)?.is_some() {
                    vm.set_value(this, key, arg(args, 0), true)?;
                } else {
                    vm.create_property(object, key, arg(args, 0))?;
                }
                Ok(Value::UNDEFINED)
            }),
        );
        let (get, set) = (Value::from_cell(get), Value::from_cell(set));
        let accessor = Value::from_cell(self.alloc(Accessor { get, set }));
        let attributes = Attributes::ACCESSOR | Attributes::CONFIGURABLE;
        self.define(home, key, accessor, attributes);
    }

    /// <https://tc39.es/ecma262/#sec-getiteratordirect>
    fn iterator_direct(&mut self, object: Gc<Object>) -> Result<Iterator> {
        let next = self.get(object, self.names.next)?;
        let object = Value::from_cell(object);
        Ok(Iterator { object, next })
    }

    /// Closes an iterator after an exception, which stays pending.
    pub(crate) fn close_after_throw(&mut self, iterator: Value) -> Result<()> {
        if let Some(Pending::Exception(exception, position)) = self.pending {
            self.pending = None;
            // The value is only in `Pending` otherwise, which `take` empties.
            let keep = RootedVec::new(self);
            keep.push(exception);
            self.abandon_iterator(iterator)?;
            self.pending = Some(Pending::Exception(exception, position));
        }
        Ok(())
    }

    /// Calls a function, and closes the iterator if that throws.
    fn call_or_close(&mut self, iterator: Iterator, function: Value, args: &[Value]) -> Result {
        let result = self.call(function, Value::UNDEFINED, args);
        if result.is_err() {
            self.close_after_throw(iterator.object)?;
        }
        result
    }

    fn new_helper(&mut self, underlying: Iterator, kind: HelperKind) -> Value {
        let helper = IteratorHelper {
            underlying: Cell::new(underlying),
            state: Cell::new(State::New),
            kind,
            counter: Cell::new(0.0),
        };
        let prototype = self.proto(Proto::IteratorHelper);
        let structure = self.root_structure(Some(prototype));
        let kind = ObjectKind::IteratorHelper(Box::new(helper));
        Value::from_cell(self.alloc(Object::new(structure, kind)))
    }

    /// <https://tc39.es/ecma262/#sec-getiteratorflattenable>
    fn get_flattenable(&mut self, value: Value, allow_strings: bool) -> Result<Iterator> {
        let is_string = value.downcast::<JsString>().is_some();
        if value.downcast::<Object>().is_none() && !(allow_strings && is_string) {
            let message = format!("{} is not iterable", describe(value));
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        let iterator = match self.get_method(value, self.symbols.iterator)? {
            Some(method) => self.call(method, value, &[])?,
            None => value,
        };
        match iterator.downcast::<Object>() {
            Some(object) => self.iterator_direct(object),
            None => {
                let message = format!("{} is not an iterator", describe(iterator));
                Err(self.throw(ErrorKind::TypeError, message))
            }
        }
    }
}

fn constructor(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let is_subclass = vm.native_new_target.is_some() && this.is_empty();
    if !is_subclass {
        let message = "`Iterator` is only for other classes to extend";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    let prototype = vm.instance_prototype(this, vm.realm.iterator_prototype)?;
    Ok(Value::from_cell(vm.new_object(Some(prototype))))
}

fn this_object(vm: &mut Vm, this: Value) -> Result<Gc<Object>> {
    match this.downcast() {
        Some(object) => Ok(object),
        None => {
            let message = format!("{} is not an iterator", describe(this));
            Err(vm.throw(ErrorKind::TypeError, message))
        }
    }
}

/// Checks the function that a method gets, and closes the iterator if it is not one.
fn check_function(vm: &mut Vm, this: Value, function: Value) -> Result<()> {
    if is_callable(function) {
        return Ok(());
    }
    let throw = vm.throw_not_callable(function);
    vm.close_after_throw(this)?;
    Err(throw)
}

fn with_function(
    vm: &mut Vm,
    this: Value,
    args: &[Value],
    kind: impl FnOnce(Value) -> HelperKind,
) -> Result {
    let object = this_object(vm, this)?;
    let function = arg(args, 0);
    check_function(vm, this, function)?;
    let underlying = vm.iterator_direct(object)?;
    Ok(vm.new_helper(underlying, kind(function)))
}

/// `take` and `drop`
fn limit(vm: &mut Vm, this: Value, args: &[Value], is_take: bool) -> Result {
    let object = this_object(vm, this)?;
    let limit = vm.to_number(arg(args, 0));
    let limit = match limit {
        Ok(limit)
            if (0.0..=MAX_SAFE_INTEGER).contains(&limit.trunc()) || limit == f64::INFINITY =>
        {
            limit.trunc()
        }
        Ok(_) => {
            let message = "the limit must be an integer that is not negative";
            let throw = vm.throw(ErrorKind::RangeError, message);
            vm.close_after_throw(this)?;
            return Err(throw);
        }
        Err(throw) => {
            vm.close_after_throw(this)?;
            return Err(throw);
        }
    };
    let underlying = vm.iterator_direct(object)?;
    let kind = if is_take {
        HelperKind::Take(Cell::new(limit))
    } else {
        HelperKind::Drop(Cell::new(limit))
    };
    Ok(vm.new_helper(underlying, kind))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Test {
    Every,
    Some,
    Find,
    ForEach,
}

/// The methods that call a function for each value until the result is known.
fn test(vm: &mut Vm, this: Value, args: &[Value], kind: Test) -> Result {
    let object = this_object(vm, this)?;
    let function = arg(args, 0);
    check_function(vm, this, function)?;
    let iterator = vm.iterator_direct(object)?;
    let mut counter = 0.0;
    while let Some(value) = vm.step(iterator)? {
        let args = [value, Value::from_f64(counter)];
        let result = to_boolean(vm.call_or_close(iterator, function, &args)?);
        let answer = match kind {
            Test::Every => (!result).then_some(Value::FALSE),
            Test::Some => result.then_some(Value::TRUE),
            Test::Find => result.then_some(value),
            Test::ForEach => None,
        };
        if let Some(answer) = answer {
            vm.close_iterator(iterator.object)?;
            return Ok(answer);
        }
        counter += 1.0;
    }
    Ok(match kind {
        Test::Every => Value::TRUE,
        Test::Some => Value::FALSE,
        Test::Find | Test::ForEach => Value::UNDEFINED,
    })
}

fn reduce(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = this_object(vm, this)?;
    let function = arg(args, 0);
    check_function(vm, this, function)?;
    let iterator = vm.iterator_direct(object)?;
    let mut counter = 0.0;
    let mut result = match args.get(1) {
        Some(initial) => *initial,
        None => {
            let Some(first) = vm.step(iterator)? else {
                let message = "cannot reduce an empty iterator without an initial value";
                return Err(vm.throw(ErrorKind::TypeError, message));
            };
            counter = 1.0;
            first
        }
    };
    while let Some(value) = vm.step(iterator)? {
        let args = [result, value, Value::from_f64(counter)];
        result = vm.call_or_close(iterator, function, &args)?;
        counter += 1.0;
    }
    Ok(result)
}

fn to_array(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = this_object(vm, this)?;
    let iterator = vm.iterator_direct(object)?;
    let array = vm.new_array(0);
    vm.append_all(array, iterator)?;
    Ok(Value::from_cell(array))
}

/// <https://tc39.es/ecma262/#sec-iterator.from>
fn from(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let iterator = vm.get_flattenable(arg(args, 0), true)?;
    let mut ancestor = iterator.object.downcast::<Object>();
    while let Some(object) = ancestor {
        if object == vm.realm.iterator_prototype {
            return Ok(iterator.object);
        }
        ancestor = vm.get_prototype_of(object)?;
    }
    let prototype = vm.proto(Proto::WrappedIterator);
    let structure = vm.root_structure(Some(prototype));
    let kind = ObjectKind::WrappedIterator(iterator);
    Ok(Value::from_cell(vm.alloc(Object::new(structure, kind))))
}

/// <https://tc39.es/ecma262/#sec-iterator.concat>
fn concat(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let methods = RootedVec::new(vm);
    for item in args {
        if item.downcast::<Object>().is_none() {
            let message = format!("{} is not iterable", describe(*item));
            return Err(vm.throw(ErrorKind::TypeError, message));
        }
        let Some(method) = vm.get_method(*item, vm.symbols.iterator)? else {
            let message = format!("{} is not iterable", describe(*item));
            return Err(vm.throw(ErrorKind::TypeError, message));
        };
        methods.push(method);
    }
    let pairs = args.iter().enumerate();
    let pairs = pairs.map(|(index, item)| (*item, methods.get(index)));
    let kind = HelperKind::Concat(RefCell::new(pairs.collect()), Cell::new(None));
    let none = Iterator {
        object: Value::UNDEFINED,
        next: Value::UNDEFINED,
    };
    Ok(vm.new_helper(none, kind))
}

fn wrapped(vm: &mut Vm, this: Value) -> Result<Iterator> {
    if let Some(object) = this.downcast::<Object>()
        && let ObjectKind::WrappedIterator(iterator) = object.kind
    {
        return Ok(iterator);
    }
    let message = "this method needs an iterator from `Iterator.from`";
    Err(vm.throw(ErrorKind::TypeError, message))
}

fn wrapped_next(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let iterator = wrapped(vm, this)?;
    vm.call(iterator.next, iterator.object, &[])
}

fn wrapped_return(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let iterator = wrapped(vm, this)?;
    match vm.get_method(iterator.object, vm.names.return_)? {
        Some(method) => vm.call(method, iterator.object, &[]),
        None => Ok(vm.iterator_result(None)),
    }
}

fn helper(object: &Gc<Object>) -> Option<&IteratorHelper> {
    match &object.kind {
        ObjectKind::IteratorHelper(helper) => Some(helper),
        _ => None,
    }
}

fn this_helper(vm: &mut Vm, this: Value) -> Result<Gc<Object>> {
    let object = this.downcast::<Object>();
    let object = object.filter(|object| helper(object).is_some());
    let Some(object) = object else {
        let message = "this method needs an iterator helper";
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    if helper(&object).is_some_and(|helper| helper.state.get() == State::Running) {
        let message = "the iterator is already running";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    Ok(object)
}

fn helper_next(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = this_helper(vm, this)?;
    let helper = helper(&object).expect("just checked");
    if helper.state.get() == State::Done {
        return Ok(vm.iterator_result(None));
    }
    helper.state.set(State::Running);
    let result = helper.advance(vm);
    let is_done = !matches!(result, Ok(Some(_)));
    helper.state.set(if is_done {
        State::Done
    } else {
        State::Suspended
    });
    result.map(|value| vm.iterator_result(value))
}

fn helper_return(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let object = this_helper(vm, this)?;
    let helper = helper(&object).expect("just checked");
    let state = helper.state.get();
    if state == State::Done {
        return Ok(vm.iterator_result(None));
    }
    // Before the first `next` the helper is not running yet, so this may be called again
    // from within.
    helper.state.set(if state == State::New {
        State::Done
    } else {
        State::Running
    });
    let result = helper.close(vm);
    helper.state.set(State::Done);
    result?;
    Ok(vm.iterator_result(None))
}

impl IteratorHelper {
    fn count(&self) -> Value {
        let count = self.counter.get();
        self.counter.set(count + 1.0);
        Value::from_f64(count)
    }

    /// Returns the next value, or `None` at the end.
    fn advance(&self, vm: &mut Vm) -> Result<Option<Value>> {
        let underlying = self.underlying.get();
        match &self.kind {
            HelperKind::Map(function) => {
                let Some(value) = vm.step(underlying)? else {
                    return Ok(None);
                };
                let args = [value, self.count()];
                vm.call_or_close(underlying, *function, &args).map(Some)
            }
            HelperKind::Filter(function) => {
                while let Some(value) = vm.step(underlying)? {
                    let args = [value, self.count()];
                    if to_boolean(vm.call_or_close(underlying, *function, &args)?) {
                        return Ok(Some(value));
                    }
                }
                Ok(None)
            }
            HelperKind::Take(left) => {
                if left.get() == 0.0 {
                    vm.close_iterator(underlying.object)?;
                    return Ok(None);
                }
                left.set(left.get() - 1.0);
                vm.step(underlying)
            }
            HelperKind::Drop(left) => {
                while left.get() > 0.0 {
                    left.set(left.get() - 1.0);
                    if !vm.skip_step(underlying)? {
                        return Ok(None);
                    }
                }
                vm.step(underlying)
            }
            HelperKind::FlatMap(function, inner) => loop {
                if let Some(iterator) = inner.get() {
                    match vm.step(iterator) {
                        Ok(Some(value)) => return Ok(Some(value)),
                        Ok(None) => inner.set(None),
                        Err(Throw) => {
                            vm.close_after_throw(underlying.object)?;
                            return Err(Throw);
                        }
                    }
                }
                let Some(value) = vm.step(underlying)? else {
                    return Ok(None);
                };
                let args = [value, self.count()];
                let mapped = vm.call_or_close(underlying, *function, &args)?;
                match vm.get_flattenable(mapped, false) {
                    Ok(iterator) => inner.set(Some(iterator)),
                    Err(Throw) => {
                        vm.close_after_throw(underlying.object)?;
                        return Err(Throw);
                    }
                }
            },
            HelperKind::Concat(rest, inner) => loop {
                if let Some(iterator) = inner.get() {
                    match vm.step(iterator)? {
                        Some(value) => return Ok(Some(value)),
                        None => inner.set(None),
                    }
                }
                let next = rest.borrow_mut().pop_front();
                let Some((iterable, method)) = next else {
                    return Ok(None);
                };
                inner.set(Some(vm.get_iterator_from(iterable, method)?));
            },
        }
    }

    /// Closes the iterators that are in use.
    fn close(&self, vm: &mut Vm) -> Result<()> {
        let underlying = self.underlying.get().object;
        match &self.kind {
            HelperKind::FlatMap(_, inner) => {
                if let Some(inner) = inner.get()
                    && let Err(Throw) = vm.close_iterator(inner.object)
                {
                    vm.close_after_throw(underlying)?;
                    return Err(Throw);
                }
                vm.close_iterator(underlying)
            }
            HelperKind::Concat(_, inner) => match inner.get() {
                Some(inner) => vm.close_iterator(inner.object),
                None => Ok(()),
            },
            _ => vm.close_iterator(underlying),
        }
    }
}
