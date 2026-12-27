//! The interpreter loop.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use pwjs_bytecode::{Handler, Instruction, Op, Operand};
use pwjs_gc::{AnyGc, Gc};
use pwjs_syntax::ast::{Flow, FunctionKind};

use crate::cells::{Accessor, Environment, JsBigInt, JsString, Symbol};
use crate::code::{CallPath, Code, LoopState, UnitState};
use crate::convert::{is_html_dda, number_to_string, to_boolean};
use crate::error::{ErrorKind, Pending, Throw};
use crate::ic::{CallIc, Callee};
use crate::iterators::Iterator;
use crate::jit::{
    Class, Compiler, Enter, Failure, HELPERS, Kind, LoopCallee, LoopFunction, LoopRequest,
    OtherFunction, Property, Request, THROWN, Unit,
};
use crate::object::{Function, MappedArguments, Object, ObjectKind, accessor};
use crate::operators::{is_nullish, strict_equals};
use crate::property::{Attributes, PropertyKey, Slot};
use crate::stack::{Call, Frame, ReturnTo};
use crate::value::Value;
use crate::vm::{Proto, Vm};

impl Vm {
    /// Calls a JS function from native code and runs until it returns.
    ///
    /// Calls between JS functions push a frame and stay in the loop. This is only
    /// for calls that go through native code, such as getters and `valueOf`.
    ///
    /// `new_target` is `undefined` except for calls by `new`, where `this` is the new
    /// object.
    pub(crate) fn execute(
        &mut self,
        function: Gc<Object>,
        this: Value,
        args: &[Value],
        new_target: Value,
    ) -> Result<Value, Throw> {
        let (bottom, caller) = (self.stack_top, self.top_frame);
        let code = function.as_function().expect("the caller checked").code;
        let result = self.run(Call {
            function,
            code,
            this,
            args,
            new_target,
        });
        (self.stack_top, self.top_frame) = (bottom, caller);
        result
    }

