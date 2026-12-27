//! Removes what is not needed, and moves what never changes out of loops.
//!
//! Reading memory gives the same result as before if nothing has written there since. For
//! that, memory is divided into areas, see [`Area`]. Every point of the code has a version of
//! each area, which stands for the last operation that may have changed it. Two reads are the
//! same if they read the same version, and a read does not depend on the loop if the version
//! comes from outside. That covers checks too, as they read what they check.

use std::collections::HashMap;

use pwjs_runtime::Value;
use pwjs_runtime::jit::Failure;

use super::graph::{BlockId, End, Exit, Graph, Id, Op, Repr, is_dominated};
use super::nodes::Program;
use crate::arm64::Cond;

/// Something that can change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Area {
    /// Which objects have the structure with this address.
    Structure(u64),
    /// A slot of the objects with a structure.
    Slot(u64, u32),
    /// A variable at this place of any environment.
    Env(u16),
    Global(u32),
    /// What the elements of objects are.
    Elements,
    /// Whether they are dense, where they are, and how many.
    Shape,
    /// The `length` of arrays.
    Length,
    /// Where the slots of objects are.
    Slots,
    /// Which objects can get more properties in their cells.
    Growth,
    /// Which cells the GC knows to have changed.
    Dirty,
    Epoch,
    /// All properties.
    Properties,
    /// All values, see `Op::is_barrier`.
    Values,
}

/// What an operation reads. `None` if the result only depends on the arguments, and is there
/// everywhere.
fn area(op: Op) -> Option<Area> {
    Some(match op {
        Op::CheckStructure(structure) => Area::Structure(structure),
        Op::LoadSlot { structure, slot } => Area::Slot(structure, slot),
        Op::LoadEnv(slot) => Area::Env(slot),
        Op::LoadGlobal(index) => Area::Global(index),
        Op::GetElement | Op::LoadElement => Area::Elements,
        Op::CheckDense | Op::ElementsStart | Op::ElementsLength => Area::Shape,
        Op::ArrayLength => Area::Length,
        Op::Slots => Area::Slots,
        Op::CheckGrows => Area::Growth,
        Op::MarkDirty => Area::Dirty,
        Op::CheckEpoch(_) => Area::Epoch,
        Op::GetNamed(_) | Op::GetSuper | Op::GetPrivate => Area::Properties,
        // Only these can change with the epoch: a prototype, and what a class has.
        Op::PrototypeOf | Op::CheckPlainClass => Area::Epoch,
        op if op.is_constant() => return None,
        _ => Area::Values,
    })
}

/// Whether an operation may change what is in an area.
fn changes(op: Op, area: Area) -> bool {
    if area == Area::Values || op.is_barrier() {
        return op.is_barrier();
    }
    match op {
        Op::CallNative(_) => true,
        // These can do anything to an object, and run the GC.
        Op::SetNamed(_) | Op::SetPrivate | Op::DefineNamed { .. } => !matches!(
            area,
            Area::Env(_) | Area::Global(_) | Area::Elements | Area::Shape | Area::Length
        ),
        // These can run the GC.
        Op::NewObject(_)
        | Op::AddStrings
        | Op::NewArray(_)
        | Op::NewClosure(_)
        | Op::NewEnv(_)
        | Op::CopyEnv
        | Op::GetArrayIterator => area == Area::Dirty,
        // The new slot belonged to nobody before.
        Op::AddProperty { before, .. } => {
            area == Area::Structure(before) || area == Area::Properties
        }
        Op::StoreSlot { structure, slot } => {
            area == Area::Slot(structure, slot) || area == Area::Properties
        }
        // These can add an element at the end.
        Op::SetElement | Op::DefineElement(_) | Op::AppendElement => matches!(
            area,
            Area::Elements | Area::Shape | Area::Length | Area::Properties
        ),
        Op::PushElement => matches!(area, Area::Shape | Area::Length | Area::Properties),
        Op::StoreElement => area == Area::Elements,
        Op::StoreEnv(slot) => area == Area::Env(slot),
        Op::StoreGlobal(index) => area == Area::Global(index),
        _ => false,
    }
}

/// Whether two of the operation with the same arguments and memory give the same result.
fn is_repeatable(op: Op) -> bool {
    !op.has_effect() && !matches!(op, Op::Phi | Op::Register(_))
}

