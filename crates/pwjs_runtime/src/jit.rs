//! What the runtime and the JIT know about each other.
//!
//! Machine code runs in the frame that the interpreter created, and keeps nothing anywhere
//! else between two instructions. Where it cannot go on, it returns the position of the
//! instruction, and the interpreter runs that one. Afterwards the interpreter enters the
//! machine code again if it can.
//!
//! A call puts a frame on the stack like the interpreter does, and then jumps to the code of
//! the other function. So calls do not use the native stack, and machine code never returns
//! to code that called it, only to the interpreter.
//!
//! The functions in [`Helpers`] do what is too long for machine code. Most of them do not run
//! JS, throw or allocate, and return `empty` or 0 if the interpreter has to do it.

use std::any::Any;
use std::mem::offset_of;
use std::panic::{AssertUnwindSafe, catch_unwind};

use pwjs_bytecode::Handler;
use pwjs_gc::{AnyGc, Gc, Heap};

use crate::buffers::Raw;
use crate::cells::{Environment, JsString};
use crate::code::{Code, JitState};
use crate::convert::to_boolean;
use crate::elements::ElementsCell;
use crate::error::Throw;
use crate::ic::{CallIc, PropertyIc};
use crate::object::{ArrayLength, Function, Object, ObjectKind, use_inline_slots};
use crate::operators::{MAX_STRING_LENGTH, is_nullish, strict_equals};
use crate::property::{Attributes, PropertyKey};
use crate::realm::Realm;
use crate::slots::Slots;
use crate::stack::{Call, Frame, ReturnTo, Stack};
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
    pub strict: bool,
    /// The address of the first cache for a call. See `Helpers::call_ic_size`.
    pub call_ics: usize,
    /// The address of the property key for the first constant. See `Helpers::key_size`.
    pub keys: usize,
    pub handlers: &'a [Handler],
    /// How many parameters `arguments` can still get from their registers.
    pub used_params: u32,
    /// The address of the pointer to the code of the first nested function.
    pub closures: usize,
    /// The address of a `u32` that the code counts down at each call. At 0, it lets
    /// `Helpers::optimize` look for better code. 0 if there will be none.
    pub call_counter: usize,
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
/// the interpreter has to go on, in the function that is the top of the stack then. That can
/// be another one, as machine code calls functions and returns from them by itself.
pub type Enter = unsafe extern "C" fn(registers: *mut u64, start: usize, vm: *mut Vm) -> u64;

/// Returned instead of a position if there is an exception to handle. The frame knows where.
pub const THROWN: u32 = u32::MAX;

/// Both functions return `None` if they cannot do it.
#[derive(Clone, Copy)]
pub struct Compiler {
    /// Compiles one function.
    pub compile: fn(&Request<'_>) -> Option<CompiledCode>,
    /// Compiles a loop, with guesses about the types.
    pub compile_loop: fn(&LoopRequest<'_>) -> Option<OptimizedLoop>,
    /// The same for everything that can come after a position of a function.
    pub compile_unit: fn(&LoopRequest<'_>) -> Option<OptimizedUnit>,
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

/// A function that is part of the code for a loop.
pub struct LoopFunction<'a> {
    pub request: Request<'a>,
    /// The code cell, as a value.
    pub code: u64,
    pub params: u32,
    pub registers: u32,
    /// What the calls lead to, sorted by their positions. Others go to different functions.
    pub calls: &'a [(u32, LoopCallee)],
    /// What to assume about the properties with a name, sorted by the positions of
    /// instructions.
    pub properties: &'a [(u32, Property)],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopCallee {
    /// The call has never run.
    Unknown,
    Native,
    /// Always this function of the engine, given as a value.
    Intrinsic {
        function: u64,
        intrinsic: Intrinsic,
    },
    /// The function with this index, which can become a part of the code.
    Function(usize),
    /// The same for `new` and `super()`.
    Class {
        index: usize,
        class: Class,
    },
    /// One of these functions.
    Several([Option<usize>; 3]),
    /// Always this function, which does not become a part of the code.
    Other(OtherFunction),
}

/// What it takes to call a function without help.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OtherFunction {
    /// The code cell, as a value.
    pub code: u64,
    pub params: u32,
    pub registers: u32,
}

/// What `new` needs to know to create `this`. Structures are addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Class {
    /// The structure of the function, which has its `prototype` in this slot.
    pub structure: u64,
    pub slot: u32,
    /// The `prototype`, as a value.
    pub prototype: u64,
    /// The structure of new objects.
    pub instances: u64,
    /// Whether the function that gets called creates `this`. Otherwise it calls `super()`.
    pub creates_this: bool,
}

/// The functions of the engine that machine code can do by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Intrinsic {
    Abs,
    Ceil,
    Floor,
    Max,
    Min,
    Sqrt,
    Trunc,
    ArrayPush,
    CharCodeAt,
    /// None of them, see `Vm::define_html_dda`.
    HtmlDda,
}

