//! Functions of the engine that are written in JS, in `self_hosted.js`.
//!
//! Scripts see a native function that calls the one in JS, so it has the right name, length
//! and text. The code is only compiled once a script calls one of them.

use pwjs_bytecode::compile_script;
use pwjs_syntax::scope::analyze_scopes;
use pwjs_syntax::{Arena, parse_script};

use crate::builtins::{Builtin, Result, arg};
use crate::classes::private_key;
use crate::code::Source;
use crate::error::ErrorKind;
use crate::object::{Function, Object, ObjectKind};
use crate::property::{Attributes, PropertyKey};
use crate::value::Value;
use crate::vm::Vm;

const SOURCE: &str = include_str!("self_hosted.js");

const HELPERS: [(&str, u32, Builtin); 22] = [
    ("call", 2, |vm, _, args| {
        vm.call(arg(args, 0), arg(args, 1), args.get(2..).unwrap_or(&[]))
    }),
    ("accessorFunctions", 2, |vm, _, args| {
        let functions = vm.accessor_functions(arg(args, 0), arg(args, 1))?;
        let array = vm.new_array(0);
        for function in functions {
            vm.append_element(array, Some(function))?;
        }
        Ok(Value::from_cell(array))
    }),
    ("append", 2, |vm, _, args| {
        let array = arg(args, 0).downcast().expect("the caller passes an array");
        vm.append_element(array, Some(arg(args, 1)))?;
        Ok(Value::UNDEFINED)
    }),
    ("defineMethod", 5, |vm, _, args| {
        let target = arg(args, 0).downcast().expect("the caller passes a class");
        let number = |index| {
            arg(args, index)
                .as_i32()
                .expect("the caller passes a number") as u32
        };
        vm.define_decorated(target, arg(args, 1), arg(args, 2), number(3), number(4))?;
        Ok(Value::UNDEFINED)
    }),
    ("getPrivate", 2, |vm, _, args| {
        vm.get_private(arg(args, 0), private_key(arg(args, 1)))
    }),
    ("hasPrivate", 2, |vm, _, args| {
        if arg(args, 0).downcast::<Object>().is_none() {
            let message = "only objects can have private members";
            return Err(vm.throw(ErrorKind::TypeError, message));
        }
        let slot = vm.private_slot(arg(args, 0), arg(args, 1));
        Ok(Value::from_bool(slot.is_some()))
    }),
    ("privateName", 1, |vm, _, args| {
        let name = private_key(arg(args, 0)).to_string_lossy();
        Ok(vm.new_string_from(&name))
    }),
    ("setPrivate", 3, |vm, _, args| {
        vm.set_private(arg(args, 0), private_key(arg(args, 1)), arg(args, 2))?;
        Ok(Value::UNDEFINED)
    }),
    ("construct", 1, |vm, _, args| {
        vm.construct(arg(args, 0), &args[1..])
    }),
    ("createDataProperty", 3, |vm, _, args| {
        let object = vm.to_object(arg(args, 0))?;
        let key = vm.to_property_key(arg(args, 1))?;
        if !vm.create_data_property(object, key, arg(args, 2))? {
            let message = "cannot define the element";
            return Err(vm.throw(ErrorKind::TypeError, message));
        }
        Ok(Value::UNDEFINED)
    }),
    ("disposeNext", 2, |vm, _, args| {
        let next = vm.dispose_next(arg(args, 0))?;
        Ok(next.unwrap_or(arg(args, 1)))
    }),
    ("getMethod", 2, |vm, _, args| {
        let key = vm.to_property_key(arg(args, 1))?;
        let method = vm.get_method(arg(args, 0), key)?;
        Ok(method.unwrap_or(Value::UNDEFINED))
    }),
    ("isCallable", 1, |_, _, args| {
        let object = arg(args, 0).downcast::<Object>();
        Ok(Value::from_bool(
            object.is_some_and(|object| object.is_callable()),
        ))
    }),
    ("isConstructor", 1, |_, _, args| {
        let object = arg(args, 0).downcast::<Object>();
        Ok(Value::from_bool(
            object.is_some_and(|object| object.is_constructor()),
        ))
    }),
    ("isObject", 1, |_, _, args| {
        Ok(Value::from_bool(
            arg(args, 0).downcast::<Object>().is_some(),
        ))
    }),
    ("newArray", 1, |vm, _, args| {
        let length = arg(args, 0).as_f64().expect("the caller passes a number");
        let Some(length) = (length < f64::from(u32::MAX)).then_some(length as u32) else {
            return Err(vm.throw(ErrorKind::RangeError, "invalid array length"));
        };
        let array = vm.new_array(length);
        Ok(Value::from_cell(array))
    }),
    ("setLength", 2, |vm, _, args| {
        let key = vm.names.length;
        vm.set_value(arg(args, 0), key, arg(args, 1), true)?;
        Ok(Value::UNDEFINED)
    }),
    ("suppress", 2, |vm, _, args| {
        Ok(vm.new_suppressed_error(arg(args, 0), arg(args, 1)))
    }),
    ("takeResources", 1, |vm, _, args| {
        vm.take_resources(arg(args, 0))
    }),
    ("toLength", 1, |vm, _, args| {
        Ok(Value::from_f64(vm.to_length(arg(args, 0))?))
    }),
    ("toObject", 1, |vm, _, args| {
        Ok(Value::from_cell(vm.to_object(arg(args, 0))?))
    }),
    ("typeError", 1, |vm, _, args| {
        let message = vm.to_js_string(arg(args, 0))?.to_string_lossy();
        Err(vm.throw(ErrorKind::TypeError, message))
    }),
];

impl Vm {
    /// Calls the function `name` in `self_hosted.js`.
    pub(crate) fn call_self_hosted(&mut self, name: &str, this: Value, args: &[Value]) -> Result {
        let key = self.key_from_str(name);
        let function = self.self_hosted_function(key)?;
        self.call(function, this, args)
    }

    pub(crate) fn self_hosted_function(&mut self, name: PropertyKey) -> Result {
        if self.realm.self_hosted.is_undefined() {
            self.realm.self_hosted = self.load_self_hosted()?;
        }
        self.get_value(self.realm.self_hosted, name)
    }

    fn load_self_hosted(&mut self) -> Result {
        let arena = Arena::new();
        let program = parse_script(&arena, SOURCE).expect("the source is valid");
        let scopes = analyze_scopes(&program).expect("the source is valid");
        let code = compile_script(&program, &scopes).expect("the source is valid");
        let source = std::rc::Rc::new(Source::new("<builtin>", SOURCE));
        let code = self.without_gc(|vm| vm.load(code, &source));
        let structure = self.null_structure;
        let script = ObjectKind::Function(Function::new(code, None));
        let script = self.alloc(Object::new(structure, script));
        let init = self.execute(script, Value::UNDEFINED, &[], Value::UNDEFINED)?;
        let helpers = self.new_object(None);
        self.define_methods(helpers, &HELPERS);
        for (name, key) in [
            ("asyncIterator", self.symbols.async_iterator),
            ("iterator", self.symbols.iterator),
        ] {
            let name = self.key_from_str(name);
            let value = self.key_to_value(key);
            self.define(helpers, name, value, Attributes::DEFAULT);
        }
        self.call(init, Value::UNDEFINED, &[Value::from_cell(helpers)])
    }
}
