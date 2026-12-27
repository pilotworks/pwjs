//! The baseline compiler, which translates each instruction on its own. See
//! `pwjs_runtime::jit` for how its code works together with the interpreter.

use pwjs_bytecode::{Instruction, Op};
use pwjs_runtime::Value;
use pwjs_runtime::jit::{CallKind, CallResult, CompiledCode, Helpers, Request, THROWN};

use crate::arm64::{Assembler, Cond, Float, Label, Reg, SP, ZERO};
use crate::memory::CodeMemory;
use crate::objects;

/// The registers of the frame.
const FRAME: Reg = Reg(19);
/// The upper bits of an int32.
const INT32: Reg = Reg(20);
/// What gets added to the bits of a double.
const DOUBLE: Reg = Reg(21);
/// The bits that no pointer to a cell has.
pub(crate) const NOT_CELL: Reg = Reg(22);
pub(crate) const VM: Reg = Reg(23);

const INT32_TAG: u64 = 0xFFFE << 48;
const DOUBLE_OFFSET: u64 = 1 << 49;

/// How many instructions in a row are worth leaving the interpreter for.
const MIN_RUN: usize = 3;
/// Where the callee is, in words below the registers of a frame.
pub(crate) const CALLEE: usize = 4;
pub(crate) const ARGUMENT_COUNT: usize = 1;
pub(crate) const NEW_TARGET: usize = 2;
pub(crate) const THIS: usize = 3;
pub(crate) const CODE: usize = 5;
pub(crate) const RETURN: usize = 6;
pub(crate) const CALLER: usize = 7;
pub(crate) const SAVED_PC: usize = 8;
pub(crate) const HEADER_WORDS: usize = 8;

/// How many bytes of the native stack the code for functions and units has for itself. They
/// jump to each other, so all have the same. Only units use it.
pub(crate) const STACK: usize = 832;

/// Calls with more arguments than this always use the helper.
const MAX_DIRECT_ARGUMENTS: u32 = 6;

struct Compiler<'a> {
    asm: Assembler,
    request: &'a Request<'a>,
    /// Where the code of each instruction starts.
    labels: Vec<Option<Label>>,
    /// Exits to the interpreter, by the position they return.
    exits: Vec<(Label, u32)>,
    /// Returns the value in register 0 to the caller. Register 10 has the position.
    return_: Label,
    /// Leads to the interpreter with the position in register 10.
    leave: Label,
    thrown: Label,
}

/// Returns `None` if there is nothing in the function that machine code would speed up.
pub fn compile(request: &Request<'_>) -> Option<CompiledCode> {
    let decode = |offset| Instruction::decode(request.words, offset);
    let instructions = std::iter::successors(decode(0), |previous| decode(previous.end));
    let instructions: Vec<_> = instructions.collect();
    let mut asm = Assembler::default();
    let mut c = Compiler {
        return_: asm.label(),
        leave: asm.label(),
        thrown: asm.label(),
        asm,
        request,
        labels: vec![None; request.words.len() + 1],
        exits: Vec::new(),
    };
    c.prologue();
    for instruction in &instructions {
        c.labels[instruction.offset as usize] = Some(c.asm.label());
    }
    let mut starts = vec![None; request.words.len()];
    let entry = c.asm.position();
    c.count_call();
    let mut run = 0;
    let mut follows_call = false;
    for instruction in &instructions {
        let label = c.labels[instruction.offset as usize].expect("just created");
        c.asm.bind(label);
        let start = c.asm.position();
        if c.instruction(instruction) {
            // Functions return here, so this entry stays.
            run = if follows_call { MIN_RUN } else { run + 1 };
            follows_call = is_call(instruction.op);
            starts[instruction.offset as usize] = Some(start);
            continue;
        }
        c.exit_now(instruction.offset);
        follows_call = false;
        // Entering just before this is not worth it.
        forget_short_run(&instructions, instruction.offset, run, &mut starts);
        run = 0;
    }
    if starts.iter().all(Option::is_none) {
        return None;
    }
    if starts[0].is_some() {
        starts[0] = Some(entry);
    }
    for (label, position) in std::mem::take(&mut c.exits) {
        c.asm.bind(label);
        c.exit_now(position);
    }
    c.return_and_leave();
    let memory = CodeMemory::new(&c.asm.finish()?)?;
    let address = |start: Option<usize>| start.map_or(0, |start| memory.address(start).addr());
    let entries = starts.into_iter().map(address).collect();
    Some(CompiledCode {
        enter: memory.address(0).addr(),
        entries,
        memory: Box::new(memory),
    })
}

fn is_call(op: Op) -> bool {
    matches!(op, Op::Call | Op::CallMethod | Op::New)
}

/// Removes the entries to the last `run` instructions before `end` if those are few.
fn forget_short_run(
    instructions: &[Instruction],
    end: u32,
    run: usize,
    starts: &mut [Option<usize>],
) {
    let at = instructions.partition_point(|instruction| instruction.offset < end);
    for instruction in &instructions[at - run.min(MIN_RUN - 1)..at] {
        if instruction.op != Op::Loop {
            starts[instruction.offset as usize] = None;
        }
    }
}