/// Where a property has always been so far. Structures are addresses, and `holder` is a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Property {
    /// There is no single answer.
    Unknown,
    /// The `length` of an array.
    ArrayLength,
    Own {
        structure: u64,
        slot: u32,
    },
    Prototype {
        structure: u64,
        epoch: u32,
        holder: u64,
        /// The structure of the holder, which is the same as long as the epoch is.
        holder_structure: u64,
        slot: u32,
    },
    /// It gets added, in a slot that is part of the cell. `epoch` is for assignments, which
    /// depend on prototypes.
    Added {
        before: u64,
        after: u64,
        slot: u32,
        epoch: Option<u32>,
    },
}

/// Where a guess was wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failure {
    /// The position of the instruction that relied on it, or [`Failure::ENTRY`].
    pub position: u32,
    /// Whether the check was done ahead of time, before the loop.
    pub was_early: bool,
}

impl Failure {
    /// The registers held something else when the code started.
    pub const ENTRY: u32 = u32::MAX;
}

/// What is different for a unit, which is all code that can come after a position.
#[derive(Clone, Copy)]
pub struct Unit<'a> {
    /// The positions of the instructions that can come after the start, in order.
    pub positions: &'a [u32],
    /// Goes to the VM when a guess was wrong, see `Helpers::vm_failed_unit`.
    pub number: u64,
}

pub struct LoopRequest<'a> {
    /// First the function with the loop, and then others that it calls.
    pub functions: &'a [LoopFunction<'a>],
    /// The positions of the first instruction, and of the one that leads back to it.
    pub start: u32,
    pub end: u32,
    /// What the registers of the frame hold right now. The caller of the code checks that
    /// numbers are still of the same kind.
    pub kinds: &'a [Kind],
    /// Where earlier code for the loop had to give up, such as for an int32 that got too big,
    /// with the index of the function.
    pub failed: &'a [(usize, Failure)],
    /// The address of the structure of new objects from literals.
    pub object_structure: u64,
    /// The `next` method of array iterators, as a value.
    pub array_iterator_next: u64,
    /// For testing: leave the loop at the instruction with this index, counted from the start
    /// of the loop and starting over after the last one, as if a guess was wrong there.
    pub give_up_at: Option<usize>,
    /// `None` for a loop. Units start with the instruction at `start`, and ignore `end`.
    pub unit: Option<Unit<'a>>,
}

/// The machine code for a unit. Unlike that for a loop, it works like the one for a whole
/// function: it can call other functions and return from its own.
///
/// Before each call, it writes the registers to the frame. When the call returns, the code
/// starts again from there, after checking what the registers hold. So it does not matter
/// which tier the function was in before the call.
pub struct OptimizedUnit {
    pub memory: Box<dyn Any>,
    /// The addresses to start at, by position. The first one is for the start.
    pub entries: Box<[(u32, usize)]>,
    /// The guesses that can be wrong, with the index of the function. If one is, the upper
    /// half of the result of [`Enter`] is its index and 1.
    pub failures: Box<[(usize, Failure)]>,
}

/// The machine code for a loop. See [`Enter`], which ignores the second argument here. The
/// result is an index into `exits`.
pub struct OptimizedLoop {
    pub memory: Box<dyn Any>,
    pub enter: usize,
    /// How many words it needs from the registers of the frame on.
    pub words: usize,
    pub exits: Box<[LoopExit]>,
}

/// A way out of the code for a loop.
#[derive(Debug, Clone, Copy)]
pub struct LoopExit {
    /// Where to go on, in the function that is the top of the stack then, or [`THROWN`].
    pub position: u32,
    /// The guess that was wrong, if that was the reason, with the index of the function.
    pub failure: Option<(usize, Failure)>,
}

/// What a call leads to.
#[repr(C)]
pub struct CallResult {
    /// The code to jump to, or one of the constants below.
    pub address: usize,
    /// The registers of the new frame, or the result.
    pub value: u64,
}

impl CallResult {
    /// The interpreter has to do it.
    pub const EXIT: usize = 0;
    /// The function has returned already.
    pub const DONE: usize = 1;
    pub const THROWN: usize = 2;

    const fn new(address: usize) -> Self {
        Self { address, value: 0 }
    }
}

/// How the arguments of a call are laid out, in the upper half of the count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u64)]
pub enum CallKind {
    Function = 0,
    /// `this` comes first.
    Method = 1,
    /// For `new`.
    Construct = 2,
}

pub type CallHelper =
    unsafe extern "C" fn(*mut Vm, *mut u64, Value, u64, u64, u64, u64, *const CallIc) -> CallResult;

