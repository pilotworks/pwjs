//! The instructions of a loop, with those of the functions that become a part of it, and the
//! types of the registers.

use std::collections::HashMap;
use std::ops::Range;

use pwjs_bytecode::{Instruction, Op, Operand};
use pwjs_runtime::Value;
use pwjs_runtime::jit::{
    Class, Failure, Intrinsic, Kind, LoopCallee, LoopFunction, LoopRequest, OtherFunction, Property,
};

use super::live::{Live, live_registers};
use crate::baseline::HEADER_WORDS;

/// Bigger loops are not worth the time.
const MAX_INSTRUCTIONS: usize = 600;
const MAX_INSTRUCTIONS_IN_UNIT: usize = 1200;
/// All registers must have a small offset.
const MAX_REGISTERS: usize = 4000;

/// What is known about the value in a register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Type {
    Int,
    /// A number, which can be an integer.
    Double,
    Any,
}

impl Type {
    /// Returns the type that covers both.
    pub fn join(self, other: Self) -> Self {
        match (self, other) {
            (a, b) if a == b => a,
            (Self::Any, _) | (_, Self::Any) => Self::Any,
            _ => Self::Double,
        }
    }
}

/// What to do for an instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// What the interpreter does.
    Normal,
    /// What this checks is known already.
    Nothing,
    /// Call this function, whose instructions come next. `class` is for `new`.
    Enter { callee: usize, class: Option<Class> },
    /// Go on if the callee is this function, and otherwise with the instruction at this index.
    Choose { callee: usize, other: usize },
    /// Return from a function that is a part of the loop.
    Return,
    /// Call a function of the engine.
    CallNative,
    /// Do what this function of the engine would, which is given as a value.
    Intrinsic { function: u64, intrinsic: Intrinsic },
    /// Nothing that this compiler can do. That is fine if no code gets there, such as in the
    /// handler of an exception.
    Unsupported,
    // The next ones are only for units.
    /// Call a function that is not a part of the unit.
    Call,
    /// Let the interpreter do it, and go on afterwards.
    Interpret,
    /// Return from the function of the unit.
    Finish,
    /// Leave the loop. This never happened before, or it ends the loop anyway.
    Leave { is_expected: bool },
}

/// An instruction. Its operands are registers of the first frame, also in other functions.
#[derive(Clone, Copy)]
pub struct Node {
    pub i: Instruction,
    /// The index of its function.
    pub function: usize,
    pub step: Step,
}

/// Where a function is in the loop.
#[derive(Clone, Copy, Default)]
pub struct Site {
    /// Its register 0, as a register of the first frame.
    pub base: u16,
    /// The caller, and the call as it is in the bytecode.
    pub call: Option<(usize, Instruction)>,
}

pub struct Program<'a> {
    pub request: &'a LoopRequest<'a>,
    pub nodes: Vec<Node>,
    /// The index of the instruction to start with.
    pub first: usize,
    pub sites: Vec<Site>,
    /// How many registers there are, with those of all functions.
    pub count: usize,
    /// The index of the instruction at each position of a function.
    pub index: HashMap<(usize, u32), usize>,
    /// The types before each instruction. `None` if nothing leads there.
    pub types: Vec<Option<Vec<Type>>>,
    pub live: Vec<Live>,
    /// The code cells of functions that must not become a part of a unit.
    banned: &'a [u64],
}

/// Finds what belongs to an instruction in a list that is sorted by position.
fn find_at<T: Copy>(list: &[(u32, T)], position: u32) -> Option<T> {
    let at = list.binary_search_by_key(&position, |(other, _)| *other);
    Some(list[at.ok()?].1)
}

pub fn is_call(op: Op) -> bool {
    matches!(op, Op::Call | Op::CallMethod | Op::New | Op::SuperCall)
}

