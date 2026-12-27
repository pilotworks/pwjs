//! Objects and classes that the host defines, see `docs/host-objects.md`.

use std::any::Any;
use std::borrow::Cow;
use std::cell::{Cell, OnceCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::{Rc, Weak};

use pwjs_gc::{Gc, Trace};

use crate::cells::Accessor;
use crate::error::{ErrorKind, Throw};
use crate::host::{Context, Exception, HostObject, HostResult, HostSymbol, HostValue};
use crate::object::{NativeCall, NativeFunction, Object, ObjectKind};
use crate::property::{Attributes, Descriptor, PropertyKey};
use crate::value::Value;
use crate::vm::Vm;

/// Data of the host that an object can carry, see [`Context::new_instance`].
///
/// It should refer to JS objects with [`WeakObject`]s, and report them in `trace` to keep them
/// alive. One that is not reported becomes empty once nothing else needs its object.
///
/// `trace` and `drop` run during garbage collection, so they must not wait for anything. A
/// panic in one of them goes on once the engine returns to the host.
pub trait HostData: Any {
    /// Reports the objects that have to live as long as the one with this data. Runs in every
    /// collection, so the data can change at any time.
    fn trace(&self, _tracer: &mut Tracer<'_, '_>) {}
}

/// Marks the objects that [`HostData`] refers to.
pub struct Tracer<'t, 'h> {
    tracer: &'t mut pwjs_gc::Tracer<'h>,
    vm: &'t Rc<()>,
}

impl Tracer<'_, '_> {
    /// Keeps the object alive.
    ///
    /// # Panics
    ///
    /// If the object belongs to another runtime.
    pub fn mark(&mut self, object: &WeakObject) {
        assert!(Rc::ptr_eq(&object.vm, self.vm), "{OTHER_RUNTIME}");
        if let Some(object) = object.target.get() {
            self.tracer.mark(object.into());
        }
    }
}

const OTHER_RUNTIME: &str = "the object belongs to another runtime";

/// Refers to an object without keeping it alive. Becomes empty when the object goes away.
#[derive(Clone)]
pub struct WeakObject {
    /// The collector clears this before it frees the object.
    target: Rc<Cell<Option<Gc<Object>>>>,
    vm: Rc<()>,
}

impl WeakObject {
    /// Whether both refer to the same object, which still exists.
    pub fn is_same(&self, other: &Self) -> bool {
        self.target.get().is_some() && self.target.get() == other.target.get()
    }

    /// Whether the object is gone.
    pub fn is_empty(&self) -> bool {
        self.target.get().is_none()
    }
}

impl std::fmt::Debug for WeakObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WeakObject")
            .field("is_empty", &self.is_empty())
            .finish_non_exhaustive()
    }
}

/// The targets of all [`WeakObject`]s.
#[derive(Default)]
pub(crate) struct WeakObjects(Vec<Weak<Cell<Option<Gc<Object>>>>>);

impl WeakObjects {
    pub fn clear_dead(&mut self, tracer: &pwjs_gc::Tracer<'_>) {
        self.0.retain(|target| {
            let Some(target) = target.upgrade() else {
                return false;
            };
            let is_alive = target
                .get()
                .is_some_and(|object| tracer.is_marked(object.into()));
            if !is_alive {
                target.set(None);
            }
            is_alive
        });
    }
}

type Panic = Box<dyn Any + Send>;

thread_local! {
    /// The first panic of the host during the current collection. The heap is not in order
    /// before the end of it.
    static PANIC: Cell<Option<Panic>> = const { Cell::new(None) };
}

fn hold_panic(f: impl FnOnce()) {
    if let Err(panic) = catch_unwind(AssertUnwindSafe(f)) {
        let first = PANIC.take().unwrap_or(panic);
        PANIC.set(Some(first));
    }
}

pub(crate) fn take_panic() -> Option<Panic> {
    PANIC.take()
}

/// What an object keeps for the host.
pub(crate) struct HostCell {
    /// Only `None` while this is dropped.
    data: Option<Rc<dyn HostData>>,
    vm: Rc<()>,
}

impl HostCell {
    pub fn bytes(&self) -> usize {
        self.data.as_deref().map_or(0, size_of_val)
    }
}

// SAFETY: the data has no other way to refer to cells than `WeakObject`, which does not need
// to be reported.
unsafe impl Trace for HostCell {
    fn trace(&self, tracer: &mut pwjs_gc::Tracer<'_>) {
        let vm = &self.vm;
        if let Some(data) = &self.data {
            hold_panic(|| data.trace(&mut Tracer { tracer, vm }));
        }
    }
}

