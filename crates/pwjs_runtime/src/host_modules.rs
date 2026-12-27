//! Modules for hosts that must not block while they load sources.

use std::cell::Cell;
use std::rc::Rc;

use pwjs_gc::Gc;

use crate::error::Throw;
use crate::host::{Context, Exception, Handle, HostResult};
use crate::modules::{First, ModuleLoad};
use crate::object::{NativeFunction, Object};
use crate::promises::Handler;
use crate::value::Value;
use crate::vm::Vm;

/// A module that is loaded and linked, with everything that it needs.
#[derive(Clone, PartialEq)]
pub struct HostModule {
    handle: Handle,
    realm: u16,
}

impl std::fmt::Debug for HostModule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Module").finish_non_exhaustive()
    }
}

impl Context<'_> {
    /// Loads and links the module with this unique name, and everything that it needs.
    ///
    /// Calls `done` in a microtask once that is done or failed, also if nothing had to wait.
    /// As all functions here, this only fails with errors that scripts cannot catch.
    pub fn load_module(
        &mut self,
        name: &str,
        done: impl FnOnce(&mut Context<'_>, HostResult<HostModule>) + 'static,
    ) -> HostResult<()> {
        self.load_first(done, |_| Ok(First::Name(name)))
    }

    /// Like [`Self::load_module`] for a module whose source the host has already. `name` is
    /// what its imports are relative to, and what `import.meta.url` comes from. Others cannot
    /// import it, so several modules can have the same name, such as those in one HTML file.
    pub fn load_module_source(
        &mut self,
        source: &str,
        name: &str,
        done: impl FnOnce(&mut Context<'_>, HostResult<HostModule>) + 'static,
    ) -> HostResult<()> {
        self.load_first(done, |vm| {
            let module = vm.compile_module(source, name, false)?;
            Ok(First::Module(module))
        })
    }

    fn load_first<'a>(
        &mut self,
        done: impl FnOnce(&mut Context<'_>, HostResult<HostModule>) + 'static,
        first: impl FnOnce(&mut Vm) -> Result<First<'a>, Throw>,
    ) -> HostResult<()> {
        self.run_unit(|vm| {
            let loading = match first(vm) {
                Ok(first) => vm.load_graph(first)?,
                Err(Throw) => {
                    let error = vm.take_exception()?;
                    let promise = vm.new_promise();
                    vm.reject_promise(promise, error);
                    promise
                }
            };
            vm.when_settled(loading, |vm, result| {
                let result = match result {
                    Ok(module) => {
                        let object = module.downcast().expect("the graph has one");
                        match vm.link(object) {
                            Ok(()) => Ok(module),
                            Err(Throw) => Err(vm.take_exception()?),
                        }
                    }
                    Err(error) => Err(error),
                };
                let result = match result {
                    Ok(module) => Ok(HostModule {
                        handle: vm.handle(module),
                        realm: vm.realm.id,
                    }),
                    Err(error) => Err(Exception::Value(vm.host_value(error))),
                };
                done(&mut Context { vm }, result);
                Ok(())
            });
            Ok(())
        })
    }

    /// Hands in the source of a module for which [`ModuleLoader::load_later`] returned true,
    /// or a message about why there is none. JS, JSON and text have to be UTF-8.
    ///
    /// This runs no scripts by itself. If the source needs other modules, the loader learns
    /// about them before this returns. Only the first call for a load has an effect.
    ///
    /// [`ModuleLoader::load_later`]: crate::ModuleLoader::load_later
    pub fn finish_load(
        &mut self,
        load: &ModuleLoad,
        source: Result<impl Into<Vec<u8>>, String>,
    ) -> HostResult<()> {
        let source = source.map(Into::into);
        self.run_unit(|vm| vm.finish_load(load, source))
    }

    /// Runs a module, and first those that it needs, unless they ran before. This returns at
    /// the first `await` at the top level of one of them, if there is any.
    ///
    /// Calls `done` in a microtask once everything ran to its end, or threw.
    pub fn evaluate_module(
        &mut self,
        module: &HostModule,
        done: impl FnOnce(&mut Context<'_>, HostResult<()>) + 'static,
    ) -> HostResult<()> {
        self.run_unit(|vm| {
            let object: Gc<Object> = vm.unwrap(&module.handle).downcast().expect("it is one");
            vm.in_realm(module.realm, |vm| {
                let promise = vm.evaluate(object)?;
                vm.when_settled(promise, |vm, result| {
                    let result = match result {
                        Ok(_) => Ok(()),
                        Err(error) => Err(Exception::Value(vm.host_value(error))),
                    };
                    done(&mut Context { vm }, result);
                    Ok(())
                });
                Ok(())
            })
        })
    }

    fn run_unit(&mut self, f: impl FnOnce(&mut Vm) -> Result<(), Throw>) -> HostResult<()> {
        self.run(|vm| f(vm).map(|()| Value::UNDEFINED)).map(drop)
    }
}

impl Vm {
    /// Calls `done` in a microtask once the promise has a result.
    fn when_settled(
        &mut self,
        promise: Gc<Object>,
        done: impl FnOnce(&mut Self, Result<Value, Value>) -> Result<(), Throw> + 'static,
    ) {
        let done = Rc::new(Cell::new(Some(done)));
        let other = done.clone();
        let fulfilled = self.job(move |vm, value| match done.take() {
            Some(done) => done(vm, Ok(value)),
            None => Ok(()),
        });
        let rejected = self.job(move |vm, error| match other.take() {
            Some(done) => done(vm, Err(error)),
            None => Ok(()),
        });
        self.perform_then(promise, fulfilled, rejected, None);
    }

    fn job(&mut self, call: impl Fn(&mut Self, Value) -> Result<(), Throw> + 'static) -> Handler {
        let function = self.new_native(NativeFunction {
            name: String::new(),
            length: 1,
            is_constructor: false,
            intrinsic: Cell::default(),
            call: Box::new(move |vm, _, args| call(vm, args[0]).map(|()| Value::UNDEFINED)),
        });
        Handler::Function(Value::from_cell(function))
    }
}
