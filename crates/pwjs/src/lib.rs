//! Public embedding API for the pwjs JavaScript engine.

#![forbid(unsafe_code)]

use std::fmt;

/// Owns the engine state. Belongs to a single thread.
#[derive(Debug, Default)]
pub struct Runtime {}

impl Runtime {
    pub fn new() -> Self {
        Self::default()
    }

    /// Evaluates `source` as a script.
    ///
    /// Always fails with [`Error::NotImplemented`] until milestone M1.
    pub fn eval(&mut self, _source: &str) -> Result<(), Error> {
        Err(Error::NotImplemented("script evaluation"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The engine does not support this yet.
    NotImplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotImplemented(what) => write!(f, "{what} is not implemented yet"),
        }
    }
}

impl std::error::Error for Error {}
