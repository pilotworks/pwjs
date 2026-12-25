//! The VM stack.
//!
//! Frames follow each other in one region of memory that never moves. A frame is
//! a header and then the registers. The layout is shared with the JIT:
//!
//! ```text
//! extra arguments, only for code that uses `arguments`
//! register 0..n    <- the frame points here
//! argument count (low half), flags (high half)
//! new.target, `undefined` unless this is a call by `new`
//! this
//! callee
//! code
//! return pc (low half), destination register in the caller (high half)
//! caller frame, 0 for the first one
//! current pc, saved whenever something else may need it
//! ```

use std::ptr::NonNull;

use pwjs_gc::{Gc, Tracer};

use crate::code::Code;
use crate::object::Object;
use crate::value::Value;

/// Room for about 45,000 calls of a small function.
const STACK_WORDS: usize = 1 << 19;
const HEADER_WORDS: usize = 8;

const ARGUMENT_COUNT: usize = 1;
const NEW_TARGET: usize = 2;
const THIS: usize = 3;
const CALLEE: usize = 4;
const CODE: usize = 5;
const RETURN: usize = 6;
const CALLER: usize = 7;
const SAVED_PC: usize = 8;

/// Set in a frame that native code created. Returning from it leaves the
/// interpreter loop.
const FROM_NATIVE: u64 = 1 << 32;

pub(crate) struct Stack {
    /// Keeps the element type, so that it cannot differ from what was allocated.
    words: NonNull<[u64]>,
    /// Right after the last word.
    pub end: NonNull<u64>,
}

/// Points to register 0 of a frame.
#[derive(Clone, Copy)]
pub(crate) struct Frame(NonNull<u64>);

/// What a frame starts with.
#[derive(Clone, Copy)]
pub(crate) struct Call<'a> {
    pub function: Gc<Object>,
    pub code: Gc<Code>,
    pub this: Value,
    pub args: &'a [Value],
    /// What `new` was called with, or `undefined` for other calls. If it is there, the
    /// result is `this` unless the function returns another object.
    pub new_target: Value,
}

/// Where a frame continues in its caller.
#[derive(Clone, Copy)]
pub(crate) struct ReturnTo {
    pub pc: u32,
    pub dst: u32,
}

impl Stack {
    pub fn new() -> Self {
        // Zeroed memory is only backed by real pages once touched.
        let words = vec![0_u64; STACK_WORDS].into_boxed_slice();
        let words = NonNull::from(Box::leak(words));
        // SAFETY: that is the length.
        let end = unsafe { words.cast::<u64>().add(words.len()) };
        Self { words, end }
    }

    /// Whether there are `words` words from register 0 of `frame` on.
    pub fn has_room(&self, frame: Frame, words: usize) -> bool {
        (self.end.addr().get() - frame.0.addr().get()) / size_of::<u64>() >= words
    }

    /// Returns the position for the first frame.
    pub fn bottom(&self) -> NonNull<u64> {
        self.words.cast()
    }

    /// Creates a frame at `at`. `return_to` is `None` for a call by native code.
    /// Returns `None` if the stack is
    /// full.
    ///
    /// # Safety
    ///
    /// `at` must be [`Self::bottom`] or the [`Frame::end`] of a frame on this
    /// stack. This overwrites every frame from there on.
    pub unsafe fn push(
        &self,
        at: NonNull<u64>,
        call: Call<'_>,
        caller: Option<Frame>,
        return_to: Option<ReturnTo>,
    ) -> Option<Frame> {
        let Call { code, args, .. } = call;
        let registers = code.registers as usize;
        let params = code.params as usize;
        let extra = if code.uses_arguments {
            args.get(params..).unwrap_or(&[])
        } else {
            &[]
        };
        // SAFETY: both point into the stack, or right after it.
        let used = unsafe { at.offset_from(self.bottom()) } as usize;
        if used + HEADER_WORDS + registers + extra.len() > self.words.len() {
            return None;
        }
        // SAFETY: that is in bounds, as just checked.
        let frame = Frame(unsafe { at.add(HEADER_WORDS) });
        let caller = caller.map_or(0, |frame| frame.0.as_ptr().expose_provenance());
        let ReturnTo { pc, dst } = return_to.unwrap_or(ReturnTo { pc: 0, dst: 0 });
        let passed = args.len().min(params);
        // SAFETY: the header and all registers are in bounds. `args` may be on
        // the stack too, but in an earlier frame, so nothing overlaps.
        unsafe {
            let flags = if return_to.is_none() { FROM_NATIVE } else { 0 };
            frame.set_header(ARGUMENT_COUNT, args.len() as u64 | flags);
            frame.set_value(NEW_TARGET, call.new_target);
            frame.set_value(THIS, call.this);
            frame.set_value(CALLEE, Value::from_cell(call.function));
            frame.set_value(CODE, Value::from_cell(code));
            frame.set_header(RETURN, u64::from(pc) | u64::from(dst) << 32);
            frame.set_header(CALLER, caller as u64);
            frame.set_header(SAVED_PC, 0);

            let first = frame.0.cast::<Value>();
            first.copy_from_nonoverlapping(NonNull::from(args).cast(), passed);
            for i in passed..registers {
                first.add(i).write(Value::UNDEFINED);
            }
            let first = first.add(registers);
            first.copy_from_nonoverlapping(NonNull::from(extra).cast(), extra.len());
        }
        Some(frame)
    }
}

