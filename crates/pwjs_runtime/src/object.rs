//! Objects and their internal methods:
//! <https://tc39.es/ecma262/#sec-ordinary-and-exotic-objects-behaviours>

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use pwjs_gc::Gc;
use pwjs_syntax::ast::{Flow, FunctionKind};
use pwjs_syntax::stack;

use crate::buffers::{ArrayBuffer, View};
use crate::cells::{Accessor, Environment, JsBigInt, JsString, KeyIterator, Symbol};
use crate::code::Code;
use crate::collections::{MapIterator, Table, WeakTable};
use crate::convert::to_boolean;
use crate::coroutines::Coroutine;
use crate::elements::{ElementsCell, ElementsMut};
use crate::error::{ErrorKind, Throw};
use crate::errors::ErrorData;
use crate::host_objects::HostCell;
use crate::intl::IntlObject;
use crate::iterator_helpers::IteratorHelper;
use crate::iterators::{ArrayIterator, Iterator, StringIterator};
use crate::jit::Intrinsic;
use crate::modules::{Module, Namespace};
use crate::operators::{is_nullish, same_value};
use crate::promises::PromiseData;
use crate::property::{Attributes, Descriptor, PropertyKey, Slot};
use crate::proxies::ProxyData;
use crate::regexps::{RegExpData, RegExpStringIterator};
use crate::resources::Resources;
use crate::rooted::RootedVec;
use crate::slots::{InlineSlots, Slots};
use crate::structure::Structure;
use crate::temporal::Temporal;
use crate::typed_arrays::{TypedArray, numeric_index};
use crate::value::Value;
use crate::vm::{Proto, Vm};
use crate::weak_refs::{Registry, WeakCell};

pub struct Object {
    pub(crate) structure: Cell<Gc<Structure>>,
    /// The values of the properties that the structure describes.
    pub(crate) slots: Slots,
    pub(crate) elements: ElementsCell,
    pub(crate) is_extensible: Cell<bool>,
    /// The structure of objects that have this one as their prototype.
    pub(crate) structure_for_children: Cell<Option<Gc<Structure>>>,
    /// Whether some properties still have to be created: `length`, `name` and
    /// `prototype` of a function, or `stack` of an error. Most of these are never
    /// needed.
    pub(crate) is_incomplete: Cell<bool>,
    /// The realm of a native function, a global object or a regular expression.
    pub(crate) realm: Cell<u16>,
    pub(crate) kind: ObjectKind,
}

/// The layout is fixed, as machine code looks into functions: a tag, and after it what
/// belongs to the variant.
#[repr(C, u8)]
pub(crate) enum ObjectKind {
    /// Has room for its first properties, where the other kinds keep what belongs to them.
    Ordinary(InlineSlots) = 0,
    Function(Function) = ObjectKind::FUNCTION,
    Native(NativeFunction),
    Bound(BoundFunction),
    Proxy(ProxyData),
    Closure(NativeClosure),
    Array(ArrayLength) = ObjectKind::ARRAY,
    Arguments(MappedArguments),
    Error(Box<ErrorData>),
    /// The object form of a string, number, boolean or symbol.
    Primitive(Value),
    ArrayIterator(ArrayIterator),
    StringIterator(StringIterator),
    Map(Box<Table>),
    Set(Box<Table>),
    MapIterator(MapIterator),
    WeakMap(Gc<WeakTable>),
    WeakSet(Gc<WeakTable>),
    /// The time in milliseconds since 1970, or NaN.
    Date(Cell<f64>),
    IteratorHelper(Box<IteratorHelper>),
    /// An iterator that does not inherit from `Iterator.prototype`.
    WrappedIterator(Iterator),
    /// The result of `JSON.rawJSON`.
    RawJson,
    /// Never visible to scripts.
    Module(Box<Module>),
    Namespace(Box<Namespace>),
    /// The source of a module, with the name of its kind.
    ModuleSource(Rc<str>),
    /// The number of the realm.
    ShadowRealm(u16),
    ArrayBuffer(Box<ArrayBuffer>),
    TypedArray(TypedArray),
    DataView(View),
    WeakRef(Gc<WeakCell>),
    FinalizationRegistry(Box<Registry>),
    Resources(Box<Resources>),
    Temporal(Box<Temporal>),
    #[cfg_attr(not(feature = "intl"), expect(dead_code))]
    Intl(Box<IntlObject>),
    Promise(PromiseData),
    RegExp(RegExpData),
    RegExpStringIterator(RegExpStringIterator),
    /// A generator, or what an async function keeps while it waits.
    Coroutine(Box<Coroutine>),
    AsyncFromSyncIterator(Iterator),
    /// Has data of the host.
    Host(HostCell),
    /// The global object. Its properties are in `Realm::globals`.
    Global,
}

impl ObjectKind {
    /// The tag of functions.
    pub const FUNCTION: u8 = 1;
    /// The tag of arrays.
    pub const ARRAY: u8 = 6;
    pub const fn ordinary() -> Self {
        Self::Ordinary(InlineSlots::new())
    }

    /// Where the contents of a variant start.
    pub const CONTENTS: usize = align_of::<Self>();
}

/// A function of the engine that keeps values, unlike [`NativeFunction`].
pub(crate) struct NativeClosure {
    pub name: &'static str,
    pub length: u32,
    pub values: Box<[Cell<Value>]>,
    pub call: ClosureCall,
}

/// Gets the values, `this` and the arguments.
pub(crate) type ClosureCall = fn(&mut Vm, &[Cell<Value>], Value, &[Value]) -> Result<Value, Throw>;

/// The `length` property of an array.
#[derive(Default)]
pub(crate) struct ArrayLength {
    pub value: Cell<u32>,
    pub is_read_only: Cell<bool>,
}

/// The `arguments` object of a sloppy function, whose elements are the parameters
/// themselves. Without such elements it works like an ordinary object.
#[derive(Default)]
pub(crate) struct MappedArguments {
    pub env: Option<Gc<Environment>>,
    /// The environment slot for each index that is still mapped, with its
    /// attributes. Those have no entry in `elements`.
    pub slots: RefCell<Vec<Option<(u32, Attributes)>>>,
}

impl MappedArguments {
    fn get(&self, index: u32) -> Option<(Gc<Environment>, usize, Attributes)> {
        let (slot, attributes) = self.slots.borrow().get(index as usize).copied()??;
        Some((self.env?, slot as usize, attributes))
    }

    fn unmap(&self, index: u32) {
        if let Some(slot) = self.slots.borrow_mut().get_mut(index as usize) {
            *slot = None;
        }
    }

    fn set_attributes(&self, index: u32, new: Attributes) {
        if let Some(Some((_, attributes))) = self.slots.borrow_mut().get_mut(index as usize) {
            *attributes = new;
        }
    }
}

