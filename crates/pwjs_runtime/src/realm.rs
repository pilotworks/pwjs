//! Realms: <https://tc39.es/ecma262/#sec-code-realms>
//!
//! Each realm has its own global object and builtins, while strings, symbols and the heap
//! belong to the [`Vm`]. Code and native functions know their realm. `Vm::realm` is that of
//! the running function, so nothing has to look it up.
//!
//! Calls into another realm all go through [`Vm::call`] or [`Vm::construct_with`], which
//! switch back afterwards. They are the only calls between JS functions that recurse in
//! Rust. There is no machine code for realms other than the first one, so it does not have
//! to check the realm of what it calls.

use std::collections::HashMap;

use pwjs_gc::{Gc, Heap, Trace, Tracer};

use crate::builtins::Result;
use crate::globals::Globals;
use crate::modules::ModuleKind;
use crate::object::{NativeFunction, Object, ObjectKind};
use crate::property::PropertyKey;
use crate::regexps::LastMatch;
use crate::structure::Structure;
use crate::value::Value;
use crate::vm::{Proto, Vm, alloc};

pub(crate) struct Realm {
    pub id: u16,
    pub globals: Globals,
    pub global_object: Gc<Object>,
    pub object_prototype: Gc<Object>,
    pub function_prototype: Gc<Object>,
    pub array_prototype: Gc<Object>,
    /// `Array` itself.
    pub array_class: Option<Gc<Object>>,
    /// Throws for the `callee` of a strict `arguments` object.
    pub throw_type_error: Value,
    pub number_prototype: Gc<Object>,
    pub string_prototype: Gc<Object>,
    pub boolean_prototype: Gc<Object>,
    pub symbol_prototype: Gc<Object>,
    pub iterator_prototype: Gc<Object>,
    pub array_iterator_prototype: Gc<Object>,
    /// The original `next` method of array iterators.
    pub array_iterator_next: Value,
    /// The original `Array.prototype.values`, which `arguments` objects use too.
    pub array_values: Value,
    pub string_iterator_prototype: Gc<Object>,
    /// `Promise` itself.
    pub promise_class: Value,
    /// `RegExp` itself.
    pub regexp_class: Value,
    /// What `RegExp.prototype` had at first, as far as other methods use it.
    pub regexp_methods: Vec<(PropertyKey, Value)>,
    /// The accessor for `RegExp[Symbol.species]`.
    pub regexp_species: Value,
    /// The structure of regular expressions that nothing has changed.
    pub regexp_structure: Option<Gc<Structure>>,
    /// The original `RegExp.prototype.exec`.
    pub regexp_exec: Value,
    /// `ArrayBuffer` and `SharedArrayBuffer` themselves.
    pub buffer_classes: [Value; 2],
    /// The prototype and constructor for each `ElementKind`.
    pub typed_arrays: Vec<(Gc<Object>, Gc<Object>)>,
    /// Every module, by the number that its code has.
    pub all_modules: Vec<Gc<Object>>,
    /// The modules that others can import, by name and kind.
    pub modules: HashMap<(String, ModuleKind), Gc<Object>>,
    /// `%AbstractModuleSource%`, once something needed it.
    pub abstract_module_source: Value,
    pub last_match: LastMatch,
    /// The functions of `self_hosted.js`, once something needed one.
    pub self_hosted: Value,
    /// See `Vm::legacy_symbol`.
    pub legacy_symbol: Option<Gc<crate::cells::Symbol>>,
    /// The original `eval`.
    pub eval_function: Value,
    /// See [`Vm::proto`].
    pub protos: [Gc<Object>; Proto::COUNT],
    /// The prototypes for `ErrorKind::CLASSES`.
    pub error_prototypes: [Gc<Object>; 7],
}

