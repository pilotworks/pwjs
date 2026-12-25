//! The optimizing compiler. It works on one loop at a time.
//!
//! The registers of the frame that hold numbers live in registers of the processor while the
//! loop runs, as plain int32 or doubles. Which ones that are is a guess: the types that they
//! have when the loop gets compiled. From there on, the types of all other values follow.
//!
//! Where a guess turns out to be wrong, the code puts all numbers back into the frame and
//! returns to the interpreter, like the baseline code does. Nothing else has to be undone, as
//! an instruction checks everything before it changes anything.

use std::collections::HashMap;

use pwjs_bytecode::{Instruction, Op};
use pwjs_runtime::Value;
use pwjs_runtime::jit::{Kind, LoopRequest, OptimizedLoop};

use crate::arm64::{Assembler, Cond, Float, Label, Reg, ZERO};
use crate::memory::CodeMemory;

const FRAME: Reg = Reg(19);
const INT32: Reg = Reg(20);
const DOUBLE: Reg = Reg(21);
const NOT_CELL: Reg = Reg(22);
const VM: Reg = Reg(23);
/// Registers that calls leave alone.
const INT_REGISTERS: [u8; 5] = [24, 25, 26, 27, 28];
const FLOAT_REGISTERS: [u8; 8] = [8, 9, 10, 11, 12, 13, 14, 15];

const INT32_TAG: u64 = 0xFFFE << 48;
const DOUBLE_OFFSET: u64 = 1 << 49;

/// Bigger loops are not worth the time, and hardly fit the registers.
const MAX_INSTRUCTIONS: usize = 400;

/// Where a register of the frame is at some point of the program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// In the frame, as a value.
    Frame,
    /// In its int register.
    Int,
    /// In its float register. The number can be an integer.
    Float,
}

impl Place {
    /// Returns a place that values from both can get to.
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (a, b) if a == b => a,
            (Self::Frame, _) | (_, Self::Frame) => Self::Frame,
            _ => Self::Float,
        }
    }
}

type State = Vec<Place>;

struct Exit {
    label: Label,
    state: State,
    position: u32,
}

struct Edge {
    label: Label,
    from: State,
    target: usize,
}

struct Compiler<'a> {
    asm: Assembler,
    request: &'a LoopRequest<'a>,
    instructions: Vec<Instruction>,
    /// The index of the instruction at each position.
    index: HashMap<u32, usize>,
    ints: Vec<Option<Reg>>,
    floats: Vec<Option<Float>>,
    /// The state before each instruction. `None` if nothing leads there.
    states: Vec<Option<State>>,
    labels: Vec<Label>,
    exits: Vec<Exit>,
    edges: Vec<Edge>,
}

/// Returns `None` if the loop has instructions that this cannot translate.
pub fn compile(request: &LoopRequest<'_>) -> Option<OptimizedLoop> {
    let code = &request.code;
    let first = Instruction::decode(code.words, request.start)?;
    let all = std::iter::successors(Some(first), |previous| {
        Instruction::decode(code.words, previous.end)
    });
    let instructions: Vec<_> = all.take_while(|i| i.offset <= request.end).collect();
    if instructions.len() > MAX_INSTRUCTIONS || !instructions.iter().all(is_supported) {
        return None;
    }
    let index = instructions.iter().enumerate();
    let index = index.map(|(index, i)| (i.offset, index)).collect();
    let (ints, floats) = assign_registers(&instructions, request.kinds.len());
    let mut c = Compiler {
        asm: Assembler::default(),
        request,
        labels: Vec::new(),
        states: vec![None; instructions.len()],
        instructions,
        index,
        ints,
        floats,
        exits: Vec::new(),
        edges: Vec::new(),
    };
    c.infer();
    c.emit()
}

fn is_supported(i: &Instruction) -> bool {
    matches!(
        i.op,
        Op::Move
            | Op::LoadConst
            | Op::LoadInt
            | Op::LoadUndefined
            | Op::LoadNull
            | Op::LoadTrue
            | Op::LoadFalse
            | Op::LoadEmpty
            | Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::BitAnd
            | Op::BitOr
            | Op::BitXor
            | Op::Shl
            | Op::Shr
            | Op::Increment
            | Op::Decrement
            | Op::ToNumber
            | Op::ToNumeric
            | Op::Lt
            | Op::LtEq
            | Op::Gt
            | Op::GtEq
            | Op::StrictEq
            | Op::StrictNotEq
            | Op::Not
            | Op::Jump
            | Op::Loop
            | Op::JumpIfTrue
            | Op::JumpIfFalse
            | Op::CheckInitialized
            | Op::GetEnv
            | Op::SetEnv
            | Op::GetOuter
            | Op::SetOuter
            | Op::GetGlobal
            | Op::SetGlobal
            | Op::GetKeyed
            | Op::SetKeyed
            | Op::GetNamed
            | Op::SetNamed
    )
}

