//! Helpers for builtins that take an object with options, which `Temporal` and `Intl` share.

use pwjs_gc::Gc;

use crate::builtins::Result;
use crate::error::ErrorKind;
use crate::object::Object;
use crate::value::Value;
use crate::vm::Vm;

pub(crate) fn range_error<T>(vm: &mut Vm, message: impl Into<String>) -> Result<T> {
    Err(vm.throw(ErrorKind::RangeError, message))
}

pub(crate) fn type_error<T>(vm: &mut Vm, message: impl Into<String>) -> Result<T> {
    Err(vm.throw(ErrorKind::TypeError, message))
}

/// <https://tc39.es/proposal-temporal/#sec-tointegerwithtruncation>
pub(crate) fn to_integer_with_truncation(vm: &mut Vm, value: Value) -> Result<f64> {
    let number = vm.to_number(value)?;
    if !number.is_finite() {
        return range_error(vm, "the number must be finite");
    }
    Ok(number.trunc() + 0.0)
}

/// <https://tc39.es/proposal-temporal/#sec-tointegerifintegral>
pub(crate) fn to_integer_if_integral(vm: &mut Vm, value: Value) -> Result<f64> {
    let number = vm.to_number(value)?;
    if !number.is_finite() || number.trunc() != number {
        return range_error(vm, "the number must be an integer");
    }
    Ok(number + 0.0)
}

pub(crate) type Options = Option<Gc<Object>>;

/// <https://tc39.es/ecma262/#sec-getoptionsobject>
pub(crate) fn options_object(vm: &mut Vm, value: Value) -> Result<Options> {
    if value.is_undefined() {
        return Ok(None);
    }
    match value.downcast::<Object>() {
        Some(object) => Ok(Some(object)),
        None => type_error(vm, "the options must be an object"),
    }
}

pub(crate) fn get_option(vm: &mut Vm, options: Options, name: &str) -> Result {
    let Some(options) = options else {
        return Ok(Value::UNDEFINED);
    };
    let key = vm.key_from_str(name);
    vm.get(options, key)
}

/// Reads an option with a fixed set of values.
/// <https://tc39.es/ecma262/#sec-getoption>
pub(crate) fn parse_option<T>(
    vm: &mut Vm,
    options: Options,
    name: &str,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<Option<T>> {
    let value = get_option(vm, options, name)?;
    if value.is_undefined() {
        return Ok(None);
    }
    let text = vm.to_js_string(value)?.to_string_lossy();
    match parse(&text) {
        Some(value) => Ok(Some(value)),
        None => range_error(vm, format!("`{text}` is not valid for `{name}`")),
    }
}