/// Whether the operation is fine at any place where its arguments are there.
fn is_harmless(op: Op) -> bool {
    is_repeatable(op)
        && matches!(area(op), None | Some(Area::Values))
        && !matches!(op, Op::OuterEnv(_) | Op::ObjectOr | Op::HomeObject)
}

/// Where a version of an area comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Version {
    Start,
    /// Several versions meet here.
    Block(BlockId),
    Op(Id),
}

pub fn simplify(program: &Program<'_>, graph: &mut Graph) {
    remove_phis(graph);
    let versions = remove_repeated(graph);
    leave_loops(program, graph, &versions);
    remove_phis(graph);
    remove_repeated(graph);
    // Everything stays where it is from here on.
    for inst in &mut graph.insts {
        let count = match inst.op {
            Op::Slots => 1,
            Op::LoadSlot { .. } => 2,
            Op::LoadElement => 3,
            _ => continue,
        };
        inst.args.truncate(count);
    }
    remove_unused(graph);
    find_virtual(program, graph);
    remove_unused(graph);
}

/// How many properties the virtual objects of a snapshot can have together.
const MAX_VIRTUAL_PROPERTIES: usize = 24;

/// Finds the objects that only exist for snapshots, and leaves out creating them.
fn find_virtual(program: &Program<'_>, graph: &mut Graph) {
    let mut escapes = vec![false; graph.insts.len()];
    let mut used_exits = Vec::new();
    for block in &graph.order {
        for id in &graph.blocks[*block].insts {
            let inst = &graph.insts[id.index()];
            for (at, arg) in inst.args.iter().enumerate() {
                if at > 0 || !matches!(inst.op, Op::AddProperty { .. }) {
                    escapes[graph.root(*arg).index()] = true;
                }
            }
            used_exits.extend(inst.exit);
            // The frame gets everything before other code runs.
            if let (Op::Call(_), Some(exit)) = (inst.op, inst.exit) {
                for (_, value) in &graph.snapshots[graph.exits[exit].snapshot].values {
                    escapes[graph.root(*value).index()] = true;
                }
            }
            // The frames for the call need `this` and the callee.
            if let (Op::CallNative(_), Some(exit)) = (inst.op, inst.exit) {
                let snapshot = &graph.snapshots[graph.exits[exit].snapshot];
                for (register, value) in &snapshot.values {
                    if program.is_header(*register) {
                        escapes[graph.root(*value).index()] = true;
                    }
                }
            }
        }
        match graph.blocks[*block].end {
            End::Leave(exit) => used_exits.push(exit),
            End::Return { value, exit } => {
                escapes[graph.root(value).index()] = true;
                used_exits.push(exit);
            }
            End::Jump(_) | End::Branch { .. } | End::Resumable { .. } => {}
        }
    }
    let is_object = |id: Id| matches!(graph.op(id), Op::NewObject(_));
    // Too many at once would not fit where the code puts them.
    for exit in used_exits {
        let snapshot = &graph.snapshots[graph.exits[exit].snapshot];
        let objects = snapshot.values.iter().map(|(_, value)| *value);
        let mut objects: Vec<_> = objects
            .filter(|value| is_object(graph.root(*value)) && !escapes[graph.root(*value).index()])
            .collect();
        objects.sort_unstable();
        objects.dedup();
        let count: usize = objects
            .iter()
            .map(|object| graph.virtual_object(*object).1.len())
            .sum();
        if count > MAX_VIRTUAL_PROPERTIES {
            for object in objects {
                escapes[graph.root(object).index()] = true;
            }
        }
    }
    let is_virtual = (0..graph.insts.len() as u32).map(|index| {
        let id = Id(index);
        let root = graph.root(id);
        let is_change = matches!(graph.op(id), Op::NewObject(_) | Op::AddProperty { .. });
        is_change && is_object(root) && !escapes[root.index()]
    });
    let is_virtual: Vec<_> = is_virtual.collect();
    for block in &mut graph.blocks {
        block.insts.retain(|id| !is_virtual[id.index()]);
    }
    graph.is_virtual = is_virtual;
}