const fn register(index: u16) -> usize {
    index as usize * 8
}

impl Compiler<'_> {
    /// Saves the registers that belong to the caller, loads the constants, and jumps to the
    /// address in the second argument.
    fn prologue(&mut self) {
        self.asm.save_all_registers();
        self.asm.sub_imm(SP, SP, STACK as u32);
        self.asm.mov(FRAME, Reg(0));
        self.asm.mov(VM, Reg(2));
        self.asm.mov_imm(INT32, INT32_TAG);
        self.asm.mov_imm(DOUBLE, DOUBLE_OFFSET);
        self.asm.mov_imm(NOT_CELL, INT32_TAG | 2);
        self.asm.jump_to(Reg(1));
    }

    /// Counts down until it is time to look for better code.
    fn count_call(&mut self) {
        if self.request.call_counter == 0 {
            return;
        }
        let (body, optimize) = (self.asm.label(), self.asm.label());
        self.asm.mov_imm(Reg(9), self.request.call_counter as u64);
        self.asm.load32(Reg(10), Reg(9), 0);
        self.asm.cmp(Reg(10), ZERO);
        self.asm.jump_if(Cond::Eq, optimize);
        self.asm.sub_imm(Reg(10), Reg(10), 1);
        self.asm.store32(Reg(10), Reg(9), 0);
        self.asm.jump(body);
        self.asm.bind(optimize);
        self.asm.mov(Reg(0), VM);
        self.asm.mov(Reg(1), FRAME);
        self.call(self.request.helpers.optimize as usize);
        self.asm.cmp(Reg(0), ZERO);
        self.asm.jump_if(Cond::Eq, body);
        self.asm.jump_to(Reg(0));
        self.asm.bind(body);
    }

    fn exit_now(&mut self, position: u32) {
        self.asm.mov_imm(Reg(10), position.into());
        let leave = self.leave;
        self.asm.jump(leave);
    }

    /// Returns a label that leads to the interpreter, for this instruction.
    fn exit(&mut self, instruction: &Instruction) -> Label {
        let label = self.asm.label();
        self.exits.push((label, instruction.offset));
        label
    }

    fn get(&mut self, dst: Reg, index: u16) {
        self.asm.load(dst, FRAME, register(index));
    }

    fn set(&mut self, index: u16, src: Reg) {
        self.asm.store(src, FRAME, register(index));
    }

    fn set_value(&mut self, index: u16, value: Value) {
        self.asm.mov_imm(Reg(9), value.to_bits());
        self.set(index, Reg(9));
    }

    fn call(&mut self, function: usize) {
        self.asm.mov_imm(Reg(16), function as u64);
        self.asm.call(Reg(16));
    }

    fn target(&self, position: u32) -> Label {
        self.labels[position as usize].expect("jumps lead to instructions")
    }

    /// Jumps if one of the two is not an int32.
    fn unless_int32(&mut self, a: Reg, b: Reg, label: Label) {
        self.asm.and(Reg(11), a, b);
        self.asm.cmp(Reg(11), INT32);
        self.asm.jump_if(Cond::Lo, label);
    }

    /// Converts a number to a float, or jumps if it is something else.
    fn unbox_float(&mut self, dst: Float, src: Reg, otherwise: Label) {
        let (int, done) = (self.asm.label(), self.asm.label());
        self.asm.cmp(src, INT32);
        self.asm.jump_if(Cond::Hs, int);
        self.asm.cmp(src, DOUBLE);
        self.asm.jump_if(Cond::Lo, otherwise);
        self.asm.sub(Reg(12), src, DOUBLE);
        self.asm.to_float_bits(dst, Reg(12));
        self.asm.jump(done);
        self.asm.bind(int);
        self.asm.int32_to_float(dst, src);
        self.asm.bind(done);
    }

    /// Stores a float, as an int32 if it is one.
    fn set_float(&mut self, index: u16, src: Float) {
        let (float, done) = (self.asm.label(), self.asm.label());
        let (bits, int, back) = (Reg(12), Reg(13), Reg(14));
        self.asm.from_float_bits(bits, src);
        self.asm.float_to_int32(int, src);
        self.asm.int32_to_float(Float(2), int);
        self.asm.from_float_bits(back, Float(2));
        // Comparing bits keeps -0 a double. The processor only creates the usual NaN.
        self.asm.cmp(bits, back);
        self.asm.jump_if(Cond::Ne, float);
        self.asm.or(Reg(9), int, INT32);
        self.asm.jump(done);
        self.asm.bind(float);
        self.asm.add(Reg(9), bits, DOUBLE);
        self.asm.bind(done);
        self.set(index, Reg(9));
    }

    /// Returns whether it could translate the instruction.
    fn instruction(&mut self, i: &Instruction) -> bool {
        let [a, b, c] = i.narrow;
        let word = i.words[0];
        let helpers = self.request.helpers;
        match i.op {
            Op::Move => {
                self.get(Reg(9), b);
                self.set(a, Reg(9));
            }
            Op::LoadConst => self.set_value(a, self.request.constants[word as usize]),
            Op::LoadInt => self.set_value(a, Value::from_i32(word as i32)),
            Op::LoadUndefined => self.set_value(a, Value::UNDEFINED),
            Op::LoadNull => self.set_value(a, Value::NULL),
            Op::LoadTrue => self.set_value(a, Value::TRUE),
            Op::LoadFalse => self.set_value(a, Value::FALSE),
            Op::LoadEmpty => self.set_value(a, Value::EMPTY),
            Op::Add | Op::Sub | Op::Mul | Op::Div => self.arithmetic(i),
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr => {
                let exit = self.exit(i);
                let (x, y) = (Reg(9), Reg(10));
                self.get(x, b);
                self.get(y, c);
                self.unless_int32(x, y, exit);
                match i.op {
                    Op::BitAnd => self.asm.and32(x, x, y),
                    Op::BitOr => self.asm.or32(x, x, y),
                    Op::BitXor => self.asm.xor32(x, x, y),
                    Op::Shl => self.asm.shl32(x, x, y),
                    _ => self.asm.shr32(x, x, y),
                }
                self.asm.or(x, x, INT32);
                self.set(a, x);
            }
            Op::Increment | Op::Decrement => {
                let exit = self.exit(i);
                let (x, one) = (Reg(9), Reg(10));
                self.get(x, b);
                self.asm.mov_imm(one, 1);
                self.asm.cmp(x, INT32);
                self.asm.jump_if(Cond::Lo, exit);
                if i.op == Op::Increment {
                    self.asm.adds32(x, x, one);
                } else {
                    self.asm.subs32(x, x, one);
                }
                self.asm.jump_if(Cond::Vs, exit);
                self.asm.or(x, x, INT32);
                self.set(a, x);
            }
            Op::ToNumber | Op::ToNumeric => {
                let exit = self.exit(i);
                self.get(Reg(9), b);
                self.asm.cmp(Reg(9), DOUBLE);
                self.asm.jump_if(Cond::Lo, exit);
                self.set(a, Reg(9));
            }
            Op::Lt | Op::LtEq | Op::Gt | Op::GtEq => self.compare(i),
            Op::StrictEq | Op::StrictNotEq => {
                self.get(Reg(0), b);
                self.get(Reg(1), c);
                self.call(helpers.strict_equals as usize);
                self.set_bool(a, i.op == Op::StrictNotEq);
            }
            Op::Not => {
                self.get(Reg(0), b);
                self.call(helpers.is_true as usize);
                self.set_bool(a, true);
            }
            Op::Jump => {
                let target = self.target(word);
                self.asm.jump(target);
            }
            Op::Loop => {
                // At 0, the interpreter looks for better code.
                let exit = self.exit(i);
                let target = self.target(word);
                self.check_interrupt(exit);
                let counter = self.request.loop_counters + i.offset as usize * 4;
                self.asm.mov_imm(Reg(9), counter as u64);
                self.asm.load32(Reg(10), Reg(9), 0);
                self.asm.cmp(Reg(10), ZERO);
                self.asm.jump_if(Cond::Eq, exit);
                self.asm.mov_imm(Reg(11), 1);
                self.asm.sub(Reg(10), Reg(10), Reg(11));
                self.asm.store32(Reg(10), Reg(9), 0);
                self.asm.jump(target);
            }
            Op::JumpIfTrue | Op::JumpIfFalse => {
                let target = self.target(word);
                let (yes, no) = (self.asm.label(), self.asm.label());
                let (on_true, on_false) = if i.op == Op::JumpIfTrue {
                    (target, no)
                } else {
                    (no, target)
                };
                self.get(Reg(0), a);
                self.compare_constant(Reg(0), Value::TRUE);
                self.asm.jump_if(Cond::Eq, on_true);
                self.compare_constant(Reg(0), Value::FALSE);
                self.asm.jump_if(Cond::Eq, on_false);
                self.call(helpers.is_true as usize);
                self.asm.cmp(Reg(0), ZERO);
                self.asm.jump_if(Cond::Ne, on_true);
                self.asm.jump(on_false);
                self.asm.bind(yes);
                self.asm.bind(no);
            }
            Op::JumpIfNullish | Op::JumpIfNotNullish => {
                let target = self.target(word);
                let next = self.asm.label();
                let (is_nullish, otherwise) = if i.op == Op::JumpIfNullish {
                    (target, next)
                } else {
                    (next, target)
                };
                self.get(Reg(0), a);
                self.compare_constant(Reg(0), Value::UNDEFINED);
                self.asm.jump_if(Cond::Eq, is_nullish);
                self.compare_constant(Reg(0), Value::NULL);
                self.asm.jump_if(Cond::Eq, is_nullish);
                self.asm.jump(otherwise);
                self.asm.bind(next);
            }
            Op::JumpIfNotUndefined => {
                let target = self.target(word);
                self.get(Reg(0), a);
                self.compare_constant(Reg(0), Value::UNDEFINED);
                self.asm.jump_if(Cond::Ne, target);
            }
            Op::CheckInitialized => {
                let exit = self.exit(i);
                self.get(Reg(0), a);
                self.asm.cmp(Reg(0), ZERO);
                self.asm.jump_if(Cond::Eq, exit);
            }
            Op::GetEnv => {
                self.get(Reg(9), b);
                self.asm.load(Reg(9), Reg(9), helpers.environment_slots);
                self.asm.load(Reg(9), Reg(9), register(c));
                self.set(a, Reg(9));
            }
            Op::SetEnv => {
                let exit = self.exit(i);
                self.get(Reg(9), a);
                self.get(Reg(10), c);
                self.check_dirty(Reg(9), helpers.environment_dirty, exit);
                self.asm.load(Reg(9), Reg(9), helpers.environment_slots);
                self.asm.store(Reg(10), Reg(9), register(b));
            }
            Op::GetOuter => {
                self.asm.load_below(Reg(0), FRAME, CALLEE);
                self.asm.mov_imm(Reg(1), b.into());
                self.asm.mov_imm(Reg(2), c.into());
                self.call(helpers.get_outer as usize);
                self.set(a, Reg(0));
            }
            Op::SetOuter => {
                self.asm.load_below(Reg(0), FRAME, CALLEE);
                self.asm.mov_imm(Reg(1), a.into());
                self.asm.mov_imm(Reg(2), b.into());
                self.get(Reg(3), c);
                self.call(helpers.set_outer as usize);
            }
            Op::GetGlobal => {
                let exit = self.exit(i);
                self.asm.mov(Reg(0), VM);
                let index = self.request.globals[word as usize];
                self.asm.mov_imm(Reg(1), index.into());
                self.call(helpers.get_global as usize);
                self.set_unless_empty(a, exit);
            }
            Op::SetGlobal => {
                let exit = self.exit(i);
                self.asm.mov(Reg(0), VM);
                let index = self.request.globals[word as usize];
                self.asm.mov_imm(Reg(1), index.into());
                self.get(Reg(2), a);
                self.call(helpers.set_global as usize);
                self.asm.cmp(Reg(0), ZERO);
                self.asm.jump_if(Cond::Eq, exit);
            }
            Op::GetKeyed => {
                let exit = self.exit(i);
                self.get(Reg(0), b);
                self.get(Reg(1), c);
                self.call(helpers.get_element as usize);
                self.set_unless_empty(a, exit);
            }
            Op::SetKeyed => {
                let exit = self.exit(i);
                self.asm.mov(Reg(0), VM);
                self.get(Reg(1), a);
                self.get(Reg(2), b);
                self.get(Reg(3), c);
                self.call(helpers.set_element as usize);
                self.asm.cmp(Reg(0), ZERO);
                self.asm.jump_if(Cond::Eq, exit);
            }
            Op::GetNamed | Op::SetNamed => self.named(i),
            Op::Call => self.call_function(i, CallKind::Function),
            Op::CallMethod => self.call_function(i, CallKind::Method),
            Op::New => self.call_function(i, CallKind::Construct),
            Op::Return | Op::ReturnUndefined => {
                if i.op == Op::Return {
                    self.get(Reg(0), a);
                } else {
                    self.asm.mov_imm(Reg(0), Value::UNDEFINED.to_bits());
                }
                self.asm.mov_imm(Reg(10), i.offset.into());
                let return_ = self.return_;
                self.asm.jump(return_);
            }
            Op::LoadThis => {
                self.asm.load_below(Reg(0), FRAME, THIS);
                if !self.request.strict {
                    let exit = self.exit(i);
                    self.unless_object(Reg(0), exit);
                }
                self.set(a, Reg(0));
            }
            Op::NewObject => {
                let (slow, done) = (self.asm.label(), self.asm.label());
                objects::new_object(&mut self.asm, helpers, slow);
                self.asm.jump(done);
                self.asm.bind(slow);
                self.asm.mov(Reg(0), VM);
                self.call(helpers.new_object as usize);
                self.asm.bind(done);
                self.set(a, Reg(0));
            }
            Op::DefineNamed => {
                let (slow, done) = (self.asm.label(), self.asm.label());
                let ic = self.request.ics[i.words[1] as usize];
                let key = self.request.keys + word as usize * helpers.key_size;
                self.get(Reg(0), a);
                self.asm.mov_imm(Reg(1), ic as u64);
                self.get(Reg(15), b);
                objects::add_property(&mut self.asm, helpers, false, slow);
                self.asm.jump(done);
                self.asm.bind(slow);
                self.asm.mov(Reg(0), VM);
                self.get(Reg(1), a);
                self.asm.mov(Reg(2), Reg(15));
                self.asm.mov_imm(Reg(3), ic as u64);
                self.asm.mov_imm(Reg(4), key as u64);
                self.call(helpers.define_named as usize);
                self.asm.bind(done);
            }
            Op::LoadCallee => {
                self.asm.load_below(Reg(0), FRAME, CALLEE);
                self.set(a, Reg(0));
            }
            Op::NewArray => {
                self.asm.mov(Reg(0), VM);
                self.asm.mov_imm(Reg(1), word.into());
                self.call(helpers.new_array as usize);
                self.set(a, Reg(0));
            }
            Op::DefineElement => {
                self.asm.mov(Reg(0), VM);
                self.get(Reg(1), a);
                self.get(Reg(2), b);
                self.asm.mov_imm(Reg(3), word.into());
                self.call(helpers.define_element as usize);
            }
            Op::ArrayPush | Op::ArrayHole => {
                let exit = self.exit(i);
                self.asm.mov(Reg(0), VM);
                self.get(Reg(1), a);
                if i.op == Op::ArrayPush {
                    self.get(Reg(2), b);
                } else {
                    self.asm.mov_imm(Reg(2), Value::EMPTY.to_bits());
                }
                self.call(helpers.append_element as usize);
                self.asm.cmp(Reg(0), ZERO);
                self.asm.jump_if(Cond::Eq, exit);
            }
            Op::NewClosure => {
                let code = self.request.closures + word as usize * size_of::<usize>();
                self.asm.mov(Reg(0), VM);
                self.get(Reg(1), b);
                self.asm.mov_imm(Reg(2), code as u64);
                self.call(helpers.new_closure as usize);
                self.set(a, Reg(0));
            }
            Op::CopyEnv => {
                self.asm.mov(Reg(0), VM);
                self.get(Reg(1), b);
                self.call(helpers.copy_environment as usize);
                self.set(a, Reg(0));
            }
            Op::IteratorNext => {
                let exit = self.exit(i);
                let target = self.target(word);
                let next = self.asm.label();
                self.asm.mov(Reg(0), VM);
                self.get(Reg(1), b);
                self.get(Reg(2), b + 1);
                self.call(helpers.step_array as usize);
                self.asm.cmp(Reg(0), ZERO);
                self.asm.jump_if(Cond::Eq, exit);
                self.asm.cmp(Reg(1), ZERO);
                self.asm.jump_if(Cond::Ne, next);
                self.set_value(b + 2, Value::TRUE);
                self.asm.jump(target);
                self.asm.bind(next);
                self.set(a, Reg(1));
                self.set_value(b + 2, Value::FALSE);
            }
            Op::CheckConstructs => {
                let exit = self.exit(i);
                self.asm.load_below(Reg(9), FRAME, NEW_TARGET);
                self.compare_constant(Reg(9), Value::UNDEFINED);
                self.asm.jump_if(Cond::Eq, exit);
            }
            Op::NewEnv => {
                self.asm.mov(Reg(0), VM);
                self.get(Reg(1), b);
                self.asm.mov_imm(Reg(2), word.into());
                self.call(helpers.new_environment as usize);
                self.set(a, Reg(0));
            }
            Op::LoadOuterEnv => {
                self.asm.load_below(Reg(0), FRAME, CALLEE);
                self.asm.mov_imm(Reg(1), 0);
                self.call(helpers.outer_environment as usize);
                self.set(a, Reg(0));
            }
            _ => return false,
        }
        true
    }

    /// The write barrier: leaves the first change since a collection to the interpreter.
    fn check_dirty(&mut self, cell: Reg, offset: usize, exit: Label) {
        self.asm.load8(Reg(12), cell, offset);
        self.asm.cmp(Reg(12), ZERO);
        self.asm.jump_if(Cond::Eq, exit);
    }

    fn unless_object(&mut self, value: Reg, otherwise: Label) {
        objects::unless_object(&mut self.asm, self.request.helpers, value, otherwise);
    }

    fn call_function(&mut self, i: &Instruction, kind: CallKind) {
        let exit = self.exit(i);
        let thrown = self.thrown;
        let [a, b, c] = i.narrow;
        let helpers = self.request.helpers;
        let ic = self.request.call_ics + i.words[1] as usize * helpers.call_ic_size;
        if kind != CallKind::Construct && i.words[0] <= MAX_DIRECT_ARGUMENTS {
            let slow = self.asm.label();
            self.call_directly(i, kind, ic, slow);
            self.asm.bind(slow);
        }
        self.asm.mov(Reg(0), VM);
        self.asm.mov(Reg(1), FRAME);
        self.get(Reg(2), b);
        self.asm.mov_imm(Reg(3), c.into());
        self.asm
            .mov_imm(Reg(4), u64::from(i.words[0]) | (kind as u64) << 32);
        self.asm
            .mov_imm(Reg(5), u64::from(i.offset) | u64::from(i.end) << 32);
        self.asm.mov_imm(Reg(6), a.into());
        self.asm.mov_imm(Reg(7), ic as u64);
        self.call(helpers.call as usize);
        let returned = self.asm.label();
        for (address, label) in [
            (CallResult::EXIT, exit),
            (CallResult::DONE, returned),
            (CallResult::THROWN, thrown),
        ] {
            self.asm.mov_imm(Reg(9), address as u64);
            self.asm.cmp(Reg(0), Reg(9));
            self.asm.jump_if(Cond::Eq, label);
        }
        self.asm.mov(FRAME, Reg(1));
        self.asm.jump_to(Reg(0));
        self.asm.bind(returned);
        self.set(a, Reg(1));
    }

    /// Jumps if the script has to stop. Uses register 9.
    fn check_interrupt(&mut self, exit: Label) {
        objects::check_interrupt(&mut self.asm, self.request.helpers, exit);
    }

    /// Creates the frame like `Stack::push`, if the callee is a function with machine code and
    /// has at least as many parameters as there are arguments.
    fn call_directly(&mut self, i: &Instruction, kind: CallKind, ic: usize, slow: Label) {
        let helpers = self.request.helpers;
        let [a, b, c] = i.narrow;
        let count = i.words[0];
        let (callee, code, address, registers) = (Reg(2), Reg(3), Reg(4), Reg(5));
        let (header, frame, end, scratch) = (Reg(7), Reg(8), Reg(13), Reg(9));
        self.check_interrupt(slow);
        // The optimizing compiler needs to know what the call leads to.
        self.asm.mov_imm(scratch, ic as u64);
        self.asm.load8(scratch, scratch, helpers.call_ic_is_known);
        self.asm.cmp(scratch, ZERO);
        self.asm.jump_if(Cond::Eq, slow);
        self.get(callee, b);
        self.unless_object(callee, slow);
        self.asm.load8(scratch, callee, helpers.object_tag);
        self.asm.mov_imm(Reg(12), helpers.function_tag.into());
        self.asm.cmp(scratch, Reg(12));
        self.asm.jump_if(Cond::Ne, slow);
        self.asm.load(code, callee, helpers.function_code);
        self.asm.load(address, code, helpers.code_direct);
        self.asm.cmp(address, ZERO);
        self.asm.jump_if(Cond::Eq, slow);
        self.asm.load32(scratch, code, helpers.code_params);
        self.asm.mov_imm(Reg(12), count.into());
        self.asm.cmp(scratch, Reg(12));
        self.asm.jump_if(Cond::Lo, slow);
        self.asm.load32(registers, code, helpers.code_registers);
        self.asm.load(header, VM, helpers.vm_stack_top);
        self.asm.add_imm(frame, header, HEADER_WORDS as u32 * 8);
        self.asm.add_scaled(end, frame, registers);
        self.asm.load(scratch, VM, helpers.vm_stack_end);
        self.asm.cmp(scratch, end);
        self.asm.jump_if(Cond::Lo, slow);

        let word = |below: usize| (HEADER_WORDS - below) * 8;
        self.asm.mov_imm(scratch, count.into());
        self.asm.store(scratch, header, word(ARGUMENT_COUNT));
        self.asm.mov_imm(Reg(12), Value::UNDEFINED.to_bits());
        self.asm.store(Reg(12), header, word(NEW_TARGET));
        let first = if kind == CallKind::Method {
            self.get(scratch, c);
            self.asm.store(scratch, header, word(THIS));
            c + 1
        } else {
            self.asm.store(Reg(12), header, word(THIS));
            c
        };
        self.asm.store(callee, header, word(CALLEE));
        self.asm.store(code, header, word(CODE));
        self.asm
            .mov_imm(scratch, u64::from(i.end) | u64::from(a) << 32);
        self.asm.store(scratch, header, word(RETURN));
        self.asm.store(FRAME, header, word(CALLER));
        self.asm.store(ZERO, header, word(SAVED_PC));
        self.asm.mov_imm(scratch, i.offset.into());
        self.asm.store_below(scratch, FRAME, SAVED_PC);
        for index in 0..count as u16 {
            self.get(scratch, first + index);
            self.asm.store(scratch, frame, register(index));
        }
        let (fill, filled) = (self.asm.label(), self.asm.label());
        self.asm.add_imm(scratch, frame, count * 8);
        self.asm.bind(fill);
        self.asm.cmp(scratch, end);
        self.asm.jump_if(Cond::Hs, filled);
        self.asm.store(Reg(12), scratch, 0);
        self.asm.add_imm(scratch, scratch, 8);
        self.asm.jump(fill);
        self.asm.bind(filled);
        self.asm.store(end, VM, helpers.vm_stack_top);
        self.asm.store(frame, VM, helpers.vm_top_frame);
        self.asm.mov(FRAME, frame);
        self.asm.jump_to(address);
    }

    /// The code that all functions end with.
    fn return_and_leave(&mut self) {
        let (return_, leave, thrown) = (self.return_, self.leave, self.thrown);
        self.asm.bind(return_);
        return_to_caller(&mut self.asm, self.request.helpers, leave, leave);
        self.asm.bind(thrown);
        self.asm.mov_imm(Reg(10), THROWN.into());
        self.asm.bind(leave);
        leave_with_position(&mut self.asm);
    }

    fn compare_constant(&mut self, a: Reg, value: Value) {
        compare_constant(&mut self.asm, a, value);
    }

    /// Stores the result of a helper, which is 0 or 1.
    fn set_bool(&mut self, index: u16, negate: bool) {
        self.asm.mov_imm(Reg(9), Value::FALSE.to_bits());
        self.asm.cmp(Reg(0), ZERO);
        self.asm
            .set_if(Reg(10), if negate { Cond::Eq } else { Cond::Ne });
        self.asm.add(Reg(9), Reg(9), Reg(10));
        self.set(index, Reg(9));
    }

    fn set_unless_empty(&mut self, index: u16, exit: Label) {
        self.asm.cmp(Reg(0), ZERO);
        self.asm.jump_if(Cond::Eq, exit);
        self.set(index, Reg(0));
    }

    fn arithmetic(&mut self, i: &Instruction) {
        let exit = self.exit(i);
        let (float, done) = (self.asm.label(), self.asm.label());
        let [a, b, c] = i.narrow;
        let (x, y, result) = (Reg(9), Reg(10), Reg(13));
        self.get(x, b);
        self.get(y, c);
        if i.op != Op::Div {
            self.unless_int32(x, y, float);
            match i.op {
                Op::Add => self.asm.adds32(result, x, y),
                Op::Sub => self.asm.subs32(result, x, y),
                _ => {
                    // The product must fit, and 0 could have to be -0.
                    self.asm.mul32_to64(result, x, y);
                    self.asm.sign_extend32(Reg(14), result);
                    self.asm.cmp(result, Reg(14));
                    self.asm.jump_if(Cond::Ne, float);
                    self.asm.cmp(result, ZERO);
                    self.asm.jump_if(Cond::Eq, float);
                    self.asm.zero_extend32(result, result);
                }
            }
            if i.op != Op::Mul {
                self.asm.jump_if(Cond::Vs, float);
            }
            self.asm.or(result, result, INT32);
            self.set(a, result);
            self.asm.jump(done);
        }
        self.asm.bind(float);
        let otherwise = if i.op == Op::Add {
            self.asm.label()
        } else {
            exit
        };
        self.unbox_float(Float(0), x, otherwise);
        self.unbox_float(Float(1), y, otherwise);
        match i.op {
            Op::Add => self.asm.fadd(Float(0), Float(0), Float(1)),
            Op::Sub => self.asm.fsub(Float(0), Float(0), Float(1)),
            Op::Mul => self.asm.fmul(Float(0), Float(0), Float(1)),
            _ => self.asm.fdiv(Float(0), Float(0), Float(1)),
        }
        self.set_float(a, Float(0));
        if i.op == Op::Add {
            self.asm.jump(done);
            self.asm.bind(otherwise);
            self.asm.mov(Reg(0), VM);
            self.asm.mov(Reg(1), x);
            self.asm.mov(Reg(2), y);
            self.call(self.request.helpers.add_strings as usize);
            self.set_unless_empty(a, exit);
        }
        self.asm.bind(done);
    }

    fn compare(&mut self, i: &Instruction) {
        let exit = self.exit(i);
        let (float, done) = (self.asm.label(), self.asm.label());
        let [a, b, c] = i.narrow;
        let (x, y) = (Reg(9), Reg(10));
        // The conditions for floats are false for NaN.
        let (int_cond, float_cond) = match i.op {
            Op::Lt => (Cond::Lt, Cond::Mi),
            Op::LtEq => (Cond::Le, Cond::Ls),
            Op::Gt => (Cond::Gt, Cond::Gt),
            _ => (Cond::Ge, Cond::Ge),
        };
        self.get(x, b);
        self.get(y, c);
        self.unless_int32(x, y, float);
        self.asm.cmp32(x, y);
        self.asm.set_if(Reg(13), int_cond);
        self.asm.jump(done);
        self.asm.bind(float);
        self.unbox_float(Float(0), x, exit);
        self.unbox_float(Float(1), y, exit);
        self.asm.fcmp(Float(0), Float(1));
        self.asm.set_if(Reg(13), float_cond);
        self.asm.bind(done);
        self.asm.mov_imm(Reg(9), Value::FALSE.to_bits());
        self.asm.add(Reg(9), Reg(9), Reg(13));
        self.set(a, Reg(9));
    }

    fn named(&mut self, i: &Instruction) {
        let helpers = self.request.helpers;
        let exit = self.exit(i);
        let (slow, done) = (self.asm.label(), self.asm.label());
        let [a, b, _] = i.narrow;
        let is_get = i.op == Op::GetNamed;
        let (base, ic, slot, slots) = (Reg(0), Reg(1), Reg(10), Reg(11));
        self.get(base, if is_get { b } else { a });
        self.asm
            .mov_imm(ic, self.request.ics[i.words[1] as usize] as u64);
        self.asm.and(Reg(9), base, NOT_CELL);
        self.asm.cmp(Reg(9), ZERO);
        self.asm.jump_if(Cond::Ne, exit);
        // Constants such as `empty` and `false` do not all have one of those bits.
        self.asm.mov_imm(Reg(12), Value::UNDEFINED.to_bits());
        self.asm.cmp(base, Reg(12));
        self.asm.jump_if(Cond::Ls, exit);
        self.asm.load8(Reg(9), base, helpers.cell_kind);
        self.asm.mov_imm(Reg(12), helpers.object_kind.into());
        self.asm.cmp(Reg(9), Reg(12));
        self.asm.jump_if(Cond::Ne, slow);
        self.asm.load(Reg(9), ic, helpers.ic_fast_structure);
        self.asm.load(Reg(12), base, helpers.object_structure);
        self.asm.cmp(Reg(9), Reg(12));
        let other = if is_get { slow } else { self.asm.label() };
        self.asm.jump_if(Cond::Ne, other);
        self.asm.load(slot, ic, helpers.ic_fast_slot);
        self.asm.load(slots, base, helpers.object_slots);
        if is_get {
            self.asm.load_indexed(Reg(9), slots, slot);
            self.set(a, Reg(9));
        } else {
            self.get(Reg(9), b);
            self.check_dirty(base, helpers.object_dirty, slow);
            self.asm.store_indexed(Reg(9), slots, slot);
        }
        self.asm.jump(done);
        if !is_get {
            self.asm.bind(other);
            self.get(Reg(15), b);
            objects::add_property(&mut self.asm, helpers, true, slow);
            self.asm.jump(done);
        }
        self.asm.bind(slow);
        if is_get {
            self.asm.mov(Reg(2), VM);
            self.call(helpers.get_named as usize);
            self.set_unless_empty(a, exit);
        } else {
            // This also adds properties.
            self.get(Reg(2), b);
            self.asm.mov(Reg(3), VM);
            self.call(helpers.set_named as usize);
            self.asm.cmp(Reg(0), ZERO);
            self.asm.jump_if(Cond::Eq, exit);
        }
        self.asm.bind(done);
    }
}

