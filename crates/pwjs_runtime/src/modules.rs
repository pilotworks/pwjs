//! Modules: <https://tc39.es/ecma262/#sec-modules>
//!
//! A module is an object that scripts never see. All of them stay in [`Vm::modules`] for as
//! long as the VM exists, so native code here can keep them in vectors.
//!
//! The code of a module is a coroutine. Linking runs it up to the point where the functions
//! exist, and evaluating makes it go on from there.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;

use pwjs_bytecode::{CodeBlock, ModuleInfo, ModuleRequest, Op, compile_module};
use pwjs_gc::{Gc, Trace, Tracer};
use pwjs_syntax::ast::ImportPhase;
use pwjs_syntax::scope::analyze_module;
use pwjs_syntax::{Arena, parse_module, stack};

use crate::buffers::ElementKind;
use crate::builtins::Result;
use crate::cells::{Environment, JsString};
use crate::code::Source;
use crate::coroutines::Mode;
use crate::error::{Error, ErrorKind, Throw};
use crate::evals::Failure;
use crate::hash::FastMap;
use crate::object::{Function, NativeFunction, Object, ObjectKind};
use crate::operators::same_value;
use crate::promises::Handler;
use crate::property::{Attributes, Descriptor, PropertyKey, Slot};
use crate::stack::Frame;
use crate::value::Value;
use crate::vm::Vm;

/// Finds the source text of modules.
pub trait ModuleLoader {
    /// Returns the unique name of the module that `specifier` means in the module or script
    /// `referrer`. The error is a message.
    fn resolve(&mut self, specifier: &str, referrer: &str) -> std::result::Result<String, String>;

    /// Returns the source text. Only called once for each name.
    fn load(&mut self, name: &str) -> std::result::Result<String, String>;

    /// Returns the contents of a module that is imported with the type `bytes`.
    fn load_bytes(&mut self, name: &str) -> std::result::Result<Vec<u8>, String> {
        self.load(name).map(String::into_bytes)
    }

    /// Returns the class of a module that is not JS, but has a source that `import source`
    /// gives access to, such as `WebAssembly.Module`. Such a module has no exports yet.
    fn source_class(&self, _name: &str) -> Option<String> {
        None
    }

    /// Returns what `import.meta.url` is for a module.
    fn url(&self, name: &str) -> String {
        name.to_owned()
    }
}

/// What the text of a module is, which depends on the import attribute `type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ModuleKind {
    Js,
    Json,
    Text,
    Bytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Unlinked,
    Linking,
    Linked,
    Evaluating,
    EvaluatingAsync,
    Evaluated,
}

/// When a module that waits for something was reached, compared with others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AsyncOrder {
    Unset,
    Order(u64),
    Done,
}

/// <https://tc39.es/ecma262/#sec-cyclic-module-records>
pub(crate) struct Module {
    name: Rc<str>,
    info: ModuleInfo,
    /// `None` for JSON and the like, which have nothing to run.
    function: Option<Gc<Object>>,
    has_await: bool,
    env: Cell<Option<Gc<Environment>>>,
    coroutine: Cell<Option<Gc<Object>>>,
    /// The module for each request, once all of them are there.
    loaded: RefCell<Vec<Gc<Object>>>,
    namespace: Cell<Option<Gc<Object>>>,
    deferred_namespace: Cell<Option<Gc<Object>>>,
    /// The object for the source, if this kind of module has one.
    source: Cell<Option<Gc<Object>>>,
    /// The value of `import.meta`.
    meta: Cell<Option<Gc<Object>>>,
    status: Cell<Status>,
    error: Cell<Option<Value>>,
    dfs_index: Cell<u32>,
    dfs_ancestor: Cell<u32>,
    cycle_root: Cell<Option<Gc<Object>>>,
    async_order: Cell<AsyncOrder>,
    /// The promise for the end of the evaluation, if that started with this module.
    promise: Cell<Option<Gc<Object>>>,
    async_parents: RefCell<Vec<Gc<Object>>>,
    pending_async: Cell<u32>,
}

// SAFETY: reports every cell.
unsafe impl Trace for Module {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.function.trace(tracer);
        self.env.get().trace(tracer);
        self.error.get().trace(tracer);
        self.loaded.borrow().trace(tracer);
        self.async_parents.borrow().trace(tracer);
        for object in [
            self.coroutine.get(),
            self.namespace.get(),
            self.deferred_namespace.get(),
            self.source.get(),
            self.meta.get(),
            self.cycle_root.get(),
            self.promise.get(),
        ] {
            object.trace(tracer);
        }
    }
}

/// What a variable for an import holds: where the variable of the other module is.
pub(crate) struct ImportBinding {
    module: Gc<Object>,
    slot: u32,
}

// SAFETY: reports the only cell.
unsafe impl Trace for ImportBinding {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.module.trace(tracer);
    }
}

/// The object with all exports of a module.
/// <https://tc39.es/ecma262/#sec-module-namespace-exotic-objects>
pub(crate) struct Namespace {
    /// In order.
    names: Vec<PropertyKey>,
    exports: FastMap<PropertyKey, Export>,
    /// The module to evaluate before something reads the names or exports.
    deferred: Option<Gc<Object>>,
}

type Export = (Gc<Object>, Part);

/// What an export of a module refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    /// The variable in a slot.
    Variable(u32),
    /// All exports, or the source.
    Whole(ImportPhase),
}

// SAFETY: reports all keys and modules.
unsafe impl Trace for Namespace {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.names.trace(tracer);
        self.deferred.trace(tracer);
        for (module, _) in self.exports.values() {
            module.trace(tracer);
        }
    }
}

enum Resolution {
    NotFound,
    Ambiguous,
    Found(Export),
}

fn module(object: &Object) -> &Module {
    match &object.kind {
        ObjectKind::Module(module) => module,
        _ => unreachable!("only modules are passed here"),
    }
}