/// Replaces each use of an operation by another one.
fn replace_all(graph: &mut Graph, replacements: &[Option<Id>]) {
    let resolve = |mut id: Id| {
        while let Some(other) = replacements[id.index()] {
            id = other;
        }
        id
    };
    for inst in &mut graph.insts {
        inst.args.iter_mut().for_each(|arg| *arg = resolve(*arg));
    }
    for snapshot in &mut graph.snapshots {
        let values = snapshot.values.iter_mut();
        values.for_each(|(_, value)| *value = resolve(*value));
    }
    for block in &mut graph.blocks {
        match &mut block.end {
            End::Branch {
                condition: value, ..
            }
            | End::Return { value, .. } => *value = resolve(*value),
            End::Jump(_) | End::Leave(_) | End::Resumable { .. } => {}
        }
        block.insts.retain(|id| replacements[id.index()].is_none());
    }
}

/// Removes phis where all ways bring the same value.
fn remove_phis(graph: &mut Graph) {
    let mut replacements: Vec<Option<Id>> = vec![None; graph.insts.len()];
    let resolve = |replacements: &[Option<Id>], mut id: Id| {
        while let Some(other) = replacements[id.index()] {
            id = other;
        }
        id
    };
    let mut changed = true;
    while changed {
        changed = false;
        for index in 0..graph.insts.len() {
            let id = Id(index as u32);
            if graph.op(id) != Op::Phi || replacements[index].is_some() {
                continue;
            }
            let args = graph.insts[index].args.iter();
            let mut others = args
                .map(|arg| resolve(&replacements, *arg))
                .filter(|arg| *arg != id);
            let Some(first) = others.next() else {
                continue;
            };
            if others.all(|other| other == first) {
                replacements[index] = Some(first);
                changed = true;
            }
        }
    }
    replace_all(graph, &replacements);
}

/// What identifies an operation among repeatable ones.
type Key = (Op, Vec<Id>, Version);

struct Known {
    dominators: Vec<BlockId>,
    /// Operations that were done already, with the results.
    done: HashMap<Key, Vec<(BlockId, Id)>>,
}

impl Known {
    fn find(&self, key: &Key, block: BlockId) -> Option<Id> {
        // The latest one, as that has the last change of a virtual object.
        let mut done = self.done.get(key)?.iter().rev();
        let found = done.find(|(other, _)| is_dominated(&self.dominators, block, *other));
        found.map(|(_, id)| *id)
    }

    fn add(&mut self, key: Key, block: BlockId, result: Id) {
        self.done.entry(key).or_default().push((block, result));
    }
}

/// Removes operations that were done before with the same result. Returns the version of the
/// area that each of the others reads.
fn remove_repeated(graph: &mut Graph) -> Vec<Version> {
    let mut areas: Vec<Area> = Vec::new();
    for inst in &graph.insts {
        let mut used: Vec<Area> = area(inst.op).into_iter().collect();
        match inst.op {
            Op::NewObject(structure) => used.push(Area::Structure(structure)),
            Op::AddProperty { after, slot, .. } => {
                used.push(Area::Structure(after));
                used.extend((0..=slot).map(|slot| Area::Slot(after, slot)));
            }
            Op::StoreSlot { structure, slot } => used.push(Area::Slot(structure, slot)),
            Op::StoreEnv(slot) => used.push(Area::Env(slot)),
            Op::StoreElement => used.push(Area::Elements),
            _ => {}
        }
        for area in used {
            if !areas.contains(&area) {
                areas.push(area);
            }
        }
    }
    areas.extend(
        [Area::Growth, Area::Dirty, Area::Values]
            .into_iter()
            .filter(|area| !areas.contains(area))
            .collect::<Vec<_>>(),
    );
    let number = |area: Area| areas.iter().position(|other| *other == area);
    // For each loop, whether it changes each area.
    let changed_in_loops: HashMap<BlockId, Vec<bool>> = graph
        .loops
        .iter()
        .map(|one| {
            let mut changed = vec![false; areas.len()];
            for (block, _) in one.blocks.iter().enumerate().filter(|(_, inside)| **inside) {
                for id in &graph.blocks[block].insts {
                    for (changed, area) in changed.iter_mut().zip(&areas) {
                        *changed |= changes(graph.op(*id), *area);
                    }
                }
            }
            (one.header, changed)
        })
        .collect();

    let mut known = Known {
        dominators: graph.dominators(),
        done: HashMap::new(),
    };
    let mut versions = vec![Version::Start; graph.insts.len()];
    let mut replacements: Vec<Option<Id>> = vec![None; graph.insts.len()];
    let mut at_end: Vec<Vec<Version>> = vec![Vec::new(); graph.blocks.len()];
    for block in graph.order.clone() {
        let preds = &graph.blocks[block].preds;
        let mut current = match preds.first() {
            None => vec![Version::Start; areas.len()],
            Some(first) => at_end[*first].clone(),
        };
        if let Some(changed) = changed_in_loops.get(&block) {
            for (version, changed) in current.iter_mut().zip(changed) {
                if *changed {
                    *version = Version::Block(block);
                }
            }
        } else {
            for pred in preds.iter().skip(1) {
                for (version, other) in current.iter_mut().zip(&at_end[*pred]) {
                    if version != other {
                        *version = Version::Block(block);
                    }
                }
            }
        }
        for id in graph.blocks[block].insts.clone() {
            for arg in &mut graph.insts[id.index()].args {
                while let Some(other) = replacements[arg.index()] {
                    *arg = other;
                }
            }
            if let Some(result) = compute(graph, id) {
                replacements[id.index()] = Some(result);
                continue;
            }
            let op = graph.op(id);
            let version = area(op).map_or(Version::Start, |area| {
                current[number(area).expect("all areas are in the list")]
            });
            versions[id.index()] = version;
            if is_repeatable(op) {
                let key = (op, key_args(graph, id), version);
                if let Some(result) = known.find(&key, block) {
                    replacements[id.index()] = Some(result);
                    continue;
                }
                known.add(key, block, id);
            }
            for (version, area) in current.iter_mut().zip(&areas) {
                if changes(op, *area) {
                    *version = Version::Op(id);
                }
            }
            learn(graph, &mut known, block, id, |area| {
                number(area).map(|number| current[number])
            });
        }
        at_end[block] = current;
    }
    // Phis can have arguments from later on.
    replace_all(graph, &replacements);
    versions
}