pub struct Helpers {
    /// Where the VM has the end of its stack and the current frame.
    pub vm_stack_top: usize,
    pub vm_top_frame: usize,
    pub vm_stack_end: usize,
    /// Where the VM has the address of a byte that is not 0 if the script has to stop. Loops
    /// and calls leave that to the interpreter.
    pub vm_interrupt: usize,
    /// Where the tag of an object is that tells its kind, and the one for functions.
    pub object_tag: usize,
    pub function_tag: u8,
    /// Where a function has its code cell.
    pub function_code: usize,
    /// Where a code cell has the address to call without help, or 0, and the `u32` counts.
    pub code_direct: usize,
    pub code_params: usize,
    pub code_registers: usize,
    pub call_ic_size: usize,
    /// Where the cache for a call has a byte that is 0 before the first one.
    pub call_ic_is_known: usize,
    /// Where a code cell has the address of its entries, or 0.
    pub code_entries: usize,
    /// Gets the callee, the first register with arguments, their count and [`CallKind`], the
    /// positions of this and the next instruction, the register for the result, and the cache.
    pub call: CallHelper,
    /// The same, but leaves everything except functions of the engine to the interpreter.
    pub call_native: CallHelper,
    /// Compiles a unit for the function in this frame, which was just called. Returns the
    /// address to go on at, or 0.
    pub optimize: unsafe extern "C" fn(*mut Vm, *mut u64) -> usize,
    /// Where the VM has the number of the unit that made the last wrong guess.
    pub vm_failed_unit: usize,
    /// Marks the slots of an object or environment as dirty, see `Slots::mark_dirty`.
    pub mark_dirty: extern "C" fn(Value),
    /// Creates an object with the structure at this address, and room for slots in the cell.
    pub new_object_with: unsafe extern "C" fn(*mut Vm, u64) -> Value,
    pub remainder: extern "C" fn(f64, f64) -> f64,
    /// These allocate, and so can run the GC.
    pub new_object: unsafe extern "C" fn(*mut Vm) -> Value,
    /// Gets the object, the value, the cache and the key.
    pub define_named:
        unsafe extern "C" fn(*mut Vm, Value, Value, *const PropertyIc, *const Option<PropertyKey>),
    pub key_size: usize,
    /// Creates `this` for a function that `new` calls. Can throw.
    pub new_instance: unsafe extern "C" fn(*mut Vm, Value, *const CallIc) -> CallResult,
    /// Adds two values if one is a string and the other one too, or a number.
    pub add_strings: unsafe extern "C" fn(*mut Vm, Value, Value) -> Value,
    /// For allocating objects, see `Heap::ALLOCATED`.
    pub vm_allocated: usize,
    pub vm_limit: usize,
    pub vm_free_object: usize,
    pub next_free: usize,
    /// In bytes, as a multiple of 32.
    pub object_size: usize,
    /// Where the VM has the address of a cell to copy.
    pub vm_object_image: usize,
    pub vm_object_prototype: usize,
    pub vm_prototype_epoch: usize,
    /// Where an object has its first slots.
    pub object_inline_slots: usize,
    pub object_slot_count: usize,
    pub object_slot_capacity: usize,
    pub object_slots_are_inline: usize,
    pub object_is_extensible: usize,
    pub object_is_incomplete: usize,
    /// Where a prototype has the structure for new objects, or 0.
    pub object_children: usize,
    /// For adding a property: the structures before and after, and the epoch of the VM.
    pub ic_before: usize,
    pub ic_after: usize,
    pub ic_epoch: usize,
    /// For `new`: the structure of the function, and the slot with its `prototype`.
    pub call_ic_class: usize,
    pub call_ic_prototype_slot: usize,
    pub new_environment: unsafe extern "C" fn(*mut Vm, Value, u64) -> Value,
    /// Gets the function, and how many environments to skip.
    pub outer_environment: extern "C" fn(Value, u64) -> Value,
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
    /// Compares like `==`. Returns `empty` if that could run JS.
    pub loosely_equals: unsafe extern "C" fn(*mut Vm, Value, Value) -> Value,
    /// Creates an object with the structure at this address, and with these values in its
    /// slots.
    pub new_object_from: unsafe extern "C" fn(*mut Vm, u64, *const Value, u64) -> Value,
    /// Returns the prototype of an object, or `null`.
    pub prototype_of: extern "C" fn(Value) -> Value,
    /// Returns the object that a function is a method of.
    pub home_object: extern "C" fn(Value) -> Value,
    /// Returns 0 if a class has fields or private methods.
    pub is_plain_class: extern "C" fn(Value) -> u64,
    /// Gets the prototype and the key. Returns `empty` for anything but a plain value.
    pub get_super: unsafe extern "C" fn(*mut Vm, Value, Value) -> Value,
    /// Gets the object and the name. Returns `empty` for anything but a plain value.
    pub get_private: unsafe extern "C" fn(*mut Vm, Value, Value) -> Value,
    /// Gets the object, the name and the value. Returns 0 if that takes more.
    pub set_private: unsafe extern "C" fn(*mut Vm, Value, Value, Value) -> u64,
    pub get_element: extern "C" fn(Value, Value) -> Value,
    /// Can also append to an array.
    pub set_element: unsafe extern "C" fn(*mut Vm, Value, Value, Value) -> u64,
    /// Where an object has the tag of its elements, which is 0 if they are dense, their
    /// address and their number.
    pub elements_tag: usize,
    pub elements_start: usize,
    pub elements_length: usize,
    /// The tag of arrays, see `object_tag`, and where they have their `length`.
    pub array_tag: u8,
    pub array_length: usize,
    /// Appends a value. Returns the new length, or `empty`.
    pub push_element: unsafe extern "C" fn(*mut Vm, Value, Value) -> Value,
    pub char_code_at: extern "C" fn(Value, Value) -> Value,
    /// These two are for array literals. `define_element` gets the index, and
    /// `append_element` adds a hole for `empty`, and returns 0 if there are too many.
    pub new_array: unsafe extern "C" fn(*mut Vm, u64) -> Value,
    pub define_element: unsafe extern "C" fn(*mut Vm, Value, Value, u64),
    pub append_element: unsafe extern "C" fn(*mut Vm, Value, Value) -> u64,
    /// Gets the environment, and where the pointer to the code is.
    pub new_closure: unsafe extern "C" fn(*mut Vm, Value, *const usize) -> Value,
    pub copy_environment: unsafe extern "C" fn(*mut Vm, Value) -> Value,
    /// Creates the iterator for an array, or returns `empty` if something is different from
    /// usual.
    pub get_array_iterator: unsafe extern "C" fn(*mut Vm, Value) -> Value,
    /// Gets an array iterator and its `next`. The value is `empty` at the end.
    pub step_array: unsafe extern "C" fn(*mut Vm, Value, Value) -> CallResult,
    /// Gets an iterator, and whether it is done. Returns 0 if closing it takes more than
    /// nothing.
    pub close_array_iterator: unsafe extern "C" fn(*mut Vm, Value, Value) -> u64,
    pub get_named: unsafe extern "C" fn(Value, *const PropertyIc, *const Vm) -> Value,
    pub set_named: unsafe extern "C" fn(Value, *const PropertyIc, Value, *mut Vm) -> u64,
    pub get_outer: extern "C" fn(Value, u64, u64) -> Value,
    pub set_outer: extern "C" fn(Value, u64, u64, Value),
    pub set_global: unsafe extern "C" fn(*mut Vm, u64, Value) -> u64,
    pub get_global: unsafe extern "C" fn(*const Vm, u64) -> Value,
}

