use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::mem::MaybeUninit;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Arc;

use pwjs_bytecode::{CodeBlock, GlobalKind};
use pwjs_gc::{Cell, Gc, Heap, StackBase, cell_image};
use pwjs_syntax::stack;

use crate::atomics::Waiter;
use crate::cells::{Environment, JsString, Symbol};
use crate::code::Source;
use crate::error::{Error, Pending, Throw};
use crate::host_objects::WeakObjects;
use crate::interpreter::ROUNDS_BEFORE_OPTIMIZING;
use crate::jit::Compiler;
use crate::limits::Interrupt;
use crate::modules::{Graph, LoadKey, ModuleLoader, Waiting};
use crate::object::{Function, NativeFunction, Object, ObjectKind};
use crate::promises::Jobs;
use crate::property::{Attributes, Names, PropertyKey};
use crate::realm::Realm;
use crate::regexps::RegExpCache;
use crate::rooted::RootLists;
use crate::shared::{Attachment, Mailbox};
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
    /// The realm of the running function.
    pub(crate) realm: Realm,
    /// All realms by number, without the current one.
    pub(crate) other_realms: Vec<Option<Box<Realm>>>,
    pub(crate) type_names: TypeNames,
    /// The unique cell for each string that is a property key.
    pub(crate) atoms: HashMap<Box<[u16]>, Gc<JsString>>,
    pub(crate) names: Names,
    /// The structure for objects without a prototype.
    pub(crate) null_structure: Gc<Structure>,
    /// The arrays being joined, to notice one that contains itself.
    pub(crate) joining: Vec<Gc<Object>>,
    pub(crate) symbols: WellKnownSymbols,
    /// The symbols that `Symbol.for` created.
    pub(crate) symbol_registry: HashMap<Box<[u16]>, Gc<Symbol>>,
    pub(crate) regexp_cache: RegExpCache,
    /// The targets of `WeakRef`s that the current job has seen.
    pub(crate) kept_alive: Vec<Value>,
    /// All `FinalizationRegistry` objects that are still alive.
    pub(crate) registries: Vec<Gc<Object>>,
    pub(crate) module_loader: Option<Box<dyn ModuleLoader>>,
    /// The modules whose source the host hands in later.
    pub(crate) loads: HashMap<LoadKey, Waiting>,
    /// What is being loaded, by number.
    pub(crate) graphs: HashMap<u64, Graph>,
    pub(crate) last_graph: u64,
    /// The environment of the module that was just started.
    pub(crate) started_module_env: Option<Gc<Environment>>,
    /// Counts the modules that had to wait for something.
    pub(crate) async_modules: u64,
    /// Only this VM has a pointer to it, except for the values of the host.
    pub(crate) identity: Rc<()>,
    /// See `ic.rs`.
    pub(crate) prototype_epoch: u32,
    pub(crate) jit_compiler: Option<(Compiler, u32)>,
    /// Whether to write how long each collection takes to the standard error output.
    pub(crate) logs_gc: bool,
    /// See `LoopRequest::give_up_at`. Goes up with each loop.
    pub(crate) jit_give_up_at: Option<usize>,
    /// The number of the last unit, see `jit::Unit`.
    pub(crate) jit_last_unit: u64,
    pub(crate) jit_failed_unit: u64,
    /// Whether to tell what gets optimized.
    pub(crate) logs_jit: bool,
    /// How many rounds a loop runs before it gets optimized.
    pub(crate) jit_rounds: u32,
    /// Tells scripts to stop.
    pub(crate) interrupt: Interrupt,
    /// Where the byte for that is. For machine code.
    pub(crate) interrupt_address: *const u8,
    /// The cell of an object without properties, for machine code. The structure and the
    /// address of the slots have to be replaced.
    pub(crate) object_image: Box<[MaybeUninit<u64>; OBJECT_WORDS]>,
    /// Those of the host.
    pub(crate) weak_objects: WeakObjects,
    /// A panic of the host during a collection.
    pub(crate) host_panic: Option<Box<dyn std::any::Any + Send>>,
    /// A panic in a native function that machine code called.
    pub(crate) panic: Option<Box<dyn std::any::Any + Send>>,
    /// The microtasks to run once the current script or job is done.
    pub(crate) jobs: Jobs,
    /// The calls of `Atomics.waitAsync` that are not over, oldest first.
    pub(crate) waiters: Vec<Waiter>,
    /// Where other threads say what they woke up.
    pub(crate) mailbox: Arc<Mailbox>,
    pub(crate) last_waiter: u64,
    /// See [`Self::set_can_block`].
    pub(crate) can_block: bool,
    /// The shared memory that this has an object for, or had one.
    pub(crate) attachments: Vec<Attachment>,
    /// Promises that nothing had handled when they were rejected.
    pub(crate) rejections: Vec<Gc<Object>>,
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
#[cfg_attr(not(feature = "intl"), expect(dead_code))]
pub(crate) enum Proto {
    AggregateError,
    ArrayBuffer,
    AsyncDisposableStack,
    AsyncFromSyncIterator,
    AsyncFunction,
    AsyncGenerator,
    AsyncGeneratorFunction,
    AsyncIterator,
    BigInt,
    DataView,
    Date,
    DisposableStack,
    FinalizationRegistry,
    Generator,
    GeneratorFunction,
    IntlCollator,
    IntlDateTimeFormat,
    IntlDisplayNames,
    IntlDurationFormat,
    IntlListFormat,
    IntlLocale,
    IntlNumberFormat,
    IntlPluralRules,
    IntlRelativeTimeFormat,
    IntlSegmenter,
    IntlSegmentIterator,
    IntlSegments,
    IteratorHelper,
    Map,
    MapIterator,
    Promise,
    RegExp,
    RegExpStringIterator,
    Set,
    SetIterator,
    ShadowRealm,
    SharedArrayBuffer,
    SuppressedError,
    TemporalDuration,
    TemporalInstant,
    TemporalPlainDate,
    TemporalPlainDateTime,
    TemporalPlainMonthDay,
    TemporalPlainTime,
    TemporalPlainYearMonth,
    TemporalZonedDateTime,
    TypedArray,
    WeakMap,
    WeakRef,
    WeakSet,
    WrappedIterator,
}

