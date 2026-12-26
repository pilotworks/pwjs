//! Error objects, stack traces and the `Error` classes:
//! <https://tc39.es/ecma262/#sec-error-objects>

use std::cell::RefCell;

use pwjs_gc::Gc;

use crate::builtins::{Builtin, Result, arg};
use crate::cells::{Accessor, JsString, Symbol};
use crate::code::Code;
use crate::error::{Error, ErrorKind, Pending, Throw};
use crate::object::{NativeCall, NativeFunction, Object, ObjectKind};
use crate::property::{Attributes, PropertyKey};
use crate::resources::construct_suppressed;
use crate::value::Value;
use crate::vm::{Proto, Vm};

/// The same limit as in V8.
const MAX_TRACE: usize = 10;

/// The parts of an error object that scripts cannot see. The `stack` property is
/// made from them once something asks for it, as most errors are only caught.
pub(crate) struct ErrorData {
    pub kind: ErrorKind,
    /// The name and message at the time the error was created.
    pub header: String,
    pub trace: RefCell<Vec<TraceEntry>>,
}

/// A function that was running.
#[derive(Clone, Copy)]
pub(crate) struct TraceEntry {
    pub code: Gc<Code>,
    /// The instruction it was at.
    pc: u32,
    /// Whether it was called by `new`.
    constructs: bool,
}

impl TraceEntry {
    pub(crate) fn position(&self) -> Option<(usize, usize)> {
        self.code.position(self.pc)
    }

    /// Describes the entry like V8, since many tools parse that.
    fn describe(&self) -> String {
        let (line, column) = self.position().unwrap_or((0, 0));
        let place = format!("{}:{line}:{column}", self.code.source_name());
        let new = if self.constructs { "new " } else { "" };
        match self.code.name.as_str() {
            "" if self.constructs => format!("new <anonymous> ({place})"),
            "" => place,
            name => format!("{new}{name} ({place})"),
        }
    }
}

impl ErrorData {
    pub fn stack(&self) -> String {
        let mut stack = self.header.clone();
        for entry in self.trace.borrow().iter() {
            stack += "\n    at ";
            stack += &entry.describe();
        }
        stack
    }
}

impl Vm {
    /// Returns the functions that are running, innermost first.
    fn trace(&self) -> Vec<TraceEntry> {
        let mut entries = Vec::new();
        let mut frame = self.top_frame;
        while let Some(current) = frame
            && entries.len() < MAX_TRACE
        {
            // SAFETY: `top_frame` and its callers are on the stack.
            unsafe {
                entries.push(TraceEntry {
                    code: current.code(),
                    pc: current.saved_pc(),
                    constructs: current.constructs(),
                });
                frame = current.caller();
            }
        }
        entries
    }

    /// Returns where the innermost JS function is.
    pub(crate) fn position(&self) -> Option<(usize, usize)> {
        // SAFETY: `top_frame` is on the stack.
        self.top_frame
            .and_then(|frame| unsafe { frame.code().position(frame.saved_pc()) })
    }

    /// Returns the prototype for errors of this kind.
    fn error_prototype(&self, kind: ErrorKind) -> Gc<Object> {
        if kind == ErrorKind::AggregateError {
            return self.proto(Proto::AggregateError);
        }
        let index = ErrorKind::CLASSES.iter().position(|class| *class == kind);
        self.realm.error_prototypes[index.expect("the kind has a class")]
    }

    /// Creates an error object. A message that is `undefined` is left out.
    pub(crate) fn new_error(
        &mut self,
        kind: ErrorKind,
        prototype: Gc<Object>,
        message: Value,
    ) -> Gc<Object> {
        let mut header = kind.name().to_owned();
        if let Some(message) = message.downcast::<crate::cells::JsString>()
            && !message.units().is_empty()
        {
            header = format!("{header}: {}", message.to_string_lossy());
        }
        let structure = self.root_structure(Some(prototype));
        let trace = RefCell::new(self.trace());
        let data = ErrorData {
            kind,
            header,
            trace,
        };
        let error = self.alloc(Object::new(structure, ObjectKind::Error(Box::new(data))));
        if !message.is_undefined() {
            // `stack` comes later, when it is needed.
            error.is_incomplete.set(false);
            let key = self.names.message;
            self.define(error, key, message, Attributes::HIDDEN);
            error.is_incomplete.set(true);
        }
        error
    }

    /// Creates the error for `Promise.any`.
    pub(crate) fn new_aggregate_error(&mut self, errors: Value) -> Value {
        let kind = ErrorKind::AggregateError;
        let error = self.new_error(kind, self.error_prototype(kind), Value::UNDEFINED);
        let key = self.key_from_str("errors");
        self.define(error, key, errors, Attributes::HIDDEN);
        Value::from_cell(error)
    }