/// The result of `Function.prototype.bind`.
pub(crate) struct BoundFunction {
    pub target: Gc<Object>,
    pub this: Value,
    pub args: Box<[Value]>,
    pub name: Value,
    pub length: Value,
}

/// A function written in JS.
pub(crate) struct Function {
    pub code: Gc<Code>,
    /// The environment it was created in. `None` at the top level.
    pub env: Option<Gc<Environment>>,
    /// Replaces the name in the code, for names only known at run time.
    pub name: Cell<Option<Value>>,
    /// The object that this is a method of, if the code uses `super`.
    pub home: Cell<Option<Gc<Object>>>,
    /// Only for the constructor of a class.
    pub class: Option<Box<ClassData>>,
}

/// What the constructor of a class does with each new instance.
#[derive(Default)]
pub(crate) struct ClassData {
    /// The function that creates the fields.
    pub initializer: Cell<Option<Gc<Object>>>,
    pub private_methods: RefCell<Vec<(PropertyKey, Slot)>>,
}

impl Function {
    pub fn new(code: Gc<Code>, env: Option<Gc<Environment>>) -> Self {
        let is_class = code.is_class_constructor();
        Self {
            code,
            env,
            name: Cell::new(None),
            home: Cell::new(None),
            class: is_class.then(Box::default),
        }
    }
}

pub(crate) type NativeCall = Box<dyn Fn(&mut Vm, Value, &[Value]) -> Result<Value, Throw>>;

/// A function implemented by the engine or the host. Gets `this` and the
/// arguments. For constructors, `this` is empty in a call by `new`.
pub(crate) struct NativeFunction {
    pub name: String,
    pub length: u32,
    pub is_constructor: bool,
    /// What the function does, if the optimizing JIT can do it by itself.
    pub intrinsic: Cell<Option<Intrinsic>>,
    pub call: NativeCall,
}

impl ObjectKind {
    /// Whether this part of an object can get a new pointer without marking the slots as
    /// dirty. The GC always traces such objects, which are not that many.
    pub fn can_change(&self) -> bool {
        match self {
            Self::Ordinary(_)
            | Self::Native(_)
            | Self::Bound(_)
            | Self::Array(_)
            | Self::Primitive(_)
            | Self::Date(_)
            | Self::Temporal(_)
            | Self::RawJson
            | Self::Global
            | Self::ArrayBuffer(_)
            | Self::TypedArray(_)
            | Self::DataView(_) => false,
            Self::Function(function) => function.class.is_some(),
            _ => true,
        }
    }
}

/// Makes an object without slots keep the first ones in its cell, if there is room.
#[inline]
pub(crate) fn use_inline_slots(object: Gc<Object>) {
    if object.slots.capacity() == 0
        && let ObjectKind::Ordinary(room) = &object.kind
    {
        // SAFETY: both are in this cell, and only its slots use the room.
        unsafe { object.slots.use_inline(room) };
    }
}

/// Adds a value to an object, for a property that its structure covers. Returns how much memory
/// that takes outside of the cell.
#[inline]
pub(crate) fn push_slot(object: Gc<Object>, value: Value) -> usize {
    use_inline_slots(object);
    let slots = &object.slots;
    let before = slots.bytes();
    slots.push(value);
    slots.bytes() - before
}

impl Object {
    pub(crate) fn set_structure(&self, structure: Gc<Structure>) {
        self.slots.mark_dirty();
        self.structure.set(structure);
    }

    pub(crate) fn set_structure_for_children(&self, structure: Gc<Structure>) {
        self.slots.mark_dirty();
        self.structure_for_children.set(Some(structure));
    }

    pub(crate) fn elements_mut(&self) -> ElementsMut<'_> {
        self.slots.mark_dirty();
        self.elements.borrow_mut()
    }

    /// Sets the name of a function that was created without one.
    pub(crate) fn set_function_name(&self, name: Value) {
        self.slots.mark_dirty();
        if let ObjectKind::Function(function) = &self.kind {
            function.name.set(Some(name));
        }
    }

    pub(crate) fn new(structure: Gc<Structure>, kind: ObjectKind) -> Self {
        let is_incomplete = matches!(
            kind,
            ObjectKind::Function(_)
                | ObjectKind::Native(_)
                | ObjectKind::Closure(_)
                | ObjectKind::Bound(_)
        );
        Self {
            structure: Cell::new(structure),
            slots: Slots::new(),
            elements: ElementsCell::default(),
            is_extensible: Cell::new(true),
            structure_for_children: Cell::new(None),
            is_incomplete: Cell::new(is_incomplete),
            realm: Cell::new(0),
            kind,
        }
    }

    /// Returns how much memory the properties take up.
    pub(crate) fn storage_bytes(&self) -> usize {
        let own = match &self.kind {
            ObjectKind::Map(table) | ObjectKind::Set(table) => table.bytes(),
            ObjectKind::Coroutine(coroutine) => coroutine.bytes(),
            ObjectKind::ArrayBuffer(buffer) => buffer.length().unwrap_or(0),
            ObjectKind::FinalizationRegistry(registry) => registry.bytes(),
            ObjectKind::Host(cell) => cell.bytes(),
            _ => 0,
        };
        own + self.slots.bytes() + self.elements.borrow().bytes()
    }

    pub(crate) fn as_function(&self) -> Option<&Function> {
        match &self.kind {
            ObjectKind::Function(function) => Some(function),
            _ => None,
        }
    }

    /// Returns the name a function was created with, or `None` if this is not a
    /// function.
    pub fn function_name(&self) -> Option<String> {
        match &self.kind {
            ObjectKind::Function(function) => Some(match function.name.get() {
                Some(name) => name.downcast::<JsString>()?.to_string_lossy(),
                None => function.code.name.clone(),
            }),
            ObjectKind::Native(native) => Some(native.name.clone()),
            ObjectKind::Closure(closure) => Some(closure.name.to_owned()),
            ObjectKind::Bound(bound) => Some(bound.name.downcast::<JsString>()?.to_string_lossy()),
            _ => None,
        }
    }

    pub(crate) fn is_callable(&self) -> bool {
        match &self.kind {
            ObjectKind::Function(_)
            | ObjectKind::Native(_)
            | ObjectKind::Closure(_)
            | ObjectKind::Bound(_) => true,
            ObjectKind::Proxy(proxy) => proxy.is_callable,
            _ => false,
        }
    }

    pub(crate) fn is_constructor(&self) -> bool {
        match &self.kind {
            ObjectKind::Function(function) => function.code.is_constructor(),
            ObjectKind::Native(native) => native.is_constructor,
            ObjectKind::Bound(bound) => bound.target.is_constructor(),
            ObjectKind::Proxy(proxy) => proxy.is_constructor,
            _ => false,
        }
    }

    pub(crate) fn is_array(&self) -> bool {
        matches!(self.kind, ObjectKind::Array(_))
    }

    pub(crate) fn prototype(&self) -> Option<Gc<Object>> {
        self.structure.get().prototype
    }
}

