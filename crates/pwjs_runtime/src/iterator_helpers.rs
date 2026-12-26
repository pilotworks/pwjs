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
use crate::operators::{is_nullish, same_value, strict_equals};
use crate::options::{get_option, options_object, type_error};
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
    /// Whether the last value was a partial chunk or window. The underlying iterator is at its
    /// end then.
    has_ended: Cell<bool>,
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
    Chunks(usize),
    /// The size, whether to return a shorter window at the end, and the last window.
    Windows(usize, bool, RefCell<VecDeque<Value>>),
    Zip(Zip),
}

/// The state of `Iterator.zip` and `zipKeyed`.
struct Zip {
    /// `None` for iterators that are at their end.
    iterators: RefCell<Vec<Option<Iterator>>>,
    mode: ZipMode,
    /// What to use after the end, only for `ZipMode::Longest`.
    padding: Vec<Value>,
    /// The keys of the results. `None` for arrays.
    keys: Option<Vec<PropertyKey>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ZipMode {
    Shortest,
    Longest,
    Strict,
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
            HelperKind::Chunks(_) => {}
            HelperKind::Windows(_, _, window) => {
                window.borrow().iter().for_each(|value| value.trace(tracer));
            }
            HelperKind::Zip(zip) => {
                let iterators = zip.iterators.borrow();
                iterators.iter().for_each(|iterator| iterator.trace(tracer));
                zip.padding.trace(tracer);
                zip.keys.trace(tracer);
            }
        }
    }
}

const METHODS: [(&str, u32, Builtin); 15] = [
    ("chunks", 1, chunks),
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
    ("includes", 1, includes),
    ("join", 1, join),
    ("map", 1, |vm, this, args| {
        with_function(vm, this, args, HelperKind::Map)
    }),
    ("reduce", 1, reduce),
    ("some", 1, |vm, this, args| test(vm, this, args, Test::Some)),
    ("take", 1, |vm, this, args| limit(vm, this, args, true)),
    ("toArray", 0, to_array),
    ("windows", 1, windows),
];