    /// Throws a new error. The caller returns the result to the interpreter.
    #[cold]
    pub(crate) fn throw(&mut self, kind: ErrorKind, message: impl Into<String>) -> Throw {
        let message = message.into();
        if kind == ErrorKind::Unsupported {
            let error = Error::new(kind, message, self.position());
            self.pending = Some(Pending::Fatal(error));
            return Throw;
        }
        let message = self.new_string_from(&message);
        let error = self.new_error(kind, self.error_prototype(kind), message);
        self.throw_value(Value::from_cell(error))
    }

    /// Throws any value.
    #[cold]
    pub(crate) fn throw_value(&mut self, value: Value) -> Throw {
        self.pending = Some(Pending::Exception(value, self.position()));
        Throw
    }

    /// Describes what a script threw for the host. This can run JS once more, to
    /// convert values to strings.
    pub(crate) fn take_error(&mut self) -> Error {
        let (value, position) = match self.pending.take() {
            Some(Pending::Exception(value, position)) => (value, position),
            Some(Pending::Fatal(error)) => return error,
            None => unreachable!("a throw sets what is pending"),
        };
        let object = value.downcast::<Object>();
        let is_error = |object: &Gc<Object>| {
            let mut current = Some(*object);
            while let Some(object) = current {
                if object == self.realm.error_prototypes[0] {
                    return true;
                }
                current = object.prototype();
            }
            false
        };
        let Some(object) = object.filter(is_error) else {
            let text = self.describe(value);
            return Error::new(ErrorKind::Exception, text, position);
        };
        let (mut kind, mut position, mut stack) = (ErrorKind::Error, position, None);
        if let ObjectKind::Error(data) = &object.kind {
            kind = data.kind;
            stack = Some(data.stack());
            let first = data.trace.borrow().first().and_then(TraceEntry::position);
            position = first.or(position);
        }
        let keys = [self.names.name, self.names.message];
        let [name, message] = keys.map(|key| match self.get(object, key) {
            Ok(value) if value.is_undefined() => String::new(),
            Ok(value) => self.describe(value),
            Err(Throw) => String::new(),
        });
        self.pending = None;
        Error {
            kind,
            name,
            message,
            position,
            stack,
        }
    }

    /// Converts any value to a string, even if that throws.
    fn describe(&mut self, value: Value) -> String {
        if let Some(symbol) = value.downcast::<Symbol>() {
            return String::from_utf16_lossy(&symbol.descriptive_string());
        }
        let mut units = Vec::new();
        match self.append_string(value, &mut units) {
            Ok(()) => String::from_utf16_lossy(&units),
            Err(Throw) => {
                self.pending = None;
                "an object".to_owned()
            }
        }
    }

    /// <https://tc39.es/proposal-error-stack-accessor/#sec-error.prototype.stack>
    fn install_error_stack(&mut self) {
        let native = |vm: &mut Self, name: &str, length, call: NativeCall| {
            let function = vm.new_native(NativeFunction {
                name: name.to_owned(),
                length,
                is_constructor: false,
                intrinsic: Default::default(),
                call,
            });
            Value::from_cell(function)
        };
        let get = native(
            self,
            "get stack",
            0,
            Box::new(|vm, this, _| {
                let Some(object) = this.downcast::<Object>() else {
                    let message = "`stack` needs an object";
                    return Err(vm.throw(ErrorKind::TypeError, message));
                };
                Ok(match &object.kind {
                    ObjectKind::Error(data) => vm.new_string_from(&data.stack()),
                    _ => Value::UNDEFINED,
                })
            }),
        );
        let home = self.realm.error_prototypes[0];
        let set = native(
            self,
            "set stack",
            1,
            Box::new(move |vm, this, args| {
                let value = arg(args, 0);
                if this.downcast::<Object>().is_none() || value.downcast::<JsString>().is_none() {
                    let message = "`stack` needs an object and a string";
                    return Err(vm.throw(ErrorKind::TypeError, message));
                }
                vm.set_except_on(home, this, vm.names.stack, value)
            }),
        );
        let accessor = Value::from_cell(self.alloc(Accessor { get, set }));
        let attributes = Attributes::ACCESSOR | Attributes::CONFIGURABLE;
        self.define(home, self.names.stack, accessor, attributes);
    }