pub fn is_supported(i: &Instruction) -> bool {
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
            | Op::Rem
            | Op::BitAnd
            | Op::BitOr
            | Op::BitXor
            | Op::Shl
            | Op::Shr
            | Op::UShr
            | Op::Negate
            | Op::BitNot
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
            | Op::Eq
            | Op::NotEq
            | Op::Not
            | Op::Jump
            | Op::Loop
            | Op::JumpIfTrue
            | Op::JumpIfFalse
            | Op::JumpIfNullish
            | Op::JumpIfNotNullish
            | Op::JumpIfNotUndefined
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
            | Op::LoadCallee
            | Op::NewArray
            | Op::DefineElement
            | Op::ArrayPush
            | Op::ArrayHole
            | Op::GetIterator
            | Op::IteratorNext
            | Op::IteratorClose
            | Op::NewClosure
            | Op::NewEnv
            | Op::CopyEnv
            | Op::LoadNewTarget
            | Op::LoadHomeObject
            | Op::GetSuperConstructor
            | Op::CheckSuperNotCalled
            | Op::InitializeInstance
            | Op::ConstructorResult
            | Op::LoadSuperBase
            | Op::GetSuper
            | Op::GetPrivate
            | Op::SetPrivate
    )
}

/// Changes the operands that are registers to those of the first frame.
fn move_operands(mut i: Instruction, base: u16) -> Option<Instruction> {
    for (operand, kind) in i.narrow.iter_mut().zip(i.op.narrow_operands()) {
        if matches!(kind, Operand::Dst | Operand::Src) {
            *operand = operand.checked_add(base)?;
        }
    }
    Some(i)
}

/// Whether something comes before the arguments.
pub fn has_extra_argument(i: &Instruction) -> bool {
    matches!(i.op, Op::CallMethod | Op::SuperCall)
}

/// Returns the registers with `this` or `new.target`, if there is one, and the arguments of a
/// call.
pub fn arguments(i: &Instruction) -> Range<u16> {
    let first = i.narrow[2];
    first..first + i.words[0] as u16 + u16::from(has_extra_argument(i))
}

impl<'a> Program<'a> {
    /// Returns the code cells of functions if the problem is that they became a part of a unit.
    pub fn new(request: &'a LoopRequest<'a>, banned: &'a [u64]) -> Result<Self, Vec<u64>> {
        let functions = request.functions.len();
        let mut program = Self {
            request,
            nodes: Vec::new(),
            first: 0,
            banned,
            sites: vec![Site::default(); functions],
            count: request.kinds.len(),
            index: HashMap::new(),
            types: Vec::new(),
            live: Vec::new(),
        };
        let words = request.functions[0].request.words;
        let decode = |offset| Instruction::decode(words, offset);
        let instructions: Vec<_> = match request.unit {
            Some(unit) => unit.positions.iter().copied().filter_map(decode).collect(),
            None => std::iter::successors(decode(request.start), |i| decode(i.end))
                .take_while(|i| i.offset <= request.end)
                .collect(),
        };
        program.add_function(0, instructions).ok_or_else(Vec::new)?;
        for (index, node) in program.nodes.iter().enumerate() {
            // An instruction can take several steps.
            let place = (node.function, node.i.offset);
            program.index.entry(place).or_insert(index);
        }
        program.first = program.index[&(0, request.start)];
        program.types = vec![None; program.nodes.len()];
        program.infer();
        let is_reached = program.types.iter().map(Option::is_some);
        let problems = is_reached
            .zip(&program.nodes)
            .filter(|(is_reached, node)| *is_reached && node.step == Step::Unsupported);
        let problems: Vec<_> = problems.map(|(_, node)| node.function).collect();
        if problems.is_empty() {
            let mut is_used = vec![false; functions];
            program
                .nodes
                .iter()
                .for_each(|node| is_used[node.function] = true);
            let functions = request.functions.iter().zip(is_used);
            let live = functions.map(|(function, is_used)| {
                if is_used {
                    live_registers(function)
                } else {
                    Live::new()
                }
            });
            program.live = live.collect();
            return Ok(program);
        }
        if !program.is_unit() || problems.contains(&0) {
            return Err(Vec::new());
        }
        let codes = problems.iter().map(|function| program.part(*function).code);
        Err(codes.collect())
    }

    pub fn is_unit(&self) -> bool {
        self.request.unit.is_some()
    }

