//! Writes the machine code for a graph.
//!
//! Registers 0 and 9 to 17, and the float registers 0 to 2, 16 and 17, never hold a value
//! between two operations. Every operation reads its arguments and does its checks before it
//! writes the result, as that can go to the register of an argument or of something that an
//! exit needs.

use pwjs_bytecode::Op as Code;
use pwjs_runtime::Value;
use pwjs_runtime::jit::{
    CallKind, CallResult, Failure, Helpers, Intrinsic, LoopExit, OptimizedLoop, OptimizedUnit,
    OtherFunction, THROWN,
};

use super::graph::{BlockId, End, Graph, Id, Op, Repr};
use super::nodes::{Node, Program, arguments};
use super::registers::{Calls, Place, Places, UNSAVED, calls, moves};
use crate::arm64::{Assembler, Cond, Float, Label, Reg, SP, ZERO};
use crate::baseline::{
    ARGUMENT_COUNT, CALLEE, CALLER, CODE, HEADER_WORDS, NEW_TARGET, RETURN, SAVED_PC, STACK, THIS,
    leave_with_position, return_to_caller,
};
use crate::memory::CodeMemory;
use crate::objects;

const FRAME: Reg = Reg(19);
const INT32: Reg = Reg(20);
const DOUBLE: Reg = Reg(21);
const NOT_CELL: Reg = Reg(22);
const VM: Reg = Reg(23);

const INT32_TAG: u64 = 0xFFFE << 48;
const DOUBLE_OFFSET: u64 = 1 << 49;

/// Room on the native stack to save registers around calls: one word for each that has to be
/// saved by the caller.
const SAVE_WORDS: usize = UNSAVED.len() + 32;
/// More does not fit into the instructions that move the stack pointer.
const MAX_STACK: usize = 4000;

/// How many rounds the code takes in the test mode before it gives up.
const ROUNDS_BEFORE_GIVING_UP: u64 = 3;

/// Where a move gets something from.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Source {
    Place(Place),
    Constant(u64),
}

struct Emitter<'a> {
    asm: Assembler,
    program: &'a Program<'a>,
    graph: &'a Graph,
    places: Places,
    helpers: &'static Helpers,
    blocks: Vec<Label>,
    /// Exits to write at the end, with whether they are for an exception.
    exits: Vec<(Label, usize, bool)>,
    /// What to write at the end for rare cases: the operation, where it starts, and where it
    /// goes on.
    rare: Vec<(Id, Label, Label)>,
    table: Vec<LoopExit>,
    /// The same for a unit.
    failures: Vec<(usize, Failure)>,
    /// Where a unit goes on after other code ran, by position.
    entries: Vec<(u32, usize)>,
    /// Calls that need a helper: the operation, where that starts, and where to go on.
    slow_calls: Vec<(Id, Label, Label)>,
    /// Comparisons that only the branch right after them uses.
    fused: Vec<bool>,
    counter: usize,
}

/// Returns `None` if there are too many values.
pub fn emit(program: &Program<'_>, graph: &Graph) -> Option<OptimizedLoop> {
    let places = Places::new(graph);
    let stack = (SAVE_WORDS + places.stack_slots) * 8;
    // The stack pointer has to stay a multiple of 16.
    let stack = stack.next_multiple_of(16);
    if stack > MAX_STACK {
        return None;
    }
    let counter = Box::new(std::cell::Cell::new(ROUNDS_BEFORE_GIVING_UP));
    let mut e = Emitter::new(program, graph, places, counter.as_ptr().expose_provenance());
    e.asm.save_all_registers();
    e.asm.sub_imm(SP, SP, stack as u32);
    e.asm.mov(FRAME, Reg(0));
    e.asm.mov(VM, Reg(2));
    e.asm.mov_imm(INT32, INT32_TAG);
    e.asm.mov_imm(DOUBLE, DOUBLE_OFFSET);
    e.asm.mov_imm(NOT_CELL, INT32_TAG | 2);
    e.all_blocks();
    for (label, exit, is_exception) in std::mem::take(&mut e.exits) {
        e.asm.bind(label);
        e.leave(exit, is_exception, stack);
    }
    let memory = CodeMemory::new(&e.asm.finish()?)?;
    Some(OptimizedLoop {
        enter: memory.address(0).addr(),
        memory: Box::new((memory, counter)),
        words: program.count,
        exits: e.table.into(),
    })
}

/// The same for a unit.
pub fn emit_unit(program: &Program<'_>, graph: &Graph) -> Option<OptimizedUnit> {
    let places = Places::new(graph);
    if (SAVE_WORDS + places.stack_slots) * 8 > STACK {
        return None;
    }
    let counter = Box::new(std::cell::Cell::new(ROUNDS_BEFORE_GIVING_UP));
    let mut e = Emitter::new(program, graph, places, counter.as_ptr().expose_provenance());
    // The first block of the machine code is the entry, and other code jumps there.
    e.entries.push((program.request.start, 0));
    e.all_blocks();
    for (id, start, back) in std::mem::take(&mut e.slow_calls) {
        e.asm.bind(start);
        e.call_with_helper(id, back);
    }
    for (label, exit, is_exception) in std::mem::take(&mut e.exits) {
        e.asm.bind(label);
        e.leave(exit, is_exception, STACK);
    }
    let memory = CodeMemory::new(&e.asm.finish()?)?;
    let entries = e.entries.iter();
    let entries = entries.map(|(position, at)| (*position, memory.address(*at).addr()));
    Some(OptimizedUnit {
        entries: entries.collect(),
        memory: Box::new((memory, counter)),
        failures: e.failures.into(),
    })
}

/// Finds the comparisons that do not need a register for their result.
fn find_fused(graph: &Graph) -> Vec<bool> {
    let mut uses = vec![0; graph.insts.len()];
    let mut fused = vec![false; graph.insts.len()];
    for block in &graph.order {
        for id in &graph.blocks[*block].insts {
            let inst = &graph.insts[id.index()];
            inst.args.iter().for_each(|arg| uses[arg.index()] += 1);
            if let Some(exit) = inst.exit {
                let values = graph.snapshot_values(graph.exits[exit].snapshot);
                values.iter().for_each(|value| uses[value.index()] += 1);
            }
        }
        match graph.blocks[*block].end {
            End::Branch { condition, .. } => uses[condition.index()] += 1,
            End::Leave(exit) => {
                let values = graph.snapshot_values(graph.exits[exit].snapshot);
                values.iter().for_each(|value| uses[value.index()] += 1);
            }
            End::Return { value, exit } => {
                uses[value.index()] += 1;
                let values = graph.snapshot_values(graph.exits[exit].snapshot);
                values.iter().for_each(|value| uses[value.index()] += 1);
            }
            End::Jump(_) | End::Resumable { .. } => {}
        }
    }
    for block in &graph.order {
        let block = &graph.blocks[*block];
        if let End::Branch { condition, .. } = block.end
            && block.insts.last() == Some(&condition)
            && uses[condition.index()] == 1
        {
            fused[condition.index()] = matches!(
                graph.op(condition),
                Op::CompareInt(_) | Op::CompareDouble(_) | Op::Is(_)
            );
        }
    }
    fused
}

const fn offset(register: u16) -> usize {
    register as usize * 8
}

const fn stack_slot(slot: usize) -> usize {
    (SAVE_WORDS + slot) * 8
}

/// Where a register gets saved around calls. `None` if calls leave it alone.
fn save_slot(place: Place) -> Option<usize> {
    match place {
        Place::Reg(reg) => UNSAVED.contains(&reg.0).then_some((reg.0 as usize - 1) * 8),
        Place::Float(float) => {
            let is_saved = (8..16).contains(&float.0);
            (!is_saved).then_some((UNSAVED.len() + float.0 as usize) * 8)
        }
        Place::Stack(_) => None,
    }
}

