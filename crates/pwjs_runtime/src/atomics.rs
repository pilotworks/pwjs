//! `Atomics`: <https://tc39.es/ecma262/#sec-atomics-object>
//!
//! There is only one thread, so every operation is atomic as it is. Nothing could wake this
//! thread up again, so `wait` throws, as it does on the main thread of a browser.

use pwjs_gc::Gc;

use crate::buffers::{ElementKind, Raw};
use crate::builtins::{Builtin, Result, arg};
use crate::error::ErrorKind;
use crate::object::Object;
use crate::property::Attributes;
use crate::typed_arrays::typed_array;
use crate::value::Value;
use crate::vm::Vm;

const METHODS: [(&str, u32, Builtin); 13] = [
    ("add", 3, |vm, _, args| modify(vm, args, u64::wrapping_add)),
    ("and", 3, |vm, _, args| {
        modify(vm, args, |old, new| old & new)
    }),
    ("compareExchange", 4, compare_exchange),
    ("exchange", 3, |vm, _, args| modify(vm, args, |_, new| new)),
    ("isLockFree", 1, |vm, _, args| {
        let size = vm.to_integer(arg(args, 0))?;
        Ok(Value::from_bool([1.0, 2.0, 4.0, 8.0].contains(&size)))
    }),
    ("load", 2, load),
    ("notify", 3, notify),
    ("or", 3, |vm, _, args| {
        modify(vm, args, |old, new| old | new)
    }),
    ("pause", 0, pause),
    ("store", 3, store),
    ("sub", 3, |vm, _, args| modify(vm, args, u64::wrapping_sub)),
    ("wait", 4, wait),
    ("xor", 3, |vm, _, args| {
        modify(vm, args, |old, new| old ^ new)
    }),
];

impl Vm {
    pub(crate) fn install_atomics(&mut self) {
        let atomics = self.new_object(Some(self.object_prototype));
        self.define_methods(atomics, &METHODS);
        self.define_tag(atomics, "Atomics");
        let key = self.key_from_str("Atomics");
        let atomics = Value::from_cell(atomics);
        self.define(self.global_object, key, atomics, Attributes::HIDDEN);
    }
}

/// Checks the first two arguments, and returns the array with an index.
/// <https://tc39.es/ecma262/#sec-validateatomicaccessonintegertypedarray>
fn check(vm: &mut Vm, args: &[Value], for_waiting: bool) -> Result<(Gc<Object>, usize)> {
    let (object, length) = vm.check_typed_array(arg(args, 0))?;
    let kind = typed_array(&object).expect("just checked").kind;
    let fits = match kind {
        ElementKind::Int32 | ElementKind::BigInt64 => true,
        ElementKind::Uint8Clamped
        | ElementKind::Float16
        | ElementKind::Float32
        | ElementKind::Float64 => false,
        _ => !for_waiting,
    };
    if !fits {
        let message = "this method does not work with this kind of typed array";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    let index = vm.to_index(arg(args, 1))?;
    if index >= length as u64 {
        let message = "the index is outside the typed array";
        return Err(vm.throw(ErrorKind::RangeError, message));
    }
    Ok((object, index as usize))
}

/// Checks again after converting other arguments, and returns the element.
/// <https://tc39.es/ecma262/#sec-revalidateatomicaccess>
fn element(vm: &mut Vm, object: Gc<Object>, index: usize) -> Result<Raw> {
    vm.check_typed_array(Value::from_cell(object))?;
    let array = typed_array(&object).expect("the caller checked");
    array.get(index).ok_or_else(|| {
        let message = "the index is outside the typed array";
        vm.throw(ErrorKind::RangeError, message)
    })
}

/// Converts an operand, also to the value that `store` returns.
fn operand(vm: &mut Vm, object: Gc<Object>, value: Value) -> Result<(Raw, Value)> {
    let kind = typed_array(&object).expect("the caller checked").kind;
    if kind.is_bigint() {
        let bigint = Value::from_cell(vm.to_bigint(value)?);
        return Ok((vm.to_raw(kind, bigint)?, bigint));
    }
    let number = vm.to_integer(value)?;
    Ok((Raw::Number(number), Value::from_f64(number)))
}

fn bits(kind: ElementKind, raw: Raw) -> u64 {
    let bytes = kind.to_bytes(raw);
    let mut own = [0; 8];
    own[..kind.size()].copy_from_slice(&bytes[..kind.size()]);
    u64::from_le_bytes(own)
}

fn set_bits(object: &Object, index: usize, bits: u64) {
    let array = typed_array(object).expect("the caller checked");
    let raw = array.kind.read(&bits.to_le_bytes());
    array.set(index, raw);
}

/// <https://tc39.es/ecma262/#sec-atomicreadmodifywrite>
fn modify(vm: &mut Vm, args: &[Value], change: fn(u64, u64) -> u64) -> Result {
    let (object, index) = check(vm, args, false)?;
    let (new, _) = operand(vm, object, arg(args, 2))?;
    let old = element(vm, object, index)?;
    let kind = typed_array(&object).expect("just checked").kind;
    set_bits(&object, index, change(bits(kind, old), bits(kind, new)));
    Ok(vm.raw_to_value(old))
}

/// <https://tc39.es/ecma262/#sec-atomics.compareexchange>
fn compare_exchange(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let (object, index) = check(vm, args, false)?;
    let (expected, _) = operand(vm, object, arg(args, 2))?;
    let (new, _) = operand(vm, object, arg(args, 3))?;
    let old = element(vm, object, index)?;
    let kind = typed_array(&object).expect("just checked").kind;
    if bits(kind, old) == bits(kind, expected) {
        set_bits(&object, index, bits(kind, new));
    }
    Ok(vm.raw_to_value(old))
}

fn load(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let (object, index) = check(vm, args, false)?;
    let value = element(vm, object, index)?;
    Ok(vm.raw_to_value(value))
}

/// <https://tc39.es/ecma262/#sec-atomics.store>
fn store(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let (object, index) = check(vm, args, false)?;
    let (new, result) = operand(vm, object, arg(args, 2))?;
    element(vm, object, index)?;
    typed_array(&object).expect("just checked").set(index, new);
    Ok(result)
}

/// Returns how many agents this wakes up, which is always none.
/// <https://tc39.es/ecma262/#sec-atomics.notify>
fn notify(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    check(vm, args, true)?;
    if !arg(args, 2).is_undefined() {
        vm.to_integer(arg(args, 2))?;
    }
    Ok(Value::from_i32(0))
}

/// <https://tc39.es/ecma262/#sec-atomics.pause>
fn pause(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let is_valid = match arg(args, 0) {
        count if count.is_undefined() => true,
        count => count
            .as_f64()
            .is_some_and(|n| n.is_finite() && n.fract() == 0.0),
    };
    if !is_valid {
        let message = "the number of iterations must be an integer";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    Ok(Value::UNDEFINED)
}

/// <https://tc39.es/ecma262/#sec-dowait>
fn wait(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let array = arg(args, 0).downcast::<Object>();
    let array = array.as_deref().and_then(typed_array);
    let is_shared = array.is_none_or(|array| array.view.buffer().is_shared);
    if !is_shared {
        // In this order, so that a wrong kind of array is reported as that.
        vm.check_typed_array(arg(args, 0))?;
        let message = "only shared memory can be waited for";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    let (object, _) = check(vm, args, true)?;
    operand(vm, object, arg(args, 2))?;
    vm.to_number(arg(args, 3))?;
    let message = "this thread cannot wait";
    Err(vm.throw(ErrorKind::TypeError, message))
}
