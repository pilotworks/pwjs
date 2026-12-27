//! What the garbage collector needs to know about the runtime: the roots, and the
//! pointers in each type of cell.

use pwjs_gc::{Cell, Collection, Gc, Trace, Tracer};

use crate::cells::{Accessor, Environment, JsBigInt, JsString, KeyIterator, Symbol};
use crate::code::Code;
use crate::collections::WeakTable;
use crate::elements::Elements;
use crate::error::Pending;
use crate::globals::Globals;
use crate::host_objects::take_panic;
use crate::object::{Object, ObjectKind};
use crate::property::{Descriptor, PropertyKey, Slot};
use crate::structure::Structure;
use crate::value::Value;
use crate::vm::Vm;

impl Vm {
    /// Moves `value` to the heap. This is the only place where a collection
    /// starts by itself.
    #[inline]
    pub(crate) fn alloc<T: Cell>(&mut self, value: T) -> Gc<T> {
        if self.heap.should_collect() && self.gc_pauses == 0 && self.stack_base.is_some() {
            let collection = self.heap.next_collection();
            self.collect(collection, &value);
            if self.heap.is_over_max() {
                // Maybe that was only garbage among the old cells.
                if collection == Collection::Minor {
                    self.collect(Collection::Major, &value);
                }
                if self.heap.is_over_max() {
                    self.interrupt.run_out_of_memory();
                }
            }
        }
        // SAFETY: the documentation of `Vm` passes the condition about dropping
        // it on. `collect` finds all cells that this crate still uses, as long
        // as it follows the rules in `docs/memory.md`.
        unsafe { self.heap.alloc(value) }
    }

    /// Frees all objects that scripts can no longer reach. Must not be called
    /// from a host function.
    pub fn collect_garbage(&mut self) {
        assert!(self.stack_base.is_none(), "a script is running");
        self.collect(Collection::Major, &Value::UNDEFINED);
        if let Some(panic) = self.host_panic.take() {
            std::panic::resume_unwind(panic);
        }
    }

    /// Runs `f` without collections, for code that keeps cells where the GC does
    /// not see them.
    pub(crate) fn without_gc<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.gc_pauses += 1;
        let result = f(self);
        self.gc_pauses -= 1;
        result
    }

    /// `pending` is a value on its way to the heap.
    #[cold]
    #[inline(never)]
    fn collect(&mut self, collection: Collection, pending: &dyn Trace) {
        // Without `..`, so that new fields are not forgotten.
        let Self {
            heap,
            stack,
            stack_top,
            stack_base,
            gc_pauses: _,
            root_lists,
            realm,
            other_realms,
            type_names,
            atoms,
            names,
            null_structure,
            joining,
            symbols,
            symbol_registry,
            native_new_target,
            regexp_cache: _,
            kept_alive,
            registries,
            module_loader: _,
            // Only modules, which the realms keep.
            loads: _,
            graphs,
            last_graph: _,
            started_module_env,
            async_modules: _,
            identity: _,
            prototype_epoch: _,
            logs_gc,
            jit_compiler: _,
            jit_give_up_at: _,
            jit_rounds: _,
            logs_jit: _,
            jit_last_unit: _,
            jit_failed_unit: _,
            panic: _,
            object_image: _,
            interrupt: _,
            interrupt_address: _,
            jobs,
            waiters,
            mailbox: _,
            last_waiter: _,
            can_block: _,
            attachments: _,
            rejections,
            weak_objects,
            host_panic,
            pending: exception,
            random_state: _,
            top_frame,
        } = self;
        let trace_roots = |tracer: &mut Tracer<'_>| {
            pending.trace(tracer);
            if let Some(Pending::Exception(value, _)) = exception {
                value.trace(tracer);
            }
            realm.trace(tracer);
            let others = other_realms.iter().flatten();
            others.for_each(|realm| realm.trace(tracer));
            if let Some(base) = stack_base {
                tracer.mark_native_stack(*base);
            }
            stack.trace(*top_frame, *stack_top, tracer);
            root_lists.trace(tracer);
            type_names.all().trace(tracer);
            names.all().trace(tracer);
            null_structure.trace(tracer);
            jobs.iter().for_each(|job| job.trace(tracer));
            rejections.trace(tracer);
            waiters.iter().for_each(|waiter| waiter.trace(tracer));
            kept_alive.trace(tracer);
            started_module_env.trace(tracer);
            graphs.values().for_each(|graph| graph.trace(tracer));
            for (_, symbol) in symbols.all() {
                symbol.trace(tracer);
            }
            for symbol in symbol_registry.values() {
                symbol.trace(tracer);
            }
            native_new_target.trace(tracer);
            joining.trace(tracer);
        };
        let clear_weak = |tracer: &Tracer<'_>| {
            // Without this, every property name ever used would stay.
            atoms.retain(|_, string| tracer.is_marked((*string).into()));
            weak_objects.clear_dead(tracer);
            registries.retain(|registry| tracer.is_marked((*registry).into()));
            for registry in registries.iter() {
                if let ObjectKind::FinalizationRegistry(registry) = &registry.kind {
                    registry.clear_dead(tracer);
                }
            }
        };
        // This would be from a heap that is gone.
        drop(take_panic());
        let start = std::time::Instant::now();
        // SAFETY: these are all roots, together with what native code holds on
        // the stack.
        unsafe { heap.collect(collection, trace_roots, clear_weak) };
        // The host gets it back later. Scripts can go on, as the heap is in order.
        if let Some(panic) = take_panic() {
            host_panic.get_or_insert(panic);
        }
        if *logs_gc {
            let (time, bytes) = (start.elapsed(), heap.bytes());
            eprintln!("{collection:?} collection: {time:?}, {bytes} bytes left");
        }
    }
}