    /// Drops the frames that are done with everything but a tail call. Returns where the top
    /// frame is now, and the arguments of `call`, which may be in it.
    ///
    /// # Safety
    ///
    /// As for `Stack::drop_finished`.
    #[cold]
    #[inline(never)]
    unsafe fn make_room<'a>(&mut self, top: Frame, call: &Call<'a>) -> (Frame, &'a [Value]) {
        let (args, count) = (call.args.as_ptr(), call.args.len());
        // SAFETY: as the caller promises.
        unsafe {
            let (first, end) = (top.registers().cast::<Value>().cast_const(), top.end());
            let is_in_frame = (first..end.as_ptr().cast::<Value>().cast_const()).contains(&args);
            let index = is_in_frame.then(|| args.offset_from(first) as u32);
            let top = self.stack.drop_finished(top, &call.code, count);
            self.top_frame = Some(top);
            self.stack_top = top.end();
            let args = match index {
                // The registers moved with the frame.
                Some(index) => top.slice(index, count as u32),
                None => call.args,
            };
            (top, args)
        }
    }

    fn run(&mut self, call: Call<'_>) -> Result<Value, Throw> {
        // SAFETY: `stack_top` is always the end of the last frame.
        let first = unsafe { self.stack.push(self.stack_top, call, self.top_frame, None) };
        let Some(frame) = first else {
            return Err(self.throw_stack_overflow());
        };
        // SAFETY: `frame` was just pushed.
        self.stack_top = unsafe { frame.end() };
        self.top_frame = Some(frame);
        self.run_frame(frame, 0)
    }

    /// Runs the handler of `frame` for the pending exception, if there is one.
    pub(crate) fn run_handler(&mut self, frame: Frame) -> Result<Value, Throw> {
        let Some((frame, handler, exception)) = self.unwind(frame) else {
            return Err(Throw);
        };
        // SAFETY: the frame is on the stack, and `CodeBlock::verify` checked the register.
        unsafe { frame.set(handler.register, exception) };
        self.run_frame(frame, handler.target)
    }

    /// Returns the entry for each word of the bytecode, or null.
    #[inline(always)]
    fn machine_code<const JIT: bool>(&self, code: &Code) -> *const usize {
        if !JIT {
            return std::ptr::null();
        }
        code.jit.entries.get()
    }

    /// Counts a call or a round of a loop, and compiles the function if that makes enough.
    #[inline(always)]
    fn heat_up<const JIT: bool>(&self, code: &Code) {
        if !JIT {
            return;
        }
        let heat = code.jit.heat.get().saturating_add(1);
        code.jit.heat.set(heat);
        if let Some((compiler, threshold)) = self.jit_compiler
            && heat >= threshold
            // See `realm.rs`.
            && code.realm == 0
            && code.jit.code.get().is_none()
        {
            compile_machine_code(code, compiler, self.jit_rounds);
        }
    }

    /// Returns where to go on in the bytecode.
    ///
    /// # Safety
    ///
    /// `entry` must be from the machine code of `code`, and `frame` must be the top of the
    /// stack and belong to it.
    #[inline(always)]
    unsafe fn run_machine_code(&mut self, code: &Code, frame: Frame, entry: usize) -> u32 {
        let compiled = code.jit.code.get().and_then(Option::as_ref);
        let enter = compiled.expect("it has an entry").enter;
        // SAFETY: the JIT put a function of this type there. It only touches the registers
        // of the frame, and the cells that they lead to.
        unsafe {
            let enter = std::mem::transmute::<usize, Enter>(enter);
            let result = enter(frame.registers(), entry, &raw mut *self);
            if result >> 32 != 0 {
                self.unit_failed((result >> 32) as usize - 1);
            }
            result as u32
        }
    }

    /// Runs from `pc` on until the frame returns. It must be the top of the stack.
    pub(crate) fn run_frame(&mut self, frame: Frame, pc: u32) -> Result<Value, Throw> {
        if self.jit_compiler.is_some() {
            self.interpret::<true>(frame, pc)
        } else {
            self.interpret::<false>(frame, pc)
        }
    }

    /// `JIT` is whether there can be machine code. Without it, looking for that would only
    /// cost time.
    fn interpret<const JIT: bool>(&mut self, frame: Frame, pc: u32) -> Result<Value, Throw> {
        let mut frame = frame;
        // The next word to read.
        let mut pc = pc;
        // SAFETY: the frame is on the stack.
        let mut code = unsafe { frame.code() };
        let mut words = code.words.as_ptr();
        // The entries of the machine code for `code`, or null.
        let mut machine_code = self.machine_code::<JIT>(&code);

        // The safety of the macros below: `CodeBlock::verify` checked that every
        // instruction is complete, and that registers, constants and jump
        // targets are in bounds. `frame` always belongs to `code`.
        macro_rules! word {
            () => {{
                // SAFETY: see above.
                let word = unsafe { *words.add(pc as usize) };
                pc += 1;
                word
            }};
        }
        macro_rules! get {
            ($reg:expr) => {
                // SAFETY: see above.
                unsafe { frame.get($reg) }
            };
        }
        macro_rules! set {
            ($reg:expr, $value:expr) => {{
                let value = $value;
                // SAFETY: see above.
                unsafe { frame.set($reg, value) }
            }};
        }

        // Machine code can leave another frame at the top of the stack. It can even be at the
        // same address, if the function returned and its caller called another one.
        macro_rules! follow_machine_code {
            () => {{
                frame = self.top_frame.expect("a function is running");
                // SAFETY: the frame is on the stack.
                code = unsafe { frame.code() };
                words = code.words.as_ptr();
                machine_code = self.machine_code::<JIT>(&code);
            }};
        }

        // Whether machine code left an exception.
        let mut thrown = false;
        loop {
            if JIT && !machine_code.is_null() && !thrown {
                // SAFETY: there is an entry for each word of the code.
                let entry = unsafe { *machine_code.add(pc as usize) };
                if entry != 0 {
                    // SAFETY: the entry is from this code, and `frame` belongs to it.
                    pc = unsafe { self.run_machine_code(&code, frame, entry) };
                    follow_machine_code!();
                    if pc == THROWN {
                        thrown = true;
                        // SAFETY: the frame is on the stack.
                        pc = unsafe { frame.saved_pc() };
                    }
                }
            }
            let start = pc;
            let first = word!();
            let mut op = decode_op(first);
            let (mut a, mut b, mut c) = (first >> 8 & 0xFF, first >> 16 & 0xFF, first >> 24);
            if op == Op::Wide {
                op = decode_op(a);
                let second = word!();
                (a, b, c) = (first >> 16, second & 0xFFFF, second >> 16);
            }

            // Unwraps a result, or continues with an exception handler. Everything
            // that can throw or run other JS code goes through here, which makes
            // the position of this function known.
            macro_rules! check {
                ($result:expr) => {{
                    // SAFETY: `frame` is on the stack.
                    unsafe { frame.save_pc(start) };
                    match $result {
                        Ok(value) => value,
                        Err(Throw) => {
                            let Some((handler_frame, handler, exception)) = self.unwind(frame)
                            else {
                                return Err(Throw);
                            };
                            frame = handler_frame;
                            // SAFETY: the frame is still on the stack.
                            (code, self.stack_top) = unsafe { (frame.code(), frame.end()) };
                            self.top_frame = Some(frame);
                            words = code.words.as_ptr();
                            machine_code = self.machine_code::<JIT>(&code);
                            pc = handler.target;
                            set!(handler.register, exception);
                            continue;
                        }
                    }
                }};
            }
            // `$int` and `$float` are the fast paths. An int32 path that
            // overflows gives `None`.
            macro_rules! arithmetic {
                ($int:expr, $float:expr) => {{
                    pc += 1;
                    let (x, y) = (get!(b), get!(c));
                    let fast = match (x.as_i32(), y.as_i32()) {
                        (Some(x), Some(y)) => $int(x, y).map(Value::from_i32),
                        _ => None,
                    };
                    let result = match (fast, x.as_f64(), y.as_f64()) {
                        (Some(value), ..) => value,
                        (None, Some(x), Some(y)) => Value::from_f64($float(x, y)),
                        _ => check!(self.binary(op, x, y)),
                    };
                    set!(a, result);
                }};
            }
            macro_rules! bitwise {
                ($int:expr) => {{
                    pc += 1;
                    let (x, y) = (get!(b), get!(c));
                    let result = match (x.as_i32(), y.as_i32()) {
                        (Some(x), Some(y)) => Value::from_i32($int(x, y)),
                        _ => check!(self.binary(op, x, y)),
                    };
                    set!(a, result);
                }};
            }
            macro_rules! compare {
                ($int:expr, $float:expr) => {{
                    pc += 1;
                    let (x, y) = (get!(b), get!(c));
                    let result = if let (Some(x), Some(y)) = (x.as_i32(), y.as_i32()) {
                        Value::from_bool($int(&x, &y))
                    } else if let (Some(x), Some(y)) = (x.as_f64(), y.as_f64()) {
                        Value::from_bool($float(&x, &y))
                    } else {
                        check!(self.binary(op, x, y))
                    };
                    set!(a, result);
                }};
            }
            macro_rules! return_ {
                ($value:expr) => {{
                    let mut value = $value;
                    // SAFETY: `frame` is on the stack.
                    if unsafe { frame.constructs() } && value.downcast::<Object>().is_none() {
                        // SAFETY: as above.
                        value = unsafe { frame.this() };
                    }
                    // SAFETY: `frame` is on the stack.
                    let Some(to) = (unsafe { frame.return_to() }) else {
                        return Ok(value);
                    };
                    // SAFETY: every other frame has a caller.
                    frame = unsafe { frame.caller() }.expect("the frame has a caller");
                    self.top_frame = Some(frame);
                    // SAFETY: the caller is still on the stack below.
                    (code, self.stack_top) = unsafe { (frame.code(), frame.end()) };
                    words = code.words.as_ptr();
                    machine_code = self.machine_code::<JIT>(&code);
                    pc = to.pc;
                    set!(to.dst, value);
                }};
            }

            // Continues in a new frame for a JS function.
            macro_rules! enter {
                ($call:expr) => {{
                    let mut call: Call<'_> = $call;
                    check!(self.check_interrupt());
                    let return_to = Some(ReturnTo { pc, dst: a });
                    // SAFETY: `frame` is the top of the stack.
                    let mut pushed = unsafe {
                        frame.save_pc(start);
                        self.stack.push(frame.end(), call, Some(frame), return_to)
                    };
                    if pushed.is_none() {
                        // SAFETY: as above. All references to these frames are in `call` and
                        // the variables here, which this updates.
                        unsafe {
                            (frame, call.args) = self.make_room(frame, &call);
                            pushed = self.stack.push(frame.end(), call, Some(frame), return_to);
                        }
                    }
                    let Some(pushed) = pushed else {
                        check!(Err(self.throw_stack_overflow()))
                    };
                    frame = pushed;
                    code = call.code;
                    words = code.words.as_ptr();
                    self.heat_up::<JIT>(&code);
                    machine_code = self.machine_code::<JIT>(&code);
                    pc = 0;
                    // SAFETY: `frame` was just pushed.
                    self.stack_top = unsafe { frame.end() };
                    self.top_frame = Some(frame);
                }};
            }
            macro_rules! call {
                ($callee:expr, $this:expr, $args:expr) => {{
                    let (callee, this, args): (Value, Value, &[Value]) = ($callee, $this, $args);
                    let object = callee.downcast::<Object>();
                    match object.as_ref().map(|object| &object.kind) {
                        Some(ObjectKind::Function(function))
                            if function.code.realm == self.realm.id =>
                        {
                            enter!(Call {
                                function: object.expect("just matched"),
                                code: function.code,
                                this,
                                args,
                                new_target: Value::UNDEFINED,
                            })
                        }
                        Some(ObjectKind::Native(native))
                            if object.is_some_and(|o| o.realm.get() == self.realm.id) =>
                        {
                            set!(a, check!((native.call)(self, this, args)));
                        }
                        _ => set!(a, check!(self.call(callee, this, args))),
                    }
                }};
            }

            if JIT && thrown {
                thrown = false;
                if let Some(panic) = self.panic.take() {
                    std::panic::resume_unwind(panic);
                }
                check!(Err::<(), _>(Throw));
            }

            match op {
                Op::Wide => unreachable!("verified code has no nested prefix"),

                Op::Move => set!(a, get!(b)),
                Op::LoadConst => {
                    let index = word!();
                    set!(a, code.constants[index as usize]);
                }
                Op::LoadInt => {
                    let int = word!();
                    set!(a, Value::from_i32(int as i32));
                }
                Op::LoadUndefined => set!(a, Value::UNDEFINED),
                Op::LoadNull => set!(a, Value::NULL),
                Op::LoadTrue => set!(a, Value::TRUE),
                Op::LoadFalse => set!(a, Value::FALSE),
                Op::LoadEmpty => set!(a, Value::EMPTY),
                Op::LoadCallee => {
                    // SAFETY: `frame` is on the stack.
                    let callee = unsafe { frame.callee() };
                    set!(a, Value::from_cell(callee));
                }
                Op::LoadOuterEnv => {
                    // SAFETY: `frame` is on the stack.
                    let env = unsafe { frame.callee() }.as_function().and_then(|f| f.env);
                    set!(a, env.map_or(Value::EMPTY, Value::from_cell));
                }
                Op::LoadThis => {
                    // SAFETY: `frame` is on the stack.
                    let this = unsafe { frame.this() };
                    let this = if code.strict || this.downcast::<Object>().is_some() {
                        this
                    } else if this.is_undefined() || this.is_null() {
                        Value::from_cell(self.realm.global_object)
                    } else {
                        Value::from_cell(check!(self.to_object(this)))
                    };
                    set!(a, this);
                }
                Op::LoadGlobalThis => set!(a, Value::from_cell(self.realm.global_object)),

                Op::NewClosure => {
                    let index = word!();
                    let env = optional_env(get!(b));
                    let function = self.new_function(code.functions[index as usize], env);
                    set!(a, Value::from_cell(function));
                }
                Op::NewEnv => {
                    let count = word!();
                    let parent = optional_env(get!(b));
                    let env = self.alloc(Environment::new(parent, count as usize));
                    set!(a, Value::from_cell(env));
                }
                Op::CopyEnv => {
                    let copy = env(get!(b)).duplicate();
                    set!(a, Value::from_cell(self.alloc(copy)));
                }
                Op::GetEnv => set!(a, env(get!(b)).get(c as usize)),
                Op::SetEnv => env(get!(a)).set(b as usize, get!(c)),
                Op::GetOuter => set!(a, outer_env(frame, b).get(c as usize)),
                Op::SetOuter => outer_env(frame, a).set(b as usize, get!(c)),

                Op::GetGlobal | Op::GetGlobalForTypeof => {
                    let name = word!();
                    pc += 1;
                    let global = self.realm.globals.get(code.globals[name as usize]);
                    let value = match (global.lexical, global.property) {
                        (Some(lexical), _) if !lexical.value.is_empty() => lexical.value,
                        (None, Some(slot)) if !slot.attributes.has(Attributes::ACCESSOR) => {
                            slot.value
                        }
                        _ => check!(self.read_global(&code, name, op == Op::GetGlobalForTypeof)),
                    };
                    set!(a, value);
                }
                Op::SetGlobal => {
                    let name = word!();
                    pc += 1;
                    let value = get!(a);
                    check!(self.write_global(&code, name, value, code.is_strict_at(start)));
                }
                Op::InitGlobal => {
                    let name = word!();
                    let index = code.globals[name as usize];
                    self.realm.globals.initialize(index, get!(a));
                }
                Op::DeleteGlobal => {
                    let name = word!();
                    let deleted = self.delete(self.realm.global_object, key_of(&code, name));
                    set!(a, Value::from_bool(deleted));
                }
                Op::HasGlobal => {
                    let name = word!();
                    let index = code.globals[name as usize];
                    let exists = self.realm.globals.get(index).lexical.is_some()
                        || check!(self.has_property(self.realm.global_object, key_of(&code, name)));
                    set!(a, Value::from_bool(exists));
                }
                Op::CheckGlobal => {
                    let name = word!();
                    if get!(a) == Value::FALSE {
                        check!(Err(self.throw_undefined_global(&code, name)));
                    }
                }

                Op::GetNamed => {
                    let name = word!();
                    let ic = &code.ics[word!() as usize];
                    let base = get!(b);
                    if let Some(object) = base.downcast::<Object>()
                        && let Some(value) = ic.load_own(&object)
                    {
                        set!(a, value);
                        continue;
                    }
                    set!(a, check!(self.get_cached(base, key_of(&code, name), ic)));
                }
                Op::SetNamed => {
                    let name = word!();
                    let ic = &code.ics[word!() as usize];
                    let (base, value) = (get!(a), get!(b));
                    if let Some(object) = base.downcast::<Object>()
                        && ic.store_own(&object, value)
                    {
                        continue;
                    }
                    let (key, strict) = (key_of(&code, name), code.is_strict_at(start));
                    check!(self.set_cached(base, key, value, strict, ic));
                }
                Op::GetKeyed => {
                    pc += 1;
                    let (base, key) = (get!(b), get!(c));
                    if let (Some(object), Some(index)) = (base.downcast::<Object>(), index_of(key))
                        && let Some(value) = object.elements.borrow().dense(index)
                    {
                        set!(a, value);
                        continue;
                    }
                    check!(self.check_has_properties(base, "read"));
                    let key = check!(self.to_property_key(key));
                    set!(a, check!(self.get_value(base, key)));
                }
                Op::SetKeyed => {
                    pc += 1;
                    let (base, key, value) = (get!(a), get!(b), get!(c));
                    if let (Some(object), Some(index)) = (base.downcast::<Object>(), index_of(key))
                        && object.elements_mut().replace_dense(index, value)
                    {
                        continue;
                    }
                    check!(self.check_has_properties(base, "set"));
                    let key = check!(self.to_property_key(key));
                    check!(self.set_value(base, key, value, code.is_strict_at(start)));
                }
                Op::DeleteProperty => {
                    let (base, key) = (get!(b), get!(c));
                    let object = check!(self.to_object(base));
                    let key = check!(self.to_property_key(key));
                    let deleted = check!(self.delete_property(object, key));
                    if !deleted && code.is_strict_at(start) {
                        let message = format!("cannot delete `{}`", key.to_string_lossy());
                        check!(Err(self.throw(ErrorKind::TypeError, message)));
                    }
                    set!(a, Value::from_bool(deleted));
                }
                Op::CheckObject => {
                    let value = get!(a);
                    check!(self.check_has_properties(value, "read"));
                }
                Op::ToPropertyKey => {
                    let value = get!(b);
                    // An int32 is as good as its key.
                    if value.as_i32().is_none() {
                        let key = check!(self.to_property_key(value));
                        set!(a, self.key_to_value(key));
                    } else {
                        set!(a, value);
                    }
                }
                Op::LoadImport => {
                    let name = word!();
                    match self.load_import(get!(b)) {
                        Some(value) => set!(a, value),
                        None => check!(Err(self.throw_uninitialized(&code, name))),
                    }
                }
                Op::LoadImportMeta | Op::ImportCall => {
                    let phase = if op == Op::ImportCall { word!() } else { 0 };
                    // SAFETY: `frame` is the top of the stack, and the instruction is
                    // verified.
                    check!(unsafe { self.module_op(op, frame, [a, b, c], phase) });
                }
                Op::NewRegExp => {
                    let source = code.constants[word!() as usize];
                    let flags = code.constants[word!() as usize];
                    set!(a, check!(self.regexp_literal(source, flags)));
                }
                Op::NewObject => {
                    let object = self.new_object(Some(self.realm.object_prototype));
                    set!(a, Value::from_cell(object));
                }
                Op::NewArray => {
                    let count = word!();
                    let array = self.new_array(count);
                    set!(a, Value::from_cell(array));
                }
                Op::DefineElement => {
                    let key = PropertyKey::Index(word!());
                    self.define(object(get!(a)), key, get!(b), Attributes::DEFAULT);
                }
                Op::CreateArguments => {
                    let env = get!(b);
                    // SAFETY: `frame` is on the stack. The parameters cannot have
                    // changed, as this runs before the body.
                    let arguments = unsafe { self.create_arguments(frame, env) };
                    set!(a, Value::from_cell(arguments));
                }
                Op::ToString => {
                    let value = get!(b);
                    let string = if value.downcast::<JsString>().is_some() {
                        value
                    } else {
                        check!(self.to_string(value))
                    };
                    set!(a, string);
                }
                // In a function of their own, to keep the frame of this one small.
                Op::CreateRest | Op::CopyRest | Op::Concat | Op::LoadTemplateObject => {
                    let word = word!();
                    // SAFETY: `frame` is on the stack, and the instruction is
                    // verified.
                    check!(unsafe { self.iteration_op(op, frame, [a, b, c], word) });
                }
                Op::ArrayPush
                | Op::ArrayHole
                | Op::ArraySpread
                | Op::CopyProperties
                | Op::GetIterator
                | Op::IteratorStep
                | Op::IteratorRest
                | Op::IteratorClose
                | Op::IteratorAbandon => {
                    // SAFETY: as above.
                    check!(unsafe { self.iteration_op(op, frame, [a, b, c], 0) });
                }
                Op::IteratorNext => {
                    let target = word!();
                    set!(b + 2, Value::TRUE);
                    match check!(self.step(Iterator {
                        object: get!(b),
                        next: get!(b + 1),
                    })) {
                        Some(value) => {
                            set!(b + 2, Value::FALSE);
                            set!(a, value);
                        }
                        None => pc = target,
                    }
                }
                Op::LoadNewTarget
                | Op::LoadHomeObject
                | Op::NewClass
                | Op::SetHomeObject
                | Op::DefineMethod
                | Op::DefineField
                | Op::LoadHelper
                | Op::NewPrivateName
                | Op::DefinePrivateMethod
                | Op::AddPrivateMethod
                | Op::DefinePrivateField
                | Op::GetPrivate
                | Op::SetPrivate
                | Op::SetFieldInitializer
                | Op::CheckConstructs
                | Op::GetSuperConstructor
                | Op::CheckSuperNotCalled
                | Op::ConstructorResult
                | Op::LoadSuperBase
                | Op::GetSuper
                | Op::SetSuper
                | Op::ThrowDeleteSuper => {
                    let has_word = !op.word_operands().is_empty();
                    let word = if has_word { word!() } else { 0 };
                    // SAFETY: as above.
                    check!(unsafe { self.class_op(op, frame, [a, b, c], word) });
                }
                Op::GetDynamic
                | Op::SetDynamic
                | Op::NewScopeObject
                | Op::DeclareDynamic
                | Op::ToObject => {
                    let has_word = !op.word_operands().is_empty();
                    let word = if has_word { word!() } else { 0 };
                    // SAFETY: as above.
                    check!(unsafe { self.scope_op(op, frame, [a, b], word) });
                }
                Op::LookupScope => {
                    let (word, target) = (word!(), word!());
                    // SAFETY: as above.
                    if check!(unsafe { self.scope_op(op, frame, [a, b], word) }) {
                        pc = target;
                    }
                }
                Op::JumpIfEmpty => {
                    let target = word!();
                    if get!(a).is_empty() {
                        pc = target;
                    }
                }
                Op::CallEval => {
                    let (count, site) = (word!(), word!());
                    let callee = get!(b);
                    if callee != self.realm.eval_function {
                        // Another function with that name.
                        if count == u32::MAX {
                            // As for `CallSpread`.
                            let array = object(get!(b + 2));
                            let args = array.elements.borrow();
                            call!(callee, get!(b + 1), args.dense_values());
                        } else {
                            // SAFETY: as for `CallMethod`.
                            let registers = unsafe { frame.slice(b + 1, count + 1) };
                            call!(callee, registers[0], &registers[1..]);
                        }
                        continue;
                    }
                    // SAFETY: as above.
                    let result = unsafe { self.call_eval(frame, [b, c], count, site) };
                    set!(a, check!(result));
                }
                Op::InitializeInstance => {
                    let (this, class) = (get!(b), object(get!(c)));
                    if let Some(function) = check!(self.start_instance(object(this), class)) {
                        enter!(Call {
                            function,
                            code: function.as_function().expect("it is a function").code,
                            this,
                            args: &[],
                            new_target: Value::UNDEFINED,
                        });
                    }
                }
                Op::CreateGenerator
                | Op::StartModule
                | Op::Yield
                | Op::YieldDelegate
                | Op::Await
                | Op::AwaitCatch => {
                    // SAFETY: `frame` is the top of the stack, and the instruction is
                    // verified.
                    let output = check!(unsafe { self.suspend(op, frame, [a, b, c], pc) });
                    return_!(output);
                }
                Op::StartAsync
                | Op::AsyncReturn
                | Op::AsyncThrow
                | Op::DelegateCall
                | Op::DelegateResult
                | Op::ThrowNoThrowMethod
                | Op::GetAsyncIterator
                | Op::AsyncIteratorNext
                | Op::AsyncIteratorClose
                | Op::AsyncIteratorAbandon
                | Op::CheckIteratorResult => {
                    let has_word = !op.word_operands().is_empty();
                    let word = if has_word { word!() } else { 0 };
                    // SAFETY: as above.
                    check!(unsafe { self.delegation_op(op, frame, [a, b, c], word) });
                }
                Op::NewResources | Op::AddResource | Op::Dispose | Op::DisposeResult => {
                    let word = if op == Op::AddResource { word!() } else { 0 };
                    // SAFETY: as above.
                    check!(unsafe { self.resource_op(op, frame, [a, b], word) });
                }
                Op::DisposeNext => {
                    let target = word!();
                    // SAFETY: as above.
                    if check!(unsafe { self.dispose_next_op(frame, [a, b, c]) }) {
                        pc = target;
                    }
                }
                Op::AsyncIteratorValue => {
                    let target = word!();
                    // SAFETY: as above.
                    if check!(unsafe { self.delegation_op(op, frame, [a, b, c], 0) }) {
                        pc = target;
                    }
                }
                Op::ForInStart => set!(a, check!(self.key_iterator(get!(b)))),
                Op::ForInNext => {
                    let target = word!();
                    let iterator = get!(b).downcast().expect("the register holds an iterator");
                    match self.next_key(iterator) {
                        Some(key) => set!(a, key),
                        None => pc = target,
                    }
                }
                Op::DefineNamed => {
                    let name = word!();
                    let ic = &code.ics[word!() as usize];
                    let key = key_of(&code, name);
                    self.define_cached(object(get!(a)), key, get!(b), ic);
                }
                Op::DefineKeyed => {
                    let key = check!(self.to_property_key(get!(b)));
                    self.define(object(get!(a)), key, get!(c), Attributes::DEFAULT);
                }
                Op::DefineGetter | Op::DefineSetter => {
                    let key = check!(self.to_property_key(get!(b)));
                    let is_getter = op == Op::DefineGetter;
                    let enumerable = Attributes::ENUMERABLE;
                    self.define_accessor(object(get!(a)), key, get!(c), is_getter, enumerable);
                }
                Op::SetPrototype => {
                    let prototype = get!(b);
                    let target = prototype.downcast::<Object>();
                    if target.is_some() || prototype.is_null() {
                        self.set_prototype(object(get!(a)), target);
                    }
                }
                Op::NameFunction => {
                    let prefix = match word!() {
                        1 => "get ",
                        2 => "set ",
                        _ => "",
                    };
                    let name = check!(self.function_name(prefix, get!(b)));
                    object(get!(a)).set_function_name(name);
                }

                Op::CheckInitialized => {
                    let name = word!();
                    if get!(a).is_empty() {
                        check!(Err(self.throw_uninitialized(&code, name)));
                    }
                }
                Op::ThrowUninitialized => {
                    let name = word!();
                    check!(Err(self.throw_uninitialized(&code, name)));
                }
                Op::ThrowConstAssign => {
                    let name = word!();
                    check!(Err(self.throw_const_assign(&code, name)));
                }

                Op::ThrowInvalidTarget => {
                    let message = "cannot assign to the result of a call";
                    check!(Err(self.throw(ErrorKind::ReferenceError, message)));
                }

                Op::Add => arithmetic!(i32::checked_add, |x: f64, y: f64| x + y),
                Op::Sub => arithmetic!(i32::checked_sub, |x: f64, y: f64| x - y),
                Op::Mul => {
                    // A zero may have to be -0, which the f64 path gets right.
                    let int = |x: i32, y: i32| x.checked_mul(y).filter(|&product| product != 0);
                    arithmetic!(int, |x: f64, y: f64| x * y);
                }
                Op::Div => arithmetic!(|_: i32, _: i32| None::<i32>, |x: f64, y: f64| x / y),
                Op::Rem => {
                    let int = |x: i32, y: i32| (x >= 0 && y > 0).then(|| x % y);
                    arithmetic!(int, |x: f64, y: f64| x % y);
                }
                Op::BitAnd => bitwise!(|x: i32, y: i32| x & y),
                Op::BitOr => bitwise!(|x: i32, y: i32| x | y),
                Op::BitXor => bitwise!(|x: i32, y: i32| x ^ y),
                Op::Shl => bitwise!(|x: i32, y: i32| x.wrapping_shl(y as u32)),
                Op::Shr => bitwise!(|x: i32, y: i32| x.wrapping_shr(y as u32)),
                Op::Lt => compare!(i32::lt, f64::lt),
                Op::LtEq => compare!(i32::le, f64::le),
                Op::Gt => compare!(i32::gt, f64::gt),
                Op::GtEq => compare!(i32::ge, f64::ge),
                Op::StrictEq => {
                    pc += 1;
                    set!(a, Value::from_bool(strict_equals(get!(b), get!(c))));
                }
                Op::StrictNotEq => {
                    pc += 1;
                    set!(a, Value::from_bool(!strict_equals(get!(b), get!(c))));
                }
                Op::UShr | Op::Exp | Op::Eq | Op::NotEq | Op::In | Op::Instanceof => {
                    pc += 1;
                    let (x, y) = (get!(b), get!(c));
                    set!(a, check!(self.binary(op, x, y)));
                }

                Op::Increment | Op::Decrement => {
                    pc += 1;
                    let delta = if op == Op::Increment { 1 } else { -1 };
                    let value = get!(b);
                    let result = match value.as_i32().and_then(|int| int.checked_add(delta)) {
                        Some(int) => Value::from_i32(int),
                        None => check!(self.unary(op, value)),
                    };
                    set!(a, result);
                }
                Op::ToNumber | Op::ToNumeric => {
                    pc += 1;
                    let value = get!(b);
                    let result = if value.is_number() {
                        value
                    } else {
                        check!(self.unary(op, value))
                    };
                    set!(a, result);
                }
                Op::Negate | Op::BitNot => {
                    pc += 1;
                    let value = get!(b);
                    set!(a, check!(self.unary(op, value)));
                }
                Op::Not => set!(a, Value::from_bool(!to_boolean(get!(b)))),
                Op::Typeof => set!(a, self.type_of(get!(b))),

                Op::Jump | Op::Loop => {
                    if op == Op::Loop {
                        check!(self.check_interrupt());
                    }
                    // SAFETY: as for `word!`, which would also advance `pc`.
                    pc = unsafe { *words.add(pc as usize) };
                    if op == Op::Loop && JIT {
                        if machine_code.is_null() {
                            self.heat_up::<JIT>(&code);
                            machine_code = self.machine_code::<JIT>(&code);
                        } else {
                            // SAFETY: `frame` is the top of the stack and belongs to `code`.
                            pc = unsafe { self.run_loop(code, frame, start, pc) };
                            follow_machine_code!();
                            if pc == THROWN {
                                thrown = true;
                                // SAFETY: the frame is on the stack.
                                pc = unsafe { frame.saved_pc() };
                            }
                        }
                    }
                }
                Op::JumpIfTrue => {
                    let target = word!();
                    if to_boolean(get!(a)) {
                        pc = target;
                    }
                }
                Op::JumpIfFalse => {
                    let target = word!();
                    if !to_boolean(get!(a)) {
                        pc = target;
                    }
                }
                Op::JumpIfNullish => {
                    let target = word!();
                    if is_nullish(get!(a)) {
                        pc = target;
                    }
                }
                Op::JumpIfNotNullish => {
                    let target = word!();
                    if !is_nullish(get!(a)) {
                        pc = target;
                    }
                }
                Op::JumpIfNotUndefined => {
                    let target = word!();
                    if !get!(a).is_undefined() {
                        pc = target;
                    }
                }
                Op::Call => {
                    let count = word!();
                    let ic = word!();
                    if JIT {
                        code.call_ics[ic as usize].record(get!(b));
                    }
                    // SAFETY: `verify` checked that the registers exist. Nothing
                    // writes to them while `args` is in use, as every frame that
                    // the callee creates comes after this one.
                    let args = unsafe { frame.slice(c, count) };
                    call!(get!(b), Value::UNDEFINED, args);
                }
                Op::CallMethod => {
                    let count = word!();
                    let ic = word!();
                    if JIT {
                        code.call_ics[ic as usize].record(get!(b));
                    }
                    // SAFETY: as for `Call`. `this` and the arguments follow each
                    // other.
                    let registers = unsafe { frame.slice(c, count + 1) };
                    call!(get!(b), registers[0], &registers[1..]);
                }
                Op::New | Op::NewSpread | Op::SuperCall | Op::SuperCallSpread => {
                    let has_spread = matches!(op, Op::NewSpread | Op::SuperCallSpread);
                    let count = if has_spread { 0 } else { word!() };
                    let ic = word!();
                    if JIT && !has_spread {
                        code.call_ics[ic as usize].record(get!(b));
                    }
                    let callee = get!(b);
                    // For `super()`, the arguments come after `new.target`.
                    let (new_target, first) = match op {
                        Op::SuperCall | Op::SuperCallSpread => (get!(c), c + 1),
                        _ => (callee, c),
                    };
                    let (array, elements);
                    let args = if has_spread {
                        // As for `CallSpread`.
                        array = object(get!(first));
                        elements = array.elements.borrow();
                        elements.dense_values()
                    } else {
                        // SAFETY: as for `Call`.
                        unsafe { frame.slice(first, count) }
                    };
                    let class = callee.downcast::<Object>();
                    match class.as_ref().map(|class| &class.kind) {
                        Some(ObjectKind::Function(function))
                            if function.code.is_constructor()
                                && function.code.realm == self.realm.id =>
                        {
                            let class = class.expect("just matched");
                            let this = check!(self.new_instance(class, new_target));
                            if JIT
                                && !has_spread
                                && let Some(new_target) = new_target.downcast()
                            {
                                self.record_class(new_target, &code.call_ics[ic as usize]);
                            }
                            enter!(Call {
                                function: class,
                                code: function.code,
                                this,
                                args,
                                new_target,
                            });
                        }
                        _ => set!(a, check!(self.construct_with(callee, args, new_target))),
                    }
                }
                Op::CallSpread => {
                    pc += 1;
                    // Only this register refers to the array, so nothing changes
                    // it during the call.
                    let array = object(get!(c + 1));
                    let args = array.elements.borrow();
                    call!(get!(b), get!(c), args.dense_values());
                }
                Op::Throw => {
                    let value = get!(a);
                    check!(Err(self.throw_value(value)));
                }
                Op::Return => return_!(get!(a)),
                Op::ReturnUndefined => return_!(Value::UNDEFINED),
            }
        }
    }

    /// Runs one of the instructions for iterators, patterns and spread. `word` is
    /// the word after the registers, if the instruction has one.
    ///
    /// # Safety
    ///
    /// `frame` must be on the stack, and the operands must be from an instruction
    /// of its code.
    #[inline(never)]
    unsafe fn iteration_op(
        &mut self,
        op: Op,
        frame: Frame,
        [a, b, c]: [u32; 3],
        word: u32,
    ) -> Result<(), Throw> {
        // SAFETY: `CodeBlock::verify` checked the registers, including the three
        // that belong to an iterator.
        let get = |register| unsafe { frame.get(register) };
        // SAFETY: as above.
        let set = |register, value| unsafe { frame.set(register, value) };
        let iterator = |first| Iterator {
            object: get(first),
            next: get(first + 1),
        };
        match op {
            Op::CreateRest => {
                // SAFETY: `frame` is on the stack.
                let count = unsafe { frame.argument_count() };
                let rest = self.new_array(0);
                for index in word..count {
                    // SAFETY: `index` is in bounds, and code with a rest parameter
                    // counts as using `arguments`.
                    let value = unsafe { frame.argument(index) };
                    let key = PropertyKey::Index(index - word);
                    self.define(rest, key, value, Attributes::DEFAULT);
                }
                set(a, Value::from_cell(rest));
            }
            Op::Concat => {
                // SAFETY: `verify` checked that the registers exist.
                let strings = unsafe { frame.slice(b, word) };
                set(a, self.concat_strings(strings)?);
            }
            Op::LoadTemplateObject => {
                // SAFETY: `frame` is on the stack.
                let code = unsafe { frame.code() };
                set(a, self.template_object(&code.templates[word as usize]));
            }
            Op::ArrayPush => self.append_element(object(get(a)), Some(get(b)))?,
            Op::ArrayHole => self.append_element(object(get(a)), None)?,
            Op::ArraySpread => {
                let iterator = self.get_iterator(get(b))?;
                self.append_all(object(get(a)), iterator)?;
            }
            Op::CopyProperties => self.copy_properties(object(get(a)), get(b), &[])?,
            Op::CopyRest => {
                // SAFETY: `verify` checked that the registers exist, and getters
                // cannot change them.
                let keys = unsafe { frame.slice(c, word) };
                set(a, self.copy_rest(get(b), keys)?);
            }
            Op::GetIterator => {
                let iterator = self.get_iterator(get(b))?;
                set(a, iterator.object);
                set(a + 1, iterator.next);
                set(a + 2, Value::FALSE);
            }
            Op::IteratorStep => {
                let mut value = None;
                if get(b + 2) == Value::FALSE {
                    set(b + 2, Value::TRUE);
                    value = self.step(iterator(b))?;
                    set(b + 2, Value::from_bool(value.is_none()));
                }
                set(a, value.unwrap_or(Value::UNDEFINED));
            }
            Op::IteratorRest => {
                let rest = self.new_array(0);
                if get(b + 2) == Value::FALSE {
                    set(b + 2, Value::TRUE);
                    self.append_all(rest, iterator(b))?;
                }
                set(a, Value::from_cell(rest));
            }
            Op::IteratorClose | Op::IteratorAbandon => {
                if get(a + 2) == Value::FALSE {
                    set(a + 2, Value::TRUE);
                    if op == Op::IteratorClose {
                        self.close_iterator(get(a))?;
                    } else {
                        self.abandon_iterator(get(a))?;
                    }
                }
            }
            _ => unreachable!("{op:?} is not one of these"),
        }
        Ok(())
    }

    /// Calls what `eval` stands for.
    ///
    /// # Safety
    ///
    /// `frame` must be on the stack, and the operands must be from an instruction of its
    /// code.
    #[inline(never)]
    unsafe fn call_eval(
        &mut self,
        frame: Frame,
        [callee, env]: [u32; 2],
        count: u32,
        site: u32,
    ) -> Result<Value, Throw> {
        let first = callee + 2;
        // SAFETY: `CodeBlock::verify` checked the registers, including `this` and the
        // arguments.
        let env = unsafe { frame.get(env) };
        // SAFETY: the frame is on the stack.
        let code = unsafe { frame.code() };
        let (array, elements);
        let args = if count == u32::MAX {
            // As for `CallSpread`.
            // SAFETY: as above.
            array = object(unsafe { frame.get(first) });
            elements = array.elements.borrow();
            elements.dense_values()
        } else {
            // SAFETY: as above, and as for `Call`.
            unsafe { frame.slice(first, count) }
        };
        let argument = args.first().copied().unwrap_or(Value::UNDEFINED);
        let Some(text) = argument.downcast::<JsString>() else {
            return Ok(argument);
        };
        let site = &code.evals[site as usize];
        let function = self.compile_eval(text, site, optional_env(env))?;
        self.call(Value::from_cell(function), Value::UNDEFINED, &[])
    }

    fn type_of(&self, value: Value) -> Value {
        let names = &self.type_names;
        if value.is_number() {
            names.number
        } else if value.is_undefined() {
            names.undefined
        } else if value.is_null() {
            names.object
        } else if value.as_bool().is_some() {
            names.boolean
        } else if value.downcast::<JsString>().is_some() {
            names.string
        } else if value.downcast::<Object>().is_some_and(|o| o.is_callable()) {
            if is_html_dda(value) {
                return names.undefined;
            }
            names.function
        } else if value.downcast::<Symbol>().is_some() {
            names.symbol
        } else if value.downcast::<JsBigInt>().is_some() {
            names.bigint
        } else {
            names.object
        }
    }

    /// Reads the global variable that constant `name` of `code` refers to, if
    /// that takes more than loading its value.
    #[cold]
    fn read_global(&mut self, code: &Code, name: u32, is_typeof: bool) -> Result<Value, Throw> {
        let global = self.realm.globals.get(code.globals[name as usize]);
        if global.lexical.is_some() {
            return Err(self.throw_uninitialized(code, name));
        }
        let global = self.realm.global_object;
        match self.get_if_present(global, key_of(code, name), Value::from_cell(global))? {
            Some(value) => Ok(value),
            None if is_typeof => Ok(Value::UNDEFINED),
            None => Err(self.throw_undefined_global(code, name)),
        }
    }

    /// Assigns the global variable that constant `name` of `code` refers to.
    fn write_global(
        &mut self,
        code: &Code,
        name: u32,
        value: Value,
        strict: bool,
    ) -> Result<(), Throw> {
        let global = self.realm.globals.get_mut(code.globals[name as usize]);
        if let Some(lexical) = &mut global.lexical {
            if lexical.value.is_empty() {
                return Err(self.throw_uninitialized(code, name));
            }
            if lexical.is_const {
                return Err(self.throw_const_assign(code, name));
            }
            lexical.value = value;
            return Ok(());
        }
        let is_plain = |attributes: Attributes| {
            attributes.has(Attributes::WRITABLE) && !attributes.has(Attributes::ACCESSOR)
        };
        if let Some(slot) = &mut global.property
            && is_plain(slot.attributes)
        {
            slot.value = value;
            return Ok(());
        }
        let key = key_of(code, name);
        if strict && !self.has_property(self.realm.global_object, key)? {
            return Err(self.throw_undefined_global(code, name));
        }
        let global = Value::from_cell(self.realm.global_object);
        self.set_value(global, key, value, strict)
    }

    /// <https://tc39.es/ecma262/#sec-arguments-exotic-objects>
    ///
    /// # Safety
    ///
    /// `frame` must be on the stack, and its parameters must be unchanged.
    unsafe fn create_arguments(&mut self, frame: Frame, env: Value) -> Gc<Object> {
        // SAFETY: the frame is on the stack.
        let (code, callee, count) =
            unsafe { (frame.code(), frame.callee(), frame.argument_count()) };
        let mapped = MappedArguments {
            env: env.downcast(),
            slots: RefCell::new(
                code.mapped_params
                    .iter()
                    .take(count as usize)
                    .map(|slot| slot.map(|slot| (slot, Attributes::DEFAULT)))
                    .collect(),
            ),
        };
        let structure = self.root_structure(Some(self.realm.object_prototype));
        let arguments = self.alloc(Object::new(structure, ObjectKind::Arguments(mapped)));
        for index in 0..count {
            // The mapped ones have their value in the environment already.
            if code
                .mapped_params
                .get(index as usize)
                .copied()
                .flatten()
                .is_none()
            {
                // SAFETY: `index` is in bounds, and only code that uses
                // `arguments` gets here.
                let value = unsafe { frame.argument(index) };
                let key = PropertyKey::Index(index);
                self.define(arguments, key, value, Attributes::DEFAULT);
            }
        }
        let length = Value::from_f64(f64::from(count));
        self.define(arguments, self.names.length, length, Attributes::HIDDEN);
        let iterator = self.symbols.iterator;
        self.define(
            arguments,
            iterator,
            self.realm.array_values,
            Attributes::HIDDEN,
        );
        let key = self.names.callee;
        if code.strict || !code.has_simple_params {
            let thrower = self.realm.throw_type_error;
            let (get, set) = (thrower, thrower);
            let accessor = Value::from_cell(self.alloc(Accessor { get, set }));
            self.define(arguments, key, accessor, Attributes::ACCESSOR);
        } else {
            let callee = Value::from_cell(callee);
            self.define(arguments, key, callee, Attributes::HIDDEN);
        }
        arguments
    }

    /// Adds a getter or setter, keeping the other one if the property has it already.
    /// `attributes` is `ENUMERABLE` or nothing.
    pub(crate) fn define_accessor(
        &mut self,
        object: Gc<Object>,
        key: PropertyKey,
        function: Value,
        is_getter: bool,
        attributes: Attributes,
    ) {
        let old = self.own_property(object, key);
        let value = self.with_accessor(old, function, is_getter);
        let attributes = attributes | Attributes::ACCESSOR | Attributes::CONFIGURABLE;
        self.define(object, key, value, attributes);
    }

    /// Creates an accessor from a getter or setter and the other one from `old`.
    pub(crate) fn with_accessor(
        &mut self,
        old: Option<Slot>,
        function: Value,
        is_getter: bool,
    ) -> Value {
        let old = old.filter(|slot| slot.attributes.has(Attributes::ACCESSOR));
        let (mut get, mut set) = old.map_or((Value::UNDEFINED, Value::UNDEFINED), |slot| {
            let old = accessor(slot.value);
            (old.get, old.set)
        });
        *(if is_getter { &mut get } else { &mut set }) = function;
        Value::from_cell(self.alloc(Accessor { get, set }))
    }

    /// <https://tc39.es/ecma262/#sec-setfunctionname>
    pub(crate) fn function_name(&mut self, prefix: &str, key: Value) -> Result<Value, Throw> {
        let mut name: Vec<u16> = prefix.encode_utf16().collect();
        if let Some(symbol) = key.downcast::<Symbol>() {
            if let Some(description) = symbol.description {
                name.push(u16::from(b'['));
                name.extend_from_slice(description.units());
                name.push(u16::from(b']'));
            }
        } else {
            self.append_string(key, &mut name)?;
        }
        Ok(self.new_string(name))
    }

    // Errors

    /// Throws for `undefined` and `null`. Comes before converting a key, which
    /// can run JS.
    fn check_has_properties(&mut self, base: Value, action: &str) -> Result<(), Throw> {
        if !base.is_undefined() && !base.is_null() {
            return Ok(());
        }
        let message = format!("cannot {action} properties of {base:?}");
        Err(self.throw(ErrorKind::TypeError, message))
    }

    /// Finds the handler for the pending exception, starting at `frame`. Returns
    /// it with its frame and the exception, or `None` if native code has to deal
    /// with the exception first.
    #[cold]
    fn unwind(&mut self, frame: Frame) -> Option<(Frame, Handler, Value)> {
        let Some(Pending::Exception(exception, _)) = self.pending else {
            return None;
        };
        let mut frame = frame;
        loop {
            // SAFETY: the frame and its callers are on the stack.
            let (code, pc) = unsafe { (frame.code(), frame.saved_pc()) };
            let covers = |handler: &&Handler| (handler.start..handler.end).contains(&pc);
            if let Some(handler) = code.handlers.iter().find(covers) {
                self.pending = None;
                return Some((frame, *handler, exception));
            }
            // SAFETY: as above.
            unsafe {
                frame.return_to()?;
                frame = frame.caller()?;
            }
        }
    }

    #[cold]
    fn throw_undefined_global(&mut self, code: &Code, name: u32) -> Throw {
        let message = format!("`{}` is not defined", name_of(code, name));
        self.throw(ErrorKind::ReferenceError, message)
    }

    #[cold]
    fn throw_uninitialized(&mut self, code: &Code, name: u32) -> Throw {
        let name = name_of(code, name);
        let message = if name == "this" {
            "call `super()` before using `this`".to_owned()
        } else {
            format!("cannot use `{name}` before its declaration")
        };
        self.throw(ErrorKind::ReferenceError, message)
    }

    #[cold]
    fn throw_const_assign(&mut self, code: &Code, name: u32) -> Throw {
        let message = format!("cannot assign to constant `{}`", name_of(code, name));
        self.throw(ErrorKind::TypeError, message)
    }

    #[cold]
    pub(crate) fn throw_stack_overflow(&mut self) -> Throw {
        self.throw(ErrorKind::RangeError, "maximum call stack size exceeded")
    }

    #[cold]
    pub(crate) fn throw_not_callable(&mut self, callee: Value) -> Throw {
        let message = format!("{} is not a function", describe(callee));
        self.throw(ErrorKind::TypeError, message)
    }

    #[cold]
    pub(crate) fn throw_not_constructor(&mut self, callee: Value) -> Throw {
        let message = format!("{} is not a constructor", describe(callee));
        self.throw(ErrorKind::TypeError, message)
    }
}