impl Drop for HostCell {
    fn drop(&mut self) {
        let data = self.data.take();
        hold_panic(|| drop(data));
    }
}

/// A symbol that has a meaning for the language, such as `Symbol.iterator`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WellKnownSymbol {
    AsyncIterator,
    HasInstance,
    Iterator,
    ToPrimitive,
    ToStringTag,
    Unscopables,
}

/// The key of a property.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum HostKey<'a> {
    Name(Cow<'a, str>),
    /// A name that can have lone surrogates.
    Utf16(Cow<'a, [u16]>),
    Symbol(HostSymbol),
    WellKnown(WellKnownSymbol),
}

impl<'a> From<&'a str> for HostKey<'a> {
    fn from(name: &'a str) -> Self {
        Self::Name(name.into())
    }
}

impl<'a> From<&'a String> for HostKey<'a> {
    fn from(name: &'a String) -> Self {
        Self::Name(name.into())
    }
}

impl From<String> for HostKey<'_> {
    fn from(name: String) -> Self {
        Self::Name(name.into())
    }
}

impl<'a> From<&'a [u16]> for HostKey<'a> {
    fn from(name: &'a [u16]) -> Self {
        Self::Utf16(name.into())
    }
}

impl From<Vec<u16>> for HostKey<'_> {
    fn from(name: Vec<u16>) -> Self {
        Self::Utf16(name.into())
    }
}

impl From<HostSymbol> for HostKey<'_> {
    fn from(symbol: HostSymbol) -> Self {
        Self::Symbol(symbol)
    }
}

impl From<&HostSymbol> for HostKey<'_> {
    fn from(symbol: &HostSymbol) -> Self {
        Self::Symbol(symbol.clone())
    }
}

impl From<WellKnownSymbol> for HostKey<'_> {
    fn from(symbol: WellKnownSymbol) -> Self {
        Self::WellKnown(symbol)
    }
}

impl HostKey<'_> {
    fn into_owned(self) -> HostKey<'static> {
        match self {
            Self::Name(name) => HostKey::Name(name.into_owned().into()),
            Self::Utf16(name) => HostKey::Utf16(name.into_owned().into()),
            Self::Symbol(symbol) => HostKey::Symbol(symbol),
            Self::WellKnown(symbol) => HostKey::WellKnown(symbol),
        }
    }
}

/// What scripts can do with a property. By default nothing but reading it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PropertyFlags {
    pub writable: bool,
    pub enumerable: bool,
    pub configurable: bool,
}

/// What the constructor of a class was called for.
#[derive(Debug, Clone)]
pub struct NewTarget {
    target: HostObject,
    class: HostObject,
}

impl NewTarget {
    /// Returns `new.target`: the class itself, or one that extends it.
    pub fn target(&self) -> &HostObject {
        &self.target
    }

    /// Returns the class whose constructor this is.
    pub fn class(&self) -> &HostObject {
        &self.class
    }
}

