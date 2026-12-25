//! The optimizing compiler. It works on one loop at a time.
//!
//! The registers of the frame that hold numbers live in registers of the processor while the
//! loop runs, as plain int32 or doubles. Which ones that are is a guess: the types that they
//! have when the loop gets compiled. From there on, the types of all other values follow.
//!
//! Where a guess turns out to be wrong, the code puts all numbers back into the frame and
//! returns to the interpreter, like the baseline code does. Nothing else has to be undone, as
//! an instruction checks everything before it changes anything.
//!
//! Small functions that the loop calls become a part of its code. Their registers live where
//! those of a real frame would be, right after the frame of the caller. So to return to the
//! interpreter from there, the code only has to fill in the headers of the frames.

use std::collections::HashMap;

use pwjs_bytecode::{Instruction, Op, Operand};
use pwjs_runtime::Value;
use pwjs_runtime::jit::{
    CallKind, CallResult, EXPECTED, Kind, LoopCallee, LoopFunction, LoopRequest, OptimizedLoop,
    THROWN,
};

use crate::arm64::{Assembler, Cond, Float, Label, Reg, ZERO};
use crate::baseline::{
    ARGUMENT_COUNT, CALLEE, CALLER, CODE, HEADER_WORDS, NEW_TARGET, RETURN, SAVED_PC, THIS,
};
use crate::memory::CodeMemory;
use crate::objects;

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
const MAX_REGISTERS: usize = 4000;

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

/// What to do for an instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// What the interpreter does.
    Normal,
    /// What this checks is known already.
    Nothing,
    /// Call this function, whose instructions come next.
    Enter(usize),
    /// Return from a function that is a part of the loop.
    Return,
    /// Call a function of the engine.
    CallNative,
    /// Leave the loop. This never happened before, or it ends the loop anyway.
    Leave { is_expected: bool },
}

/// An instruction. Its operands are registers of the first frame, also in other functions.
#[derive(Clone, Copy)]
struct Node {
    i: Instruction,
    /// The index of its function.
    function: usize,
    step: Step,
}

/// Where a function is in the loop.
#[derive(Clone, Copy, Default)]
struct Site {
    /// Its register 0, as a register of the first frame.
    base: u16,
    /// The caller, and the call as it is in the bytecode.
    call: Option<(usize, Instruction)>,
}

struct Exit {
    label: Label,
    state: State,
    position: u32,
    function: usize,
    is_expected: bool,
}

struct Edge {
    label: Label,
    from: State,
    target: usize,
}

struct Compiler<'a> {
    asm: Assembler,
    request: &'a LoopRequest<'a>,
    nodes: Vec<Node>,
    sites: Vec<Site>,
    /// How many registers there are, with those of all functions.
    count: usize,
    /// The registers of each function that have to start as `undefined`.
    undefined: Vec<Vec<u16>>,
    /// The function that code is being generated for.
    function: usize,
    /// The index of the instruction at each position of a function.
    index: HashMap<(usize, u32), usize>,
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
    let functions = request.functions.len();
    let mut c = Compiler {
        asm: Assembler::default(),
        request,
        nodes: Vec::new(),
        sites: vec![Site::default(); functions],
        count: request.kinds.len(),
        undefined: vec![Vec::new(); functions],
        function: 0,
        index: HashMap::new(),
        ints: Vec::new(),
        floats: Vec::new(),
        states: Vec::new(),
        labels: Vec::new(),
        exits: Vec::new(),
        edges: Vec::new(),
    };
    c.add_function(0, request.start, request.end)?;
    let index = c.nodes.iter().enumerate();
    c.index = index
        .map(|(index, node)| ((node.function, node.i.offset), index))
        .collect();
    c.states = vec![None; c.nodes.len()];
    c.assign_registers();
    c.infer();
    c.emit()
}

// Functions

/// Changes the operands that are registers to those of the first frame.
fn move_operands(mut i: Instruction, base: u16) -> Option<Instruction> {
    for (operand, kind) in i.narrow.iter_mut().zip(i.op.narrow_operands()) {
        if matches!(kind, Operand::Dst | Operand::Src) {
            *operand = operand.checked_add(base)?;
        }
    }
    Some(i)
}

/// Returns the registers with `this` and the arguments of a call.
fn arguments(i: &Instruction) -> std::ops::Range<u16> {
    let first = i.narrow[2];
    first..first + i.words[0] as u16 + u16::from(i.op == Op::CallMethod)
}

