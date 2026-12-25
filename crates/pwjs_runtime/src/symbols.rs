//! `Symbol`: <https://tc39.es/ecma262/#sec-symbol-objects>

use pwjs_gc::Gc;

use crate::builtins::{Builtin, Result, arg};
use crate::cells::{JsString, Symbol};
use crate::convert::Hint;
use crate::error::ErrorKind;
use crate::object::{Object, ObjectKind};
use crate::property::{Attributes, PropertyKey};
use crate::value::Value;
use crate::vm::Vm;

macro_rules! well_known {
    ($($name:ident = $text:literal,)*) => {
        /// <https://tc39.es/ecma262/#sec-well-known-symbols>, as property keys.
        pub(crate) struct WellKnownSymbols {
            $(pub $name: PropertyKey,)*
        }

        impl WellKnownSymbols {
            /// `create` gets the description, such as `Symbol.iterator`.
            pub fn new(mut create: impl FnMut(&str) -> Gc<Symbol>) -> Self {
                Self {
                    $($name: PropertyKey::Symbol(create(concat!("Symbol.", $text))),)*
                }
            }

            /// Returns all of them with the property of `Symbol` that has each.
            pub fn all(&self) -> Vec<(&'static str, PropertyKey)> {
                vec![$(($text, self.$name),)*]
            }
        }
    };
}

well_known! {
    async_iterator = "asyncIterator",
    has_instance = "hasInstance",
    is_concat_spreadable = "isConcatSpreadable",
    iterator = "iterator",
    match_ = "match",
    match_all = "matchAll",
    replace = "replace",
    search = "search",
    species = "species",
    split = "split",
    to_primitive = "toPrimitive",
    to_string_tag = "toStringTag",
    unscopables = "unscopables",
}

impl Vm {
    pub(crate) fn install_symbol(&mut self) {
        let prototype = self.symbol_prototype;
        let methods: [(&str, u32, Builtin); 2] =
            [("toString", 0, to_string), ("valueOf", 0, value_of)];
        self.define_methods(prototype, &methods);
        let class = self.define_class("Symbol", 0, Box::new(constructor), prototype);
        let methods: [(&str, u32, Builtin); 2] =
            [("for", 1, symbol_for), ("keyFor", 1, symbol_key_for)];
        self.define_methods(class, &methods);
        for (name, symbol) in self.symbols.all() {
            let key = self.key_from_str(name);
            let symbol = self.key_to_value(symbol);
            self.define(class, key, symbol, Attributes::NONE);
        }

        let key = self.key_from_str("description");
        self.define_getter(prototype, key, "get description", description);
        self.define_tag(prototype, "Symbol");
        let key = self.symbols.to_primitive;
        let name = "[Symbol.toPrimitive]";
        self.define_method(prototype, key, name, 1, value_of, Attributes::CONFIGURABLE);
    }

    /// Defines `Symbol.toStringTag`.
    pub(crate) fn define_tag(&mut self, object: Gc<Object>, tag: &str) {
        let tag = self.new_string_from(tag);
        let key = self.symbols.to_string_tag;
        self.define(object, key, tag, Attributes::CONFIGURABLE);
    }
}

/// <https://tc39.es/ecma262/#sec-symbol-description>
fn constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    if this.is_empty() {
        return Err(vm.throw(ErrorKind::TypeError, "`Symbol` is not a constructor"));
    }
    let description = match arg(args, 0) {
        value if value.is_undefined() => None,
        value => Some(to_string_cell(vm, value)?),
    };
    let symbol = vm.alloc(Symbol {
        description,
        is_registered: false,
        is_private: false,
    });
    Ok(Value::from_cell(symbol))
}

fn to_string_cell(vm: &mut Vm, value: Value) -> Result<Gc<JsString>> {
    if let Some(string) = value.downcast() {
        return Ok(string);
    }
    let mut units = Vec::new();
    vm.append_string(value, &mut units)?;
    Ok(vm.alloc(JsString::new(units)))
}

/// <https://tc39.es/ecma262/#sec-symbol.for>
fn symbol_for(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let key = to_string_cell(vm, arg(args, 0))?;
    if let Some(symbol) = vm.symbol_registry.get(key.units()) {
        return Ok(Value::from_cell(*symbol));
    }
    let symbol = vm.alloc(Symbol {
        description: Some(key),
        is_registered: true,
        is_private: false,
    });
    vm.symbol_registry.insert(key.units().into(), symbol);
    Ok(Value::from_cell(symbol))
}

/// <https://tc39.es/ecma262/#sec-symbol.keyfor>
fn symbol_key_for(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let Some(symbol) = arg(args, 0).downcast::<Symbol>() else {
        return Err(vm.throw(ErrorKind::TypeError, "Symbol.keyFor needs a symbol"));
    };
    let key = symbol.description.filter(|_| symbol.is_registered);
    Ok(key.map_or(Value::UNDEFINED, Value::from_cell))
}

/// <https://tc39.es/ecma262/#sec-thissymbolvalue>
fn this_symbol(vm: &mut Vm, this: Value) -> Result<Gc<Symbol>> {
    let object = this.downcast::<Object>();
    let value = match object.as_ref().map(|object| &object.kind) {
        Some(ObjectKind::Primitive(value)) => *value,
        _ => this,
    };
    value
        .downcast()
        .ok_or_else(|| vm.throw(ErrorKind::TypeError, "this method needs a symbol"))
}

/// <https://tc39.es/ecma262/#sec-symbol.prototype.valueof>, which also serves as
/// `Symbol.prototype[Symbol.toPrimitive]`.
fn value_of(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    this_symbol(vm, this).map(Value::from_cell)
}

fn to_string(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let text = this_symbol(vm, this)?.descriptive_string();
    Ok(vm.new_string(text))
}

fn description(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let description = this_symbol(vm, this)?.description;
    Ok(description.map_or(Value::UNDEFINED, Value::from_cell))
}

impl Hint {
    /// Returns the argument for `Symbol.toPrimitive` methods.
    pub(crate) fn name(self, vm: &mut Vm) -> Value {
        match self {
            Self::Default => vm.key_to_value(vm.names.default),
            Self::Number => vm.type_names.number,
            Self::String => vm.type_names.string,
        }
    }
}