// Loading

impl Vm {
    /// Sets where modules come from.
    pub fn set_module_loader(&mut self, loader: impl ModuleLoader + 'static) {
        self.module_loader = Some(Box::new(loader));
    }

    /// Runs `source` as a module, and everything it imports, then all microtasks.
    pub fn run_module(&mut self, source: &str, name: &str) -> std::result::Result<(), Error> {
        self.run_outermost(|vm| vm.run_module_and_jobs(source, name))
    }

    fn run_module_and_jobs(&mut self, source: &str, name: &str) -> Result<()> {
        let module = self.compile_module(source, name)?;
        self.load_requested(module)?;
        self.link(module)?;
        let promise = self.evaluate(module)?;
        // The error is reported below.
        self.perform_then(promise, Handler::None, Handler::Ignore, None);
        self.run_jobs()?;
        match self.promise_result(promise) {
            Some(Ok(_)) => Ok(()),
            Some(Err(error)) => Err(self.throw_value(error)),
            None => {
                let message = "the module waits for a promise that nothing settles";
                Err(self.throw(ErrorKind::TypeError, message))
            }
        }
    }

    fn compile_module(&mut self, text: &str, name: &str) -> Result<Gc<Object>> {
        let arena = Arena::new();
        let compile = || -> std::result::Result<(CodeBlock, bool), Failure> {
            let module = parse_module(&arena, text)?;
            let (scopes, scope) = analyze_module(&module)?;
            let code = compile_module(&module, &scopes, scope)?;
            Ok((code, module.has_await))
        };
        let (mut code, has_await) = compile().map_err(|failure| {
            let failure = failure.at(text, name);
            self.throw_failure(failure)
        })?;
        debug_assert_eq!(code.verify(), Ok(()));
        let info = code.module.take().expect("modules have this");
        let source = Rc::new(Source::new(name, text));
        // Constants and nested functions are in vectors until this is done.
        let code = self.without_gc(|vm| vm.load(code, &source));
        let function = ObjectKind::Function(Function::new(code, None));
        let function = self.alloc(Object::new(self.null_structure, function));
        Ok(self.add_module(name, *info, Some(function), has_await, ModuleKind::Js))
    }

    fn add_module(
        &mut self,
        name: &str,
        info: ModuleInfo,
        function: Option<Gc<Object>>,
        has_await: bool,
        kind: ModuleKind,
    ) -> Gc<Object> {
        let module = Module {
            name: name.into(),
            info,
            function,
            has_await,
            env: Cell::new(None),
            coroutine: Cell::new(None),
            loaded: RefCell::default(),
            namespace: Cell::new(None),
            deferred_namespace: Cell::new(None),
            source: Cell::new(None),
            meta: Cell::new(None),
            status: Cell::new(Status::Unlinked),
            error: Cell::new(None),
            dfs_index: Cell::new(0),
            dfs_ancestor: Cell::new(0),
            cycle_root: Cell::new(None),
            async_order: Cell::new(AsyncOrder::Unset),
            promise: Cell::new(None),
            async_parents: RefCell::default(),
            pending_async: Cell::new(0),
        };
        let module = ObjectKind::Module(Box::new(module));
        let object = self.alloc(Object::new(self.null_structure, module));
        self.realm.modules.insert((name.to_owned(), kind), object);
        object
    }

    /// Creates a module whose default export is the value of a text or bytes.
    /// <https://tc39.es/ecma262/#sec-create-default-export-synthetic-module>
    fn value_module(&mut self, name: &str, kind: ModuleKind, bytes: Vec<u8>) -> Result<Gc<Object>> {
        let value = if kind == ModuleKind::Bytes {
            // <https://tc39.es/proposal-import-bytes/#sec-create-bytes-module>
            let buffer = self.new_immutable_buffer(bytes)?;
            let (_, class) = self.realm.typed_arrays[ElementKind::Uint8 as usize];
            self.construct(Value::from_cell(class), &[Value::from_cell(buffer)])?
        } else {
            let text = String::from_utf8_lossy(&bytes);
            let units: Vec<_> = text.encode_utf16().collect();
            match kind {
                ModuleKind::Json => self.parse_json(&units)?,
                _ => self.new_string(units),
            }
        };
        let env = self.alloc(Environment::new(None, 1));
        env.set(0, value);
        let info = ModuleInfo {
            local_exports: vec![("default".to_owned(), 0)],
            slots: 1,
            ..ModuleInfo::default()
        };
        let object = self.add_module(name, info, None, false, kind);
        module(&object).env.set(Some(env));
        module(&object).status.set(Status::Evaluated);
        Ok(object)
    }

