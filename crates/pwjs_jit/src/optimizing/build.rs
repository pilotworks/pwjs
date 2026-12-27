//! Turns the instructions of a loop into a graph.

use std::collections::HashMap;

use pwjs_bytecode::Op as Code;
use pwjs_runtime::Value;
use pwjs_runtime::jit::{Class, Failure, Intrinsic, Kind, Property};

use super::graph::{Block, BlockId, Call, End, Exit, Graph, Id, Loop, Op, Repr, Snapshot};
use super::nodes::{Node, Program, Step, Type, arguments};
use crate::arm64::Cond;
use crate::baseline::{CALLEE, NEW_TARGET, THIS};

/// What a block is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// Loads what the loop needs from the frame.
    Entry,
    /// Comes before the loop that starts at this instruction.
    Before(usize),
    /// The instructions from this one on.
    Code(usize),
    /// Between a branch and a block that can be reached in other ways too.
    Edge,
    /// Goes on outside of the loop, at this position of a function.
    Leave(usize, u32),
    /// Loads everything again after other code ran, to go on at this instruction.
    Resume(usize),
}

/// The value of each register. `None` if nothing will read it.
type Env = Vec<Option<Id>>;

struct Plan {
    purposes: Vec<Purpose>,
    successors: Vec<Vec<BlockId>>,
    preds: Vec<Vec<BlockId>>,
    code: HashMap<usize, BlockId>,
    before: HashMap<usize, BlockId>,
}

/// Returns the instruction that the code goes to with a jump, or the position outside.
fn target(program: &Program<'_>, node: &Node) -> Result<usize, (usize, u32)> {
    let place = (node.function, node.i.words[0]);
    program.index.get(&place).copied().ok_or(place)
}

impl Plan {
    /// Returns `None` if the loop never gets to its end.
    fn new(program: &Program<'_>) -> Option<Self> {
        let mut plan = Self {
            purposes: vec![Purpose::Entry],
            successors: vec![Vec::new()],
            preds: Vec::new(),
            code: HashMap::new(),
            before: HashMap::new(),
        };
        let is_reached = |at: &usize| program.types[*at].is_some();
        let ends = |at: usize| program.ends_block(&program.nodes[at]);
        for at in (0..program.nodes.len()).filter(is_reached) {
            let node = &program.nodes[at];
            if node.step == Step::Normal && node.i.op == Code::Loop {
                let header = target(program, node).expect("inner loops are complete");
                plan.add_header(header);
            }
        }
        for at in (0..program.nodes.len()).filter(is_reached) {
            if !ends(at) {
                continue;
            }
            let node = &program.nodes[at];
            match node.step {
                Step::Return => plan.add_code(program.way_back(node.function)),
                Step::Choose { other, .. } => {
                    plan.add_code(at + 1);
                    plan.add_code(other);
                }
                Step::Leave { .. } | Step::Unsupported | Step::Finish => {}
                Step::Call | Step::Interpret => plan.add_code(at + 1),
                _ if program.is_resumable(node) => plan.add_code(at + 1),
                _ => {
                    if let Ok(target) = target(program, node) {
                        plan.add_code(target);
                    }
                    if !matches!(node.i.op, Code::Jump | Code::Loop) {
                        plan.add_code(at + 1);
                    }
                }
            }
        }
        let first = match plan.before.get(&program.first) {
            Some(before) => *before,
            // Only a loop has to be one.
            None if program.is_unit() => {
                plan.add_code(program.first);
                plan.code[&program.first]
            }
            None => return None,
        };
        plan.successors[0].push(first);
        for block in 0..plan.purposes.len() {
            match plan.purposes[block] {
                Purpose::Before(header) => {
                    let header = plan.code[&header];
                    plan.successors[block].push(header);
                }
                Purpose::Code(first) => {
                    let mut last = first;
                    while !ends(last) && !plan.code.contains_key(&(last + 1)) {
                        last += 1;
                    }
                    plan.connect(program, block, last);
                }
                _ => {}
            }
        }
        plan.split_edges();
        plan.preds = vec![Vec::new(); plan.purposes.len()];
        for (block, successors) in plan.successors.iter().enumerate() {
            for successor in successors {
                plan.preds[*successor].push(block);
            }
        }
        // The way into a loop comes first.
        let purposes = &plan.purposes;
        for preds in &mut plan.preds {
            preds.sort_by_key(|pred| !matches!(purposes[*pred], Purpose::Before(_)));
        }
        Some(plan)
    }

    fn add(&mut self, purpose: Purpose) -> BlockId {
        self.purposes.push(purpose);
        self.successors.push(Vec::new());
        self.purposes.len() - 1
    }

    fn add_code(&mut self, at: usize) {
        if !self.code.contains_key(&at) {
            let block = self.add(Purpose::Code(at));
            self.code.insert(at, block);
        }
    }

    fn add_header(&mut self, at: usize) {
        self.add_code(at);
        if !self.before.contains_key(&at) {
            let block = self.add(Purpose::Before(at));
            self.before.insert(at, block);
        }
    }

    /// Adds the ways from a block that ends with the instruction `last`.
    fn connect(&mut self, program: &Program<'_>, block: BlockId, last: usize) {
        let node = &program.nodes[last];
        let forward = |plan: &mut Self, target: Result<usize, (usize, u32)>| match target {
            Ok(at) => {
                let before = plan.before.get(&at).copied();
                before.unwrap_or_else(|| plan.code[&at])
            }
            Err((function, position)) => plan.add(Purpose::Leave(function, position)),
        };
        let mut successors = Vec::new();
        match node.step {
            Step::Leave { .. } | Step::Unsupported | Step::Finish => {}
            Step::Call | Step::Interpret => {
                let resume = self.add(Purpose::Resume(last + 1));
                let next = forward(self, Ok(last + 1));
                self.successors[resume].push(next);
                successors.push(resume);
            }
            _ if program.is_resumable(node) => {
                let resume = self.add(Purpose::Resume(last + 1));
                let next = forward(self, Ok(last + 1));
                self.successors[resume].push(next);
                successors.extend([next, resume]);
            }
            Step::Return => successors.push(forward(self, Ok(program.way_back(node.function)))),
            Step::Choose { other, .. } => {
                successors.push(forward(self, Ok(last + 1)));
                successors.push(forward(self, Ok(other)));
            }
            Step::Normal if node.i.op == Code::Loop => {
                let header = target(program, node).expect("inner loops are complete");
                successors.push(self.code[&header]);
            }
            Step::Normal if node.i.op == Code::Jump => {
                successors.push(forward(self, target(program, node)));
            }
            _ => {
                if program.ends_block(node) {
                    successors.push(forward(self, target(program, node)));
                }
                successors.push(forward(self, Ok(last + 1)));
            }
        }
        self.successors[block] = successors;
    }

