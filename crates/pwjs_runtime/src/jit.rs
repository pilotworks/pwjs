//! What the runtime and the JIT know about each other.
//!
//! Machine code runs in the frame that the interpreter created, and keeps nothing anywhere
//! else between two instructions. Where it cannot go on, it returns the position of the
//! instruction, and the interpreter runs that one. Afterwards the interpreter enters the
//! machine code again if it can. So only the interpreter calls functions, throws, allocates
//! and runs the GC.
//!
//! The functions in [`Helpers`] do what is too long for machine code. They must not run JS,
//! throw, or allocate cells. Most return `empty` or 0 if the interpreter has to do it.

use std::any::Any;
use std::mem::offset_of;

use pwjs_gc::Gc;

use crate::cells::Environment;
use crate::convert::to_boolean;
use crate::ic::PropertyIc;
use crate::object::Object;
use crate::operators::strict_equals;
use crate::property::Attributes;
use crate::slots::Slots;
use crate::value::Value;
use crate::vm::Vm;

/// The code of a function, for the JIT.
pub struct Request<'a> {
    /// See `pwjs_bytecode`. The cache operands of instructions with a name are indices into
    /// `ics`.
    pub words: &'a [u32],
    pub constants: &'a [Value],
    /// The addresses of the inline caches.
    pub ics: &'a [usize],
    /// The index in the VM for each constant that names a global variable.
    pub globals: &'a [u32],
    /// The address of a `u32` for each word of the code. The code for `Loop` counts down the
    /// one for its position, and leaves the instruction to the interpreter at 0.
    pub loop_counters: usize,
    pub helpers: &'static Helpers,
}

pub struct CompiledCode {
    /// Keeps the memory.
    pub memory: Box<dyn Any>,
    /// The function to call, see [`Enter`].
    pub enter: usize,
    /// For each word of the bytecode, the address to start at, or 0.
    pub entries: Box<[usize]>,
}

/// Runs from an address in the machine code on. Returns the position in the bytecode where
/// the interpreter has to go on.
pub type Enter = unsafe extern "C" fn(registers: *mut u64, start: usize, vm: *mut Vm) -> u64;

/// Both functions return `None` if they cannot do it.
#[derive(Clone, Copy)]
pub struct Compiler {
    /// Compiles one function.
    pub compile: fn(&Request<'_>) -> Option<CompiledCode>,
    /// Compiles a loop, with guesses about the types.
    pub compile_loop: fn(&LoopRequest<'_>) -> Option<OptimizedLoop>,
}

/// What a register of a frame holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Int32,
    /// Any number.
    Double,
    Other,
}

impl Kind {
    /// Returns the kind that covers both.
    pub(crate) fn join(self, other: Self) -> Self {
        match (self, other) {
            (a, b) if a == b => a,
            (Self::Other, _) | (_, Self::Other) => Self::Other,
            _ => Self::Double,
        }
    }

    pub(crate) fn of(value: Value) -> Self {
        if value.is_int32() {
            Self::Int32
        } else if value.is_double() {
            Self::Double
        } else {
            Self::Other
        }
    }
}

pub struct LoopRequest<'a> {
    pub code: Request<'a>,
    /// The positions of the first instruction, and of the one that leads back to it.
    pub start: u32,
    pub end: u32,
    /// What the registers of the frame hold right now. The caller of the code checks that
    /// numbers are still of the same kind.
    pub kinds: &'a [Kind],
    /// The positions of instructions where earlier code for the loop had to give up, such as
    /// for an int32 that got too big.
    pub failed: &'a [u32],
    /// For testing: leave the loop at the instruction with this index, counted from the start
    /// of the loop and starting over after the last one, as if a guess was wrong there.
    pub give_up_at: Option<usize>,
}

/// The machine code for a loop. See [`Enter`], which ignores the second argument here.
pub struct OptimizedLoop {
    pub memory: Box<dyn Any>,
    pub enter: usize,
}

pub struct Helpers {
    /// The start of the values, in an object and in an environment. Both begin with it.
    pub object_slots: usize,
    /// The write barrier: machine code must only change a slot if this byte is not 0.
    pub object_dirty: usize,
    pub environment_dirty: usize,
    pub environment_slots: usize,
    pub object_structure: usize,
    /// Where the byte is that tells the kind of a cell, and its value for objects.
    pub cell_kind: usize,
    pub object_kind: u8,
    pub ic_fast_structure: usize,
    pub ic_fast_slot: usize,
    pub is_true: extern "C" fn(Value) -> u64,
    pub strict_equals: extern "C" fn(Value, Value) -> u64,
    pub get_element: extern "C" fn(Value, Value) -> Value,
    pub set_element: extern "C" fn(Value, Value, Value) -> u64,
    pub get_named: unsafe extern "C" fn(Value, *const PropertyIc, *const Vm) -> Value,
    pub set_named: unsafe extern "C" fn(Value, *const PropertyIc, Value) -> u64,
    pub get_outer: extern "C" fn(Value, u64, u64) -> Value,
    pub set_outer: extern "C" fn(Value, u64, u64, Value),
    pub set_global: unsafe extern "C" fn(*mut Vm, u64, Value) -> u64,
    pub get_global: unsafe extern "C" fn(*const Vm, u64) -> Value,
}