    /// <https://tc39.es/ecma262/#sec-HostLoadImportedModule>
    ///
    /// `attribute_error` is the kind of error for attributes that are not supported.
    fn load_module(
        &mut self,
        referrer: &str,
        request: &ModuleRequest,
        attribute_error: ErrorKind,
    ) -> Result<Gc<Object>> {
        let mut kind = ModuleKind::Js;
        for (key, value) in &request.attributes {
            kind = match (key.as_str(), value.as_str()) {
                ("type", "json") => ModuleKind::Json,
                ("type", "text") => ModuleKind::Text,
                ("type", "bytes") => ModuleKind::Bytes,
                _ => {
                    let message = format!("unsupported import attribute `{key}: {value:?}`");
                    return Err(self.throw(attribute_error, message));
                }
            };
        }
        let Some(mut loader) = self.module_loader.take() else {
            let message = "there is no loader for modules";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let result = loader.resolve(&request.specifier, referrer).map(|name| {
            let key = (name, kind);
            match self.realm.modules.get(&key) {
                Some(module) => (key.0, Ok(*module)),
                None => {
                    let class = loader.source_class(&key.0);
                    let contents = match (kind, &class) {
                        (_, Some(_)) => Ok(Vec::new()),
                        (ModuleKind::Bytes, None) => loader.load_bytes(&key.0),
                        _ => loader.load(&key.0).map(String::into_bytes),
                    };
                    (key.0, Err(contents.map(|contents| (contents, class))))
                }
            }
        });
        self.module_loader = Some(loader);
        let fail = |vm: &mut Self, message: String| {
            let message = format!("cannot load module {:?}: {message}", request.specifier);
            vm.throw(ErrorKind::TypeError, message)
        };
        match result {
            Ok((_, Ok(module))) => Ok(module),
            Ok((name, Err(Ok((_, Some(class)))))) => self.module_with_source(&name, kind, &class),
            Ok((name, Err(Ok((text, None))))) if kind == ModuleKind::Js => {
                let text = String::from_utf8(text).expect("it was text before");
                self.compile_module(&text, &name)
            }
            Ok((name, Err(Ok((bytes, None))))) => self.value_module(&name, kind, bytes),
            Ok((_, Err(Err(message)))) | Err(message) => Err(fail(self, message)),
        }
    }

    /// Loads everything that a module depends on.
    /// <https://tc39.es/ecma262/#sec-LoadRequestedModules>
    fn load_requested(&mut self, start: Gc<Object>) -> Result<()> {
        let mut open = vec![start];
        while let Some(object) = open.pop() {
            let module = module(&object);
            if module.loaded.borrow().len() == module.info.requests.len() {
                continue;
            }
            let mut loaded = Vec::new();
            for request in &module.info.requests {
                let error = ErrorKind::SyntaxError;
                loaded.push(self.load_module(&module.name, request, error)?);
            }
            let with_requests = loaded.iter().zip(&module.info.requests);
            let needed = with_requests.filter(|(_, request)| request.phase != ImportPhase::Source);
            open.extend(needed.map(|(module, _)| *module).rev());
            // The write barrier goes here.
            module.loaded.replace(loaded);
        }
        Ok(())
    }
}

// Names

impl Vm {
    /// Returns every name that a module exports, except for `default` from other modules.
    /// <https://tc39.es/ecma262/#sec-getexportednames>
    fn exported_names(&self, start: Gc<Object>) -> Vec<String> {
        let mut names = Vec::new();
        let mut seen = Vec::new();
        let mut open = vec![start];
        while let Some(object) = open.pop() {
            if seen.contains(&object) {
                continue;
            }
            seen.push(object);
            let module = module(&object);
            let local = module.info.local_exports.iter().map(|(name, _)| name);
            let indirect = module.info.indirect_exports.iter().map(|(name, ..)| name);
            for name in local.chain(indirect) {
                if (object == start || name != "default") && !names.contains(name) {
                    names.push(name.clone());
                }
            }
            let loaded = module.loaded.borrow();
            let stars = module.info.star_exports.iter();
            open.extend(stars.map(|request| loaded[*request as usize]));
        }
        names
    }

    /// Finds the variable that an export refers to.
    /// <https://tc39.es/ecma262/#sec-resolveexport>
    fn resolve_export(
        &self,
        object: Gc<Object>,
        name: &str,
        seen: &mut Vec<(Gc<Object>, String)>,
    ) -> Resolution {
        let key = (object, name.to_owned());
        if seen.contains(&key) || stack::is_exhausted() {
            return Resolution::NotFound;
        }
        seen.push(key);
        let module = module(&object);
        let local = module.info.local_exports.iter();
        if let Some((_, slot)) = local.clone().find(|(other, _)| other == name) {
            return Resolution::Found((object, Part::Variable(*slot)));
        }
        let loaded = module.loaded.borrow();
        let mut indirect = module.info.indirect_exports.iter();
        if let Some((_, request, import)) = indirect.find(|(other, ..)| other == name) {
            let from = loaded[*request as usize];
            return match import {
                Some(import) => self.resolve_export(from, import, seen),
                None => {
                    let phase = module.info.requests[*request as usize].phase;
                    Resolution::Found((from, Part::Whole(phase)))
                }
            };
        }
        if name == "default" {
            return Resolution::NotFound;
        }
        let mut found: Option<Export> = None;
        for request in &module.info.star_exports {
            match self.resolve_export(loaded[*request as usize], name, seen) {
                Resolution::NotFound => {}
                Resolution::Ambiguous => return Resolution::Ambiguous,
                Resolution::Found(export) if found.is_none_or(|other| other == export) => {
                    found = Some(export);
                }
                Resolution::Found(_) => return Resolution::Ambiguous,
            }
        }
        found.map_or(Resolution::NotFound, Resolution::Found)
    }

    fn resolve_or_throw(&mut self, from: Gc<Object>, name: &str) -> Result<Export> {
        let problem = match self.resolve_export(from, name, &mut Vec::new()) {
            Resolution::Found(export) => return Ok(export),
            Resolution::NotFound => "does not export",
            Resolution::Ambiguous => "has more than one export with the name",
        };
        let message = format!("module {:?} {problem} `{name}`", module(&from).name);
        Err(self.throw(ErrorKind::SyntaxError, message))
    }