    /// Returns the function that a call always leads to, if it is not a part of the unit.
    pub fn other_function(&self, node: &Node) -> Option<OtherFunction> {
        match find_at(self.part(node.function).calls, node.i.offset)? {
            LoopCallee::Other(function) => Some(function),
            LoopCallee::Function(index) => {
                let part = self.part(index);
                Some(OtherFunction {
                    code: part.code,
                    params: part.params,
                    registers: part.registers,
                })
            }
            _ => None,
        }
    }

    /// Whether a call leads to functions that cannot become a part of the code.
    fn is_banned(&self, callee: LoopCallee) -> bool {
        let is_banned = |index: &usize| self.banned.contains(&self.part(*index).code);
        match callee {
            LoopCallee::Other(_) => true,
            LoopCallee::Function(index) | LoopCallee::Class { index, .. } => is_banned(&index),
            LoopCallee::Several(all) => all.iter().flatten().any(is_banned),
            LoopCallee::Unknown | LoopCallee::Native | LoopCallee::Intrinsic { .. } => false,
        }
    }

    /// Whether a guess about an instruction was wrong before, and another one will not help.
    /// Then its function works better on its own, where that is no reason to leave.
    fn is_hopeless(&self, function: usize, i: &Instruction) -> bool {
        let failure = Failure {
            position: i.offset,
            was_early: false,
        };
        let is_arithmetic = matches!(
            i.op,
            Op::Add | Op::Sub | Op::Mul | Op::Rem | Op::Negate | Op::Increment | Op::Decrement
        );
        let is_number = is_arithmetic || matches!(i.op, Op::UShr | Op::BitOr);
        !is_number && !is_call(i.op) && self.request.failed.contains(&(function, failure))
    }

    /// What to do for an instruction in the function of a unit, if it is not the same as for a
    /// loop.
    fn step_in_unit(&self, i: &Instruction, callee: Option<LoopCallee>) -> Option<Step> {
        Some(match i.op {
            Op::Return | Op::ReturnUndefined => Step::Finish,
            Op::Throw => Step::Leave { is_expected: true },
            Op::CheckConstructs => Step::Normal,
            // The unit starts in the middle of this loop, which would give it two ways in.
            Op::Loop if i.words[0] < self.request.start && self.request.start <= i.offset => {
                Step::Leave { is_expected: true }
            }
            _ if is_call(i.op) => {
                if callee.is_some_and(|callee| !self.is_banned(callee)) {
                    return None;
                }
                // Tier 2 does not do this one either.
                if i.op == Op::SuperCall {
                    Step::Interpret
                } else {
                    Step::Call
                }
            }
            _ if is_supported(i) => return None,
            _ if i.op.word_operands().contains(&Operand::Target) => {
                Step::Leave { is_expected: true }
            }
            _ => Step::Interpret,
        })
    }

