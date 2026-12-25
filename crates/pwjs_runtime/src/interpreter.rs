//! The interpreter loop.

use pwjs_bytecode::Op;
use pwjs_gc::Gc;

use crate::cells::{Environment, Function, JsString, NativeFunction};
use crate::code::Code;
use crate::convert::to_boolean;
use crate::error::{ErrorKind, Throw};
use crate::globals::GlobalState;
use crate::operators::strict_equals;
use crate::stack::{Frame, ReturnTo};
use crate::value::Value;
use crate::vm::Vm;

impl Vm {
    /// Calls `function` without arguments and runs until it returns.
    ///
    /// Calls between JS functions push a frame and stay in this loop.
    pub(crate) fn execute(&mut self, function: Gc<Function>) -> Result<Value, Throw> {
        // SAFETY: nothing else is running, as native functions cannot call back.
        let first = unsafe { self.stack.push(self.stack.bottom(), function, &[], None) };
        let Some(mut frame) = first else {
            return Err(self.throw_stack_overflow());
        };
        let mut code = function.code;
        let mut words = code.words.as_ptr();
        // The next word to read.
        let mut pc: u32 = 0;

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

        loop {
            let start = pc;
            let first = word!();
            let mut op = decode_op(first);
            let (mut a, mut b, mut c) = (first >> 8 & 0xFF, first >> 16 & 0xFF, first >> 24);
            if op == Op::Wide {
                op = decode_op(a);
                let second = word!();
                (a, b, c) = (first >> 16, second & 0xFFFF, second >> 16);
            }

            // Unwraps a result, or leaves with the position of the instruction.
            macro_rules! check {
                ($result:expr) => {
                    match $result {
                        Ok(value) => value,
                        Err(Throw) => return Err(self.locate_error(&code, start)),
                    }
                };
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
                    let value = $value;
                    // SAFETY: `frame` is on the stack.
                    let Some(to) = (unsafe { frame.return_to() }) else {
                        return Ok(value);
                    };
                    frame = to.frame;
                    // SAFETY: the caller is still on the stack below.
                    code = unsafe { frame.code() };
                    words = code.words.as_ptr();
                    pc = to.pc;
                    set!(to.dst, value);
                }};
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
                    let callee = unsafe { frame.callee() };
                    set!(a, callee.env.map_or(Value::EMPTY, Value::from_cell));
                }