    /// <https://tc39.es/ecma262/#sec-getmodulenamespace>
    fn module_namespace(&mut self, object: Gc<Object>, is_deferred: bool) -> Gc<Object> {
        let existing = if is_deferred {
            module(&object).deferred_namespace.get()
        } else {
            module(&object).namespace.get()
        };
        if let Some(namespace) = existing {
            return namespace;
        }
        let mut found = Vec::new();
        for name in self.exported_names(object) {
            if let Resolution::Found(export) = self.resolve_export(object, &name, &mut Vec::new()) {
                found.push((name.encode_utf16().collect::<Vec<_>>(), export));
            }
        }
        found.sort_by(|(a, _), (b, _)| a.cmp(b));
        // The keys are only in vectors until this is done.
        let namespace = self.without_gc(|vm| {
            let mut namespace = Namespace {
                names: Vec::new(),
                exports: FastMap::default(),
                deferred: is_deferred.then_some(object),
            };
            for (name, export) in found {
                let key = vm.key(&name);
                namespace.names.push(key);
                namespace.exports.insert(key, export);
            }
            let kind = ObjectKind::Namespace(Box::new(namespace));
            // Not shared, for the inline caches.
            let structure = vm.dictionary(vm.null_structure, None);
            vm.alloc(Object::new(structure, kind))
        });
        let tag = self.new_string_from(if is_deferred {
            "Deferred Module"
        } else {
            "Module"
        });
        let key = self.symbols.to_string_tag;
        self.define(namespace, key, tag, Attributes::NONE);
        namespace.is_extensible.set(false);
        // The write barrier goes here.
        if is_deferred {
            module(&object).deferred_namespace.set(Some(namespace));
        } else {
            module(&object).namespace.set(Some(namespace));
        }
        namespace
    }

    /// Returns the object for all exports of a module or for its source, which not every
    /// module has.
    fn whole_module(&mut self, object: Gc<Object>, phase: ImportPhase) -> Option<Value> {
        let whole = match phase {
            ImportPhase::Evaluation => self.module_namespace(object, false),
            ImportPhase::Defer => self.module_namespace(object, true),
            ImportPhase::Source => module(&object).source.get()?,
        };
        Some(Value::from_cell(whole))
    }

    fn throw_no_source(&mut self, object: Gc<Object>, kind: ErrorKind) -> Throw {
        let message = format!("module {:?} has no source object", module(&object).name);
        self.throw(kind, message)
    }
}

// Sources

impl Vm {
    /// Returns `%AbstractModuleSource%`.
    /// <https://tc39.es/proposal-source-phase-imports/#sec-%abstractmodulesource%-constructor>
    pub(crate) fn abstract_module_source(&mut self) -> Gc<Object> {
        if let Some(class) = self.realm.abstract_module_source.downcast() {
            return class;
        }
        let class = self.new_native(NativeFunction {
            name: "AbstractModuleSource".to_owned(),
            length: 0,
            is_constructor: true,
            intrinsic: Default::default(),
            call: Box::new(|vm, _, _| {
                let message = "module sources cannot be constructed";
                Err(vm.throw(ErrorKind::TypeError, message))
            }),
        });
        self.realm.abstract_module_source = Value::from_cell(class);
        let prototype = self.new_object(Some(self.realm.object_prototype));
        let value = Value::from_cell(prototype);
        self.define(class, self.names.prototype, value, Attributes::NONE);
        let value = Value::from_cell(class);
        self.define(prototype, self.names.constructor, value, Attributes::HIDDEN);
        let tag = self.symbols.to_string_tag;
        self.define_getter(prototype, tag, "get [Symbol.toStringTag]", |vm, this, _| {
            let object = this.downcast::<Object>();
            Ok(match object.as_ref().map(|object| &object.kind) {
                Some(ObjectKind::ModuleSource(class)) => vm.new_string_from(class),
                _ => Value::UNDEFINED,
            })
        });
        class
    }

    /// Creates a module without exports that has a source.
    fn module_with_source(
        &mut self,
        name: &str,
        kind: ModuleKind,
        class: &str,
    ) -> Result<Gc<Object>> {
        let object = self.add_module(name, ModuleInfo::default(), None, false, kind);
        let env = self.alloc(Environment::new(None, 0));
        module(&object).env.set(Some(env));
        module(&object).status.set(Status::Evaluated);
        let base = self.abstract_module_source();
        let base = self.get(base, self.names.prototype)?.downcast();
        // Each kind of module has a class of its own between that and the object.
        let prototype = self.new_object(base);
        let structure = self.root_structure(Some(prototype));
        let source = self.alloc(Object::new(
            structure,
            ObjectKind::ModuleSource(class.into()),
        ));
        module(&object).source.set(Some(source));
        Ok(object)
    }
}

// Linking

impl Vm {
    /// <https://tc39.es/ecma262/#sec-moduledeclarationlinking>
    fn link(&mut self, object: Gc<Object>) -> Result<()> {
        let mut stack = Vec::new();
        let result = self.link_inner(object, &mut stack, 0);
        if result.is_err() {
            for object in stack {
                module(&object).status.set(Status::Unlinked);
            }
        }
        result.map(drop)
    }

    /// <https://tc39.es/ecma262/#sec-InnerModuleLinking>
    fn link_inner(
        &mut self,
        object: Gc<Object>,
        stack: &mut Vec<Gc<Object>>,
        index: u32,
    ) -> Result<u32> {
        let own = module(&object);
        if own.status.get() != Status::Unlinked {
            return Ok(index);
        }
        own.status.set(Status::Linking);
        own.dfs_index.set(index);
        own.dfs_ancestor.set(index);
        let mut index = index + 1;
        stack.push(object);
        let loaded = own.loaded.borrow().clone();
        for (position, required) in loaded.into_iter().enumerate() {
            if own.info.requests[position].phase == ImportPhase::Source {
                continue;
            }
            index = self.nested(|vm| vm.link_inner(required, stack, index))?;
            let required = module(&required);
            if required.status.get() == Status::Linking {
                let ancestor = own.dfs_ancestor.get().min(required.dfs_ancestor.get());
                own.dfs_ancestor.set(ancestor);
            }
        }
        self.initialize_environment(object)?;
        if own.dfs_ancestor.get() == own.dfs_index.get() {
            while let Some(last) = stack.pop() {
                module(&last).status.set(Status::Linked);
                if last == object {
                    break;
                }
            }
        }
        Ok(index)
    }