/// Describes a value for an error message, without running any JS.
pub(crate) fn describe(value: Value) -> String {
    if let Some(object) = value.downcast::<Object>() {
        match object.function_name() {
            Some(name) if !name.is_empty() => format!("`{name}`"),
            Some(_) => "the function".to_owned(),
            None => "an object".to_owned(),
        }
    } else if let Some(symbol) = value.downcast::<Symbol>() {
        String::from_utf16_lossy(&symbol.descriptive_string())
    } else if let Some(bigint) = value.downcast::<JsBigInt>() {
        format!("{}n", bigint.0)
    } else if value.is_cell() {
        "a string".to_owned()
    } else if let Some(n) = value.as_f64() {
        number_to_string(n)
    } else {
        format!("{value:?}")
    }
}

/// Reads the opcode from the low byte of `word`.
#[inline(always)]
fn decode_op(word: u32) -> Op {
    // SAFETY: `Op` is a `u8`, and `CodeBlock::verify` checked that every opcode
    // in the code exists.
    unsafe { std::mem::transmute::<u8, Op>(word as u8) }
}

fn name_of(code: &Code, constant: u32) -> String {
    let name = code.constants[constant as usize].downcast::<JsString>();
    name.expect("names are strings").to_string_lossy()
}

/// Returns the array index that `key` stands for, if it is an int32.
#[inline(always)]
fn index_of(key: Value) -> Option<u32> {
    u32::try_from(key.as_i32()?).ok()
}