    /// Adds instructions of a function, with those of the functions they call.
    fn add_function(&mut self, function: usize, instructions: Vec<Instruction>) -> Option<()> {
        let part = &self.request.functions[function];
        let base = self.sites[function].base;
        for original in instructions {
            if self.nodes.len() > self.max_instructions() {
                return None;
            }
            let i = move_operands(original, base)?;
            let callee = find_at(part.calls, i.offset);
            let other = (self.is_unit() && function == 0)
                .then(|| self.step_in_unit(&i, callee))
                .flatten();
            if let Some(step) = other {
                self.nodes.push(Node { i, function, step });
                continue;
            }
            if callee.is_some_and(|callee| self.is_banned(callee)) {
                let step = Step::Unsupported;
                self.nodes.push(Node { i, function, step });
                continue;
            }
            if self.is_unit() && function != 0 && self.is_hopeless(function, &i) {
                let step = Step::Unsupported;
                self.nodes.push(Node { i, function, step });
                continue;
            }
            let step = match (i.op, callee) {
                (_, Some(LoopCallee::Unknown)) => Step::Leave { is_expected: false },
                (_, Some(LoopCallee::Native)) => Step::CallNative,
                (
                    _,
                    Some(LoopCallee::Intrinsic {
                        function,
                        intrinsic,
                    }),
                ) => {
                    let wanted = match intrinsic {
                        Intrinsic::Max | Intrinsic::Min => 2,
                        _ => 1,
                    };
                    // These two are methods.
                    let needs_this =
                        matches!(intrinsic, Intrinsic::ArrayPush | Intrinsic::CharCodeAt);
                    if i.words[0] == wanted && (!needs_this || i.op == Op::CallMethod) {
                        Step::Intrinsic {
                            function,
                            intrinsic,
                        }
                    } else {
                        Step::CallNative
                    }
                }
                // These become several steps below.
                (_, Some(LoopCallee::Several(_) | LoopCallee::Other(_))) => Step::Unsupported,
                (_, Some(LoopCallee::Function(callee))) => Step::Enter {
                    callee,
                    class: None,
                },
                (_, Some(LoopCallee::Class { index, class })) => Step::Enter {
                    callee: index,
                    class: Some(class),
                },
                (Op::CheckConstructs, _) if self.constructs(function) => Step::Nothing,
                (Op::CheckConstructs | Op::Throw, _) => Step::Leave { is_expected: false },
                (Op::Return | Op::ReturnUndefined, _) if function == 0 => {
                    Step::Leave { is_expected: true }
                }
                (Op::Return | Op::ReturnUndefined, _) => Step::Return,
                _ if is_supported(&i) => Step::Normal,
                _ => Step::Unsupported,
            };
            if let Some(LoopCallee::Several(callees)) = callee {
                let callees: Vec<_> = callees.into_iter().flatten().collect();
                for (at, &callee) in callees.iter().enumerate() {
                    let choice = self.nodes.len();
                    let is_last = at + 1 == callees.len();
                    if !is_last {
                        let step = Step::Choose { callee, other: 0 };
                        self.nodes.push(Node { i, function, step });
                    }
                    self.add_call(original, function, callee, None)?;
                    if !is_last {
                        let other = self.nodes.len();
                        self.nodes[choice].step = Step::Choose { callee, other };
                    }
                }
                continue;
            }
            if let Step::Enter { callee, class } = step {
                self.add_call(original, function, callee, class)?;
                continue;
            }
            self.nodes.push(Node { i, function, step });
        }
        Some(())
    }

    fn max_instructions(&self) -> usize {
        if self.is_unit() {
            MAX_INSTRUCTIONS_IN_UNIT
        } else {
            MAX_INSTRUCTIONS
        }
    }

    /// Adds a call, given as it is in the bytecode, and the function it leads to.
    fn add_call(
        &mut self,
        call: Instruction,
        function: usize,
        callee: usize,
        class: Option<Class>,
    ) -> Option<()> {
        let base = self.sites[function].base;
        let step = Step::Enter { callee, class };
        self.nodes.push(Node {
            i: move_operands(call, base)?,
            function,
            step,
        });
        let registers = self.request.functions[function].registers as usize;
        let callee_base = usize::from(base) + registers + HEADER_WORDS;
        let end = callee_base + self.request.functions[callee].registers as usize;
        self.count = self.count.max(end);
        if end > MAX_REGISTERS || self.nodes.len() > self.max_instructions() {
            return None;
        }
        self.sites[callee] = Site {
            base: callee_base as u16,
            call: Some((function, call)),
        };
        let words = self.request.functions[callee].request.words;
        let decode = |offset| Instruction::decode(words, offset);
        let instructions = std::iter::successors(decode(0), |previous| decode(previous.end));
        self.add_function(callee, instructions.collect())
    }

    /// Whether a function is there because of `new`.
    pub fn constructs(&self, function: usize) -> bool {
        let call = self.sites[function].call;
        call.is_some_and(|(_, call)| matches!(call.op, Op::New | Op::SuperCall))
    }

    /// Returns the registers of a function, as registers of the first frame.
    pub fn registers(&self, function: usize) -> Range<u16> {
        let base = self.sites[function].base;
        base..base + self.request.functions[function].registers as u16
    }