/// Returns the registers of a function that it can read before it writes to them, apart from
/// the first `passed`. Returns `None` for jumps backward.
fn read_before_written(function: &LoopFunction<'_>, passed: u32) -> Option<Vec<u16>> {
    let words = function.request.words;
    let decode = |offset| Instruction::decode(words, offset);
    let is_passed: Vec<_> = (0..function.registers).map(|r| r < passed).collect();
    let mut written: HashMap<u32, Vec<bool>> = HashMap::from([(0, is_passed)]);
    let mut result = Vec::new();
    for i in std::iter::successors(decode(0), |previous| decode(previous.end)) {
        let Some(mut state) = written.remove(&i.offset) else {
            continue;
        };
        let (mut reads, write) = operands(&i);
        if is_call(i.op) {
            reads.extend(arguments(&i));
        }
        for register in reads {
            if !state[usize::from(register)] && !result.contains(&register) {
                result.push(register);
            }
        }
        if let Some(register) = write {
            state[usize::from(register)] = true;
        }
        let has_target = i.op.word_operands().first() == Some(&Operand::Target);
        let target = has_target.then_some(i.words[0]);
        if target.is_some_and(|target| target <= i.offset) {
            return None;
        }
        let ends = matches!(
            i.op,
            Op::Jump | Op::Return | Op::ReturnUndefined | Op::Throw
        );
        for next in target.into_iter().chain((!ends).then_some(i.end)) {
            let joined = written.entry(next).or_insert_with(|| state.clone());
            for (joined, new) in joined.iter_mut().zip(&state) {
                *joined &= *new;
            }
        }
    }
    Some(result)
}

fn is_call(op: Op) -> bool {
    matches!(op, Op::Call | Op::CallMethod | Op::New)
}

impl<'a> Compiler<'a> {
    /// Adds the instructions between two positions, with those of the functions they call.
    fn add_function(&mut self, function: usize, start: u32, end: u32) -> Option<()> {
        let part = &self.request.functions[function];
        let words = part.request.words;
        let base = self.sites[function].base;
        let decode = |offset| Instruction::decode(words, offset);
        let instructions = std::iter::successors(decode(start), |previous| decode(previous.end));
        for original in instructions.take_while(|i| i.offset <= end) {
            let i = move_operands(original, base)?;
            let callee = part
                .calls
                .iter()
                .find(|(position, _)| *position == i.offset);
            let step = match (i.op, callee.map(|(_, callee)| *callee)) {
                (_, Some(LoopCallee::Unknown)) => Step::Leave { is_expected: false },
                (Op::Call | Op::CallMethod, Some(LoopCallee::Native)) => Step::CallNative,
                (_, Some(LoopCallee::Function(callee))) => Step::Enter(callee),
                (Op::CheckConstructs, _) if self.constructs(function) => Step::Nothing,
                (Op::CheckConstructs, _) => Step::Leave { is_expected: false },
                (Op::Throw, _) => Step::Leave { is_expected: false },
                (Op::Return | Op::ReturnUndefined, _) if function == 0 => {
                    Step::Leave { is_expected: true }
                }
                (Op::Return | Op::ReturnUndefined, _) => Step::Return,
                (Op::Loop, _) if function != 0 => return None,
                _ if is_supported(&i) => Step::Normal,
                _ => return None,
            };
            self.nodes.push(Node { i, function, step });
            if self.nodes.len() > MAX_INSTRUCTIONS {
                return None;
            }
            if let Step::Enter(callee) = step {
                let inner = &self.request.functions[callee];
                let callee_base = usize::from(base) + part.registers as usize + HEADER_WORDS;
                self.sites[callee] = Site {
                    base: u16::try_from(callee_base).ok()?,
                    call: Some((function, original)),
                };
                let end = callee_base + inner.registers as usize;
                self.count = self.count.max(end);
                // All registers must have a small offset.
                if end > MAX_REGISTERS {
                    return None;
                }
                let passed = i.words[0].min(inner.params);
                self.undefined[callee] = read_before_written(inner, passed)?;
                self.add_function(callee, 0, u32::MAX)?;
            }
        }
        Some(())
    }

    /// Whether a function is there because of `new`.
    fn constructs(&self, function: usize) -> bool {
        let call = self.sites[function].call;
        call.is_some_and(|(_, call)| call.op == Op::New)
    }

    /// Returns the registers of a function, as registers of the first frame.
    fn registers(&self, function: usize) -> std::ops::Range<u16> {
        let base = self.sites[function].base;
        base..base + self.request.functions[function].registers as u16
    }