/// How many rounds a loop runs in baseline code before it gets optimized.
pub(crate) const ROUNDS_BEFORE_OPTIMIZING: u32 = 1000;
/// How many calls are worth as much as a round of a loop. In programs that do not run for long,
/// compiling functions earlier takes more time than it saves.
const CALLS_PER_ROUND: u32 = 10;
/// How many wrong guesses about a loop are fine, and for how many versions of it.
const MAX_FAILURES: u32 = 50;
const MAX_VERSIONS: usize = 4;

fn jit_request<'a>(code: &'a Code, ics: &'a [usize], rounds: u32) -> Request<'a> {
    let counters = code.jit.loop_counters.get_or_init(|| {
        let counter = Cell::new(rounds);
        vec![counter; code.words.len()].into()
    });
    Request {
        words: &code.words,
        constants: &code.constants,
        ics,
        globals: &code.globals,
        loop_counters: counters.as_ptr().expose_provenance(),
        helpers: &HELPERS,
        strict: code.strict,
        call_ics: code.call_ics.as_ptr().expose_provenance(),
        keys: code.keys.as_ptr().expose_provenance(),
        handlers: &code.handlers,
        closures: code.functions.as_ptr().expose_provenance(),
        call_counter: if can_be_unit(code) && code.kind.is_some() {
            code.jit.call_counter.as_ptr().expose_provenance()
        } else {
            0
        },
        used_params: if code.uses_arguments { code.params } else { 0 },
    }
}