const ELEMENTS: usize = Gc::<Object>::VALUE_OFFSET + offset_of!(Object, elements);

pub(crate) static HELPERS: Helpers = Helpers {
    vm_stack_top: offset_of!(Vm, stack_top),
    vm_top_frame: offset_of!(Vm, top_frame),
    vm_stack_end: offset_of!(Vm, stack) + offset_of!(Stack, limit),
    vm_interrupt: offset_of!(Vm, interrupt_address),
    object_tag: Gc::<Object>::VALUE_OFFSET + offset_of!(Object, kind),
    function_tag: ObjectKind::FUNCTION,
    function_code: Gc::<Object>::VALUE_OFFSET
        + offset_of!(Object, kind)
        + ObjectKind::CONTENTS
        + offset_of!(Function, code),
    code_direct: Gc::<Code>::VALUE_OFFSET + offset_of!(Code, jit) + offset_of!(JitState, direct),
    code_params: Gc::<Code>::VALUE_OFFSET + offset_of!(Code, params),
    code_registers: Gc::<Code>::VALUE_OFFSET + offset_of!(Code, registers),
    call_ic_size: size_of::<CallIc>(),
    call_ic_is_known: CallIc::IS_KNOWN,
    code_entries: Gc::<Code>::VALUE_OFFSET + offset_of!(Code, jit) + offset_of!(JitState, entries),
    call,
    call_native,
    optimize,
    vm_failed_unit: offset_of!(Vm, jit_failed_unit),
    mark_dirty,
    new_object_with,
    remainder,
    new_object,
    define_named,
    key_size: size_of::<Option<PropertyKey>>(),
    new_instance,
    add_strings,
    vm_allocated: offset_of!(Vm, heap) + Heap::ALLOCATED,
    vm_limit: offset_of!(Vm, heap) + Heap::LIMIT,
    vm_free_object: offset_of!(Vm, heap) + Heap::first_free::<Object>(),
    next_free: Heap::NEXT_FREE,
    object_size: {
        assert!(Heap::cell_size::<Object>().is_multiple_of(32));
        Heap::cell_size::<Object>()
    },
    vm_object_image: offset_of!(Vm, object_image),
    vm_object_prototype: offset_of!(Vm, realm) + offset_of!(Realm, object_prototype),
    vm_prototype_epoch: offset_of!(Vm, prototype_epoch),
    object_inline_slots: Gc::<Object>::VALUE_OFFSET
        + offset_of!(Object, kind)
        + ObjectKind::CONTENTS,
    object_slot_count: Gc::<Object>::VALUE_OFFSET + offset_of!(Object, slots) + Slots::LENGTH,
    object_slot_capacity: Gc::<Object>::VALUE_OFFSET + offset_of!(Object, slots) + Slots::CAPACITY,
    object_slots_are_inline: Gc::<Object>::VALUE_OFFSET
        + offset_of!(Object, slots)
        + Slots::IS_INLINE,
    object_is_extensible: Gc::<Object>::VALUE_OFFSET + offset_of!(Object, is_extensible),
    object_is_incomplete: Gc::<Object>::VALUE_OFFSET + offset_of!(Object, is_incomplete),
    object_children: Gc::<Object>::VALUE_OFFSET + offset_of!(Object, structure_for_children),
    ic_before: PropertyIc::FAST_BEFORE,
    ic_after: PropertyIc::FAST_AFTER,
    ic_epoch: PropertyIc::FAST_EPOCH,
    call_ic_class: CallIc::CLASS,
    call_ic_prototype_slot: CallIc::PROTOTYPE_SLOT,
    new_environment,
    outer_environment,
    object_slots: Gc::<Object>::VALUE_OFFSET + offset_of!(Object, slots) + Slots::VALUES,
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
    loosely_equals,
    new_object_from,
    prototype_of,
    home_object,
    is_plain_class,
    get_super,
    get_private,
    set_private,
    get_element,
    set_element,
    elements_tag: ELEMENTS + ElementsCell::TAG,
    elements_start: ELEMENTS + ElementsCell::START,
    elements_length: ELEMENTS + ElementsCell::LENGTH,
    array_tag: ObjectKind::ARRAY,
    array_length: Gc::<Object>::VALUE_OFFSET
        + offset_of!(Object, kind)
        + ObjectKind::CONTENTS
        + offset_of!(ArrayLength, value),
    push_element,
    char_code_at,
    new_array,
    define_element,
    append_element,
    new_closure,
    copy_environment,
    get_array_iterator,
    step_array,
    close_array_iterator,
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

/// # Safety
///
/// `vm` must be valid.
unsafe extern "C" fn loosely_equals(vm: *mut Vm, a: Value, b: Value) -> Value {
    let kinds = [a, b].map(|value| value.downcast::<Object>().is_some());
    // Comparing an object with anything but another one or a nullish value converts it.
    if kinds[0] != kinds[1] && !is_nullish(a) && !is_nullish(b) {
        return Value::EMPTY;
    }
    // SAFETY: as in `call`.
    let result = unsafe { &mut *vm }.loosely_equals(a, b);
    result.map_or(Value::EMPTY, Value::from_bool)
}

extern "C" fn strict_equals_helper(a: Value, b: Value) -> u64 {
    strict_equals(a, b).into()
}

fn index_of(key: Value) -> Option<u32> {
    u32::try_from(key.as_i32()?).ok()
}

/// # Safety
///
/// `vm` must be valid, `structure` the address of a structure that is alive, and `values` the
/// address of as many values as that has slots, which must fit into the cell.
unsafe extern "C" fn new_object_from(
    vm: *mut Vm,
    structure: u64,
    values: *const Value,
    count: u64,
) -> Value {
    // SAFETY: as the caller promises.
    let object = unsafe { new_object_with(vm, structure) };
    let slots = &object.downcast::<Object>().expect("just created").slots;
    // SAFETY: as the caller promises.
    let values = unsafe { std::slice::from_raw_parts(values, count as usize) };
    values.iter().for_each(|value| slots.push(*value));
    object
}

extern "C" fn prototype_of(object: Value) -> Value {
    let object = object.downcast::<Object>();
    let prototype = object.and_then(|object| object.prototype());
    prototype.map_or(Value::NULL, Value::from_cell)
}

extern "C" fn home_object(function: Value) -> Value {
    let function = function.downcast::<Object>();
    let home = function.and_then(|function| function.as_function()?.home.get());
    Value::from_cell(home.expect("the compiler sets it if the code uses it"))
}

extern "C" fn is_plain_class(class: Value) -> u64 {
    let class = class.downcast::<Object>();
    let data = class.as_ref().and_then(|class| class.as_function());
    data.is_some_and(|function| {
        let class = function.class.as_ref();
        class.is_none_or(|class| {
            class.private_methods.borrow().is_empty() && class.initializer.get().is_none()
        })
    })
    .into()
}

/// # Safety
///
/// `vm` must be valid.
unsafe extern "C" fn get_super(vm: *mut Vm, base: Value, key: Value) -> Value {
    // SAFETY: as in `call`.
    let vm = unsafe { &mut *vm };
    let mut find = || {
        let key = PropertyKey::String(key.downcast()?);
        let mut current = base.downcast::<Object>();
        while let Some(object) = current {
            if !matches!(
                object.kind,
                ObjectKind::Ordinary(_) | ObjectKind::Function(_)
            ) {
                return None;
            }
            if let Some(slot) = vm.own_property(object, key) {
                let is_plain = !slot.attributes.has(Attributes::ACCESSOR);
                return is_plain.then_some(slot.value);
            }
            current = object.prototype();
        }
        None
    };
    find().unwrap_or(Value::EMPTY)
}

/// # Safety
///
/// `vm` must be valid.
unsafe extern "C" fn get_private(vm: *mut Vm, base: Value, name: Value) -> Value {
    // SAFETY: as in `call`.
    let vm = unsafe { &mut *vm };
    let slot = vm.private_slot(base, name);
    let slot = slot.filter(|(_, slot)| !slot.attributes.has(Attributes::ACCESSOR));
    slot.map_or(Value::EMPTY, |(_, slot)| slot.value)
}

/// # Safety
///
/// `vm` must be valid.
unsafe extern "C" fn set_private(vm: *mut Vm, base: Value, name: Value, value: Value) -> u64 {
    // SAFETY: as in `call`.
    let vm = unsafe { &mut *vm };
    match (vm.private_slot(base, name), name.downcast()) {
        (Some((object, slot)), Some(name))
            if slot.attributes.has(Attributes::WRITABLE)
                && !slot.attributes.has(Attributes::ACCESSOR) =>
        {
            vm.define(object, PropertyKey::Symbol(name), value, slot.attributes);
            1
        }
        _ => 0,
    }
}

extern "C" fn get_element(base: Value, key: Value) -> Value {
    let element = || {
        let object = base.downcast::<Object>()?;
        let index = index_of(key)?;
        if let ObjectKind::TypedArray(array) = &object.kind {
            // The others need a new cell.
            return match array.get(index as usize)? {
                Raw::Number(number) => Some(Value::from_f64(number)),
                _ => None,
            };
        }
        object.elements.borrow().dense(index)
    };
    element().unwrap_or(Value::EMPTY)
}

/// # Safety
///
/// `vm` must be valid.
unsafe extern "C" fn set_element(vm: *mut Vm, base: Value, key: Value, value: Value) -> u64 {
    let (Some(object), Some(index)) = (base.downcast::<Object>(), index_of(key)) else {
        return 0;
    };
    if let ObjectKind::TypedArray(array) = &object.kind
        && !array.is_immutable()
    {
        let Some(number) = value.as_f64().filter(|_| !array.kind.is_bigint()) else {
            return 0;
        };
        array.set(index as usize, Raw::Number(number));
        return 1;
    }
    if object.elements_mut().replace_dense(index, value) {
        return 1;
    }
    // SAFETY: as in `call`.
    let vm = unsafe { &mut *vm };
    vm.append_quietly(object, Some(index), value)
        .is_some()
        .into()
}

/// # Safety
///
/// `vm` must be valid.
unsafe extern "C" fn push_element(vm: *mut Vm, array: Value, value: Value) -> Value {
    // SAFETY: as in `call`.
    let vm = unsafe { &mut *vm };
    let array = array.downcast();
    let length = array.and_then(|array| vm.append_quietly(array, None, value));
    length.map_or(Value::EMPTY, |length| Value::from_i32(length as i32))
}

extern "C" fn char_code_at(string: Value, index: Value) -> Value {
    let (Some(string), Some(index)) = (string.downcast::<JsString>(), index.as_i32()) else {
        return Value::EMPTY;
    };
    let index = usize::try_from(index).unwrap_or(usize::MAX);
    match string.units().get(index) {
        Some(unit) => Value::from_i32((*unit).into()),
        None => Value::from_f64(f64::NAN),
    }
}

/// # Safety
///
/// `vm` must be valid.
unsafe extern "C" fn new_array(vm: *mut Vm, length: u64) -> Value {
    // SAFETY: as in `call`.
    Value::from_cell(unsafe { &mut *vm }.new_array(length as u32))
}

/// # Safety
///
/// `vm` must be valid, and `array` from [`new_array`].
unsafe extern "C" fn define_element(vm: *mut Vm, array: Value, value: Value, index: u64) {
    // SAFETY: as in `call`.
    let vm = unsafe { &mut *vm };
    let array = array.downcast().expect("the register holds an array");
    let key = PropertyKey::Index(index as u32);
    vm.define(array, key, value, Attributes::DEFAULT);
}

/// # Safety
///
/// `vm` must be valid, and `array` from [`new_array`].
unsafe extern "C" fn append_element(vm: *mut Vm, array: Value, value: Value) -> u64 {
    // SAFETY: as in `call`.
    let vm = unsafe { &mut *vm };
    let array: Gc<Object> = array.downcast().expect("the register holds an array");
    if let ObjectKind::Array(length) = &array.kind
        && length.value.get() == u32::MAX
    {
        return 0;
    }
    let value = (!value.is_empty()).then_some(value);
    vm.append_element(array, value).is_ok().into()
}

/// # Safety
///
/// `vm` and `code` must be valid.
unsafe extern "C" fn new_closure(vm: *mut Vm, env: Value, code: *const usize) -> Value {
    // SAFETY: as in `call`. `Request::closures` is the address of such pointers.
    let (vm, code) = unsafe { (&mut *vm, *code.cast::<Gc<Code>>()) };
    Value::from_cell(vm.new_function(code, env.downcast()))
}

/// # Safety
///
/// `vm` must be valid, and `env` an environment.
unsafe extern "C" fn copy_environment(vm: *mut Vm, env: Value) -> Value {
    // SAFETY: as in `call`.
    let vm = unsafe { &mut *vm };
    let env = env
        .downcast::<Environment>()
        .expect("the register holds one");
    let copy = env.duplicate();
    Value::from_cell(vm.alloc(copy))
}

/// # Safety
///
/// `vm` must be valid.
unsafe extern "C" fn get_array_iterator(vm: *mut Vm, value: Value) -> Value {
    // SAFETY: as in `call`.
    let vm = unsafe { &mut *vm };
    let array = value.downcast::<Object>();
    let iterator = array.and_then(|array| vm.new_plain_array_iterator(array));
    iterator.map_or(Value::EMPTY, Value::from_cell)
}

/// # Safety
///
/// `vm` must be valid.
unsafe extern "C" fn step_array(vm: *mut Vm, iterator: Value, next: Value) -> CallResult {
    // SAFETY: as in `call`.
    let vm = unsafe { &mut *vm };
    match vm.step_array_quietly(iterator, next) {
        Some(value) => CallResult {
            address: CallResult::DONE,
            value: value.unwrap_or(Value::EMPTY).to_bits(),
        },
        None => CallResult::new(CallResult::EXIT),
    }
}

/// # Safety
///
/// `vm` must be valid.
unsafe extern "C" fn close_array_iterator(vm: *mut Vm, iterator: Value, done: Value) -> u64 {
    // SAFETY: as in `call`.
    let vm = unsafe { &mut *vm };
    (done == Value::TRUE || vm.closes_quietly(iterator)).into()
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
/// Both pointers must be valid.
unsafe extern "C" fn set_named(
    base: Value,
    ic: *const PropertyIc,
    value: Value,
    vm: *mut Vm,
) -> u64 {
    // SAFETY: as in `get_named`.
    let (ic, vm) = unsafe { (&*ic, &mut *vm) };
    let object = base.downcast::<Object>();
    object
        .is_some_and(|object| vm.store_quietly(object, value, ic))
        .into()
}

extern "C" fn mark_dirty(cell: Value) {
    if let Some(object) = cell.downcast::<Object>() {
        object.slots.mark_dirty();
    } else if let Some(env) = cell.downcast::<Environment>() {
        env.mark_dirty();
    }
}

/// # Safety
///
/// `vm` must be valid, and `structure` the address of a structure that is alive.
unsafe extern "C" fn new_object_with(vm: *mut Vm, structure: u64) -> Value {
    // SAFETY: as in `call`.
    let vm = unsafe { &mut *vm };
    // SAFETY: as the caller promises.
    let structure = unsafe { AnyGc::from_addr(structure as usize) };
    let structure = structure.downcast().expect("that is a structure");
    let object = vm.alloc(Object::new(structure, ObjectKind::ordinary()));
    // Machine code relies on that to add properties.
    use_inline_slots(object);
    Value::from_cell(object)
}

extern "C" fn remainder(a: f64, b: f64) -> f64 {
    a % b
}

/// Calls a function. See [`Helpers::call`].
///
/// # Safety
///
/// `registers` must be the current frame, and the rest must be from a call in its code.
unsafe extern "C" fn call(
    vm: *mut Vm,
    registers: *mut u64,
    callee: Value,
    first: u64,
    count: u64,
    positions: u64,
    dst: u64,
    ic: *const CallIc,
) -> CallResult {
    // SAFETY: as the caller promises. The interpreter does not use the VM in the meantime.
    let (vm, frame, ic) = unsafe { (&mut *vm, Frame::from_registers(registers), &*ic) };
    ic.record(callee);
    if vm.interrupt.is_set() {
        return CallResult::new(CallResult::EXIT);
    }
    let (first, kind, count) = (first as u32, count >> 32, count as u32);
    let (position, next) = (positions as u32, (positions >> 32) as u32);
    let Some(object) = callee.downcast::<Object>() else {
        return CallResult::new(CallResult::EXIT);
    };
    let is_method = kind == CallKind::Method as u64;
    let constructs = kind == CallKind::Construct as u64;
    // SAFETY: `CodeBlock::verify` checked the registers. Nothing changes them while the
    // slice is in use, as other frames come after this one.
    let args = unsafe { frame.slice(first + u32::from(is_method), count) };
    let this = if is_method {
        // SAFETY: as above.
        unsafe { frame.get(first) }
    } else {
        Value::UNDEFINED
    };
    match &object.kind {
        ObjectKind::Function(function) => {
            let entries = function.code.jit.entries.get();
            if entries.is_null() {
                return CallResult::new(CallResult::EXIT);
            }
            // SAFETY: there is an entry for each word of the code.
            let address = unsafe { *entries };
            if address == 0 || (constructs && !function.code.is_constructor()) {
                return CallResult::new(CallResult::EXIT);
            }
            // The interpreter makes room, or throws the error.
            // SAFETY: the frame is on the stack.
            let end = unsafe { frame.end() };
            if !vm.stack.has_room_for(end, &function.code, args.len()) {
                return CallResult::new(CallResult::EXIT);
            }
            // SAFETY: as above.
            unsafe { frame.save_pc(position) };
            let (this, new_target) = if constructs {
                match vm.new_instance_cached(object, ic) {
                    Ok(this) => (this, callee),
                    Err(Throw) => return CallResult::new(CallResult::THROWN),
                }
            } else {
                (this, Value::UNDEFINED)
            };
            let call = Call {
                function: object,
                code: function.code,
                this,
                args,
                new_target,
            };
            let return_to = Some(ReturnTo {
                pc: next,
                dst: dst as u32,
            });
            // SAFETY: `frame` is the top of the stack.
            let pushed = unsafe { vm.stack.push(frame.end(), call, Some(frame), return_to) };
            let Some(pushed) = pushed else {
                // As above.
                return CallResult::new(CallResult::EXIT);
            };
            // SAFETY: just pushed.
            vm.stack_top = unsafe { pushed.end() };
            vm.top_frame = Some(pushed);
            CallResult {
                address,
                value: pushed.registers().addr() as u64,
            }
        }
        ObjectKind::Native(native) if !constructs && object.realm.get() == vm.realm.id => {
            // SAFETY: the frame is on the stack.
            unsafe { frame.save_pc(position) };
            // A panic must not go through machine code. The interpreter goes on with it.
            let run = AssertUnwindSafe(|| (native.call)(vm, this, args));
            match catch_unwind(run) {
                Ok(Ok(value)) => CallResult {
                    address: CallResult::DONE,
                    value: value.to_bits(),
                },
                Ok(Err(Throw)) => CallResult::new(CallResult::THROWN),
                Err(panic) => {
                    vm.panic = Some(panic);
                    CallResult::new(CallResult::THROWN)
                }
            }
        }
        _ => CallResult::new(CallResult::EXIT),
    }
}

/// See [`Helpers::optimize`].
///
/// # Safety
///
/// `registers` must be the current frame.
unsafe extern "C" fn optimize(vm: *mut Vm, registers: *mut u64) -> usize {
    // SAFETY: as in `call`. The frame was just created for the function.
    unsafe {
        let (vm, frame) = (&mut *vm, Frame::from_registers(registers));
        vm.optimize_function(frame.code(), frame).unwrap_or(0)
    }
}

/// See [`Helpers::call_native`].
///
/// # Safety
///
/// As for [`call`].
unsafe extern "C" fn call_native(
    vm: *mut Vm,
    registers: *mut u64,
    callee: Value,
    first: u64,
    count: u64,
    positions: u64,
    dst: u64,
    ic: *const CallIc,
) -> CallResult {
    let object = callee.downcast::<Object>();
    if !object.is_some_and(|object| matches!(object.kind, ObjectKind::Native(_))) {
        return CallResult::new(CallResult::EXIT);
    }
    // SAFETY: as the caller promises.
    unsafe { call(vm, registers, callee, first, count, positions, dst, ic) }
}

/// # Safety
///
/// `vm` must be valid.
unsafe extern "C" fn new_object(vm: *mut Vm) -> Value {
    // SAFETY: as in `call`.
    let vm = unsafe { &mut *vm };
    let object = vm.new_object(Some(vm.realm.object_prototype));
    Value::from_cell(object)
}

/// # Safety
///
/// `vm` must be valid, and the rest must be from a `DefineNamed`.
unsafe extern "C" fn define_named(
    vm: *mut Vm,
    object: Value,
    value: Value,
    ic: *const PropertyIc,
    key: *const Option<PropertyKey>,
) {
    // SAFETY: as in `call`.
    let (vm, ic, key) = unsafe { (&mut *vm, &*ic, *key) };
    let object = object.downcast().expect("the register holds an object");
    let key = key.expect("the constant is a name");
    vm.define_cached(object, key, value, ic);
}

/// # Safety
///
/// `vm` and `ic` must be valid, and `callee` a function that `new` accepts.
unsafe extern "C" fn new_instance(vm: *mut Vm, callee: Value, ic: *const CallIc) -> CallResult {
    // SAFETY: as in `call`.
    let (vm, ic) = unsafe { (&mut *vm, &*ic) };
    let class = callee.downcast().expect("the callee was checked");
    match vm.new_instance_cached(class, ic) {
        Ok(this) => CallResult {
            address: CallResult::DONE,
            value: this.to_bits(),
        },
        Err(Throw) => CallResult::new(CallResult::THROWN),
    }
}

/// # Safety
///
/// `vm` must be valid.
unsafe extern "C" fn add_strings(vm: *mut Vm, a: Value, b: Value) -> Value {
    // SAFETY: as in `call`.
    let vm = unsafe { &mut *vm };
    let length = |value: Value| {
        let string = value.downcast::<JsString>().map(|string| string.len());
        string.or(value.is_number().then_some(MAX_NUMBER_LENGTH))
    };
    let (Some(a_length), Some(b_length)) = (length(a), length(b)) else {
        return Value::EMPTY;
    };
    // The interpreter throws the error if the result is too long.
    if (a.is_number() && b.is_number()) || a_length + b_length > MAX_STRING_LENGTH {
        return Value::EMPTY;
    }
    vm.add(a, b).unwrap_or(Value::EMPTY)
}

/// No number takes more characters.
const MAX_NUMBER_LENGTH: usize = 32;

/// # Safety
///
/// `vm` must be valid.
unsafe extern "C" fn new_environment(vm: *mut Vm, parent: Value, count: u64) -> Value {
    // SAFETY: as in `call`.
    let vm = unsafe { &mut *vm };
    let env = Environment::new(parent.downcast(), count as usize);
    Value::from_cell(vm.alloc(env))
}

extern "C" fn outer_environment(callee: Value, hops: u64) -> Value {
    environment(callee, hops).map_or(Value::EMPTY, Value::from_cell)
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
    let global = unsafe { &(*vm).realm.globals }.get(index as u32);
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
    let global = unsafe { &mut (*vm).realm.globals }.get_mut(index as u32);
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