/// Returns the arguments that decide about the result, without the checks they went through.
fn key_args(graph: &Graph, id: Id) -> Vec<Id> {
    let inst = &graph.insts[id.index()];
    let count = match inst.op {
        Op::Slots => 1,
        // The address of the slots follows from the object.
        Op::LoadSlot { .. } => return vec![graph.root(inst.args[1])],
        Op::ElementsStart | Op::ElementsLength | Op::ArrayLength => 1,
        Op::LoadElement => return vec![graph.root(inst.args[2]), graph.root(inst.args[1])],
        _ => inst.args.len(),
    };
    let args = inst.args[..count].iter();
    args.map(|arg| graph.root(*arg)).collect()
}

/// Remembers what else is known after an operation, as if that had been done.
fn learn(
    graph: &Graph,
    known: &mut Known,
    block: BlockId,
    id: Id,
    version: impl Fn(Area) -> Option<Version>,
) {
    let find_version = version;
    let version = |area: Area| find_version(area).expect("all areas are in the list");
    let inst = &graph.insts[id.index()];
    let root = |arg: Id| graph.root(arg);
    match inst.op {
        Op::CheckStructure(_) | Op::CheckCode(_) => {
            let key = (Op::CheckObject, vec![root(id)], version(Area::Values));
            known.add(key, block, id);
        }
        Op::NewObject(structure) => {
            for (op, version) in [
                (Op::CheckObject, version(Area::Values)),
                (
                    Op::CheckStructure(structure),
                    version(Area::Structure(structure)),
                ),
                (Op::CheckGrows, version(Area::Growth)),
                (Op::MarkDirty, version(Area::Dirty)),
            ] {
                known.add((op, vec![id], version), block, id);
            }
        }
        Op::AddProperty {
            before,
            after,
            slot,
        } => {
            let object = root(id);
            // The other slots are the same as before. An area that is not in the list belongs
            // to a structure that nothing is known about.
            for slot in 0..slot {
                let key = |structure| {
                    let load = Op::LoadSlot { structure, slot };
                    let version = find_version(Area::Slot(structure, slot))?;
                    Some((load, vec![object], version))
                };
                if let (Some(before), Some(after)) = (key(before), key(after))
                    && let Some(value) = known.find(&before, block)
                {
                    known.add(after, block, value);
                }
            }
            let key = (
                Op::CheckStructure(after),
                vec![object],
                version(Area::Structure(after)),
            );
            known.add(key, block, id);
            // The next property has to refer to this one, and not to what was there before.
            let key = (Op::CheckGrows, vec![object], version(Area::Growth));
            known.add(key, block, id);
            let load = Op::LoadSlot {
                structure: after,
                slot,
            };
            let key = (load, vec![object], version(Area::Slot(after, slot)));
            known.add(key, block, inst.args[1]);
        }
        Op::StoreSlot { structure, slot } => {
            let load = Op::LoadSlot { structure, slot };
            let key = (
                load,
                vec![root(inst.args[1])],
                version(Area::Slot(structure, slot)),
            );
            known.add(key, block, inst.args[2]);
        }
        Op::StoreElement => {
            let args = vec![root(inst.args[2]), root(inst.args[1])];
            let key = (Op::LoadElement, args, version(Area::Elements));
            known.add(key, block, inst.args[3]);
        }
        Op::StoreEnv(slot) => {
            let key = (
                Op::LoadEnv(slot),
                vec![root(inst.args[0])],
                version(Area::Env(slot)),
            );
            known.add(key, block, inst.args[1]);
        }
        _ => {}
    }
}