impl Stack {
    /// Creates a frame with the contents that [`Frame::all_values`] returned before. The
    /// frame belongs to native code.
    ///
    /// # Safety
    ///
    /// As for [`Self::push`], and the other arguments must be from a frame of `code`.
    pub unsafe fn push_saved(
        &self,
        at: NonNull<u64>,
        (function, code): (Gc<Object>, Gc<Code>),
        this: Value,
        argument_count: u32,
        values: &[Value],
        caller: Option<Frame>,
    ) -> Option<Frame> {
        // SAFETY: both point into the stack, or right after it.
        let used = unsafe { at.offset_from(self.bottom()) } as usize;
        if used + HEADER_WORDS + values.len() > self.words.len() {
            return None;
        }
        // SAFETY: that is in bounds, as just checked.
        let frame = Frame(unsafe { at.add(HEADER_WORDS) });
        let caller = caller.map_or(0, |frame| frame.0.as_ptr().expose_provenance());
        // SAFETY: the header and all values are in bounds, and the values are not on the
        // stack.
        unsafe {
            frame.set_header(ARGUMENT_COUNT, u64::from(argument_count) | FROM_NATIVE);
            frame.set_value(NEW_TARGET, Value::UNDEFINED);
            frame.set_value(THIS, this);
            frame.set_value(CALLEE, Value::from_cell(function));
            frame.set_value(CODE, Value::from_cell(code));
            frame.set_header(RETURN, 0);
            frame.set_header(CALLER, caller as u64);
            frame.set_header(SAVED_PC, 0);
            let first = frame.0.cast::<Value>();
            first.copy_from_nonoverlapping(NonNull::from(values).cast(), values.len());
        }
        Some(frame)
    }

    /// Traces all frames below `top`.
    ///
    /// Registers hold values, and the headers either values or numbers that do
    /// not look like the address of a cell. So there is no need to tell them
    /// apart.
    pub fn trace(&self, top: NonNull<u64>, tracer: &mut Tracer<'_>) {
        let mut word = self.bottom();
        while word < top {
            // SAFETY: `top` is in the stack or right after it.
            unsafe {
                tracer.mark_word(word.read() as usize);
                word = word.add(1);
            }
        }
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        // SAFETY: `new` leaked this box.
        drop(unsafe { Box::from_raw(self.words.as_ptr()) });
    }
}

/// The methods read and write the stack, so each needs a frame that is still on
/// it. Values are bit copies of `u64`, which `Value` is transparent over.
impl Frame {
    /// # Safety
    ///
    /// The address must be from [`Self::registers`].
    pub unsafe fn from_registers(registers: *mut u64) -> Self {
        // SAFETY: as the caller promises.
        Self(unsafe { NonNull::new_unchecked(registers) })
    }

    /// Returns the address of the first register.
    pub fn registers(self) -> *mut u64 {
        self.0.as_ptr()
    }

    /// # Safety
    ///
    /// The frame must be on the stack, and `offset` one of the constants above.
    unsafe fn set_header(self, offset: usize, word: u64) {
        // SAFETY: the header is right below the registers.
        unsafe { self.0.sub(offset).write(word) }
    }

    /// # Safety
    ///
    /// As for [`Self::set_header`].
    unsafe fn set_value(self, offset: usize, value: Value) {
        // SAFETY: as in `set_header`.
        unsafe { self.0.sub(offset).cast().write(value) }
    }

    /// # Safety
    ///
    /// As for [`Self::set_header`], and the word must hold a value.
    unsafe fn value(self, offset: usize) -> Value {
        // SAFETY: as in `set_header`. `push` stored a value there.
        unsafe { self.0.sub(offset).cast().read() }
    }

    /// # Safety
    ///
    /// The frame must be on the stack, and its code must have more than `index`
    /// registers.
    #[inline(always)]
    pub unsafe fn get(self, index: u32) -> Value {
        // SAFETY: in bounds, and `push` initialized all registers.
        unsafe { self.0.cast::<Value>().add(index as usize).read() }
    }

    /// # Safety
    ///
    /// As for [`Self::get`].
    #[inline(always)]
    pub unsafe fn set(self, index: u32, value: Value) {
        // SAFETY: in bounds.
        unsafe { self.0.cast::<Value>().add(index as usize).write(value) }
    }

