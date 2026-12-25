use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::ptr::NonNull;
use std::rc::Rc;

use pwjs_bytecode::{CodeBlock, GlobalKind};
use pwjs_gc::{Cell, Gc, Heap, StackBase};
use pwjs_syntax::stack;

use crate::cells::{JsString, Symbol};
use crate::code::Source;
use crate::error::{Error, Pending, Throw};
use crate::globals::Globals;
use crate::object::{Function, NativeFunction, Object, ObjectKind};
use crate::promises::Jobs;
use crate::property::{Attributes, Names, PropertyKey};
use crate::regexps::RegExpCache;
use crate::rooted::{RootLists, RootedVec};
use crate::stack::{Frame, Stack};
use crate::structure::Structure;
use crate::symbols::WellKnownSymbols;
use crate::value::Value;

/// Runs bytecode and owns everything it creates.
///
/// Values from a VM must not be used after it is dropped, nor in another VM.
pub struct Vm {
    pub(crate) heap: Heap,
    pub(crate) stack: Stack,
    /// Where the next frame goes when native code calls a function.
    pub(crate) stack_top: NonNull<u64>,
    /// While a script runs, the part of the native stack to scan for roots.
    pub(crate) stack_base: Option<StackBase>,
    pub(crate) gc_pauses: u32,
    pub(crate) root_lists: RootLists,
    pub(crate) globals: Globals,
    pub(crate) type_names: TypeNames,
    /// The unique cell for each string that is a property key.
    pub(crate) atoms: HashMap<Box<[u16]>, Gc<JsString>>,
    pub(crate) names: Names,
    /// The structure for objects without a prototype.
    pub(crate) null_structure: Gc<Structure>,
    pub(crate) global_object: Gc<Object>,
    pub(crate) object_prototype: Gc<Object>,
    pub(crate) function_prototype: Gc<Object>,
    pub(crate) array_prototype: Gc<Object>,
    /// `Array` itself.
    pub(crate) array_class: Option<Gc<Object>>,
    /// Throws for the `callee` of a strict `arguments` object.
    pub(crate) throw_type_error: Value,
    /// The arrays being joined, to notice one that contains itself.
    pub(crate) joining: Vec<Gc<Object>>,
    pub(crate) number_prototype: Gc<Object>,
    pub(crate) string_prototype: Gc<Object>,
    pub(crate) boolean_prototype: Gc<Object>,
    pub(crate) symbol_prototype: Gc<Object>,
    pub(crate) symbols: WellKnownSymbols,
    /// The symbols that `Symbol.for` created.
    pub(crate) symbol_registry: HashMap<Box<[u16]>, Gc<Symbol>>,
    pub(crate) iterator_prototype: Gc<Object>,
    pub(crate) array_iterator_prototype: Gc<Object>,
    /// The original `next` method of array iterators.
    pub(crate) array_iterator_next: Value,
    /// The original `Array.prototype.values`, which `arguments` objects use too.
    pub(crate) array_values: Value,
    pub(crate) string_iterator_prototype: Gc<Object>,
    /// `Promise` itself.
    pub(crate) promise_class: Value,
    /// `RegExp` itself.
    pub(crate) regexp_class: Value,
    /// The original `RegExp.prototype.exec`.
    pub(crate) regexp_exec: Value,
    pub(crate) regexp_cache: RegExpCache,
    /// `ArrayBuffer` and `SharedArrayBuffer` themselves.
    pub(crate) buffer_classes: [Value; 2],
    /// The prototype and constructor for each `ElementKind`.
    pub(crate) typed_arrays: Vec<(Gc<Object>, Gc<Object>)>,
    /// The targets of `WeakRef`s that the current job has seen.
    pub(crate) kept_alive: Vec<Value>,
    /// All `FinalizationRegistry` objects that are still alive.
    pub(crate) registries: Vec<Gc<Object>>,
    /// The microtasks to run once the current script or job is done.
    pub(crate) jobs: Jobs,
    /// Promises that nothing had handled when they were rejected.
    pub(crate) rejections: Vec<Gc<Object>>,
    /// The original `eval`.
    pub(crate) eval_function: Value,
    /// See [`Self::proto`].
    pub(crate) protos: [Gc<Object>; Proto::COUNT],
    /// The prototypes for `ErrorKind::CLASSES`.
    pub(crate) error_prototypes: [Gc<Object>; 7],
    /// The frame of the innermost JS function that is running.
    pub(crate) top_frame: Option<Frame>,
    pub(crate) random_state: u64,
    /// What `new.target` is for the native constructor that is about to run, if that
    /// is not the constructor itself. See [`Self::instance_prototype`].
    pub(crate) native_new_target: Option<Gc<Object>>,
    /// Set while a [`Throw`] is on its way.
    pub(crate) pending: Option<Pending>,
}

