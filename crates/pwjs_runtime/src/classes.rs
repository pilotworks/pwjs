//! The instructions for classes: <https://tc39.es/ecma262/#sec-class-definitions>
//!
//! A private member is a property whose key is a private name. The only code that gets
//! hold of such a key is inside the class. Private methods become properties of each
//! instance, like fields.

use pwjs_bytecode::Op;
use pwjs_gc::Gc;

use crate::builtins::arg;
use crate::cells::{JsString, Symbol};
use crate::error::{ErrorKind, Throw};
use crate::interpreter::{describe, object};
use crate::object::{ClassData, ClosureCall, Function, Object, ObjectKind, accessor};
use crate::property::{Attributes, PropertyKey, Slot};
use crate::stack::Frame;
use crate::value::Value;
use crate::vm::Vm;

impl Vm {
    /// Runs one of the instructions for classes, except for those that call JS
    /// functions. `word` is the word after the registers, if the instruction has one.
    ///
    /// # Safety
    ///
    /// `frame` must be on the stack, and the operands must be from an instruction of its
    /// code.
    #[inline(never)]
    pub(crate) unsafe fn class_op(
        &mut self,
        op: Op,
        frame: Frame,
        [a, b, c]: [u32; 3],
        word: u32,
    ) -> Result<(), Throw> {
        // SAFETY: `CodeBlock::verify` checked the registers, including the second one of
        // those that come in pairs.
        let get = |register| unsafe { frame.get(register) };
        // SAFETY: as above.
        let set = |register, value| unsafe { frame.set(register, value) };
        // SAFETY: the frame is on the stack.
        let (code, callee) = unsafe { (frame.code(), frame.callee()) };
        match op {
            Op::LoadNewTarget => {
                // SAFETY: as above.
                set(a, unsafe { frame.new_target() });
            }
            Op::LoadHomeObject => {
                let home = callee.as_function().and_then(|f| f.home.get());
                let home = home.expect("the compiler sets it if the code uses it");
                set(a, Value::from_cell(home));
            }
            Op::SetHomeObject => {
                let function = object(get(a));
                function.slots.mark_dirty();
                let function = function.as_function().expect("methods are functions");
                function.set_home(object(get(b)));
            }
            Op::NewClass => {
                let env = get(b).downcast();
                let function = Function::new(code.functions[word as usize], env);
                let (class, prototype) = self.new_class(function, get(c), get(a + 1))?;
                set(a, Value::from_cell(class));
                set(a + 1, Value::from_cell(prototype));
            }
            Op::DefineMethod => self.define_class_method(object(get(a)), get(b), get(c), word)?,
            Op::DefineField => {
                let key = self.to_property_key(get(b))?;
                self.create_property(object(get(a)), key, get(c))?;
            }

            Op::LoadHelper => {
                let name = code.keys[word as usize].expect("the constant is a name");
                set(a, self.self_hosted_function(name)?);
            }
            Op::NewPrivateName => {
                let description = code.constants[word as usize].downcast::<JsString>();
                let name = self.alloc(Symbol {
                    description,
                    is_registered: false,
                    is_private: true,
                });
                set(a, Value::from_cell(name));
            }
            Op::DefinePrivateMethod => {
                let (target, key) = (object(get(a)), private_key(get(b)));
                let old = self.own_property(target, key);
                let slot = self.private_method(old, get(c), word);
                self.define(target, key, slot.value, slot.attributes);
            }
            Op::AddPrivateMethod => {
                let (class, key) = (object(get(a)), private_key(get(b)));
                let class = class_data(&class);
                let old = class.private_method(key);
                let slot = self.private_method(old, get(c), word);
                class.set_private_method(key, slot);
            }
            Op::DefinePrivateField => {
                let (target, key) = (object(get(a)), private_key(get(b)));
                self.add_private(target, key, get(c), Attributes::WRITABLE)?;
            }
            Op::GetPrivate => set(a, self.get_private(get(b), private_key(get(c)))?),
            Op::SetPrivate => self.set_private(get(a), private_key(get(b)), get(c))?,
            Op::SetFieldInitializer => {
                class_data(&object(get(a))).set_initializer(object(get(b)));
            }

            Op::CheckConstructs => {
                // SAFETY: as above.
                if !unsafe { frame.constructs() } {
                    let class = describe(Value::from_cell(callee));
                    let message = format!("the class {class} needs `new`");
                    return Err(self.throw(ErrorKind::TypeError, message));
                }
            }
            Op::GetSuperConstructor => {
                let parent = object(get(b)).prototype();
                set(a, parent.map_or(Value::NULL, Value::from_cell));
            }
            Op::CheckSuperNotCalled => {
                if !get(a).is_empty() {
                    let message = "`super()` was already called";
                    return Err(self.throw(ErrorKind::ReferenceError, message));
                }
            }
            Op::ConstructorResult => set(a, self.constructor_result(get(b), get(c))?),
            Op::LoadSuperBase => {
                let base = object(get(b)).prototype();
                set(a, base.map_or(Value::NULL, Value::from_cell));
            }
            Op::GetSuper => {
                let (base, this) = (get(b), get(b + 1));
                let key = self.to_property_key(get(c))?;
                let base = self.check_super(base, key)?;
                set(a, self.get_with_receiver(base, key, this)?);
            }
            Op::SetSuper => {
                let (base, this) = (get(a), get(a + 1));
                let key = self.to_property_key(get(b))?;
                let base = self.check_super(base, key)?;
                // SAFETY: as above. The caller saved the position.
                let strict = code.is_strict_at(unsafe { frame.saved_pc() });
                if !self.set(base, key, get(c), this)? && strict {
                    let message = format!("cannot assign to `{}`", key.to_string_lossy());
                    return Err(self.throw(ErrorKind::TypeError, message));
                }
            }
            Op::ThrowDeleteSuper => {
                let message = "cannot delete a property of `super`";
                return Err(self.throw(ErrorKind::ReferenceError, message));
            }
            _ => unreachable!("{op:?} is not one of these"),
        }
        Ok(())
    }