/// Returns whether `value` can be called.
pub(crate) fn is_callable(value: Value) -> bool {
    value
        .downcast::<Object>()
        .is_some_and(|object| object.is_callable())
}

/// Properties of the object itself
impl Vm {
    pub(crate) fn new_object(&mut self, prototype: Option<Gc<Object>>) -> Gc<Object> {
        let structure = self.root_structure(prototype);
        let object = self.alloc(Object::new(structure, ObjectKind::ordinary()));
        // Machine code only adds properties to such objects.
        use_inline_slots(object);
        object
    }

    /// Creates the properties that were put off, see `Object::is_incomplete`.
    #[cold]
    fn complete(&mut self, object: Gc<Object>) {
        let (current, realm) = (self.realm.id, self.realm_of(object));
        self.switch_realm(realm);
        self.complete_in_realm(object);
        self.switch_realm(current);
    }

    fn complete_in_realm(&mut self, object: Gc<Object>) {
        object.is_incomplete.set(false);
        if let ObjectKind::Bound(bound) = &object.kind {
            let attributes = Attributes::CONFIGURABLE;
            self.define(object, self.names.length, bound.length, attributes);
            self.define(object, self.names.name, bound.name, attributes);
            return;
        }
        let (length, has_prototype) = match &object.kind {
            ObjectKind::Function(function) => (
                function.code.length,
                function.code.kind == Some(FunctionKind::Normal)
                    && function.code.flow == Flow::Normal,
            ),
            ObjectKind::Native(native) => (native.length, false),
            ObjectKind::Closure(closure) => (closure.length, false),
            _ => return,
        };
        let name = match object.as_function().and_then(|f| f.name.get()) {
            Some(name) => name,
            None => {
                let name = object.function_name().unwrap_or_default();
                self.new_string(name.encode_utf16().collect::<Vec<_>>())
            }
        };
        let length = Value::from_f64(f64::from(length));
        let attributes = Attributes::CONFIGURABLE;
        self.define(object, self.names.length, length, attributes);
        self.define(object, self.names.name, name, attributes);
        let flow = object.as_function().map(|function| function.code.flow);
        if let Some(flow @ (Flow::Generator | Flow::AsyncGenerator)) = flow {
            // The prototype of the generators, which are not instances of the function.
            let proto = if flow == Flow::Generator {
                Proto::Generator
            } else {
                Proto::AsyncGenerator
            };
            let prototype = self.new_object(Some(self.proto(proto)));
            let prototype = Value::from_cell(prototype);
            let attributes = Attributes::WRITABLE;
            self.define(object, self.names.prototype, prototype, attributes);
        }
        if has_prototype {
            let prototype = self.new_object(Some(self.realm.object_prototype));
            let constructor = Value::from_cell(object);
            let attributes = Attributes::HIDDEN;
            self.define(prototype, self.names.constructor, constructor, attributes);
            let prototype = Value::from_cell(prototype);
            let attributes = Attributes::WRITABLE;
            self.define(object, self.names.prototype, prototype, attributes);
        }
    }

    /// <https://tc39.es/ecma262/#sec-ordinarygetownproperty>
    pub(crate) fn own_property(&mut self, object: Gc<Object>, key: PropertyKey) -> Option<Slot> {
        if object.is_incomplete.get() {
            self.complete(object);
        }
        if let ObjectKind::Primitive(value) = object.kind
            && let Some(slot) = self.string_property(value, key)
        {
            return Some(slot);
        }
        if let ObjectKind::TypedArray(array) = &object.kind
            && let Some(index) = numeric_index(key)
        {
            let value = self.typed_get(array, index)?;
            let attributes = if array.is_immutable() {
                Attributes::ENUMERABLE
            } else {
                Attributes::DEFAULT
            };
            return Some(Slot { value, attributes });
        }
        match key {
            PropertyKey::Index(index) => {
                if let ObjectKind::Arguments(mapped) = &object.kind
                    && let Some((env, slot, attributes)) = mapped.get(index)
                {
                    let value = env.get(slot);
                    return Some(Slot { value, attributes });
                }
                object.elements.borrow().get(index)
            }
            _ if matches!(object.kind, ObjectKind::Global) => self.globals_of(object).property(key),
            _ => {
                if let ObjectKind::Array(length) = &object.kind
                    && key == self.names.length
                {
                    let is_writable = !length.is_read_only.get();
                    return Some(Slot {
                        value: Value::from_f64(f64::from(length.value.get())),
                        attributes: Attributes::when(is_writable, Attributes::WRITABLE),
                    });
                }
                let (slot, attributes) = object.structure.get().lookup(key)?;
                let value = object.slots.get(slot);
                Some(Slot { value, attributes })
            }
        }
    }

    /// Returns a property that `value` has because it is a string.
    fn string_property(&mut self, value: Value, key: PropertyKey) -> Option<Slot> {
        let string = value.downcast::<JsString>()?;
        match key {
            PropertyKey::Index(index) => {
                let unit = *string.units().get(index as usize)?;
                Some(Slot {
                    value: self.new_string([unit]),
                    attributes: Attributes::ENUMERABLE,
                })
            }
            key => (key == self.names.length).then(|| Slot {
                value: Value::from_f64(string.len() as f64),
                attributes: Attributes::NONE,
            }),
        }
    }

    /// Creates or replaces a property without any checks.
    ///
    /// All writes to properties go through here, so this is also the place for
    /// the write barrier.
    pub(crate) fn define(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        value: Value,
        attributes: Attributes,
    ) {
        if object.is_incomplete.get() {
            self.complete(object);
        }
        if let PropertyKey::Index(index) = key {
            match &object.kind {
                ObjectKind::Array(length) if index >= length.value.get() => {
                    length.value.set(index + 1);
                }
                ObjectKind::Arguments(mapped) => {
                    if let Some((env, slot, _)) = mapped.get(index) {
                        if !attributes.has(Attributes::ACCESSOR) {
                            env.set(slot, value);
                        }
                        // It stays the same variable for as long as it can change.
                        if attributes.has(Attributes::WRITABLE) {
                            mapped.set_attributes(index, attributes);
                            return;
                        }
                        mapped.unmap(index);
                    }
                }
                _ => {}
            }
            let slot = Slot { value, attributes };
            let mut elements = object.elements_mut();
            let before = elements.bytes();
            elements.set(index, slot);
            self.heap.add_bytes(elements.bytes().saturating_sub(before));
            return;
        }
        if matches!(object.kind, ObjectKind::Global) {
            self.globals_of(object)
                .set_property(key, Some(Slot { value, attributes }));
            return;
        }
        let structure = object.structure.get();
        let Some((slot, old_attributes)) = structure.lookup(key) else {
            self.note_prototype_change(&object);
            let next = self.extend_structure(structure, key, attributes);
            object.set_structure(next);
            let bytes = push_slot(object, value);
            self.heap.add_bytes(bytes);
            return;
        };
        if attributes != old_attributes {
            self.note_prototype_change(&object);
            self.make_dictionary(object)
                .set_attributes(slot, attributes);
        }
        object.slots.set(slot, value);
    }