/// The prototypes that only the code of the builtins uses.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Proto {
    AggregateError,
    ArrayBuffer,
    AsyncFromSyncIterator,
    AsyncFunction,
    AsyncGenerator,
    AsyncGeneratorFunction,
    AsyncIterator,
    BigInt,
    DataView,
    Date,
    FinalizationRegistry,
    Generator,
    GeneratorFunction,
    IteratorHelper,
    Map,
    MapIterator,
    Promise,
    RegExp,
    RegExpStringIterator,
    Set,
    SetIterator,
    SharedArrayBuffer,
    TypedArray,
    WeakMap,
    WeakRef,
    WeakSet,
    WrappedIterator,
}

impl Proto {
    const COUNT: usize = Self::WrappedIterator as usize + 1;
}

/// The results of `typeof`.
pub(crate) struct TypeNames {
    pub undefined: Value,
    pub object: Value,
    pub boolean: Value,
    pub number: Value,
    pub string: Value,
    pub function: Value,
    pub symbol: Value,
    pub bigint: Value,
}

impl TypeNames {
    pub fn all(&self) -> [Value; 8] {
        [
            self.undefined,
            self.object,
            self.boolean,
            self.number,
            self.string,
            self.function,
            self.symbol,
            self.bigint,
        ]
    }
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

impl Vm {
    pub fn new() -> Self {
        let mut heap = Heap::new();
        let mut atoms = HashMap::new();
        let mut atom = |text: &str| {
            let units: Box<[u16]> = text.encode_utf16().collect();
            let string = alloc(&mut heap, JsString::new(units.clone()));
            string.key.set(Some(PropertyKey::String(string)));
            atoms.insert(units, string);
            string
        };
        let mut name = |text: &str| Value::from_cell(atom(text));
        let type_names = TypeNames {
            undefined: name("undefined"),
            object: name("object"),
            boolean: name("boolean"),
            number: name("number"),
            string: name("string"),
            function: name("function"),
            symbol: name("symbol"),
            bigint: name("bigint"),
        };
        let names = Names::new(|text| PropertyKey::String(atom(text)));
        let empty = Value::from_cell(atom(""));
        let symbols = WellKnownSymbols::new(|description| {
            let units: Vec<u16> = description.encode_utf16().collect();
            let description = Some(alloc(&mut heap, JsString::new(units)));
            let is_registered = false;
            let symbol = Symbol {
                description,
                is_registered,
                is_private: false,
            };
            alloc(&mut heap, symbol)
        });

        let null_structure = alloc(&mut heap, Structure::root(None));
        let object_prototype = Object::new(null_structure, ObjectKind::Ordinary);
        let object_prototype = alloc(&mut heap, object_prototype);
        let structure = alloc(&mut heap, Structure::root(Some(object_prototype)));
        object_prototype.structure_for_children.set(Some(structure));
        let mut object = |kind| alloc(&mut heap, Object::new(structure, kind));
        // The spec makes this one a function, for old code that calls it.
        let function_prototype = object(ObjectKind::Native(NativeFunction {
            name: String::new(),
            length: 0,
            is_constructor: false,
            call: Box::new(|_, _, _| Ok(Value::UNDEFINED)),
        }));
        let array_prototype = object(ObjectKind::Array(Default::default()));
        let number_prototype = object(ObjectKind::Primitive(Value::from_i32(0)));
        let string_prototype = object(ObjectKind::Primitive(empty));
        let boolean_prototype = object(ObjectKind::Primitive(Value::FALSE));
        let symbol_prototype = object(ObjectKind::Ordinary);
        let global_object = object(ObjectKind::Global);
        let protos = [(); Proto::COUNT].map(|()| object(ObjectKind::Ordinary));
        let iterator_prototype = object(ObjectKind::Ordinary);
        // All others inherit from the first one.
        let error_prototype = object(ObjectKind::Ordinary);
        let structure = alloc(&mut heap, Structure::root(Some(error_prototype)));
        error_prototype.structure_for_children.set(Some(structure));
        let mut error_prototypes = [error_prototype; 7];
        for prototype in &mut error_prototypes[1..] {
            *prototype = alloc(&mut heap, Object::new(structure, ObjectKind::Ordinary));
        }

        let structure = alloc(&mut heap, Structure::root(Some(iterator_prototype)));
        iterator_prototype
            .structure_for_children
            .set(Some(structure));
        let [array_iterator_prototype, string_iterator_prototype] =
            [(); 2].map(|()| alloc(&mut heap, Object::new(structure, ObjectKind::Ordinary)));

        let stack = Stack::new();
        let mut vm = Self {
            heap,
            stack_top: stack.bottom(),
            stack,
            stack_base: None,
            gc_pauses: 0,
            root_lists: RootLists::default(),
            globals: Globals::default(),
            type_names,
            atoms,
            names,
            null_structure,
            global_object,
            object_prototype,
            function_prototype,
            array_prototype,
            array_class: None,
            throw_type_error: Value::UNDEFINED,
            joining: Vec::new(),
            number_prototype,
            string_prototype,
            boolean_prototype,
            symbol_prototype,
            symbols,
            symbol_registry: HashMap::new(),
            iterator_prototype,
            array_iterator_prototype,
            array_iterator_next: Value::UNDEFINED,
            array_values: Value::UNDEFINED,
            string_iterator_prototype,
            promise_class: Value::UNDEFINED,
            regexp_class: Value::UNDEFINED,
            regexp_exec: Value::UNDEFINED,
            regexp_cache: RegExpCache::default(),
            buffer_classes: [Value::UNDEFINED; 2],
            typed_arrays: Vec::new(),
            kept_alive: Vec::new(),
            registries: Vec::new(),
            jobs: Jobs::default(),
            rejections: Vec::new(),
            eval_function: Value::UNDEFINED,
            protos,
            error_prototypes,
            top_frame: None,
            native_new_target: None,
            pending: None,
            // The standard library seeds its hash maps with random numbers.
            random_state: RandomState::new().hash_one(0) | 1,
        };
        vm.install_builtins();
        // For debugging: collect before every Nth allocation.
        let stress = std::env::var("PWJS_GC_STRESS").ok();
        vm.set_gc_stress(stress.and_then(|interval| interval.parse().ok()));
        vm
    }

