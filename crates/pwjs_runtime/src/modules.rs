//! Modules: <https://tc39.es/ecma262/#sec-modules>
//!
//! A module is an object that scripts never see. All of them stay in [`Vm::modules`] for as
//! long as the VM exists, so native code here can keep them in vectors.
//!
//! The code of a module is a coroutine. Linking runs it up to the point where the functions
//! exist, and evaluating makes it go on from there.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;

use pwjs_bytecode::{CodeBlock, ModuleInfo, ModuleRequest, Op, compile_module};
use pwjs_gc::{Gc, Trace, Tracer};
use pwjs_syntax::scope::analyze_module;
use pwjs_syntax::{Arena, parse_module, stack};

use crate::builtins::Result;
use crate::cells::{Environment, JsString};
use crate::code::Source;
use crate::coroutines::Mode;
use crate::error::{Error, ErrorKind, Throw};
use crate::evals::Failure;
use crate::object::{Function, Object, ObjectKind};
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

    /// Returns what `import.meta.url` is for a module.
    fn url(&self, name: &str) -> String {
        name.to_owned()
    }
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
    /// `None` for JSON, which has nothing to run.
    function: Option<Gc<Object>>,
    has_await: bool,
    env: Cell<Option<Gc<Environment>>>,
    coroutine: Cell<Option<Gc<Object>>>,
    /// The module for each request, once all of them are there.
    loaded: RefCell<Vec<Gc<Object>>>,
    namespace: Cell<Option<Gc<Object>>>,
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
    exports: HashMap<PropertyKey, Export>,
}

/// A variable of a module, or `None` for all of its exports.
type Export = (Gc<Object>, Option<u32>);