    fn make_dictionary(&mut self, object: Gc<Object>) -> Gc<Structure> {
        let mut structure = object.structure.get();
        if !structure.is_dictionary {
            structure = self.dictionary(structure, structure.prototype);
            object.set_structure(structure);
        }
        structure
    }

    /// <https://tc39.es/ecma262/#sec-ordinarydelete>
    pub(crate) fn delete(&mut self, object: Gc<Object>, key: PropertyKey) -> bool {
        let Some(slot) = self.own_property(object, key) else {
            return true;
        };
        if !slot.attributes.has(Attributes::CONFIGURABLE) {
            return false;
        }
        if matches!(object.kind, ObjectKind::TypedArray(_)) && numeric_index(key).is_some() {
            return false;
        }
        if let PropertyKey::Index(index) = key {
            if let ObjectKind::Arguments(mapped) = &object.kind {
                mapped.unmap(index);
            }
            object.elements_mut().remove(index);
        } else if matches!(object.kind, ObjectKind::Global) {
            self.globals_of(object).set_property(key, None);
        } else {
            self.note_prototype_change(&object);
            let kept = self.make_dictionary(object).remove(key);
            if let Some(kept) = kept {
                object.slots.keep(&kept);
            }
        }
        true
    }

    /// <https://tc39.es/ecma262/#sec-validateandapplypropertydescriptor>
    pub(crate) fn define_own_property(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        new: Descriptor,
    ) -> bool {
        let old = self.own_property(object, key);
        if old.is_none() && !can_add(object, key) {
            return false;
        }
        if !is_compatible(true, &new, old) {
            return false;
        }
        let old_attributes = old.map_or(Attributes::NONE, |old| old.attributes);
        let old_accessor = old.filter(|_| old_attributes.has(Attributes::ACCESSOR));
        let old_accessor = old_accessor.map(|old| accessor(old.value));

        // Whatever is not given stays, unless the kind of property changes.
        let flag = |new: Option<bool>, flag| {
            Attributes::when(new.unwrap_or(old_attributes.has(flag)), flag)
        };
        let mut attributes = flag(new.enumerable, Attributes::ENUMERABLE)
            | flag(new.configurable, Attributes::CONFIGURABLE);
        let is_accessor = new.is_accessor() || (old_accessor.is_some() && !new.is_data());
        let value = if is_accessor {
            attributes = attributes | Attributes::ACCESSOR;
            let (get, set) =
                old_accessor.map_or((Value::UNDEFINED, Value::UNDEFINED), |a| (a.get, a.set));
            Value::from_cell(self.alloc(Accessor {
                get: new.get.unwrap_or(get),
                set: new.set.unwrap_or(set),
            }))
        } else {
            attributes = attributes | flag(new.writable, Attributes::WRITABLE);
            let old = old.filter(|_| old_accessor.is_none());
            let old = old.map_or(Value::UNDEFINED, |old| old.value);
            new.value.unwrap_or(old)
        };
        if let ObjectKind::Array(length) = &object.kind
            && key == self.names.length
        {
            let new = value.as_f64().expect("the caller converted the length");
            let is_done = set_array_length(object, new as u32);
            if !attributes.has(Attributes::WRITABLE) {
                length.is_read_only.set(true);
            }
            return is_done;
        }
        self.define(object, key, value, attributes);
        true
    }

    /// <https://tc39.es/ecma262/#sec-ordinaryownpropertykeys>
    pub(crate) fn own_keys(&mut self, object: Gc<Object>) -> RootedVec<PropertyKey> {
        if object.is_incomplete.get() {
            self.complete(object);
        }
        let list = RootedVec::new(self);
        let mut keys = Vec::new();
        let mut indices = object.elements.borrow().indices();
        let mut has_length = object.is_array();
        match &object.kind {
            ObjectKind::Primitive(value) => {
                if let Some(string) = value.downcast::<JsString>() {
                    keys.extend((0..string.len() as u32).map(PropertyKey::Index));
                    has_length = true;
                }
            }
            ObjectKind::TypedArray(array) => {
                let length = array.length().unwrap_or(0);
                keys.extend((0..length as u32).map(PropertyKey::Index));
            }
            ObjectKind::Arguments(mapped) => {
                let slots = mapped.slots.borrow();
                let mapped = slots.iter().zip(0..).filter(|(slot, _)| slot.is_some());
                indices.extend(mapped.map(|(_, index)| index));
                indices.sort_unstable();
            }
            _ => {}
        }
        keys.extend(indices.into_iter().map(PropertyKey::Index));
        if has_length {
            keys.push(self.names.length);
        }
        if matches!(object.kind, ObjectKind::Global) {
            keys.extend(self.globals_of(object).property_keys());
        } else {
            keys.extend(object.structure.get().keys());
        }
        keys.retain(|key| !key.is_private());
        // Strings come before symbols.
        keys.sort_by_key(|key| key.is_symbol());
        list.extend(&keys);
        list
    }

    /// Returns `false` if that is not allowed.
    /// <https://tc39.es/ecma262/#sec-ordinarysetprototypeof>
    pub(crate) fn set_prototype(
        &mut self,
        object: Gc<Object>,
        prototype: Option<Gc<Object>>,
    ) -> bool {
        if object.prototype() == prototype {
            return true;
        }
        if object == self.realm.object_prototype || !object.is_extensible.get() {
            return false;
        }
        let mut ancestor = prototype;
        while let Some(current) = ancestor {
            if current == object {
                return false;
            }
            if matches!(current.kind, ObjectKind::Proxy(_)) {
                // What comes after it can change at any time.
                break;
            }
            ancestor = current.prototype();
        }
        self.note_prototype_change(&object);
        // Marks the new one as a prototype.
        self.root_structure(prototype);
        let structure = object.structure.get();
        let structure = if structure.has_no_properties() && !structure.is_dictionary {
            self.root_structure(prototype)
        } else {
            self.dictionary(structure, prototype)
        };
        object.set_structure(structure);
        true
    }
}

/// The internal methods in the form that works for every kind of object, including those
/// that run JS for them. The ones above are for objects that are known to be ordinary.
/// <https://tc39.es/ecma262/#table-essential-internal-methods>
impl Vm {
    pub(crate) fn get_own_property(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
    ) -> Result<Option<Slot>, Throw> {
        match &object.kind {
            ObjectKind::Proxy(proxy) => self.proxy_get_own_property(proxy, key),
            ObjectKind::Namespace(namespace) if self.namespace_has(namespace, key)? => {
                self.namespace_property(namespace, key)
            }
            _ => Ok(self.own_property(object, key)),
        }
    }