impl<'a> Emitter<'a> {
    fn new(program: &'a Program<'a>, graph: &'a Graph, places: Places, counter: usize) -> Self {
        let mut asm = Assembler::default();
        Self {
            blocks: graph.blocks.iter().map(|_| asm.label()).collect(),
            asm,
            program,
            graph,
            places,
            helpers: program.request.functions[0].request.helpers,
            exits: Vec::new(),
            rare: Vec::new(),
            table: Vec::new(),
            failures: Vec::new(),
            entries: Vec::new(),
            slow_calls: Vec::new(),
            fused: find_fused(graph),
            counter,
        }
    }

    /// Writes everything but the exits.
    fn all_blocks(&mut self) {
        let layout = self.places.layout.clone();
        for (at, &block) in layout.iter().enumerate() {
            let label = self.blocks[block];
            self.asm.bind(label);
            for &id in &self.graph.blocks[block].insts {
                self.inst(id);
            }
            self.end(block, layout.get(at + 1).copied());
        }
        for (id, start, back) in std::mem::take(&mut self.rare) {
            self.asm.bind(start);
            self.rare_case(id);
            self.asm.jump(back);
        }
    }

    fn args(&self, id: Id) -> Vec<Id> {
        self.graph.insts[id.index()].args.clone()
    }

    fn place(&self, id: Id) -> Option<Place> {
        self.places.places[self.graph.root(id).index()]
    }

    // Values

    /// Returns a register with the value, which is `scratch` if it is not in one.
    fn reg(&mut self, id: Id, scratch: Reg) -> Reg {
        match self.source(id) {
            Source::Place(Place::Reg(reg)) => reg,
            Source::Place(Place::Stack(slot)) => {
                self.asm.load(scratch, SP, stack_slot(slot));
                scratch
            }
            Source::Constant(bits) => {
                self.asm.mov_imm(scratch, bits);
                scratch
            }
            Source::Place(Place::Float(_)) => unreachable!("the value is not a double"),
        }
    }

    fn float(&mut self, id: Id, scratch: Float) -> Float {
        match self.source(id) {
            Source::Place(Place::Float(float)) => float,
            Source::Place(Place::Stack(slot)) => {
                self.asm.load_float(scratch, SP, stack_slot(slot));
                scratch
            }
            other => unreachable!("{other:?} is not a double"),
        }
    }

    fn source(&self, id: Id) -> Source {
        match self.graph.op(self.graph.root(id)) {
            Op::Constant(bits) => Source::Constant(bits),
            Op::Int(int) => Source::Constant((int as u32).into()),
            _ => Source::Place(self.place(id).expect("the value has a place")),
        }
    }

    /// Returns the register for a result, or `scratch` if it goes to the stack. Only for
    /// operations that do not need anything after they start writing.
    fn target(&self, id: Id, scratch: Reg) -> Reg {
        match self.place(id) {
            Some(Place::Reg(reg)) => reg,
            _ => scratch,
        }
    }

    fn float_target(&self, id: Id, scratch: Float) -> Float {
        match self.place(id) {
            Some(Place::Float(float)) => float,
            _ => scratch,
        }
    }

    /// Stores a result.
    fn set(&mut self, id: Id, src: Reg) {
        match self.place(id) {
            Some(Place::Reg(reg)) if reg == src => {}
            Some(Place::Reg(reg)) => self.asm.mov(reg, src),
            Some(Place::Stack(slot)) => self.asm.store(src, SP, stack_slot(slot)),
            // Nothing uses the result.
            _ => {}
        }
    }

    fn set_float(&mut self, id: Id, src: Float) {
        match self.place(id) {
            Some(Place::Float(float)) if float == src => {}
            Some(Place::Float(float)) => self.asm.fmov(float, src),
            Some(Place::Stack(slot)) => self.asm.store_float(src, SP, stack_slot(slot)),
            _ => {}
        }
    }