    /// Creates the variables and functions of a module, and connects its imports.
    /// <https://tc39.es/ecma262/#sec-source-text-module-record-initialize-environment>
    fn initialize_environment(&mut self, object: Gc<Object>) -> Result<()> {
        let own = module(&object);
        for (name, ..) in &own.info.indirect_exports {
            self.resolve_or_throw(object, name)?;
        }
        if own.env.get().is_none() {
            let function = own
                .function
                .expect("only JSON has none, with an environment");
            let coroutine = self.call(Value::from_cell(function), Value::UNDEFINED, &[])?;
            own.coroutine.set(coroutine.downcast());
            own.env.set(self.started_module_env.take());
        }
        let env = own.env.get().expect("just created");
        for import in &own.info.imports {
            let from = own.loaded.borrow()[import.request as usize];
            let export = match &import.name {
                Some(name) => self.resolve_or_throw(from, name)?,
                None => {
                    let phase = own.info.requests[import.request as usize].phase;
                    (from, Part::Whole(phase))
                }
            };
            let value = match export {
                (module, Part::Variable(slot)) => {
                    Value::from_cell(self.alloc(ImportBinding { module, slot }))
                }
                (module, Part::Whole(phase)) => match self.whole_module(module, phase) {
                    Some(value) => value,
                    None => return Err(self.throw_no_source(module, ErrorKind::SyntaxError)),
                },
            };
            env.set(import.slot as usize, value);
        }
        Ok(())
    }
}

// Evaluation

impl Vm {
    /// Returns a promise for the end of the evaluation. Only fails with errors that scripts
    /// cannot catch.
    /// <https://tc39.es/ecma262/#sec-moduleevaluation>
    fn evaluate(&mut self, object: Gc<Object>) -> Result<Gc<Object>> {
        let mut object = object;
        let status = module(&object).status.get();
        if matches!(status, Status::EvaluatingAsync | Status::Evaluated) {
            object = module(&object).cycle_root.get().unwrap_or(object);
        }
        let own = module(&object);
        if let Some(promise) = own.promise.get() {
            return Ok(promise);
        }
        let promise = self.new_promise();
        own.promise.set(Some(promise));
        let mut stack = Vec::new();
        match self.evaluate_inner(object, &mut stack, 0) {
            Ok(_) => {
                if own.status.get() == Status::Evaluated {
                    self.resolve_promise(promise, Value::UNDEFINED);
                }
            }
            Err(Throw) => {
                let error = self.take_exception()?;
                for object in stack {
                    module(&object).status.set(Status::Evaluated);
                    module(&object).error.set(Some(error));
                }
                self.reject_promise(promise, error);
            }
        }
        Ok(promise)
    }

    /// <https://tc39.es/ecma262/#sec-innermoduleevaluation>
    fn evaluate_inner(
        &mut self,
        object: Gc<Object>,
        stack: &mut Vec<Gc<Object>>,
        index: u32,
    ) -> Result<u32> {
        let own = module(&object);
        match own.status.get() {
            Status::EvaluatingAsync | Status::Evaluated => {
                return match own.error.get() {
                    Some(error) => Err(self.throw_value(error)),
                    None => Ok(index),
                };
            }
            Status::Evaluating => return Ok(index),
            _ => {}
        }
        own.status.set(Status::Evaluating);
        own.dfs_index.set(index);
        own.dfs_ancestor.set(index);
        own.pending_async.set(0);
        let mut index = index + 1;
        stack.push(object);
        // <https://tc39.es/proposal-defer-import-eval/#sec-innermoduleevaluation>
        let mut needed = Vec::new();
        for (request, required) in own.info.requests.iter().zip(&*own.loaded.borrow()) {
            match request.phase {
                ImportPhase::Evaluation if !needed.contains(required) => needed.push(*required),
                ImportPhase::Defer => gather_async(*required, &mut Vec::new(), &mut needed),
                _ => {}
            }
        }
        for required in needed {
            index = self.nested(|vm| vm.evaluate_inner(required, stack, index))?;
            let mut other = module(&required);
            let root;
            if other.status.get() == Status::Evaluating {
                let ancestor = own.dfs_ancestor.get().min(other.dfs_ancestor.get());
                own.dfs_ancestor.set(ancestor);
            } else if let Some(cycle_root) = other.cycle_root.get() {
                root = cycle_root;
                other = module(&root);
                if let Some(error) = other.error.get() {
                    return Err(self.throw_value(error));
                }
            }
            if let AsyncOrder::Order(_) = other.async_order.get() {
                own.pending_async.set(own.pending_async.get() + 1);
                other.async_parents.borrow_mut().push(object);
            }
        }
        if own.pending_async.get() > 0 || own.has_await {
            self.async_modules += 1;
            own.async_order.set(AsyncOrder::Order(self.async_modules));
            if own.pending_async.get() == 0 {
                self.execute_async(object)?;
            }
        } else {
            self.execute_module(object)?;
        }
        if own.dfs_ancestor.get() == own.dfs_index.get() {
            while let Some(last) = stack.pop() {
                let is_done = module(&last).async_order.get() == AsyncOrder::Unset;
                module(&last).status.set(if is_done {
                    Status::Evaluated
                } else {
                    Status::EvaluatingAsync
                });
                module(&last).cycle_root.set(Some(object));
                if last == object {
                    break;
                }
            }
        }
        Ok(index)
    }

    /// Runs the statements of a module.
    fn execute_module(&mut self, object: Gc<Object>) -> Result<()> {
        let Some(coroutine) = module(&object).coroutine.take() else {
            return Ok(());
        };
        self.resume(coroutine, Mode::Next, Value::UNDEFINED)
            .map(drop)
    }