    /// Creates a class with its prototype. `parent` is empty for one without `extends`.
    /// `key` is what to name it after, or empty if the code has the name.
    fn new_class(
        &mut self,
        function: Function,
        parent: Value,
        key: Value,
    ) -> Result<(Gc<Object>, Gc<Object>), Throw> {
        let mut class_parent = self.realm.function_prototype;
        let mut prototype_parent = Some(self.realm.object_prototype);
        if parent.is_null() {
            prototype_parent = None;
        } else if !parent.is_empty() {
            let object = parent.downcast::<Object>().filter(|o| o.is_constructor());
            let Some(object) = object else {
                let message = format!("a class cannot extend {}", describe(parent));
                return Err(self.throw(ErrorKind::TypeError, message));
            };
            class_parent = object;
            let prototype = self.get(object, self.names.prototype)?;
            prototype_parent = prototype.downcast::<Object>();
            if prototype_parent.is_none() && !prototype.is_null() {
                let message = "the `prototype` of the parent class is not an object or null";
                return Err(self.throw(ErrorKind::TypeError, message));
            }
        }
        let prototype = self.new_object(prototype_parent);
        if !key.is_empty() {
            function.name.set(Some(self.function_name("", key)?));
        }
        function.set_home(prototype);
        let structure = self.root_structure(Some(class_parent));
        let class = self.alloc(Object::new(structure, ObjectKind::Function(function)));
        let value = Value::from_cell(prototype);
        self.define(class, self.names.prototype, value, Attributes::NONE);
        let value = Value::from_cell(class);
        self.define(prototype, self.names.constructor, value, Attributes::HIDDEN);
        Ok((class, prototype))
    }

