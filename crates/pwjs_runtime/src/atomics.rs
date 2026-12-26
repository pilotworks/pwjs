//! `Atomics`: <https://tc39.es/ecma262/#sec-atomics-object>
//!
//! Every operation accesses the memory in one step, which is all that is needed for buffers of
//! one runtime. See `shared.rs` for memory that several of them share.

use std::sync::Arc;
use std::time::{Duration, Instant};

use pwjs_gc::{Gc, Trace, Tracer};

use crate::buffers::{ElementKind, Raw};
use crate::builtins::{Builtin, Result, arg};
use crate::error::ErrorKind;
use crate::object::Object;
use crate::property::Attributes;
use crate::shared::{Mailbox, SharedMemory};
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
    check_index(vm, args, (object, length), for_waiting)
}

/// Like [`check`], for methods that change the element.
fn check_writable(vm: &mut Vm, args: &[Value]) -> Result<(Gc<Object>, usize)> {
    let array = vm.check_writable(arg(args, 0))?;
    check_index(vm, args, array, false)
}

fn check_index(
    vm: &mut Vm,
    args: &[Value],
    (object, length): (Gc<Object>, usize),
    for_waiting: bool,
) -> Result<(Gc<Object>, usize)> {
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

/// Checks again after converting other arguments, and changes the element in one step, unless
/// `change` returns `None`. Returns what was there before.
/// <https://tc39.es/ecma262/#sec-revalidateatomicaccess>
fn access(
    vm: &mut Vm,
    object: Gc<Object>,
    index: usize,
    change: impl FnOnce(u64) -> Option<u64>,
) -> Result<Raw> {
    vm.check_typed_array(Value::from_cell(object))?;
    let array = typed_array(&object).expect("the caller checked");
    let kind = array.kind;
    let old = array.position(index).and_then(|start| {
        array.view.buffer().with(|bytes| {
            let element = &mut bytes[start..start + kind.size()];
            let old = kind.read(element);
            if let Some(new) = change(bits(kind, old)) {
                element.copy_from_slice(&new.to_le_bytes()[..kind.size()]);
            }
            old
        })
    });
    old.ok_or_else(|| {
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

fn kind_of(object: &Object) -> ElementKind {
    typed_array(object).expect("the caller checked").kind
}

/// <https://tc39.es/ecma262/#sec-atomicreadmodifywrite>
fn modify(vm: &mut Vm, args: &[Value], change: fn(u64, u64) -> u64) -> Result {
    let (object, index) = check_writable(vm, args)?;
    let (operand, _) = operand(vm, object, arg(args, 2))?;
    let operand = bits(kind_of(&object), operand);
    let old = access(vm, object, index, |old| Some(change(old, operand)))?;
    Ok(vm.raw_to_value(old))
}

/// <https://tc39.es/ecma262/#sec-atomics.compareexchange>
fn compare_exchange(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let (object, index) = check_writable(vm, args)?;
    let (expected, _) = operand(vm, object, arg(args, 2))?;
    let (new, _) = operand(vm, object, arg(args, 3))?;
    let kind = kind_of(&object);
    let (expected, new) = (bits(kind, expected), bits(kind, new));
    let old = access(vm, object, index, |old| (old == expected).then_some(new))?;
    Ok(vm.raw_to_value(old))
}

fn load(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let (object, index) = check(vm, args, false)?;
    let value = access(vm, object, index, |_| None)?;
    Ok(vm.raw_to_value(value))
}

/// <https://tc39.es/ecma262/#sec-atomics.store>
fn store(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let (object, index) = check_writable(vm, args)?;
    let (new, result) = operand(vm, object, arg(args, 2))?;
    let new = bits(kind_of(&object), new);
    access(vm, object, index, |_| Some(new))?;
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
    // Nothing can wait for other memory.
    let woken = array.view.buffer().shared().map_or(0, |memory| {
        memory.notify(byte_offset(&object, index), count)
    });
    Ok(Value::from_f64(woken as f64))
}

/// Returns where an element is in the buffer.
fn byte_offset(object: &Object, index: usize) -> usize {
    let array = typed_array(object).expect("the caller checked");
    array.view.offset + index * array.kind.size()
}

/// A call of `waitAsync` whose promise is still pending.
pub(crate) struct Waiter {
    id: u64,
    memory: Arc<SharedMemory>,
    promise: Gc<Object>,
    deadline: Option<Instant>,
    /// That of the VM.
    mailbox: Arc<Mailbox>,
}

impl Drop for Waiter {
    fn drop(&mut self) {
        // If the VM is gone, or the host stopped the script.
        self.memory.stop_waiting(&self.mailbox, self.id);
    }
}

// SAFETY: reports the only cell.
unsafe impl Trace for Waiter {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.promise.trace(tracer);
    }
}

impl Vm {
    fn wake(&mut self, waiter: Waiter, result: &str) {
        let result = self.new_string_from(result);
        self.resolve_promise(waiter.promise, result);
    }

    /// Goes on with whatever `notify` woke up, in any thread, or has waited for long enough.
    pub(crate) fn wake_waiters(&mut self) {
        if self.waiters.is_empty() {
            return;
        }
        for id in self.mailbox.take() {
            if let Some(index) = self.waiters.iter().position(|waiter| waiter.id == id) {
                let waiter = self.waiters.remove(index);
                self.wake(waiter, "ok");
            }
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
            if waiter.memory.stop_waiting(&self.mailbox, waiter.id) {
                self.wake(waiter, "timed-out");
            } else {
                self.wake(waiter, "ok");
            }
        }
    }

    /// Sleeps for a while if something can still wake up. Returns `false` if that is not so,
    /// because nothing has a timeout and no other runtime shares the memory.
    pub(crate) fn sleep_for_waiters(&mut self) -> Result<bool> {
        // What the last script or job woke up comes first.
        let count = self.waiters.len();
        self.wake_waiters();
        if self.waiters.len() < count {
            return Ok(true);
        }
        let can_wake_up =
            |waiter: &Waiter| waiter.deadline.is_some() || waiter.memory.is_used_elsewhere();
        if !self.waiters.iter().any(can_wake_up) {
            return Ok(false);
        }
        self.check_interrupt()?;
        let deadlines = self.waiters.iter().filter_map(|waiter| waiter.deadline);
        self.mailbox.sleep(deadlines.min());
        self.wake_waiters();
        Ok(true)
    }

    /// Whether `Atomics.wait` may block the thread, which is so by default. If not, it throws.
    pub fn set_can_block(&mut self, can_block: bool) {
        self.can_block = can_block;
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

/// What `wait` and `waitAsync` have in common.
struct Wait {
    memory: Arc<SharedMemory>,
    /// The position in the memory.
    place: usize,
    kind: ElementKind,
    expected: u64,
    timeout: f64,
}

/// Checks the arguments.
/// <https://tc39.es/ecma262/#sec-dowait>
fn waiting(vm: &mut Vm, args: &[Value]) -> Result<Wait> {
    let array = arg(args, 0).downcast::<Object>();
    let array = array.as_deref().and_then(typed_array);
    let is_shared = array.is_none_or(|array| array.view.buffer().is_shared());
    if !is_shared {
        // In this order, so that a wrong kind of array is reported as that.
        vm.check_typed_array(arg(args, 0))?;
        let message = "only shared memory can be waited for";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    let (object, index) = check(vm, args, true)?;
    let (expected, _) = operand(vm, object, arg(args, 2))?;
    let timeout = vm.to_number(arg(args, 3))?;
    let array = typed_array(&object).expect("just checked");
    let memory = array.view.buffer().shared().expect("just checked");
    Ok(Wait {
        memory: memory.clone(),
        place: byte_offset(&object, index),
        kind: array.kind,
        expected: bits(array.kind, expected),
        timeout: if timeout.is_nan() {
            f64::INFINITY
        } else {
            timeout.max(0.0)
        },
    })
}

impl Wait {
    fn is_expected(&self, bytes: &[u8]) -> bool {
        bits(self.kind, self.kind.read(&bytes[self.place..])) == self.expected
    }

    /// Returns `None` for a time so long that it is as good as forever.
    fn deadline(&self) -> Option<Instant> {
        let timeout = Duration::try_from_secs_f64(self.timeout / 1000.0).ok()?;
        Instant::now().checked_add(timeout)
    }

    /// Returns a number for the waiter, or `None` if the memory has another value.
    fn start(&self, vm: &mut Vm) -> Option<u64> {
        vm.last_waiter += 1;
        let id = vm.last_waiter;
        let is_expected = |bytes: &mut [u8]| self.is_expected(bytes);
        let starts = self
            .memory
            .start_waiting(self.place, &vm.mailbox, id, is_expected);
        starts.then_some(id)
    }
}

fn wait(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let wait = waiting(vm, args)?;
    if !vm.can_block {
        let message = "this thread cannot wait";
        return Err(vm.throw(ErrorKind::TypeError, message));
    }
    let deadline = wait.deadline();
    let Some(id) = wait.start(vm) else {
        return Ok(vm.new_string_from("not-equal"));
    };
    let mailbox = vm.mailbox.clone();
    let is_woken = wait
        .memory
        .block(&mailbox, id, deadline, || vm.check_interrupt())?;
    Ok(vm.new_string_from(if is_woken { "ok" } else { "timed-out" }))
}

/// <https://tc39.es/ecma262/#sec-atomics.waitasync>
fn wait_async(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let wait = waiting(vm, args)?;
    let mut is_async = false;
    let value = if wait.timeout == 0.0 {
        let is_expected = wait.memory.with(|bytes| wait.is_expected(bytes));
        vm.new_string_from(if is_expected {
            "timed-out"
        } else {
            "not-equal"
        })
    } else if let Some(id) = wait.start(vm) {
        is_async = true;
        let promise = vm.new_promise();
        vm.waiters.push(Waiter {
            id,
            deadline: wait.deadline(),
            memory: wait.memory,
            promise,
            mailbox: vm.mailbox.clone(),
        });
        Value::from_cell(promise)
    } else {
        vm.new_string_from("not-equal")
    };
    let result = vm.new_object(Some(vm.realm.object_prototype));
    for (name, value) in [("async", Value::from_bool(is_async)), ("value", value)] {
        let key = vm.key_from_str(name);
        vm.define(result, key, value, Attributes::DEFAULT);
    }
    Ok(Value::from_cell(result))
}