    /// <https://tc39.es/ecma262/#sec-execute-async-module>
    fn execute_async(&mut self, object: Gc<Object>) -> Result<()> {
        let coroutine = module(&object).coroutine.get();
        let coroutine = coroutine.expect("modules with `await` are not JSON");
        self.execute_module(object)?;
        let promise = self.coroutine_promise(coroutine);
        let values = [Value::from_cell(object)];
        let done = self.new_closure("", 0, &values, |vm, values, _, _| {
            vm.async_fulfilled(captured(values, 0))?;
            Ok(Value::UNDEFINED)
        });
        let failed = self.new_closure("", 1, &values, |vm, values, _, args| {
            vm.async_rejected(captured(values, 0), args[0]);
            Ok(Value::UNDEFINED)
        });
        self.perform_then(
            promise,
            Handler::Function(done),
            Handler::Function(failed),
            None,
        );
        Ok(())
    }

    /// Marks a module as done, and settles the promise if the evaluation started there.
    fn finish_module(&mut self, object: Gc<Object>) {
        let own = module(&object);
        own.async_order.set(AsyncOrder::Done);
        own.status.set(Status::Evaluated);
        if let Some(promise) = own.promise.get() {
            self.resolve_promise(promise, Value::UNDEFINED);
        }
    }

    /// <https://tc39.es/ecma262/#sec-async-module-execution-fulfilled>
    fn async_fulfilled(&mut self, object: Gc<Object>) -> Result<()> {
        if module(&object).status.get() == Status::Evaluated {
            return Ok(());
        }
        self.finish_module(object);
        let mut ready = Vec::new();
        gather_available_ancestors(object, &mut ready);
        ready.sort_by(|a, b| compare_order(module(a), module(b)));
        for object in ready {
            if module(&object).status.get() == Status::Evaluated {
                continue;
            }
            if module(&object).has_await {
                self.execute_async(object)?;
                continue;
            }
            match self.execute_module(object) {
                Ok(()) => self.finish_module(object),
                Err(Throw) => {
                    let error = self.take_exception()?;
                    self.async_rejected(object, error);
                }
            }
        }
        Ok(())
    }

    /// <https://tc39.es/ecma262/#sec-async-module-execution-rejected>
    fn async_rejected(&mut self, object: Gc<Object>, error: Value) {
        let mut open = vec![object];
        let mut promises = Vec::new();
        while let Some(object) = open.pop() {
            let own = module(&object);
            if own.status.get() == Status::Evaluated {
                continue;
            }
            own.error.set(Some(error));
            own.status.set(Status::Evaluated);
            own.async_order.set(AsyncOrder::Done);
            open.extend(own.async_parents.borrow().iter().rev());
            promises.extend(own.promise.get());
        }
        for promise in promises {
            self.reject_promise(promise, error);
        }
    }
}

/// Whether the module and all others in its cycle are done.
/// <https://tc39.es/proposal-defer-import-eval/#sec-IsModuleSCCEvaluated>
fn is_cycle_evaluated(own: &Module) -> bool {
    match own.cycle_root.get() {
        Some(root) => module(&root).status.get() == Status::Evaluated,
        None => own.status.get() == Status::Evaluated,
    }
}

/// Collects the modules with `await` that a deferred one needs, which cannot wait.
/// <https://tc39.es/proposal-defer-import-eval/#sec-GatherAsynchronousTransitiveDependencies>
fn gather_async(object: Gc<Object>, seen: &mut Vec<Gc<Object>>, result: &mut Vec<Gc<Object>>) {
    let own = module(&object);
    if seen.contains(&object) || stack::is_exhausted() {
        return;
    }
    seen.push(object);
    if is_cycle_evaluated(own) && (!own.has_await || own.error.get().is_none()) {
        return;
    }
    if own.status.get() != Status::Linked || own.has_await {
        if !result.contains(&object) {
            result.push(object);
        }
        return;
    }
    for (request, required) in own.info.requests.iter().zip(&*own.loaded.borrow()) {
        if request.phase != ImportPhase::Source {
            gather_async(*required, seen, result);
        }
    }
}

/// Whether a module can run to its end right now.
/// <https://tc39.es/proposal-defer-import-eval/#sec-ReadyForSyncExecution>
fn is_ready_for_sync(object: Gc<Object>, seen: &mut Vec<Gc<Object>>) -> bool {
    let own = module(&object);
    if seen.contains(&object) {
        return true;
    }
    seen.push(object);
    if is_cycle_evaluated(own) {
        return true;
    }
    if own.status.get() != Status::Linked || own.has_await || stack::is_exhausted() {
        return false;
    }
    let loaded = own.loaded.borrow();
    let requests = own.info.requests.iter().zip(&*loaded);
    let mut needed = requests.filter(|(request, _)| request.phase != ImportPhase::Source);
    needed.all(|(_, required)| is_ready_for_sync(*required, seen))
}

impl Vm {
    /// Evaluates a deferred module when something needs it.
    /// <https://tc39.es/proposal-defer-import-eval/#sec-EvaluateModuleSync>
    fn evaluate_sync(&mut self, object: Gc<Object>) -> Result<()> {
        if !is_ready_for_sync(object, &mut Vec::new()) {
            let message = format!(
                "module {:?} cannot be evaluated at this point",
                module(&object).name
            );
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        let promise = self.evaluate(object)?;
        match self.promise_result(promise) {
            Some(Err(error)) => {
                self.perform_then(promise, Handler::None, Handler::Ignore, None);
                Err(self.throw_value(error))
            }
            _ => Ok(()),
        }
    }

    /// Evaluates the module of a deferred namespace, if that has not happened yet.
    pub(crate) fn run_deferred(&mut self, namespace: &Namespace) -> Result<()> {
        match namespace.deferred {
            Some(module) => self.evaluate_sync(module),
            None => Ok(()),
        }
    }

    /// Whether a property of a namespace is never an export.
    /// <https://tc39.es/proposal-defer-import-eval/#sec-IsSymbolLikeNamespaceKey>
    pub(crate) fn is_ordinary_key(&self, namespace: &Namespace, key: PropertyKey) -> bool {
        key.is_symbol() || (namespace.deferred.is_some() && key == self.names.then)
    }

    /// Whether the key is an export, which can evaluate the module first.
    pub(crate) fn namespace_has(
        &mut self,
        namespace: &Namespace,
        key: PropertyKey,
    ) -> Result<bool> {
        if self.is_ordinary_key(namespace, key) {
            return Ok(false);
        }
        self.run_deferred(namespace)?;
        Ok(namespace.exports.contains_key(&key))
    }
}

/// Returns a module that a closure of this file keeps.
fn captured(values: &[Cell<Value>], index: usize) -> Gc<Object> {
    let value = values[index].get();
    value.downcast().expect("the closure was created with it")
}

fn compare_order(a: &Module, b: &Module) -> Ordering {
    match (a.async_order.get(), b.async_order.get()) {
        (AsyncOrder::Order(a), AsyncOrder::Order(b)) => a.cmp(&b),
        _ => unreachable!("modules that are ready have been waiting"),
    }
}

/// <https://tc39.es/ecma262/#sec-gather-available-ancestors>
fn gather_available_ancestors(start: Gc<Object>, ready: &mut Vec<Gc<Object>>) {
    let mut open = vec![start];
    while let Some(object) = open.pop() {
        for parent in &*module(&object).async_parents.borrow() {
            let own = module(parent);
            let root = own.cycle_root.get();
            let has_failed = root.is_some_and(|root| module(&root).error.get().is_some());
            if ready.contains(parent) || has_failed {
                continue;
            }
            own.pending_async.set(own.pending_async.get() - 1);
            if own.pending_async.get() == 0 {
                ready.push(*parent);
                if !own.has_await {
                    open.push(*parent);
                }
            }
        }
    }
}

// Expressions

impl Vm {
    /// Reads the variable that an import refers to. `None` if that has no value yet.
    pub(crate) fn load_import(&self, value: Value) -> Option<Value> {
        let Some(binding) = value.downcast::<ImportBinding>() else {
            // All exports as an object.
            return Some(value);
        };
        read_variable(binding.module, binding.slot)
    }