    /// Whether a register is a word of the header of a function's frame.
    pub fn is_header(&self, register: u16) -> bool {
        let sites = self.sites.iter().skip(1);
        sites
            .map(|site| usize::from(site.base))
            .any(|base| (base - HEADER_WORDS.min(base)..base).contains(&register.into()))
    }

    /// Returns the registers that a call copies, with where they go.
    pub fn parameters(&self, i: &Instruction, callee: usize) -> impl Iterator<Item = (u16, u16)> {
        let params = self.request.functions[callee].params as usize;
        let to = self.registers(callee).take(params);
        let skipped = usize::from(has_extra_argument(i));
        arguments(i).skip(skipped).zip(to)
    }

    pub fn part(&self, function: usize) -> &'a LoopFunction<'a> {
        &self.request.functions[function]
    }

    pub fn property(&self, node: &Node) -> Property {
        let properties = self.part(node.function).properties;
        find_at(properties, node.i.offset).unwrap_or(Property::Unknown)
    }

    /// Returns where the caller of a function goes on.
    pub fn way_back(&self, function: usize) -> usize {
        let (caller, call) = self.sites[function].call.expect("it was called");
        self.index[&(caller, call.end)]
    }

    /// Returns the register for the result of a function.
    pub fn result_of(&self, function: usize) -> u16 {
        let (caller, call) = self.sites[function].call.expect("it was called");
        self.sites[caller].base + call.narrow[0]
    }

    // Types

    /// Whether earlier code gave up at the instruction. Then it relies on less.
    pub fn has_failed(&self, node: &Node) -> bool {
        let failure = Failure {
            position: node.i.offset,
            was_early: false,
        };
        self.request.failed.contains(&(node.function, failure))
    }

    fn initial_types(&self) -> Vec<Type> {
        let kinds = self.request.kinds.iter();
        let mut types: Vec<_> = kinds
            .map(|kind| match kind {
                Kind::Int32 => Type::Int,
                Kind::Double => Type::Double,
                Kind::Other => Type::Any,
            })
            .collect();
        types.resize(self.count, Type::Any);
        types
    }

    /// Finds the types before each instruction, by following the code until nothing changes.
    fn infer(&mut self) {
        let mut open = vec![self.first];
        self.types[self.first] = Some(self.initial_types());
        while let Some(at) = open.pop() {
            let mut types = self.types[at].clone().expect("something led here");
            self.transfer(&self.nodes[at], &mut types);
            for next in self.successors(at).into_iter().flatten() {
                let joined = match &self.types[next] {
                    None => types.clone(),
                    Some(old) => {
                        let types = old.iter().zip(&types);
                        types.map(|(old, new)| old.join(*new)).collect()
                    }
                };
                if self.types[next].as_ref() != Some(&joined) {
                    self.types[next] = Some(joined);
                    open.push(next);
                }
            }
        }
    }

    /// Whether a unit goes on right after this instruction when the interpreter had to do it.
    /// That is for those where a guess was wrong before. The others start another version.
    pub fn is_resumable(&self, node: &Node) -> bool {
        self.is_unit()
            && node.function == 0
            && matches!(
                node.step,
                Step::Normal | Step::CallNative | Step::Intrinsic { .. }
            )
            && !node.i.op.word_operands().contains(&Operand::Target)
            && self.has_failed(node)
    }

    /// Whether an instruction decides which one comes next.
    pub fn ends_block(&self, node: &Node) -> bool {
        if self.is_resumable(node) {
            return true;
        }
        match node.step {
            Step::Return | Step::Choose { .. } | Step::Leave { .. } | Step::Unsupported => true,
            Step::Call | Step::Interpret | Step::Finish => true,
            Step::Normal => matches!(
                node.i.op,
                Op::Jump
                    | Op::Loop
                    | Op::JumpIfTrue
                    | Op::JumpIfFalse
                    | Op::JumpIfNullish
                    | Op::JumpIfNotNullish
                    | Op::JumpIfNotUndefined
                    | Op::IteratorNext
            ),
            _ => false,
        }
    }

