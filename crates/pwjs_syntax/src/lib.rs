//! Lexer, parser, AST and scope analysis.

#![forbid(unsafe_code)]

mod lexer;
mod token;

pub use lexer::{LexError, LexErrorKind, Lexer};
pub use token::{Span, Token, TokenKind, TokenValue};
