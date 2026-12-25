//! Lexer, parser, AST and scope analysis.

#![forbid(unsafe_code)]

pub mod ast;
mod lexer;
mod parser;
mod printer;
pub mod regexp;
pub mod scope;
mod source;
pub mod stack;
mod token;

pub use ast::Arena;
pub use lexer::{
    LexError, LexErrorKind, Lexer, is_line_terminator, is_whitespace, parse_power_of_two_radix,
};
pub use parser::{
    ParseError, ParseErrorKind, parse_eval, parse_function_expression, parse_module, parse_script,
};
pub use source::{SourceString, SourceText};
pub use token::{Span, Token, TokenKind, TokenValue};