fn ic_addresses(code: &Code) -> Vec<usize> {
    let ics = code.ics.iter();
    ics.map(|ic| (&raw const *ic).expose_provenance()).collect()
}

#[cold]
#[inline(never)]
fn compile_machine_code(code: &Code, compiler: Compiler, rounds: u32) {
    code.jit
        .call_counter
        .set(rounds.saturating_mul(CALLS_PER_ROUND));
    let compiled = (compiler.compile)(&jit_request(code, &ic_addresses(code), rounds));
    // Only this function sets it.
    let _ = code.jit.code.set(compiled);
    if let Some(Some(compiled)) = code.jit.code.get() {
        let entries = compiled.entries.iter().copied().map(Cell::new);
        let table = code.jit.entry_table.get_or_init(|| entries.collect());
        code.jit.entries.set(table.as_ptr().cast());
        if !code.uses_arguments {
            code.jit.direct.set(compiled.entries[0]);
        }
    }
}

/// Only functions with less code become a part of a loop, at most this many of them, and
/// with at most this many calls inside of each other. Each takes two entries of a `CallPath`.
const MAX_INLINED_WORDS: usize = 120;
const MAX_INLINED: usize = 16;
const MAX_INLINED_DEPTH: usize = 3 * 2;

/// A function for [`LoopFunction`].
struct FunctionInLoop {
    code: Gc<Code>,
    ics: Vec<usize>,
    calls: Vec<(u32, LoopCallee)>,
    properties: Vec<(u32, Property)>,
    path: CallPath,
}