    /// Returns the instructions in the loop that can come next: after a jump, and otherwise.
    fn successors(&self, at: usize) -> [Option<usize>; 2] {
        let node = &self.nodes[at];
        let target = || self.index.get(&(node.function, node.i.words[0])).copied();
        let next = Some(at + 1).filter(|next| *next < self.nodes.len());
        match node.step {
            Step::Leave { .. } | Step::Unsupported | Step::Finish => [None, None],
            Step::Call | Step::Interpret => [None, next],
            Step::Return => [Some(self.way_back(node.function)), None],
            Step::Choose { other, .. } => [Some(other), next],
            Step::Normal if matches!(node.i.op, Op::Jump | Op::Loop) => [target(), None],
            _ if self.is_resumable(node) => [None, next],
            _ if self.ends_block(node) => [target(), next],
            _ => [None, next],
        }
    }

    /// Changes the types the way the instruction does.
    fn transfer(&self, node: &Node, types: &mut [Type]) {
        let i = &node.i;
        let [a, b, c] = i.narrow.map(usize::from);
        match node.step {
            Step::Normal => {}
            Step::Nothing | Step::Choose { .. } | Step::Leave { .. } | Step::Unsupported => return,
            Step::Finish => return,
            Step::Interpret => {
                for (kind, register) in i.op.narrow_operands().iter().zip(i.narrow) {
                    if *kind == Operand::Dst {
                        types[usize::from(register)] = Type::Any;
                    }
                }
                for register in i.more_registers().into_iter().flatten() {
                    types[register as usize] = Type::Any;
                }
                return;
            }
            Step::CallNative | Step::Call => {
                types[a] = Type::Any;
                return;
            }
            Step::Intrinsic { intrinsic, .. } => {
                types[a] = match intrinsic {
                    Intrinsic::ArrayPush | Intrinsic::CharCodeAt => Type::Any,
                    _ => Type::Double,
                };
                return;
            }
            Step::Enter { callee, .. } => {
                for register in self.registers(callee) {
                    types[usize::from(register)] = Type::Any;
                }
                for (from, to) in self.parameters(i, callee) {
                    types[usize::from(to)] = types[usize::from(from)];
                }
                return;
            }
            Step::Return => {
                let result = if i.op == Op::Return && !self.constructs(node.function) {
                    types[a]
                } else {
                    Type::Any
                };
                types[usize::from(self.result_of(node.function))] = result;
                return;
            }
        }
        if i.op == Op::GetIterator {
            types[a..a + 3].fill(Type::Any);
        }
        if i.op == Op::IteratorNext {
            types[a] = Type::Any;
            types[b + 2] = Type::Any;
        }
        let Some(dst) = super::live::written(i) else {
            return;
        };
        let number = |value: Value| {
            if value.as_i32().is_some() {
                Type::Int
            } else if value.as_f64().is_some() {
                Type::Double
            } else {
                Type::Any
            }
        };
        let is_int = |int: bool| {
            if int && !self.has_failed(node) {
                Type::Int
            } else {
                Type::Double
            }
        };
        types[usize::from(dst)] = match i.op {
            Op::Move => types[b],
            Op::LoadInt => Type::Int,
            Op::LoadConst => {
                number(self.part(node.function).request.constants[i.words[0] as usize])
            }
            Op::Add if self.may_add_strings(node, types) => Type::Any,
            Op::Add | Op::Sub | Op::Mul | Op::Rem => {
                is_int((types[b], types[c]) == (Type::Int, Type::Int))
            }
            Op::Div => Type::Double,
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr | Op::BitNot => Type::Int,
            Op::UShr => is_int(true),
            Op::Increment | Op::Decrement | Op::ToNumber | Op::ToNumeric | Op::Negate => {
                is_int(types[b] == Type::Int)
            }
            _ => Type::Any,
        };
    }

    /// Whether an addition has got something else than numbers.
    pub fn may_add_strings(&self, node: &Node, types: &[Type]) -> bool {
        let [_, b, c] = node.i.narrow.map(usize::from);
        let is_number = types[b] != Type::Any && types[c] != Type::Any;
        node.i.op == Op::Add && !is_number && self.has_failed(node)
    }
}