pub(crate) static HELPERS: Helpers = Helpers {
    object_slots: Gc::<Object>::VALUE_OFFSET + offset_of!(Object, slots),
    object_dirty: Gc::<Object>::VALUE_OFFSET + offset_of!(Object, slots) + Slots::DIRTY,
    environment_dirty: Gc::<Environment>::VALUE_OFFSET
        + offset_of!(Environment, slots)
        + Slots::DIRTY,
    environment_slots: Gc::<Environment>::VALUE_OFFSET + offset_of!(Environment, slots),
    object_structure: Gc::<Object>::VALUE_OFFSET + offset_of!(Object, structure),
    cell_kind: Gc::<Object>::KIND_OFFSET,
    object_kind: <Object as pwjs_gc::Cell>::KIND,
    ic_fast_structure: PropertyIc::FAST_STRUCTURE,
    ic_fast_slot: PropertyIc::FAST_SLOT,
    is_true,
    strict_equals: strict_equals_helper,
    get_element,
    set_element,
    get_named,
    set_named,
    get_outer,
    set_outer,
    set_global,
    get_global,
};

extern "C" fn is_true(value: Value) -> u64 {
    to_boolean(value).into()
}

extern "C" fn strict_equals_helper(a: Value, b: Value) -> u64 {
    strict_equals(a, b).into()
}

fn index_of(key: Value) -> Option<u32> {
    u32::try_from(key.as_i32()?).ok()
}

extern "C" fn get_element(base: Value, key: Value) -> Value {
    let element = || {
        let object = base.downcast::<Object>()?;
        let elements = object.elements.borrow();
        elements.dense(index_of(key)?)
    };
    element().unwrap_or(Value::EMPTY)
}

extern "C" fn set_element(base: Value, key: Value, value: Value) -> u64 {
    let (Some(object), Some(index)) = (base.downcast::<Object>(), index_of(key)) else {
        return 0;
    };
    object.elements_mut().replace_dense(index, value).into()
}

/// # Safety
///
/// Both pointers must be valid.
unsafe extern "C" fn get_named(base: Value, ic: *const PropertyIc, vm: *const Vm) -> Value {
    // SAFETY: as the caller promises. Machine code only runs while the interpreter waits,
    // so nothing changes the VM.
    let (ic, epoch) = unsafe { (&*ic, (*vm).prototype_epoch) };
    ic.load_quietly(base, epoch).unwrap_or(Value::EMPTY)
}

/// # Safety
///
/// `ic` must be valid.
unsafe extern "C" fn set_named(base: Value, ic: *const PropertyIc, value: Value) -> u64 {
    // SAFETY: as the caller promises.
    let ic = unsafe { &*ic };
    let object = base.downcast::<Object>();
    object
        .is_some_and(|object| ic.store_own(&object, value))
        .into()
}

fn environment(callee: Value, hops: u64) -> Option<Gc<Environment>> {
    let callee = callee.downcast::<Object>()?;
    let mut env = callee.as_function()?.env?;
    for _ in 0..hops {
        env = env.parent?;
    }
    Some(env)
}

extern "C" fn get_outer(callee: Value, hops: u64, slot: u64) -> Value {
    let env = environment(callee, hops).expect("the compiler counted the environments");
    env.get(slot as usize)
}

extern "C" fn set_outer(callee: Value, hops: u64, slot: u64, value: Value) {
    let env = environment(callee, hops).expect("the compiler counted the environments");
    env.set(slot as usize, value);
}

/// # Safety
///
/// `vm` must be valid.
unsafe extern "C" fn get_global(vm: *const Vm, index: u64) -> Value {
    // SAFETY: as in `get_named`.
    let global = unsafe { &(*vm).globals }.get(index as u32);
    match (global.lexical, global.property) {
        (Some(lexical), _) => lexical.value,
        (None, Some(slot)) if !slot.attributes.has(Attributes::ACCESSOR) => slot.value,
        _ => Value::EMPTY,
    }
}

/// # Safety
///
/// `vm` must be valid.
unsafe extern "C" fn set_global(vm: *mut Vm, index: u64, value: Value) -> u64 {
    // SAFETY: as in `get_named`. Nothing else has a reference to the variables.
    let global = unsafe { &mut (*vm).globals }.get_mut(index as u32);
    let place = match (&mut global.lexical, &mut global.property) {
        (Some(lexical), _) if !lexical.is_const && !lexical.value.is_empty() => &mut lexical.value,
        (None, Some(slot))
            if slot.attributes.has(Attributes::WRITABLE)
                && !slot.attributes.has(Attributes::ACCESSOR) =>
        {
            &mut slot.value
        }
        _ => return 0,
    };
    *place = value;
    1
}