    /// Makes sure that a block after a branch has no other block before it, so that there is
    /// a place for what has to happen in between.
    fn split_edges(&mut self) {
        let mut count = vec![0; self.purposes.len()];
        for successor in self.successors.iter().flatten() {
            count[*successor] += 1;
        }
        for block in 0..self.purposes.len() {
            if self.successors[block].len() < 2 {
                continue;
            }
            for at in 0..2 {
                let successor = self.successors[block][at];
                if count[successor] > 1 {
                    let edge = self.add(Purpose::Edge);
                    self.successors[edge].push(successor);
                    self.successors[block][at] = edge;
                }
            }
        }
    }

    /// Returns all blocks, each after those that lead to it, apart from loops.
    fn order(&self) -> Vec<BlockId> {
        let mut seen = vec![false; self.purposes.len()];
        let mut order = Vec::new();
        let mut open = vec![(0, 0)];
        seen[0] = true;
        while let Some((block, next)) = open.pop() {
            if let Some(&successor) = self.successors[block].get(next) {
                open.push((block, next + 1));
                if !seen[successor] {
                    seen[successor] = true;
                    open.push((successor, 0));
                }
            } else {
                order.push(block);
            }
        }
        order.reverse();
        order
    }
}

struct Builder<'p> {
    program: &'p Program<'p>,
    graph: Graph,
    /// The registers that the code writes to. The frame still has the others.
    is_written: Vec<bool>,
    env: Env,
    block: BlockId,
    /// The current instruction.
    at: usize,
    /// The snapshot from before that instruction, if something needed one.
    snapshot: Option<usize>,
}

/// Returns `None` if the loop never gets to its end. Types that do not fit give that too, but
/// would be a mistake elsewhere.
pub fn build(program: &Program<'_>) -> Option<Graph> {
    let plan = Plan::new(program)?;
    let order = plan.order();
    let blocks = plan.preds.iter().map(|preds| Block {
        insts: Vec::new(),
        preds: preds.clone(),
        end: End::Leave(usize::MAX),
        depth: 0,
    });
    let graph = Graph {
        insts: Vec::new(),
        blocks: blocks.collect(),
        order,
        loops: Vec::new(),
        snapshots: Vec::new(),
        exits: Vec::new(),
        calls: Vec::new(),
        is_virtual: Vec::new(),
    };
    let mut builder = Builder {
        program,
        graph,
        is_written: vec![false; program.count],
        env: Vec::new(),
        block: 0,
        at: 0,
        snapshot: None,
    };
    for node in &program.nodes {
        if let Some(register) = super::live::written(&node.i) {
            builder.is_written[usize::from(register)] = true;
        }
        let [a, b, _] = node.i.narrow.map(usize::from);
        match node.i.op {
            Code::GetIterator => builder.is_written[a..a + 3].fill(true),
            Code::IteratorNext => {
                builder.is_written[a] = true;
                builder.is_written[b + 2] = true;
            }
            _ => {}
        }
        if node.step == Step::Return {
            builder.is_written[usize::from(program.result_of(node.function))] = true;
        }
    }
    builder.build(&plan)?;
    Some(builder.graph)
}