/// Returns the registers of the frame that an instruction reads, and the one it writes.
fn operands(i: &Instruction) -> (Vec<u16>, Option<u16>) {
    let [a, b, c] = i.narrow;
    match i.op {
        Op::LoadConst
        | Op::LoadInt
        | Op::LoadUndefined
        | Op::LoadNull
        | Op::LoadTrue
        | Op::LoadFalse
        | Op::LoadEmpty
        | Op::GetOuter
        | Op::GetGlobal => (vec![], Some(a)),
        Op::Move
        | Op::Increment
        | Op::Decrement
        | Op::ToNumber
        | Op::ToNumeric
        | Op::Not
        | Op::GetEnv
        | Op::GetNamed => (vec![b], Some(a)),
        Op::Jump | Op::Loop => (vec![], None),
        Op::JumpIfTrue | Op::JumpIfFalse | Op::CheckInitialized | Op::SetGlobal => (vec![a], None),
        Op::SetEnv => (vec![a, c], None),
        Op::SetOuter => (vec![c], None),
        Op::SetNamed => (vec![a, b], None),
        Op::SetKeyed => (vec![a, b, c], None),
        _ => (vec![b, c], Some(a)),
    }
}

/// Gives the registers of the processor to the registers of the frame that the loop uses
/// most. Each can get one of both kinds, as its type can change.
fn assign_registers(
    instructions: &[Instruction],
    count: usize,
) -> (Vec<Option<Reg>>, Vec<Option<Float>>) {
    let mut uses = vec![0_usize; count];
    for i in instructions {
        let (reads, write) = operands(i);
        let is_arithmetic = !matches!(
            i.op,
            Op::GetNamed | Op::SetNamed | Op::GetEnv | Op::SetEnv | Op::GetGlobal
        );
        for register in reads.into_iter().chain(write) {
            uses[usize::from(register)] += if is_arithmetic { 2 } else { 1 };
        }
    }
    let mut order: Vec<_> = (0..count).filter(|register| uses[*register] > 0).collect();
    order.sort_by_key(|register| std::cmp::Reverse(uses[*register]));
    let (mut ints, mut floats) = (vec![None; count], vec![None; count]);
    for (register, own) in order.iter().zip(INT_REGISTERS) {
        ints[*register] = Some(Reg(own));
    }
    for (register, own) in order.iter().zip(FLOAT_REGISTERS) {
        floats[*register] = Some(Float(own));
    }
    (ints, floats)
}

// Types