// SAFETY: reports the cell, if this is one.
unsafe impl Trace for Value {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        if let Some(cell) = self.as_cell() {
            tracer.mark(cell);
        }
    }
}

// SAFETY: an index holds nothing.
unsafe impl Trace for PropertyKey {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        match self {
            Self::Index(_) => {}
            Self::String(string) => string.trace(tracer),
            Self::Symbol(symbol) => symbol.trace(tracer),
        }
    }
}

// SAFETY: the attributes hold nothing.
unsafe impl Trace for Slot {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.value.trace(tracer);
    }
}

// SAFETY: the other fields are flags.
unsafe impl Trace for Descriptor {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        [self.value, self.get, self.set].trace(tracer);
    }
}

// SAFETY: reports all elements.
unsafe impl Trace for Elements {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        match self {
            Self::Dense(values) => values.trace(tracer),
            Self::Sparse(slots) => slots.values().for_each(|slot| slot.trace(tracer)),
        }
    }
}

// SAFETY: reports the names and everything stored under them.
unsafe impl Trace for Globals {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        for (key, global) in self.iter() {
            key.trace(tracer);
            global.lexical.map(|lexical| lexical.value).trace(tracer);
            global.property.trace(tracer);
        }
    }
}

// SAFETY: reports the property key, and the parts of a rope.
unsafe impl Trace for JsString {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.key().trace(tracer);
        if let Some((first, last)) = self.parts() {
            first.trace(tracer);
            last.trace(tracer);
        }
    }
}

// SAFETY: a symbol only refers to its description.
unsafe impl Trace for Symbol {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.description.trace(tracer);
    }
}

// SAFETY: a number holds nothing.
unsafe impl Trace for JsBigInt {
    fn trace(&self, _: &mut Tracer<'_>) {}
}

// SAFETY: `trace_ephemerons` reports the values, and `clear_weak` drops the keys.
unsafe impl Trace for WeakTable {
    fn trace(&self, _: &mut Tracer<'_>) {}
}

// SAFETY: reports both functions.
unsafe impl Trace for Accessor {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        [self.get, self.set].trace(tracer);
    }
}

// SAFETY: reports all keys and objects.
unsafe impl Trace for KeyIterator {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.keys.trace(tracer);
    }
}

// SAFETY: reports the parent and all variables.
unsafe impl Trace for Environment {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.parent.trace(tracer);
        self.slots.trace(tracer);
    }
}