    /// `kind` is the operand of `DefineMethod`.
    fn define_class_method(
        &mut self,
        target: Gc<Object>,
        key: Value,
        function: Value,
        kind: u32,
    ) -> Result<(), Throw> {
        let key = self.to_property_key(key)?;
        // Only the `prototype` of the class cannot be replaced.
        let old = self.own_property(target, key);
        if old.is_some_and(|slot| !slot.attributes.has(Attributes::CONFIGURABLE)) {
            let message = format!("cannot define `{}`", key.to_string_lossy());
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        if kind == 0 {
            self.define(target, key, function, Attributes::HIDDEN);
        } else {
            self.define_accessor(target, key, function, kind == 1, Attributes::NONE);
        }
        Ok(())
    }

    /// <https://tc39.es/ecma262/#sec-ecmascript-function-objects-construct-argumentslist-newtarget>
    fn constructor_result(&mut self, value: Value, this: Value) -> Result<Value, Throw> {
        if value.downcast::<Object>().is_some() {
            return Ok(value);
        }
        if !value.is_undefined() {
            let message = "the constructor of a derived class can only return an object";
            return Err(self.throw_in_caller(ErrorKind::TypeError, message));
        }
        if this.is_empty() {
            let message = "the constructor has to call `super()`";
            return Err(self.throw_in_caller(ErrorKind::ReferenceError, message));
        }
        Ok(this)
    }

    /// Throws an error of the realm that called the running function.
    fn throw_in_caller(&mut self, kind: ErrorKind, message: &str) -> Throw {
        // SAFETY: the top frame and its callers are on the stack.
        let caller = self.top_frame.and_then(|frame| unsafe { frame.caller() });
        // SAFETY: as above.
        let realm = caller.map_or(0, |caller| unsafe { caller.code() }.realm);
        let current = self.realm.id;
        self.switch_realm(realm);
        let error = self.throw(kind, message);
        self.switch_realm(current);
        error
    }

    fn check_super(&mut self, base: Value, key: PropertyKey) -> Result<Gc<Object>, Throw> {
        if let Some(base) = base.downcast() {
            return Ok(base);
        }
        let key = key.to_string_lossy();
        let message = format!("cannot use `super.{key}`, as there is no prototype");
        Err(self.throw(ErrorKind::TypeError, message))
    }

    /// Adds the private methods of `class` to a new instance. Returns the function that
    /// creates the fields, if there is one.
    /// <https://tc39.es/ecma262/#sec-initializeinstanceelements>
    pub(crate) fn start_instance(
        &mut self,
        instance: Gc<Object>,
        class: Gc<Object>,
    ) -> Result<Option<Gc<Object>>, Throw> {
        let class = class_data(&class);
        for (key, slot) in class.private_methods.borrow().iter() {
            self.add_private(instance, *key, slot.value, slot.attributes)?;
        }
        Ok(class.initializer.get())
    }

    // Private members

    /// Defines a method of a class like the instructions do, for `self_hosted.js`. `place` is 0
    /// for a public one, 1 for a private one of `target`, and 2 for one of its instances.
    pub(crate) fn define_decorated(
        &mut self,
        target: Gc<Object>,
        key: Value,
        function: Value,
        kind: u32,
        place: u32,
    ) -> Result<(), Throw> {
        if place == 0 {
            return self.define_class_method(target, key, function, kind);
        }
        let key = private_key(key);
        if place == 1 {
            let old = self.own_property(target, key);
            let slot = self.private_method(old, function, kind);
            self.define(target, key, slot.value, slot.attributes);
        } else {
            let class = class_data(&target);
            let slot = self.private_method(class.private_method(key), function, kind);
            class.set_private_method(key, slot);
        }
        Ok(())
    }

    /// Creates the getter and the setter of an `accessor` for the private name `storage`.
    pub(crate) fn accessor_functions(
        &mut self,
        key: Value,
        storage: Value,
    ) -> Result<[Value; 2], Throw> {
        let get: ClosureCall =
            |vm, values, this, _| vm.get_private(this, private_key(values[0].get()));
        let set: ClosureCall = |vm, values, this, args| {
            vm.set_private(this, private_key(values[0].get()), arg(args, 0))?;
            Ok(Value::UNDEFINED)
        };
        let get = self.new_closure("", 0, &[storage], get);
        let set = self.new_closure("", 1, &[storage], set);
        for (function, prefix) in [(get, "get "), (set, "set ")] {
            let name = self.function_name(prefix, key)?;
            let name_key = self.names.name;
            self.define(object(function), name_key, name, Attributes::CONFIGURABLE);
        }
        Ok([get, set])
    }

    /// Returns the property for a private method, getter or setter.
    fn private_method(&mut self, old: Option<Slot>, function: Value, kind: u32) -> Slot {
        if kind == 0 {
            let (value, attributes) = (function, Attributes::NONE);
            return Slot { value, attributes };
        }
        Slot {
            value: self.with_accessor(old, function, kind == 1),
            attributes: Attributes::ACCESSOR,
        }
    }

    /// <https://tc39.es/ecma262/#sec-privatefieldadd>
    fn add_private(
        &mut self,
        target: Gc<Object>,
        key: PropertyKey,
        value: Value,
        attributes: Attributes,
    ) -> Result<(), Throw> {
        // Possible if a constructor returns an object that was initialized before.
        if self.own_property(target, key).is_some() {
            let message = format!("the object already has `{}`", key.to_string_lossy());
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        if !target.is_extensible.get() {
            let message = format!("cannot add `{}` to the object", key.to_string_lossy());
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        self.define(target, key, value, attributes);
        Ok(())
    }

    /// Returns the object and the property for a private name, if that is there.
    pub(crate) fn private_slot(&mut self, base: Value, name: Value) -> Option<(Gc<Object>, Slot)> {
        let object = base.downcast::<Object>()?;
        let key = PropertyKey::Symbol(name.downcast()?);
        Some((object, self.own_property(object, key)?))
    }

    fn find_private(&mut self, base: Value, key: PropertyKey) -> Result<(Gc<Object>, Slot), Throw> {
        if let Some(object) = base.downcast::<Object>()
            && let Some(slot) = self.own_property(object, key)
        {
            return Ok((object, slot));
        }
        let message = format!("{} has no `{}`", describe(base), key.to_string_lossy());
        Err(self.throw(ErrorKind::TypeError, message))
    }

    /// <https://tc39.es/ecma262/#sec-privateget>
    pub(crate) fn get_private(&mut self, base: Value, key: PropertyKey) -> Result<Value, Throw> {
        let (_, slot) = self.find_private(base, key)?;
        if slot.attributes.has(Attributes::ACCESSOR) && accessor(slot.value).get.is_undefined() {
            let message = format!("`{}` has no getter", key.to_string_lossy());
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        self.slot_value(slot, base)
    }

    /// <https://tc39.es/ecma262/#sec-privateset>
    pub(crate) fn set_private(
        &mut self,
        base: Value,
        key: PropertyKey,
        value: Value,
    ) -> Result<(), Throw> {
        let (object, slot) = self.find_private(base, key)?;
        if slot.attributes.has(Attributes::ACCESSOR) {
            let setter = accessor(slot.value).set;
            if !setter.is_undefined() {
                return self.call(setter, base, &[value]).map(drop);
            }
        } else if slot.attributes.has(Attributes::WRITABLE) {
            self.define(object, key, value, slot.attributes);
            return Ok(());
        }
        let message = format!("cannot assign to `{}`", key.to_string_lossy());
        Err(self.throw(ErrorKind::TypeError, message))
    }
}

impl Function {
    /// The caller has to mark the slots of the object as dirty, if this is not a class.
    pub fn set_home(&self, home: Gc<Object>) {
        self.home.set(Some(home));
    }
}

impl ClassData {
    fn set_initializer(&self, function: Gc<Object>) {
        self.initializer.set(Some(function));
    }

    fn private_method(&self, key: PropertyKey) -> Option<Slot> {
        let methods = self.private_methods.borrow();
        let method = methods.iter().find(|(other, _)| *other == key);
        method.map(|(_, slot)| *slot)
    }

    fn set_private_method(&self, key: PropertyKey, slot: Slot) {
        let mut methods = self.private_methods.borrow_mut();
        match methods.iter_mut().find(|(other, _)| *other == key) {
            Some((_, old)) => *old = slot,
            None => methods.push((key, slot)),
        }
    }
}

/// For registers where the compiler put the constructor of a class.
fn class_data(class: &Gc<Object>) -> &ClassData {
    let function = class.as_function();
    let data = function.and_then(|function| function.class.as_deref());
    data.expect("the register holds the constructor of a class")
}

/// For registers where the compiler put a private name.
pub(crate) fn private_key(name: Value) -> PropertyKey {
    let name = name.downcast::<Symbol>();
    PropertyKey::Symbol(name.expect("the register holds a private name"))
}