    pub(crate) fn install_errors(&mut self) {
        let methods: [(&str, u32, Builtin); 1] = [("toString", 0, error_to_string)];
        self.define_methods(self.realm.error_prototypes[0], &methods);
        self.install_error_stack();
        let mut base = None;
        for (kind, prototype) in ErrorKind::CLASSES
            .into_iter()
            .zip(self.realm.error_prototypes)
        {
            let call =
                move |vm: &mut Self, this: Value, args: &[Value]| construct(vm, this, kind, args);
            let class = self.define_class(kind.name(), 1, Box::new(call), prototype);
            for (key, text) in [(self.names.name, kind.name()), (self.names.message, "")] {
                let value = self.new_string_from(text);
                self.define(prototype, key, value, Attributes::HIDDEN);
            }
            // The other classes extend `Error`.
            match base {
                Some(_) => {
                    self.set_prototype(class, base);
                }
                None => {
                    let methods: [(&str, u32, Builtin); 2] = [
                        ("captureStackTrace", 2, capture_stack_trace),
                        ("isError", 1, is_error),
                    ];
                    self.define_methods(class, &methods);
                    base = Some(class);
                }
            }
        }
        let classes: [(Proto, &str, u32, NativeCall); 2] = [
            (
                Proto::AggregateError,
                "AggregateError",
                2,
                Box::new(construct_aggregate),
            ),
            (
                Proto::SuppressedError,
                "SuppressedError",
                3,
                Box::new(construct_suppressed),
            ),
        ];
        for (prototype, name, length, call) in classes {
            let prototype = self.proto(prototype);
            self.set_prototype(prototype, Some(self.realm.error_prototypes[0]));
            let class = self.define_class(name, length, call, prototype);
            self.set_prototype(class, base);
            for (key, text) in [(self.names.name, name), (self.names.message, "")] {
                let value = self.new_string_from(text);
                self.define(prototype, key, value, Attributes::HIDDEN);
            }
        }
    }
}

/// <https://tc39.es/ecma262/#sec-error.iserror>
fn is_error(_: &mut Vm, _: Value, args: &[Value]) -> Result {
    let object = arg(args, 0).downcast::<Object>();
    let is_error = object.is_some_and(|object| matches!(object.kind, ObjectKind::Error(_)));
    Ok(Value::from_bool(is_error))
}

/// <https://tc39.es/ecma262/#sec-error-message>
fn construct(vm: &mut Vm, this: Value, kind: ErrorKind, args: &[Value]) -> Result {
    let prototype = vm.instance_prototype(this, vm.error_prototype(kind))?;
    let mut message = arg(args, 0);
    if !message.is_undefined() {
        message = to_string_value(vm, message)?;
    }
    let error = vm.new_error(kind, prototype, message);
    if let Some(options) = arg(args, 1).downcast::<Object>() {
        let key = vm.names.cause;
        let options_value = Value::from_cell(options);
        if let Some(cause) = vm.get_if_present(options, key, options_value)? {
            vm.define(error, key, cause, Attributes::HIDDEN);
        }
    }
    Ok(Value::from_cell(error))
}

/// <https://tc39.es/ecma262/#sec-aggregate-error>
fn construct_aggregate(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let kind = ErrorKind::AggregateError;
    let error = construct(vm, this, kind, args.get(1..).unwrap_or(&[]))?;
    let object = error.downcast::<Object>().expect("this is an error");
    let errors = vm.new_array(0);
    let iterator = vm.get_iterator(arg(args, 0))?;
    vm.append_all(errors, iterator)?;
    let key = vm.key_from_str("errors");
    let errors = Value::from_cell(errors);
    vm.define(object, key, errors, Attributes::HIDDEN);
    Ok(error)
}

pub(crate) fn to_string_value(vm: &mut Vm, value: Value) -> Result {
    let mut units = Vec::new();
    vm.append_string(value, &mut units)?;
    Ok(vm.new_string(units))
}

/// <https://tc39.es/ecma262/#sec-error.prototype.tostring>
fn error_to_string(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let Some(object) = this.downcast::<Object>() else {
        let message = "Error.prototype.toString needs an object";
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    let name = string_field(vm, object, vm.names.name, "Error")?;
    let message = string_field(vm, object, vm.names.message, "")?;
    if name.is_empty() || message.is_empty() {
        return Ok(vm.new_string([name, message].concat()));
    }
    let separator: Vec<u16> = ": ".encode_utf16().collect();
    Ok(vm.new_string([name, separator, message].concat()))
}

/// Reads a property as a string, with a default for `undefined`.
fn string_field(
    vm: &mut Vm,
    object: Gc<Object>,
    key: PropertyKey,
    default: &str,
) -> Result<Vec<u16>> {
    let value = vm.get(object, key)?;
    let mut units = Vec::new();
    if value.is_undefined() {
        units.extend(default.encode_utf16());
    } else {
        vm.append_string(value, &mut units)?;
    }
    Ok(units)
}

/// Not in the spec, but widely used. Gives any object a `stack` property.
fn capture_stack_trace(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let Some(object) = arg(args, 0).downcast::<Object>() else {
        let message = "Error.captureStackTrace needs an object";
        return Err(vm.throw(ErrorKind::TypeError, message));
    };
    let mut header = Vec::new();
    vm.append_string(Value::from_cell(object), &mut header)?;
    let data = ErrorData {
        kind: ErrorKind::Error,
        header: String::from_utf16_lossy(&header),
        trace: RefCell::new(vm.trace()),
    };
    let stack = vm.new_string_from(&data.stack());
    vm.define(object, vm.names.stack, stack, Attributes::HIDDEN);
    Ok(Value::UNDEFINED)
}
