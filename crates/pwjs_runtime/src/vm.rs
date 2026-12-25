use std::rc::Rc;

use pwjs_bytecode::{CodeBlock, GlobalKind};
use pwjs_gc::{Cell, Gc, Heap};

use crate::cells::{Function, JsString, NativeFunction};
use crate::code::Code;
use crate::error::{Error, ErrorKind, Throw};
use crate::globals::{Global, GlobalState, Globals};
use crate::stack::Stack;
use crate::value::Value;

/// Runs bytecode and owns everything it creates.
///
/// Values from a VM must not be used after it is dropped, nor in another VM.
pub struct Vm {
    pub(crate) heap: Heap,
    pub(crate) stack: Stack,
    pub(crate) globals: Globals,
    pub(crate) type_names: TypeNames,
    /// Set while a [`Throw`] is on its way.
    pub(crate) error: Option<Error>,
}

/// The results of `typeof`.
pub(crate) struct TypeNames {
    pub undefined: Value,
    pub object: Value,
    pub boolean: Value,
    pub number: Value,
    pub string: Value,
    pub function: Value,
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

impl Vm {
    pub fn new() -> Self {
        let mut heap = Heap::new();
        let mut name = |text: &str| {
            let units: Vec<u16> = text.encode_utf16().collect();
            Value::from_cell(alloc(&mut heap, JsString::new(units)))
        };
        let type_names = TypeNames {
            undefined: name("undefined"),
            object: name("object"),
            boolean: name("boolean"),
            number: name("number"),
            string: name("string"),
            function: name("function"),
        };
        let mut vm = Self {
            heap,
            stack: Stack::new(),
            globals: Globals::default(),
            type_names,
            error: None,
        };
        let constants = [
            ("undefined", Value::UNDEFINED),
            ("NaN", Value::from_f64(f64::NAN)),
            ("Infinity", Value::from_f64(f64::INFINITY)),
        ];
        for (name, value) in constants {
            let state = GlobalState::Property {
                writable: false,
                deletable: false,
            };
            vm.set_global(name, state, value);
        }
        vm
    }

    pub(crate) fn alloc<T: Cell>(&mut self, value: T) -> Gc<T> {
        alloc(&mut self.heap, value)
    }

    pub(crate) fn new_string(&mut self, units: impl Into<Box<[u16]>>) -> Value {
        Value::from_cell(self.alloc(JsString::new(units)))
    }

    fn set_global(&mut self, name: &str, state: GlobalState, value: Value) {
        let name: Vec<u16> = name.encode_utf16().collect();
        let index = self.globals.index_of(&name);
        *self.globals.get_mut(index) = Global { state, value };
    }

    /// Defines a global function that calls back into the host.
    pub fn define_function(&mut self, name: &str, call: impl Fn(&[Value]) -> Value + 'static) {
        let function = self.alloc(NativeFunction {
            name: name.to_owned(),
            call: Box::new(call),
        });
        let state = GlobalState::Property {
            writable: true,
            deletable: true,
        };
        self.set_global(name, state, Value::from_cell(function));
    }

    /// Records an error. The caller returns the result to the interpreter.
    pub(crate) fn throw(&mut self, kind: ErrorKind, message: impl Into<String>) -> Throw {
        self.error = Some(Error {
            kind,
            message: message.into(),
            position: None,
        });
        Throw
    }

    /// Runs a compiled script and returns its completion value. `source` is the
    /// text it was compiled from.
    ///
    /// # Panics
    ///
    /// Panics if `code` is malformed, which the compiler never produces.
    pub fn run_script(&mut self, code: CodeBlock, source: &str) -> Result<Value, Error> {
        if let Err(message) = code.verify() {
            panic!("malformed bytecode: {message}");
        }
        let result = self.declare_globals(&code).and_then(|()| {
            let code: Gc<Code> = self.load(code, &Rc::from(source));
            let function = self.alloc(Function { code, env: None });
            self.execute(function)
        });
        result.map_err(|Throw| self.error.take().expect("a throw records its error"))
    }

    /// <https://tc39.es/ecma262/#sec-globaldeclarationinstantiation>
    fn declare_globals(&mut self, code: &CodeBlock) -> Result<(), Throw> {
        let declarations = code.globals.iter().map(|global| {
            let name: Vec<u16> = global.name.encode_utf16().collect();
            (self.globals.index_of(&name), global)
        });
        let declarations: Vec<_> = declarations.collect();
        // Check everything first, so that a failure declares nothing.
        for (index, global) in &declarations {
            let result = match global.kind {
                GlobalKind::Var => self.globals.check_var(*index, false),
                GlobalKind::Function => self.globals.check_var(*index, true),
                GlobalKind::Let | GlobalKind::Const => self.globals.check_lexical(*index),
            };
            if let Err((kind, problem)) = result {
                return Err(self.throw(kind, format!("`{}` {problem}", global.name)));
            }
        }
        for (index, global) in declarations {
            match global.kind {
                GlobalKind::Var | GlobalKind::Function => self.globals.declare_var(index),
                GlobalKind::Let => self.globals.declare_lexical(index, false),
                GlobalKind::Const => self.globals.declare_lexical(index, true),
            }
        }
        Ok(())
    }
}

fn alloc<T: Cell>(heap: &mut Heap, value: T) -> Gc<T> {
    // SAFETY: the heap belongs to a `Vm`, whose documentation passes the
    // condition on. Nothing in this crate outlives the VM it came from.
    unsafe { heap.alloc(value) }
}