    /// The length of an array must be converted already.
    pub(crate) fn define_property(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        descriptor: Descriptor,
    ) -> Result<bool, Throw> {
        match &object.kind {
            ObjectKind::Proxy(proxy) => self.proxy_define_property(proxy, key, descriptor),
            ObjectKind::Namespace(namespace) if !self.is_ordinary_key(namespace, key) => {
                self.namespace_define(namespace, key, &descriptor)
            }
            ObjectKind::TypedArray(array) if let Some(index) = numeric_index(key) => {
                self.typed_define(array, index, &descriptor)
            }
            _ => Ok(self.define_own_property(object, key, descriptor)),
        }
    }

    /// <https://tc39.es/ecma262/#sec-ordinaryhasproperty>
    pub(crate) fn has_property(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
    ) -> Result<bool, Throw> {
        let mut current = object;
        loop {
            if let ObjectKind::Proxy(proxy) = &current.kind {
                return self.proxy_has(proxy, key);
            }
            if let ObjectKind::Namespace(namespace) = &current.kind
                && self.namespace_has(namespace, key)?
            {
                return Ok(true);
            }
            if self.own_property(current, key).is_some() {
                return Ok(true);
            }
            if hides_rest(&current, key) {
                return Ok(false);
            }
            match current.prototype() {
                Some(prototype) => current = prototype,
                None => return Ok(false),
            }
        }
    }

    pub(crate) fn delete_property(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
    ) -> Result<bool, Throw> {
        match &object.kind {
            ObjectKind::Proxy(proxy) => self.proxy_delete(proxy, key),
            ObjectKind::Namespace(namespace) if self.namespace_has(namespace, key)? => Ok(false),
            _ => Ok(self.delete(object, key)),
        }
    }

    pub(crate) fn property_keys(
        &mut self,
        object: Gc<Object>,
    ) -> Result<RootedVec<PropertyKey>, Throw> {
        match &object.kind {
            ObjectKind::Proxy(proxy) => self.proxy_keys(proxy),
            ObjectKind::Namespace(namespace) => {
                self.run_deferred(namespace)?;
                let keys = RootedVec::new(self);
                keys.extend(namespace.names());
                keys.extend(&self.own_keys(object).values());
                Ok(keys)
            }
            _ => Ok(self.own_keys(object)),
        }
    }

    pub(crate) fn get_prototype_of(
        &mut self,
        object: Gc<Object>,
    ) -> Result<Option<Gc<Object>>, Throw> {
        match &object.kind {
            ObjectKind::Proxy(proxy) => self.proxy_get_prototype_of(proxy),
            _ => Ok(object.prototype()),
        }
    }

    pub(crate) fn set_prototype_of(
        &mut self,
        object: Gc<Object>,
        prototype: Option<Gc<Object>>,
    ) -> Result<bool, Throw> {
        match &object.kind {
            ObjectKind::Proxy(proxy) => self.proxy_set_prototype_of(proxy, prototype),
            _ => Ok(self.set_prototype(object, prototype)),
        }
    }

    pub(crate) fn is_extensible(&mut self, object: Gc<Object>) -> Result<bool, Throw> {
        match &object.kind {
            ObjectKind::Proxy(proxy) => self.proxy_is_extensible(proxy),
            _ => Ok(object.is_extensible.get()),
        }
    }

    pub(crate) fn prevent_extensions(&mut self, object: Gc<Object>) -> Result<bool, Throw> {
        match &object.kind {
            ObjectKind::Proxy(proxy) => self.proxy_prevent_extensions(proxy),
            // New elements could appear at any time.
            ObjectKind::TypedArray(array) if !array.view.is_fixed() => Ok(false),
            _ => {
                object.is_extensible.set(false);
                Ok(true)
            }
        }
    }

    /// <https://tc39.es/ecma262/#sec-createdataproperty>
    pub(crate) fn create_data_property(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        value: Value,
    ) -> Result<bool, Throw> {
        self.define_property(object, key, Descriptor::of_data(value))
    }

    pub(crate) fn is_enumerable(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
    ) -> Result<bool, Throw> {
        let slot = self.get_own_property(object, key)?;
        Ok(slot.is_some_and(|slot| slot.attributes.has(Attributes::ENUMERABLE)))
    }

    /// Returns the keys that `Object.keys` lists.
    /// <https://tc39.es/ecma262/#sec-enumerableownproperties>
    pub(crate) fn enumerable_keys(
        &mut self,
        object: Gc<Object>,
    ) -> Result<RootedVec<PropertyKey>, Throw> {
        let result = RootedVec::new(self);
        for key in self.property_keys(object)? {
            if !key.is_symbol() && self.is_enumerable(object, key)? {
                result.push(key);
            }
        }
        Ok(result)
    }
}

/// Operations that follow the prototype chain or run JS
impl Vm {
    /// Reads a property if it exists, which is checked first. `object` or its prototype
    /// chain has the property, and getters see `receiver` as `this`.
    pub(crate) fn get_if_present(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        receiver: Value,
    ) -> Result<Option<Value>, Throw> {
        let mut current = object;
        loop {
            if let ObjectKind::Proxy(proxy) = &current.kind {
                if !self.proxy_has(proxy, key)? {
                    return Ok(None);
                }
                return self.proxy_get(proxy, key, receiver).map(Some);
            }
            if let ObjectKind::Namespace(namespace) = &current.kind
                && self.namespace_has(namespace, key)?
            {
                return self.namespace_get(namespace, key);
            }
            if let Some(slot) = self.own_property(current, key) {
                return self.slot_value(slot, receiver).map(Some);
            }
            if hides_rest(&current, key) {
                return Ok(None);
            }
            match current.prototype() {
                Some(prototype) => current = prototype,
                None => return Ok(None),
            }
        }
    }

    /// <https://tc39.es/ecma262/#sec-ordinaryget>
    pub(crate) fn get_with_receiver(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        receiver: Value,
    ) -> Result<Value, Throw> {
        let mut current = object;
        loop {
            if let ObjectKind::Proxy(proxy) = &current.kind {
                return self.proxy_get(proxy, key, receiver);
            }
            if let ObjectKind::Namespace(namespace) = &current.kind
                && let Some(value) = self.namespace_get(namespace, key)?
            {
                return Ok(value);
            }
            if let Some(slot) = self.own_property(current, key) {
                return self.slot_value(slot, receiver);
            }
            if hides_rest(&current, key) {
                return Ok(Value::UNDEFINED);
            }
            match current.prototype() {
                Some(prototype) => current = prototype,
                None => return Ok(Value::UNDEFINED),
            }
        }
    }

