//! `Atomics`: <https://tc39.es/ecma262/#sec-atomics-object>
//!
//! There is only one thread, so every operation is atomic as it is. Nothing could wake this
//! thread up again, so `wait` throws, as it does on the main thread of a browser. `waitAsync`
//! works, as code that runs later can call `notify`.

use std::time::{Duration, Instant};

use pwjs_gc::{Gc, Trace, Tracer};

use crate::buffers::{ElementKind, Raw};
use crate::builtins::{Builtin, Result, arg};
use crate::error::ErrorKind;
use crate::object::Object;
use crate::property::Attributes;
use crate::typed_arrays::typed_array;
use crate::value::Value;
use crate::vm::Vm;

const METHODS: [(&str, u32, Builtin); 14] = [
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
    ("waitAsync", 4, wait_async),
    ("xor", 3, |vm, _, args| {
        modify(vm, args, |old, new| old ^ new)
    }),
];

impl Vm {
    pub(crate) fn install_atomics(&mut self) {
        let atomics = self.new_object(Some(self.realm.object_prototype));
        self.define_methods(atomics, &METHODS);
        self.define_tag(atomics, "Atomics");
        let key = self.key_from_str("Atomics");
        let atomics = Value::from_cell(atomics);
        self.define(self.realm.global_object, key, atomics, Attributes::HIDDEN);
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

/// Returns how many waiters this wakes up.
/// <https://tc39.es/ecma262/#sec-atomics.notify>
fn notify(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let (object, index) = check(vm, args, true)?;
    let mut count = f64::INFINITY;
    if !arg(args, 2).is_undefined() {
        count = vm.to_integer(arg(args, 2))?;
    }
    let array = typed_array(&object).expect("just checked");
    let place = (array.view.buffer, byte_offset(&object, index));
    let mut woken = 0;
    while f64::from(woken) < count {
        let mut waiters = vm.waiters.iter();
        let Some(next) = waiters.position(|waiter| waiter.place == place) else {
            break;
        };
        let waiter = vm.waiters.remove(next);
        vm.wake(waiter, "ok");
        woken += 1;
    }
    Ok(Value::from_i32(woken))
}

/// Returns where an element is in the buffer.
fn byte_offset(object: &Object, index: usize) -> usize {
    let array = typed_array(object).expect("the caller checked");
    array.view.offset + index * array.kind.size()
}

/// A call of `waitAsync` whose promise is still pending.
pub(crate) struct Waiter {
    /// The buffer, and the offset in it.
    place: (Gc<Object>, usize),
    promise: Gc<Object>,
    deadline: Option<Instant>,
}

// SAFETY: reports both cells.
unsafe impl Trace for Waiter {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.place.0.trace(tracer);
        self.promise.trace(tracer);
    }
}

/// How long to sleep at most before looking whether the host wants scripts to stop.
const MAX_SLEEP: Duration = Duration::from_millis(10);

impl Vm {
    fn wake(&mut self, waiter: Waiter, result: &str) {
        let result = self.new_string_from(result);
        self.resolve_promise(waiter.promise, result);
    }

    /// Wakes up whatever has waited for long enough.
    pub(crate) fn wake_late_waiters(&mut self) {
        if self.waiters.is_empty() {
            return;
        }
        let now = Instant::now();
        loop {
            // The one that has to wake up first, as more than one can be late.
            let deadlines = self.waiters.iter().enumerate();
            let deadlines = deadlines.filter_map(|(index, waiter)| Some((waiter.deadline?, index)));
            let Some((_, next)) = deadlines.min().filter(|(deadline, _)| *deadline <= now) else {
                break;
            };
            let waiter = self.waiters.remove(next);
            self.wake(waiter, "timed-out");
        }
    }

    /// Sleeps until something has waited for long enough. Returns `false` if nothing has a
    /// timeout. What waits without one can only be woken up by scripts.
    pub(crate) fn sleep_for_waiters(&mut self) -> Result<bool> {
        let deadlines = self.waiters.iter().filter_map(|waiter| waiter.deadline);
        let Some(deadline) = deadlines.min() else {
            return Ok(false);
        };
        loop {
            self.check_interrupt()?;
            let rest = deadline.saturating_duration_since(Instant::now());
            if rest.is_zero() {
                break;
            }
            std::thread::sleep(rest.min(MAX_SLEEP));
        }
        self.wake_late_waiters();
        Ok(true)
    }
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

/// Checks the arguments of `wait` and `waitAsync`. Returns the element, whether it has the
/// expected value, and how many milliseconds to wait.
/// <https://tc39.es/ecma262/#sec-dowait>
fn waiting(vm: &mut Vm, args: &[Value]) -> Result<(Gc<Object>, usize, bool, f64)> {
    let array = arg(args, 0).downcast::<Object>();
    let array = array.as_deref().and_then(typed_array);
    let is_shared = array.is_none_or(|array| array.view.buffer().is_shared);
    if !is_shared {
        // In this order, so that a wrong kind of array is reported as that.
        vm.check_typed_array(arg(args, 0))?;
        let message = "only shared memory can be waited for";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    let (object, index) = check(vm, args, true)?;
    let (expected, _) = operand(vm, object, arg(args, 2))?;
    let timeout = vm.to_number(arg(args, 3))?;
    let timeout = if timeout.is_nan() {
        f64::INFINITY
    } else {
        timeout.max(0.0)
    };
    let kind = typed_array(&object).expect("just checked").kind;
    let is_equal = bits(kind, element(vm, object, index)?) == bits(kind, expected);
    Ok((object, index, is_equal, timeout))
}

fn wait(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    waiting(vm, args)?;
    let message = "this thread cannot wait";
    Err(vm.throw(ErrorKind::TypeError, message))
}

/// <https://tc39.es/proposal-atomics-wait-async/#sec-atomics.waitasync>
fn wait_async(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let (object, index, is_equal, timeout) = waiting(vm, args)?;
    let is_async = is_equal && timeout > 0.0;
    let value = if is_async {
        let promise = vm.new_promise();
        let array = typed_array(&object).expect("just checked");
        let place = (array.view.buffer, byte_offset(&object, index));
        // A time that does not fit is as good as forever.
        let timeout = Duration::try_from_secs_f64(timeout / 1000.0).ok();
        vm.waiters.push(Waiter {
            place,
            promise,
            deadline: timeout.and_then(|timeout| Instant::now().checked_add(timeout)),
        });
        Value::from_cell(promise)
    } else {
        vm.new_string_from(if is_equal { "timed-out" } else { "not-equal" })
    };
    let result = vm.new_object(Some(vm.realm.object_prototype));
    for (name, value) in [("async", Value::from_bool(is_async)), ("value", value)] {
        let key = vm.key_from_str(name);
        vm.define(result, key, value, Attributes::DEFAULT);
    }
    Ok(Value::from_cell(result))
}