impl Compiler<'_> {
    /// Whether earlier code gave up at the instruction. Then it calculates with doubles.
    fn has_failed(&self, i: &Instruction) -> bool {
        self.request.failed.contains(&i.offset)
    }

    /// Returns where a result goes, if there is a register for it.
    fn fit(&self, register: u16, place: Place) -> Place {
        let register = usize::from(register);
        match place {
            Place::Int if self.ints[register].is_some() => Place::Int,
            Place::Int | Place::Float if self.floats[register].is_some() => Place::Float,
            _ => Place::Frame,
        }
    }

    fn initial_state(&self) -> State {
        let kinds = self.request.kinds.iter().zip(0..);
        kinds
            .map(|(kind, register)| match kind {
                Kind::Int32 => self.fit(register, Place::Int),
                Kind::Double => self.fit(register, Place::Float),
                Kind::Other => Place::Frame,
            })
            .collect()
    }

    /// Finds out where everything is before each instruction, until nothing changes.
    fn infer(&mut self) {
        let mut open = vec![0];
        self.states[0] = Some(self.initial_state());
        while let Some(at) = open.pop() {
            let mut state = self.states[at].clone().expect("something led here");
            let i = self.instructions[at];
            self.transfer(&i, &mut state);
            for next in self.successors(at) {
                let joined = match &self.states[next] {
                    None => state.clone(),
                    Some(old) => {
                        let places = old.iter().zip(&state);
                        places.map(|(old, new)| old.join(*new)).collect()
                    }
                };
                // A register can be a float after a join without having one.
                let joined: State = joined
                    .into_iter()
                    .zip(0..)
                    .map(|(place, register)| self.fit(register, place))
                    .collect();
                if self.states[next].as_ref() != Some(&joined) {
                    self.states[next] = Some(joined);
                    open.push(next);
                }
            }
        }
    }

    /// Returns the instructions in the loop that can come next.
    fn successors(&self, at: usize) -> Vec<usize> {
        let i = &self.instructions[at];
        let target = || self.index.get(&i.words[0]).copied();
        let next = || Some(at + 1).filter(|next| *next < self.instructions.len());
        let (a, b) = match i.op {
            Op::Jump | Op::Loop => (target(), None),
            Op::JumpIfTrue | Op::JumpIfFalse => (target(), next()),
            _ => (next(), None),
        };
        a.into_iter().chain(b).collect()
    }

    /// Changes the state the way the instruction does.
    fn transfer(&self, i: &Instruction, state: &mut State) {
        let (_, Some(dst)) = operands(i) else {
            return;
        };
        let [_, b, c] = i.narrow.map(usize::from);
        let number = |value: Value| {
            if value.as_i32().is_some() {
                Place::Int
            } else if value.as_f64().is_some() {
                Place::Float
            } else {
                Place::Frame
            }
        };
        let place = match i.op {
            Op::Move => state[b],
            Op::LoadInt => Place::Int,
            Op::LoadConst => number(self.request.code.constants[i.words[0] as usize]),
            Op::Add | Op::Sub | Op::Mul
                if (state[b], state[c]) == (Place::Int, Place::Int) && !self.has_failed(i) =>
            {
                Place::Int
            }
            Op::Add | Op::Sub | Op::Mul | Op::Div => Place::Float,
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr => Place::Int,
            Op::Increment | Op::Decrement | Op::ToNumber | Op::ToNumeric => {
                if state[b] == Place::Int && !self.has_failed(i) {
                    Place::Int
                } else {
                    Place::Float
                }
            }
            _ => Place::Frame,
        };
        state[usize::from(dst)] = self.fit(dst, place);
    }
}

// Code

const fn offset(register: u16) -> usize {
    register as usize * 8
}