/// Whether the optimizing compiler can work on parts of the function other than loops.
fn can_be_unit(code: &Code) -> bool {
    code.realm == 0 && code.flow == Flow::Normal && !code.uses_arguments && code.evals.is_empty()
}

/// Returns the positions of the instructions that can come after `start`, without those of
/// handlers.
fn positions_after(code: &Code, start: u32) -> Vec<u32> {
    let mut seen = vec![false; code.words.len()];
    let mut open = vec![start];
    while let Some(position) = open.pop() {
        let Some(i) = Instruction::decode(&code.words, position) else {
            continue;
        };
        if std::mem::replace(&mut seen[position as usize], true) {
            continue;
        }
        for (kind, word) in i.op.word_operands().iter().zip(i.words) {
            if *kind == Operand::Target {
                open.push(word);
            }
        }
        if !matches!(
            i.op,
            Op::Jump | Op::Loop | Op::Return | Op::ReturnUndefined | Op::Throw
        ) {
            open.push(i.end);
        }
    }
    let positions = (0..).zip(seen).filter(|(_, seen)| *seen);
    positions.map(|(position, _)| position).collect()
}

/// Collects the function at the top of optimized code, and those that it calls and that are
/// small enough. Adds the cells that the results refer to.
fn functions_in(
    code: Gc<Code>,
    positions: &[u32],
    prototype_epoch: u32,
    cells: &mut Vec<AnyGc>,
) -> Vec<FunctionInLoop> {
    let new = |code: Gc<Code>, path| FunctionInLoop {
        code,
        ics: ic_addresses(&code),
        calls: Vec::new(),
        properties: Vec::new(),
        path,
    };
    // Adds what a call leads to, and returns the index.
    let add = |functions: &mut Vec<FunctionInLoop>,
               caller: usize,
               position: u32,
               callee: Gc<Code>,
               cells: &mut Vec<AnyGc>| {
        let mut path = functions[caller].path.clone();
        // Several functions can be called from the same place.
        path.extend([position, AnyGc::from(callee).addr() as u32]);
        functions.push(new(callee, path));
        cells.push(callee.into());
        functions.len() - 1
    };
    let mut functions = vec![new(code, Vec::new())];
    let mut index = 0;
    while index < functions.len() {
        let caller = functions[index].code;
        let decode = |offset| Instruction::decode(&caller.words, offset);
        let all: Vec<_> = if index == 0 {
            positions.iter().copied().filter_map(decode).collect()
        } else {
            std::iter::successors(decode(0), |previous| decode(previous.end)).collect()
        };
        for i in all {
            if matches!(i.op, Op::GetNamed | Op::SetNamed | Op::DefineNamed) {
                let guess = caller.ics[i.words[1] as usize].guess(prototype_epoch, cells);
                functions[index].properties.push((i.offset, guess));
            }
            if !matches!(i.op, Op::Call | Op::CallMethod | Op::New | Op::SuperCall) {
                continue;
            }
            let ic = &caller.call_ics[i.words[1] as usize];
            let depth = functions[index].path.len();
            let fits = |functions: &Vec<FunctionInLoop>, callee: &Code| {
                !code.uses_arguments
                    && depth < MAX_INLINED_DEPTH
                    && functions.len() <= MAX_INLINED
                    && can_be_inlined(callee)
            };
            let callee = match ic.callee() {
                Callee::Unknown => LoopCallee::Unknown,
                Callee::Native(function) if matches!(i.op, Op::Call | Op::CallMethod) => {
                    let intrinsic = function.and_then(|function| match &function.kind {
                        ObjectKind::Native(native) => Some((function, native.intrinsic.get()?)),
                        _ => None,
                    });
                    intrinsic.map_or(LoopCallee::Native, |(function, intrinsic)| {
                        cells.push(function.into());
                        LoopCallee::Intrinsic {
                            function: Value::from_cell(function).to_bits(),
                            intrinsic,
                        }
                    })
                }
                Callee::Function(callee) => {
                    let constructs = matches!(i.op, Op::New | Op::SuperCall);
                    let class = constructs.then(|| guess_class(ic, cells));
                    let can_construct = !constructs || callee.is_constructor();
                    if class == Some(None) || !can_construct || !fits(&functions, &callee) {
                        if !constructs && !callee.uses_arguments {
                            cells.push(callee.into());
                            let callee = LoopCallee::Other(OtherFunction {
                                code: Value::from_cell(callee).to_bits(),
                                params: callee.params,
                                registers: callee.registers,
                            });
                            functions[index].calls.push((i.offset, callee));
                        }
                        continue;
                    }
                    let index = add(&mut functions, index, i.offset, callee, cells);
                    match class.flatten() {
                        Some(class) => LoopCallee::Class {
                            index,
                            class: Class {
                                creates_this: creates_this(&callee),
                                ..class
                            },
                        },
                        None => LoopCallee::Function(index),
                    }
                }
                Callee::Several if matches!(i.op, Op::Call | Op::CallMethod) => {
                    let codes: Vec<_> = ic.codes().collect();
                    if !codes.iter().all(|code| fits(&functions, code)) {
                        continue;
                    }
                    let mut indices = [None; CallIc::CODES];
                    for (place, code) in indices.iter_mut().zip(codes) {
                        *place = Some(add(&mut functions, index, i.offset, code, cells));
                    }
                    LoopCallee::Several(indices)
                }
                _ => continue,
            };
            functions[index].calls.push((i.offset, callee));
        }
        index += 1;
    }
    functions
}

