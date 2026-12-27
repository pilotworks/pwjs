//! What programs that embed the engine work with: values that stay valid for as long as the
//! host keeps them, and a context to use them in.

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use pwjs_bytecode::{CodeBlock, compile_script};
use pwjs_gc::StackBase;
use pwjs_syntax::scope::analyze_scopes;
use pwjs_syntax::{Arena, parse_script, stack};

use crate::cells::{JsBigInt, JsString, Symbol};
use crate::code::Source;
use crate::convert::number_to_string;
use crate::error::{Error, ErrorKind, Pending, Throw};
use crate::evals::Failure;
use crate::host_objects::HostKey;
use crate::host_text::{Utf16, from_js_string};
use crate::object::{NativeFunction, Object};
use crate::property::Attributes;
use crate::rooted::RootedVec;
use crate::shared::SharedBuffer;
use crate::value::Value;
use crate::vm::{Proto, Vm};

/// A JS value for the host.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum HostValue {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    /// In base 10.
    BigInt(String),
    /// Strings that are valid Unicode, which nearly all are. [`Self::as_text`] also takes the
    /// others.
    String(String),
    /// Any other string.
    Utf16(Utf16),
    Symbol(HostSymbol),
    Function(HostObject),
    /// Any other object.
    Object(HostObject),
}

/// Keeps a value alive. Belongs to one [`Vm`].
#[derive(Clone)]
pub(crate) struct Handle {
    value: Rc<RootedVec>,
    vm: Rc<()>,
}

impl PartialEq for Handle {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.vm, &other.vm) && self.value.get(0) == other.value.get(0)
    }
}

/// An object that stays alive as long as this does. Two of them are equal if they stand for
/// the same object.
///
/// A host function that keeps an object from which scripts can reach the function keeps both
/// alive forever. [`WeakObject`](crate::WeakObject) avoids that.
#[derive(Clone, PartialEq)]
pub struct HostObject {
    pub(crate) handle: Handle,
    /// The name of a function when this was created.
    name: String,
}

impl HostObject {
    /// Returns the name of a function, which is empty if it has none. For other objects it
    /// is always empty.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Debug for HostObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Object")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// A symbol that stays alive as long as this does.
#[derive(Clone, PartialEq)]
pub struct HostSymbol {
    pub(crate) handle: Handle,
    description: Option<String>,
}

impl HostSymbol {
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }
}

impl fmt::Debug for HostSymbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Symbol").field(&self.description).finish()
    }
}

/// Prints strings as they are, and numbers the way JS converts them.
impl fmt::Display for HostValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Undefined => f.write_str("undefined"),
            Self::Null => f.write_str("null"),
            Self::Bool(b) => b.fmt(f),
            Self::Number(n) => f.write_str(&number_to_string(*n)),
            Self::BigInt(digits) | Self::String(digits) => f.write_str(digits),
            Self::Utf16(text) => text.fmt(f),
            Self::Symbol(symbol) => {
                write!(f, "Symbol({})", symbol.description().unwrap_or_default())
            }
            Self::Function(function) if function.name.is_empty() => f.write_str("[function]"),
            Self::Function(function) => write!(f, "[function {}]", function.name),
            Self::Object(_) => f.write_str("[object]"),
        }
    }
}

macro_rules! from {
    ($($type:ty => |$value:ident| $result:expr,)*) => {
        $(
            impl From<$type> for HostValue {
                fn from($value: $type) -> Self {
                    $result
                }
            }
        )*
    };
}

from! {
    bool => |value| Self::Bool(value),
    f64 => |value| Self::Number(value),
    i32 => |value| Self::Number(value.into()),
    u32 => |value| Self::Number(value.into()),
    &str => |value| Self::String(value.to_owned()),
    String => |value| Self::String(value),
    HostSymbol => |value| Self::Symbol(value),
    // The engine tells functions and other objects apart by itself.
    HostObject => |value| Self::Object(value),
    () => |_value| Self::Undefined,
}

/// Why an operation did not return a value.
#[derive(Debug, Clone, PartialEq)]
pub enum Exception {
    /// A script can catch this value.
    Value(HostValue),
    /// A new error object with this message.
    New(ErrorKind, String),
    /// No script can catch this.
    Fatal(Error),
}