impl Compiler<'_> {
    fn emit(mut self) -> Option<OptimizedLoop> {
        self.asm.save_all_registers();
        self.asm.mov(FRAME, Reg(0));
        self.asm.mov(VM, Reg(2));
        self.asm.mov_imm(INT32, INT32_TAG);
        self.asm.mov_imm(DOUBLE, DOUBLE_OFFSET);
        self.asm.mov_imm(NOT_CELL, INT32_TAG | 2);
        self.labels = self.instructions.iter().map(|_| self.asm.label()).collect();

        // The values are still what the guess was made from, or the caller checked that.
        let first = self.states[0].clone().expect("the loop starts there");
        for (place, register) in first.iter().zip(0..) {
            match place {
                Place::Frame => {}
                Place::Int => {
                    let own = self.int(register);
                    self.asm.load32(own, FRAME, offset(register));
                }
                Place::Float => {
                    let own = self.float(register);
                    self.asm.load(Reg(9), FRAME, offset(register));
                    let impossible =
                        self.exit(&vec![Place::Frame; first.len()], self.request.start);
                    self.unbox_float(own, Reg(9), impossible);
                }
            }
        }
        for at in 0..self.instructions.len() {
            let label = self.labels[at];
            self.asm.bind(label);
            if let Some(state) = self.states[at].clone() {
                let give_up_at = self.request.give_up_at;
                if give_up_at.is_some_and(|wanted| wanted % self.instructions.len() == at) {
                    self.leave(&state, self.instructions[at].offset);
                    continue;
                }
                self.instruction(at, &state);
            }
        }
        for edge in std::mem::take(&mut self.edges) {
            self.asm.bind(edge.label);
            self.convert(&edge.from, edge.target);
            let target = self.labels[edge.target];
            self.asm.jump(target);
        }
        for exit in std::mem::take(&mut self.exits) {
            self.asm.bind(exit.label);
            self.leave(&exit.state, exit.position);
        }
        let memory = CodeMemory::new(&self.asm.finish()?)?;
        Some(OptimizedLoop {
            enter: memory.address(0).addr(),
            memory: Box::new(memory),
        })
    }

    fn int(&self, register: u16) -> Reg {
        self.ints[usize::from(register)].expect("the state is only possible with one")
    }

    fn float(&self, register: u16) -> Float {
        self.floats[usize::from(register)].expect("the state is only possible with one")
    }

    /// Puts all numbers back, and returns to the interpreter.
    fn leave(&mut self, state: &State, position: u32) {
        for (place, register) in state.iter().zip(0..) {
            if *place != Place::Frame {
                self.boxed(Reg(9), register, *place);
                self.asm.store(Reg(9), FRAME, offset(register));
            }
        }
        self.asm.mov_imm(Reg(0), position.into());
        self.asm.restore_all_registers();
        self.asm.ret();
    }

    /// Returns a label that leaves the loop at `position`, with everything as in `state`.
    fn exit(&mut self, state: &State, position: u32) -> Label {
        let label = self.asm.label();
        self.exits.push(Exit {
            label,
            state: state.clone(),
            position,
        });
        label
    }

    /// Moves everything to where the instruction `target` expects it.
    fn convert(&mut self, from: &State, target: usize) {
        let to = self.states[target].clone().expect("this edge leads there");
        for ((from, to), register) in from.iter().zip(&to).zip(0..) {
            match (from, to) {
                (from, to) if from == to => {}
                (Place::Int, Place::Float) => {
                    let (int, float) = (self.int(register), self.float(register));
                    self.asm.int32_to_float(float, int);
                }
                (from, Place::Frame) => {
                    self.boxed(Reg(9), register, *from);
                    self.asm.store(Reg(9), FRAME, offset(register));
                }
                (from, to) => unreachable!("{from:?} does not become {to:?}"),
            }
        }
    }

    /// Returns a label that leads to a position in or outside of the loop.
    fn way_to(&mut self, state: &State, position: u32) -> Label {
        let Some(&target) = self.index.get(&position) else {
            return self.exit(state, position);
        };
        if self.states[target].as_ref() == Some(state) {
            return self.labels[target];
        }
        let label = self.asm.label();
        self.edges.push(Edge {
            label,
            from: state.clone(),
            target,
        });
        label
    }

    /// Loads a register of the frame as a value.
    fn boxed(&mut self, dst: Reg, register: u16, place: Place) {
        match place {
            Place::Frame => self.asm.load(dst, FRAME, offset(register)),
            Place::Int => {
                let own = self.int(register);
                self.asm.or(dst, own, INT32);
            }
            Place::Float => {
                let own = self.float(register);
                self.box_float(dst, own);
            }
        }
    }

    /// Encodes a double, as an int32 if it is one.
    fn box_float(&mut self, dst: Reg, src: Float) {
        let (float, done) = (self.asm.label(), self.asm.label());
        let (bits, int, back) = (Reg(12), Reg(13), Reg(14));
        self.asm.from_float_bits(bits, src);
        self.asm.float_to_int32(int, src);
        self.asm.int32_to_float(Float(2), int);
        self.asm.from_float_bits(back, Float(2));
        self.asm.cmp(bits, back);
        self.asm.jump_if(Cond::Ne, float);
        self.asm.or(dst, int, INT32);
        self.asm.jump(done);
        self.asm.bind(float);
        self.asm.add(dst, bits, DOUBLE);
        self.asm.bind(done);
    }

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

    /// Returns a register with the number as a double. `scratch` is for those that are not
    /// in a register of their own.
    fn read_float(&mut self, scratch: Float, register: u16, state: &State, exit: Label) -> Float {
        match state[usize::from(register)] {
            Place::Float => self.float(register),
            Place::Int => {
                let own = self.int(register);
                self.asm.int32_to_float(scratch, own);
                scratch
            }
            Place::Frame => {
                self.asm.load(Reg(9), FRAME, offset(register));
                self.unbox_float(scratch, Reg(9), exit);
                scratch
            }
        }
    }

    /// Returns a register with the number converted like for `|`.
    fn read_bits(&mut self, scratch: Reg, register: u16, state: &State, exit: Label) -> Reg {
        match state[usize::from(register)] {
            Place::Int => self.int(register),
            Place::Float => {
                let own = self.float(register);
                self.asm.float_to_int32_modulo(scratch, own);
                scratch
            }
            Place::Frame => {
                self.asm.load(scratch, FRAME, offset(register));
                self.asm.cmp(scratch, INT32);
                self.asm.jump_if(Cond::Lo, exit);
                scratch
            }
        }
    }

    fn write_int(&mut self, register: u16, src: Reg) {
        match self.fit(register, Place::Int) {
            Place::Int => {
                let own = self.int(register);
                // The upper half must be empty, for `boxed`.
                self.asm.zero_extend32(own, src);
            }
            Place::Float => {
                let own = self.float(register);
                self.asm.int32_to_float(own, src);
            }
            Place::Frame => {
                self.asm.zero_extend32(Reg(9), src);
                self.asm.or(Reg(9), Reg(9), INT32);
                self.asm.store(Reg(9), FRAME, offset(register));
            }
        }
    }

    fn write_float(&mut self, register: u16, src: Float) {
        if self.fit(register, Place::Float) == Place::Float {
            let own = self.float(register);
            self.asm.fmov(own, src);
        } else {
            self.box_float(Reg(9), src);
            self.asm.store(Reg(9), FRAME, offset(register));
        }
    }

    fn write_value(&mut self, register: u16, src: Reg) {
        self.asm.store(src, FRAME, offset(register));
    }

    fn call(&mut self, function: usize) {
        self.asm.mov_imm(Reg(16), function as u64);
        self.asm.call(Reg(16));
    }

    /// Goes on with the next instruction.
    fn fall_through(&mut self, at: usize, state: &State) {
        let next = self.instructions[at].end;
        match self.states.get(at + 1) {
            Some(Some(expected)) if expected == state => {}
            _ => {
                let way = self.way_to(state, next);
                self.asm.jump(way);
            }
        }
    }

    fn instruction(&mut self, at: usize, state: &State) {
        let i = self.instructions[at];
        let [a, b, c] = i.narrow;
        let place = |register: u16| state[usize::from(register)];
        let helpers = self.request.code.helpers;
        let mut after = state.clone();
        self.transfer(&i, &mut after);
        match i.op {
            Op::Move => match place(b) {
                Place::Frame => {
                    self.asm.load(Reg(9), FRAME, offset(b));
                    self.write_value(a, Reg(9));
                }
                Place::Int => {
                    let src = self.int(b);
                    self.write_int(a, src);
                }
                Place::Float => {
                    let src = self.float(b);
                    self.write_float(a, src);
                }
            },
            Op::LoadInt => {
                self.asm.mov_imm(Reg(10), i.words[0].into());
                self.write_int(a, Reg(10));
            }
            Op::LoadConst => {
                let value = self.request.code.constants[i.words[0] as usize];
                if let Some(int) = value.as_i32() {
                    self.asm.mov_imm(Reg(10), (int as u32).into());
                    self.write_int(a, Reg(10));
                } else if let Some(float) = value.as_f64() {
                    self.asm.mov_imm(Reg(10), float.to_bits());
                    self.asm.to_float_bits(Float(0), Reg(10));
                    self.write_float(a, Float(0));
                } else {
                    self.load_value(a, value);
                }
            }
            Op::LoadUndefined => self.load_value(a, Value::UNDEFINED),
            Op::LoadNull => self.load_value(a, Value::NULL),
            Op::LoadTrue => self.load_value(a, Value::TRUE),
            Op::LoadFalse => self.load_value(a, Value::FALSE),
            Op::LoadEmpty => self.load_value(a, Value::EMPTY),
            Op::Add | Op::Sub | Op::Mul | Op::Div => self.arithmetic(&i, state),
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr => {
                let exit = self.exit(state, i.offset);
                let x = self.read_bits(Reg(10), b, state, exit);
                let y = self.read_bits(Reg(11), c, state, exit);
                let result = Reg(13);
                match i.op {
                    Op::BitAnd => self.asm.and32(result, x, y),
                    Op::BitOr => self.asm.or32(result, x, y),
                    Op::BitXor => self.asm.xor32(result, x, y),
                    Op::Shl => self.asm.shl32(result, x, y),
                    _ => self.asm.shr32(result, x, y),
                }
                self.write_int(a, result);
            }
            Op::Increment | Op::Decrement => {
                let exit = self.exit(state, i.offset);
                self.asm.mov_imm(Reg(10), 1);
                if place(b) == Place::Int && !self.has_failed(&i) {
                    let x = self.int(b);
                    if i.op == Op::Increment {
                        self.asm.adds32(Reg(13), x, Reg(10));
                    } else {
                        self.asm.subs32(Reg(13), x, Reg(10));
                    }
                    self.asm.jump_if(Cond::Vs, exit);
                    self.write_int(a, Reg(13));
                } else {
                    let x = self.read_float(Float(0), b, state, exit);
                    self.asm.int32_to_float(Float(1), Reg(10));
                    if i.op == Op::Increment {
                        self.asm.fadd(Float(0), x, Float(1));
                    } else {
                        self.asm.fsub(Float(0), x, Float(1));
                    }
                    self.write_float(a, Float(0));
                }
            }
            Op::ToNumber | Op::ToNumeric => {
                let exit = self.exit(state, i.offset);
                if place(b) == Place::Int && !self.has_failed(&i) {
                    let x = self.int(b);
                    self.write_int(a, x);
                } else {
                    let x = self.read_float(Float(0), b, state, exit);
                    self.write_float(a, x);
                }
            }
            Op::Lt | Op::LtEq | Op::Gt | Op::GtEq => {
                let exit = self.exit(state, i.offset);
                let cond = self.compare(&i, state, exit);
                self.asm.set_if(Reg(13), cond);
                self.write_bool(a);
                if self.jump_on_bool(at, a, &after) {
                    return;
                }
            }
            Op::StrictEq | Op::StrictNotEq => {
                let negate = i.op == Op::StrictNotEq;
                if (place(b), place(c)) == (Place::Int, Place::Int) {
                    let (x, y) = (self.int(b), self.int(c));
                    self.asm.cmp32(x, y);
                } else {
                    self.boxed(Reg(0), b, place(b));
                    self.boxed(Reg(1), c, place(c));
                    self.call(helpers.strict_equals as usize);
                    self.asm.mov_imm(Reg(9), 1);
                    self.asm.cmp(Reg(0), Reg(9));
                }
                self.asm
                    .set_if(Reg(13), if negate { Cond::Ne } else { Cond::Eq });
                self.write_bool(a);
                if self.jump_on_bool(at, a, &after) {
                    return;
                }
            }
            Op::Not => {
                self.boxed(Reg(0), b, place(b));
                self.call(helpers.is_true as usize);
                self.asm.cmp(Reg(0), ZERO);
                self.asm.set_if(Reg(13), Cond::Eq);
                self.write_bool(a);
            }
            Op::Jump | Op::Loop => {
                let way = self.way_to(&after, i.words[0]);
                self.asm.jump(way);
                return;
            }
            Op::JumpIfTrue | Op::JumpIfFalse => {
                let taken = self.way_to(&after, i.words[0]);
                let next = self.asm.label();
                let (on_true, on_false) = if i.op == Op::JumpIfTrue {
                    (taken, next)
                } else {
                    (next, taken)
                };
                self.boxed(Reg(0), a, place(a));
                for (value, way) in [(Value::TRUE, on_true), (Value::FALSE, on_false)] {
                    self.asm.mov_imm(Reg(12), value.to_bits());
                    self.asm.cmp(Reg(0), Reg(12));
                    self.asm.jump_if(Cond::Eq, way);
                }
                self.call(helpers.is_true as usize);
                self.asm.cmp(Reg(0), ZERO);
                self.asm.jump_if(Cond::Ne, on_true);
                self.asm.jump(on_false);
                self.asm.bind(next);
            }
            Op::CheckInitialized => {
                if place(a) == Place::Frame {
                    let exit = self.exit(state, i.offset);
                    self.asm.load(Reg(9), FRAME, offset(a));
                    self.asm.cmp(Reg(9), ZERO);
                    self.asm.jump_if(Cond::Eq, exit);
                }
            }
            Op::GetEnv => {
                self.asm.load(Reg(9), FRAME, offset(b));
                self.asm.load(Reg(9), Reg(9), helpers.environment_slots);
                self.asm.load(Reg(9), Reg(9), offset(c));
                self.write_value(a, Reg(9));
            }
            Op::SetEnv => {
                let exit = self.exit(state, i.offset);
                self.boxed(Reg(10), c, place(c));
                self.asm.load(Reg(9), FRAME, offset(a));
                self.check_dirty(Reg(9), helpers.environment_dirty, exit);
                self.asm.load(Reg(9), Reg(9), helpers.environment_slots);
                self.asm.store(Reg(10), Reg(9), offset(b));
            }
            Op::GetOuter => {
                self.asm.load_below(Reg(0), FRAME, crate::baseline::CALLEE);
                self.asm.mov_imm(Reg(1), b.into());
                self.asm.mov_imm(Reg(2), c.into());
                self.call(helpers.get_outer as usize);
                self.write_value(a, Reg(0));
            }
            Op::SetOuter => {
                self.boxed(Reg(3), c, place(c));
                self.asm.load_below(Reg(0), FRAME, crate::baseline::CALLEE);
                self.asm.mov_imm(Reg(1), a.into());
                self.asm.mov_imm(Reg(2), b.into());
                self.call(helpers.set_outer as usize);
            }
            Op::GetGlobal => {
                let exit = self.exit(state, i.offset);
                self.asm.mov(Reg(0), VM);
                let index = self.request.code.globals[i.words[0] as usize];
                self.asm.mov_imm(Reg(1), index.into());
                self.call(helpers.get_global as usize);
                self.write_unless_empty(a, exit);
            }
            Op::SetGlobal => {
                let exit = self.exit(state, i.offset);
                self.boxed(Reg(2), a, place(a));
                self.asm.mov(Reg(0), VM);
                let index = self.request.code.globals[i.words[0] as usize];
                self.asm.mov_imm(Reg(1), index.into());
                self.call(helpers.set_global as usize);
                self.asm.cmp(Reg(0), ZERO);
                self.asm.jump_if(Cond::Eq, exit);
            }
            Op::GetKeyed => {
                let exit = self.exit(state, i.offset);
                self.boxed(Reg(0), b, place(b));
                self.boxed(Reg(1), c, place(c));
                self.call(helpers.get_element as usize);
                self.write_unless_empty(a, exit);
            }
            Op::SetKeyed => {
                let exit = self.exit(state, i.offset);
                self.boxed(Reg(0), a, place(a));
                self.boxed(Reg(1), b, place(b));
                self.boxed(Reg(2), c, place(c));
                self.call(helpers.set_element as usize);
                self.asm.cmp(Reg(0), ZERO);
                self.asm.jump_if(Cond::Eq, exit);
            }
            Op::GetNamed | Op::SetNamed => self.named(&i, state),
            _ => unreachable!("{:?} is not supported", i.op),
        }
        self.fall_through(at, &after);
    }

    /// If the next instruction jumps depending on the boolean in register 13, which was also
    /// stored in `register`, this does that and goes on after it.
    fn jump_on_bool(&mut self, at: usize, register: u16, state: &State) -> bool {
        let Some(next) = self.instructions.get(at + 1).copied() else {
            return false;
        };
        let wanted = match next.op {
            Op::JumpIfTrue => Cond::Ne,
            Op::JumpIfFalse => Cond::Eq,
            _ => return false,
        };
        // Otherwise that instruction expects something to be moved first.
        // Nor may it be left out if the test mode wants to stop there.
        if next.narrow[0] != register
            || self.states[at + 1].as_ref() != Some(state)
            || self.request.give_up_at.is_some()
        {
            return false;
        }
        let taken = self.way_to(state, next.words[0]);
        self.asm.cmp(Reg(13), ZERO);
        self.asm.jump_if(wanted, taken);
        let otherwise = self.way_to(state, next.end);
        self.asm.jump(otherwise);
        true
    }

    fn load_value(&mut self, register: u16, value: Value) {
        self.asm.mov_imm(Reg(9), value.to_bits());
        self.write_value(register, Reg(9));
    }

    /// Stores the 0 or 1 in register 13 as a boolean.
    fn write_bool(&mut self, register: u16) {
        self.asm.mov_imm(Reg(9), Value::FALSE.to_bits());
        self.asm.add(Reg(9), Reg(9), Reg(13));
        self.write_value(register, Reg(9));
    }

    fn write_unless_empty(&mut self, register: u16, exit: Label) {
        self.asm.cmp(Reg(0), ZERO);
        self.asm.jump_if(Cond::Eq, exit);
        self.write_value(register, Reg(0));
    }

    fn check_dirty(&mut self, cell: Reg, offset: usize, exit: Label) {
        self.asm.load8(Reg(12), cell, offset);
        self.asm.cmp(Reg(12), ZERO);
        self.asm.jump_if(Cond::Eq, exit);
    }

    /// Compares two numbers, and returns the condition for the result being true.
    fn compare(&mut self, i: &Instruction, state: &State, exit: Label) -> Cond {
        let [_, b, c] = i.narrow;
        let places = (state[usize::from(b)], state[usize::from(c)]);
        if places == (Place::Int, Place::Int) {
            let (x, y) = (self.int(b), self.int(c));
            self.asm.cmp32(x, y);
            return match i.op {
                Op::Lt => Cond::Lt,
                Op::LtEq => Cond::Le,
                Op::Gt => Cond::Gt,
                _ => Cond::Ge,
            };
        }
        let x = self.read_float(Float(0), b, state, exit);
        let y = self.read_float(Float(1), c, state, exit);
        self.asm.fcmp(x, y);
        match i.op {
            Op::Lt => Cond::Mi,
            Op::LtEq => Cond::Ls,
            Op::Gt => Cond::Gt,
            _ => Cond::Ge,
        }
    }

    fn arithmetic(&mut self, i: &Instruction, state: &State) {
        let exit = self.exit(state, i.offset);
        let [a, b, c] = i.narrow;
        let places = (state[usize::from(b)], state[usize::from(c)]);
        if places == (Place::Int, Place::Int) && i.op != Op::Div && !self.has_failed(i) {
            let (x, y, result) = (self.int(b), self.int(c), Reg(13));
            match i.op {
                Op::Add => self.asm.adds32(result, x, y),
                Op::Sub => self.asm.subs32(result, x, y),
                _ => {
                    let fits = self.asm.label();
                    self.asm.mul32_to64(result, x, y);
                    self.asm.sign_extend32(Reg(14), result);
                    self.asm.cmp(result, Reg(14));
                    self.asm.jump_if(Cond::Ne, exit);
                    self.asm.cmp(result, ZERO);
                    self.asm.jump_if(Cond::Ne, fits);
                    // The result is -0 if one of them is negative.
                    self.asm.or32(Reg(14), x, y);
                    self.asm.cmp32(Reg(14), ZERO);
                    self.asm.jump_if(Cond::Lt, exit);
                    self.asm.bind(fits);
                }
            }
            if i.op != Op::Mul {
                self.asm.jump_if(Cond::Vs, exit);
            }
            self.write_int(a, result);
            return;
        }
        let x = self.read_float(Float(0), b, state, exit);
        let y = self.read_float(Float(1), c, state, exit);
        match i.op {
            Op::Add => self.asm.fadd(Float(0), x, y),
            Op::Sub => self.asm.fsub(Float(0), x, y),
            Op::Mul => self.asm.fmul(Float(0), x, y),
            _ => self.asm.fdiv(Float(0), x, y),
        }
        self.write_float(a, Float(0));
    }

    fn named(&mut self, i: &Instruction, state: &State) {
        let helpers = self.request.code.helpers;
        let exit = self.exit(state, i.offset);
        let (slow, done) = (self.asm.label(), self.asm.label());
        let [a, b, _] = i.narrow;
        let is_get = i.op == Op::GetNamed;
        let base_register = if is_get { b } else { a };
        let (base, ic, slot, slots) = (Reg(0), Reg(1), Reg(10), Reg(11));
        self.boxed(base, base_register, state[usize::from(base_register)]);
        let address = self.request.code.ics[i.words[1] as usize];
        self.asm.mov_imm(ic, address as u64);
        self.asm.and(Reg(9), base, NOT_CELL);
        self.asm.cmp(Reg(9), ZERO);
        self.asm.jump_if(Cond::Ne, exit);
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
        self.asm.jump_if(Cond::Ne, slow);
        if is_get {
            self.asm.load(slot, ic, helpers.ic_fast_slot);
            self.asm.load(slots, base, helpers.object_slots);
            self.asm.load_indexed(Reg(9), slots, slot);
            self.write_value(a, Reg(9));
        } else {
            self.check_dirty(base, helpers.object_dirty, exit);
            self.boxed(Reg(9), b, state[usize::from(b)]);
            self.asm.load(slot, ic, helpers.ic_fast_slot);
            self.asm.load(slots, base, helpers.object_slots);
            self.asm.store_indexed(Reg(9), slots, slot);
        }
        self.asm.jump(done);
        self.asm.bind(slow);
        if is_get {
            self.asm.mov(Reg(2), VM);
            self.call(helpers.get_named as usize);
            self.write_unless_empty(a, exit);
        } else {
            self.boxed(Reg(2), b, state[usize::from(b)]);
            self.asm.mov(Reg(3), VM);
            self.call(helpers.set_named as usize);
            self.asm.cmp(Reg(0), ZERO);
            self.asm.jump_if(Cond::Eq, exit);
        }
        self.asm.bind(done);
    }
}