fn guess_class(ic: &CallIc, cells: &mut Vec<AnyGc>) -> Option<Class> {
    let (structure, slot, prototype) = ic.class()?;
    let instances = prototype.structure_for_children.get()?;
    cells.extend::<[AnyGc; 3]>([structure.into(), prototype.into(), instances.into()]);
    Some(Class {
        structure: AnyGc::from(structure).addr() as u64,
        slot: slot as u32,
        prototype: Value::from_cell(prototype).to_bits(),
        instances: AnyGc::from(instances).addr() as u64,
        creates_this: true,
    })
}

/// Whether `new` accepts the function and gives it a new object.
fn creates_this(code: &Code) -> bool {
    code.is_constructor() && code.kind != Some(FunctionKind::DerivedConstructor)
}

fn can_be_inlined(code: &Code) -> bool {
    code.realm == 0
        && code.flow == Flow::Normal
        && !code.uses_arguments
        && code.handlers.is_empty()
        && code.evals.is_empty()
        && code.words.len() <= MAX_INLINED_WORDS
}

impl Vm {
    /// Creates a function that closes over an environment.
    pub(crate) fn new_function(
        &mut self,
        code: Gc<Code>,
        env: Option<Gc<Environment>>,
    ) -> Gc<Object> {
        let prototype = match code.flow {
            Flow::Normal => self.realm.function_prototype,
            Flow::Generator => self.proto(Proto::GeneratorFunction),
            Flow::Async => self.proto(Proto::AsyncFunction),
            Flow::AsyncGenerator => self.proto(Proto::AsyncGeneratorFunction),
        };
        let structure = self.root_structure(Some(prototype));
        let function = ObjectKind::Function(Function::new(code, env));
        self.alloc(Object::new(structure, function))
    }

    /// Runs optimized code for a loop that is about to start another round, if the loop is
    /// busy enough. Returns where to go on.
    ///
    /// # Safety
    ///
    /// `frame` must be the top of the stack and belong to `code`. `end` must be the position
    /// of a `Loop` that leads to `start`.
    #[inline(never)]
    unsafe fn run_loop(&mut self, code: Gc<Code>, frame: Frame, end: u32, start: u32) -> u32 {
        let counters = code.jit.loop_counters.get();
        let counter = &counters.expect("the function is compiled")[end as usize];
        if counter.get() > 0 {
            counter.set(counter.get() - 1);
            return start;
        }
        // Once a loop took more than code for loops can do, it stays that way.
        if code
            .jit
            .units
            .borrow()
            .iter()
            .any(|unit| unit.start == start)
        {
            // SAFETY: as the caller promises.
            return match unsafe { self.unit(code, frame, start) } {
                // SAFETY: the address is from this code.
                Some(address) => unsafe { self.run_machine_code(&code, frame, address) },
                None => {
                    counter.set(u32::MAX);
                    start
                }
            };
        }
        // SAFETY: as the caller promises.
        let registers = unsafe { frame.slice(0, code.registers) };
        let fits = |state: &LoopState| {
            let kinds = state.kinds.iter().zip(registers);
            { kinds }.all(|(kind, value)| kind.join(Kind::of(*value)) == *kind)
        };
        let loops = code.jit.loops.borrow();
        let versions = || loops.iter().filter(|(at, _)| *at == end);
        // The latest one knows most.
        let found = loops
            .iter()
            .rev()
            .find(|(at, state)| *at == end && fits(state));
        let found = found.map(|(_, state)| state.clone());
        let count = versions().count();
        let failures: u32 = versions().map(|(_, state)| state.failures.get()).sum();
        // A new version also has to work for what the earlier ones were made for.
        let mut kinds: Box<[_]> = registers.iter().map(|value| Kind::of(*value)).collect();
        let mut failed = Vec::new();
        for (_, state) in versions() {
            failed.extend(state.failed.borrow().iter().cloned());
            for (kind, old) in kinds.iter_mut().zip(&state.kinds) {
                *kind = kind.join(*old);
            }
        }
        drop(loops);
        let give_up = || {
            // Baseline code goes on for a long time from here.
            counter.set(u32::MAX);
            start
        };
        if failures > MAX_FAILURES * MAX_VERSIONS as u32 {
            return give_up();
        }
        let found = found.filter(|state| state.failures.get() <= MAX_FAILURES);
        let state = match found {
            Some(state) => state,
            None if count >= MAX_VERSIONS => return give_up(),
            None => {
                let Some((compiler, _)) = self.jit_compiler else {
                    return give_up();
                };
                let object_structure = self.root_structure(Some(self.realm.object_prototype));
                let mut cells = vec![object_structure.into()];
                let epoch = self.prototype_epoch;
                let decode = |offset| Instruction::decode(&code.words, offset);
                let positions = std::iter::successors(decode(start), |i| decode(i.end));
                let positions = positions.map(|i| i.offset).take_while(|at| *at <= end);
                let positions: Vec<_> = positions.collect();
                let functions = functions_in(code, &positions, epoch, &mut cells);
                let failed = failed.iter().filter_map(|(path, failure)| {
                    let index = functions.iter().position(|f| f.path == *path)?;
                    Some((index, *failure))
                });
                let failed: Vec<_> = failed.collect();
                let compiled = (compiler.compile_loop)(&LoopRequest {
                    functions: &loop_functions(&functions, self.jit_rounds),
                    start,
                    end,
                    kinds: &kinds,
                    failed: &failed,
                    object_structure: AnyGc::from(object_structure).addr() as u64,
                    array_iterator_next: self.realm.array_iterator_next.to_bits(),
                    give_up_at: self.jit_give_up_at,
                    unit: None,
                });
                if let Some(at) = &mut self.jit_give_up_at {
                    *at += 1;
                }
                if self.logs_jit {
                    let name = &code.name;
                    let result = compiled.as_ref().map_or("failed", |_| "optimized");
                    eprintln!("loop at {start} to {end} in {name:?}, version {count}: {result}");
                }
                let Some(compiled) = compiled else {
                    // SAFETY: as the caller promises.
                    return match unsafe { self.compile_unit(code, frame, start) } {
                        // SAFETY: the address is from this code.
                        Some(address) => unsafe { self.run_machine_code(&code, frame, address) },
                        None => give_up(),
                    };
                };
                let state = Rc::new(LoopState {
                    kinds,
                    code: compiled,
                    cells: cells.into(),
                    paths: functions.into_iter().map(|f| f.path).collect(),
                    failures: Cell::new(0),
                    failed: RefCell::default(),
                });
                code.jit.loops.borrow_mut().push((end, state.clone()));
                state
            }
        };
        if !self.stack.has_room(frame, state.code.words) {
            return start;
        }
        // SAFETY: the JIT put a function of this type there, and the kinds were checked. It
        // only touches the registers of the frame and what comes after, where there is room,
        // and the cells that they lead to.
        let result = unsafe {
            let enter = std::mem::transmute::<usize, Enter>(state.code.enter);
            enter(frame.registers(), 0, &raw mut *self)
        };
        let exit = state.code.exits[result as usize];
        if let Some((function, failure)) = exit.failure {
            state.failures.set(state.failures.get() + 1);
            let failure = (state.paths[function].clone(), failure);
            let mut failed = state.failed.borrow_mut();
            if !failed.contains(&failure) {
                failed.push(failure);
            }
        }
        exit.position
    }
}