type HostCall = Box<dyn Fn(&mut Context<'_>, &HostValue, &[HostValue]) -> HostResult>;
type HostConstructor =
    Box<dyn Fn(&mut Context<'_>, &NewTarget, &[HostValue]) -> HostResult<HostObject>>;

enum Member {
    Method(u32, HostCall),
    Accessor(HostCall, Option<HostCall>),
    Constant(HostValue),
}

/// Describes a class for [`Context::new_class`].
#[must_use]
pub struct ClassBuilder {
    name: String,
    parent: Option<HostObject>,
    length: u32,
    constructor: Option<HostConstructor>,
    is_enumerable: bool,
    /// Whether each member belongs to the class itself instead of its instances.
    members: Vec<(HostKey<'static>, bool, Member)>,
}

impl ClassBuilder {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            parent: None,
            length: 0,
            constructor: None,
            is_enumerable: false,
            members: Vec::new(),
        }
    }

    /// Inherits from another class of the host or of a script. Its constructor does not run
    /// by itself.
    pub fn extends(mut self, parent: &HostObject) -> Self {
        self.parent = Some(parent.clone());
        self
    }

    /// Lets scripts create objects with `new`, and extend the class. `call` usually returns
    /// the result of [`Context::construct_instance`]. `length` is the number of arguments
    /// that it needs.
    pub fn constructor(
        mut self,
        length: u32,
        call: impl Fn(&mut Context<'_>, &NewTarget, &[HostValue]) -> HostResult<HostObject> + 'static,
    ) -> Self {
        self.length = length;
        self.constructor = Some(Box::new(call));
        self
    }

    /// Makes `for...in` and `Object.keys` list the members, except those with a symbol, as
    /// for classes of the Web. Those of JS classes are not listed.
    pub fn enumerable(mut self) -> Self {
        self.is_enumerable = true;
        self
    }

    /// Adds a method, which gets `this` and the arguments.
    pub fn method<'k>(
        mut self,
        key: impl Into<HostKey<'k>>,
        length: u32,
        call: impl Fn(&mut Context<'_>, &HostValue, &[HostValue]) -> HostResult + 'static,
    ) -> Self {
        let member = Member::Method(length, Box::new(call));
        self.members.push((key.into().into_owned(), false, member));
        self
    }

    /// Adds a method of the class itself.
    pub fn static_method<'k>(
        mut self,
        key: impl Into<HostKey<'k>>,
        length: u32,
        call: impl Fn(&mut Context<'_>, &HostValue, &[HostValue]) -> HostResult + 'static,
    ) -> Self {
        let member = Member::Method(length, Box::new(call));
        self.members.push((key.into().into_owned(), true, member));
        self
    }

    /// Adds a property that scripts can only read. `get` gets `this`.
    pub fn getter<'k>(
        mut self,
        key: impl Into<HostKey<'k>>,
        get: impl Fn(&mut Context<'_>, &HostValue) -> HostResult + 'static,
    ) -> Self {
        let member = Member::Accessor(Box::new(move |cx, this, _| get(cx, this)), None);
        self.members.push((key.into().into_owned(), false, member));
        self
    }

    /// Adds a property with a getter and a setter, which gets `this` and the new value.
    pub fn accessor<'k>(
        mut self,
        key: impl Into<HostKey<'k>>,
        get: impl Fn(&mut Context<'_>, &HostValue) -> HostResult + 'static,
        set: impl Fn(&mut Context<'_>, &HostValue, &HostValue) -> HostResult<()> + 'static,
    ) -> Self {
        let get =
            Box::new(move |cx: &mut Context<'_>, this: &HostValue, _: &[HostValue]| get(cx, this));
        let set = move |cx: &mut Context<'_>, this: &HostValue, args: &[HostValue]| {
            set(cx, this, args.first().unwrap_or(&HostValue::Undefined))?;
            Ok(HostValue::Undefined)
        };
        let member = Member::Accessor(get, Some(Box::new(set)));
        self.members.push((key.into().into_owned(), false, member));
        self
    }

    /// Adds a value that never changes to both the class and its instances.
    pub fn constant<'k>(
        mut self,
        key: impl Into<HostKey<'k>>,
        value: impl Into<HostValue>,
    ) -> Self {
        let (key, value) = (key.into().into_owned(), value.into());
        for is_static in [false, true] {
            let member = Member::Constant(value.clone());
            self.members.push((key.clone(), is_static, member));
        }
        self
    }
}

/// Objects of the host
impl Context<'_> {
    /// Creates a function that calls `call` with `this` and its arguments. `length` is the
    /// number of arguments that it needs.
    pub fn new_method(
        &mut self,
        name: &str,
        length: u32,
        call: impl Fn(&mut Context<'_>, &HostValue, &[HostValue]) -> HostResult + 'static,
    ) -> HostObject {
        let function = self.vm.host_method(name.to_owned(), length, Box::new(call));
        self.vm.host_object(function)
    }

    /// Creates a class and returns its constructor. It is not a global variable yet, see
    /// [`Self::define`].
    ///
    /// Fails if the class to extend is not a constructor.
    pub fn new_class(&mut self, class: ClassBuilder) -> HostResult<HostObject> {
        let class = self.run(|vm| vm.host_class(class))?;
        Ok(expect_object(class))
    }

    /// Creates an instance of a class without calling its constructor.
    pub fn new_instance(
        &mut self,
        class: &HostObject,
        data: Rc<impl HostData>,
    ) -> HostResult<HostObject> {
        let instance = self.run(|vm| {
            let class = vm.unwrap_object(class);
            let default = vm.realm.object_prototype;
            let prototype = vm.prototype_from(Value::from_cell(class), default)?;
            Ok(vm.host_instance(prototype, data))
        })?;
        Ok(expect_object(instance))
    }

    /// Creates the object that a constructor returns. Its prototype comes from `new.target`,
    /// which can run a getter.
    pub fn construct_instance(
        &mut self,
        new_target: &NewTarget,
        data: Rc<impl HostData>,
    ) -> HostResult<HostObject> {
        let instance = self.run(|vm| {
            let class = Value::from_cell(vm.unwrap_object(&new_target.class));
            let default = vm.get_value(class, vm.names.prototype)?.downcast();
            let default = default.expect("the property of a class cannot change");
            let target = Value::from_cell(vm.unwrap_object(&new_target.target));
            let prototype = vm.prototype_from(target, default)?;
            Ok(vm.host_instance(prototype, data))
        })?;
        Ok(expect_object(instance))
    }

    /// Creates an object with data that belongs to no class.
    pub fn new_data_object(&mut self, data: Rc<impl HostData>) -> HostObject {
        let prototype = self.vm.realm.object_prototype;
        let object = self.vm.host_instance(prototype, data);
        self.vm.host_object(object)
    }

    /// Returns the data of an object, or `None` if it has none or data of another type.
    pub fn data<T: HostData>(&self, object: &HostObject) -> Option<Rc<T>> {
        match &self.vm.unwrap_object(object).kind {
            ObjectKind::Host(cell) => {
                let data: Rc<dyn Any> = cell.data.clone()?;
                data.downcast().ok()
            }
            _ => None,
        }
    }

    /// Like [`Self::data`], for `this` and arguments. The error is a `TypeError`.
    pub fn expect_data<T: HostData>(&self, value: &HostValue) -> HostResult<Rc<T>> {
        let data = match value {
            HostValue::Object(object) => self.data(object),
            _ => None,
        };
        data.ok_or_else(|| Exception::type_error("the value is not an object of the right class"))
    }

    pub fn downgrade(&mut self, object: &HostObject) -> WeakObject {
        let object = self.vm.unwrap_object(object);
        let target = Rc::new(Cell::new(Some(object)));
        self.vm.weak_objects.0.push(Rc::downgrade(&target));
        WeakObject {
            target,
            vm: self.vm.identity.clone(),
        }
    }

    /// Returns the object if it still exists.
    ///
    /// # Panics
    ///
    /// If the object belongs to another runtime.
    pub fn upgrade(&mut self, object: &WeakObject) -> Option<HostObject> {
        assert!(Rc::ptr_eq(&object.vm, &self.vm.identity), "{OTHER_RUNTIME}");
        let object = object.target.get()?;
        Some(self.vm.host_object(Value::from_cell(object)))
    }

    /// Creates or replaces a property like `Object.defineProperty`, without running setters.
    pub fn define<'k>(
        &mut self,
        object: &HostObject,
        key: impl Into<HostKey<'k>>,
        value: impl Into<HostValue>,
        flags: PropertyFlags,
    ) -> HostResult<()> {
        let (key, value) = (key.into(), value.into());
        self.run(|vm| {
            let object = vm.unwrap_object(object);
            let key = vm.host_key(&key);
            let descriptor = Descriptor {
                value: Some(vm.engine_value(&value)),
                writable: Some(flags.writable),
                enumerable: Some(flags.enumerable),
                configurable: Some(flags.configurable),
                ..Descriptor::default()
            };
            crate::builtins::define_or_throw(vm, object, key, descriptor)?;
            Ok(Value::UNDEFINED)
        })
        .map(drop)
    }
}

fn expect_object(value: HostValue) -> HostObject {
    match value {
        HostValue::Function(object) | HostValue::Object(object) => object,
        _ => unreachable!("the engine just created an object"),
    }
}

impl Vm {
    fn unwrap_object(&self, object: &HostObject) -> Gc<Object> {
        let object = self.unwrap(&object.handle).downcast();
        object.expect("the handle is one for an object")
    }

    pub(crate) fn host_key(&mut self, key: &HostKey<'_>) -> PropertyKey {
        match key {
            HostKey::Name(name) => self.key_from_str(name),
            HostKey::Utf16(name) => self.key(name),
            HostKey::Symbol(symbol) => {
                let symbol = self.unwrap(&symbol.handle).downcast();
                PropertyKey::Symbol(symbol.expect("the handle is one for a symbol"))
            }
            HostKey::WellKnown(symbol) => match symbol {
                WellKnownSymbol::AsyncIterator => self.symbols.async_iterator,
                WellKnownSymbol::HasInstance => self.symbols.has_instance,
                WellKnownSymbol::Iterator => self.symbols.iterator,
                WellKnownSymbol::ToPrimitive => self.symbols.to_primitive,
                WellKnownSymbol::ToStringTag => self.symbols.to_string_tag,
                WellKnownSymbol::Unscopables => self.symbols.unscopables,
            },
        }
    }

    fn host_instance(&mut self, prototype: Gc<Object>, data: Rc<dyn HostData>) -> Value {
        let structure = self.root_structure(Some(prototype));
        let cell = HostCell {
            data: Some(data),
            vm: self.identity.clone(),
        };
        Value::from_cell(self.alloc(Object::new(structure, ObjectKind::Host(cell))))
    }

    fn host_method(&mut self, name: String, length: u32, call: HostCall) -> Value {
        let function = self.new_native(NativeFunction {
            name,
            length,
            is_constructor: false,
            intrinsic: Cell::default(),
            call: Box::new(move |vm, this, args| {
                let this = vm.host_value(this);
                let args: Vec<_> = args.iter().map(|arg| vm.host_value(*arg)).collect();
                vm.finish_host_call(|cx| call(cx, &this, &args))
            }),
        });
        Value::from_cell(function)
    }

    fn host_class(&mut self, class: ClassBuilder) -> Result<Value, Throw> {
        let (mut function_parent, mut parent) = (
            self.realm.function_prototype,
            Some(self.realm.object_prototype),
        );
        if let Some(class) = &class.parent {
            function_parent = self.unwrap_object(class);
            let value = Value::from_cell(function_parent);
            if !function_parent.is_constructor() {
                return Err(self.throw_not_constructor(value));
            }
            let prototype = self.get_value(value, self.names.prototype)?;
            parent = prototype.downcast();
            if parent.is_none() && !prototype.is_null() {
                return Err(
                    self.throw(ErrorKind::TypeError, "the class to extend has no prototype")
                );
            }
        }
        // The function cannot keep itself alive, but it is while it runs.
        let own = Rc::new(OnceCell::new());
        let call = constructor_call(class.name.clone(), class.constructor, own.clone());
        let structure = self.root_structure(Some(function_parent));
        let function = NativeFunction {
            name: class.name,
            length: class.length,
            is_constructor: true,
            intrinsic: Cell::default(),
            call,
        };
        let function = self.alloc(Object::new(structure, ObjectKind::Native(function)));
        function.realm.set(self.realm.id);
        let handle = self.host_object(Value::from_cell(function));
        let weak = Context { vm: self }.downgrade(&handle);
        own.set(weak).expect("this is the only place that sets it");

        let prototype = self.new_object(parent);
        self.link_class(function, prototype);
        for (key, is_static, member) in class.members {
            let object = if is_static { function } else { prototype };
            let is_symbol = !matches!(key, HostKey::Name(_) | HostKey::Utf16(_));
            let is_enumerable = class.is_enumerable && !is_symbol;
            let enumerable = Attributes::when(is_enumerable, Attributes::ENUMERABLE);
            let key = self.host_key(&key);
            let name = match key {
                PropertyKey::Symbol(symbol) => {
                    format!("[{}]", symbol.description().unwrap_or_default())
                }
                key => key.to_string_lossy(),
            };
            let (value, attributes) = match member {
                Member::Method(length, call) => {
                    let method = self.host_method(name, length, call);
                    (method, Attributes::HIDDEN)
                }
                Member::Accessor(get, set) => {
                    let get = self.host_method(format!("get {name}"), 0, get);
                    let set = match set {
                        Some(set) => self.host_method(format!("set {name}"), 1, set),
                        None => Value::UNDEFINED,
                    };
                    let accessor = Value::from_cell(self.alloc(Accessor { get, set }));
                    (accessor, Attributes::ACCESSOR | Attributes::CONFIGURABLE)
                }
                Member::Constant(value) => (self.engine_value(&value), Attributes::NONE),
            };
            // Scripts have not seen the class yet, so that this cannot fail.
            self.define(object, key, value, attributes | enumerable);
        }
        Ok(Value::from_cell(function))
    }
}

fn constructor_call(
    name: String,
    constructor: Option<HostConstructor>,
    own: Rc<OnceCell<WeakObject>>,
) -> NativeCall {
    Box::new(move |vm, this, args| {
        let new_target = vm.take_new_target(this);
        if !this.is_empty() {
            return Err(vm.throw(ErrorKind::TypeError, format!("class `{name}` needs `new`")));
        }
        let Some(constructor) = &constructor else {
            return Err(vm.throw(
                ErrorKind::TypeError,
                format!("scripts cannot create a `{name}`"),
            ));
        };
        let class = own.get().and_then(|own| Context { vm }.upgrade(own));
        let class = class.expect("a function exists while it runs");
        let target = match new_target {
            Some(target) => vm.host_object(Value::from_cell(target)),
            None => class.clone(),
        };
        let args: Vec<_> = args.iter().map(|arg| vm.host_value(*arg)).collect();
        let new_target = NewTarget { target, class };
        vm.finish_host_call(|cx| constructor(cx, &new_target, &args).map(HostValue::Object))
    })
}