    /// Returns the registers that a call copies, with where they go.
    fn parameters(&self, i: &Instruction, callee: usize) -> impl Iterator<Item = (u16, u16)> {
        let params = self.request.functions[callee].params as u16;
        let to = self.registers(callee).take(usize::from(params));
        let skipped = usize::from(i.op == Op::CallMethod);
        arguments(i).skip(skipped).zip(to)
    }

    fn part(&self) -> &'a LoopFunction<'a> {
        &self.request.functions[self.function]
    }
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
            | Op::LoadThis
            | Op::LoadOuterEnv
            | Op::NewObject
            | Op::DefineNamed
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
        | Op::LoadThis
        | Op::LoadOuterEnv
        | Op::NewObject
        | Op::GetGlobal => (vec![], Some(a)),
        Op::Move
        | Op::Increment
        | Op::Decrement
        | Op::ToNumber
        | Op::ToNumeric
        | Op::Not
        | Op::GetEnv
        | Op::GetNamed => (vec![b], Some(a)),
        Op::Jump | Op::Loop | Op::ReturnUndefined | Op::CheckConstructs => (vec![], None),
        Op::JumpIfTrue
        | Op::JumpIfFalse
        | Op::CheckInitialized
        | Op::SetGlobal
        | Op::Return
        | Op::Throw => (vec![a], None),
        Op::SetEnv => (vec![a, c], None),
        Op::SetOuter => (vec![c], None),
        Op::SetNamed | Op::DefineNamed => (vec![a, b], None),
        Op::SetKeyed => (vec![a, b, c], None),
        _ => (vec![b, c], Some(a)),
    }
}