impl Exception {
    pub fn type_error(message: impl Into<String>) -> Self {
        Self::New(ErrorKind::TypeError, message.into())
    }
}

/// Becomes an `Error` with this message.
impl From<String> for Exception {
    fn from(message: String) -> Self {
        Self::New(ErrorKind::Error, message)
    }
}

impl From<&str> for Exception {
    fn from(message: &str) -> Self {
        Self::from(message.to_owned())
    }
}

pub(crate) type HostResult<T = HostValue> = Result<T, Exception>;

/// Works with values. Host functions get one, and [`Vm::enter`] creates one.
pub struct Context<'v> {
    pub(crate) vm: &'v mut Vm,
}

impl Context<'_> {
    /// Returns the object with the global variables.
    pub fn global(&mut self) -> HostObject {
        let global = self.vm.realm.global_object;
        self.vm.host_object(Value::from_cell(global))
    }

    /// Creates another realm, which has its own global object and builtins, and returns that
    /// global object. Its function `eval` runs scripts there. Objects can move between
    /// realms freely.
    ///
    /// Scripts in other realms never become machine code, and a realm stays until the
    /// runtime is dropped.
    pub fn new_realm(&mut self) -> HostResult<HostObject> {
        let global = self.run(|vm| vm.create_realm().map(Value::from_cell))?;
        match global {
            HostValue::Object(global) => Ok(global),
            _ => unreachable!("the global object is an object"),
        }
    }

    pub fn new_object(&mut self) -> HostObject {
        let object = self.vm.new_object(Some(self.vm.realm.object_prototype));
        self.vm.host_object(Value::from_cell(object))
    }

    /// Returns the memory of a `SharedArrayBuffer`, which can go to another thread. Returns
    /// `None` for any other object.
    pub fn shared_buffer(&mut self, object: &HostObject) -> Option<SharedBuffer> {
        let object = self.vm.unwrap(&object.handle).downcast::<Object>()?;
        let memory = crate::buffers::buffer(&object)?.shared()?;
        Some(SharedBuffer(memory.clone()))
    }

    /// Creates a `SharedArrayBuffer` for memory of this or another runtime.
    ///
    /// As long as another runtime has an object for the same memory, running a script does not
    /// end while a call of `Atomics.waitAsync` without a timeout is waiting. Otherwise nothing
    /// could end that, so it does not count.
    pub fn new_shared_buffer(&mut self, buffer: &SharedBuffer) -> HostObject {
        let prototype = self.vm.proto(Proto::SharedArrayBuffer);
        let object = self.vm.shared_buffer(prototype, buffer.0.clone());
        self.vm.host_object(Value::from_cell(object))
    }

    pub fn new_array(&mut self, values: &[HostValue]) -> HostObject {
        let list = self.vm.engine_values(values);
        let array = self.vm.array_from(&list);
        self.vm.host_object(Value::from_cell(array))
    }

    /// Creates a function that calls `call` with its arguments. [`Self::new_method`] is for
    /// functions that need `this`.
    pub fn new_function(
        &mut self,
        name: &str,
        call: impl Fn(&mut Context<'_>, &[HostValue]) -> HostResult + 'static,
    ) -> HostObject {
        let function = self.vm.new_native(NativeFunction {
            name: name.to_owned(),
            length: 0,
            is_constructor: false,
            intrinsic: Cell::default(),
            call: Box::new(move |vm, _, args| {
                let args: Vec<_> = args.iter().map(|arg| vm.host_value(*arg)).collect();
                vm.finish_host_call(|cx| call(cx, &args))
            }),
        });
        self.vm.host_object(Value::from_cell(function))
    }

    /// Reads a property, which can run a getter.
    pub fn get<'k>(&mut self, object: &HostObject, key: impl Into<HostKey<'k>>) -> HostResult {
        let key = key.into();
        self.run(|vm| {
            let object = vm.unwrap(&object.handle);
            let key = vm.host_key(&key);
            vm.get_value(object, key)
        })
    }

    /// Assigns a property as strict code does, which can run a setter.
    pub fn set<'k>(
        &mut self,
        object: &HostObject,
        key: impl Into<HostKey<'k>>,
        value: impl Into<HostValue>,
    ) -> HostResult<()> {
        let (key, value) = (key.into(), value.into());
        self.run(|vm| {
            let object = vm.unwrap(&object.handle);
            let key = vm.host_key(&key);
            let value = vm.engine_value(&value);
            vm.set_value(object, key, value, true)?;
            Ok(Value::UNDEFINED)
        })
        .map(drop)
    }

    /// Calls a function with `this`.
    pub fn call(
        &mut self,
        function: &HostObject,
        this: impl Into<HostValue>,
        args: &[HostValue],
    ) -> HostResult {
        let this = this.into();
        self.run(|vm| {
            let function = vm.unwrap(&function.handle);
            let this = vm.engine_value(&this);
            let args = vm.engine_values(args);
            vm.call(function, this, &args.values())
        })
    }

    /// Calls a constructor like `new`.
    pub fn construct(&mut self, class: &HostObject, args: &[HostValue]) -> HostResult {
        self.run(|vm| {
            let class = vm.unwrap(&class.handle);
            let args = vm.engine_values(args);
            vm.construct(class, &args.values())
        })
    }

    /// Converts a value like `String(value)`, which can run methods of an object.
    pub fn to_string(&mut self, value: &HostValue) -> HostResult<String> {
        let value = self.run(|vm| {
            let value = vm.engine_value(value);
            if value.downcast::<Symbol>().is_some() {
                return Ok(value);
            }
            vm.to_string(value)
        })?;
        Ok(value.to_string())
    }

    /// Runs a script right now, also while another one is running, and returns its completion
    /// value. This is like a new `<script>` in a page: `let`, `const` and `class` at the top
    /// level are global, and `name` is in stack traces and what `import()` is relative to.
    ///
    /// Microtasks only run once the outermost script or [`Vm::enter`] ends.
    pub fn eval_script(&mut self, source: &str, name: &str) -> HostResult {
        self.run(|vm| {
            let arena = Arena::new();
            let compile = || -> Result<CodeBlock, Failure> {
                let program = parse_script(&arena, source)?;
                let scopes = analyze_scopes(&program)?;
                Ok(compile_script(&program, &scopes)?)
            };
            let code = compile().map_err(|failure| {
                let failure = failure.at(source, name);
                vm.throw_failure(failure)
            })?;
            debug_assert_eq!(code.verify(), Ok(()));
            vm.run_verified(code, Source::new(name, source))
        })
    }

    pub(crate) fn run(&mut self, f: impl FnOnce(&mut Vm) -> Result<Value, Throw>) -> HostResult {
        match f(self.vm) {
            Ok(value) => Ok(self.vm.host_value(value)),
            Err(Throw) => Err(match self.vm.pending.take() {
                Some(Pending::Exception(value, _)) => Exception::Value(self.vm.host_value(value)),
                Some(Pending::Fatal(error)) => Exception::Fatal(error),
                None => unreachable!("a throw sets what is pending"),
            }),
        }
    }
}