impl Realm {
    /// Creates the objects that builtins refer to. `Vm::install_builtins` does the rest.
    pub fn new(heap: &mut Heap, id: u16, null_structure: Gc<Structure>, empty: Value) -> Self {
        let object_prototype = Object::new(null_structure, ObjectKind::ordinary());
        let object_prototype = alloc(heap, object_prototype);
        let structure = alloc(heap, Structure::root(Some(object_prototype)));
        object_prototype.set_structure_for_children(structure);
        let mut object = |kind| alloc(heap, Object::new(structure, kind));
        // The spec makes this one a function, for old code that calls it.
        let function_prototype = object(ObjectKind::Native(NativeFunction {
            name: String::new(),
            length: 0,
            is_constructor: false,
            intrinsic: Default::default(),
            call: Box::new(|_, _, _| Ok(Value::UNDEFINED)),
        }));
        function_prototype.realm.set(id);
        let array_prototype = object(ObjectKind::Array(Default::default()));
        let number_prototype = object(ObjectKind::Primitive(Value::from_i32(0)));
        let string_prototype = object(ObjectKind::Primitive(empty));
        let boolean_prototype = object(ObjectKind::Primitive(Value::FALSE));
        let symbol_prototype = object(ObjectKind::ordinary());
        let global_object = object(ObjectKind::Global);
        global_object.realm.set(id);
        let protos = [(); Proto::COUNT].map(|()| object(ObjectKind::ordinary()));
        let iterator_prototype = object(ObjectKind::ordinary());
        // All others inherit from the first one.
        let error_prototype = object(ObjectKind::ordinary());
        let structure = alloc(heap, Structure::root(Some(error_prototype)));
        error_prototype.set_structure_for_children(structure);
        let mut error_prototypes = [error_prototype; 7];
        for prototype in &mut error_prototypes[1..] {
            *prototype = alloc(heap, Object::new(structure, ObjectKind::ordinary()));
        }

        let structure = alloc(heap, Structure::root(Some(iterator_prototype)));
        iterator_prototype.set_structure_for_children(structure);
        let [array_iterator_prototype, string_iterator_prototype] =
            [(); 2].map(|()| alloc(heap, Object::new(structure, ObjectKind::ordinary())));
        Self {
            id,
            globals: Globals::default(),
            global_object,
            object_prototype,
            function_prototype,
            array_prototype,
            array_class: None,
            throw_type_error: Value::UNDEFINED,
            number_prototype,
            string_prototype,
            boolean_prototype,
            symbol_prototype,
            iterator_prototype,
            array_iterator_prototype,
            array_iterator_next: Value::UNDEFINED,
            array_values: Value::UNDEFINED,
            string_iterator_prototype,
            promise_class: Value::UNDEFINED,
            regexp_class: Value::UNDEFINED,
            regexp_methods: Vec::new(),
            regexp_species: Value::UNDEFINED,
            regexp_structure: None,
            regexp_exec: Value::UNDEFINED,
            buffer_classes: [Value::UNDEFINED; 2],
            typed_arrays: Vec::new(),
            all_modules: Vec::new(),
            modules: HashMap::new(),
            abstract_module_source: Value::UNDEFINED,
            last_match: LastMatch::None,
            self_hosted: Value::UNDEFINED,
            legacy_symbol: None,
            eval_function: Value::UNDEFINED,
            protos,
            error_prototypes,
        }
    }

    /// All prototypes that can be the default of a constructor, in the same order for each
    /// realm.
    fn prototypes(&self) -> impl Iterator<Item = Gc<Object>> {
        let single = [
            self.object_prototype,
            self.function_prototype,
            self.array_prototype,
            self.number_prototype,
            self.string_prototype,
            self.boolean_prototype,
            self.symbol_prototype,
            self.iterator_prototype,
        ];
        let single = single.into_iter();
        let many = self.protos.iter().chain(&self.error_prototypes).copied();
        let typed_arrays = self.typed_arrays.iter().map(|(prototype, _)| *prototype);
        single.chain(many).chain(typed_arrays)
    }
}