impl Compiler<'_> {
    /// Gives the registers of the processor to the registers of the frame that the loop uses
    /// most. Each can get one of both kinds, as its type can change.
    fn assign_registers(&mut self) {
        let count = self.count;
        let mut uses = vec![0_usize; count];
        for node in &self.nodes {
            let i = &node.i;
            let mut used = Vec::new();
            match node.step {
                Step::Normal => {
                    let (reads, write) = operands(i);
                    used.extend(reads.into_iter().chain(write));
                }
                Step::Enter(callee) => {
                    used.extend(self.parameters(i, callee).flat_map(|(from, to)| [from, to]));
                }
                Step::Return if i.op == Op::Return => used.push(i.narrow[0]),
                Step::Return | Step::CallNative | Step::Nothing | Step::Leave { .. } => {}
            }
            let is_arithmetic = !matches!(
                i.op,
                Op::GetNamed | Op::SetNamed | Op::GetEnv | Op::SetEnv | Op::GetGlobal
            );
            for register in used {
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
        (self.ints, self.floats) = (ints, floats);
    }
}

// Types

impl Compiler<'_> {
    /// Whether earlier code gave up at the instruction. Then it calculates with doubles.
    fn has_failed(&self, node: &Node) -> bool {
        self.request
            .failed
            .contains(&(node.function, node.i.offset))
    }

    /// Whether an addition has got something else than numbers.
    fn may_add_strings(&self, node: &Node, state: &State) -> bool {
        let [_, b, c] = node.i.narrow.map(usize::from);
        let is_number = state[b] != Place::Frame && state[c] != Place::Frame;
        node.i.op == Op::Add && !is_number && self.has_failed(node)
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
        let mut state: State = kinds
            .map(|(kind, register)| match kind {
                Kind::Int32 => self.fit(register, Place::Int),
                Kind::Double => self.fit(register, Place::Float),
                Kind::Other => Place::Frame,
            })
            .collect();
        state.resize(self.count, Place::Frame);
        state
    }

    /// Finds out where everything is before each instruction, until nothing changes.
    fn infer(&mut self) {
        let mut open = vec![0];
        self.states[0] = Some(self.initial_state());
        while let Some(at) = open.pop() {
            let mut state = self.states[at].clone().expect("something led here");
            self.transfer(&self.nodes[at], &mut state);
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
        let node = &self.nodes[at];
        let i = &node.i;
        match node.step {
            Step::Leave { .. } => return Vec::new(),
            Step::Return => return vec![self.index[&self.way_back(node.function)]],
            Step::Normal | Step::Nothing | Step::Enter(_) | Step::CallNative => {}
        }
        let target = || self.index.get(&(node.function, i.words[0])).copied();
        let next = || Some(at + 1).filter(|next| *next < self.nodes.len());
        let (a, b) = match i.op {
            Op::Jump | Op::Loop => (target(), None),
            Op::JumpIfTrue | Op::JumpIfFalse => (target(), next()),
            _ => (next(), None),
        };
        a.into_iter().chain(b).collect()
    }

    /// Returns where the caller of a function goes on.
    fn way_back(&self, function: usize) -> (usize, u32) {
        let (caller, call) = self.sites[function].call.expect("it was called");
        (caller, call.end)
    }

    /// Returns the register for the result of a function.
    fn result_of(&self, function: usize) -> u16 {
        let (caller, call) = self.sites[function].call.expect("it was called");
        self.sites[caller].base + call.narrow[0]
    }

    /// Changes the state the way the instruction does.
    fn transfer(&self, node: &Node, state: &mut State) {
        let i = &node.i;
        match node.step {
            Step::Normal => {}
            Step::Nothing | Step::Leave { .. } => return,
            Step::CallNative => {
                state[usize::from(i.narrow[0])] = Place::Frame;
                return;
            }
            Step::Enter(callee) => {
                for (from, to) in self.parameters(i, callee) {
                    state[usize::from(to)] = self.fit(to, state[usize::from(from)]);
                }
                return;
            }
            Step::Return => {
                let place = if i.op == Op::Return && !self.constructs(node.function) {
                    state[usize::from(i.narrow[0])]
                } else {
                    Place::Frame
                };
                // Nothing needs the registers of the function any more.
                for register in self.registers(node.function) {
                    state[usize::from(register)] = Place::Frame;
                }
                let dst = self.result_of(node.function);
                state[usize::from(dst)] = self.fit(dst, place);
                return;
            }
        }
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
            Op::LoadConst => {
                let constants = self.request.functions[node.function].request.constants;
                number(constants[i.words[0] as usize])
            }
            Op::Add | Op::Sub | Op::Mul
                if (state[b], state[c]) == (Place::Int, Place::Int) && !self.has_failed(node) =>
            {
                Place::Int
            }
            Op::Add if self.may_add_strings(node, state) => Place::Frame,
            Op::Add | Op::Sub | Op::Mul | Op::Div => Place::Float,
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr => Place::Int,
            Op::Increment | Op::Decrement | Op::ToNumber | Op::ToNumeric => {
                if state[b] == Place::Int && !self.has_failed(node) {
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
        self.labels = self.nodes.iter().map(|_| self.asm.label()).collect();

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
        for at in 0..self.nodes.len() {
            self.function = self.nodes[at].function;
            let label = self.labels[at];
            self.asm.bind(label);
            if let Some(state) = self.states[at].clone() {
                let give_up_at = self.request.give_up_at;
                if give_up_at.is_some_and(|wanted| wanted % self.nodes.len() == at) {
                    let exit = self.exit(&state, self.nodes[at].i.offset);
                    self.asm.jump(exit);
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
            self.leave(&exit);
        }
        let memory = CodeMemory::new(&self.asm.finish()?)?;
        Some(OptimizedLoop {
            enter: memory.address(0).addr(),
            memory: Box::new(memory),
            words: self.count,
        })
    }

    fn int(&self, register: u16) -> Reg {
        self.ints[usize::from(register)].expect("the state is only possible with one")
    }

    fn float(&self, register: u16) -> Float {
        self.floats[usize::from(register)].expect("the state is only possible with one")
    }

    /// Puts all numbers back, and returns to the interpreter.
    fn leave(&mut self, exit: &Exit) {
        for (place, register) in exit.state.iter().zip(0..) {
            if *place != Place::Frame {
                self.boxed(Reg(9), register, *place);
                self.asm.store(Reg(9), FRAME, offset(register));
            }
        }
        // For an exception, the frames are already there.
        if exit.position != THROWN {
            self.create_frames(exit.function);
        }
        let mut function = exit.function as u32;
        if exit.is_expected {
            function |= EXPECTED;
        }
        let result = u64::from(exit.position) | u64::from(function) << 32;
        self.asm.mov_imm(Reg(0), result);
        self.asm.restore_all_registers();
        self.asm.ret();
    }

    /// Returns a label that leaves the loop at `position`, with everything as in `state`,
    /// because a guess was wrong.
    fn exit(&mut self, state: &State, position: u32) -> Label {
        self.add_exit(state, position, false)
    }

    fn add_exit(&mut self, state: &State, position: u32, is_expected: bool) -> Label {
        let label = self.asm.label();
        self.exits.push(Exit {
            label,
            state: state.clone(),
            position,
            function: self.function,
            is_expected,
        });
        label
    }

    /// Calculates the address of a register of the first frame.
    fn address(&mut self, dst: Reg, register: u16) {
        self.asm.mov_imm(dst, offset(register) as u64);
        self.asm.add(dst, FRAME, dst);
    }

    /// Completes the frames of a function and its callers up to the first one, which calls
    /// left out apart from `this` and the callee. Leaves registers 0 to 8 alone.
    fn create_frames(&mut self, function: usize) {
        let Some((caller, call)) = self.sites[function].call else {
            return;
        };
        self.fill_header(caller, call, function);
        self.set_top(function);
    }

    fn fill_header(&mut self, caller: usize, call: Instruction, function: usize) {
        if let Some((outer, call)) = self.sites[caller].call {
            self.fill_header(outer, call, caller);
        }
        let caller_base = self.sites[caller].base;
        self.asm.mov_imm(Reg(9), call.offset.into());
        self.store_header(caller, SAVED_PC, Reg(9));
        self.address(Reg(9), caller_base);
        self.store_header(function, CALLER, Reg(9));
        let return_to = u64::from(call.end) | u64::from(call.narrow[0]) << 32;
        if call.op == Op::New {
            let base = usize::from(self.sites[function].base);
            self.asm.load(Reg(9), FRAME, (base - CALLEE) * 8);
        } else {
            self.asm.mov_imm(Reg(9), Value::UNDEFINED.to_bits());
        }
        self.store_header(function, NEW_TARGET, Reg(9));
        for (word, value) in [
            (ARGUMENT_COUNT, call.words[0].into()),
            (CODE, self.request.functions[function].code),
            (RETURN, return_to),
            (SAVED_PC, 0),
        ] {
            self.asm.mov_imm(Reg(9), value);
            self.store_header(function, word, Reg(9));
        }
    }

    /// Makes the frame of a function the current one.
    fn set_top(&mut self, function: usize) {
        let helpers = self.part().request.helpers;
        let registers = self.registers(function);
        self.address(Reg(9), registers.end);
        self.asm.store(Reg(9), VM, helpers.vm_stack_top);
        self.address(Reg(9), registers.start);
        self.asm.store(Reg(9), VM, helpers.vm_top_frame);
    }

    /// Stores a word of the header of a function's frame.
    fn store_header(&mut self, function: usize, word: usize, src: Reg) {
        match usize::from(self.sites[function].base) {
            0 => self.asm.store_below(src, FRAME, word),
            base => self.asm.store(src, FRAME, (base - word) * 8),
        }
    }

    /// Loads a word of the header of the current function's frame.
    fn load_header(&mut self, dst: Reg, word: usize) {
        match usize::from(self.sites[self.function].base) {
            0 => self.asm.load_below(dst, FRAME, word),
            base => self.asm.load(dst, FRAME, (base - word) * 8),
        }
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

    /// Returns a label that leads to a position of the function, in or outside of the loop.
    fn way_to(&mut self, state: &State, position: u32) -> Label {
        match self.index.get(&(self.function, position)) {
            Some(&target) => self.way_to_node(state, target),
            None => self.add_exit(state, position, true),
        }
    }

    fn way_to_node(&mut self, state: &State, target: usize) -> Label {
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
        match self.states.get(at + 1) {
            Some(Some(expected)) if expected == state => {}
            Some(Some(_)) => {
                let way = self.way_to_node(state, at + 1);
                self.asm.jump(way);
            }
            _ => {
                let way = self.way_to(state, self.nodes[at].i.end);
                self.asm.jump(way);
            }
        }
    }

    fn instruction(&mut self, at: usize, state: &State) {
        let node = self.nodes[at];
        let i = node.i;
        let [a, b, c] = i.narrow;
        let place = |register: u16| state[usize::from(register)];
        let request = &self.part().request;
        let helpers = request.helpers;
        let mut after = state.clone();
        self.transfer(&node, &mut after);
        match node.step {
            Step::Normal => {}
            Step::Nothing => {
                self.fall_through(at, &after);
                return;
            }
            Step::Leave { is_expected } => {
                let exit = self.add_exit(state, i.offset, is_expected);
                self.asm.jump(exit);
                return;
            }
            Step::Return => {
                let dst = self.result_of(node.function);
                if self.constructs(node.function) {
                    let (this, done) = (self.asm.label(), self.asm.label());
                    if i.op == Op::Return && place(a) == Place::Frame {
                        self.asm.load(Reg(0), FRAME, offset(a));
                        self.unless_object(Reg(0), this);
                        self.asm.jump(done);
                    }
                    self.asm.bind(this);
                    self.load_header(Reg(0), THIS);
                    self.asm.bind(done);
                    self.write_value(dst, Reg(0));
                } else if i.op == Op::Return {
                    self.move_register(dst, a, state);
                } else {
                    self.load_value(dst, Value::UNDEFINED);
                }
                let target = self.index[&self.way_back(node.function)];
                let way = self.way_to_node(&after, target);
                self.asm.jump(way);
                return;
            }
            Step::Enter(callee) => {
                self.enter(&i, callee, state);
                self.fall_through(at, &after);
                return;
            }
            Step::CallNative => {
                self.call_native(&i, state);
                self.fall_through(at, &after);
                return;
            }
        }
        match i.op {
            Op::Move => self.move_register(a, b, state),
            Op::LoadThis => {
                self.load_header(Reg(0), THIS);
                if !request.strict {
                    let exit = self.exit(state, i.offset);
                    self.unless_object(Reg(0), exit);
                }
                self.write_value(a, Reg(0));
            }
            Op::NewObject => {
                let (slow, done) = (self.asm.label(), self.asm.label());
                objects::new_object(&mut self.asm, helpers, slow);
                self.asm.jump(done);
                self.asm.bind(slow);
                self.create_frames(self.function);
                self.asm.mov(Reg(0), VM);
                self.call(helpers.new_object as usize);
                self.drop_frames();
                self.asm.bind(done);
                self.write_value(a, Reg(0));
            }
            Op::DefineNamed => {
                let (slow, done) = (self.asm.label(), self.asm.label());
                let ic = request.ics[i.words[1] as usize];
                let key = request.keys + i.words[0] as usize * helpers.key_size;
                self.boxed(Reg(15), b, place(b));
                self.asm.load(Reg(0), FRAME, offset(a));
                self.asm.mov_imm(Reg(1), ic as u64);
                objects::add_property(&mut self.asm, helpers, false, slow);
                self.asm.jump(done);
                self.asm.bind(slow);
                self.create_frames(self.function);
                self.asm.mov(Reg(0), VM);
                self.asm.load(Reg(1), FRAME, offset(a));
                self.asm.mov(Reg(2), Reg(15));
                self.asm.mov_imm(Reg(3), ic as u64);
                self.asm.mov_imm(Reg(4), key as u64);
                self.call(helpers.define_named as usize);
                self.drop_frames();
                self.asm.bind(done);
            }
            Op::Add if self.may_add_strings(&node, state) => {
                let exit = self.exit(state, i.offset);
                let (slow, done) = (self.asm.label(), self.asm.label());
                let x = self.read_float(Float(0), b, state, slow);
                let y = self.read_float(Float(1), c, state, slow);
                self.asm.fadd(Float(0), x, y);
                self.box_float(Reg(0), Float(0));
                self.asm.jump(done);
                self.asm.bind(slow);
                self.create_frames(self.function);
                self.boxed(Reg(1), b, place(b));
                self.boxed(Reg(2), c, place(c));
                self.asm.mov(Reg(0), VM);
                self.call(helpers.add_strings as usize);
                self.drop_frames();
                self.asm.cmp(Reg(0), ZERO);
                self.asm.jump_if(Cond::Eq, exit);
                self.asm.bind(done);
                self.write_value(a, Reg(0));
            }
            Op::LoadOuterEnv => {
                self.load_header(Reg(0), CALLEE);
                self.call(helpers.outer_environment as usize);
                self.write_value(a, Reg(0));
            }
            Op::LoadInt => {
                self.asm.mov_imm(Reg(10), i.words[0].into());
                self.write_int(a, Reg(10));
            }
            Op::LoadConst => {
                let value = request.constants[i.words[0] as usize];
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
            Op::Add | Op::Sub | Op::Mul | Op::Div => self.arithmetic(&node, state),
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
                if place(b) == Place::Int && !self.has_failed(&node) {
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
                if place(b) == Place::Int && !self.has_failed(&node) {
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
                // The interpreter does the first change since a collection.
                let exit = self.add_exit(state, i.offset, true);
                self.boxed(Reg(10), c, place(c));
                self.asm.load(Reg(9), FRAME, offset(a));
                self.check_dirty(Reg(9), helpers.environment_dirty, exit);
                self.asm.load(Reg(9), Reg(9), helpers.environment_slots);
                self.asm.store(Reg(10), Reg(9), offset(b));
            }
            Op::GetOuter => {
                self.load_header(Reg(0), CALLEE);
                self.asm.mov_imm(Reg(1), b.into());
                self.asm.mov_imm(Reg(2), c.into());
                self.call(helpers.get_outer as usize);
                self.write_value(a, Reg(0));
            }
            Op::SetOuter => {
                self.boxed(Reg(3), c, place(c));
                self.load_header(Reg(0), CALLEE);
                self.asm.mov_imm(Reg(1), a.into());
                self.asm.mov_imm(Reg(2), b.into());
                self.call(helpers.set_outer as usize);
            }
            Op::GetGlobal => {
                let exit = self.exit(state, i.offset);
                self.asm.mov(Reg(0), VM);
                let index = request.globals[i.words[0] as usize];
                self.asm.mov_imm(Reg(1), index.into());
                self.call(helpers.get_global as usize);
                self.write_unless_empty(a, exit);
            }
            Op::SetGlobal => {
                let exit = self.exit(state, i.offset);
                self.boxed(Reg(2), a, place(a));
                self.asm.mov(Reg(0), VM);
                let index = request.globals[i.words[0] as usize];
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
        let Some(node) = self.nodes.get(at + 1).copied() else {
            return false;
        };
        let next = node.i;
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

    fn move_register(&mut self, dst: u16, src: u16, state: &State) {
        match state[usize::from(src)] {
            Place::Frame => {
                self.asm.load(Reg(9), FRAME, offset(src));
                self.write_value(dst, Reg(9));
            }
            Place::Int => {
                let src = self.int(src);
                self.write_int(dst, src);
            }
            Place::Float => {
                let src = self.float(src);
                self.write_float(dst, src);
            }
        }
    }

    fn unless_object(&mut self, value: Reg, otherwise: Label) {
        let helpers = self.part().request.helpers;
        objects::unless_object(&mut self.asm, helpers, value, otherwise);
    }

    /// Undoes [`Self::create_frames`] after a helper. Leaves its result alone.
    fn drop_frames(&mut self) {
        if self.function != 0 {
            self.set_top(0);
        }
    }

    /// Goes on in a function that is a part of the loop, if the callee has its code.
    fn enter(&mut self, i: &Instruction, callee: usize, state: &State) {
        let helpers = self.part().request.helpers;
        let exit = self.exit(state, i.offset);
        let [_, b, c] = i.narrow;
        let function = Reg(10);
        self.boxed(function, b, state[usize::from(b)]);
        self.unless_object(function, exit);
        self.asm.load8(Reg(9), function, helpers.object_tag);
        self.asm.mov_imm(Reg(12), helpers.function_tag.into());
        self.asm.cmp(Reg(9), Reg(12));
        self.asm.jump_if(Cond::Ne, exit);
        self.asm.load(Reg(9), function, helpers.function_code);
        self.asm
            .mov_imm(Reg(12), self.request.functions[callee].code);
        self.asm.cmp(Reg(9), Reg(12));
        self.asm.jump_if(Cond::Ne, exit);
        self.store_header(callee, CALLEE, function);
        if i.op == Op::New {
            self.create_this(i, state);
            self.asm.mov(Reg(9), Reg(0));
        } else if i.op == Op::CallMethod {
            self.boxed(Reg(9), c, state[usize::from(c)]);
        } else {
            self.asm.mov_imm(Reg(9), Value::UNDEFINED.to_bits());
        }
        self.store_header(callee, THIS, Reg(9));
        let parameters: Vec<_> = self.parameters(i, callee).collect();
        for (from, to) in parameters {
            self.move_register(to, from, state);
        }
        let base = self.sites[callee].base;
        for register in self.undefined[callee].clone() {
            self.load_value(base + register, Value::UNDEFINED);
        }
    }

    /// Creates the object for `new` with the function in register 10. The result is in
    /// register 0.
    fn create_this(&mut self, i: &Instruction, state: &State) {
        let request = &self.part().request;
        let helpers = request.helpers;
        let thrown = self.exit(state, THROWN);
        let (slow, done) = (self.asm.label(), self.asm.label());
        let ic = request.call_ics + i.words[1] as usize * helpers.call_ic_size;
        self.asm.mov_imm(Reg(11), ic as u64);
        objects::new_instance(&mut self.asm, helpers, slow);
        self.asm.jump(done);
        self.asm.bind(slow);
        self.create_frames(self.function);
        self.asm.mov_imm(Reg(9), i.offset.into());
        self.store_header(self.function, SAVED_PC, Reg(9));
        let callee = i.narrow[1];
        self.boxed(Reg(1), callee, state[usize::from(callee)]);
        self.asm.mov(Reg(0), VM);
        self.asm.mov_imm(Reg(2), ic as u64);
        self.call(helpers.new_instance as usize);
        self.asm.mov_imm(Reg(9), CallResult::THROWN as u64);
        self.asm.cmp(Reg(0), Reg(9));
        self.asm.jump_if(Cond::Eq, thrown);
        self.drop_frames();
        self.asm.mov(Reg(0), Reg(1));
        self.asm.bind(done);
    }

    /// Calls a function of the engine. It can run JS, collect garbage and throw.
    fn call_native(&mut self, i: &Instruction, state: &State) {
        let request = &self.part().request;
        let helpers = request.helpers;
        let exit = self.exit(state, i.offset);
        let thrown = self.exit(state, THROWN);
        let [a, b, c] = i.narrow;
        let base = self.sites[self.function].base;
        for register in arguments(i) {
            let place = state[usize::from(register)];
            if place != Place::Frame {
                self.boxed(Reg(9), register, place);
                self.asm.store(Reg(9), FRAME, offset(register));
            }
        }
        self.create_frames(self.function);
        self.boxed(Reg(2), b, state[usize::from(b)]);
        self.asm.mov(Reg(0), VM);
        self.address(Reg(1), base);
        let kind = if i.op == Op::CallMethod {
            CallKind::Method
        } else {
            CallKind::Function
        };
        let ic = request.call_ics + i.words[1] as usize * helpers.call_ic_size;
        for (register, value) in [
            (3, u64::from(c - base)),
            (4, u64::from(i.words[0]) | (kind as u64) << 32),
            (5, u64::from(i.offset) | u64::from(i.end) << 32),
            (6, u64::from(a - base)),
            (7, ic as u64),
        ] {
            self.asm.mov_imm(Reg(register), value);
        }
        self.call(helpers.call_native as usize);
        self.asm.mov_imm(Reg(9), CallResult::THROWN as u64);
        self.asm.cmp(Reg(0), Reg(9));
        self.asm.jump_if(Cond::Eq, thrown);
        self.drop_frames();
        self.asm.mov_imm(Reg(9), CallResult::EXIT as u64);
        self.asm.cmp(Reg(0), Reg(9));
        self.asm.jump_if(Cond::Eq, exit);
        self.write_value(a, Reg(1));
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

    fn arithmetic(&mut self, node: &Node, state: &State) {
        let i = &node.i;
        let exit = self.exit(state, i.offset);
        let [a, b, c] = i.narrow;
        let places = (state[usize::from(b)], state[usize::from(c)]);
        if places == (Place::Int, Place::Int) && i.op != Op::Div && !self.has_failed(node) {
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
        let request = &self.part().request;
        let helpers = request.helpers;
        let exit = self.exit(state, i.offset);
        let (slow, done) = (self.asm.label(), self.asm.label());
        let [a, b, _] = i.narrow;
        let is_get = i.op == Op::GetNamed;
        let base_register = if is_get { b } else { a };
        let (base, ic, slot, slots) = (Reg(0), Reg(1), Reg(10), Reg(11));
        self.boxed(base, base_register, state[usize::from(base_register)]);
        let address = request.ics[i.words[1] as usize];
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
        let other = if is_get { slow } else { self.asm.label() };
        self.asm.jump_if(Cond::Ne, other);
        if is_get {
            self.asm.load(slot, ic, helpers.ic_fast_slot);
            self.asm.load(slots, base, helpers.object_slots);
            self.asm.load_indexed(Reg(9), slots, slot);
            self.write_value(a, Reg(9));
        } else {
            self.check_dirty(base, helpers.object_dirty, slow);
            self.boxed(Reg(9), b, state[usize::from(b)]);
            self.asm.load(slot, ic, helpers.ic_fast_slot);
            self.asm.load(slots, base, helpers.object_slots);
            self.asm.store_indexed(Reg(9), slots, slot);
        }
        self.asm.jump(done);
        if !is_get {
            self.asm.bind(other);
            self.boxed(Reg(15), b, state[usize::from(b)]);
            objects::add_property(&mut self.asm, helpers, true, slow);
            self.asm.jump(done);
        }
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