impl Vm {
    /// Lets the host work with values, and then runs all microtasks.
    pub fn enter<T>(
        &mut self,
        f: impl FnOnce(&mut Context<'_>) -> Result<T, Exception>,
    ) -> Result<T, Error> {
        self.run_with_jobs(|vm| {
            let result = f(&mut Context { vm });
            result.map_err(|exception| vm.throw_exception(exception))
        })
    }

    /// Runs `f` as the outermost code of the engine, and microtasks after it. Those run even
    /// if it fails, but not after errors that scripts cannot catch.
    pub(crate) fn run_with_jobs<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, Throw>,
    ) -> Result<T, Error> {
        // A panic can have left another one.
        self.switch_realm(0);
        self.run_outermost(|vm| {
            let result = f(vm);
            let failure = vm.pending.take();
            if let Some(Pending::Exception(value, _)) = failure {
                // Nothing else keeps it in the meantime.
                let keep = RootedVec::new(vm);
                keep.push(value);
                vm.run_jobs()?;
            } else if failure.is_none() {
                vm.run_jobs()?;
            }
            vm.pending = failure;
            result
        })
    }

    /// Prepares the native stack for the GC and the limit on recursion.
    pub(crate) fn run_outermost<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, Throw>,
    ) -> Result<T, Error> {
        let result = StackBase::enter(|base| {
            self.stack_base = Some(base);
            let result = stack::enter(|| f(self));
            let result = result.map_err(|Throw| self.take_error());
            self.stack_base = None;
            self.finish_interrupt(result.as_ref().err());
            result
        });
        if let Some(panic) = self.host_panic.take() {
            std::panic::resume_unwind(panic);
        }
        result
    }

    /// Runs code of the host that a script called.
    pub(crate) fn finish_host_call(
        &mut self,
        call: impl FnOnce(&mut Context<'_>) -> HostResult,
    ) -> Result<Value, Throw> {
        match call(&mut Context { vm: self }) {
            Ok(value) => Ok(self.engine_value(&value)),
            Err(exception) => Err(self.throw_exception(exception)),
        }
    }

    fn throw_exception(&mut self, exception: Exception) -> Throw {
        match exception {
            Exception::Value(value) => {
                let value = self.engine_value(&value);
                self.throw_value(value)
            }
            Exception::New(kind, message) => self.throw(kind, message),
            Exception::Fatal(error) => {
                self.pending = Some(Pending::Fatal(error));
                Throw
            }
        }
    }

    pub(crate) fn handle(&mut self, value: Value) -> Handle {
        let list = RootedVec::new(self);
        list.push(value);
        Handle {
            value: Rc::new(list),
            vm: self.identity.clone(),
        }
    }

    /// Panics if the handle is from another VM, whose objects may be gone.
    pub(crate) fn unwrap(&self, handle: &Handle) -> Value {
        assert!(
            Rc::ptr_eq(&handle.vm, &self.identity),
            "the value belongs to another runtime"
        );
        handle.value.get(0)
    }

    pub(crate) fn host_object(&mut self, value: Value) -> HostObject {
        let object = value.downcast::<Object>();
        let name = object.and_then(|object| object.function_name());
        HostObject {
            handle: self.handle(value),
            name: name.unwrap_or_default(),
        }
    }

    pub fn host_value(&mut self, value: Value) -> HostValue {
        if let Some(n) = value.as_f64() {
            HostValue::Number(n)
        } else if let Some(b) = value.as_bool() {
            HostValue::Bool(b)
        } else if value.is_undefined() {
            HostValue::Undefined
        } else if value.is_null() {
            HostValue::Null
        } else if let Some(string) = value.downcast::<JsString>() {
            from_js_string(&string)
        } else if let Some(bigint) = value.downcast::<JsBigInt>() {
            HostValue::BigInt(bigint.to_decimal())
        } else if let Some(symbol) = value.downcast::<Symbol>() {
            HostValue::Symbol(HostSymbol {
                handle: self.handle(value),
                description: symbol.description(),
            })
        } else {
            let object = self.host_object(value);
            if crate::object::is_callable(value) {
                HostValue::Function(object)
            } else {
                HostValue::Object(object)
            }
        }
    }

    pub(crate) fn engine_value(&mut self, value: &HostValue) -> Value {
        match value {
            HostValue::Undefined => Value::UNDEFINED,
            HostValue::Null => Value::NULL,
            HostValue::Bool(b) => Value::from_bool(*b),
            HostValue::Number(n) => Value::from_f64(*n),
            HostValue::String(text) => self.new_string_from(text),
            HostValue::Utf16(text) => self.new_string(text.units()),
            HostValue::BigInt(digits) => {
                let number = digits.parse().unwrap_or_default();
                Value::from_cell(self.alloc(JsBigInt(number)))
            }
            HostValue::Symbol(symbol) => self.unwrap(&symbol.handle),
            HostValue::Function(object) | HostValue::Object(object) => self.unwrap(&object.handle),
        }
    }

    fn engine_values(&mut self, values: &[HostValue]) -> RootedVec {
        let list = RootedVec::new(self);
        for value in values {
            list.push(self.engine_value(value));
        }
        list
    }

    /// Defines a global function that calls back into the host.
    pub fn define_function(
        &mut self,
        name: &str,
        call: impl Fn(&mut Context<'_>, &[HostValue]) -> HostResult + 'static,
    ) {
        let function = Context { vm: self }.new_function(name, call);
        let value = self.unwrap(&function.handle);
        let key = self.key_from_str(name);
        self.define(self.realm.global_object, key, value, Attributes::HIDDEN);
    }
}