// SAFETY: reports all fields that refer to cells. There is no `..`, so that new ones are not
// forgotten.
unsafe impl Trace for Realm {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        let Self {
            id: _,
            globals,
            global_object,
            object_prototype,
            function_prototype,
            array_prototype,
            array_class,
            throw_type_error,
            number_prototype,
            string_prototype,
            boolean_prototype,
            symbol_prototype,
            iterator_prototype,
            array_iterator_prototype,
            array_iterator_next,
            array_values,
            string_iterator_prototype,
            promise_class,
            regexp_class,
            regexp_methods,
            regexp_species,
            regexp_structure,
            regexp_exec,
            buffer_classes,
            typed_arrays,
            all_modules,
            modules: _,
            last_match,
            self_hosted,
            abstract_module_source,
            legacy_symbol,
            eval_function,
            protos,
            error_prototypes,
        } = self;
        globals.trace(tracer);
        for object in [
            global_object,
            object_prototype,
            function_prototype,
            array_prototype,
            number_prototype,
            string_prototype,
            boolean_prototype,
            symbol_prototype,
            iterator_prototype,
            array_iterator_prototype,
            string_iterator_prototype,
        ] {
            object.trace(tracer);
        }
        array_class.trace(tracer);
        regexp_structure.trace(tracer);
        for (key, value) in regexp_methods {
            key.trace(tracer);
            value.trace(tracer);
        }
        legacy_symbol.trace(tracer);
        for value in [
            throw_type_error,
            array_iterator_next,
            array_values,
            promise_class,
            regexp_class,
            regexp_species,
            regexp_exec,
            self_hosted,
            abstract_module_source,
            eval_function,
        ] {
            value.trace(tracer);
        }
        buffer_classes[..].trace(tracer);
        for (prototype, class) in typed_arrays {
            prototype.trace(tracer);
            class.trace(tracer);
        }
        all_modules.trace(tracer);
        last_match.trace(tracer);
        protos[..].trace(tracer);
        error_prototypes[..].trace(tracer);
    }
}

impl Vm {
    /// Creates another realm and returns its global object. Only frees it with the VM.
    pub(crate) fn create_realm(&mut self) -> Result<Gc<Object>> {
        let Ok(id) = u16::try_from(self.other_realms.len()) else {
            let message = "there are too many realms";
            return Err(self.throw(crate::error::ErrorKind::RangeError, message));
        };
        let empty = self.new_string([]);
        // Some of the builtins are in vectors for a while.
        self.without_gc(|vm| {
            let realm = Realm::new(&mut vm.heap, id, vm.null_structure, empty);
            let global = realm.global_object;
            vm.other_realms.push(Some(Box::new(realm)));
            vm.in_realm(id, |vm| {
                vm.install_builtins();
                Ok(global)
            })
        })
    }

    /// Makes another realm the current one.
    pub(crate) fn switch_realm(&mut self, id: u16) {
        if id == self.realm.id {
            return;
        }
        let mut other = self.other_realms[usize::from(id)].take();
        let realm = other.as_mut().expect("only the current realm is missing");
        std::mem::swap(&mut self.realm, realm);
        let old = realm.id;
        self.other_realms[usize::from(old)] = other;
    }

    /// Runs `f` with another realm as the current one.
    #[inline]
    pub(crate) fn in_realm<R>(
        &mut self,
        id: u16,
        f: impl FnOnce(&mut Self) -> Result<R>,
    ) -> Result<R> {
        let old = self.realm.id;
        self.switch_realm(id);
        let result = f(self);
        self.switch_realm(old);
        result
    }

    fn realm(&self, id: u16) -> &Realm {
        let other = self.other_realms[usize::from(id)].as_deref();
        other.unwrap_or(&self.realm)
    }

    /// Returns the properties of a global object.
    pub(crate) fn globals_of(&mut self, global: Gc<Object>) -> &mut Globals {
        let other = self.other_realms[usize::from(global.realm.get())].as_deref_mut();
        &mut other.unwrap_or(&mut self.realm).globals
    }

    /// Returns the realm of a function. Bound functions and proxies have none themselves.
    #[inline]
    pub(crate) fn realm_of(&self, function: Gc<Object>) -> u16 {
        match &function.kind {
            ObjectKind::Function(function) => function.code.realm,
            ObjectKind::Native(_) | ObjectKind::Closure(_) => function.realm.get(),
            _ => self.realm.id,
        }
    }

    /// Whether an object is `Array` of another realm.
    pub(crate) fn is_other_array_class(&self, class: Gc<Object>) -> bool {
        let id = self.realm_of(class);
        id != self.realm.id && self.realm(id).array_class == Some(class)
    }

    /// Returns what a default prototype of this realm is in the realm of `function`.
    pub(crate) fn default_for(&self, function: Gc<Object>, default: Gc<Object>) -> Gc<Object> {
        let id = self.realm_of(function);
        if id == self.realm.id {
            return default;
        }
        let index = self.realm.prototypes().position(|old| old == default);
        let other = index.and_then(|index| self.realm(id).prototypes().nth(index));
        other.unwrap_or(default)
    }
}