impl Proto {
    pub const COUNT: usize = Self::WrappedIterator as usize + 1;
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
            string.set_key(PropertyKey::String(string));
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
        let realm = Realm::new(&mut heap, 0, null_structure, empty);
        let stack = Stack::new();
        let interrupt = Interrupt::new();
        let mut vm = Self {
            heap,
            stack_top: stack.bottom(),
            stack,
            stack_base: None,
            gc_pauses: 0,
            root_lists: RootLists::default(),
            realm,
            other_realms: vec![None],
            type_names,
            atoms,
            names,
            null_structure,
            joining: Vec::new(),
            symbols,
            symbol_registry: HashMap::new(),
            regexp_cache: RegExpCache::default(),
            kept_alive: Vec::new(),
            registries: Vec::new(),
            module_loader: None,
            loads: HashMap::new(),
            graphs: HashMap::new(),
            last_graph: 0,
            started_module_env: None,
            async_modules: 0,
            identity: Rc::new(()),
            prototype_epoch: 0,
            jit_compiler: None,
            logs_gc: false,
            jit_give_up_at: None,
            jit_last_unit: 0,
            jit_failed_unit: 0,
            logs_jit: false,
            jit_rounds: ROUNDS_BEFORE_OPTIMIZING,
            interrupt_address: interrupt.address(),
            interrupt,
            object_image: object_image(null_structure),
            weak_objects: WeakObjects::default(),
            host_panic: None,
            panic: None,
            jobs: Jobs::default(),
            waiters: Vec::new(),
            mailbox: Arc::default(),
            last_waiter: 0,
            can_block: true,
            attachments: Vec::new(),
            rejections: Vec::new(),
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
        // Makes the optimized code for each loop give up at another instruction.
        vm.jit_give_up_at = std::env::var_os("PWJS_JIT_GIVE_UP").map(|_| 0);
        vm.logs_jit = std::env::var_os("PWJS_JIT_LOG").is_some();
        let rounds = std::env::var("PWJS_JIT_ROUNDS").ok();
        vm.jit_rounds = match rounds.and_then(|text| text.parse().ok()) {
            Some(rounds) => rounds,
            None if vm.jit_give_up_at.is_some() => 2,
            None => ROUNDS_BEFORE_OPTIMIZING,
        };
        // Looks for missing write barriers.
        vm.logs_gc = std::env::var_os("PWJS_GC_LOG").is_some();
        vm.heap
            .set_verify(std::env::var_os("PWJS_GC_VERIFY").is_some());
        vm
    }

