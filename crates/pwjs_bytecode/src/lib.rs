//! Opcode definitions, the AST to bytecode compiler and the disassembler.

#![forbid(unsafe_code)]

mod builder;
mod code;
mod compiler;
mod op;

pub use code::{
    CodeBlock, CodeKind, Constant, EvalSite, Global, GlobalKind, Handler, Instruction,
    TemplateStrings,
};
pub use compiler::{CompileError, CompileErrorKind, compile_eval, compile_script};
pub use op::{Op, Operand};
