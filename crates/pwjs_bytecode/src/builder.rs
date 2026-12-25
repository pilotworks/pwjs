use std::collections::HashMap;

use crate::code::{Constant, Handler};
use crate::op::{Op, Operand};

/// A register index. May exceed what the encoding allows while compiling, see
/// [`Builder::too_large`].
pub type Reg = u32;

/// A jump target that may not have a position yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Label(usize);

/// Collects the instructions of one function.
#[derive(Default)]
pub struct Builder {
    pub code: Vec<u32>,
    pub constants: Vec<Constant>,
    pub positions: Vec<(u32, u32)>,
    pub handlers: Vec<Handler>,
    pub ics: u32,
    /// The highest number of registers in use at once.
    pub registers: u32,
    /// Set if an operand did not fit. The code is unusable then.
    pub too_large: bool,
    next_register: Reg,
    numbers: HashMap<u64, u32>,
    strings: HashMap<Box<[u16]>, u32>,
    labels: Vec<Option<u32>>,
    /// Words to fill in with the position of a label.
    jumps: Vec<(usize, Label)>,
}

impl Builder {
    // Registers

    pub fn alloc(&mut self) -> Reg {
        let reg = self.next_register;
        self.next_register += 1;
        self.registers = self.registers.max(self.next_register);
        reg
    }

    /// Returns a mark to pass to [`Self::release`].
    pub fn mark(&self) -> Reg {
        self.next_register
    }

    /// Frees every register allocated since `mark`.
    pub fn release(&mut self, mark: Reg) {
        debug_assert!(mark <= self.next_register);
        self.next_register = mark;
    }

    // Instructions

    /// Appends an instruction. `operands` are the narrow ones, then the words,
    /// except for an inline cache slot, which this adds itself.
    pub fn emit(&mut self, op: Op, operands: &[u32]) {
        let (narrow, words) = operands.split_at(op.narrow_operands().len());
        self.too_large |= narrow.iter().any(|&operand| operand > u32::from(u16::MAX));

        let at = |i: usize| narrow.get(i).copied().unwrap_or(0);
        if narrow.iter().all(|&operand| operand <= u32::from(u8::MAX)) {
            self.code
                .push(op as u32 | at(0) << 8 | at(1) << 16 | at(2) << 24);
        } else {
            self.code
                .push(Op::Wide as u32 | (op as u32) << 8 | at(0) << 16);
            self.code.push(at(1) & 0xFFFF | at(2) << 16);
        }
        self.code.extend_from_slice(words);

        let mut expected = op.word_operands();
        if let [rest @ .., Operand::Ic] = expected {
            expected = rest;
            self.code.push(self.ics);
            self.ics += 1;
        }
        debug_assert_eq!(words.len(), expected.len(), "{op:?}");
    }

    /// Like [`Self::emit`], for an instruction that can throw. `source` is the
    /// offset to report.
    pub fn emit_at(&mut self, source: u32, op: Op, operands: &[u32]) {
        self.positions.push((self.code.len() as u32, source));
        self.emit(op, operands);
    }

    /// Returns the offset of the next instruction.
    pub fn position(&self) -> u32 {
        self.code.len() as u32
    }

    /// Makes the next instruction handle exceptions from everything between
    /// `start` and `end`, except for the parts in `holes`.
    pub fn handle(&mut self, start: u32, end: u32, holes: &[(u32, u32)], register: Reg) {
        let target = self.position();
        let mut start = start;
        for &(hole_start, hole_end) in holes.iter().chain(&[(end, end)]) {
            if start < hole_start {
                self.handlers.push(Handler {
                    start,
                    end: hole_start,
                    target,
                    register,
                });
            }
            start = start.max(hole_end);
        }
    }

    // Jumps

    pub fn new_label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len() - 1)
    }

    /// Places `label` before the next instruction.
    pub fn bind(&mut self, label: Label) {
        debug_assert!(self.labels[label.0].is_none(), "label bound twice");
        self.labels[label.0] = Some(self.code.len() as u32);
    }

    /// Appends a jump, with `operands` in front of its target.
    pub fn jump(&mut self, op: Op, operands: &[u32], label: Label) {
        let operands = [operands, &[0]].concat();
        self.emit(op, &operands);
        self.jumps.push((self.code.len() - 1, label));
    }

    /// Fills in the targets of all jumps.
    pub fn resolve_jumps(&mut self) {
        for (word, label) in self.jumps.drain(..) {
            self.code[word] = self.labels[label.0].expect("every label used is bound");
        }
    }

    // Constants

    pub fn number(&mut self, value: f64) -> u32 {
        let next = self.constants.len() as u32;
        *self.numbers.entry(value.to_bits()).or_insert_with(|| {
            self.constants.push(Constant::Number(value));
            next
        })
    }

    pub fn bigint(&mut self, text: &str) -> u32 {
        self.constants.push(Constant::BigInt(text.into()));
        self.constants.len() as u32 - 1
    }

    pub fn string(&mut self, value: &[u16]) -> u32 {
        if let Some(&index) = self.strings.get(value) {
            return index;
        }
        let index = self.constants.len() as u32;
        self.constants.push(Constant::String(value.into()));
        self.strings.insert(value.into(), index);
        index
    }

    pub fn name(&mut self, name: &str) -> u32 {
        let units: Vec<u16> = name.encode_utf16().collect();
        self.string(&units)
    }
}
