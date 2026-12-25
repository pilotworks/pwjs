//! Finds out which registers of a function still matter at each instruction. The others do
//! not have to be written back.

use std::collections::HashMap;

use pwjs_bytecode::{Instruction, Op, Operand};
use pwjs_runtime::jit::LoopFunction;

/// A set of small numbers.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Set(Vec<u64>);

impl Set {
    pub fn new(count: usize) -> Self {
        Self(vec![0; count.div_ceil(64)])
    }

    pub fn insert(&mut self, index: usize) {
        self.0[index / 64] |= 1 << (index % 64);
    }

    pub fn remove(&mut self, index: usize) {
        self.0[index / 64] &= !(1 << (index % 64));
    }

    pub fn contains(&self, index: usize) -> bool {
        self.0[index / 64] >> (index % 64) & 1 == 1
    }

    pub fn add_all(&mut self, other: &Self) {
        for (word, more) in self.0.iter_mut().zip(&other.0) {
            *word |= more;
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = usize> {
        let words = self.0.iter().enumerate();
        words.flat_map(|(at, word)| {
            let word = *word;
            (0..64)
                .filter(move |bit| word >> bit & 1 == 1)
                .map(move |bit| at * 64 + bit)
        })
    }
}

/// The registers that something reads before it writes to them, by position.
pub type Live = HashMap<u32, Set>;

/// Returns the register that a known instruction does nothing but write to.
pub fn written(i: &Instruction) -> Option<u16> {
    let is_known = super::nodes::is_supported(i) || super::nodes::is_call(i.op);
    // These write to more registers, or not in every case.
    let is_known = is_known && !matches!(i.op, Op::GetIterator | Op::IteratorNext);
    let has_dst = i.op.narrow_operands().first() == Some(&Operand::Dst);
    (is_known && has_dst).then_some(i.narrow[0])
}

pub fn live_registers(function: &LoopFunction<'_>) -> Live {
    let request = &function.request;
    let decode = |offset| Instruction::decode(request.words, offset);
    let instructions: Vec<_> =
        std::iter::successors(decode(0), |previous| decode(previous.end)).collect();
    let count = function.registers as usize;
    let mut live: Live = instructions
        .iter()
        .map(|i| (i.offset, Set::new(count)))
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for i in instructions.iter().rev() {
            let mut set = Set::new(count);
            let ends = matches!(
                i.op,
                Op::Jump | Op::Loop | Op::Return | Op::ReturnUndefined | Op::Throw
            );
            if let Some(after) = live.get(&i.end).filter(|_| !ends) {
                set.add_all(after);
            }
            for (kind, word) in i.op.word_operands().iter().zip(i.words) {
                if *kind == Operand::Target {
                    set.add_all(&live[&word]);
                }
            }
            let written = written(i);
            if let Some(register) = written {
                set.remove(register.into());
            }
            // An exception can come before the instruction has written its result.
            for handler in request.handlers {
                if (handler.start..handler.end).contains(&i.offset) {
                    let mut target = live[&handler.target].clone();
                    target.remove(handler.register as usize);
                    set.add_all(&target);
                }
            }
            for (kind, register) in i.op.narrow_operands().iter().zip(i.narrow) {
                let is_register = matches!(kind, Operand::Dst | Operand::Src);
                if is_register && (*kind == Operand::Src || written.is_none()) {
                    set.insert(register.into());
                }
            }
            for registers in i.more_registers() {
                registers.for_each(|register| set.insert(register as usize));
            }
            (0..request.used_params as usize).for_each(|register| set.insert(register));
            if live[&i.offset] != set {
                live.insert(i.offset, set);
                changed = true;
            }
        }
    }
    live
}