impl Builder<'_> {
    fn build(&mut self, plan: &Plan) -> Option<()> {
        let mut envs: Vec<Option<Env>> = vec![None; plan.purposes.len()];
        // The loops, by header, with the values that go around.
        let mut around: HashMap<BlockId, Vec<(u16, Id)>> = HashMap::new();
        for block in self.graph.order.clone() {
            self.block = block;
            let mut preds = &plan.preds[block][..];
            let purpose = plan.purposes[block];
            let header = match purpose {
                Purpose::Code(at) if plan.before.contains_key(&at) => {
                    preds = &preds[..1];
                    Some(at)
                }
                _ => None,
            };
            self.env = match purpose {
                Purpose::Entry if self.program.is_unit() => self.load_env(self.program.first, true),
                Purpose::Entry => self.first_env(),
                Purpose::Resume(at) => self.load_env(at, false),
                _ if preds.len() == 1 => envs[preds[0]].clone()?,
                Purpose::Before(at) | Purpose::Code(at) => self.join(at, preds, &envs)?,
                Purpose::Edge | Purpose::Leave(..) => return None,
            };
            if let Some(at) = header {
                let before = preds[0];
                let mut values = Vec::new();
                let mut env = vec![None; self.env.len()];
                for register in self.live_at(at) {
                    let Some(value) = self.env[usize::from(register)] else {
                        continue;
                    };
                    let repr = self.repr_at(at, register);
                    let first = self.convert(before, value, repr)?;
                    let phi = self.graph.create(block, Op::Phi, vec![first], None);
                    self.graph.insts[phi.index()].repr = repr;
                    self.graph.blocks[block].insts.push(phi);
                    env[usize::from(register)] = Some(phi);
                    values.push((register, phi));
                }
                self.env = env;
                around.insert(block, values);
            }
            self.graph.blocks[block].end = match purpose {
                Purpose::Entry | Purpose::Edge | Purpose::Resume(_) => {
                    End::Jump(plan.successors[block][0])
                }
                Purpose::Before(at) => {
                    let node = &self.program.nodes[at];
                    let (function, position) = (node.function, node.i.offset);
                    let snapshot = self.new_snapshot(function, position);
                    self.graph.loops.push(Loop {
                        header: plan.successors[block][0],
                        before: block,
                        ends: Vec::new(),
                        blocks: Vec::new(),
                        snapshot,
                    });
                    End::Jump(plan.successors[block][0])
                }
                Purpose::Leave(function, position) => {
                    let snapshot = self.new_snapshot(function, position);
                    self.graph.exits.push(Exit {
                        snapshot,
                        failure: None,
                    });
                    End::Leave(self.graph.exits.len() - 1)
                }
                Purpose::Code(at) => self.instructions(at, plan)?,
            };
            envs[block] = Some(std::mem::take(&mut self.env));
        }
        for (header, values) in around {
            for &pred in &plan.preds[header][1..] {
                let env = envs[pred].clone()?;
                for &(register, phi) in &values {
                    let value = env[usize::from(register)]?;
                    let value = self.convert(pred, value, self.graph.repr(phi))?;
                    self.graph.insts[phi.index()].args.push(value);
                }
            }
        }
        self.find_loops(plan)
    }

    /// Finds out which blocks are in which loops.
    fn find_loops(&mut self, plan: &Plan) -> Option<()> {
        let dominators = self.graph.dominators();
        let mut loops = std::mem::take(&mut self.graph.loops);
        for one in &mut loops {
            one.ends = plan.preds[one.header][1..].to_vec();
            one.blocks = vec![false; self.graph.blocks.len()];
            one.blocks[one.header] = true;
            let mut open = one.ends.clone();
            while let Some(block) = open.pop() {
                if !super::graph::is_dominated(&dominators, block, one.header) {
                    return None;
                }
                if !std::mem::replace(&mut one.blocks[block], true) {
                    open.extend(&plan.preds[block]);
                }
            }
            for (block, is_inside) in one.blocks.iter().enumerate() {
                self.graph.blocks[block].depth += u32::from(*is_inside);
            }
        }
        loops.sort_by_key(|one| one.blocks.iter().filter(|is_inside| **is_inside).count());
        self.graph.loops = loops;
        Some(())
    }

    /// The registers as the interpreter left them.
    fn first_env(&mut self) -> Env {
        let mut env = vec![None; self.program.count];
        for (register, kind) in self.program.request.kinds.iter().enumerate() {
            let value = self.push(Op::Register(register as u16), vec![]);
            let value = match kind {
                Kind::Int32 => self.push(Op::IntOf, vec![value]),
                Kind::Double => self.push(Op::DoubleOf, vec![value]),
                Kind::Other => value,
            };
            env[register] = Some(value);
        }
        env
    }

    /// Loads the registers that matter at an instruction of a unit, and checks their types.
    fn load_env(&mut self, at: usize, is_entry: bool) -> Env {
        let position = self.program.nodes[at].i.offset;
        // The frame has everything.
        self.graph.snapshots.push(Snapshot {
            function: 0,
            position,
            values: Vec::new(),
        });
        let snapshot = self.graph.snapshots.len() - 1;
        let mut exit = |is_type: bool| {
            let failure = Failure {
                position: Failure::ENTRY,
                was_early: false,
            };
            self.graph.exits.push(Exit {
                snapshot,
                failure: (is_type && is_entry).then_some((0, failure)),
            });
            self.graph.exits.len() - 1
        };
        let (room, types) = (exit(false), exit(true));
        if !is_entry {
            self.push(Op::Resume(position), vec![]);
        }
        if self.program.count > self.program.request.kinds.len() {
            let check = self.push(Op::CheckStack, vec![]);
            self.graph.insts[check.index()].exit = Some(room);
        }
        let mut env = vec![None; self.program.count];
        for register in self.live_at(at) {
            let mut value = self.push(Op::Register(register), vec![]);
            let check = match self.repr_at(at, register) {
                Repr::Int => Some(Op::CheckInt),
                Repr::Double => Some(Op::CheckNumber),
                _ => None,
            };
            if let Some(check) = check {
                value = self.push(check, vec![value]);
                self.graph.insts[value.index()].exit = Some(types);
            }
            env[usize::from(register)] = Some(value);
        }
        env
    }

    /// Whether the value is what the frame has for a register.
    fn is_in_frame(&self, register: u16, value: Id) -> bool {
        let inst = &self.graph.insts[value.index()];
        match inst.op {
            Op::Register(other) => other == register,
            Op::CheckInt | Op::CheckNumber | Op::CheckNotEmpty | Op::CheckObject => {
                self.is_in_frame(register, inst.args[0])
            }
            _ => false,
        }
    }

    /// Adds a call of a function that is not a part of the unit.
    fn call(&mut self, node: &Node) -> Option<()> {
        let i = &node.i;
        let mut args = vec![self.get(i.narrow[1])?];
        for register in arguments(i) {
            args.push(self.get(register)?);
        }
        // What the function needs once the other one returned or threw an exception.
        let mut live = super::live::Set::new(self.program.count);
        let after = &self.program.live[0];
        if let Some(set) = after.get(&i.end) {
            live.add_all(set);
        }
        live.remove(i.narrow[0].into());
        for handler in self.program.part(0).request.handlers {
            if (handler.start..handler.end).contains(&i.offset) {
                let mut set = after[&handler.target].clone();
                set.remove(handler.register as usize);
                live.add_all(&set);
            }
        }
        let mut saved = Vec::new();
        for register in live.iter() {
            if self.is_written[register]
                && let Some(value) = self.env[register]
                && !self.is_in_frame(register as u16, value)
            {
                saved.push(register as u16);
                args.push(value);
            }
        }
        self.graph.calls.push(Call {
            node: self.at,
            saved,
        });
        let call = self.push_guard(Op::Call(self.graph.calls.len() - 1), args);
        self.expect_exit(call);
        Some(())
    }

    /// Leaving at an operation does not mean that a guess was wrong.
    fn expect_exit(&mut self, id: Id) {
        let exit = self.graph.insts[id.index()].exit.expect("it can leave");
        self.graph.exits[exit].failure = None;
    }

    /// Combines the values from several blocks.
    fn join(&mut self, at: usize, preds: &[BlockId], envs: &[Option<Env>]) -> Option<Env> {
        let mut env = vec![None; self.program.count];
        for register in self.live_at(at) {
            let value = |pred: &BlockId| envs[*pred].as_ref()?[usize::from(register)];
            let Some(values) = preds.iter().map(value).collect::<Option<Vec<_>>>() else {
                continue;
            };
            env[usize::from(register)] = Some(if values.iter().all(|value| *value == values[0]) {
                values[0]
            } else {
                let repr = self.repr_at(at, register);
                let values = preds.iter().zip(values);
                let values = values.map(|(pred, value)| self.convert(*pred, value, repr));
                let values = values.collect::<Option<Vec<_>>>()?;
                let phi = self.graph.create(self.block, Op::Phi, values, None);
                self.graph.insts[phi.index()].repr = repr;
                self.graph.blocks[self.block].insts.push(phi);
                phi
            });
        }
        Some(env)
    }

    fn repr_at(&self, at: usize, register: u16) -> Repr {
        let types = self.program.types[at]
            .as_ref()
            .expect("the block is reached");
        match types[usize::from(register)] {
            Type::Int => Repr::Int,
            Type::Double => Repr::Double,
            Type::Any => Repr::Any,
        }
    }

    /// Returns the registers that matter at an instruction.
    fn live_at(&self, at: usize) -> Vec<u16> {
        let node = &self.program.nodes[at];
        self.live(node.function, node.i.offset)
    }

    /// Returns the registers that matter at a position of a function, for that function and
    /// its callers.
    fn live(&self, mut function: usize, position: u32) -> Vec<u16> {
        let mut positions = vec![position];
        let mut registers = Vec::new();
        loop {
            let site = &self.program.sites[function];
            let mut live = super::live::Set::new(self.program.count);
            for position in &positions {
                if let Some(set) = self.program.live[function].get(position) {
                    live.add_all(set);
                }
            }
            registers.extend(live.iter().map(|register| site.base + register as u16));
            let Some((caller, call)) = site.call else {
                return registers;
            };
            registers.extend([THIS, CALLEE, NEW_TARGET].map(|word| site.base - word as u16));
            // An exception can still lead to a handler around the call.
            positions = vec![call.offset, call.end];
            function = caller;
        }
    }

    fn new_snapshot(&mut self, function: usize, position: u32) -> usize {
        let live = self.live(function, position).into_iter();
        let values = live
            .filter(|register| {
                let is_own = usize::from(*register) < self.program.request.kinds.len();
                !is_own || self.is_written[usize::from(*register)]
            })
            .filter_map(|register| Some((register, self.env[usize::from(register)]?)));
        let values = values.collect();
        self.graph.snapshots.push(Snapshot {
            function,
            position,
            values,
        });
        self.graph.snapshots.len() - 1
    }

    // Operations

    fn push(&mut self, op: Op, args: Vec<Id>) -> Id {
        let id = self.graph.create(self.block, op, args, None);
        self.graph.blocks[self.block].insts.push(id);
        id
    }

    /// Adds an operation that can leave the loop, before the current instruction.
    fn push_guard(&mut self, op: Op, args: Vec<Id>) -> Id {
        let node = &self.program.nodes[self.at];
        let position = node.i.offset;
        let snapshot = match self.snapshot {
            Some(snapshot) => snapshot,
            None => self.new_snapshot(node.function, position),
        };
        self.snapshot = Some(snapshot);
        let failure = Failure {
            position,
            was_early: false,
        };
        self.graph.exits.push(Exit {
            snapshot,
            failure: (!self.program.is_resumable(node)).then_some((node.function, failure)),
        });
        let exit = self.graph.exits.len() - 1;
        let id = self.push(op, args);
        self.graph.insts[id.index()].exit = Some(exit);
        id
    }

    fn constant(&mut self, value: Value) -> Id {
        self.push(Op::Constant(value.to_bits()), vec![])
    }

    /// Changes the representation at the end of a block.
    fn convert(&mut self, block: BlockId, value: Id, repr: Repr) -> Option<Id> {
        let current = std::mem::replace(&mut self.block, block);
        let result = match (self.graph.repr(value), repr) {
            (from, to) if from == to => Some(value),
            (Repr::Int, Repr::Double) => Some(self.push(Op::IntToDouble, vec![value])),
            (_, Repr::Any) => Some(self.any(value)),
            _ => None,
        };
        self.block = current;
        result
    }

    fn any(&mut self, value: Id) -> Id {
        match self.graph.repr(value) {
            Repr::Any => value,
            _ => self.push(Op::ToAny, vec![value]),
        }
    }

    fn double(&mut self, value: Id) -> Id {
        match self.graph.repr(value) {
            Repr::Double => value,
            Repr::Int => self.push(Op::IntToDouble, vec![value]),
            _ => {
                let value = self.any(value);
                self.push_guard(Op::CheckNumber, vec![value])
            }
        }
    }

    /// Converts a number like `|` does.
    fn bits(&mut self, value: Id) -> Id {
        match self.graph.repr(value) {
            Repr::Int => value,
            Repr::Double => self.push(Op::Truncate, vec![value]),
            _ if self.has_failed() => {
                let double = self.double(value);
                self.push(Op::Truncate, vec![double])
            }
            _ => {
                let value = self.any(value);
                self.push_guard(Op::CheckInt, vec![value])
            }
        }
    }

    fn condition(&mut self, value: Id) -> Id {
        if self.graph.repr(value) == Repr::Bool {
            return value;
        }
        let value = self.any(value);
        self.push(Op::IsTrue, vec![value])
    }

    fn has_failed(&self) -> bool {
        self.program.has_failed(&self.program.nodes[self.at])
    }

    fn get(&self, register: u16) -> Option<Id> {
        self.env[usize::from(register)]
    }

    fn set(&mut self, register: u16, value: Id) {
        self.env[usize::from(register)] = Some(value);
    }

    // Instructions

    /// Adds the instructions from `at` to the end of the block.
    fn instructions(&mut self, mut at: usize, plan: &Plan) -> Option<End> {
        let block = self.block;
        loop {
            self.at = at;
            self.snapshot = None;
            let node = self.program.nodes[at];
            let give_up_at = self.program.request.give_up_at;
            if give_up_at.is_some_and(|wanted| wanted % self.program.nodes.len() == at) {
                self.push_guard(Op::CountDown, vec![]);
            }
            if self.program.is_resumable(&node) {
                self.instruction(&node)?;
                return Some(End::Resumable {
                    next: plan.successors[block][0],
                    resume: plan.successors[block][1],
                });
            }
            if self.program.ends_block(&node) {
                return self.end(&node, &plan.successors[block]);
            }
            self.instruction(&node)?;
            at += 1;
            if plan.code.contains_key(&at) {
                return Some(End::Jump(plan.successors[block][0]));
            }
        }
    }

    fn end(&mut self, node: &Node, successors: &[BlockId]) -> Option<End> {
        let i = &node.i;
        let a = i.narrow[0];
        match node.step {
            Step::Leave { is_expected } => {
                let snapshot = self.new_snapshot(node.function, i.offset);
                let failure = Failure {
                    position: i.offset,
                    was_early: false,
                };
                self.graph.exits.push(Exit {
                    snapshot,
                    failure: (!is_expected).then_some((node.function, failure)),
                });
                return Some(End::Leave(self.graph.exits.len() - 1));
            }
            Step::Finish => {
                let value = if i.op == Code::Return {
                    self.get(a)?
                } else {
                    self.constant(Value::UNDEFINED)
                };
                let snapshot = self.new_snapshot(0, i.offset);
                self.graph.exits.push(Exit {
                    snapshot,
                    failure: None,
                });
                let exit = self.graph.exits.len() - 1;
                return Some(End::Return { value, exit });
            }
            Step::Call => {
                self.call(node)?;
                return Some(End::Jump(successors[0]));
            }
            Step::Interpret => {
                let op = self.push_guard(Op::Interpret, vec![]);
                self.expect_exit(op);
                return Some(End::Jump(successors[0]));
            }
            Step::Choose { callee, .. } => {
                let function = self.get(i.narrow[1])?;
                let function = self.any(function);
                let code = self.program.part(callee).code;
                let condition = self.push(Op::HasCode(code), vec![function]);
                return Some(End::Branch {
                    condition,
                    yes: successors[0],
                    no: successors[1],
                });
            }
            Step::Return => {
                let mut result = if i.op == Code::Return {
                    self.get(a)?
                } else {
                    self.constant(Value::UNDEFINED)
                };
                if self.program.constructs(node.function) {
                    let base = self.program.sites[node.function].base;
                    let this = self.get(base - THIS as u16)?;
                    result = if self.graph.repr(result) == Repr::Any {
                        self.push(Op::ObjectOr, vec![result, this])
                    } else {
                        this
                    };
                }
                for register in self.program.registers(node.function) {
                    self.env[usize::from(register)] = None;
                }
                self.set(self.program.result_of(node.function), result);
                return Some(End::Jump(successors[0]));
            }
            _ => {}
        }
        if matches!(i.op, Code::Jump | Code::Loop) {
            if i.op == Code::Loop {
                let check = self.push_guard(Op::CheckInterrupt, vec![]);
                self.expect_exit(check);
            }
            return Some(End::Jump(successors[0]));
        }
        if i.op == Code::IteratorNext {
            let b = i.narrow[1];
            let (iterator, next) = (self.get(b)?, self.get(b + 1)?);
            let args = vec![self.any(iterator), self.any(next)];
            let value = self.push_guard(Op::StepArray, args);
            let condition = self.push(Op::Is(Value::EMPTY.to_bits()), vec![value]);
            let is_done = self.push(Op::ToAny, vec![condition]);
            self.set(a, value);
            self.set(b + 2, is_done);
            return Some(End::Branch {
                condition,
                yes: successors[0],
                no: successors[1],
            });
        }
        let value = self.get(a)?;
        let is = |builder: &mut Self, wanted: Value| {
            let value = builder.any(value);
            builder.push(Op::Is(wanted.to_bits()), vec![value])
        };
        let (condition, jumps_if) = match i.op {
            Code::JumpIfTrue => (self.condition(value), true),
            Code::JumpIfFalse => (self.condition(value), false),
            Code::JumpIfNotUndefined => (is(self, Value::UNDEFINED), false),
            _ => {
                let value = self.any(value);
                (self.is_nullish(value), i.op == Code::JumpIfNullish)
            }
        };
        let (jump, next) = (successors[0], successors[1]);
        let (yes, no) = if jumps_if { (jump, next) } else { (next, jump) };
        Some(End::Branch { condition, yes, no })
    }

    fn instruction(&mut self, node: &Node) -> Option<()> {
        let i = &node.i;
        let [a, b, c] = i.narrow;
        let word = i.words[0];
        let part = self.program.part(node.function);
        match node.step {
            Step::Normal => {}
            Step::Nothing => return Some(()),
            Step::Enter { callee, class } => {
                let function = self.get(b)?;
                let function = self.any(function);
                let code = self.program.part(callee).code;
                let function = self.push_guard(Op::CheckCode(code), vec![function]);
                let mut new_target = self.constant(Value::UNDEFINED);
                let this = if let Some(class) = class {
                    new_target = function;
                    if i.op == Code::SuperCall {
                        let target = self.get(c)?;
                        new_target = self.any(target);
                    }
                    if class.creates_this {
                        self.create_this(class, new_target)
                    } else {
                        self.constant(Value::EMPTY)
                    }
                } else if i.op == Code::CallMethod {
                    let this = self.get(c)?;
                    self.any(this)
                } else {
                    self.constant(Value::UNDEFINED)
                };
                let base = self.program.sites[callee].base;
                self.set(base - CALLEE as u16, function);
                self.set(base - THIS as u16, this);
                self.set(base - NEW_TARGET as u16, new_target);
                let undefined = self.constant(Value::UNDEFINED);
                for register in self.program.registers(callee) {
                    self.set(register, undefined);
                }
                for (from, to) in self.program.parameters(i, callee).collect::<Vec<_>>() {
                    let value = self.get(from)?;
                    self.set(to, value);
                }
                return Some(());
            }
            Step::CallNative => {
                let mut args = vec![self.get(b)?];
                for register in arguments(i) {
                    args.push(self.get(register)?);
                }
                let args = args.into_iter().map(|value| self.any(value)).collect();
                let result = self.push_guard(Op::CallNative(self.at), args);
                self.set(a, result);
                return Some(());
            }
            Step::Intrinsic {
                function,
                intrinsic,
            } => {
                let callee = self.get(b)?;
                let callee = self.any(callee);
                self.push_guard(Op::CheckIs(function), vec![callee]);
                if matches!(intrinsic, Intrinsic::ArrayPush | Intrinsic::CharCodeAt) {
                    let (this, argument) = (self.get(c)?, self.get(c + 1)?);
                    let result = if intrinsic == Intrinsic::ArrayPush {
                        let args = vec![self.any(this), self.any(argument)];
                        self.push_guard(Op::PushElement, args)
                    } else {
                        let index = self.index(argument);
                        let args = vec![self.any(this), self.any(index)];
                        self.push_guard(Op::CharCodeAt, args)
                    };
                    self.set(a, result);
                    return Some(());
                }
                let skipped = usize::from(i.op == Code::CallMethod);
                let mut args = Vec::new();
                for register in arguments(i).skip(skipped) {
                    let value = self.get(register)?;
                    args.push(self.double(value));
                }
                let result = self.push(Op::Math(intrinsic), args);
                self.set(a, result);
                return Some(());
            }
            Step::Return
            | Step::Choose { .. }
            | Step::Leave { .. }
            | Step::Unsupported
            | Step::Call
            | Step::Interpret
            | Step::Finish => {
                unreachable!("these end a block")
            }
        }
        let result = match i.op {
            Code::Move => self.get(b)?,
            Code::LoadInt => self.push(Op::Int(word as i32), vec![]),
            Code::LoadConst => {
                let value = part.request.constants[word as usize];
                if let Some(int) = value.as_i32() {
                    self.push(Op::Int(int), vec![])
                } else if let Some(double) = value.as_f64() {
                    self.push(Op::Double(double.to_bits()), vec![])
                } else {
                    self.constant(value)
                }
            }
            Code::LoadUndefined => self.constant(Value::UNDEFINED),
            Code::LoadNull => self.constant(Value::NULL),
            Code::LoadTrue => self.constant(Value::TRUE),
            Code::LoadFalse => self.constant(Value::FALSE),
            Code::LoadEmpty => self.constant(Value::EMPTY),
            Code::Add | Code::Sub | Code::Mul | Code::Div | Code::Rem => {
                let (x, y) = (self.get(b)?, self.get(c)?);
                self.arithmetic(node, x, y)
            }
            Code::Increment | Code::Decrement => {
                let (x, one) = (self.get(b)?, self.push(Op::Int(1), vec![]));
                let is_increment = i.op == Code::Increment;
                if self.graph.repr(x) == Repr::Int && !self.has_failed() {
                    let op = if is_increment { Op::AddInt } else { Op::SubInt };
                    self.push_guard(op, vec![x, one])
                } else {
                    let (x, one) = (self.double(x), self.double(one));
                    let op = if is_increment {
                        Op::AddDouble
                    } else {
                        Op::SubDouble
                    };
                    self.push(op, vec![x, one])
                }
            }
            Code::Negate => {
                let x = self.get(b)?;
                if self.graph.repr(x) == Repr::Int && !self.has_failed() {
                    self.push_guard(Op::NegateInt, vec![x])
                } else {
                    let x = self.double(x);
                    self.push(Op::NegateDouble, vec![x])
                }
            }
            Code::ToNumber | Code::ToNumeric => {
                let x = self.get(b)?;
                if self.graph.repr(x) == Repr::Int {
                    x
                } else {
                    self.double(x)
                }
            }
            Code::BitAnd | Code::BitOr | Code::BitXor | Code::Shl | Code::Shr | Code::UShr => {
                let (x, y) = (self.get(b)?, self.get(c)?);
                let args = vec![self.bits(x), self.bits(y)];
                match i.op {
                    Code::BitAnd => self.push(Op::BitAnd, args),
                    Code::BitOr => self.push(Op::BitOr, args),
                    Code::BitXor => self.push(Op::BitXor, args),
                    Code::Shl => self.push(Op::Shl, args),
                    Code::Shr => self.push(Op::Shr, args),
                    _ if self.has_failed() => self.push(Op::UShrDouble, args),
                    _ => self.push_guard(Op::UShr, args),
                }
            }
            Code::BitNot => {
                let x = self.get(b)?;
                let (x, ones) = (self.bits(x), self.push(Op::Int(-1), vec![]));
                self.push(Op::BitXor, vec![x, ones])
            }
            Code::Lt | Code::LtEq | Code::Gt | Code::GtEq => {
                let (x, y) = (self.get(b)?, self.get(c)?);
                let (int, double) = match i.op {
                    Code::Lt => (Cond::Lt, Cond::Mi),
                    Code::LtEq => (Cond::Le, Cond::Ls),
                    Code::Gt => (Cond::Gt, Cond::Gt),
                    _ => (Cond::Ge, Cond::Ge),
                };
                self.compare(x, y, int, double)
            }
            Code::StrictEq | Code::StrictNotEq => {
                let (x, y) = (self.get(b)?, self.get(c)?);
                let equal = self.strict_equals(x, y);
                if i.op == Code::StrictEq {
                    equal
                } else {
                    self.push(Op::Not, vec![equal])
                }
            }
            Code::Eq | Code::NotEq => {
                let (x, y) = (self.get(b)?, self.get(c)?);
                let equal = self.loosely_equals(x, y);
                if i.op == Code::Eq {
                    equal
                } else {
                    self.push(Op::Not, vec![equal])
                }
            }
            Code::Not => {
                let x = self.get(b)?;
                let x = self.condition(x);
                self.push(Op::Not, vec![x])
            }
            Code::CheckInitialized => {
                let value = self.get(a)?;
                if self.graph.repr(value) == Repr::Any {
                    let value = self.push_guard(Op::CheckNotEmpty, vec![value]);
                    self.set(a, value);
                }
                return Some(());
            }
            Code::CheckConstructs => {
                let new_target = self.header(node.function, NEW_TARGET)?;
                let check = self.push_guard(Op::CheckDefined, vec![new_target]);
                self.expect_exit(check);
                return Some(());
            }
            Code::GetEnv => {
                let env = self.get(b)?;
                self.push(Op::LoadEnv(c), vec![env])
            }
            Code::SetEnv => {
                let (env, value) = (self.get(a)?, self.get(c)?);
                let value = self.any(value);
                self.push(Op::MarkDirty, vec![env]);
                self.push(Op::StoreEnv(b), vec![env, value]);
                return Some(());
            }
            Code::GetOuter => {
                let callee = self.header(node.function, CALLEE)?;
                let env = self.push(Op::OuterEnv(b), vec![callee]);
                self.push(Op::LoadEnv(c), vec![env])
            }
            Code::SetOuter => {
                let value = self.get(c)?;
                let value = self.any(value);
                let callee = self.header(node.function, CALLEE)?;
                let env = self.push(Op::OuterEnv(a), vec![callee]);
                self.push(Op::MarkDirty, vec![env]);
                self.push(Op::StoreEnv(b), vec![env, value]);
                return Some(());
            }
            Code::LoadOuterEnv => {
                let callee = self.header(node.function, CALLEE)?;
                self.push(Op::OuterEnv(0), vec![callee])
            }
            Code::LoadThis => {
                let this = self.header(node.function, THIS)?;
                if part.request.strict {
                    this
                } else {
                    self.push_guard(Op::CheckObject, vec![this])
                }
            }
            Code::GetGlobal => {
                let index = part.request.globals[word as usize];
                self.push_guard(Op::LoadGlobal(index), vec![])
            }
            Code::SetGlobal => {
                let index = part.request.globals[word as usize];
                let value = self.get(a)?;
                let value = self.any(value);
                self.push_guard(Op::StoreGlobal(index), vec![value]);
                return Some(());
            }
            Code::GetKeyed => {
                let (object, key) = (self.get(b)?, self.get(c)?);
                let object = self.any(object);
                if self.has_failed() {
                    let args = vec![object, self.any(key)];
                    self.push_guard(Op::GetElement, args)
                } else {
                    self.element(object, key).2
                }
            }
            Code::SetKeyed => {
                let (object, key, value) = (self.get(a)?, self.get(b)?, self.get(c)?);
                let (object, value) = (self.any(object), self.any(value));
                if self.has_failed() {
                    let args = vec![object, self.any(key), value];
                    self.push_guard(Op::SetElement, args);
                } else {
                    // Only elements that are there already have no other checks.
                    let (object, [start, index], _) = self.element(object, key);
                    self.push(Op::MarkDirty, vec![object]);
                    self.push(Op::StoreElement, vec![start, index, object, value]);
                }
                return Some(());
            }
            Code::LoadCallee => self.header(node.function, CALLEE)?,
            Code::LoadNewTarget => self.header(node.function, NEW_TARGET)?,
            Code::LoadHomeObject => {
                let callee = self.header(node.function, CALLEE)?;
                self.push(Op::HomeObject, vec![callee])
            }
            Code::GetSuperConstructor | Code::LoadSuperBase => {
                let object = self.get(b)?;
                self.push(Op::PrototypeOf, vec![object])
            }
            Code::CheckSuperNotCalled => {
                let this = self.get(a)?;
                let this = self.any(this);
                self.push_guard(Op::CheckIs(Value::EMPTY.to_bits()), vec![this]);
                return Some(());
            }
            Code::InitializeInstance => {
                let class = self.get(c)?;
                self.push_guard(Op::CheckPlainClass, vec![class]);
                // The result has no meaning.
                self.constant(Value::UNDEFINED)
            }
            Code::ConstructorResult => {
                let (value, this) = (self.get(b)?, self.get(c)?);
                let (value, this) = (self.any(value), self.any(this));
                if self.graph.op(value) == Op::Constant(Value::UNDEFINED.to_bits()) {
                    self.push_guard(Op::CheckNotEmpty, vec![this])
                } else {
                    self.push_guard(Op::CheckObject, vec![value])
                }
            }
            Code::GetSuper => {
                // The register after the prototype has `this`, which only getters need.
                let (base, key) = (self.get(b)?, self.get(c)?);
                let args = vec![self.any(base), self.any(key)];
                self.push_guard(Op::GetSuper, args)
            }
            Code::GetPrivate => {
                let (object, name) = (self.get(b)?, self.get(c)?);
                let args = vec![self.any(object), self.any(name)];
                self.push_guard(Op::GetPrivate, args)
            }
            Code::SetPrivate => {
                let (object, name, value) = (self.get(a)?, self.get(b)?, self.get(c)?);
                let args = vec![self.any(object), self.any(name), self.any(value)];
                self.push_guard(Op::SetPrivate, args);
                return Some(());
            }
            Code::NewArray => self.push(Op::NewArray(word), vec![]),
            Code::DefineElement => {
                let args = vec![self.get(a)?, self.get(b)?];
                let args = args.into_iter().map(|value| self.any(value)).collect();
                self.push(Op::DefineElement(word), args);
                return Some(());
            }
            Code::ArrayPush | Code::ArrayHole => {
                let array = self.get(a)?;
                let value = if i.op == Code::ArrayPush {
                    let value = self.get(b)?;
                    self.any(value)
                } else {
                    self.constant(Value::EMPTY)
                };
                self.push_guard(Op::AppendElement, vec![array, value]);
                return Some(());
            }
            Code::GetIterator => {
                let iterable = self.get(b)?;
                let iterable = self.any(iterable);
                let iterator = self.push_guard(Op::GetArrayIterator, vec![iterable]);
                let next = self.program.request.array_iterator_next;
                let next = self.push(Op::Constant(next), vec![]);
                let done = self.constant(Value::FALSE);
                self.set(a + 1, next);
                self.set(a + 2, done);
                iterator
            }
            Code::IteratorClose => {
                let (iterator, done) = (self.get(a)?, self.get(a + 2)?);
                let args = vec![self.any(iterator), self.any(done)];
                self.push_guard(Op::CloseArrayIterator, args);
                return Some(());
            }
            Code::NewClosure => {
                let env = self.get(b)?;
                let env = self.any(env);
                let code = part.request.closures + word as usize * size_of::<usize>();
                self.push(Op::NewClosure(code), vec![env])
            }
            Code::NewEnv => {
                let parent = self.get(b)?;
                let parent = self.any(parent);
                self.push(Op::NewEnv(word), vec![parent])
            }
            Code::CopyEnv => {
                let env = self.get(b)?;
                self.push(Op::CopyEnv, vec![env])
            }
            Code::NewObject => {
                let structure = self.program.request.object_structure;
                self.push(Op::NewObject(structure), vec![])
            }
            Code::GetNamed => self.get_named(node, b)?,
            Code::SetNamed | Code::DefineNamed => return self.set_named(node, a, b),
            _ => unreachable!("{:?} is not supported", i.op),
        };
        self.set(a, result);
        Some(())
    }

    /// Creates the object for `new.target`.
    fn create_this(&mut self, class: Class, new_target: Id) -> Id {
        let structure = class.structure;
        let checked = self.push_guard(Op::CheckStructure(structure), vec![new_target]);
        let slots = self.push(Op::Slots, vec![checked]);
        let slot = class.slot;
        let load = Op::LoadSlot { structure, slot };
        let prototype = self.push(load, vec![slots, checked]);
        self.push_guard(Op::CheckIs(class.prototype), vec![prototype]);
        self.push(Op::NewObject(class.instances), vec![])
    }

    /// Converts a key to an index.
    fn index(&mut self, key: Id) -> Id {
        match self.graph.repr(key) {
            Repr::Int => key,
            Repr::Double => self.push_guard(Op::CheckExact, vec![key]),
            _ => {
                let key = self.any(key);
                self.push_guard(Op::CheckInt, vec![key])
            }
        }
    }

    /// Reads an element of an object with dense elements that is there. Returns the object,
    /// where the elements are with the index, and the value.
    fn element(&mut self, object: Id, key: Id) -> (Id, [Id; 2], Id) {
        let object = self.push_guard(Op::CheckDense, vec![object]);
        let index = self.index(key);
        let length = self.push(Op::ElementsLength, vec![object]);
        let check = self.push_guard(Op::CheckIndex, vec![index, length]);
        let start = self.push(Op::ElementsStart, vec![object]);
        let value = self.push(Op::LoadElement, vec![start, index, object, check]);
        let value = self.push_guard(Op::CheckNotEmpty, vec![value]);
        (object, [start, index], value)
    }

    /// Returns a word of the header of a function's frame.
    fn header(&mut self, function: usize, word: usize) -> Option<Id> {
        match self.program.sites[function].base {
            0 => Some(self.push(Op::Header(word as u8), vec![])),
            base => self.get(base - word as u16),
        }
    }

    fn arithmetic(&mut self, node: &Node, x: Id, y: Id) -> Id {
        let reprs = (self.graph.repr(x), self.graph.repr(y));
        let has_failed = self.has_failed();
        if reprs == (Repr::Int, Repr::Int) && node.i.op != Code::Div && !has_failed {
            let op = match node.i.op {
                Code::Add => Op::AddInt,
                Code::Sub => Op::SubInt,
                Code::Mul => Op::MulInt,
                _ => Op::RemInt,
            };
            return self.push_guard(op, vec![x, y]);
        }
        let types = self.program.types[self.at].as_ref();
        if self
            .program
            .may_add_strings(node, types.expect("the instruction is reached"))
        {
            let args = vec![self.any(x), self.any(y)];
            return self.push_guard(Op::AddStrings, args);
        }
        let args = vec![self.double(x), self.double(y)];
        let op = match node.i.op {
            Code::Add => Op::AddDouble,
            Code::Sub => Op::SubDouble,
            Code::Mul => Op::MulDouble,
            Code::Div => Op::DivDouble,
            _ => Op::RemDouble,
        };
        self.push(op, args)
    }

    fn compare(&mut self, x: Id, y: Id, int: Cond, double: Cond) -> Id {
        if (self.graph.repr(x), self.graph.repr(y)) == (Repr::Int, Repr::Int) {
            return self.push(Op::CompareInt(int), vec![x, y]);
        }
        let args = vec![self.double(x), self.double(y)];
        self.push(Op::CompareDouble(double), args)
    }

    fn strict_equals(&mut self, x: Id, y: Id) -> Id {
        let is_number = |repr| matches!(repr, Repr::Int | Repr::Double);
        if is_number(self.graph.repr(x)) && is_number(self.graph.repr(y)) {
            return self.compare(x, y, Cond::Eq, Cond::Eq);
        }
        let (x, y) = (self.any(x), self.any(y));
        let special =
            [Value::UNDEFINED, Value::NULL, Value::TRUE, Value::FALSE].map(Value::to_bits);
        for (value, other) in [(x, y), (y, x)] {
            if let Op::Constant(bits) = self.graph.op(value)
                && special.contains(&bits)
            {
                return self.push(Op::Is(bits), vec![other]);
            }
        }
        self.push(Op::StrictEquals, vec![x, y])
    }

    fn loosely_equals(&mut self, x: Id, y: Id) -> Id {
        for (value, other) in [(x, y), (y, x)] {
            let nullish = [Value::NULL, Value::UNDEFINED].map(Value::to_bits);
            if let Op::Constant(bits) = self.graph.op(value)
                && nullish.contains(&bits)
            {
                let other = self.any(other);
                return self.is_nullish(other);
            }
        }
        let is_number = |repr| matches!(repr, Repr::Int | Repr::Double);
        let has_number = is_number(self.graph.repr(x)) || is_number(self.graph.repr(y));
        if has_number && !self.has_failed() {
            return self.compare(x, y, Cond::Eq, Cond::Eq);
        }
        let args = vec![self.any(x), self.any(y)];
        let equal = self.push_guard(Op::LooselyEquals, args);
        self.condition(equal)
    }

    fn is_nullish(&mut self, value: Id) -> Id {
        let [undefined, null] = [Value::UNDEFINED, Value::NULL]
            .map(|wanted| self.push(Op::Is(wanted.to_bits()), vec![value]));
        // Both have a boolean as an int here.
        let either = self.push(Op::BitOr, vec![undefined, null]);
        self.graph.insts[either.index()].repr = Repr::Bool;
        either
    }

    fn get_named(&mut self, node: &Node, register: u16) -> Option<Id> {
        let base = self.get(register)?;
        let base = self.any(base);
        let (structure, slot, holder) = match self.program.property(node) {
            Property::ArrayLength => {
                let array = self.push_guard(Op::CheckArray, vec![base]);
                return Some(self.push_guard(Op::ArrayLength, vec![array]));
            }
            Property::Own { structure, slot } => (structure, slot, None),
            Property::Prototype {
                structure,
                epoch,
                holder,
                holder_structure,
                slot,
            } => (structure, slot, Some((holder, holder_structure, epoch))),
            _ => {
                let request = &self.program.part(node.function).request;
                let ic = request.ics[node.i.words[1] as usize];
                return Some(self.push_guard(Op::GetNamed(ic), vec![base]));
            }
        };
        let object = self.push_guard(Op::CheckStructure(structure), vec![base]);
        let Some((holder, structure, epoch)) = holder else {
            let slots = self.push(Op::Slots, vec![object]);
            return Some(self.push(Op::LoadSlot { structure, slot }, vec![slots, object]));
        };
        let same = self.push_guard(Op::CheckEpoch(epoch), vec![]);
        let holder = self.push(Op::Constant(holder), vec![]);
        let slots = self.push(Op::Slots, vec![holder, same]);
        let load = Op::LoadSlot { structure, slot };
        Some(self.push(load, vec![slots, holder, object, same]))
    }

    fn set_named(&mut self, node: &Node, object: u16, value: u16) -> Option<()> {
        let request = &self.program.part(node.function).request;
        let (base, value) = (self.get(object)?, self.get(value)?);
        let (base, value) = (self.any(base), self.any(value));
        match self.program.property(node) {
            Property::Own { structure, slot } if node.i.op == Code::SetNamed => {
                let object = self.push_guard(Op::CheckStructure(structure), vec![base]);
                self.push(Op::MarkDirty, vec![object]);
                let slots = self.push(Op::Slots, vec![object]);
                self.push(
                    Op::StoreSlot { structure, slot },
                    vec![slots, object, value],
                );
            }
            Property::Added {
                before,
                after,
                slot,
                epoch,
            } if !self.has_failed() => {
                let object = self.push_guard(Op::CheckStructure(before), vec![base]);
                if let Some(epoch) = epoch {
                    self.push_guard(Op::CheckEpoch(epoch), vec![]);
                }
                let object = self.push_guard(Op::CheckGrows, vec![object]);
                self.push(Op::MarkDirty, vec![object]);
                let op = Op::AddProperty {
                    before,
                    after,
                    slot,
                };
                let changed = self.push(op, vec![object, value]);
                // Snapshots tell from this which properties the object has.
                let root = self.graph.root(object);
                for value in self.env.iter_mut().flatten() {
                    if self.graph.root(*value) == root {
                        *value = changed;
                    }
                }
            }
            _ => {
                let ic = request.ics[node.i.words[1] as usize];
                if node.i.op == Code::SetNamed {
                    self.push_guard(Op::SetNamed(ic), vec![base, value]);
                } else {
                    let key = request.keys + node.i.words[0] as usize * request.helpers.key_size;
                    self.push(Op::DefineNamed { ic, key }, vec![base, value]);
                }
            }
        }
        Some(())
    }
}
