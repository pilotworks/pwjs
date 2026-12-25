//! Lexer, parser, AST and scope analysis.

#![forbid(unsafe_code)]

pub mod ast;
mod lexer;
mod parser;
mod printer;
pub mod scope;
mod token;

pub use ast::Arena;
pub use lexer::{LexError, LexErrorKind, Lexer};
pub use parser::{ParseError, ParseErrorKind, parse_script};
pub use token::{Span, Token, TokenKind, TokenValue};