impl Vm {
    pub(crate) fn install_iterator_helpers(&mut self) {
        let base = self.realm.iterator_prototype;
        self.define_methods(base, &METHODS);
        let class = self.define_class("Iterator", 0, Box::new(constructor), base);
        let methods: [(&str, u32, Builtin); 4] = [
            ("concat", 0, concat),
            ("from", 1, from),
            ("zip", 1, zip),
            ("zipKeyed", 1, zip_keyed),
        ];
        self.define_methods(class, &methods);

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
    pub(crate) fn set_except_on(
        &mut self,
        home: Gc<Object>,
        this: Value,
        key: PropertyKey,
        value: Value,
    ) -> Result {
        let Some(object) = this.downcast::<Object>().filter(|this| *this != home) else {
            let message = "this property cannot be set here";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        if self.get_own_property(object, key)?.is_some() {
            self.set_value(this, key, value, true)?;
        } else {
            self.create_property(object, key, value)?;
        }
        Ok(Value::UNDEFINED)
    }

    /// Defines a property whose setter does not change `home`.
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
            Box::new(move |vm, this, args| vm.set_except_on(home, this, key, arg(args, 0))),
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
            has_ended: Cell::new(false),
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

/// Throws after closing the iterator.
fn fail<T>(vm: &mut Vm, iterator: Value, kind: ErrorKind, message: &str) -> Result<T> {
    let throw = vm.throw(kind, message);
    vm.close_after_throw(iterator)?;
    Err(throw)
}

/// Checks the size of a chunk or window.
fn size(vm: &mut Vm, this: Value, size: Value) -> Result<usize> {
    let Some(size) = size.as_f64().filter(|size| size.fract() == 0.0) else {
        return fail(
            vm,
            this,
            ErrorKind::TypeError,
            "the size must be an integer",
        );
    };
    if !(1.0..=f64::from(u32::MAX)).contains(&size) {
        let message = "the size must be positive and less than 2 ** 32";
        return fail(vm, this, ErrorKind::RangeError, message);
    }
    Ok(size as usize)
}

/// <https://tc39.es/proposal-iterator-chunking/#sec-iterator.prototype.chunks>
fn chunks(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = this_object(vm, this)?;
    let size = size(vm, this, arg(args, 0))?;
    let underlying = vm.iterator_direct(object)?;
    Ok(vm.new_helper(underlying, HelperKind::Chunks(size)))
}

/// <https://tc39.es/proposal-iterator-chunking/#sec-iterator.prototype.windows>
fn windows(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = this_object(vm, this)?;
    let size = size(vm, this, arg(args, 0))?;
    let undersized = arg(args, 1);
    let allows_partial = match undersized.downcast::<JsString>() {
        _ if undersized.is_undefined() => false,
        Some(text) if text.to_string_lossy() == "only-full" => false,
        Some(text) if text.to_string_lossy() == "allow-partial" => true,
        _ => {
            let message = "the second argument must be `only-full` or `allow-partial`";
            return fail(vm, this, ErrorKind::TypeError, message);
        }
    };
    let underlying = vm.iterator_direct(object)?;
    let kind = HelperKind::Windows(size, allows_partial, RefCell::default());
    Ok(vm.new_helper(underlying, kind))
}

/// <https://tc39.es/proposal-iterator-includes/#sec-iterator.prototype.includes>
fn includes(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = this_object(vm, this)?;
    let (wanted, skipped) = (arg(args, 0), arg(args, 1));
    let mut skipped = if skipped.is_undefined() {
        0.0
    } else {
        match skipped.as_f64() {
            Some(n) if n.is_infinite() || n.fract() == 0.0 => n,
            _ => {
                let message = "the number of elements to skip must be an integer";
                return fail(vm, this, ErrorKind::TypeError, message);
            }
        }
    };
    if skipped < 0.0 || (skipped.is_finite() && skipped > MAX_SAFE_INTEGER) {
        let message = "the number of elements to skip is out of range";
        return fail(vm, this, ErrorKind::RangeError, message);
    }
    let iterator = vm.iterator_direct(object)?;
    while let Some(value) = vm.step(iterator)? {
        if skipped > 0.0 {
            skipped -= 1.0;
        } else if same_value(value, wanted) || strict_equals(value, wanted) {
            vm.close_iterator(iterator.object)?;
            return Ok(Value::TRUE);
        }
    }
    Ok(Value::FALSE)
}

/// <https://tc39.es/proposal-iterator-join/#sec-iterator.prototype.join>
fn join(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let object = this_object(vm, this)?;
    let separator = arg(args, 0);
    let separator = if separator.is_undefined() {
        vec![u16::from(b',')]
    } else {
        match vm.to_js_string(separator) {
            Ok(string) => string.units().to_vec(),
            Err(Throw) => {
                vm.close_after_throw(this)?;
                return Err(Throw);
            }
        }
    };
    let iterator = vm.iterator_direct(object)?;
    let mut out = Vec::new();
    let mut is_first = true;
    while let Some(value) = vm.step(iterator)? {
        if !std::mem::replace(&mut is_first, false) {
            out.extend_from_slice(&separator);
        }
        if !is_nullish(value) && vm.append_string(value, &mut out).is_err() {
            vm.close_after_throw(iterator.object)?;
            return Err(Throw);
        }
        vm.check_string_length(out.len())?;
    }
    Ok(vm.new_string(out))
}

/// Closes iterators because of an exception, the last one first.
/// <https://tc39.es/ecma262/#sec-iteratorcloseall>
fn close_all_after_throw(vm: &mut Vm, iterators: &RootedVec) -> Result<()> {
    for index in (0..iterators.len()).rev() {
        vm.close_after_throw(iterators.get(index))?;
    }
    Ok(())
}

/// Reads the options of `zip` and `zipKeyed`: the mode, and an object with the padding.
fn zip_options(vm: &mut Vm, args: &[Value]) -> Result<(Gc<Object>, ZipMode, Value)> {
    let Some(iterables) = arg(args, 0).downcast::<Object>() else {
        return type_error(vm, "the iterables must be in an object");
    };
    let options = options_object(vm, arg(args, 1))?;
    let mode = get_option(vm, options, "mode")?;
    let name = mode
        .downcast::<JsString>()
        .map(|mode| mode.to_string_lossy());
    let mode = match name.as_deref() {
        None if mode.is_undefined() => ZipMode::Shortest,
        Some("shortest") => ZipMode::Shortest,
        Some("longest") => ZipMode::Longest,
        Some("strict") => ZipMode::Strict,
        _ => return type_error(vm, "`mode` must be `shortest`, `longest` or `strict`"),
    };
    let mut padding = Value::UNDEFINED;
    if mode == ZipMode::Longest {
        padding = get_option(vm, options, "padding")?;
        if !padding.is_undefined() && padding.downcast::<Object>().is_none() {
            return type_error(vm, "`padding` must be an object");
        }
    }
    Ok((iterables, mode, padding))
}

/// The iterators of `zip` while it collects them, each with its `next` method.
struct Collected {
    objects: RootedVec,
    methods: RootedVec,
}

impl Collected {
    fn new(vm: &mut Vm) -> Self {
        Self {
            objects: RootedVec::new(vm),
            methods: RootedVec::new(vm),
        }
    }

    fn push(&self, iterator: Iterator) {
        self.objects.push(iterator.object);
        self.methods.push(iterator.next);
    }

    /// Closes all iterators if `result` is an exception.
    fn check<T>(&self, vm: &mut Vm, result: Result<T>) -> Result<T> {
        if result.is_err() {
            close_all_after_throw(vm, &self.objects)?;
        }
        result
    }

    fn finish(
        self,
        vm: &mut Vm,
        mode: ZipMode,
        padding: &RootedVec,
        keys: Option<&RootedVec<PropertyKey>>,
    ) -> Value {
        let (objects, methods) = (self.objects.values(), self.methods.values());
        let iterators = objects.iter().zip(methods.iter());
        let iterators = iterators.map(|(&object, &next)| Some(Iterator { object, next }));
        let zip = Zip {
            iterators: RefCell::new(iterators.collect()),
            mode,
            padding: padding.values().to_vec(),
            keys: keys.map(|keys| keys.values().to_vec()),
        };
        let none = Iterator {
            object: Value::UNDEFINED,
            next: Value::UNDEFINED,
        };
        // The lists above keep everything alive until the helper does.
        vm.new_helper(none, HelperKind::Zip(zip))
    }
}

/// <https://tc39.es/proposal-joint-iteration/#sec-iterator.zip>
fn zip(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let (iterables, mode, padding_option) = zip_options(vm, args)?;
    let iterators = Collected::new(vm);
    let input = vm.get_iterator(Value::from_cell(iterables))?;
    loop {
        let next = vm.step(input);
        let Some(next) = iterators.check(vm, next)? else {
            break;
        };
        match vm.get_flattenable(next, false) {
            Ok(iterator) => iterators.push(iterator),
            Err(Throw) => {
                close_all_after_throw(vm, &iterators.objects)?;
                vm.close_after_throw(input.object)?;
                return Err(Throw);
            }
        }
    }
    let count = iterators.objects.len();
    let padding = RootedVec::new(vm);
    if !padding_option.is_undefined() {
        let source = vm.get_iterator(padding_option);
        let source = iterators.check(vm, source)?;
        let mut is_done = false;
        while !is_done && padding.len() < count {
            let next = vm.step(source);
            match iterators.check(vm, next)? {
                Some(value) => padding.push(value),
                None => is_done = true,
            }
        }
        if !is_done {
            let closed = vm.close_iterator(source.object);
            iterators.check(vm, closed)?;
        }
    }
    (padding.len()..count).for_each(|_| padding.push(Value::UNDEFINED));
    Ok(iterators.finish(vm, mode, &padding, None))
}

/// <https://tc39.es/proposal-joint-iteration/#sec-iterator.zipkeyed>
fn zip_keyed(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let (iterables, mode, padding_option) = zip_options(vm, args)?;
    let iterators = Collected::new(vm);
    let keys = RootedVec::new(vm);
    let all_keys = vm.property_keys(iterables)?;
    for index in 0..all_keys.len() {
        let key = all_keys.get(index);
        let slot = vm.get_own_property(iterables, key);
        let slot = iterators.check(vm, slot)?;
        if !slot.is_some_and(|slot| slot.attributes.has(Attributes::ENUMERABLE)) {
            continue;
        }
        let value = vm.get(iterables, key);
        let value = iterators.check(vm, value)?;
        if value.is_undefined() {
            continue;
        }
        keys.push(key);
        let iterator = vm.get_flattenable(value, false);
        iterators.push(iterators.check(vm, iterator)?);
    }
    let padding = RootedVec::new(vm);
    for index in 0..keys.len() {
        let value = match padding_option.downcast::<Object>() {
            Some(option) => {
                let value = vm.get(option, keys.get(index));
                iterators.check(vm, value)?
            }
            None => Value::UNDEFINED,
        };
        padding.push(value);
    }
    Ok(iterators.finish(vm, mode, &padding, Some(&keys)))
}

impl Zip {
    /// The iterators to close.
    fn open(&self, vm: &mut Vm) -> RootedVec {
        let open = RootedVec::new(vm);
        let iterators = self.iterators.borrow();
        iterators
            .iter()
            .flatten()
            .for_each(|iterator| open.push(iterator.object));
        open
    }

    /// Closes all iterators but the one at `index`, which threw or ended.
    fn end(&self, vm: &mut Vm, index: usize, result: Result<()>) -> Result<Option<Value>> {
        self.iterators.borrow_mut()[index] = None;
        self.close(vm, result)?;
        Ok(None)
    }

    /// <https://tc39.es/ecma262/#sec-iteratorcloseall>
    fn close(&self, vm: &mut Vm, result: Result<()>) -> Result<()> {
        let open = self.open(vm);
        let mut result = result;
        for index in (0..open.len()).rev() {
            match result {
                Ok(()) => result = vm.close_iterator(open.get(index)),
                Err(Throw) => vm.close_after_throw(open.get(index))?,
            }
        }
        result
    }

    /// <https://tc39.es/proposal-joint-iteration/#sec-IteratorZip>
    fn advance(&self, vm: &mut Vm) -> Result<Option<Value>> {
        let count = self.iterators.borrow().len();
        if count == 0 {
            return Ok(None);
        }
        let results = RootedVec::new(vm);
        for index in 0..count {
            let iterator = self.iterators.borrow()[index];
            let Some(iterator) = iterator else {
                results.push(self.padding[index]);
                continue;
            };
            let next = match vm.step(iterator) {
                Ok(next) => next,
                Err(Throw) => return self.end(vm, index, Err(Throw)),
            };
            if let Some(value) = next {
                results.push(value);
                continue;
            }
            match self.mode {
                ZipMode::Shortest => return self.end(vm, index, Ok(())),
                ZipMode::Longest => {
                    self.iterators.borrow_mut()[index] = None;
                    if self.iterators.borrow().iter().all(Option::is_none) {
                        return Ok(None);
                    }
                    results.push(self.padding[index]);
                }
                ZipMode::Strict => return self.end_strictly(vm, index),
            }
        }
        let values = results.values();
        let Some(keys) = &self.keys else {
            let array = vm.new_array(0);
            for value in values.iter() {
                vm.append_element(array, Some(*value))?;
            }
            return Ok(Some(Value::from_cell(array)));
        };
        let object = vm.new_object(None);
        for (key, value) in keys.iter().zip(values.iter()) {
            vm.define(object, *key, *value, Attributes::DEFAULT);
        }
        Ok(Some(Value::from_cell(object)))
    }

    /// Checks that all iterators end together, after the one at `index` did.
    fn end_strictly(&self, vm: &mut Vm, index: usize) -> Result<Option<Value>> {
        let message = "the iterators do not have the same length";
        self.iterators.borrow_mut()[index] = None;
        if index != 0 {
            let throw = vm.throw(ErrorKind::TypeError, message);
            self.close(vm, Err(throw))?;
            return Ok(None);
        }
        let count = self.iterators.borrow().len();
        for other in 1..count {
            let iterator = self.iterators.borrow()[other].expect("only this mode ends them");
            match vm.skip_step(iterator) {
                Err(Throw) => return self.end(vm, other, Err(Throw)),
                Ok(false) => self.iterators.borrow_mut()[other] = None,
                Ok(true) => {
                    let throw = vm.throw(ErrorKind::TypeError, message);
                    self.close(vm, Err(throw))?;
                }
            }
        }
        Ok(None)
    }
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
        if self.has_ended.get() {
            return Ok(None);
        }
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
            HelperKind::Chunks(size) => {
                let chunk = vm.new_array(0);
                for _ in 0..*size {
                    let Some(value) = vm.step(underlying)? else {
                        self.has_ended.set(true);
                        break;
                    };
                    vm.append_element(chunk, Some(value))?;
                }
                let is_empty = vm.length_of(chunk)? == 0;
                Ok((!is_empty).then(|| Value::from_cell(chunk)))
            }
            HelperKind::Windows(size, allows_partial, window) => {
                if window.borrow().len() == *size {
                    window.borrow_mut().pop_front();
                    let Some(value) = vm.step(underlying)? else {
                        return Ok(None);
                    };
                    window.borrow_mut().push_back(value);
                } else {
                    while window.borrow().len() < *size {
                        let Some(value) = vm.step(underlying)? else {
                            let is_window = *allows_partial && !window.borrow().is_empty();
                            if !is_window {
                                return Ok(None);
                            }
                            self.has_ended.set(true);
                            break;
                        };
                        window.borrow_mut().push_back(value);
                    }
                }
                let array = vm.new_array(0);
                for index in 0..window.borrow().len() {
                    let value = window.borrow()[index];
                    vm.append_element(array, Some(value))?;
                }
                Ok(Some(Value::from_cell(array)))
            }
            HelperKind::Zip(zip) => zip.advance(vm),
        }
    }

    /// Closes the iterators that are in use.
    fn close(&self, vm: &mut Vm) -> Result<()> {
        if self.has_ended.get() {
            return Ok(());
        }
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
            HelperKind::Zip(zip) => zip.close(vm, Ok(())),
            _ => vm.close_iterator(underlying),
        }
    }
}