fn compare_constant(asm: &mut Assembler, a: Reg, value: Value) {
    asm.mov_imm(Reg(12), value.to_bits());
    asm.cmp(a, Reg(12));
}

/// Returns the value in register 0 to the caller of the current function, and goes on in the
/// machine code of that. Jumps to `leave` with the position in register 10 if there is none, and
/// to `to_native` if the caller is native code. Only the interpreter can return to that.
pub(crate) fn return_to_caller(
    asm: &mut Assembler,
    helpers: &Helpers,
    leave: Label,
    to_native: Label,
) {
    let (value, position) = (Reg(0), Reg(10));
    asm.load_below(Reg(11), FRAME, ARGUMENT_COUNT);
    asm.shr_imm(Reg(11), Reg(11), 32);
    asm.cmp(Reg(11), ZERO);
    asm.jump_if(Cond::Ne, to_native);
    let (constructs, this, go) = (asm.label(), asm.label(), asm.label());
    asm.load_below(Reg(11), FRAME, NEW_TARGET);
    compare_constant(asm, Reg(11), Value::UNDEFINED);
    asm.jump_if(Cond::Ne, constructs);
    asm.bind(go);
    asm.load_below(Reg(11), FRAME, RETURN);
    asm.load_below(Reg(12), FRAME, CALLER);
    asm.sub_imm(Reg(13), FRAME, HEADER_WORDS as u32 * 8);
    asm.store(Reg(13), VM, helpers.vm_stack_top);
    asm.store(Reg(12), VM, helpers.vm_top_frame);
    asm.mov(FRAME, Reg(12));
    asm.shr_imm(Reg(13), Reg(11), 32);
    asm.store_indexed(value, FRAME, Reg(13));
    asm.zero_extend32(position, Reg(11));
    // Goes on in the machine code of the caller, if there is some.
    asm.load_below(Reg(13), FRAME, CODE);
    asm.load(Reg(13), Reg(13), helpers.code_entries);
    asm.cmp(Reg(13), ZERO);
    asm.jump_if(Cond::Eq, leave);
    asm.load_indexed(Reg(13), Reg(13), position);
    asm.cmp(Reg(13), ZERO);
    asm.jump_if(Cond::Eq, leave);
    asm.jump_to(Reg(13));

    asm.bind(constructs);
    objects::unless_object(asm, helpers, value, this);
    asm.jump(go);
    asm.bind(this);
    asm.load_below(value, FRAME, THIS);
    asm.jump(go);
}

/// Returns the position in register 10 to the interpreter.
pub(crate) fn leave_with_position(asm: &mut Assembler) {
    asm.mov(Reg(0), Reg(10));
    asm.add_imm(SP, SP, STACK as u32);
    asm.restore_all_registers();
    asm.ret();
}