/// A simpler form of an operation.
enum Simpler {
    /// The result is there already.
    Known(Id),
    Op(Op, Vec<Id>),
}

/// Returns the result of an operation if there is one already, and changes the operation if
/// it has a simpler form.
fn compute(graph: &mut Graph, id: Id) -> Option<Id> {
    match find_simpler(graph, id)? {
        Simpler::Known(result) => Some(result),
        Simpler::Op(op, args) => {
            let inst = &mut graph.insts[id.index()];
            (inst.op, inst.args, inst.exit) = (op, args, None);
            inst.repr = op.repr();
            None
        }
    }
}

fn find_simpler(graph: &Graph, id: Id) -> Option<Simpler> {
    let inst = &graph.insts[id.index()];
    let op = inst.op;
    let args = &inst.args;
    let op_of = |id: Id| graph.op(graph.root(id));
    let first_arg = |id: Id| graph.insts[graph.root(id).index()].args[0];
    match op {
        Op::CheckInt | Op::CheckNumber => {
            let wants_int = op == Op::CheckInt;
            match op_of(args[0]) {
                Op::ToAny => {
                    let number = first_arg(args[0]);
                    match graph.repr(number) {
                        Repr::Int if wants_int => return Some(Simpler::Known(number)),
                        Repr::Double if !wants_int => return Some(Simpler::Known(number)),
                        Repr::Int => return Some(Simpler::Op(Op::IntToDouble, vec![number])),
                        _ => {}
                    }
                }
                Op::Constant(bits) => {
                    if let Some(int) = int_from_bits(bits) {
                        if wants_int {
                            return Some(Simpler::Op(Op::Int(int), vec![]));
                        } else {
                            return Some(Simpler::Op(Op::Double(f64::from(int).to_bits()), vec![]));
                        }
                    }
                }
                _ => {}
            }
        }
        Op::IntToDouble => {
            if let Op::Int(int) = op_of(args[0]) {
                return Some(Simpler::Op(Op::Double(f64::from(int).to_bits()), vec![]));
            }
        }
        Op::ToAny => match op_of(args[0]) {
            Op::Int(int) => {
                return Some(Simpler::Op(
                    Op::Constant(Value::from_i32(int).to_bits()),
                    vec![],
                ));
            }
            Op::CheckInt | Op::CheckNumber | Op::IntOf | Op::DoubleOf => {
                return Some(Simpler::Known(first_arg(args[0])));
            }
            _ => {}
        },
        Op::CheckExact => {
            if op_of(args[0]) == Op::IntToDouble {
                return Some(Simpler::Known(first_arg(args[0])));
            }
        }
        Op::CheckNotEmpty => {
            let is_something = match op_of(args[0]) {
                Op::ToAny => true,
                Op::Constant(bits) => bits != Value::EMPTY.to_bits(),
                _ => false,
            };
            if is_something {
                return Some(Simpler::Known(args[0]));
            }
        }
        Op::CheckIs(wanted) if op_of(args[0]) == Op::Constant(wanted) => {
            return Some(Simpler::Known(args[0]));
        }
        Op::Truncate => {
            if op_of(args[0]) == Op::IntToDouble {
                return Some(Simpler::Known(first_arg(args[0])));
            }
        }
        Op::IsTrue => {
            if op_of(args[0]) == Op::ToAny && graph.repr(first_arg(args[0])) == Repr::Bool {
                return Some(Simpler::Known(first_arg(args[0])));
            }
        }
        Op::Not => {
            if op_of(args[0]) == Op::Not {
                return Some(Simpler::Known(first_arg(args[0])));
            }
        }
        Op::CompareDouble(cond) => {
            let int = |arg: Id| match op_of(arg) {
                Op::IntToDouble => Some(first_arg(arg)),
                _ => None,
            };
            if let (Some(x), Some(y)) = (int(args[0]), int(args[1])) {
                let cond = match cond {
                    Cond::Mi => Cond::Lt,
                    Cond::Ls => Cond::Le,
                    other => other,
                };
                return Some(Simpler::Op(Op::CompareInt(cond), vec![x, y]));
            }
        }
        _ => {}
    }
    None
}