// SAFETY: reports all keys and modules.
unsafe impl Trace for Namespace {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.names.trace(tracer);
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
        Ok(self.add_module(name, *info, Some(function), has_await, false))
    }

    fn add_module(
        &mut self,
        name: &str,
        info: ModuleInfo,
        function: Option<Gc<Object>>,
        has_await: bool,
        is_json: bool,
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
        let kind = ObjectKind::Module(Box::new(module));
        let object = self.alloc(Object::new(self.null_structure, kind));
        self.realm
            .modules
            .insert((name.to_owned(), is_json), object);
        object
    }

    /// Creates a module whose default export is a value from JSON.
    /// <https://tc39.es/ecma262/#sec-parsejsonmodule>
    fn json_module(&mut self, text: &str, name: &str) -> Result<Gc<Object>> {
        let units: Vec<_> = text.encode_utf16().collect();
        let value = self.parse_json(&units)?;
        let env = self.alloc(Environment::new(None, 1));
        env.set(0, value);
        let info = ModuleInfo {
            local_exports: vec![("default".to_owned(), 0)],
            slots: 1,
            ..ModuleInfo::default()
        };
        let object = self.add_module(name, info, None, false, true);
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
        let mut is_json = false;
        for (key, value) in &request.attributes {
            if key != "type" || value != "json" {
                let message = format!("unsupported import attribute `{key}: {value:?}`");
                return Err(self.throw(attribute_error, message));
            }
            is_json = true;
        }
        let Some(mut loader) = self.module_loader.take() else {
            let message = "there is no loader for modules";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let result = loader.resolve(&request.specifier, referrer).map(|name| {
            let key = (name, is_json);
            match self.realm.modules.get(&key) {
                Some(module) => (key.0, Ok(*module)),
                None => {
                    let text = loader.load(&key.0);
                    (key.0, Err(text))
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
            Ok((name, Err(Ok(text)))) if is_json => self.json_module(&text, &name),
            Ok((name, Err(Ok(text)))) => self.compile_module(&text, &name),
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
            open.extend(loaded.iter().rev());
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
            return Resolution::Found((object, Some(*slot)));
        }
        let loaded = module.loaded.borrow();
        let mut indirect = module.info.indirect_exports.iter();
        if let Some((_, request, import)) = indirect.find(|(other, ..)| other == name) {
            let from = loaded[*request as usize];
            return match import {
                Some(import) => self.resolve_export(from, import, seen),
                None => Resolution::Found((from, None)),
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
    fn module_namespace(&mut self, object: Gc<Object>) -> Gc<Object> {
        if let Some(namespace) = module(&object).namespace.get() {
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
                exports: HashMap::new(),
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
        let tag = self.new_string_from("Module");
        let key = self.symbols.to_string_tag;
        self.define(namespace, key, tag, Attributes::NONE);
        namespace.is_extensible.set(false);
        // The write barrier goes here.
        module(&object).namespace.set(Some(namespace));
        namespace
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
        for required in loaded {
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
                None => (from, None),
            };
            let value = match export {
                (module, Some(slot)) => {
                    Value::from_cell(self.alloc(ImportBinding { module, slot }))
                }
                (module, None) => Value::from_cell(self.module_namespace(module)),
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
        let loaded = own.loaded.borrow().clone();
        for required in loaded {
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
        read_export((binding.module, Some(binding.slot)))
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
    ) -> Result<()> {
        // SAFETY: the frame is on the stack.
        let referrer = unsafe { frame.code() }.referrer();
        let result = match op {
            Op::LoadImportMeta => self.import_meta(&referrer),
            Op::ImportCall => {
                // SAFETY: as above, and `CodeBlock::verify` checked the registers.
                let (specifier, options) = unsafe { (frame.get(specifier), frame.get(options)) };
                self.import_call(specifier, options, &referrer)?
            }
            _ => unreachable!("{op:?} is not one of these"),
        };
        // SAFETY: as above.
        unsafe { frame.set(dst, result) };
        Ok(())
    }

    /// <https://tc39.es/ecma262/#sec-meta-properties-runtime-semantics-evaluation>
    fn import_meta(&mut self, name: &str) -> Value {
        let key = (name.to_owned(), false);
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
    fn import_call(&mut self, specifier: Value, options: Value, referrer: &str) -> Result {
        let promise = self.new_promise();
        let result = Value::from_cell(promise);
        let loaded = self.import_request(specifier, options).and_then(|request| {
            let module = self.load_module(referrer, &request, ErrorKind::TypeError)?;
            self.load_requested(module)?;
            Ok(module)
        });
        let Ok(module) = loaded else {
            let error = self.take_exception()?;
            self.reject_promise(promise, error);
            return Ok(result);
        };
        // <https://tc39.es/ecma262/#sec-ContinueDynamicImport>
        let ready = self.new_promise();
        self.resolve_promise(ready, Value::UNDEFINED);
        let values = [Value::from_cell(module), result];
        let run = self.new_closure("", 0, &values, |vm, values, _, _| {
            let (module, promise) = (captured(values, 0), captured(values, 1));
            if vm.link(module).is_err() {
                let error = vm.take_exception()?;
                vm.reject_promise(promise, error);
                return Ok(Value::UNDEFINED);
            }
            let evaluated = vm.evaluate(module)?;
            let values = [Value::from_cell(module), Value::from_cell(promise)];
            let done = vm.new_closure("", 0, &values, |vm, values, _, _| {
                let namespace = vm.module_namespace(captured(values, 0));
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
            vm.perform_then(
                evaluated,
                Handler::Function(done),
                Handler::Function(failed),
                None,
            );
            Ok(Value::UNDEFINED)
        });
        self.perform_then(ready, Handler::Function(run), Handler::None, None);
        Ok(result)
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
        })
    }
}

/// Returns `None` if the variable has no value yet.
fn read_export((object, slot): Export) -> Option<Value> {
    let own = module(&object);
    let Some(slot) = slot else {
        let namespace = own.namespace.get();
        return Some(Value::from_cell(namespace.expect("created when linking")));
    };
    let env = own.env.get()?;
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
        let Some(export) = namespace.exports.get(&key) else {
            return Ok(None);
        };
        if export.1.is_none() {
            return Ok(Some(Value::from_cell(self.module_namespace(export.0))));
        }
        match read_export(*export) {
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
    pub fn has(&self, key: PropertyKey) -> bool {
        self.exports.contains_key(&key)
    }

    pub fn names(&self) -> &[PropertyKey] {
        &self.names
    }
}
