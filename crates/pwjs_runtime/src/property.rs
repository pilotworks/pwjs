//! Property keys, attributes and descriptors.

use std::ops::BitOr;

use pwjs_gc::Gc;

use crate::cells::{JsString, Symbol};
use crate::convert::number_to_string;
use crate::value::Value;
use crate::vm::Vm;

/// A property key in its unique form, so that comparing keys is cheap.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum PropertyKey {
    /// An array index: a canonical integer below 2^32 - 1.
    Index(u32),
    /// Any other string. There is only one such cell for each content.
    String(Gc<JsString>),
    Symbol(Gc<Symbol>),
}

impl PropertyKey {
    pub(crate) fn to_string_lossy(self) -> String {
        match self {
            Self::Index(index) => index.to_string(),
            Self::String(string) => string.to_string_lossy(),
            Self::Symbol(symbol) if symbol.is_private => symbol.description().unwrap_or_default(),
            Self::Symbol(symbol) => String::from_utf16_lossy(&symbol.descriptive_string()),
        }
    }

    pub(crate) fn is_symbol(self) -> bool {
        matches!(self, Self::Symbol(_))
    }

    /// Whether scripts must not notice a property with this key, except through its
    /// private name.
    pub(crate) fn is_private(self) -> bool {
        matches!(self, Self::Symbol(symbol) if symbol.is_private)
    }
}

/// Parses an array index such as `"12"`, but not `"012"`.
fn parse_index(units: &[u16]) -> Option<u32> {
    if units.is_empty() || units.len() > 10 || (units[0] == u16::from(b'0') && units.len() > 1) {
        return None;
    }
    let mut index: u64 = 0;
    for &unit in units {
        let digit = unit.checked_sub(u16::from(b'0')).filter(|&d| d < 10)?;
        index = index * 10 + u64::from(digit);
    }
    u32::try_from(index).ok().filter(|&index| index != u32::MAX)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Attributes(u8);

impl Attributes {
    pub const NONE: Self = Self(0);
    pub const WRITABLE: Self = Self(1);
    pub const ENUMERABLE: Self = Self(2);
    pub const CONFIGURABLE: Self = Self(4);
    /// The value is an `Accessor` cell.
    pub const ACCESSOR: Self = Self(8);
    /// What assignment creates.
    pub const DEFAULT: Self = Self(7);
    /// What most builtin properties have.
    pub const HIDDEN: Self = Self(5);

    pub fn has(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Returns `flag` if `condition` holds, otherwise nothing.
    pub fn when(condition: bool, flag: Self) -> Self {
        if condition { flag } else { Self::NONE }
    }
}

impl BitOr for Attributes {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// A stored property. The value is an `Accessor` cell if the attributes say so.
#[derive(Clone, Copy)]
pub(crate) struct Slot {
    pub value: Value,
    pub attributes: Attributes,
}

/// <https://tc39.es/ecma262/#sec-property-descriptor-specification-type>
#[derive(Default, Clone, Copy)]
pub(crate) struct Descriptor {
    pub value: Option<Value>,
    pub get: Option<Value>,
    pub set: Option<Value>,
    pub writable: Option<bool>,
    pub enumerable: Option<bool>,
    pub configurable: Option<bool>,
}

impl Descriptor {
    /// Describes what assignment creates.
    pub fn of_data(value: Value) -> Self {
        Self {
            value: Some(value),
            writable: Some(true),
            enumerable: Some(true),
            configurable: Some(true),
            ..Self::default()
        }
    }

    pub fn is_accessor(&self) -> bool {
        self.get.is_some() || self.set.is_some()
    }

    pub fn is_data(&self) -> bool {
        self.value.is_some() || self.writable.is_some()
    }
}

// Property keys that the engine itself uses.
macro_rules! names {
    ($($name:ident = $text:literal,)*) => {
        pub(crate) struct Names {
            $(pub $name: PropertyKey,)*
        }

        impl Names {
            pub fn new(mut key: impl FnMut(&str) -> PropertyKey) -> Self {
                Self {
                    $($name: key($text),)*
                }
            }

            pub fn all(&self) -> Vec<PropertyKey> {
                vec![$(self.$name,)*]
            }
        }
    };
}

names! {
    callee = "callee",
    cause = "cause",
    default = "default",
    done = "done",
    message = "message",
    stack = "stack",
    configurable = "configurable",
    constructor = "constructor",
    enumerable = "enumerable",
    exec = "exec",
    flags = "flags",
    get = "get",
    groups = "groups",
    index = "index",
    input = "input",
    last_index = "lastIndex",
    length = "length",
    name = "name",
    next = "next",
    prototype = "prototype",
    return_ = "return",
    set = "set",
    source = "source",
    then = "then",
    to_json = "toJSON",
    to_string = "toString",
    value = "value",
    value_of = "valueOf",
    writable = "writable",
}

impl Vm {
    /// Creates a private name, which is not visible to scripts.
    pub(crate) fn new_private_name(&mut self, description: &str) -> PropertyKey {
        let units: Vec<u16> = description.encode_utf16().collect();
        let description = Some(self.alloc(JsString::new(units)));
        PropertyKey::Symbol(self.alloc(Symbol {
            description,
            is_registered: false,
            is_private: true,
        }))
    }

    /// Returns the key for an integer, which may be too large for an array index.
    pub(crate) fn index_key(&mut self, index: u64) -> PropertyKey {
        match u32::try_from(index) {
            Ok(index) if index != u32::MAX => PropertyKey::Index(index),
            _ => self.key_from_str(&index.to_string()),
        }
    }

    /// Returns the unique key for these characters.
    pub(crate) fn key(&mut self, units: &[u16]) -> PropertyKey {
        if let Some(index) = parse_index(units) {
            return PropertyKey::Index(index);
        }
        if let Some(string) = self.atoms.get(units) {
            return PropertyKey::String(*string);
        }
        // Copied first, as `units` may belong to a cell that the allocation
        // frees.
        let units: Box<[u16]> = units.into();
        let string = self.alloc(JsString::new(units.clone()));
        let key = PropertyKey::String(string);
        string.key.set(Some(key));
        self.atoms.insert(units, string);
        key
    }

    pub(crate) fn key_from_str(&mut self, name: &str) -> PropertyKey {
        let units: Vec<u16> = name.encode_utf16().collect();
        self.key(&units)
    }

    pub(crate) fn key_from_string(&mut self, string: Gc<JsString>) -> PropertyKey {
        if let Some(key) = string.key.get() {
            return key;
        }
        let key = self.key(string.units());
        string.key.set(Some(key));
        key
    }

    pub(crate) fn key_to_value(&mut self, key: PropertyKey) -> Value {
        match key {
            PropertyKey::String(string) => Value::from_cell(string),
            PropertyKey::Symbol(symbol) => Value::from_cell(symbol),
            PropertyKey::Index(index) => {
                let text = number_to_string(f64::from(index));
                self.new_string(text.encode_utf16().collect::<Vec<_>>())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indices() {
        let parse = |text: &str| parse_index(&text.encode_utf16().collect::<Vec<_>>());
        assert_eq!(parse("0"), Some(0));
        assert_eq!(parse("4294967294"), Some(4294967294));
        for text in [
            "",
            "00",
            "01",
            "4294967295",
            "99999999999",
            "-1",
            "1.0",
            " 1",
            "1e3",
            "٣",
        ] {
            assert_eq!(parse(text), None, "{text:?}");
        }
    }
}