    pub(crate) fn proto(&self, proto: Proto) -> Gc<Object> {
        self.realm.protos[proto as usize]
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

    /// Compiles functions to machine code once their calls and rounds of loops add up to
    /// `threshold`.
    pub fn set_jit_compiler(&mut self, compiler: Option<Compiler>, threshold: u32) {
        self.jit_compiler = compiler.map(|compiler| (compiler, threshold));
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
            intrinsic: Default::default(),
            call: Box::new(call),
        });
        let key = self.key_from_str(name);
        let value = Value::from_cell(function);
        self.define(self.realm.global_object, key, value, Attributes::HIDDEN);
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
        let source = Source::new(name, source);
        self.run_with_jobs(|vm| vm.run_verified(code, source))
    }

    pub(crate) fn run_verified(&mut self, code: CodeBlock, source: Source) -> Result<Value, Throw> {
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
            (self.realm.globals.index_of(key), global)
        });
        let declarations: Vec<_> = declarations.collect();
        // Check everything first, so that a failure declares nothing.
        let is_extensible = self.realm.global_object.is_extensible.get();
        for (index, global) in &declarations {
            let result = match global.kind {
                GlobalKind::Var => self.realm.globals.check_var(*index, false, is_extensible),
                GlobalKind::Function => self.realm.globals.check_var(*index, true, is_extensible),
                GlobalKind::Let | GlobalKind::Const => self.realm.globals.check_lexical(*index),
            };
            if let Err((kind, problem)) = result {
                return Err(self.throw(kind, format!("`{}` {problem}", global.name)));
            }
        }
        for (index, global) in declarations {
            match global.kind {
                GlobalKind::Var => {
                    self.realm
                        .globals
                        .declare_var(index, false, global.is_deletable);
                }
                GlobalKind::Function => {
                    self.realm
                        .globals
                        .declare_var(index, true, global.is_deletable);
                }
                GlobalKind::Let => self.realm.globals.declare_lexical(index, false),
                GlobalKind::Const => self.realm.globals.declare_lexical(index, true),
            }
        }
        Ok(())
    }
}

/// The size of the cell of an object.
pub(crate) const OBJECT_WORDS: usize = Heap::cell_size::<Object>() / size_of::<u64>();

fn object_image(structure: Gc<Structure>) -> Box<[MaybeUninit<u64>; OBJECT_WORDS]> {
    let object = Object::new(structure, ObjectKind::ordinary());
    if let ObjectKind::Ordinary(room) = &object.kind {
        // SAFETY: nothing uses the slots of the image. Each copy gets the address of its own.
        unsafe { object.slots.use_inline(room) };
    }
    cell_image(object)
}

/// Allocates while the VM does not exist yet, so without collecting.
pub(crate) fn alloc<T: Cell>(heap: &mut Heap, value: T) -> Gc<T> {
    // SAFETY: all of these become roots of the VM, which owns the heap.
    unsafe { heap.alloc(value) }
}