// SAFETY: the other fields hold no cells.
unsafe impl Trace for Code {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.constants.trace(tracer);
        self.keys.trace(tracer);
        self.functions.trace(tracer);
        for site in &self.templates {
            site.object.get().trace(tracer);
        }
        for (_, state) in &*self.jit.loops.borrow() {
            state.cells.iter().for_each(|cell| tracer.mark(*cell));
        }
        for state in &*self.jit.units.borrow() {
            state.cells.iter().for_each(|cell| tracer.mark(*cell));
        }
    }
}

// SAFETY: reports everything but the transitions, which `clear_weak` handles.
unsafe impl Trace for Structure {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.trace_strong(tracer);
    }
}

// SAFETY: covers all fields, and all kinds without `_`.
unsafe impl Trace for Object {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.structure.get().trace(tracer);
        self.structure_for_children.get().trace(tracer);
        self.slots.trace(tracer);
        self.elements.borrow().trace(tracer);
        match &self.kind {
            ObjectKind::Ordinary(_)
            | ObjectKind::Array(_)
            | ObjectKind::Date(_)
            | ObjectKind::Temporal(_)
            | ObjectKind::RawJson
            | ObjectKind::ModuleSource(_)
            | ObjectKind::ShadowRealm(_)
            | ObjectKind::ArrayBuffer(_)
            | ObjectKind::Global
            // These come from the engine or the host API, which gives them no
            // way to hold on to values.
            | ObjectKind::Native(_) => {}
            ObjectKind::Function(function) => {
                function.code.trace(tracer);
                function.env.trace(tracer);
                function.name.get().trace(tracer);
                function.home.get().trace(tracer);
                if let Some(class) = &function.class {
                    class.initializer.get().trace(tracer);
                    class.private_methods.borrow().trace(tracer);
                }
            }
            ObjectKind::Bound(bound) => {
                bound.target.trace(tracer);
                [bound.this, bound.name, bound.length].trace(tracer);
                bound.args.trace(tracer);
            }
            ObjectKind::Arguments(mapped) => mapped.env.trace(tracer),
            ObjectKind::Primitive(value) => value.trace(tracer),
            ObjectKind::ArrayIterator(iterator) => iterator.object.get().trace(tracer),
            ObjectKind::StringIterator(iterator) => iterator.string.trace(tracer),
            ObjectKind::Closure(closure) => {
                closure.values.iter().for_each(|value| value.get().trace(tracer));
            }
            ObjectKind::Proxy(proxy) => proxy.trace(tracer),
            ObjectKind::Module(module) => module.trace(tracer),
            ObjectKind::Namespace(namespace) => namespace.trace(tracer),
            ObjectKind::TypedArray(array) => array.view.buffer.trace(tracer),
            ObjectKind::DataView(view) => view.buffer.trace(tracer),
            ObjectKind::WeakRef(cell) => cell.trace(tracer),
            ObjectKind::FinalizationRegistry(registry) => registry.trace(tracer),
            ObjectKind::Intl(intl) => intl.trace(tracer),
            ObjectKind::Resources(resources) => resources.trace(tracer),
            ObjectKind::Promise(data) => data.trace(tracer),
            ObjectKind::RegExp(data) => data.trace(tracer),
            ObjectKind::RegExpStringIterator(iterator) => iterator.trace(tracer),
            ObjectKind::Coroutine(coroutine) => coroutine.trace(tracer),
            ObjectKind::AsyncFromSyncIterator(iterator) => iterator.trace(tracer),
            ObjectKind::Host(cell) => cell.trace(tracer),
            ObjectKind::Map(table) | ObjectKind::Set(table) => table.trace(tracer),
            ObjectKind::MapIterator(iterator) => iterator.object.get().trace(tracer),
            ObjectKind::WeakMap(table) | ObjectKind::WeakSet(table) => table.trace(tracer),
            ObjectKind::IteratorHelper(helper) => helper.trace(tracer),
            ObjectKind::WrappedIterator(iterator) => iterator.trace(tracer),
            ObjectKind::Error(data) => {
                for entry in data.trace.borrow().iter() {
                    entry.code.trace(tracer);
                }
            }
        }
    }
}
