//! Decides where each value lives while the loop runs: in a register of the processor, or on
//! the native stack if there are too many.
//!
//! This is a linear scan. Each value gets one place for the whole range of the code from its
//! first to its last use.

use super::graph::{BlockId, End, Graph, Id, Op, Repr};
use super::live::Set;
use crate::arm64::{Float, Reg};

/// Registers that calls leave alone.
const SAVED: [u8; 5] = [24, 25, 26, 27, 28];
/// The others have to be saved around calls.
pub const UNSAVED: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
const SAVED_FLOATS: [u8; 8] = [8, 9, 10, 11, 12, 13, 14, 15];
pub const UNSAVED_FLOATS: [u8; 19] = [
    3, 4, 5, 6, 7, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Reg(Reg),
    Float(Float),
    /// A slot on the native stack.
    Stack(usize),
}

pub struct Places {
    /// By the root of a value, see `Graph::root`. `None` for constants, and for what has no
    /// result.
    pub places: Vec<Option<Place>>,
    /// The positions from the definition of a value to its last use.
    ranges: Vec<Option<(u32, u32)>>,
    /// The position of each operation.
    pub positions: Vec<u32>,
    pub stack_slots: usize,
    /// The blocks in the order of the machine code.
    pub layout: Vec<BlockId>,
}