                Op::NewClosure => {
                    let index = word!();
                    let env = optional_env(get!(b));
                    let code = code.functions[index as usize];
                    let function = self.alloc(Function { code, env });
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

                Op::GetGlobal => {
                    let name = word!();
                    pc += 1;
                    let global = self.globals.get(code.globals[name as usize]);
                    if global.state == GlobalState::Missing || global.value.is_empty() {
                        check!(Err(self.throw_unreadable_global(&code, name)));
                    } else {
                        set!(a, global.value);
                    }
                }
                Op::GetGlobalForTypeof => {
                    let name = word!();
                    pc += 1;
                    // A missing one has the value `undefined`.
                    let value = self.globals.get(code.globals[name as usize]).value;
                    if value.is_empty() {
                        check!(Err(self.throw_unreadable_global(&code, name)));
                    }
                    set!(a, value);
                }
                Op::SetGlobal => {
                    let name = word!();
                    pc += 1;
                    let value = get!(a);
                    check!(self.set_global_variable(&code, name, value));
                }
                Op::InitGlobal => {
                    let name = word!();
                    let global = self.globals.get_mut(code.globals[name as usize]);
                    global.value = get!(a);
                }
                Op::DeleteGlobal => {
                    let name = word!();
                    let deleted = self.globals.delete(code.globals[name as usize]);
                    set!(a, Value::from_bool(deleted));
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
                    // SAFETY: as for `word!`, which would also advance `pc`.
                    pc = unsafe { *words.add(pc as usize) };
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
                Op::Call => {
                    let count = word!();
                    pc += 1;
                    let callee = get!(b);
                    // SAFETY: `verify` checked that the registers exist. Nothing
                    // writes to them while `args` is in use: `push` writes to
                    // the new frame, and native functions cannot reach them.
                    let args = unsafe { frame.slice(c, count) };
                    if let Some(function) = callee.downcast::<Function>() {
                        let dst = a;
                        let return_to = ReturnTo { frame, pc, dst };
                        // SAFETY: `frame` is the top of the stack.
                        let pushed = unsafe {
                            self.stack
                                .push(frame.end(), function, args, Some(return_to))
                        };
                        let Some(pushed) = pushed else {
                            check!(Err(self.throw_stack_overflow()))
                        };
                        frame = pushed;
                        code = function.code;
                        words = code.words.as_ptr();
                        pc = 0;
                    } else if let Some(function) = callee.downcast::<NativeFunction>() {
                        set!(a, (function.call)(args));
                    } else {
                        check!(Err(self.throw_not_callable(callee)));
                    }
                }
                Op::Return => return_!(get!(a)),
                Op::ReturnUndefined => return_!(Value::UNDEFINED),
            }
        }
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
        } else {
            names.function
        }
    }

    /// Assigns the global variable that constant `name` of `code` refers to.
    fn set_global_variable(&mut self, code: &Code, name: u32, value: Value) -> Result<(), Throw> {
        let global = self.globals.get_mut(code.globals[name as usize]);
        match global.state {
            GlobalState::Missing => {
                if code.strict {
                    return Err(self.throw_unreadable_global(code, name));
                }
                global.state = GlobalState::Property {
                    writable: true,
                    deletable: true,
                };
            }
            GlobalState::Let | GlobalState::Const if global.value.is_empty() => {
                return Err(self.throw_unreadable_global(code, name));
            }
            GlobalState::Const => return Err(self.throw_const_assign(code, name)),
            GlobalState::Property {
                writable: false, ..
            } => {
                if code.strict {
                    let message = format!("cannot assign to read-only `{}`", name_of(code, name));
                    return Err(self.throw(ErrorKind::TypeError, message));
                }
                return Ok(());
            }
            GlobalState::Let | GlobalState::Property { .. } => {}
        }
        global.value = value;
        Ok(())
    }

    // Errors

    /// Adds the position of the instruction at `pc` to the current error.
    #[cold]
    fn locate_error(&mut self, code: &Code, pc: u32) -> Throw {
        if let Some(error) = &mut self.error {
            error.position = code.position(pc);
        }
        Throw
    }

    /// For a global variable that is missing or uninitialized.
    #[cold]
    fn throw_unreadable_global(&mut self, code: &Code, name: u32) -> Throw {
        let global = self.globals.get(code.globals[name as usize]);
        if global.state != GlobalState::Missing {
            return self.throw_uninitialized(code, name);
        }
        let message = format!("`{}` is not defined", name_of(code, name));
        self.throw(ErrorKind::ReferenceError, message)
    }

    #[cold]
    fn throw_uninitialized(&mut self, code: &Code, name: u32) -> Throw {
        let message = format!(
            "cannot use `{}` before its declaration",
            name_of(code, name)
        );
        self.throw(ErrorKind::ReferenceError, message)
    }

    #[cold]
    fn throw_const_assign(&mut self, code: &Code, name: u32) -> Throw {
        let message = format!("cannot assign to constant `{}`", name_of(code, name));
        self.throw(ErrorKind::TypeError, message)
    }

    #[cold]
    fn throw_stack_overflow(&mut self) -> Throw {
        self.throw(ErrorKind::RangeError, "maximum call stack size exceeded")
    }

    #[cold]
    fn throw_not_callable(&mut self, callee: Value) -> Throw {
        let mut text = Vec::new();
        let message = match self.append_string(callee, &mut text) {
            Ok(()) if callee.is_cell() => "a string is not a function".to_owned(),
            _ => format!("{} is not a function", String::from_utf16_lossy(&text)),
        };
        self.throw(ErrorKind::TypeError, message)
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
    let mut env = unsafe { frame.callee() }.env;
    for _ in 0..hops {
        env = env.and_then(|env| env.parent);
    }
    env.expect("the compiler counted the environments")
}