    pub(crate) fn proto(&self, proto: Proto) -> Gc<Object> {
        self.protos[proto as usize]
    }

    /// Collects garbage before every `interval`th allocation, or only when needed
    /// for `None`. This finds missing roots, but is very slow.
    pub fn set_gc_stress(&mut self, interval: Option<u32>) {
        self.heap.set_stress(interval);
    }

    /// Returns roughly how much memory objects take up, garbage included.
    pub fn heap_bytes(&self) -> usize {
        self.heap.bytes()
    }

    pub(crate) fn new_string(&mut self, units: impl Into<Box<[u16]>>) -> Value {
        Value::from_cell(self.alloc(JsString::new(units)))
    }

    pub(crate) fn new_string_from(&mut self, text: &str) -> Value {
        self.new_string(text.encode_utf16().collect::<Vec<_>>())
    }

    /// Defines a global function that calls back into the host.
    pub fn define_function(&mut self, name: &str, call: impl Fn(&[Value]) -> Value + 'static) {
        let function = self.new_native(NativeFunction {
            name: name.to_owned(),
            length: 0,
            is_constructor: false,
            call: Box::new(move |_, _, args| Ok(call(args))),
        });
        let key = self.key_from_str(name);
        let value = Value::from_cell(function);
        self.define(self.global_object, key, value, Attributes::HIDDEN);
    }

