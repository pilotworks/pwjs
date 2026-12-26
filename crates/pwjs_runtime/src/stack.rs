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

use pwjs_bytecode::{Handler, Instruction, Op};
use pwjs_gc::{Gc, Tracer};
use pwjs_syntax::ast::Flow;

use crate::code::Code;
use crate::object::Object;
use crate::value::Value;

/// Room for about 45,000 calls of a small function.
const STACK_WORDS: usize = 1 << 19;
const HEADER_WORDS: usize = 8;

/// Calls between JS functions beyond this look for frames to drop first, see
/// [`Stack::drop_finished`]. The rest is there so that native functions can still call others
/// at any time.
const FIRST_LIMIT: usize = STACK_WORDS / 4 * 3;
/// How much the stack can grow before it is worth another look.
const LIMIT_STEP: usize = STACK_WORDS / 16;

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
    /// Up to where JS functions can call each other without further checks.
    pub limit: NonNull<u64>,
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
        // SAFETY: that is in bounds.
        let limit = unsafe { words.cast::<u64>().add(FIRST_LIMIT) };
        Self { words, limit }
    }

    /// Whether there are `words` words from register 0 of `frame` on.
    pub fn has_room(&self, frame: Frame, words: usize) -> bool {
        let end = self.bottom().addr().get() + self.words.len() * size_of::<u64>();
        (end - frame.0.addr().get()) / size_of::<u64>() >= words
    }

    /// Returns the position for the first frame.
    pub fn bottom(&self) -> NonNull<u64> {
        self.words.cast()
    }

    /// Creates a frame at `at`. `return_to` is `None` for a call by native code.
    /// Returns `None` if the stack is full, or if a JS function would go beyond
    /// [`Self::limit`].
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
        let (used, limit) = unsafe {
            let used = at.offset_from(self.bottom()) as usize;
            (used, self.limit.offset_from(self.bottom()) as usize)
        };
        let limit = if return_to.is_some() {
            limit
        } else {
            self.words.len()
        };
        if used + HEADER_WORDS + registers + extra.len() > limit {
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

    /// Traces all frames below `top`, where `top_frame` ends. Leaves out the registers of
    /// frames that only pass on a result, so that a loop of tail calls does not keep
    /// everything alive that it ever used.
    ///
    /// Registers hold values, and the headers either values or numbers that do
    /// not look like the address of a cell. So there is no need to tell them
    /// apart.
    pub fn trace(&self, top_frame: Option<Frame>, top: NonNull<u64>, tracer: &mut Tracer<'_>) {
        let mut trace = |from: NonNull<u64>, to: NonNull<u64>| {
            let mut word = from;
            while word < to {
                // SAFETY: both are in the stack or right after it.
                unsafe {
                    tracer.mark_word(word.read() as usize);
                    word = word.add(1);
                }
            }
        };
        // Everything from here on is done.
        let mut to = top;
        let (mut frame, mut callee) = (top_frame, None);
        while let Some(current) = frame {
            // SAFETY: the frames are on the stack, each with its caller before it.
            unsafe {
                if callee.is_some_and(|callee| current.only_passes_result(callee)) {
                    trace(current.end(), to);
                    to = current.0;
                }
                (frame, callee) = (current.caller(), Some(current));
            }
        }
        trace(self.bottom(), to);
    }

    /// Whether the frame for a call from a JS function would fit below [`Self::limit`].
    pub fn has_room_for(&self, at: NonNull<u64>, code: &Code, args: usize) -> bool {
        let words = HEADER_WORDS + code.registers as usize + args;
        (self.limit.addr().get().saturating_sub(at.addr().get())) / size_of::<u64>() >= words
    }

    /// Removes the frames that only pass on the result of a tail call, and returns where
    /// `top` is now. The function in `top` is about to call `code` with `args` arguments. The
    /// limit then allows that, unless the stack is really full.
    ///
    /// Doing this only once in a while instead of at each tail call keeps calls as fast as
    /// others, and stack traces complete in most cases.
    /// <https://tc39.es/ecma262/#sec-preparefortailcall>
    ///
    /// # Safety
    ///
    /// `top` must be the top of the stack. Nothing except for the stack itself may refer to
    /// it, or to the frames below it up to the one that native code created.
    pub unsafe fn drop_finished(&mut self, top: Frame, code: &Code, args: usize) -> Frame {
        // The frames of functions that called each other, without the first one, from the top
        // on. That one belongs to native code, so it has to stay.
        let mut frames = vec![top];
        let mut frame = top;
        // SAFETY: the frames are on the stack, and each but the first has a caller.
        unsafe {
            while frame.return_to().is_some() {
                frame = frame.caller().expect("the frame has a caller");
                frames.push(frame);
            }
        }
        let mut kept = frames.pop().expect("there is at least `top`");
        // The return address and destination of the frames that were left out.
        let mut return_word = None;
        while let Some(frame) = frames.pop() {
            // SAFETY: the frames are on the stack. They only move down, to right after the last
            // one that was kept, so those above are still intact.
            unsafe {
                let word = return_word.unwrap_or_else(|| frame.0.sub(RETURN).read());
                if frames
                    .last()
                    .is_some_and(|callee| frame.only_passes_result(*callee))
                {
                    return_word = Some(word);
                    continue;
                }
                return_word = None;
                let start = frame.0.sub(HEADER_WORDS);
                let length = frame.end().offset_from(start) as usize;
                let to = kept.end();
                to.copy_from(start, length);
                let moved = Frame(to.add(HEADER_WORDS));
                moved.set_header(RETURN, word);
                let caller = kept.0.as_ptr().expose_provenance();
                moved.set_header(CALLER, caller as u64);
                kept = moved;
            }
        }
        // SAFETY: the new top is on the stack, and the limit is in bounds.
        unsafe {
            let used = kept.end().offset_from(self.bottom()) as usize;
            let needed = used + HEADER_WORDS + code.registers as usize + args;
            let limit = (needed + LIMIT_STEP).clamp(FIRST_LIMIT, STACK_WORDS);
            self.limit = self.bottom().add(limit);
        }
        kept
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

    /// Whether the function does nothing else than to return what `callee` returns, which
    /// makes that call a tail call. The specification only has those in strict code.
    /// <https://tc39.es/ecma262/#sec-isintailposition>
    ///
    /// Handlers and iterators to close have instructions in between or a handler, so there is
    /// no need for the compiler to mark the calls.
    ///
    /// # Safety
    ///
    /// Both frames must be on the stack, and this one the caller of the other.
    pub unsafe fn only_passes_result(self, callee: Frame) -> bool {
        // SAFETY: as the caller promises.
        let (code, return_to, constructs, call) = unsafe {
            (
                self.code(),
                callee.return_to(),
                self.constructs(),
                self.saved_pc(),
            )
        };
        let Some(ReturnTo { mut pc, dst }) = return_to else {
            return false;
        };
        if !code.strict || constructs || code.kind.is_none() || code.flow != Flow::Normal {
            return false;
        }
        let covers = |handler: &Handler| (handler.start..handler.end).contains(&call);
        // The branches of a conditional expression jump to a common end.
        for _ in 0..8 {
            let Some(next) = Instruction::decode(&code.words, pc) else {
                return false;
            };
            match next.op {
                Op::Jump => pc = next.words[0],
                Op::Return => {
                    return u32::from(next.narrow[0]) == dst && !code.handlers.iter().any(covers);
                }
                _ => return false,
            }
        }
        false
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