    /// Returns `count` registers starting at `first`.
    ///
    /// # Safety
    ///
    /// As for [`Self::get`], for all of them. They must not change while the
    /// result is in use.
    pub unsafe fn slice<'a>(self, first: u32, count: u32) -> &'a [Value] {
        // SAFETY: in bounds, initialized, and unchanged according to the caller.
        unsafe {
            let first = self.0.cast::<Value>().add(first as usize);
            std::slice::from_raw_parts(first.as_ptr(), count as usize)
        }
    }

    /// Returns the registers and the arguments beyond the parameters.
    ///
    /// # Safety
    ///
    /// The frame must be on the stack. The values must not change while the result is in
    /// use.
    pub unsafe fn all_values<'a>(self) -> &'a [Value] {
        // SAFETY: everything up to the end of the frame is initialized.
        unsafe {
            let count = self.end().offset_from(self.0) as usize;
            std::slice::from_raw_parts(self.0.cast::<Value>().as_ptr(), count)
        }
    }

    /// # Safety
    ///
    /// The frame must be on the stack.
    pub unsafe fn this(self) -> Value {
        // SAFETY: `push` stored the value there.
        unsafe { self.value(THIS) }
    }

    /// # Safety
    ///
    /// The frame must be on the stack.
    pub unsafe fn new_target(self) -> Value {
        // SAFETY: `push` stored the value there.
        unsafe { self.value(NEW_TARGET) }
    }

    /// Whether this is a call by `new`.
    ///
    /// # Safety
    ///
    /// The frame must be on the stack.
    pub unsafe fn constructs(self) -> bool {
        // SAFETY: as the caller promises.
        unsafe { !self.new_target().is_undefined() }
    }

    /// # Safety
    ///
    /// The frame must be on the stack.
    pub unsafe fn callee(self) -> Gc<Object> {
        // SAFETY: `push` stored the function there.
        let callee = unsafe { self.value(CALLEE) };
        callee.downcast().expect("the callee is a function")
    }

    /// # Safety
    ///
    /// The frame must be on the stack.
    pub unsafe fn code(self) -> Gc<Code> {
        // SAFETY: `push` stored the code there.
        let code = unsafe { self.value(CODE) };
        code.downcast().expect("the code slot holds code")
    }

    /// Returns how many arguments were passed.
    ///
    /// # Safety
    ///
    /// The frame must be on the stack.
    pub unsafe fn argument_count(self) -> u32 {
        // SAFETY: `push` filled in the header.
        unsafe { self.0.sub(ARGUMENT_COUNT).read() as u32 }
    }

    /// Returns an argument, as long as the parameters have not changed.
    ///
    /// # Safety
    ///
    /// The frame must be on the stack, its code must use `arguments`, and `index`
    /// must be less than [`Self::argument_count`].
    pub unsafe fn argument(self, index: u32) -> Value {
        // SAFETY: arguments without a parameter are right after the registers.
        unsafe {
            let code = self.code();
            if index < code.params {
                self.get(index)
            } else {
                self.get(code.registers + (index - code.params))
            }
        }
    }

    /// Returns the address right after the frame.
    ///
    /// # Safety
    ///
    /// The frame must be on the stack.
    pub unsafe fn end(self) -> NonNull<u64> {
        // SAFETY: `push` checked that all of this is in bounds.
        unsafe {
            let code = self.code();
            let extra = if code.uses_arguments {
                self.argument_count().saturating_sub(code.params)
            } else {
                0
            };
            self.0.add((code.registers + extra) as usize)
        }
    }

    /// Returns the frame below. That is also the case for a frame created by
    /// native code, if a JS function called that.
    ///
    /// # Safety
    ///
    /// The frame must be on the stack.
    pub unsafe fn caller(self) -> Option<Frame> {
        // SAFETY: `push` filled in the header.
        let caller = unsafe { self.0.sub(CALLER).read() };
        let caller = std::ptr::with_exposed_provenance_mut(caller as usize);
        NonNull::new(caller).map(Frame)
    }

    /// Returns `None` if native code created the frame.
    ///
    /// # Safety
    ///
    /// The frame must be on the stack.
    pub unsafe fn return_to(self) -> Option<ReturnTo> {
        // SAFETY: `push` filled in the header.
        let (flags, packed) =
            unsafe { (self.0.sub(ARGUMENT_COUNT).read(), self.0.sub(RETURN).read()) };
        (flags & FROM_NATIVE == 0).then_some(ReturnTo {
            pc: packed as u32,
            dst: (packed >> 32) as u32,
        })
    }

    /// Stores the offset of the current instruction, for stack traces and to find
    /// exception handlers.
    ///
    /// # Safety
    ///
    /// The frame must be on the stack.
    #[inline(always)]
    pub unsafe fn save_pc(self, pc: u32) {
        // SAFETY: that is part of the header.
        unsafe { self.set_header(SAVED_PC, u64::from(pc)) }
    }

    /// # Safety
    ///
    /// The frame must be on the stack.
    pub unsafe fn saved_pc(self) -> u32 {
        // SAFETY: that is part of the header.
        unsafe { self.0.sub(SAVED_PC).read() as u32 }
    }
}