    /// Defines a global function that converts its arguments to strings and passes
    /// them to the host, with spaces in between.
    pub fn define_print(&mut self, name: &str, print: impl Fn(&str) + 'static) {
        let call = move |vm: &mut Self, _, args: &[Value]| {
            let mut line = Vec::new();
            for (i, arg) in args.iter().enumerate() {
                if i > 0 {
                    line.push(u16::from(b' '));
                }
                vm.append_string(*arg, &mut line)?;
            }
            print(&String::from_utf16_lossy(&line));
            Ok(Value::UNDEFINED)
        };
        let function = self.new_native(NativeFunction {
            name: name.to_owned(),
            length: 0,
            is_constructor: false,
            call: Box::new(call),
        });
        let key = self.key_from_str(name);
        let value = Value::from_cell(function);
        self.define(self.global_object, key, value, Attributes::HIDDEN);
    }

    /// Returns the errors of promises that were rejected without anything handling that,
    /// since the last call.
    pub fn take_unhandled_rejections(&mut self) -> Vec<Error> {
        StackBase::enter(|base| {
            self.stack_base = Some(base);
            let errors = stack::enter(|| self.take_rejections());
            self.stack_base = None;
            errors
        })
    }

    /// Runs a compiled script, then all microtasks, and returns its completion value. `source` is the
    /// text it was compiled from, and `name` identifies it in stack traces.
    ///
    /// # Panics
    ///
    /// Panics if `code` is malformed, which the compiler never produces.
    pub fn run_script(
        &mut self,
        code: CodeBlock,
        source: &str,
        name: &str,
    ) -> Result<Value, Error> {
        if let Err(message) = code.verify() {
            panic!("malformed bytecode: {message}");
        }
        StackBase::enter(|base| {
            self.stack_base = Some(base);
            let source = Source::new(name, source);
            let result = stack::enter(|| {
                let result = self.run_verified(code, source);
                if let Err(Throw) = result {
                    // Microtasks run even if the script failed, but not after errors that
                    // scripts cannot catch.
                    let failure = self.pending.take();
                    if let Some(Pending::Exception(value, _)) = failure {
                        // Nothing else keeps it in the meantime.
                        let keep = RootedVec::new(self);
                        keep.push(value);
                        self.run_jobs()?;
                    }
                    self.pending = failure;
                    return Err(Throw);
                }
                self.run_jobs()?;
                result
            });
            let result = result.map_err(|Throw| self.take_error());
            self.stack_base = None;
            result
        })
    }

    fn run_verified(&mut self, code: CodeBlock, source: Source) -> Result<Value, Throw> {
        self.declare_globals(&code)?;
        // Constants and nested functions are in vectors until this is done.
        let code = self.without_gc(|vm| vm.load(code, &Rc::new(source)));
        let function = Function::new(code, None);
        let structure = self.null_structure;
        let function = self.alloc(Object::new(structure, ObjectKind::Function(function)));
        self.execute(function, Value::UNDEFINED, &[], Value::UNDEFINED)
    }

    /// <https://tc39.es/ecma262/#sec-globaldeclarationinstantiation>
    pub(crate) fn declare_globals(&mut self, code: &CodeBlock) -> Result<(), Throw> {
        let declarations = code.globals.iter().map(|global| {
            let key = self.key_from_str(&global.name);
            (self.globals.index_of(key), global)
        });
        let declarations: Vec<_> = declarations.collect();
        // Check everything first, so that a failure declares nothing.
        let is_extensible = self.global_object.is_extensible.get();
        for (index, global) in &declarations {
            let result = match global.kind {
                GlobalKind::Var => self.globals.check_var(*index, false, is_extensible),
                GlobalKind::Function => self.globals.check_var(*index, true, is_extensible),
                GlobalKind::Let | GlobalKind::Const => self.globals.check_lexical(*index),
            };
            if let Err((kind, problem)) = result {
                return Err(self.throw(kind, format!("`{}` {problem}", global.name)));
            }
        }
        for (index, global) in declarations {
            match global.kind {
                GlobalKind::Var => {
                    self.globals.declare_var(index, false, global.is_deletable);
                }
                GlobalKind::Function => {
                    self.globals.declare_var(index, true, global.is_deletable);
                }
                GlobalKind::Let => self.globals.declare_lexical(index, false),
                GlobalKind::Const => self.globals.declare_lexical(index, true),
            }
        }
        Ok(())
    }
}

/// Allocates while the VM does not exist yet, so without collecting.
fn alloc<T: Cell>(heap: &mut Heap, value: T) -> Gc<T> {
    // SAFETY: all of these become roots of the VM, which owns the heap.
    unsafe { heap.alloc(value) }
}
