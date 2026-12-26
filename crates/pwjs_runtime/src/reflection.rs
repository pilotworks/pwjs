//! `caller` and `arguments` of functions. They are not in the specification, but it leaves room
//! for them in sloppy functions, and old code uses them:
//! <https://github.com/claudepache/es-legacy-function-reflection>

use std::cell::RefCell;

use pwjs_bytecode::{Instruction, Op};
use pwjs_syntax::ast::{Flow, FunctionKind};

use crate::builtins::{Result, arg};
use crate::cells::Accessor;
use crate::code::Code;
use crate::error::ErrorKind;
use crate::object::{MappedArguments, Object, ObjectKind};
use crate::property::{Attributes, PropertyKey};
use crate::stack::Frame;
use crate::value::Value;
use crate::vm::Vm;

fn is_sloppy(code: &Code) -> bool {
    !code.strict && code.flow == Flow::Normal
}

impl Vm {
    pub(crate) fn install_reflection(&mut self) {
        let (get, set) = (self.realm.throw_type_error, self.realm.throw_type_error);
        for name in ["arguments", "caller"] {
            let key = self.key_from_str(name);
            let accessor = Value::from_cell(self.alloc(Accessor { get, set }));
            let attributes = Attributes::ACCESSOR | Attributes::CONFIGURABLE;
            self.define(self.realm.function_prototype, key, accessor, attributes);
        }
    }

    /// Reads a property whose getter is `%ThrowTypeError%`. The specification has nothing else
    /// for `caller` and `arguments`, not even two functions, so that a sloppy function has a
    /// value there is only known here.
    #[cold]
    pub(crate) fn read_restricted(&mut self, accessor: Value, receiver: Value) -> Result {
        for (name, read) in [
            ("arguments", arguments as fn(&mut Vm, Value) -> Result),
            ("caller", caller),
        ] {
            let key = self.key_from_str(name);
            let slot = self.own_property(self.realm.function_prototype, key);
            if slot.is_some_and(|slot| slot.value == accessor) {
                return read(self, receiver);
            }
        }
        self.call(self.realm.throw_type_error, receiver, &[])
    }

    /// Returns the innermost frame of a sloppy function, if it is running. Throws for other
    /// functions.
    fn running_frame(&mut self, function: Value) -> Result<Option<Frame>> {
        let object = function.downcast::<Object>();
        let code = object.and_then(|object| object.as_function().map(|f| f.code));
        let Some(_) =
            code.filter(|code| is_sloppy(code) && code.kind == Some(FunctionKind::Normal))
        else {
            let message = "`caller` and `arguments` of this function are not available";
            return Err(self.throw(ErrorKind::TypeError, message));
        };
        let mut frame = self.top_frame;
        while let Some(current) = frame {
            // SAFETY: the top frame and its callers are on the stack.
            unsafe {
                if Value::from_cell(current.callee()) == function {
                    break;
                }
                frame = current.caller();
            }
        }
        Ok(frame)
    }
}

/// Returns the function that called this one, unless that is strict or cannot be told.
fn caller(vm: &mut Vm, this: Value) -> Result {
    let Some(frame) = vm.running_frame(this)? else {
        return Ok(Value::NULL);
    };
    // SAFETY: the frame and its callers are on the stack.
    unsafe {
        if frame.return_to().is_none() {
            // Native code called it.
            return Ok(Value::NULL);
        }
        let mut frame = frame.caller();
        // Code in `eval` belongs to the function around it.
        while let Some(current) = frame.filter(|frame| frame.code().kind.is_none()) {
            frame = current.caller();
        }
        Ok(match frame {
            Some(frame) if is_sloppy(&frame.code()) => Value::from_cell(frame.callee()),
            _ => Value::NULL,
        })
    }
}

/// Returns a new object with the arguments of the innermost call.
fn arguments(vm: &mut Vm, this: Value) -> Result {
    let Some(frame) = vm.running_frame(this)? else {
        return Ok(Value::NULL);
    };
    let kind = ObjectKind::Arguments(MappedArguments {
        env: None,
        slots: RefCell::default(),
    });
    let structure = vm.root_structure(Some(vm.realm.object_prototype));
    let arguments = vm.alloc(Object::new(structure, kind));
    // SAFETY: the frame is on the stack.
    let (code, count) = unsafe { (frame.code(), frame.argument_count()) };
    // SAFETY: as above.
    let passed = unsafe { passed_arguments(frame) };
    for index in 0..count {
        let value = match passed {
            Some(passed) => arg(passed, index as usize),
            // SAFETY: a parameter has a register, and the others are only there for this code.
            None if index < code.params || code.uses_arguments => unsafe { frame.argument(index) },
            None => Value::UNDEFINED,
        };
        vm.define(
            arguments,
            PropertyKey::Index(index),
            value,
            Attributes::DEFAULT,
        );
    }
    let length = Value::from_f64(f64::from(count));
    let iterator = (vm.symbols.iterator, vm.realm.array_values);
    let callee = (vm.names.callee, this);
    for (key, value) in [(vm.names.length, length), iterator, callee] {
        vm.define(arguments, key, value, Attributes::HIDDEN);
    }
    Ok(Value::from_cell(arguments))
}

/// Finds the arguments in the registers of the caller, where they stay during the call.
/// Functions that do not use `arguments` have no copy of those without a parameter.
///
/// # Safety
///
/// The frame must be on the stack, and no JS function may run while the result is in use.
unsafe fn passed_arguments<'a>(frame: Frame) -> Option<&'a [Value]> {
    // SAFETY: as the caller promises. The registers are those of the instruction.
    unsafe {
        frame.return_to()?;
        let caller = frame.caller()?;
        if caller.only_passes_result(frame) {
            // The GC ignores what is in there.
            return None;
        }
        let call = Instruction::decode(&caller.code().words, caller.saved_pc())?;
        let first = u32::from(call.narrow[2]);
        let first = match call.op {
            Op::Call | Op::New => first,
            Op::CallMethod => first + 1,
            _ => return None,
        };
        let count = frame.argument_count();
        (call.words[0] == count).then(|| caller.slice(first, count))
    }
}