/// Whether an operation calls a helper: never, rarely or always.
pub fn calls(op: Op) -> Calls {
    match op {
        Op::NewObject(_) | Op::MarkDirty => Calls::Rarely,
        Op::StrictEquals
        | Op::LooselyEquals
        | Op::IsTrue
        | Op::RemDouble
        | Op::DefineNamed { .. }
        | Op::GetNamed(_)
        | Op::SetNamed(_)
        | Op::PrototypeOf
        | Op::HomeObject
        | Op::CheckPlainClass
        | Op::GetSuper
        | Op::GetPrivate
        | Op::SetPrivate
        | Op::GetElement
        | Op::SetElement
        | Op::PushElement
        | Op::CharCodeAt
        | Op::NewArray(_)
        | Op::DefineElement(_)
        | Op::AppendElement
        | Op::GetArrayIterator
        | Op::StepArray
        | Op::CloseArrayIterator
        | Op::NewClosure(_)
        | Op::NewEnv(_)
        | Op::CopyEnv
        | Op::OuterEnv(_)
        | Op::LoadGlobal(_)
        | Op::StoreGlobal(_)
        | Op::AddStrings
        | Op::CallNative(_) => Calls::Always,
        _ => Calls::Never,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Calls {
    Never,
    Rarely,
    Always,
}

/// Whether the value has to be somewhere, instead of being created where it is used.
fn needs_place(graph: &Graph, id: Id) -> bool {
    graph.repr(id) != Repr::None && !graph.is_virtual(id) && !graph.op(id).is_constant()
}

impl Places {
    pub fn new(graph: &Graph) -> Self {
        let layout = layout(graph);
        let mut positions = vec![0; graph.insts.len()];
        let mut bounds = vec![(0, 0); graph.blocks.len()];
        let mut position = 0;
        for &block in &layout {
            let start = position;
            position += 1;
            for id in &graph.blocks[block].insts {
                positions[id.index()] = if graph.op(*id) == Op::Phi {
                    start
                } else {
                    position
                };
                position += 1;
            }
            bounds[block] = (start, position);
            position += 1;
        }
        let mut places = Self {
            places: vec![None; graph.insts.len()],
            ranges: vec![None; graph.insts.len()],
            positions,
            stack_slots: 0,
            layout,
        };
        let weights = places.find_ranges(graph, &bounds);
        places.assign(graph, &weights);
        places
    }

    /// Finds the ranges, and returns how much each value is used.
    fn find_ranges(&mut self, graph: &Graph, bounds: &[(u32, u32)]) -> Vec<f64> {
        let mut weights = vec![0.0; graph.insts.len()];
        let live = live_at_ends(graph);
        for &block in &self.layout {
            let weight = 10_f64.powi(graph.blocks[block].depth as i32);
            let (start, end) = bounds[block];
            let mut extend = |id: Id, position: u32, weight: f64| {
                let root = graph.root(id);
                if needs_place(graph, root) {
                    let range = &mut self.ranges[root.index()];
                    let (from, to) = range.unwrap_or((position, position));
                    *range = Some((from.min(position), to.max(position)));
                    weights[root.index()] += weight;
                }
            };
            for index in live[block].iter() {
                extend(Id(index as u32), end, 0.0);
            }
            for pred in &graph.blocks[block].preds {
                // Whatever is there after another block and still used here or later.
                for index in live[*pred].iter() {
                    let id = Id(index as u32);
                    if live_through(graph, &live, block, id) {
                        extend(id, start, 0.0);
                    }
                }
            }
            for id in &graph.blocks[block].insts {
                let inst = &graph.insts[id.index()];
                let position = self.positions[id.index()];
                extend(*id, position, weight);
                if inst.op != Op::Phi {
                    inst.args
                        .iter()
                        .for_each(|arg| extend(*arg, position, weight));
                }
                if let Some(exit) = inst.exit {
                    let values = graph.snapshot_values(graph.exits[exit].snapshot);
                    values
                        .into_iter()
                        .for_each(|value| extend(value, position, 0.0));
                }
            }
            match graph.blocks[block].end {
                End::Branch { condition, .. } => extend(condition, end, weight),
                End::Leave(exit) => {
                    let values = graph.snapshot_values(graph.exits[exit].snapshot);
                    values.into_iter().for_each(|value| extend(value, end, 0.0));
                }
                End::Return { value, exit } => {
                    extend(value, end, weight);
                    let values = graph.snapshot_values(graph.exits[exit].snapshot);
                    values.into_iter().for_each(|value| extend(value, end, 0.0));
                }
                End::Resumable { .. } => {}
                End::Jump(next) => {
                    for (_, value) in moves(graph, block, next) {
                        extend(value, end, weight);
                    }
                }
            }
        }
        weights
    }

    fn assign(&mut self, graph: &Graph, weights: &[f64]) {
        let mut open: Vec<(u32, u32, Id)> = self
            .ranges
            .iter()
            .enumerate()
            .filter_map(|(index, range)| range.map(|(from, to)| (from, to, Id(index as u32))))
            .collect();
        open.sort_unstable();
        // Where calls are, with how much time saving a register there would take.
        let calls: Vec<(u32, f64)> = self
            .layout
            .iter()
            .flat_map(|block| &graph.blocks[*block].insts)
            .filter_map(|id| {
                let weight = match calls(graph.op(*id)) {
                    Calls::Never => return None,
                    Calls::Rarely => 0.01,
                    Calls::Always => 2.0,
                };
                let depth = graph.blocks[graph.insts[id.index()].block].depth;
                Some((
                    self.positions[id.index()],
                    weight * 10_f64.powi(depth as i32),
                ))
            })
            .collect();
        // The phis that each value goes to.
        let mut goes_to: Vec<Vec<usize>> = vec![Vec::new(); graph.insts.len()];
        for (index, inst) in graph.insts.iter().enumerate() {
            if inst.op == Op::Phi {
                for arg in &inst.args {
                    goes_to[graph.root(*arg).index()].push(index);
                }
            }
        }
        // Each value that has a register, with the end of its range.
        let mut active: Vec<(u32, Id)> = Vec::new();
        for (from, to, id) in open {
            active.retain(|(end, _)| *end > from);
            let is_float = graph.repr(id) == Repr::Double;
            let number = |place: Option<Place>| match place {
                Some(Place::Reg(reg)) if !is_float => Some(reg.0),
                Some(Place::Float(float)) if is_float => Some(float.0),
                _ => None,
            };
            let used: Vec<u8> = active
                .iter()
                .filter_map(|(_, other)| number(self.places[other.index()]))
                .collect();
            let crossed: f64 = calls
                .iter()
                .filter(|(position, _)| from < *position && *position < to)
                .map(|(_, weight)| weight)
                .sum();
            let (saved, unsaved) = if is_float {
                (&SAVED_FLOATS[..], &UNSAVED_FLOATS[..])
            } else {
                (&SAVED[..], &UNSAVED[..])
            };
            let mut candidates: Vec<u8> = if crossed > 0.5 {
                saved.iter().chain(unsaved).copied().collect()
            } else {
                unsaved.iter().chain(saved).copied().collect()
            };
            // The same register as the phi that the value goes to saves a move.
            for &phi in &goes_to[id.index()] {
                if let Some(wanted) = number(self.places[phi])
                    && (crossed <= 0.5 || saved.contains(&wanted))
                {
                    candidates.insert(0, wanted);
                }
            }
            let free = candidates.into_iter().find(|number| !used.contains(number));
            let place = |number: u8| {
                if is_float {
                    Place::Float(Float(number))
                } else {
                    Place::Reg(Reg(number))
                }
            };
            if let Some(number) = free {
                self.places[id.index()] = Some(place(number));
                active.push((to, id));
                continue;
            }
            // The value that is used least for how long it is there goes to the stack.
            let cost = |id: Id| {
                let (from, to) = self.ranges[id.index()].expect("it has a range");
                weights[id.index()] / f64::from(to - from + 1)
            };
            let victim = active
                .iter()
                .enumerate()
                .filter(|(_, (_, other))| number(self.places[other.index()]).is_some())
                .min_by(|a, b| cost(a.1.1).total_cmp(&cost(b.1.1)))
                .map(|(index, (_, other))| (index, *other));
            let slot = Place::Stack(self.stack_slots);
            self.stack_slots += 1;
            match victim {
                Some((index, other)) if cost(other) < cost(id) => {
                    self.places[id.index()] = self.places[other.index()].replace(slot);
                    active.remove(index);
                    active.push((to, id));
                }
                _ => self.places[id.index()] = Some(slot),
            }
        }
    }

    /// Returns the registers that hold values both before and after this position, or that
    /// the exit there needs.
    pub fn used_around(&self, position: u32) -> impl Iterator<Item = Place> {
        self.ranges
            .iter()
            .zip(&self.places)
            .filter_map(move |(range, place)| {
                let (from, to) = (*range)?;
                (from < position && position <= to).then_some(())?;
                *place
            })
    }
}

/// Returns the moves for the phis of `to` when coming from `from`.
pub fn moves(graph: &Graph, from: BlockId, to: BlockId) -> Vec<(Id, Id)> {
    let block = &graph.blocks[to];
    let at = block.preds.iter().position(|pred| *pred == from);
    let at = at.expect("the blocks are connected");
    let phis = block.insts.iter().filter(|id| graph.op(**id) == Op::Phi);
    phis.map(|phi| (*phi, graph.insts[phi.index()].args[at]))
        .collect()
}

/// Whether a value that is there after a block before is still there at the start of `block`.
fn live_through(graph: &Graph, live: &[Set], block: BlockId, id: Id) -> bool {
    live[live.len() / 2 + block].contains(graph.root(id).index())
}

/// Returns the values that are used after the end of each block, followed by those that are
/// used after the start.
fn live_at_ends(graph: &Graph) -> Vec<Set> {
    let count = graph.insts.len();
    let blocks = graph.blocks.len();
    let mut live = vec![Set::new(count); blocks * 2];
    let add = |set: &mut Set, id: Id| {
        let root = graph.root(id);
        if needs_place(graph, root) {
            set.insert(root.index());
        }
    };
    let add_exit = |set: &mut Set, exit: usize| {
        let values = graph.snapshot_values(graph.exits[exit].snapshot);
        values.into_iter().for_each(|value| add(set, value));
    };
    let mut changed = true;
    while changed {
        changed = false;
        for &block in graph.order.iter().rev() {
            let mut set = Set::new(count);
            for next in graph.successors(block).into_iter().flatten() {
                set.add_all(&live[blocks + next]);
                if matches!(graph.blocks[block].end, End::Jump(_)) {
                    for (_, value) in moves(graph, block, next) {
                        add(&mut set, value);
                    }
                }
            }
            let at_end = set.clone();
            match graph.blocks[block].end {
                End::Branch { condition, .. } => add(&mut set, condition),
                End::Leave(exit) => add_exit(&mut set, exit),
                End::Return { value, exit } => {
                    add(&mut set, value);
                    add_exit(&mut set, exit);
                }
                End::Jump(_) | End::Resumable { .. } => {}
            }
            for id in graph.blocks[block].insts.iter().rev() {
                let inst = &graph.insts[id.index()];
                set.remove(id.index());
                if inst.op != Op::Phi {
                    inst.args.iter().for_each(|arg| add(&mut set, *arg));
                }
                if let Some(exit) = inst.exit {
                    add_exit(&mut set, exit);
                }
            }
            if live[block] != at_end || live[blocks + block] != set {
                live[block] = at_end;
                live[blocks + block] = set;
                changed = true;
            }
        }
    }
    live
}

/// Returns the blocks in an order where most jumps go to the next one, and each loop stays in
/// one piece. Blocks that leave the loop come last.
fn layout(graph: &Graph) -> Vec<BlockId> {
    let mut layout: Vec<BlockId> = Vec::new();
    let mut open: Vec<BlockId> = graph.order.clone();
    open.reverse();
    // The order puts each block after those that lead to it, but can mix a loop with what
    // comes after it.
    while let Some(block) = open.pop() {
        if layout.contains(&block) {
            continue;
        }
        let inner = graph.loops.iter().rev().find(|one| one.header == block);
        layout.push(block);
        if let Some(one) = inner {
            let (inside, outside): (Vec<_>, Vec<_>) =
                open.into_iter().partition(|other| one.blocks[*other]);
            open = outside;
            open.extend(inside);
        }
    }
    let is_rare = |block: BlockId| {
        let resumes = |end: &End| matches!(end, End::Resumable { resume, .. } if *resume == block);
        let mut preds = graph.blocks[block].preds.iter();
        matches!(graph.blocks[block].end, End::Leave(_))
            || preds.any(|pred| resumes(&graph.blocks[*pred].end))
    };
    let (leaving, staying): (Vec<_>, Vec<_>) =
        layout.into_iter().partition(|block| is_rare(*block));
    staying.into_iter().chain(leaving).collect()
}