impl Vm {
    /// Returns the address of optimized code for a function that was just called.
    ///
    /// # Safety
    ///
    /// `frame` must be the top of the stack and belong to `code`.
    pub(crate) unsafe fn optimize_function(
        &mut self,
        code: Gc<Code>,
        frame: Frame,
    ) -> Option<usize> {
        // SAFETY: as the caller promises.
        let address = unsafe { self.unit(code, frame, 0) };
        if address.is_none() {
            code.jit.call_counter.set(u32::MAX);
        }
        address
    }

    /// Returns the address of the unit that starts at a position, or compiles one if there is
    /// none that works well.
    ///
    /// # Safety
    ///
    /// `frame` must be the top of the stack and belong to `code`, and be about to go on at
    /// `start`.
    unsafe fn unit(&mut self, code: Gc<Code>, frame: Frame, start: u32) -> Option<usize> {
        let units = code.jit.units.borrow();
        let found = units.iter().rev().find(|unit| unit.start == start);
        if let Some(unit) = found
            && unit.failures.get() <= MAX_FAILURES
        {
            return Some(unit.code.entries[0].1);
        }
        drop(units);
        // SAFETY: as the caller promises.
        unsafe { self.compile_unit(code, frame, start) }
    }

    /// # Safety
    ///
    /// As for [`Self::unit`].
    unsafe fn compile_unit(&mut self, code: Gc<Code>, frame: Frame, start: u32) -> Option<usize> {
        let (compiler, _) = self.jit_compiler?;
        if !can_be_unit(&code) {
            return None;
        }
        // SAFETY: as the caller promises.
        let registers = unsafe { frame.slice(0, code.registers) };
        let mut kinds: Box<[_]> = registers.iter().map(|value| Kind::of(*value)).collect();
        let mut failed = Vec::new();
        let mut count = 0;
        for unit in code.jit.units.borrow().iter() {
            if unit.start == start {
                count += 1;
                failed.extend(unit.failed.borrow().iter().cloned());
                for (kind, old) in kinds.iter_mut().zip(&*unit.kinds.borrow()) {
                    *kind = kind.join(*old);
                }
            }
        }
        if count >= MAX_VERSIONS {
            return None;
        }
        let object_structure = self.root_structure(Some(self.realm.object_prototype));
        let mut cells = vec![object_structure.into()];
        let positions = positions_after(&code, start);
        let functions = functions_in(code, &positions, self.prototype_epoch, &mut cells);
        let failed = failed.iter().filter_map(|(path, failure): &(CallPath, _)| {
            let index = functions.iter().position(|f| f.path == *path)?;
            Some((index, *failure))
        });
        let failed: Vec<_> = failed.collect();
        self.jit_last_unit += 1;
        let number = self.jit_last_unit;
        let start_time = std::time::Instant::now();
        let compiled = (compiler.compile_unit)(&LoopRequest {
            functions: &loop_functions(&functions, self.jit_rounds),
            start,
            end: u32::MAX,
            kinds: &kinds,
            failed: &failed,
            object_structure: AnyGc::from(object_structure).addr() as u64,
            array_iterator_next: self.realm.array_iterator_next.to_bits(),
            give_up_at: self.jit_give_up_at,
            unit: Some(Unit {
                positions: &positions,
                number,
            }),
        });
        if let Some(at) = &mut self.jit_give_up_at {
            *at += 1;
        }
        if self.logs_jit {
            let name = &code.name;
            let result = compiled.as_ref().map_or("failed", |_| "optimized");
            let time = start_time.elapsed();
            eprintln!("unit from {start} in {name:?}, version {count}: {result} in {time:?}");
        }
        let compiled = compiled?;
        code.jit.install(&compiled);
        let address = compiled.entries[0].1;
        code.jit.units.borrow_mut().push(Rc::new(UnitState {
            number,
            start,
            kinds: RefCell::new(kinds),
            code: compiled,
            cells: cells.into(),
            paths: functions.into_iter().map(|f| f.path).collect(),
            failures: Cell::new(0),
            failed: RefCell::default(),
        }));
        Some(address)
    }

    /// Remembers that the last unit that ran made a wrong guess.
    #[cold]
    fn unit_failed(&mut self, index: usize) {
        let mut frame = self.top_frame;
        // The function can be one that is a part of the unit.
        while let Some(current) = frame {
            // SAFETY: the frame and its callers are on the stack.
            let (code, caller) = unsafe { (current.code(), current.caller()) };
            let units = code.jit.units.borrow();
            let found = units
                .iter()
                .find(|unit| unit.number == self.jit_failed_unit);
            let Some(unit) = found.cloned() else {
                frame = caller;
                continue;
            };
            drop(units);
            let (function, failure) = unit.code.failures[index];
            if failure.position == Failure::ENTRY {
                // SAFETY: as above.
                let registers = unsafe { current.slice(0, code.registers) };
                for (kind, value) in unit.kinds.borrow_mut().iter_mut().zip(registers) {
                    *kind = kind.join(Kind::of(*value));
                }
            } else {
                let failure = (unit.paths[function].clone(), failure);
                let mut failed = unit.failed.borrow_mut();
                if !failed.contains(&failure) {
                    failed.push(failure);
                }
            }
            unit.failures.set(unit.failures.get() + 1);
            if self.logs_jit && unit.failures.get() == MAX_FAILURES + 1 {
                let (start, name) = (unit.start, &code.name);
                let i = Instruction::decode(&code.words, failure.position);
                let op = i.filter(|_| function == 0).map(|i| i.op);
                eprintln!("unit from {start} in {name:?} was wrong too often, last at {op:?}");
            }
            if unit.failures.get() == MAX_FAILURES + 1 {
                code.jit.uninstall(&unit.code);
                if unit.start == 0 {
                    // The next call gets another version.
                    code.jit.call_counter.set(0);
                }
            }
            return;
        }
        unreachable!("the unit belongs to a function that is running");
    }
}

fn loop_functions(functions: &[FunctionInLoop], rounds: u32) -> Vec<LoopFunction<'_>> {
    let parts = functions.iter().map(|function| LoopFunction {
        request: jit_request(&function.code, &function.ics, rounds),
        code: Value::from_cell(function.code).to_bits(),
        params: function.code.params,
        registers: function.code.registers,
        calls: &function.calls,
        properties: &function.properties,
    });
    parts.collect()
}

fn key_of(code: &Code, constant: u32) -> PropertyKey {
    code.keys[constant as usize].expect("the constant is a name")
}

/// For registers where the compiler put an object.
pub(crate) fn object(value: Value) -> Gc<Object> {
    value.downcast().expect("the register holds an object")
}

fn env(value: Value) -> Gc<Environment> {
    value.downcast().expect("the register holds an environment")
}

/// At the top level there is no environment, which is an empty register.
fn optional_env(value: Value) -> Option<Gc<Environment>> {
    (!value.is_empty()).then(|| env(value))
}

/// Returns the environment `hops` levels above the one the callee was created
/// in.
fn outer_env(frame: Frame, hops: u32) -> Gc<Environment> {
    // SAFETY: the interpreter passes the frame that is running.
    let mut env = unsafe { frame.callee() }.as_function().and_then(|f| f.env);
    for _ in 0..hops {
        env = env.and_then(|env| env.parent);
    }
    env.expect("the compiler counted the environments")
}