    /// Returns the value of a property that was found, calling its getter if it
    /// has one.
    pub(crate) fn slot_value(&mut self, slot: Slot, receiver: Value) -> Result<Value, Throw> {
        if !slot.attributes.has(Attributes::ACCESSOR) {
            return Ok(slot.value);
        }
        let getter = accessor(slot.value).get;
        if getter.is_undefined() {
            return Ok(Value::UNDEFINED);
        }
        if getter == self.realm.throw_type_error {
            return self.read_restricted(slot.value, receiver);
        }
        self.call(getter, receiver, &[])
    }

    pub(crate) fn get(&mut self, object: Gc<Object>, key: PropertyKey) -> Result<Value, Throw> {
        self.get_with_receiver(object, key, Value::from_cell(object))
    }

    /// Reads a property of any value.
    /// <https://tc39.es/ecma262/#sec-getv>
    pub(crate) fn get_value(&mut self, base: Value, key: PropertyKey) -> Result<Value, Throw> {
        if let Some(object) = base.downcast::<Object>() {
            return self.get(object, key);
        }
        if let Some(slot) = self.string_property(base, key) {
            return Ok(slot.value);
        }
        let Some(prototype) = self.primitive_prototype(base) else {
            let base = if base.is_null() { "null" } else { "undefined" };
            let message = format!("cannot read `{}` of {base}", key.to_string_lossy());
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        self.get_with_receiver(prototype, key, base)
    }

    /// Assigns a property of any value. Throws in strict code if that fails.
    /// <https://tc39.es/ecma262/#sec-putvalue>
    pub(crate) fn set_value(
        &mut self,
        base: Value,
        key: PropertyKey,
        value: Value,
        strict: bool,
    ) -> Result<(), Throw> {
        let object = base.downcast::<Object>();
        let Some(start) = object.or_else(|| self.primitive_prototype(base)) else {
            let base = if base.is_null() { "null" } else { "undefined" };
            let message = format!("cannot set `{}` of {base}", key.to_string_lossy());
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let is_string_property = object.is_none() && self.string_property(base, key).is_some();
        if (is_string_property || !self.set(start, key, value, base)?) && strict {
            let message = format!("cannot assign to `{}`", key.to_string_lossy());
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        Ok(())
    }

    /// Returns `false` if the property cannot be assigned.
    /// <https://tc39.es/ecma262/#sec-ordinaryset>
    pub(crate) fn set(
        &mut self,
        start: Gc<Object>,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> Result<bool, Throw> {
        let object = receiver.downcast::<Object>();
        let mut current = Some(start);
        while let Some(holder) = current {
            if let ObjectKind::Proxy(proxy) = &holder.kind {
                return self.proxy_set(proxy, key, value, receiver);
            }
            if matches!(holder.kind, ObjectKind::Namespace(_)) {
                return Ok(false);
            }
            if let ObjectKind::TypedArray(array) = &holder.kind
                && let Some(index) = numeric_index(key)
            {
                if array.is_immutable() {
                    return Ok(false);
                }
                if object == Some(holder) {
                    self.typed_set(array, index, value)?;
                    return Ok(true);
                }
                if index.is_none_or(|index| array.position(index as usize).is_none()) {
                    return Ok(true);
                }
            }
            let Some(slot) = self.own_property(holder, key) else {
                current = holder.prototype();
                continue;
            };
            if slot.attributes.has(Attributes::ACCESSOR) {
                let setter = accessor(slot.value).set;
                if setter.is_undefined() {
                    return Ok(false);
                }
                self.call(setter, receiver, &[value])?;
                return Ok(true);
            }
            if !slot.attributes.has(Attributes::WRITABLE) {
                return Ok(false);
            }
            if object == Some(holder) {
                if holder.is_array() && key == self.names.length {
                    return self.assign_length(holder, value);
                }
                self.define(holder, key, value, slot.attributes);
                return Ok(true);
            }
            break;
        }
        let Some(object) = object else {
            return Ok(false);
        };
        if matches!(
            object.kind,
            ObjectKind::Proxy(_) | ObjectKind::TypedArray(_) | ObjectKind::Namespace(_)
        ) {
            let Some(slot) = self.get_own_property(object, key)? else {
                return self.create_data_property(object, key, value);
            };
            let is_writable = slot.attributes.has(Attributes::WRITABLE)
                && !slot.attributes.has(Attributes::ACCESSOR);
            let descriptor = Descriptor {
                value: Some(value),
                ..Descriptor::default()
            };
            return Ok(is_writable && self.define_property(object, key, descriptor)?);
        }
        // The walk only covers the receiver if it started there, unlike the one for
        // `super.name = value`.
        if start != object
            && let Some(slot) = self.own_property(object, key)
        {
            if slot.attributes.has(Attributes::ACCESSOR)
                || !slot.attributes.has(Attributes::WRITABLE)
            {
                return Ok(false);
            }
            if object.is_array() && key == self.names.length {
                return self.assign_length(object, value);
            }
            self.define(object, key, value, slot.attributes);
            return Ok(true);
        }
        if !can_add(object, key) {
            return Ok(false);
        }
        self.define(object, key, value, Attributes::DEFAULT);
        Ok(true)
    }

    fn assign_length(&mut self, array: Gc<Object>, value: Value) -> Result<bool, Throw> {
        let new = self.to_array_length(value)?;
        // The conversion can change this.
        let is_read_only = match &array.kind {
            ObjectKind::Array(length) => length.is_read_only.get(),
            _ => false,
        };
        Ok(!is_read_only && set_array_length(array, new))
    }

    /// Returns `None` for `undefined` and `null`.
    pub(crate) fn primitive_prototype(&self, value: Value) -> Option<Gc<Object>> {
        if value.is_number() {
            Some(self.realm.number_prototype)
        } else if value.as_bool().is_some() {
            Some(self.realm.boolean_prototype)
        } else if value.downcast::<JsString>().is_some() {
            Some(self.realm.string_prototype)
        } else if value.downcast::<Symbol>().is_some() {
            Some(self.realm.symbol_prototype)
        } else if value.downcast::<JsBigInt>().is_some() {
            Some(self.proto(Proto::BigInt))
        } else {
            None
        }
    }

    /// <https://tc39.es/ecma262/#sec-toobject>
    pub(crate) fn to_object(&mut self, value: Value) -> Result<Gc<Object>, Throw> {
        if let Some(object) = value.downcast::<Object>() {
            return Ok(object);
        }
        let Some(prototype) = self.primitive_prototype(value) else {
            let message = "cannot convert undefined or null to an object";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let structure = self.root_structure(Some(prototype));
        Ok(self.alloc(Object::new(structure, ObjectKind::Primitive(value))))
    }

    /// Runs `f`, which may end up here again. Throws once that nests too deeply
    /// for the native stack.
    pub(crate) fn nested<R>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<R, Throw>,
    ) -> Result<R, Throw> {
        if stack::is_exhausted() {
            return Err(self.throw_stack_overflow());
        }
        self.check_interrupt()?;
        f(self)
    }

    /// Calls any value, throwing if it is not a function.
    pub(crate) fn call(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
    ) -> Result<Value, Throw> {
        let Some(object) = callee.downcast::<Object>() else {
            return Err(self.throw_not_callable(callee));
        };
        let realm = self.realm_of(object);
        if realm != self.realm.id {
            return self.in_realm(realm, |vm| vm.call(callee, this, args));
        }
        let result = self.nested(|vm| match &object.kind {
            ObjectKind::Function(_) => vm.execute(object, this, args, Value::UNDEFINED),
            ObjectKind::Native(native) => (native.call)(vm, this, args),
            ObjectKind::Closure(closure) => (closure.call)(vm, &closure.values, this, args),
            ObjectKind::Bound(bound) => {
                let all = vm.bound_args(bound, args);
                vm.call(Value::from_cell(bound.target), bound.this, &all.values())
            }
            ObjectKind::Proxy(proxy) if proxy.is_callable => vm.proxy_call(proxy, this, args),
            _ => Err(vm.throw_not_callable(callee)),
        });
        // The closure of a native function is in memory that the object owns.
        object.keep_alive();
        result
    }

    /// Calls any value as a constructor.
    pub(crate) fn construct(&mut self, callee: Value, args: &[Value]) -> Result<Value, Throw> {
        self.construct_with(callee, args, callee)
    }

    /// Like [`Self::construct`], with another constructor as `new.target`. That one
    /// decides about the prototype of the result.
    /// <https://tc39.es/ecma262/#sec-construct>
    pub(crate) fn construct_with(
        &mut self,
        callee: Value,
        args: &[Value],
        new_target: Value,
    ) -> Result<Value, Throw> {
        let object = callee.downcast::<Object>();
        let Some(object) = object.filter(|object| object.is_constructor()) else {
            return Err(self.throw_not_constructor(callee));
        };
        let realm = self.realm_of(object);
        if realm != self.realm.id {
            return self.in_realm(realm, |vm| vm.construct_with(callee, args, new_target));
        }
        let result = self.nested(|vm| match &object.kind {
            ObjectKind::Function(_) => {
                let this = vm.new_instance(object, new_target)?;
                vm.execute(object, this, args, new_target)
            }
            ObjectKind::Native(native) => {
                let is_other = new_target != callee;
                vm.native_new_target = new_target.downcast().filter(|_| is_other);
                // Tells the function that this is not a normal call.
                (native.call)(vm, Value::EMPTY, args)
            }
            ObjectKind::Bound(bound) => {
                let all = vm.bound_args(bound, args);
                let target = Value::from_cell(bound.target);
                let is_other = new_target != callee;
                let new_target = if is_other { new_target } else { target };
                vm.construct_with(target, &all.values(), new_target)
            }
            ObjectKind::Proxy(proxy) => vm.proxy_construct(proxy, args, new_target),
            _ => unreachable!("nothing else is a constructor"),
        });
        object.keep_alive();
        result
    }

    fn bound_args(&mut self, bound: &BoundFunction, args: &[Value]) -> RootedVec {
        let all = RootedVec::new(self);
        all.extend(&bound.args);
        all.extend(args);
        all
    }

    /// Creates the `this` for a constructor written in JS. It is empty if `super()` has
    /// to create the object.
    pub(crate) fn new_instance(
        &mut self,
        class: Gc<Object>,
        new_target: Value,
    ) -> Result<Value, Throw> {
        let kind = class.as_function().and_then(|class| class.code.kind);
        if kind == Some(FunctionKind::DerivedConstructor) {
            return Ok(Value::EMPTY);
        }
        let prototype = self.prototype_from(new_target, self.realm.object_prototype)?;
        Ok(Value::from_cell(self.new_object(Some(prototype))))
    }

    /// <https://tc39.es/ecma262/#sec-getprototypefromconstructor>
    pub(crate) fn prototype_from(
        &mut self,
        new_target: Value,
        default: Gc<Object>,
    ) -> Result<Gc<Object>, Throw> {
        let prototype = self.get_value(new_target, self.names.prototype)?;
        if let Some(prototype) = prototype.downcast() {
            return Ok(prototype);
        }
        // The default comes from the realm of the constructor, which a revoked proxy does
        // not have.
        let mut class = new_target
            .downcast::<Object>()
            .expect("it is a constructor");
        loop {
            class = match &class.kind {
                ObjectKind::Proxy(proxy) => self.proxy_parts(proxy)?.0,
                ObjectKind::Bound(bound) => bound.target,
                _ => return Ok(self.default_for(class, default)),
            };
        }
    }

    /// Returns the prototype for the object that a native constructor creates. `this`
    /// is what that function got, and `default` its own prototype.
    ///
    /// Must come before anything that can run JS and thereby other constructors.
    pub(crate) fn instance_prototype(
        &mut self,
        this: Value,
        default: Gc<Object>,
    ) -> Result<Gc<Object>, Throw> {
        let new_target = self.take_new_target(this);
        self.prototype_for(new_target, default)
    }

    /// Like [`Self::instance_prototype`], with the result of [`Self::take_new_target`].
    pub(crate) fn prototype_for(
        &mut self,
        new_target: Option<Gc<Object>>,
        default: Gc<Object>,
    ) -> Result<Gc<Object>, Throw> {
        match new_target {
            Some(new_target) => self.prototype_from(Value::from_cell(new_target), default),
            None => Ok(default),
        }
    }

    /// Returns `new.target` for a native constructor if that is another function. The
    /// `prototype` of a native constructor cannot change, so there is no need to look
    /// at it otherwise.
    pub(crate) fn take_new_target(&mut self, this: Value) -> Option<Gc<Object>> {
        let new_target = self.native_new_target.take();
        new_target.filter(|_| this.is_empty())
    }

    /// Lists the keys for a `for...in` over `value`.
    /// <https://tc39.es/ecma262/#sec-enumerate-object-properties>
    pub(crate) fn key_iterator(&mut self, value: Value) -> Result<Value, Throw> {
        // Keeps the object form of a primitive alive as well.
        let keys = RootedVec::new(self);
        if !value.is_undefined() && !value.is_null() {
            let mut seen = HashSet::new();
            let mut current = Some(self.to_object(value)?);
            while let Some(object) = current {
                for key in self.property_keys(object)? {
                    if key.is_symbol() {
                        continue;
                    }
                    let slot = self.get_own_property(object, key)?;
                    // A property hides those with the same name further up, even
                    // if it is not enumerable itself.
                    if seen.insert(key)
                        && slot.is_some_and(|s| s.attributes.has(Attributes::ENUMERABLE))
                    {
                        keys.push((key, object));
                    }
                }
                current = self.get_prototype_of(object)?;
            }
        }
        let next = Cell::new(0);
        let keys = keys.values().to_vec();
        Ok(Value::from_cell(self.alloc(KeyIterator { keys, next })))
    }

    /// Returns the next key as a string, skipping properties that were deleted in
    /// the meantime.
    pub(crate) fn next_key(&mut self, iterator: Gc<KeyIterator>) -> Option<Value> {
        loop {
            let (key, object) = *iterator.keys.get(iterator.next.get())?;
            iterator.next.set(iterator.next.get() + 1);
            // Proxies are not asked again, as other engines do it.
            let is_exotic = matches!(object.kind, ObjectKind::Proxy(_) | ObjectKind::Namespace(_));
            if is_exotic || self.own_property(object, key).is_some() {
                return Some(self.key_to_value(key));
            }
        }
    }

    /// Copies the enumerable properties of `source`, except for those in
    /// `excluded`, to an object that scripts cannot see yet.
    /// <https://tc39.es/ecma262/#sec-copydataproperties>
    pub(crate) fn copy_properties(
        &mut self,
        target: Gc<Object>,
        source: Value,
        excluded: &[PropertyKey],
    ) -> Result<(), Throw> {
        if is_nullish(source) {
            return Ok(());
        }
        let source = self.to_object(source)?;
        for key in self.property_keys(source)? {
            // A getter may have changed it.
            if !excluded.contains(&key) && self.is_enumerable(source, key)? {
                let value = self.get(source, key)?;
                self.define(target, key, value, Attributes::DEFAULT);
            }
        }
        Ok(())
    }

    /// Creates the object for the `...rest` of an object pattern. `keys` are the
    /// ones that the pattern has already, converted to property keys.
    pub(crate) fn copy_rest(&mut self, source: Value, keys: &[Value]) -> Result<Value, Throw> {
        let excluded = RootedVec::new(self);
        for key in keys {
            excluded.push(self.to_property_key(*key)?);
        }
        let rest = self.new_object(Some(self.realm.object_prototype));
        self.copy_properties(rest, source, &excluded.values())?;
        Ok(Value::from_cell(rest))
    }

    /// <https://tc39.es/ecma262/#sec-instanceofoperator>
    pub(crate) fn instance_of(&mut self, value: Value, class: Value) -> Result<bool, Throw> {
        if class.downcast::<Object>().is_some() {
            if let Some(method) = self.get_method(class, self.symbols.has_instance)? {
                return self.call(method, class, &[value]).map(to_boolean);
            }
            if is_callable(class) {
                return self.ordinary_has_instance(class, value);
            }
        }
        let message = "right side of `instanceof` is not callable";
        Err(self.throw(ErrorKind::TypeError, message))
    }

    /// <https://tc39.es/ecma262/#sec-ordinaryhasinstance>
    pub(crate) fn ordinary_has_instance(
        &mut self,
        class: Value,
        value: Value,
    ) -> Result<bool, Throw> {
        let Some(class) = class.downcast::<Object>().filter(|c| c.is_callable()) else {
            return Ok(false);
        };
        if let ObjectKind::Bound(bound) = &class.kind {
            return self.instance_of(value, Value::from_cell(bound.target));
        }
        let Some(object) = value.downcast::<Object>() else {
            return Ok(false);
        };
        let prototype = self.get(class, self.names.prototype)?;
        let Some(prototype) = prototype.downcast::<Object>() else {
            let message = "the `prototype` of the right side of `instanceof` is not an object";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        self.inherits_from(object, prototype)
    }

    /// Whether `prototype` is in the prototype chain of `object`.
    pub(crate) fn inherits_from(
        &mut self,
        object: Gc<Object>,
        prototype: Gc<Object>,
    ) -> Result<bool, Throw> {
        let mut current = self.get_prototype_of(object)?;
        while let Some(object) = current {
            if object == prototype {
                return Ok(true);
            }
            current = self.get_prototype_of(object)?;
        }
        Ok(false)
    }
}

/// Returns the accessor in a slot that is marked as one.
pub(crate) fn accessor(value: Value) -> Gc<Accessor> {
    value.downcast().expect("the slot holds an accessor")
}

/// Whether an object with the property `old` accepts a change to it.
/// <https://tc39.es/ecma262/#sec-iscompatiblepropertydescriptor>
pub(crate) fn is_compatible(is_extensible: bool, new: &Descriptor, old: Option<Slot>) -> bool {
    let Some(old) = old else {
        return is_extensible;
    };
    if old.attributes.has(Attributes::CONFIGURABLE) {
        return true;
    }
    let changes = |new: Option<Value>, old| new.is_some_and(|new| !same_value(new, old));
    let is_enumerable = old.attributes.has(Attributes::ENUMERABLE);
    if new.configurable == Some(true) || new.enumerable.is_some_and(|e| e != is_enumerable) {
        return false;
    }
    if old.attributes.has(Attributes::ACCESSOR) {
        let old = accessor(old.value);
        return !(new.is_data() || changes(new.get, old.get) || changes(new.set, old.set));
    }
    !new.is_accessor()
        && (old.attributes.has(Attributes::WRITABLE)
            || (new.writable != Some(true) && !changes(new.value, old.value)))
}

/// Whether a lookup must not go on to the prototype of an object without this property.
fn hides_rest(object: &Object, key: PropertyKey) -> bool {
    matches!(object.kind, ObjectKind::TypedArray(_)) && numeric_index(key).is_some()
}

/// Whether a property that does not exist yet can be created.
fn can_add(object: Gc<Object>, key: PropertyKey) -> bool {
    let fits = match (&object.kind, key) {
        (ObjectKind::Array(length), PropertyKey::Index(index)) => {
            index < length.value.get() || !length.is_read_only.get()
        }
        _ => true,
    };
    fits && object.is_extensible.get()
}

/// Changes the length of an array, which must be writable, and removes the
/// elements beyond it. Returns `false` if one of them cannot be removed.
fn set_array_length(object: Gc<Object>, new: u32) -> bool {
    let ObjectKind::Array(length) = &object.kind else {
        unreachable!("only arrays have this kind of length");
    };
    let result = object.elements_mut().truncate(new);
    length.value.set(match result {
        Ok(()) => new,
        Err(index) => index + 1,
    });
    result.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn objects_stay_small() {
        // With the header, this is one of the sizes of cells. A bigger variant of
        // `ObjectKind` belongs into a box.
        assert_eq!(size_of::<Object>(), 144);
        assert_eq!(
            size_of::<ObjectKind>(),
            ObjectKind::CONTENTS + size_of::<InlineSlots>()
        );
    }
}
