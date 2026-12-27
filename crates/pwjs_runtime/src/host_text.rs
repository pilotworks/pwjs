//! Strings that are not valid Unicode, for the host.

use std::borrow::Cow;
use std::fmt;
use std::rc::Rc;

use crate::cells::JsString;
use crate::host::{Context, HostResult, HostValue};

/// The text of a JS string that a `String` cannot hold, because it has halves of surrogate
/// pairs without the other half. Create one with [`HostValue::from_utf16`].
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Utf16(Rc<[u16]>);

impl Utf16 {
    pub fn units(&self) -> &[u16] {
        &self.0
    }
}

/// Replaces lone surrogates with U+FFFD.
impl fmt::Display for Utf16 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&String::from_utf16_lossy(&self.0))
    }
}

impl fmt::Debug for Utf16 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", String::from_utf16_lossy(&self.0))
    }
}

impl HostValue {
    /// Returns a string with exactly these UTF-16 units: a [`HostValue::String`] if they are
    /// valid, and otherwise a [`HostValue::Utf16`]. So equal strings are equal values.
    pub fn from_utf16(units: &[u16]) -> Self {
        match String::from_utf16(units) {
            Ok(text) => Self::String(text),
            Err(_) => Self::Utf16(Utf16(units.into())),
        }
    }

    /// Returns the UTF-16 units of a string, and `None` for anything else.
    pub fn to_utf16(&self) -> Option<Vec<u16>> {
        match self {
            Self::String(text) => Some(text.encode_utf16().collect()),
            Self::Utf16(text) => Some(text.units().to_vec()),
            _ => None,
        }
    }

    /// Returns the text of a string, with U+FFFD for lone surrogates, and `None` for anything
    /// else.
    pub fn as_text(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::String(text) => Some(text.into()),
            Self::Utf16(text) => Some(text.to_string().into()),
            _ => None,
        }
    }
}

impl From<Utf16> for HostValue {
    fn from(text: Utf16) -> Self {
        Self::Utf16(text)
    }
}

impl Context<'_> {
    /// Converts a value to a string like the parameter of a function in the DOM does, without
    /// loss. The result is a [`HostValue::String`] or [`HostValue::Utf16`]. Throws a
    /// `TypeError` for symbols, and can run methods of an object.
    /// <https://webidl.spec.whatwg.org/#js-DOMString>
    pub fn to_js_string(&mut self, value: &HostValue) -> HostResult {
        self.run(|vm| {
            let value = vm.engine_value(value);
            vm.to_string(value)
        })
    }
}

/// Converts a string of the engine.
pub(crate) fn from_js_string(string: &JsString) -> HostValue {
    HostValue::from_utf16(string.units())
}
