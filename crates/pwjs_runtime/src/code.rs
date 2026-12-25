//! Bytecode in the form that the interpreter runs.

use std::rc::Rc;

use pwjs_bytecode::{CodeBlock, Constant, Op};
use pwjs_gc::Gc;
use pwjs_syntax::Span;

use crate::value::Value;
use crate::vm::Vm;

/// A [`CodeBlock`] whose constants are values. Has passed
/// [`CodeBlock::verify`].
pub(crate) struct Code {
    pub name: String,
    pub strict: bool,
    pub params: u32,
    pub registers: u32,
    pub words: Box<[u32]>,
    pub constants: Box<[Value]>,
    /// For each constant that names a global variable, its index in the VM.
    /// Inline caches replace this once globals are properties of an object.
    pub globals: Box<[u32]>,
    pub functions: Box<[Gc<Code>]>,
    positions: Box<[(u32, u32)]>,
    source: Rc<str>,
}

impl Code {
    /// Returns the line and column that the instruction at `pc` comes from.
    pub fn position(&self, pc: u32) -> Option<(usize, usize)> {
        let index = self.positions.binary_search_by_key(&pc, |p| p.0).ok()?;
        let start = self.positions[index].1;
        Some(Span { start, end: start }.line_column(&self.source))
    }
}

impl Vm {
    /// Prepares `block` for running. It must have passed [`CodeBlock::verify`].
    pub(crate) fn load(&mut self, block: CodeBlock, source: &Rc<str>) -> Gc<Code> {
        let mut globals = vec![u32::MAX; block.constants.len()];
        for instruction in block.instructions() {
            if matches!(
                instruction.op,
                Op::GetGlobal
                    | Op::GetGlobalForTypeof
                    | Op::SetGlobal
                    | Op::InitGlobal
                    | Op::DeleteGlobal
            ) {
                let index = instruction.words[0] as usize;
                if let Constant::String(name) = &block.constants[index] {
                    globals[index] = self.globals.index_of(name);
                }
            }
        }
        let constants = block.constants.into_iter().map(|constant| match constant {
            Constant::Number(n) => Value::from_f64(n),
            Constant::String(units) => self.new_string(units),
        });
        let constants = constants.collect();
        let functions = block.functions.into_iter();
        let functions = functions.map(|function| self.load(function, source));
        let functions = functions.collect();
        self.alloc(Code {
            name: block.name,
            strict: block.strict,
            params: block.params,
            registers: block.registers,
            words: block.code.into(),
            constants,
            globals: globals.into(),
            functions,
            positions: block.positions.into(),
            source: source.clone(),
        })
    }
}
