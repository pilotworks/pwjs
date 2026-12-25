//! Bytecode in the form that the interpreter runs.

use std::ops::Range;
use std::rc::Rc;

use pwjs_bytecode::{CodeBlock, CodeKind, Constant, Op, Operand};
use pwjs_gc::Gc;
use pwjs_syntax::Span;
use pwjs_syntax::ast::FunctionKind;

use crate::property::PropertyKey;
use crate::value::Value;
use crate::vm::Vm;

/// A [`CodeBlock`] whose constants are values. Has passed
/// [`CodeBlock::verify`].
pub(crate) struct Code {
    pub name: String,
    /// `None` for scripts.
    pub kind: Option<FunctionKind>,
    pub strict: bool,
    pub params: u32,
    pub uses_arguments: bool,
    /// See `CodeBlock::mapped_params`.
    pub mapped_params: Box<[Option<u32>]>,
    pub registers: u32,
    pub words: Box<[u32]>,
    pub constants: Box<[Value]>,
    /// For each constant that is a string, the property key it stands for.
    pub keys: Box<[Option<PropertyKey>]>,
    /// For each constant that names a global variable, its index in the VM.
    pub globals: Box<[u32]>,
    pub functions: Box<[Gc<Code>]>,
    positions: Box<[(u32, u32)]>,
    source: Rc<str>,
    /// Where the function is in the source.
    range: Range<u32>,
}

impl Code {
    pub fn source_text(&self) -> &str {
        &self.source[self.range.start as usize..self.range.end as usize]
    }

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
        let kind = match block.kind {
            CodeKind::Script => None,
            CodeKind::Function(kind) => Some(kind),
        };
        let mut keys = vec![None; block.constants.len()];
        let mut globals = vec![u32::MAX; block.constants.len()];
        for instruction in block.instructions() {
            if instruction.op.word_operands().first() != Some(&Operand::Const) {
                continue;
            }
            let index = instruction.words[0] as usize;
            if let (Constant::String(name), None) = (&block.constants[index], keys[index]) {
                keys[index] = Some(self.key(name));
            }
            let is_global = matches!(
                instruction.op,
                Op::GetGlobal
                    | Op::GetGlobalForTypeof
                    | Op::SetGlobal
                    | Op::InitGlobal
                    | Op::DeleteGlobal
            );
            if let (true, Some(key)) = (is_global, keys[index]) {
                globals[index] = self.globals.index_of(key);
            }
        }
        let constants = block.constants.into_iter().zip(&keys);
        let constants = constants.map(|(constant, key)| match (constant, key) {
            (Constant::Number(n), _) => Value::from_f64(n),
            (_, Some(PropertyKey::String(string))) => Value::from_cell(*string),
            (Constant::String(units), _) => self.new_string(units),
        });
        let constants = constants.collect();
        let functions = block.functions.into_iter();
        let functions = functions.map(|function| self.load(function, source));
        let functions = functions.collect();
        self.alloc(Code {
            name: block.name,
            kind,
            strict: block.strict,
            params: block.params,
            uses_arguments: block.uses_arguments,
            mapped_params: block.mapped_params.into(),
            registers: block.registers,
            words: block.code.into(),
            constants,
            keys: keys.into(),
            globals: globals.into(),
            functions,
            positions: block.positions.into(),
            source: source.clone(),
            range: block.source,
        })
    }
}