    /// Runs one of the instructions for modules.
    ///
    /// # Safety
    ///
    /// `frame` must be the top of the stack, and the operands must be from an instruction
    /// of its code.
    #[inline(never)]
    pub(crate) unsafe fn module_op(
        &mut self,
        op: Op,
        frame: Frame,
        [dst, specifier, options]: [u32; 3],
        phase: u32,
    ) -> Result<()> {
        // SAFETY: the frame is on the stack.
        let referrer = unsafe { frame.code() }.referrer();
        let result = match op {
            Op::LoadImportMeta => self.import_meta(&referrer),
            Op::ImportCall => {
                // SAFETY: as above, and `CodeBlock::verify` checked the registers.
                let (specifier, options) = unsafe { (frame.get(specifier), frame.get(options)) };
                let phases = [
                    ImportPhase::Evaluation,
                    ImportPhase::Defer,
                    ImportPhase::Source,
                ];
                self.import_call(specifier, options, &referrer, phases[phase as usize])?
            }
            _ => unreachable!("{op:?} is not one of these"),
        };
        // SAFETY: as above.
        unsafe { frame.set(dst, result) };
        Ok(())
    }

    /// <https://tc39.es/ecma262/#sec-meta-properties-runtime-semantics-evaluation>
    fn import_meta(&mut self, name: &str) -> Value {
        let key = (name.to_owned(), ModuleKind::Js);
        let object = self.realm.modules[&key];
        if let Some(meta) = module(&object).meta.get() {
            return Value::from_cell(meta);
        }
        let meta = self.new_object(None);
        let url = match &self.module_loader {
            Some(loader) => loader.url(name),
            None => name.to_owned(),
        };
        let url = self.new_string_from(&url);
        let key = self.key_from_str("url");
        self.define(meta, key, url, Attributes::DEFAULT);
        // The write barrier goes here.
        module(&object).meta.set(Some(meta));
        Value::from_cell(meta)
    }