fn int_from_bits(bits: u64) -> Option<i32> {
    let int = bits as u32 as i32;
    (Value::from_i32(int).to_bits() == bits).then_some(int)
}

/// Moves operations before the loops that do not change them.
fn leave_loops(program: &Program<'_>, graph: &mut Graph, versions: &[Version]) {
    let dominators = graph.dominators();
    for number in 0..graph.loops.len() {
        let one = &graph.loops[number];
        let (before, snapshot) = (one.before, one.snapshot);
        let is_inside = one.blocks.clone();
        let ends = one.ends.clone();
        for block in graph.order.clone() {
            if !is_inside[block] {
                continue;
            }
            // Such a block runs in every round that gets to the end.
            let is_certain = ends
                .iter()
                .all(|end| is_dominated(&dominators, *end, block));
            for id in graph.blocks[block].insts.clone() {
                let inst = &graph.insts[id.index()];
                let is_outside = |id: Id| !is_inside[graph.insts[id.index()].block];
                let is_same = match versions[id.index()] {
                    Version::Start => true,
                    Version::Block(block) => !is_inside[block],
                    Version::Op(id) => is_outside(id),
                };
                if !is_repeatable(inst.op)
                    || !is_same
                    || !inst.args.iter().all(|arg| is_outside(*arg))
                {
                    continue;
                }
                let mut exit = None;
                if let Some(old) = inst.exit {
                    let Some((function, failure)) = graph.exits[old].failure else {
                        continue;
                    };
                    let failure = (
                        function,
                        Failure {
                            was_early: true,
                            ..failure
                        },
                    );
                    if !is_certain || program.request.failed.contains(&failure) {
                        continue;
                    }
                    graph.exits.push(Exit {
                        snapshot,
                        failure: Some(failure),
                    });
                    exit = Some(graph.exits.len() - 1);
                } else if !is_certain && !is_harmless(inst.op) {
                    continue;
                }
                graph.blocks[block].insts.retain(|other| *other != id);
                graph.blocks[before].insts.push(id);
                let inst = &mut graph.insts[id.index()];
                inst.block = before;
                inst.exit = exit;
            }
        }
    }
}

/// Removes operations that nothing uses.
fn remove_unused(graph: &mut Graph) {
    let mut is_used = vec![false; graph.insts.len()];
    let mut open = Vec::new();
    for block in graph.order.clone() {
        for id in &graph.blocks[block].insts {
            let inst = &graph.insts[id.index()];
            // Leaving out a check could hide an error that the interpreter would throw.
            if inst.op.has_effect() || inst.op == Op::MarkDirty || inst.exit.is_some() {
                open.push(*id);
            }
            if let Some(exit) = inst.exit {
                open.extend(graph.snapshot_values(graph.exits[exit].snapshot));
            }
        }
        match graph.blocks[block].end {
            End::Branch { condition, .. } => open.push(condition),
            End::Leave(exit) => {
                open.extend(graph.snapshot_values(graph.exits[exit].snapshot));
            }
            End::Return { value, exit } => {
                open.push(value);
                open.extend(graph.snapshot_values(graph.exits[exit].snapshot));
            }
            End::Jump(_) | End::Resumable { .. } => {}
        }
    }
    while let Some(id) = open.pop() {
        if !std::mem::replace(&mut is_used[id.index()], true) {
            open.extend(&graph.insts[id.index()].args);
        }
    }
    for block in &mut graph.blocks {
        block.insts.retain(|id| is_used[id.index()]);
    }
}