    /// Returns a register with the value in the form that JS values have. Uses registers 12
    /// to 14 for doubles.
    fn boxed(&mut self, id: Id, scratch: Reg) -> Reg {
        match self.graph.repr(id) {
            Repr::Int => {
                let value = self.reg(id, scratch);
                self.asm.or(scratch, value, INT32);
                scratch
            }
            Repr::Bool => {
                let value = self.reg(id, Reg(12));
                self.asm.mov_imm(Reg(13), Value::FALSE.to_bits());
                self.asm.add(scratch, value, Reg(13));
                scratch
            }
            Repr::Double => {
                let value = self.float(id, Float(1));
                self.box_float(scratch, value);
                scratch
            }
            _ => self.reg(id, scratch),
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

    /// Moves several values at the same time.
    fn move_all(&mut self, mut moves: Vec<(Place, Source)>) {
        moves.retain(|(dst, src)| *src != Source::Place(*dst));
        while !moves.is_empty() {
            // A place that no other move still has to read can be written.
            let free = moves
                .iter()
                .position(|(dst, _)| moves.iter().all(|(_, src)| *src != Source::Place(*dst)));
            if let Some(at) = free {
                let (dst, src) = moves.swap_remove(at);
                self.move_one(dst, src);
                continue;
            }
            // Only cycles are left. Moving one value out of the way breaks one.
            let (_, src) = moves[0];
            let away = match src {
                Source::Place(Place::Float(_)) => Place::Float(Float(16)),
                _ => Place::Reg(Reg(16)),
            };
            self.move_one(away, src);
            for (_, other) in &mut moves {
                if *other == src {
                    *other = Source::Place(away);
                }
            }
        }
    }

    fn move_one(&mut self, dst: Place, src: Source) {
        match (dst, src) {
            (Place::Reg(dst), Source::Constant(bits)) => self.asm.mov_imm(dst, bits),
            (Place::Reg(dst), Source::Place(Place::Reg(src))) => self.asm.mov(dst, src),
            (Place::Reg(dst), Source::Place(Place::Stack(slot))) => {
                self.asm.load(dst, SP, stack_slot(slot));
            }
            (Place::Float(dst), Source::Place(Place::Float(src))) => self.asm.fmov(dst, src),
            (Place::Float(dst), Source::Place(Place::Stack(slot))) => {
                self.asm.load_float(dst, SP, stack_slot(slot));
            }
            (Place::Float(dst), Source::Place(Place::Reg(src))) => {
                self.asm.to_float_bits(dst, src);
            }
            (Place::Stack(slot), Source::Place(Place::Reg(src))) => {
                self.asm.store(src, SP, stack_slot(slot));
            }
            (Place::Stack(slot), Source::Place(Place::Float(src))) => {
                self.asm.store_float(src, SP, stack_slot(slot));
            }
            (Place::Stack(_), src) => {
                self.move_one(Place::Reg(Reg(17)), src);
                self.move_one(dst, Source::Place(Place::Reg(Reg(17))));
            }
            (dst, src) => unreachable!("a move from {src:?} to {dst:?}"),
        }
    }

    // Calls

    /// Returns the registers that have to be saved around a call for an operation.
    fn saved(&self, id: Id) -> Vec<(Place, usize)> {
        let position = self.places.positions[id.index()];
        let used = self.places.used_around(position);
        used.filter_map(|place| Some((place, save_slot(place)?)))
            .collect()
    }

    fn save(&mut self, saved: &[(Place, usize)]) {
        for (place, slot) in saved {
            match place {
                Place::Reg(reg) => self.asm.store(*reg, SP, *slot),
                Place::Float(float) => self.asm.store_float(*float, SP, *slot),
                Place::Stack(_) => {}
            }
        }
    }

    fn restore(&mut self, saved: &[(Place, usize)]) {
        for (place, slot) in saved {
            match place {
                Place::Reg(reg) => self.asm.load(*reg, SP, *slot),
                Place::Float(float) => self.asm.load_float(*float, SP, *slot),
                Place::Stack(_) => {}
            }
        }
    }

    /// Calls a helper with values, and then numbers, in the registers from `first` on. With
    /// `first` as 1, the VM comes before them. The results are in registers 9 and 10
    /// afterwards, and in float register 0.
    fn call(&mut self, id: Id, function: usize, first: u8, values: &[Id], numbers: &[u64]) {
        let saved = self.saved(id);
        self.save(&saved);
        let mut moves = Vec::new();
        let mut floats = 0;
        let mut at = first;
        for value in values {
            if self.graph.repr(*value) == Repr::Double {
                moves.push((Place::Float(Float(floats)), self.source(*value)));
                floats += 1;
            } else {
                moves.push((Place::Reg(Reg(at)), self.source(*value)));
                at += 1;
            }
        }
        self.move_all(moves);
        for number in numbers {
            self.asm.mov_imm(Reg(at), *number);
            at += 1;
        }
        if first > 0 {
            self.asm.mov(Reg(0), VM);
        }
        self.asm.mov_imm(Reg(16), function as u64);
        self.asm.call(Reg(16));
        self.asm.mov(Reg(9), Reg(0));
        self.asm.mov(Reg(10), Reg(1));
        self.restore(&saved);
    }

    // Exits

    fn exit(&mut self, id: Id) -> Label {
        let exit = self.graph.insts[id.index()].exit;
        self.exit_to(exit.expect("the operation can fail"), false)
    }

    fn exit_to(&mut self, exit: usize, is_exception: bool) -> Label {
        let label = self.asm.label();
        self.exits.push((label, exit, is_exception));
        label
    }

    /// Writes the values to the frame, and returns to the interpreter.
    fn leave(&mut self, exit: usize, is_exception: bool, stack: usize) {
        let exit = self.graph.exits[exit];
        let snapshot = &self.graph.snapshots[exit.snapshot];
        // Virtual objects, by where they come from, with the last change.
        let mut objects: Vec<(Id, Id)> = Vec::new();
        for (register, value) in &snapshot.values {
            if self.graph.is_virtual(*value) {
                let root = self.graph.root(*value);
                match objects.iter_mut().find(|(other, _)| *other == root) {
                    // Operations have the order in which they were created.
                    Some((_, last)) => *last = (*last).max(*value),
                    None => objects.push((root, *value)),
                }
                continue;
            }
            let value = self.boxed(*value, Reg(9));
            self.asm.store(value, FRAME, offset(*register));
        }
        // Calls would overwrite registers, so the properties go to the native stack first.
        let mut slot = 0;
        let mut created = Vec::new();
        for (root, last) in objects {
            let (structure, properties) = self.graph.virtual_object(last);
            created.push((root, structure, slot, properties.len()));
            for property in properties {
                let value = self.boxed(property, Reg(9));
                self.asm.store(value, SP, slot * 8);
                slot += 1;
            }
        }
        // From here on, the GC sees what is in the frames.
        self.create_frames(snapshot.function);
        for (root, structure, slot, count) in created {
            self.asm.mov(Reg(0), VM);
            self.asm.mov_imm(Reg(1), structure);
            self.asm.add_imm(Reg(2), SP, slot as u32 * 8);
            self.asm.mov_imm(Reg(3), count as u64);
            self.asm
                .mov_imm(Reg(16), self.helpers.new_object_from as usize as u64);
            self.asm.call(Reg(16));
            for (register, value) in &snapshot.values {
                if self.graph.is_virtual(*value) && self.graph.root(*value) == root {
                    self.asm.store(Reg(0), FRAME, offset(*register));
                }
            }
        }
        if is_exception {
            self.asm.mov_imm(Reg(9), snapshot.position.into());
            self.store_header(snapshot.function, SAVED_PC, Reg(9));
        }
        if let Some(unit) = self.program.request.unit {
            let mut result = u64::from(if is_exception {
                THROWN
            } else {
                snapshot.position
            });
            if let Some(failure) = exit.failure.filter(|_| !is_exception) {
                self.failures.push(failure);
                result |= (self.failures.len() as u64) << 32;
                self.asm.mov_imm(Reg(9), unit.number);
                self.asm.store(Reg(9), VM, self.helpers.vm_failed_unit);
            }
            self.asm.mov_imm(Reg(10), result);
            leave_with_position(&mut self.asm);
            return;
        }
        self.table.push(LoopExit {
            position: if is_exception {
                THROWN
            } else {
                snapshot.position
            },
            failure: exit.failure.filter(|_| !is_exception),
        });
        self.asm.mov_imm(Reg(0), self.table.len() as u64 - 1);
        self.asm.add_imm(SP, SP, stack as u32);
        self.asm.restore_all_registers();
        self.asm.ret();
    }

    /// Calculates the address of a register of the first frame.
    fn address(&mut self, dst: Reg, register: u16) {
        self.asm.mov_imm(dst, offset(register) as u64);
        self.asm.add(dst, FRAME, dst);
    }

    /// Completes the frames of a function and its callers up to the first one, apart from
    /// what snapshots have: `this`, `new.target` and the callee. Uses register 9.
    fn create_frames(&mut self, function: usize) {
        if self.program.sites[function].call.is_some() {
            self.fill_headers(function);
            self.set_top(function);
        }
    }

    fn fill_headers(&mut self, function: usize) {
        let Some((caller, call)) = self.program.sites[function].call else {
            return;
        };
        self.fill_headers(caller);
        self.asm.mov_imm(Reg(9), call.offset.into());
        self.store_header(caller, SAVED_PC, Reg(9));
        self.address(Reg(9), self.program.sites[caller].base);
        self.store_header(function, CALLER, Reg(9));
        let return_to = u64::from(call.end) | u64::from(call.narrow[0]) << 32;
        for (word, value) in [
            (ARGUMENT_COUNT, call.words[0].into()),
            (CODE, self.program.part(function).code),
            (RETURN, return_to),
            (SAVED_PC, 0),
        ] {
            self.asm.mov_imm(Reg(9), value);
            self.store_header(function, word, Reg(9));
        }
    }

    /// Makes the frame of a function the current one.
    fn set_top(&mut self, function: usize) {
        let registers = self.program.registers(function);
        self.address(Reg(9), registers.end);
        self.asm.store(Reg(9), VM, self.helpers.vm_stack_top);
        self.address(Reg(9), registers.start);
        self.asm.store(Reg(9), VM, self.helpers.vm_top_frame);
    }

    /// Stores a word of the header of a function's frame.
    fn store_header(&mut self, function: usize, word: usize, src: Reg) {
        match usize::from(self.program.sites[function].base) {
            0 => self.asm.store_below(src, FRAME, word),
            base => self.asm.store(src, FRAME, (base - word) * 8),
        }
    }

    // Blocks

    fn end(&mut self, block: BlockId, next: Option<BlockId>) {
        match self.graph.blocks[block].end {
            End::Leave(exit) => {
                let label = self.exit_to(exit, false);
                self.asm.jump(label);
            }
            End::Resumable { next: to, .. } => {
                if next != Some(to) {
                    let label = self.blocks[to];
                    self.asm.jump(label);
                }
            }
            End::Return { value, exit } => {
                let result = self.boxed(value, Reg(0));
                self.asm.mov(Reg(0), result);
                let to_native = self.exit_to(exit, false);
                let leave = self.asm.label();
                return_to_caller(&mut self.asm, self.helpers, leave, to_native);
                self.asm.bind(leave);
                leave_with_position(&mut self.asm);
            }
            End::Jump(to) => {
                let moves = moves(self.graph, block, to).into_iter();
                let moves = moves.filter_map(|(phi, value)| {
                    // Nothing uses a phi without a place.
                    Some((self.place(phi)?, self.source(value)))
                });
                let moves = moves.collect();
                self.move_all(moves);
                if next != Some(to) {
                    let label = self.blocks[to];
                    self.asm.jump(label);
                }
            }
            End::Branch { condition, yes, no } => {
                let cond = if self.fused[condition.index()] {
                    self.compare(condition)
                } else {
                    let value = self.reg(condition, Reg(9));
                    self.asm.cmp(value, ZERO);
                    Cond::Ne
                };
                let (yes_label, no_label) = (self.blocks[yes], self.blocks[no]);
                if next == Some(yes) {
                    self.asm.jump_unless(cond, no_label);
                } else {
                    self.asm.jump_if(cond, yes_label);
                    if next != Some(no) {
                        self.asm.jump(no_label);
                    }
                }
            }
        }
    }

    /// Compares, and returns the condition for the result being true.
    fn compare(&mut self, id: Id) -> Cond {
        let args = self.args(id);
        match self.graph.op(id) {
            Op::CompareInt(cond) => {
                let (x, y) = (self.reg(args[0], Reg(9)), self.reg(args[1], Reg(10)));
                self.asm.cmp32(x, y);
                cond
            }
            Op::CompareDouble(cond) => {
                let (x, y) = (self.float(args[0], Float(0)), self.float(args[1], Float(1)));
                self.asm.fcmp(x, y);
                cond
            }
            Op::Is(bits) => {
                let value = self.boxed(args[0], Reg(9));
                self.asm.mov_imm(Reg(10), bits);
                self.asm.cmp(value, Reg(10));
                Cond::Eq
            }
            other => unreachable!("{other:?} is not a comparison"),
        }
    }

    // Operations

    /// Whether a value went through a check for being an object.
    fn is_object(&self, id: Id) -> bool {
        let mut id = id;
        loop {
            let op = self.graph.op(id);
            if op.gives_object() {
                return true;
            }
            if !op.returns_argument() {
                return false;
            }
            id = self.graph.insts[id.index()].args[0];
        }
    }

    fn unless_object(&mut self, value: Reg, otherwise: Label) {
        objects::unless_object(&mut self.asm, self.helpers, value, otherwise);
    }

    fn check_equal(&mut self, value: Reg, wanted: u64, exit: Label) {
        self.asm.mov_imm(Reg(12), wanted);
        self.asm.cmp(value, Reg(12));
        self.asm.jump_if(Cond::Ne, exit);
    }

    fn inst(&mut self, id: Id) {
        if self.fused[id.index()] {
            return;
        }
        let helpers = self.helpers;
        let args = self.args(id);
        let op = self.graph.op(id);
        match op {
            Op::Phi | Op::Constant(_) | Op::Int(_) => {}
            Op::Register(register) => {
                let dst = self.target(id, Reg(9));
                self.asm.load(dst, FRAME, offset(register));
                self.set(id, dst);
            }
            Op::Header(word) => {
                let dst = self.target(id, Reg(9));
                self.asm.load_below(dst, FRAME, word.into());
                self.set(id, dst);
            }
            Op::Double(bits) => {
                let dst = self.float_target(id, Float(0));
                self.asm.mov_imm(Reg(9), bits);
                self.asm.to_float_bits(dst, Reg(9));
                self.set_float(id, dst);
            }
            Op::IntOf | Op::CheckInt => {
                let value = self.reg(args[0], Reg(9));
                if op == Op::CheckInt {
                    let exit = self.exit(id);
                    self.asm.cmp(value, INT32);
                    self.asm.jump_if(Cond::Lo, exit);
                }
                let dst = self.target(id, Reg(9));
                self.asm.zero_extend32(dst, value);
                self.set(id, dst);
            }
            Op::DoubleOf | Op::CheckNumber => {
                let value = self.reg(args[0], Reg(9));
                let otherwise = if op == Op::CheckNumber {
                    self.exit(id)
                } else {
                    self.asm.label()
                };
                self.unbox_float(Float(0), value, otherwise);
                if op == Op::DoubleOf {
                    self.asm.bind(otherwise);
                }
                self.set_float(id, Float(0));
            }
            Op::IntToDouble => {
                let value = self.reg(args[0], Reg(9));
                let dst = self.float_target(id, Float(0));
                self.asm.int32_to_float(dst, value);
                self.set_float(id, dst);
            }
            Op::Truncate => {
                let value = self.float(args[0], Float(0));
                let dst = self.target(id, Reg(9));
                self.asm.float_to_int32_modulo(dst, value);
                self.set(id, dst);
            }
            Op::ToAny => {
                let value = self.boxed(args[0], Reg(9));
                self.set(id, value);
            }
            Op::AddInt | Op::SubInt | Op::MulInt | Op::RemInt | Op::NegateInt => {
                self.checked_int(id, op, &args);
            }
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shl | Op::Shr | Op::UShr => {
                let (x, y) = (self.reg(args[0], Reg(9)), self.reg(args[1], Reg(10)));
                if op == Op::UShr {
                    let exit = self.exit(id);
                    self.asm.shr_unsigned32(Reg(13), x, y);
                    self.asm.cmp32(Reg(13), ZERO);
                    self.asm.jump_if(Cond::Lt, exit);
                    self.set(id, Reg(13));
                    return;
                }
                let dst = self.target(id, Reg(9));
                match op {
                    Op::BitAnd => self.asm.and32(dst, x, y),
                    Op::BitOr => self.asm.or32(dst, x, y),
                    Op::BitXor => self.asm.xor32(dst, x, y),
                    Op::Shl => self.asm.shl32(dst, x, y),
                    _ => self.asm.shr32(dst, x, y),
                }
                self.set(id, dst);
            }
            Op::UShrDouble => {
                let (x, y) = (self.reg(args[0], Reg(9)), self.reg(args[1], Reg(10)));
                self.asm.shr_unsigned32(Reg(9), x, y);
                self.asm.unsigned32_to_float(Float(0), Reg(9));
                self.set_float(id, Float(0));
            }
            Op::AddDouble | Op::SubDouble | Op::MulDouble | Op::DivDouble => {
                let (x, y) = (self.float(args[0], Float(0)), self.float(args[1], Float(1)));
                let dst = self.float_target(id, Float(0));
                match op {
                    Op::AddDouble => self.asm.fadd(dst, x, y),
                    Op::SubDouble => self.asm.fsub(dst, x, y),
                    Op::MulDouble => self.asm.fmul(dst, x, y),
                    _ => self.asm.fdiv(dst, x, y),
                }
                self.set_float(id, dst);
            }
            Op::RemDouble => {
                self.call(id, helpers.remainder as usize, 0, &args, &[]);
                self.set_float(id, Float(0));
            }
            Op::NegateDouble => {
                // This keeps the usual NaN, unlike the instruction that changes the sign.
                let value = self.float(args[0], Float(0));
                self.asm.mov_imm(Reg(9), (-1.0_f64).to_bits());
                self.asm.to_float_bits(Float(1), Reg(9));
                self.asm.fmul(Float(0), value, Float(1));
                self.set_float(id, Float(0));
            }
            Op::Math(intrinsic) => {
                let x = self.float(args[0], Float(0));
                let dst = self.float_target(id, Float(0));
                match intrinsic {
                    Intrinsic::Abs => self.asm.fabs(dst, x),
                    Intrinsic::Ceil => self.asm.round_up(dst, x),
                    Intrinsic::Floor => self.asm.round_down(dst, x),
                    Intrinsic::Sqrt => self.asm.fsqrt(dst, x),
                    Intrinsic::Trunc => self.asm.round_to_zero(dst, x),
                    Intrinsic::ArrayPush | Intrinsic::CharCodeAt | Intrinsic::HtmlDda => {
                        unreachable!("these are operations of their own")
                    }
                    Intrinsic::Max | Intrinsic::Min => {
                        let y = self.float(args[1], Float(1));
                        if intrinsic == Intrinsic::Max {
                            self.asm.fmax(dst, x, y);
                        } else {
                            self.asm.fmin(dst, x, y);
                        }
                    }
                }
                self.set_float(id, dst);
            }
            Op::CompareInt(_) | Op::CompareDouble(_) | Op::Is(_) => {
                let cond = self.compare(id);
                let dst = self.target(id, Reg(9));
                self.asm.set_if(dst, cond);
                self.set(id, dst);
            }
            Op::StrictEquals => {
                self.call(id, helpers.strict_equals as usize, 0, &args, &[]);
                self.set(id, Reg(9));
            }
            Op::LooselyEquals => {
                self.call(id, helpers.loosely_equals as usize, 1, &args, &[]);
                self.set_unless_empty(id);
            }
            Op::IsTrue => self.is_true(id, args[0]),
            Op::Not => {
                let value = self.reg(args[0], Reg(9));
                self.asm.cmp(value, ZERO);
                let dst = self.target(id, Reg(9));
                self.asm.set_if(dst, Cond::Eq);
                self.set(id, dst);
            }
            Op::CheckObject => {
                let exit = self.exit(id);
                let value = self.reg(args[0], Reg(10));
                self.unless_object(value, exit);
            }
            Op::CheckStructure(structure) => {
                let exit = self.exit(id);
                let value = self.reg(args[0], Reg(10));
                if !self.is_object(args[0]) {
                    self.unless_object(value, exit);
                }
                self.asm.load(Reg(9), value, helpers.object_structure);
                self.check_equal(Reg(9), structure, exit);
            }
            Op::CheckEpoch(epoch) => {
                let exit = self.exit(id);
                self.asm.load32(Reg(9), VM, helpers.vm_prototype_epoch);
                self.check_equal(Reg(9), epoch.into(), exit);
            }
            Op::CheckCode(code) => {
                let exit = self.exit(id);
                let value = self.reg(args[0], Reg(10));
                if !self.is_object(args[0]) {
                    self.unless_object(value, exit);
                }
                self.asm.load8(Reg(9), value, helpers.object_tag);
                self.check_equal(Reg(9), helpers.function_tag.into(), exit);
                self.asm.load(Reg(9), value, helpers.function_code);
                self.check_equal(Reg(9), code, exit);
            }
            Op::HasCode(code) => {
                let (no, done) = (self.asm.label(), self.asm.label());
                let value = self.reg(args[0], Reg(10));
                if !self.is_object(args[0]) {
                    self.unless_object(value, no);
                }
                self.asm.load8(Reg(9), value, helpers.object_tag);
                self.check_equal(Reg(9), helpers.function_tag.into(), no);
                self.asm.load(Reg(9), value, helpers.function_code);
                self.check_equal(Reg(9), code, no);
                self.asm.mov_imm(Reg(9), 1);
                self.asm.jump(done);
                self.asm.bind(no);
                self.asm.mov_imm(Reg(9), 0);
                self.asm.bind(done);
                self.set(id, Reg(9));
            }
            Op::PrototypeOf => {
                self.call(id, helpers.prototype_of as usize, 0, &args, &[]);
                self.set(id, Reg(9));
            }
            Op::HomeObject => {
                self.call(id, helpers.home_object as usize, 0, &args, &[]);
                self.set(id, Reg(9));
            }
            Op::CheckPlainClass => {
                self.call(id, helpers.is_plain_class as usize, 0, &args, &[]);
                self.exit_if_empty(id);
            }
            Op::GetSuper => {
                self.call(id, helpers.get_super as usize, 1, &args, &[]);
                self.set_unless_empty(id);
            }
            Op::GetPrivate => {
                self.call(id, helpers.get_private as usize, 1, &args, &[]);
                self.set_unless_empty(id);
            }
            Op::SetPrivate => {
                self.call(id, helpers.set_private as usize, 1, &args, &[]);
                self.exit_if_empty(id);
            }
            Op::CheckIs(bits) => {
                let exit = self.exit(id);
                let value = self.reg(args[0], Reg(10));
                self.check_equal(value, bits, exit);
            }
            Op::CheckNotEmpty => {
                let exit = self.exit(id);
                let value = self.reg(args[0], Reg(10));
                self.asm.cmp(value, ZERO);
                self.asm.jump_if(Cond::Eq, exit);
            }
            Op::CheckGrows => {
                let exit = self.exit(id);
                let value = self.reg(args[0], Reg(10));
                objects::check_grows(&mut self.asm, helpers, value, exit);
            }
            Op::ObjectOr => {
                let (this, done) = (self.asm.label(), self.asm.label());
                let value = self.reg(args[0], Reg(0));
                self.unless_object(value, this);
                self.asm.mov(Reg(0), value);
                self.asm.jump(done);
                self.asm.bind(this);
                let value = self.reg(args[1], Reg(0));
                self.asm.mov(Reg(0), value);
                self.asm.bind(done);
                self.set(id, Reg(0));
            }
            Op::NewObject(structure) => {
                let (slow, done) = self.rare(id);
                self.asm.mov_imm(Reg(14), structure);
                objects::allocate_with(&mut self.asm, helpers, slow);
                self.set(id, Reg(0));
                self.asm.bind(done);
            }
            Op::AddProperty { after, slot, .. } => {
                let object = self.reg(args[0], Reg(10));
                let value = self.reg(args[1], Reg(11));
                let slot = slot as usize;
                self.asm
                    .store(value, object, helpers.object_inline_slots + slot * 8);
                self.asm.mov_imm(Reg(9), slot as u64 + 1);
                self.asm.store32(Reg(9), object, helpers.object_slot_count);
                self.asm.mov_imm(Reg(9), after);
                self.asm.store(Reg(9), object, helpers.object_structure);
            }
            Op::MarkDirty => {
                let (slow, done) = self.rare(id);
                let cell = self.reg(args[0], Reg(10));
                let offset = self.dirty_offset(args[0]);
                self.asm.load8(Reg(9), cell, offset);
                self.asm.cmp(Reg(9), ZERO);
                self.asm.jump_if(Cond::Eq, slow);
                self.asm.bind(done);
            }
            Op::Slots => {
                let object = self.reg(args[0], Reg(10));
                let dst = self.target(id, Reg(9));
                self.asm.load(dst, object, helpers.object_slots);
                self.set(id, dst);
            }
            Op::LoadSlot { slot, .. } => {
                let slots = self.reg(args[0], Reg(10));
                let dst = self.target(id, Reg(9));
                self.asm.load(dst, slots, slot as usize * 8);
                self.set(id, dst);
            }
            Op::StoreSlot { slot, .. } => {
                let slots = self.reg(args[0], Reg(10));
                let value = self.reg(args[2], Reg(9));
                self.asm.store(value, slots, slot as usize * 8);
            }
            Op::LoadEnv(slot) => {
                let env = self.reg(args[0], Reg(10));
                let dst = self.target(id, Reg(9));
                self.asm.load(Reg(9), env, helpers.environment_slots);
                self.asm.load(dst, Reg(9), offset(slot));
                self.set(id, dst);
            }
            Op::StoreEnv(slot) => {
                let env = self.reg(args[0], Reg(10));
                let value = self.reg(args[1], Reg(11));
                self.asm.load(Reg(9), env, helpers.environment_slots);
                self.asm.store(value, Reg(9), offset(slot));
            }
            Op::OuterEnv(hops) => {
                let helper = helpers.outer_environment as usize;
                self.call(id, helper, 0, &args, &[hops.into()]);
                self.set(id, Reg(9));
            }
            Op::LoadGlobal(index) => {
                self.call(id, helpers.get_global as usize, 1, &[], &[index.into()]);
                self.set_unless_empty(id);
            }
            Op::StoreGlobal(index) => {
                // The index comes first.
                self.call_store_global(id, args[0], index);
                self.exit_if_empty(id);
            }
            Op::GetElement => {
                self.call(id, helpers.get_element as usize, 0, &args, &[]);
                self.set_unless_empty(id);
            }
            Op::SetElement => {
                self.call(id, helpers.set_element as usize, 1, &args, &[]);
                self.exit_if_empty(id);
            }
            Op::CheckDense => {
                let exit = self.exit(id);
                let value = self.reg(args[0], Reg(10));
                if !self.is_object(args[0]) {
                    self.unless_object(value, exit);
                }
                self.asm.load8(Reg(9), value, helpers.elements_tag);
                self.asm.cmp(Reg(9), ZERO);
                self.asm.jump_if(Cond::Ne, exit);
                // Lengths are ints from here on.
                self.asm.load(Reg(9), value, helpers.elements_length);
                self.asm.shr_imm(Reg(9), Reg(9), 31);
                self.asm.cmp(Reg(9), ZERO);
                self.asm.jump_if(Cond::Ne, exit);
            }
            Op::CheckArray => {
                let exit = self.exit(id);
                let value = self.reg(args[0], Reg(10));
                if !self.is_object(args[0]) {
                    self.unless_object(value, exit);
                }
                self.asm.load8(Reg(9), value, helpers.object_tag);
                self.check_equal(Reg(9), helpers.array_tag.into(), exit);
            }
            Op::ElementsStart | Op::ElementsLength => {
                let offset = if op == Op::ElementsStart {
                    helpers.elements_start
                } else {
                    helpers.elements_length
                };
                let object = self.reg(args[0], Reg(10));
                let dst = self.target(id, Reg(9));
                self.asm.load(dst, object, offset);
                self.set(id, dst);
            }
            Op::CheckIndex => {
                let exit = self.exit(id);
                let (index, length) = (self.reg(args[0], Reg(9)), self.reg(args[1], Reg(10)));
                self.asm.cmp32(index, length);
                self.asm.jump_if(Cond::Hs, exit);
            }
            Op::LoadElement => {
                let (start, index) = (self.reg(args[0], Reg(9)), self.reg(args[1], Reg(10)));
                let dst = self.target(id, Reg(9));
                self.asm.load_indexed(dst, start, index);
                self.set(id, dst);
            }
            Op::StoreElement => {
                let (start, index) = (self.reg(args[0], Reg(9)), self.reg(args[1], Reg(10)));
                let value = self.reg(args[3], Reg(11));
                self.asm.store_indexed(value, start, index);
            }
            Op::ArrayLength => {
                let exit = self.exit(id);
                let array = self.reg(args[0], Reg(10));
                self.asm.load32(Reg(9), array, helpers.array_length);
                self.asm.cmp32(Reg(9), ZERO);
                self.asm.jump_if(Cond::Lt, exit);
                self.set(id, Reg(9));
            }
            Op::PushElement => {
                self.call(id, helpers.push_element as usize, 1, &args, &[]);
                self.set_unless_empty(id);
            }
            Op::CharCodeAt => {
                self.call(id, helpers.char_code_at as usize, 0, &args, &[]);
                self.set_unless_empty(id);
            }
            Op::NewArray(length) => {
                self.call(id, helpers.new_array as usize, 1, &[], &[length.into()]);
                self.set(id, Reg(9));
            }
            Op::DefineElement(index) => {
                let helper = helpers.define_element as usize;
                self.call(id, helper, 1, &args, &[index.into()]);
            }
            Op::AppendElement => {
                self.call(id, helpers.append_element as usize, 1, &args, &[]);
                self.exit_if_empty(id);
            }
            Op::GetArrayIterator => {
                self.call(id, helpers.get_array_iterator as usize, 1, &args, &[]);
                self.set_unless_empty(id);
            }
            Op::StepArray => {
                self.call(id, helpers.step_array as usize, 1, &args, &[]);
                self.exit_if_empty(id);
                self.set(id, Reg(10));
            }
            Op::CloseArrayIterator => {
                self.call(id, helpers.close_array_iterator as usize, 1, &args, &[]);
                self.exit_if_empty(id);
            }
            Op::NewClosure(code) => {
                let helper = helpers.new_closure as usize;
                self.call(id, helper, 1, &args, &[code as u64]);
                self.set(id, Reg(9));
            }
            Op::NewEnv(count) => {
                let helper = helpers.new_environment as usize;
                self.call(id, helper, 1, &args, &[count.into()]);
                self.set(id, Reg(9));
            }
            Op::CopyEnv => {
                self.call(id, helpers.copy_environment as usize, 1, &args, &[]);
                self.set(id, Reg(9));
            }
            Op::CheckExact => {
                let exit = self.exit(id);
                let value = self.float(args[0], Float(0));
                self.asm.float_to_int32(Reg(13), value);
                self.asm.int32_to_float(Float(2), Reg(13));
                self.asm.from_float_bits(Reg(9), value);
                self.asm.from_float_bits(Reg(10), Float(2));
                self.asm.cmp(Reg(9), Reg(10));
                self.asm.jump_if(Cond::Ne, exit);
                self.set(id, Reg(13));
            }
            Op::GetNamed(ic) => self.get_named(id, args[0], ic),
            Op::SetNamed(ic) => self.set_named(id, &args, ic),
            Op::DefineNamed { ic, key } => {
                let helper = helpers.define_named as usize;
                self.call(id, helper, 1, &args, &[ic as u64, key as u64]);
            }
            Op::AddStrings => self.add_strings(id, &args),
            Op::CallNative(node) => self.call_native(id, &args, node),
            Op::Call(_) => self.call_other(id),
            Op::Interpret => {
                let exit = self.exit(id);
                self.asm.jump(exit);
            }
            Op::Resume(position) => self.entries.push((position, self.asm.position())),
            Op::CheckDefined => {
                let exit = self.exit(id);
                let value = self.reg(args[0], Reg(10));
                self.asm.mov_imm(Reg(9), Value::UNDEFINED.to_bits());
                self.asm.cmp(value, Reg(9));
                self.asm.jump_if(Cond::Eq, exit);
            }
            Op::CheckStack => {
                let exit = self.exit(id);
                self.asm.mov_imm(Reg(9), self.program.count as u64);
                self.asm.add_scaled(Reg(9), FRAME, Reg(9));
                self.asm.load(Reg(10), VM, helpers.vm_stack_end);
                self.asm.cmp(Reg(10), Reg(9));
                self.asm.jump_if(Cond::Lo, exit);
            }
            Op::CheckInterrupt => {
                let exit = self.exit(id);
                objects::check_interrupt(&mut self.asm, helpers, exit);
            }
            Op::CountDown => {
                let exit = self.exit(id);
                self.asm.mov_imm(Reg(10), self.counter as u64);
                self.asm.load(Reg(9), Reg(10), 0);
                self.asm.cmp(Reg(9), ZERO);
                self.asm.jump_if(Cond::Eq, exit);
                self.asm.sub_imm(Reg(9), Reg(9), 1);
                self.asm.store(Reg(9), Reg(10), 0);
            }
        }
        debug_assert!(
            self.rare
                .iter()
                .all(|(id, ..)| calls(self.graph.op(*id)) != Calls::Never)
        );
    }

    /// Returns labels for a rare case at the end of the code, and for going on after it.
    fn rare(&mut self, id: Id) -> (Label, Label) {
        let labels = (self.asm.label(), self.asm.label());
        self.rare.push((id, labels.0, labels.1));
        labels
    }

    fn rare_case(&mut self, id: Id) {
        let helpers = self.helpers;
        let args = self.args(id);
        match self.graph.op(id) {
            Op::NewObject(structure) => {
                let helper = helpers.new_object_with as usize;
                self.call(id, helper, 1, &[], &[structure]);
                self.set(id, Reg(9));
            }
            Op::MarkDirty => self.call(id, helpers.mark_dirty as usize, 0, &args, &[]),
            other => unreachable!("{other:?} has no rare case"),
        }
    }

    /// Returns where the flag for the write barrier is.
    fn dirty_offset(&self, cell: Id) -> usize {
        if self.is_object(cell) {
            self.helpers.object_dirty
        } else {
            self.helpers.environment_dirty
        }
    }

    fn exit_if_empty(&mut self, id: Id) {
        let exit = self.exit(id);
        self.asm.cmp(Reg(9), ZERO);
        self.asm.jump_if(Cond::Eq, exit);
    }

    fn set_unless_empty(&mut self, id: Id) {
        self.exit_if_empty(id);
        self.set(id, Reg(9));
    }

    fn checked_int(&mut self, id: Id, op: Op, args: &[Id]) {
        let exit = self.exit(id);
        let result = Reg(13);
        let x = self.reg(args[0], Reg(9));
        if op == Op::NegateInt {
            // 0 gives -0.
            self.asm.subs32(result, ZERO, x);
            self.asm.jump_if(Cond::Vs, exit);
            self.asm.cmp32(result, ZERO);
            self.asm.jump_if(Cond::Eq, exit);
            self.set(id, result);
            return;
        }
        let y = self.reg(args[1], Reg(10));
        match op {
            Op::AddInt => self.asm.adds32(result, x, y),
            Op::SubInt => self.asm.subs32(result, x, y),
            Op::RemInt => {
                // The result has the sign of the first number, even if it is 0.
                self.asm.cmp32(x, ZERO);
                self.asm.jump_if(Cond::Lt, exit);
                self.asm.cmp32(y, ZERO);
                self.asm.jump_if(Cond::Eq, exit);
                self.asm.div32(Reg(14), x, y);
                self.asm.multiply_subtract32(result, Reg(14), y, x);
            }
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
                self.asm.zero_extend32(result, result);
            }
        }
        if matches!(op, Op::AddInt | Op::SubInt) {
            self.asm.jump_if(Cond::Vs, exit);
        }
        self.set(id, result);
    }

    fn is_true(&mut self, id: Id, arg: Id) {
        let (known, done) = (self.asm.label(), self.asm.label());
        let value = self.reg(arg, Reg(9));
        // Booleans are the most common ones.
        self.asm.mov_imm(Reg(10), Value::FALSE.to_bits());
        self.asm.sub(Reg(11), value, Reg(10));
        self.asm.mov_imm(Reg(10), 1);
        self.asm.cmp(Reg(11), Reg(10));
        self.asm.jump_if(Cond::Ls, known);
        self.call(id, self.helpers.is_true as usize, 0, &[arg], &[]);
        self.asm.jump(done);
        self.asm.bind(known);
        self.asm.mov(Reg(9), Reg(11));
        self.asm.bind(done);
        self.set(id, Reg(9));
    }

    fn call_store_global(&mut self, id: Id, value: Id, index: u32) {
        let saved = self.saved(id);
        self.save(&saved);
        let source = self.source(value);
        self.move_one(Place::Reg(Reg(2)), source);
        self.asm.mov_imm(Reg(1), index.into());
        self.asm.mov(Reg(0), VM);
        self.asm
            .mov_imm(Reg(16), self.helpers.set_global as usize as u64);
        self.asm.call(Reg(16));
        self.asm.mov(Reg(9), Reg(0));
        self.restore(&saved);
    }

    /// Jumps to `other` unless the object has the structure of the first entry of the cache.
    /// Leaves the slot in register 11 and the slots in register 14.
    fn look_into_cache(&mut self, object: Reg, ic: usize, other: Label) {
        let helpers = self.helpers;
        self.unless_object(object, other);
        self.asm.mov_imm(Reg(13), ic as u64);
        self.asm.load(Reg(9), Reg(13), helpers.ic_fast_structure);
        self.asm.load(Reg(12), object, helpers.object_structure);
        self.asm.cmp(Reg(9), Reg(12));
        self.asm.jump_if(Cond::Ne, other);
        self.asm.load(Reg(11), Reg(13), helpers.ic_fast_slot);
        self.asm.load(Reg(14), object, helpers.object_slots);
    }

    fn get_named(&mut self, id: Id, object: Id, ic: usize) {
        let (other, done) = (self.asm.label(), self.asm.label());
        let value = self.reg(object, Reg(10));
        self.look_into_cache(value, ic, other);
        self.asm.load_indexed(Reg(9), Reg(14), Reg(11));
        self.asm.jump(done);
        self.asm.bind(other);
        // The VM comes last.
        let saved = self.saved(id);
        self.save(&saved);
        let source = self.source(object);
        self.move_one(Place::Reg(Reg(0)), source);
        self.asm.mov_imm(Reg(1), ic as u64);
        self.asm.mov(Reg(2), VM);
        self.asm
            .mov_imm(Reg(16), self.helpers.get_named as usize as u64);
        self.asm.call(Reg(16));
        self.asm.mov(Reg(9), Reg(0));
        self.restore(&saved);
        self.exit_if_empty(id);
        self.asm.bind(done);
        self.set(id, Reg(9));
    }

    fn set_named(&mut self, id: Id, args: &[Id], ic: usize) {
        let saved = self.saved(id);
        self.save(&saved);
        self.move_all(vec![
            (Place::Reg(Reg(0)), self.source(args[0])),
            (Place::Reg(Reg(2)), self.source(args[1])),
        ]);
        self.asm.mov_imm(Reg(1), ic as u64);
        self.asm.mov(Reg(3), VM);
        self.asm
            .mov_imm(Reg(16), self.helpers.set_named as usize as u64);
        self.asm.call(Reg(16));
        self.asm.mov(Reg(9), Reg(0));
        self.restore(&saved);
        self.exit_if_empty(id);
    }

    fn add_strings(&mut self, id: Id, args: &[Id]) {
        let (slow, done) = (self.asm.label(), self.asm.label());
        let x = self.reg(args[0], Reg(9));
        self.unbox_float(Float(0), x, slow);
        let y = self.reg(args[1], Reg(9));
        self.unbox_float(Float(1), y, slow);
        self.asm.fadd(Float(0), Float(0), Float(1));
        self.box_float(Reg(9), Float(0));
        self.asm.jump(done);
        self.asm.bind(slow);
        self.call(id, self.helpers.add_strings as usize, 1, args, &[]);
        self.exit_if_empty(id);
        self.asm.bind(done);
        self.set(id, Reg(9));
    }

    /// Calls a function of the engine. It can run JS, collect garbage and throw.
    fn call_native(&mut self, id: Id, args: &[Id], node: usize) {
        let node = &self.program.nodes[node];
        let i = &node.i;
        let request = &self.program.part(node.function).request;
        let base = self.program.sites[node.function].base;
        let exit = self.graph.insts[id.index()].exit.expect("it can fail");
        for (register, value) in arguments(i).zip(&args[1..]) {
            let value = self.reg(*value, Reg(9));
            self.asm.store(value, FRAME, offset(register));
        }
        if node.function != 0 {
            // The frames also need `this` and the callee.
            let snapshot = &self.graph.snapshots[self.graph.exits[exit].snapshot];
            for (register, value) in &snapshot.values {
                if self.program.is_header(*register) {
                    let value = self.boxed(*value, Reg(9));
                    self.asm.store(value, FRAME, offset(*register));
                }
            }
            self.create_frames(node.function);
        }
        let saved = self.saved(id);
        self.save(&saved);
        let callee = self.source(args[0]);
        self.move_one(Place::Reg(Reg(2)), callee);
        self.asm.mov(Reg(0), VM);
        self.address(Reg(1), base);
        let kind = if i.op == Code::CallMethod {
            CallKind::Method
        } else {
            CallKind::Function
        };
        let ic = request.call_ics + i.words[1] as usize * self.helpers.call_ic_size;
        for (register, value) in [
            (3, u64::from(i.narrow[2] - base)),
            (4, u64::from(i.words[0]) | (kind as u64) << 32),
            (5, u64::from(i.offset) | u64::from(i.end) << 32),
            (6, u64::from(i.narrow[0] - base)),
            (7, ic as u64),
        ] {
            self.asm.mov_imm(Reg(register), value);
        }
        self.asm
            .mov_imm(Reg(16), self.helpers.call_native as usize as u64);
        self.asm.call(Reg(16));
        self.asm.mov(Reg(10), Reg(0));
        self.asm.mov(Reg(11), Reg(1));
        self.restore(&saved);
        let thrown = self.exit_to(exit, true);
        self.asm.mov_imm(Reg(9), CallResult::THROWN as u64);
        self.asm.cmp(Reg(10), Reg(9));
        self.asm.jump_if(Cond::Eq, thrown);
        if node.function != 0 {
            self.set_top(0);
        }
        let exit = self.exit(id);
        self.asm.mov_imm(Reg(9), CallResult::EXIT as u64);
        self.asm.cmp(Reg(10), Reg(9));
        self.asm.jump_if(Cond::Eq, exit);
        self.set(id, Reg(11));
    }

    // Calls of functions that are not a part of the unit

    /// The function returns to the entry in the next block, like in tier 2.
    fn call_other(&mut self, id: Id) {
        let Op::Call(call) = self.graph.op(id) else {
            unreachable!("only for calls");
        };
        let node = &self.program.nodes[self.graph.calls[call].node];
        let returned = self.asm.label();
        let function = self.program.other_function(node);
        if let Some(function) = function.filter(|_| node.i.op != Code::New) {
            let slow = self.asm.label();
            self.slow_calls.push((id, slow, returned));
            self.call_directly(id, call, node, function, slow);
        } else {
            self.call_with_helper(id, returned);
        }
        self.asm.bind(returned);
    }

    /// Creates the frame like `Stack::push`.
    fn call_directly(
        &mut self,
        id: Id,
        call: usize,
        node: &Node,
        function: OtherFunction,
        slow: Label,
    ) {
        let (i, helpers) = (&node.i, self.helpers);
        let args = self.args(id);
        // Nothing below uses these for values.
        let (undefined, address, frame) = (Reg(15), Reg(16), Reg(17));
        let callee = self.reg(args[0], Reg(10));
        objects::check_interrupt(&mut self.asm, helpers, slow);
        if !self.is_object(args[0]) {
            self.unless_object(callee, slow);
        }
        self.asm.load8(Reg(9), callee, helpers.object_tag);
        self.check_equal(Reg(9), helpers.function_tag.into(), slow);
        self.asm.load(Reg(11), callee, helpers.function_code);
        self.check_equal(Reg(11), function.code, slow);
        self.asm.load(address, Reg(11), helpers.code_direct);
        self.asm.cmp(address, ZERO);
        self.asm.jump_if(Cond::Eq, slow);
        let own = self.program.part(0).registers as usize;
        let registers = function.registers as usize;
        self.asm
            .mov_imm(Reg(9), (own + HEADER_WORDS + registers) as u64);
        self.asm.add_scaled(Reg(13), FRAME, Reg(9));
        self.asm.load(Reg(9), VM, helpers.vm_stack_end);
        self.asm.cmp(Reg(9), Reg(13));
        self.asm.jump_if(Cond::Lo, slow);

        // From here on, nothing can go wrong.
        self.asm.store(Reg(13), VM, helpers.vm_stack_top);
        self.asm.mov_imm(Reg(9), (own + HEADER_WORDS) as u64);
        self.asm.add_scaled(frame, FRAME, Reg(9));
        self.asm.store(frame, VM, helpers.vm_top_frame);
        self.asm.store_below(callee, frame, CALLEE);
        self.asm.mov_imm(undefined, Value::UNDEFINED.to_bits());
        self.asm.store_below(undefined, frame, NEW_TARGET);
        self.asm.store_below(FRAME, frame, CALLER);
        self.asm.store_below(ZERO, frame, SAVED_PC);
        for (word, value) in [
            (ARGUMENT_COUNT, i.words[0].into()),
            (CODE, function.code),
            (RETURN, u64::from(i.end) | u64::from(i.narrow[0]) << 32),
        ] {
            self.asm.mov_imm(Reg(9), value);
            self.asm.store_below(Reg(9), frame, word);
        }
        self.asm.mov_imm(Reg(9), i.offset.into());
        self.asm.store_below(Reg(9), FRAME, SAVED_PC);
        let saved = &self.graph.calls[call].saved;
        let (passed, values) = args[1..].split_at(args.len() - 1 - saved.len());
        for (register, value) in saved.iter().zip(values) {
            let value = self.boxed(*value, Reg(9));
            self.asm.store(value, FRAME, offset(*register));
        }
        let (this, passed) = if i.op == Code::CallMethod {
            (self.boxed(passed[0], Reg(9)), &passed[1..])
        } else {
            (undefined, passed)
        };
        self.asm.store_below(this, frame, THIS);
        let params = function.params as usize;
        for (at, value) in passed.iter().take(params).enumerate() {
            let value = self.boxed(*value, Reg(9));
            self.asm.store(value, frame, at * 8);
        }
        for at in passed.len().min(params)..registers {
            self.asm.store(undefined, frame, at * 8);
        }
        self.asm.mov(FRAME, frame);
        self.asm.jump_to(address);
    }

    /// Does the same as tier 2, after writing all registers to the frame.
    fn call_with_helper(&mut self, id: Id, returned: Label) {
        let Op::Call(call) = self.graph.op(id) else {
            unreachable!("only for calls");
        };
        let i = self.program.nodes[self.graph.calls[call].node].i;
        let exit = self.graph.insts[id.index()].exit.expect("it can leave");
        let snapshot = &self.graph.snapshots[self.graph.exits[exit].snapshot];
        for (register, value) in &snapshot.values {
            let value = self.boxed(*value, Reg(9));
            self.asm.store(value, FRAME, offset(*register));
        }
        let kind = match i.op {
            Code::CallMethod => CallKind::Method,
            Code::New => CallKind::Construct,
            _ => CallKind::Function,
        };
        let request = &self.program.part(0).request;
        let ic = request.call_ics + i.words[1] as usize * self.helpers.call_ic_size;
        self.asm.mov(Reg(0), VM);
        self.asm.mov(Reg(1), FRAME);
        self.asm.load(Reg(2), FRAME, offset(i.narrow[1]));
        for (register, value) in [
            (3, u64::from(i.narrow[2])),
            (4, u64::from(i.words[0]) | (kind as u64) << 32),
            (5, u64::from(i.offset) | u64::from(i.end) << 32),
            (6, i.narrow[0].into()),
            (7, ic as u64),
        ] {
            self.asm.mov_imm(Reg(register), value);
        }
        self.asm.mov_imm(Reg(16), self.helpers.call as usize as u64);
        self.asm.call(Reg(16));
        let (interpret, thrown, done) = (self.asm.label(), self.asm.label(), self.asm.label());
        for (address, label) in [
            (CallResult::EXIT, interpret),
            (CallResult::DONE, done),
            (CallResult::THROWN, thrown),
        ] {
            self.asm.mov_imm(Reg(9), address as u64);
            self.asm.cmp(Reg(0), Reg(9));
            self.asm.jump_if(Cond::Eq, label);
        }
        self.asm.mov(FRAME, Reg(1));
        self.asm.jump_to(Reg(0));
        self.asm.bind(done);
        self.asm.store(Reg(1), FRAME, offset(i.narrow[0]));
        self.asm.jump(returned);
        // The frame has everything already.
        self.asm.bind(interpret);
        self.asm.mov_imm(Reg(10), i.offset.into());
        let leave = self.asm.label();
        self.asm.jump(leave);
        self.asm.bind(thrown);
        self.asm.mov_imm(Reg(10), THROWN.into());
        self.asm.bind(leave);
        leave_with_position(&mut self.asm);
    }
}