    /// Returns a promise. Only fails with errors that scripts cannot catch.
    /// <https://tc39.es/ecma262/#sec-evaluate-import-call>
    fn import_call(
        &mut self,
        specifier: Value,
        options: Value,
        referrer: &str,
        phase: ImportPhase,
    ) -> Result {
        let promise = self.new_promise();
        let result = Value::from_cell(promise);
        let loaded = self.import_request(specifier, options).and_then(|request| {
            let object = self.load_module(referrer, &request, ErrorKind::TypeError)?;
            if phase != ImportPhase::Source {
                self.load_requested(object)?;
            } else if module(&object).source.get().is_none() {
                return Err(self.throw_no_source(object, ErrorKind::SyntaxError));
            }
            Ok(object)
        });
        let Ok(module) = loaded else {
            let error = self.take_exception()?;
            self.reject_promise(promise, error);
            return Ok(result);
        };
        if phase == ImportPhase::Source {
            let source = self.whole_module(module, phase).expect("just checked");
            self.resolve_promise(promise, source);
            return Ok(result);
        }
        // <https://tc39.es/ecma262/#sec-ContinueDynamicImport>
        let ready = self.new_promise();
        self.resolve_promise(ready, Value::UNDEFINED);
        let is_deferred = Value::from_bool(phase == ImportPhase::Defer);
        let values = [Value::from_cell(module), result, is_deferred];
        let run = self.new_closure("", 0, &values, |vm, values, _, _| {
            let (module, promise) = (captured(values, 0), captured(values, 1));
            let is_deferred = values[2].get();
            if vm.link(module).is_err() {
                let error = vm.take_exception()?;
                vm.reject_promise(promise, error);
                return Ok(Value::UNDEFINED);
            }
            let mut needed = Vec::new();
            if is_deferred == Value::TRUE {
                gather_async(module, &mut Vec::new(), &mut needed);
                if needed.is_empty() {
                    let namespace = vm.module_namespace(module, true);
                    vm.resolve_promise(promise, Value::from_cell(namespace));
                    return Ok(Value::UNDEFINED);
                }
            } else {
                needed.push(module);
            }
            // Counts how many modules are missing.
            let missing = vm.new_object(None);
            let count = Value::from_f64(needed.len() as f64);
            vm.define(missing, vm.names.length, count, Attributes::DEFAULT);
            let values = [
                Value::from_cell(module),
                Value::from_cell(promise),
                is_deferred,
                Value::from_cell(missing),
            ];
            let done = vm.new_closure("", 0, &values, |vm, values, _, _| {
                let missing = captured(values, 3);
                let count = vm.own_property(missing, vm.names.length);
                let count = count.and_then(|slot| slot.value.as_f64()).unwrap_or(0.0) - 1.0;
                if count > 0.0 {
                    let count = Value::from_f64(count);
                    vm.define(missing, vm.names.length, count, Attributes::DEFAULT);
                    return Ok(Value::UNDEFINED);
                }
                let is_deferred = values[2].get() == Value::TRUE;
                let namespace = vm.module_namespace(captured(values, 0), is_deferred);
                vm.resolve_promise(captured(values, 1), Value::from_cell(namespace));
                match vm.pending {
                    Some(_) => Err(Throw),
                    None => Ok(Value::UNDEFINED),
                }
            });
            let failed = vm.new_closure("", 1, &values, |vm, values, _, args| {
                vm.reject_promise(captured(values, 1), args[0]);
                Ok(Value::UNDEFINED)
            });
            for module in needed {
                let evaluated = vm.evaluate(module)?;
                vm.perform_then(
                    evaluated,
                    Handler::Function(done),
                    Handler::Function(failed),
                    None,
                );
            }
            Ok(Value::UNDEFINED)
        });
        self.perform_then(ready, Handler::Function(run), Handler::None, None);
        Ok(result)
    }

    /// Like `import()` in the running script or module, but in the current realm.
    pub(crate) fn import_here(&mut self, specifier: Value) -> Result {
        // SAFETY: the top frame is on the stack.
        let referrer = self
            .top_frame
            .map(|frame| unsafe { frame.code() }.referrer());
        let referrer = referrer.unwrap_or_else(|| "".into());
        self.import_call(
            specifier,
            Value::UNDEFINED,
            &referrer,
            ImportPhase::Evaluation,
        )
    }

    fn import_request(&mut self, specifier: Value, options: Value) -> Result<ModuleRequest> {
        let specifier = self.to_js_string(specifier)?.to_string_lossy();
        let mut attributes = Vec::new();
        let needs_object = |vm: &mut Self, value: Value, what: &str| {
            value.downcast::<Object>().ok_or_else(|| {
                let message = format!("the {what} of `import()` must be an object");
                vm.throw(ErrorKind::TypeError, message)
            })
        };
        if !options.is_undefined() {
            let options = needs_object(self, options, "options")?;
            let key = self.key_from_str("with");
            let with = self.get(options, key)?;
            if !with.is_undefined() {
                let with = needs_object(self, with, "attributes")?;
                for key in self.enumerable_keys(with)? {
                    let value = self.get(with, key)?;
                    let Some(value) = value.downcast::<JsString>() else {
                        let message = "import attributes must be strings";
                        return Err(self.throw(ErrorKind::TypeError, message));
                    };
                    attributes.push((key.to_string_lossy(), value.to_string_lossy()));
                }
            }
        }
        Ok(ModuleRequest {
            specifier,
            attributes,
            phase: ImportPhase::Evaluation,
        })
    }
}

/// Returns `None` if the variable has no value yet.
fn read_variable(object: Gc<Object>, slot: u32) -> Option<Value> {
    let env = module(&object).env.get()?;
    Some(env.get(slot as usize)).filter(|value| !value.is_empty())
}

/// The internal methods of the objects with all exports, for names that are exports
impl Vm {
    /// Returns `None` if there is no such export.
    pub(crate) fn namespace_get(
        &mut self,
        namespace: &Namespace,
        key: PropertyKey,
    ) -> Result<Option<Value>> {
        if !self.namespace_has(namespace, key)? {
            return Ok(None);
        }
        let (object, part) = namespace.exports[&key];
        let value = match part {
            Part::Variable(slot) => read_variable(object, slot),
            Part::Whole(phase) => self.whole_module(object, phase),
        };
        match value {
            Some(value) => Ok(Some(value)),
            None => {
                let message = format!("`{}` is not initialized", key.to_string_lossy());
                Err(self.throw(ErrorKind::ReferenceError, message))
            }
        }
    }

    pub(crate) fn namespace_property(
        &mut self,
        namespace: &Namespace,
        key: PropertyKey,
    ) -> Result<Option<Slot>> {
        let attributes = Attributes::WRITABLE | Attributes::ENUMERABLE;
        let value = self.namespace_get(namespace, key)?;
        Ok(value.map(|value| Slot { value, attributes }))
    }

    /// <https://tc39.es/ecma262/#sec-module-namespace-exotic-objects-defineownproperty-p-desc>
    pub(crate) fn namespace_define(
        &mut self,
        namespace: &Namespace,
        key: PropertyKey,
        new: &Descriptor,
    ) -> Result<bool> {
        let Some(old) = self.namespace_get(namespace, key)? else {
            return Ok(false);
        };
        Ok(new.configurable != Some(true)
            && new.enumerable != Some(false)
            && new.writable != Some(false)
            && !new.is_accessor()
            && new.value.is_none_or(|value| same_value(value, old)))
    }
}

impl Namespace {
    pub fn names(&self) -> &[PropertyKey] {
        &self.names
    }
}
